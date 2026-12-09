//! Async Image / Animated GIF / Video playback engine (`ffmpeg` PNG stream pipe + Win32 `waveOut`
//! audio + Win32 Job Object zero-leak child process management).
//!
//! Owned by Builder C (`media-and-menu`).

use std::ffi::c_void;
use std::fs::File;
use std::io::{BufReader, Read};
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use image::codecs::gif::GifDecoder;
use image::imageops::FilterType;
use image::{AnimationDecoder, GenericImageView, ImageDecoder, ImageFormat, ImageReader, Limits};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, LPARAM, RPC_E_CHANGED_MODE, SIZE, S_FALSE, S_OK, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    DeleteObject, GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::Media::Audio::{
    waveOutClose, waveOutOpen, waveOutPrepareHeader, waveOutReset, waveOutUnprepareHeader,
    waveOutWrite, CALLBACK_EVENT, HWAVEOUT, WAVEFORMATEX, WAVEHDR, WAVE_FORMAT_PCM, WAVE_MAPPER,
    WHDR_INQUEUE, WHDR_PREPARED,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, JobObjectExtendedLimitInformation, SetInformationJobObject,
    TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::WaitForSingleObject;

#[link(name = "kernel32")]
extern "system" {
    fn CreateJobObjectW(lp_job_attributes: *const c_void, lp_name: *const u16) -> *mut c_void;
    fn CreateEventW(
        lp_event_attributes: *const c_void,
        b_manual_reset: i32,
        b_initial_state: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
}
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_THUMBNAILONLY,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::types::{is_gif_path, ItemKind, MediaFrame, RgbaImage};

/// Custom window message posted to `notify_hwnd` whenever a new preview (`wparam = 0`)
/// or viewer (`wparam = 1`) media frame is ready.
pub const WM_APP_MEDIA_FRAME: u32 = 0x8003;

/// `WPARAM` slot identifier for hover preview playback.
pub const MEDIA_SLOT_PREVIEW: usize = 0;
/// `WPARAM` slot identifier for the built-in Media Viewer playback.
pub const MEDIA_SLOT_VIEWER: usize = 1;

/// Win32 process creation flag preventing console windows from flashing.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Maximum animated GIF frames buffered in memory to cap RAM usage.
const MAX_GIF_FRAMES: usize = 240;

/// Maximum static image file size decoded in-process (32 MiB) to prevent OOM aborts.
const MAX_STATIC_IMAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum animated GIF file size decoded in-process (25 MiB) to prevent OOM aborts.
const MAX_GIF_FILE_BYTES: u64 = 25 * 1024 * 1024;
/// Maximum decoded image width or height accepted by `image::Limits`.
const MAX_DECODE_DIMENSION: u32 = 16_384;
/// Maximum single decoder allocation accepted by `image::Limits` (64 MiB).
const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum total decoded RGBA animation memory buffered across all GIF frames (48 MiB).
const MAX_GIF_ANIMATION_MEMORY_BYTES: usize = 48 * 1024 * 1024;

/// Win32 `MMSYSERR_NOERROR` return code for `waveOut*` APIs.
const MMSYSERR_NOERROR: u32 = 0;

/// Target playback frame rate for FFmpeg video streaming.
const VIDEO_TARGET_FPS: u32 = 24;

/// PNG magic signature bytes.
const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Maximum single PNG chunk size accepted by the stream parser (64 MiB safety cap).
const MAX_PNG_CHUNK_LEN: usize = 64 * 1024 * 1024;
/// Maximum internal buffer retained by `PngStreamSplitter` before resyncing (32 MiB safety cap).
const MAX_SPLITTER_BUF_BYTES: usize = 32 * 1024 * 1024;

/// Rotating PCM audio buffers for Win32 `waveOut`.
const AUDIO_NUM_BUFFERS: usize = 4;
const AUDIO_BUF_BYTES: usize = 8192;
const AUDIO_SAMPLE_RATE: u32 = 44_100;
const AUDIO_CHANNELS: u16 = 2;
const AUDIO_BITS_PER_SAMPLE: u16 = 16;

static FFMPEG_PATH_CACHE: OnceLock<Option<PathBuf>> = OnceLock::new();
static FFMPEG_PROBE_STARTED: AtomicBool = AtomicBool::new(false);

// ── Win32 Job Object + Kill-On-Drop Child Process Guard ─────────────────────

/// RAII wrapper around a Win32 Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
/// Dropping this handle or exiting/crashing the host process immediately terminates every
/// child process assigned to the job.
struct JobObject {
    handle: isize,
}

impl JobObject {
    fn create_kill_on_close() -> Option<Self> {
        unsafe {
            let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if raw.is_null() {
                return None;
            }
            let job = HANDLE(raw);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            let res = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if res.is_err() {
                let _ = CloseHandle(job);
                return None;
            }
            Some(Self {
                handle: job.0 as isize,
            })
        }
    }

    fn assign_child(&self, child: &Child) {
        if self.handle == 0 {
            return;
        }
        unsafe {
            let proc_handle = HANDLE(child.as_raw_handle() as *mut c_void);
            let _ = AssignProcessToJobObject(HANDLE(self.handle as *mut c_void), proc_handle);
        }
    }

    fn terminate_all(&self) {
        if self.handle == 0 {
            return;
        }
        unsafe {
            let _ = TerminateJobObject(HANDLE(self.handle as *mut c_void), 1);
        }
    }
}

impl Drop for JobObject {
    fn drop(&mut self) {
        if self.handle != 0 {
            unsafe {
                let _ = TerminateJobObject(HANDLE(self.handle as *mut c_void), 1);
                let _ = CloseHandle(HANDLE(self.handle as *mut c_void));
            }
            self.handle = 0;
        }
    }
}

/// Guaranteed-cleanup child process guard: terminates its Job Object AND explicitly calls
/// `kill()` + `wait()` on drop so zero `ffmpeg.exe` processes can ever leak.
struct KillOnDropChild {
    child: Option<Child>,
    job: Option<JobObject>,
}

impl KillOnDropChild {
    fn new(child: Child, job: Option<JobObject>) -> Self {
        if let Some(ref j) = job {
            j.assign_child(&child);
        }
        Self {
            child: Some(child),
            job,
        }
    }

    fn terminate_now(&mut self) {
        if let Some(ref j) = self.job {
            j.terminate_all();
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// Non-blocking termination for UI-thread callers: signals immediate process/job
    /// termination and hands `child.wait()` + JobObject cleanup off to a tiny background
    /// reaper thread so hover-leave and `stop_all()` return in sub-millisecond time.
    fn terminate_async(mut self) {
        if let Some(ref j) = self.job {
            j.terminate_all();
        }
        if let Some(ref mut child) = self.child {
            let _ = child.kill();
        }
        let child = self.child.take();
        let job = self.job.take();
        if child.is_some() || job.is_some() {
            // If `spawn` fails, the closure is dropped immediately: `JobObject::drop` calls
            // non-blocking `TerminateJobObject` + `CloseHandle` and `Child` closes its handle
            // without blocking the UI thread in `wait()`.
            let _ = thread::Builder::new()
                .name("tiledock-child-reaper".into())
                .spawn(move || {
                    if let Some(mut c) = child {
                        let _ = c.kill();
                        let _ = c.wait();
                    }
                    drop(job);
                });
        }
    }
}

impl Drop for KillOnDropChild {
    fn drop(&mut self) {
        self.terminate_now();
    }
}

/// RAII wrapper ensuring `CoInitializeEx(COINIT_APARTMENTTHREADED)` is balanced with `CoUninitialize`.
struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_sta() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let should_uninit = hr == S_OK || hr == S_FALSE;
        let _ = hr == RPC_E_CHANGED_MODE;
        Self { should_uninit }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

// ── Deterministic Concatenated PNG Stream Splitter ──────────────────────────

/// Incremental parser for FFmpeg `image2pipe -vcodec png` streams.
///
/// Parses exact PNG chunk framing (`\x89PNG\r\n\x1a\n` followed by `length + type + data + CRC`
/// chunks through `IEND`), avoiding false positives from `IEND` byte patterns inside compressed
/// `IDAT` payloads and incurring zero `ffprobe` startup latency.
#[derive(Debug, Default)]
pub struct PngStreamSplitter {
    buf: Vec<u8>,
}

impl PngStreamSplitter {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(128 * 1024),
        }
    }

    /// Appends raw stdout bytes received from `ffmpeg`, capping buffer memory against malformed streams.
    pub fn push(&mut self, bytes: &[u8]) {
        if self.buf.len().saturating_add(bytes.len()) > MAX_SPLITTER_BUF_BYTES {
            self.buf.clear();
            if bytes.len() > MAX_SPLITTER_BUF_BYTES {
                return;
            }
        }
        self.buf.extend_from_slice(bytes);
    }

    /// Extracts the next complete PNG image frame if available, preserving any trailing bytes.
    pub fn next_frame(&mut self) -> Option<Vec<u8>> {
        loop {
            let sig_pos = find_subsequence(&self.buf, &PNG_SIGNATURE)?;
            if sig_pos > 0 {
                self.buf.drain(..sig_pos);
            }

            if self.buf.len() < PNG_SIGNATURE.len() {
                return None;
            }

            let mut offset = PNG_SIGNATURE.len();

            loop {
                if self.buf.len() < offset + 8 {
                    // Need more bytes for chunk header.
                    return None;
                }

                let chunk_len = u32::from_be_bytes([
                    self.buf[offset],
                    self.buf[offset + 1],
                    self.buf[offset + 2],
                    self.buf[offset + 3],
                ]) as usize;

                if chunk_len > MAX_PNG_CHUNK_LEN {
                    // Advance past the false signature byte and resynchronize.
                    self.buf.drain(..1);
                    break;
                }

                let chunk_type = [
                    self.buf[offset + 4],
                    self.buf[offset + 5],
                    self.buf[offset + 6],
                    self.buf[offset + 7],
                ];

                let Some(next_offset) = offset.checked_add(12).and_then(|v| v.checked_add(chunk_len))
                else {
                    self.buf.drain(..1);
                    break;
                };

                if self.buf.len() < next_offset {
                    // Incomplete chunk payload or CRC; wait for more stream bytes.
                    return None;
                }

                offset = next_offset;

                if chunk_type == *b"IEND" {
                    let frame: Vec<u8> = self.buf.drain(..offset).collect();
                    return Some(frame);
                }
            }
        }
    }

    /// Number of buffered unparsed bytes currently held.
    pub fn buffered_len(&self) -> usize {
        self.buf.len()
    }
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

// ── FFmpeg Discovery ────────────────────────────────────────────────────────

fn probe_ffmpeg_executable(candidate: &Path) -> bool {
    let mut cmd = Command::new(candidate);
    cmd.arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    matches!(cmd.status(), Ok(status) if status.success())
}

/// Blocking FFmpeg discovery — MUST ONLY be called from background worker threads,
/// never from the Win32 UI thread.
fn resolve_ffmpeg_path_blocking() -> Option<PathBuf> {
    FFMPEG_PATH_CACHE
        .get_or_init(|| {
            let direct = PathBuf::from("ffmpeg");
            if probe_ffmpeg_executable(&direct) {
                return Some(direct);
            }

            let mut candidates: Vec<PathBuf> = Vec::new();
            if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
                candidates.push(
                    PathBuf::from(&local_app_data)
                        .join("Microsoft")
                        .join("WinGet")
                        .join("Links")
                        .join("ffmpeg.exe"),
                );
            }
            candidates.push(PathBuf::from(r"C:\ffmpeg\bin\ffmpeg.exe"));
            candidates.push(PathBuf::from(r"C:\Program Files\ffmpeg\bin\ffmpeg.exe"));
            candidates.push(PathBuf::from(r"C:\ProgramData\chocolatey\bin\ffmpeg.exe"));

            for path in candidates {
                if path.is_file() && probe_ffmpeg_executable(&path) {
                    return Some(path);
                }
            }
            None
        })
        .clone()
}

/// Triggers background FFmpeg probing at most once without blocking the caller.
fn trigger_ffmpeg_probe_bg() {
    if FFMPEG_PATH_CACHE.get().is_some() {
        return;
    }
    if FFMPEG_PROBE_STARTED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let spawn_res = thread::Builder::new()
            .name("tiledock-ffmpeg-probe".into())
            .spawn(|| {
                let _ = resolve_ffmpeg_path_blocking();
            });
        if spawn_res.is_err() {
            FFMPEG_PROBE_STARTED.store(false, Ordering::Release);
        }
    }
}

/// Non-blocking cached FFmpeg lookup safe to call from the UI thread.
/// Triggers background initialization once if the cache is still cold.
fn resolve_ffmpeg_path() -> Option<PathBuf> {
    if let Some(cached) = FFMPEG_PATH_CACHE.get() {
        cached.clone()
    } else {
        trigger_ffmpeg_probe_bg();
        None
    }
}

// ── Playback Slot State ─────────────────────────────────────────────────────

struct PlaybackSlot {
    slot_id: usize,
    generation: u64,
    current_path: Option<PathBuf>,
    current_kind: Option<ItemKind>,
    cancel: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    frame: Arc<Mutex<Option<MediaFrame>>>,
    video_child: Arc<Mutex<Option<KillOnDropChild>>>,
    audio_cancel: Arc<AtomicBool>,
    audio_child: Arc<Mutex<Option<KillOnDropChild>>>,
}

impl PlaybackSlot {
    fn new(slot_id: usize) -> Self {
        Self {
            slot_id,
            generation: 0,
            current_path: None,
            current_kind: None,
            cancel: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
            muted: Arc::new(AtomicBool::new(true)),
            frame: Arc::new(Mutex::new(None)),
            video_child: Arc::new(Mutex::new(None)),
            audio_cancel: Arc::new(AtomicBool::new(true)),
            audio_child: Arc::new(Mutex::new(None)),
        }
    }

    fn stop_audio(&mut self) {
        self.audio_cancel.store(true, Ordering::SeqCst);
        let child_opt = self.audio_child.lock().ok().and_then(|mut g| g.take());
        if let Some(child) = child_opt {
            child.terminate_async();
        }
        self.audio_cancel = Arc::new(AtomicBool::new(true));
        self.audio_child = Arc::new(Mutex::new(None));
    }

    fn stop(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.cancel.store(true, Ordering::SeqCst);
        self.stop_audio();

        let child_opt = self.video_child.lock().ok().and_then(|mut g| g.take());
        if let Some(child) = child_opt {
            child.terminate_async();
        }
        if let Ok(mut guard) = self.frame.lock() {
            *guard = None;
        }

        self.current_path = None;
        self.current_kind = None;
        self.cancel = Arc::new(AtomicBool::new(false));
        self.paused = Arc::new(AtomicBool::new(false));
        self.muted = Arc::new(AtomicBool::new(true));
        self.video_child = Arc::new(Mutex::new(None));
    }

    fn start(
        &mut self,
        notify_hwnd: isize,
        path: &Path,
        kind: ItemKind,
        max_w: u32,
        max_h: u32,
        muted: bool,
    ) {
        self.stop();

        let max_w = max_w.max(32);
        let max_h = max_h.max(32);

        self.current_path = Some(path.to_path_buf());
        self.current_kind = Some(kind);
        self.muted.store(muted, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);

        let path_owned = path.to_path_buf();
        let slot_id = self.slot_id;
        let cancel = Arc::clone(&self.cancel);
        let paused = Arc::clone(&self.paused);
        let muted_flag = Arc::clone(&self.muted);
        let frame_arc = Arc::clone(&self.frame);
        let video_child_arc = Arc::clone(&self.video_child);

        let is_gif = is_gif_path(path);
        let thread_name = if slot_id == MEDIA_SLOT_PREVIEW {
            "tiledock-media-preview"
        } else {
            "tiledock-media-viewer"
        };

        let _ = thread::Builder::new().name(thread_name.into()).spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if kind == ItemKind::Video {
                    run_video_worker(
                        notify_hwnd,
                        slot_id,
                        &path_owned,
                        max_w,
                        max_h,
                        cancel,
                        paused,
                        muted_flag,
                        frame_arc,
                        video_child_arc,
                    );
                } else if is_gif {
                    run_gif_worker(
                        notify_hwnd,
                        slot_id,
                        &path_owned,
                        max_w,
                        max_h,
                        cancel,
                        paused,
                        frame_arc,
                    );
                } else {
                    run_static_image_worker(
                        notify_hwnd,
                        slot_id,
                        &path_owned,
                        max_w,
                        max_h,
                        cancel,
                        frame_arc,
                    );
                }
            }));
        });

        // Start audio ONLY for videos when explicitly unmuted.
        if kind == ItemKind::Video && !muted {
            self.start_audio_if_needed();
        }
    }

    fn start_audio_if_needed(&mut self) {
        if self.current_kind != Some(ItemKind::Video) {
            return;
        }
        if self.muted.load(Ordering::SeqCst) || self.paused.load(Ordering::SeqCst) {
            return;
        }
        let Some(path) = self.current_path.clone() else {
            return;
        };
        // Fast non-blocking check: if we already probed and ffmpeg is absent, skip spawning.
        // If uninitialized, let the audio worker thread run `resolve_ffmpeg_path_blocking()`
        // off the UI thread so the UI thread NEVER blocks on `Command::status()`.
        if matches!(FFMPEG_PATH_CACHE.get(), Some(None)) {
            return;
        }

        // Ensure any previous audio stream is cleanly terminated first (non-blocking).
        self.stop_audio();

        let audio_cancel = Arc::new(AtomicBool::new(false));
        let audio_child = Arc::new(Mutex::new(None));
        self.audio_cancel = Arc::clone(&audio_cancel);
        self.audio_child = Arc::clone(&audio_child);

        let slot_cancel = Arc::clone(&self.cancel);
        let thread_name = if self.slot_id == MEDIA_SLOT_PREVIEW {
            "tiledock-audio-preview"
        } else {
            "tiledock-audio-viewer"
        };

        let _ = thread::Builder::new().name(thread_name.into()).spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Some(ffmpeg) = resolve_ffmpeg_path_blocking() else {
                    return;
                };
                run_audio_worker(&ffmpeg, &path, slot_cancel, audio_cancel, audio_child);
            }));
        });
    }

    fn set_muted(&mut self, notify_hwnd: isize, muted: bool) {
        let prev = self.muted.swap(muted, Ordering::SeqCst);
        if let Ok(mut guard) = self.frame.lock() {
            if let Some(ref mut frame) = *guard {
                frame.muted = muted;
            }
        }
        post_media_frame(notify_hwnd, self.slot_id);

        if prev == muted && (muted || self.audio_child.lock().ok().is_some_and(|g| g.is_some())) {
            return;
        }

        if muted {
            self.stop_audio();
        } else if self.current_kind == Some(ItemKind::Video)
            && !self.paused.load(Ordering::SeqCst)
        {
            self.start_audio_if_needed();
        }
    }

    fn set_paused(&mut self, notify_hwnd: isize, paused: bool) {
        let prev = self.paused.swap(paused, Ordering::SeqCst);
        if let Ok(mut guard) = self.frame.lock() {
            if let Some(ref mut frame) = *guard {
                frame.paused = paused;
            }
        }
        post_media_frame(notify_hwnd, self.slot_id);

        if prev == paused {
            return;
        }

        if paused {
            self.stop_audio();
        } else if self.current_kind == Some(ItemKind::Video)
            && !self.muted.load(Ordering::SeqCst)
        {
            self.start_audio_if_needed();
        }
    }

    fn current_frame(&self) -> Option<MediaFrame> {
        self.frame
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

// ── Public MediaEngine API ──────────────────────────────────────────────────

/// Async media decoder and playback controller for both hover preview (`preview_hwnd`)
/// and the built-in Media Viewer (`panel_hwnd`).
pub struct MediaEngine {
    notify_hwnd: isize,
    preview: PlaybackSlot,
    viewer: PlaybackSlot,
}

impl MediaEngine {
    /// Creates a new media engine that posts `WM_APP_MEDIA_FRAME` (`0x8003`) to `notify_hwnd`
    /// whenever a decoded image, GIF frame, or video frame is ready.
    pub fn new(notify_hwnd: isize) -> Self {
        // Warm up FFmpeg discovery asynchronously so the UI thread never blocks on probes.
        trigger_ffmpeg_probe_bg();
        Self {
            notify_hwnd,
            preview: PlaybackSlot::new(MEDIA_SLOT_PREVIEW),
            viewer: PlaybackSlot::new(MEDIA_SLOT_VIEWER),
        }
    }

    /// Returns `true` if an `ffmpeg` executable has been discovered on PATH or standard install
    /// locations. Never blocks the calling thread; triggers background discovery once if cold.
    pub fn has_ffmpeg() -> bool {
        resolve_ffmpeg_path().is_some()
    }

    /// Starts decoding/playing a media file for the hover preview window (`max_px` = max dimension).
    pub fn start_preview(&mut self, path: &Path, kind: ItemKind, max_px: u32, muted: bool) {
        self.preview
            .start(self.notify_hwnd, path, kind, max_px, max_px, muted);
    }

    /// Starts decoding/playing a media file for the built-in Media Viewer inside `panel_hwnd`.
    pub fn start_viewer(
        &mut self,
        path: &Path,
        kind: ItemKind,
        max_w: u32,
        max_h: u32,
        muted: bool,
    ) {
        self.viewer
            .start(self.notify_hwnd, path, kind, max_w, max_h, muted);
    }

    /// Updates audio mute state on the currently active hover preview playback.
    pub fn set_preview_muted(&mut self, muted: bool) {
        self.preview.set_muted(self.notify_hwnd, muted);
    }

    /// Updates audio mute state on the built-in Media Viewer playback.
    pub fn set_viewer_muted(&mut self, muted: bool) {
        self.viewer.set_muted(self.notify_hwnd, muted);
    }

    /// Updates play/pause state on the built-in Media Viewer playback (videos & animated GIFs).
    pub fn set_viewer_paused(&mut self, paused: bool) {
        self.viewer.set_paused(self.notify_hwnd, paused);
    }

    /// Stops any active hover preview playback immediately (killing any video/audio child processes).
    pub fn stop_preview(&mut self) {
        self.preview.stop();
    }

    /// Stops any active Media Viewer playback immediately (killing any video/audio child processes).
    pub fn stop_viewer(&mut self) {
        self.viewer.stop();
    }

    /// Stops all active playback and terminates any child processes cleanly.
    pub fn stop_all(&mut self) {
        self.preview.stop();
        self.viewer.stop();
    }

    /// Returns the latest decoded frame for the hover preview window, if ready.
    pub fn current_preview_frame(&self) -> Option<MediaFrame> {
        self.preview.current_frame()
    }

    /// Returns the latest decoded frame for the built-in Media Viewer, if ready.
    pub fn current_viewer_frame(&self) -> Option<MediaFrame> {
        self.viewer.current_frame()
    }
}

impl Drop for MediaEngine {
    fn drop(&mut self) {
        self.stop_all();
    }
}

// ── Worker Implementations ──────────────────────────────────────────────────

fn post_media_frame(notify_hwnd: isize, slot_id: usize) {
    if notify_hwnd == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(
            HWND(notify_hwnd as *mut c_void),
            WM_APP_MEDIA_FRAME,
            WPARAM(slot_id),
            LPARAM(0),
        );
    }
}

fn publish_frame(
    notify_hwnd: isize,
    slot_id: usize,
    cancel: &AtomicBool,
    frame_slot: &Mutex<Option<MediaFrame>>,
    frame: MediaFrame,
) -> bool {
    if cancel.load(Ordering::Relaxed) {
        return false;
    }
    if let Ok(mut guard) = frame_slot.lock() {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        *guard = Some(frame);
    }
    post_media_frame(notify_hwnd, slot_id);
    true
}

/// Computes aspect-fit dimensions within `(max_w, max_h)` without upscaling smaller images.
pub fn aspect_fit_dims(orig_w: u32, orig_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if orig_w == 0 || orig_h == 0 {
        return (1, 1);
    }
    let mw = max_w.max(1);
    let mh = max_h.max(1);
    if orig_w <= mw && orig_h <= mh {
        return (orig_w, orig_h);
    }
    let scale = (mw as f64 / orig_w as f64).min(mh as f64 / orig_h as f64);
    let tw = ((orig_w as f64 * scale).round() as u32).clamp(1, mw);
    let th = ((orig_h as f64 * scale).round() as u32).clamp(1, mh);
    (tw, th)
}

fn media_decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    limits
}

fn decode_static_image_with_max_bytes(path: &Path, max_file_bytes: u64) -> Option<image::DynamicImage> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > max_file_bytes {
        return None;
    }
    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    reader.limits(media_decode_limits());
    reader.decode().ok()
}

fn decode_png_frame_bounded(png_bytes: &[u8]) -> Option<image::DynamicImage> {
    let mut reader = ImageReader::with_format(std::io::Cursor::new(png_bytes), ImageFormat::Png);
    reader.limits(media_decode_limits());
    reader.decode().ok()
}

fn run_static_image_worker(
    notify_hwnd: isize,
    slot_id: usize,
    path: &Path,
    max_w: u32,
    max_h: u32,
    cancel: Arc<AtomicBool>,
    frame_slot: Arc<Mutex<Option<MediaFrame>>>,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }

    let Some(dyn_img) = decode_static_image_with_max_bytes(path, MAX_STATIC_IMAGE_FILE_BYTES) else {
        return;
    };
    if cancel.load(Ordering::Relaxed) {
        return;
    }

    let (orig_w, orig_h) = dyn_img.dimensions();
    if orig_w == 0 || orig_h == 0 {
        return;
    }

    let (tw, th) = aspect_fit_dims(orig_w, orig_h, max_w, max_h);
    let rgba = if tw == orig_w && th == orig_h {
        dyn_img.to_rgba8()
    } else {
        let filter = if orig_w > 2200 || orig_h > 2200 {
            FilterType::Triangle
        } else {
            FilterType::Lanczos3
        };
        dyn_img.resize_exact(tw, th, filter).to_rgba8()
    };

    let frame = MediaFrame {
        image: Arc::new(RgbaImage {
            width: tw,
            height: th,
            pixels: rgba.into_raw(),
        }),
        source_dims: (orig_w, orig_h),
        is_video: false,
        is_animated: false,
        muted: true,
        paused: false,
        ffmpeg_available: MediaEngine::has_ffmpeg(),
    };
    let _ = publish_frame(notify_hwnd, slot_id, &cancel, &frame_slot, frame);
}

struct DecodedGifFrame {
    image: Arc<RgbaImage>,
    delay_ms: u64,
}

fn clamp_gif_delay_ms(numer_ms: u32, denom: u32) -> u64 {
    let raw_ms = if denom == 0 {
        numer_ms as u64
    } else {
        (numer_ms as u64) / (denom as u64)
    };
    if raw_ms < 20 {
        80
    } else {
        raw_ms.min(5_000)
    }
}

/// Decodes an animated GIF file into aspect-fit RGBA frames capped at `max_frames`
/// and `MAX_GIF_ANIMATION_MEMORY_BYTES` (48 MiB), enforcing file-size and dimension limits.
pub fn decode_gif_frames(
    path: &Path,
    max_w: u32,
    max_h: u32,
    max_frames: usize,
    cancel: Option<&AtomicBool>,
) -> Option<((u32, u32), Vec<(Arc<RgbaImage>, u64)>)> {
    decode_gif_frames_with_budget(
        path,
        max_w,
        max_h,
        max_frames,
        MAX_GIF_FILE_BYTES,
        MAX_GIF_ANIMATION_MEMORY_BYTES,
        cancel,
    )
}

fn decode_gif_frames_with_budget(
    path: &Path,
    max_w: u32,
    max_h: u32,
    max_frames: usize,
    max_file_bytes: u64,
    max_mem_bytes: usize,
    cancel: Option<&AtomicBool>,
) -> Option<((u32, u32), Vec<(Arc<RgbaImage>, u64)>)> {
    let file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len == 0 || file_len > max_file_bytes {
        return None;
    }
    let mut decoder = GifDecoder::new(BufReader::new(file)).ok()?;
    decoder.set_limits(media_decode_limits()).ok()?;
    let (dec_w, dec_h) = decoder.dimensions();
    if dec_w == 0
        || dec_h == 0
        || dec_w > MAX_DECODE_DIMENSION
        || dec_h > MAX_DECODE_DIMENSION
        || (dec_w as u64)
            .saturating_mul(dec_h as u64)
            .saturating_mul(4)
            > MAX_DECODE_ALLOC_BYTES
    {
        return None;
    }

    let mut frames_out = Vec::new();
    let mut source_dims: Option<(u32, u32)> = None;
    let mut total_mem_bytes: usize = 0;

    for frame_res in decoder.into_frames().take(max_frames.max(1)) {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return None;
        }
        let Ok(gif_frame) = frame_res else {
            break;
        };
        let (num, den) = gif_frame.delay().numer_denom_ms();
        let delay_ms = clamp_gif_delay_ms(num, den);
        let buf = gif_frame.into_buffer();
        let (orig_w, orig_h) = buf.dimensions();
        if orig_w == 0 || orig_h == 0 {
            continue;
        }
        source_dims.get_or_insert((orig_w, orig_h));

        let (tw, th) = aspect_fit_dims(orig_w, orig_h, max_w, max_h);
        let frame_bytes = (tw as usize).saturating_mul(th as usize).saturating_mul(4);
        if total_mem_bytes.saturating_add(frame_bytes) > max_mem_bytes {
            break;
        }

        let rgba = if tw == orig_w && th == orig_h {
            buf
        } else {
            image::imageops::resize(&buf, tw, th, FilterType::Triangle)
        };
        let raw = rgba.into_raw();
        total_mem_bytes = total_mem_bytes.saturating_add(raw.len());
        frames_out.push((
            Arc::new(RgbaImage {
                width: tw,
                height: th,
                pixels: raw,
            }),
            delay_ms,
        ));
    }

    let dims = source_dims?;
    if frames_out.is_empty() {
        return None;
    }
    Some((dims, frames_out))
}

#[allow(clippy::too_many_arguments)]
fn run_gif_worker(
    notify_hwnd: isize,
    slot_id: usize,
    path: &Path,
    max_w: u32,
    max_h: u32,
    cancel: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    frame_slot: Arc<Mutex<Option<MediaFrame>>>,
) {
    let Ok(file) = File::open(path) else {
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    if meta.len() == 0 || meta.len() > MAX_GIF_FILE_BYTES {
        return;
    }
    let Ok(mut decoder) = GifDecoder::new(BufReader::new(file)) else {
        // Fallback to static image decode if file has .gif extension but isn't GIF-encoded.
        run_static_image_worker(notify_hwnd, slot_id, path, max_w, max_h, cancel, frame_slot);
        return;
    };
    if decoder.set_limits(media_decode_limits()).is_err() {
        return;
    }
    let (dec_w, dec_h) = decoder.dimensions();
    if dec_w == 0
        || dec_h == 0
        || dec_w > MAX_DECODE_DIMENSION
        || dec_h > MAX_DECODE_DIMENSION
        || (dec_w as u64)
            .saturating_mul(dec_h as u64)
            .saturating_mul(4)
            > MAX_DECODE_ALLOC_BYTES
    {
        return;
    }

    let ffmpeg_avail = MediaEngine::has_ffmpeg();
    let mut frames: Vec<DecodedGifFrame> = Vec::new();
    let mut source_dims = (1u32, 1u32);
    let mut total_mem_bytes: usize = 0;

    for (idx, frame_res) in decoder.into_frames().take(MAX_GIF_FRAMES).enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Ok(gif_frame) = frame_res else {
            break;
        };
        let (num, den) = gif_frame.delay().numer_denom_ms();
        let delay_ms = clamp_gif_delay_ms(num, den);
        let buf = gif_frame.into_buffer();
        let (orig_w, orig_h) = buf.dimensions();
        if orig_w == 0 || orig_h == 0 {
            continue;
        }
        if idx == 0 {
            source_dims = (orig_w, orig_h);
        }

        let (tw, th) = aspect_fit_dims(orig_w, orig_h, max_w, max_h);
        let frame_bytes = (tw as usize).saturating_mul(th as usize).saturating_mul(4);
        if total_mem_bytes.saturating_add(frame_bytes) > MAX_GIF_ANIMATION_MEMORY_BYTES {
            // Stop decoding further frames cleanly once the 48 MiB animation budget is reached.
            break;
        }

        let rgba = if tw == orig_w && th == orig_h {
            buf
        } else {
            image::imageops::resize(&buf, tw, th, FilterType::Triangle)
        };
        let raw = rgba.into_raw();
        total_mem_bytes = total_mem_bytes.saturating_add(raw.len());
        let img = Arc::new(RgbaImage {
            width: tw,
            height: th,
            pixels: raw,
        });

        // Publish frame 0 immediately so hover previews appear with zero wait.
        if frames.is_empty() {
            let first = MediaFrame {
                image: Arc::clone(&img),
                source_dims,
                is_video: false,
                is_animated: true,
                muted: true,
                paused: paused.load(Ordering::Relaxed),
                ffmpeg_available: ffmpeg_avail,
            };
            if !publish_frame(notify_hwnd, slot_id, &cancel, &frame_slot, first) {
                return;
            }
        }

        frames.push(DecodedGifFrame {
            image: img,
            delay_ms,
        });
    }

    if frames.is_empty() {
        return;
    }

    if frames.len() == 1 {
        let single = MediaFrame {
            image: Arc::clone(&frames[0].image),
            source_dims,
            is_video: false,
            is_animated: false,
            muted: true,
            paused: false,
            ffmpeg_available: ffmpeg_avail,
        };
        let _ = publish_frame(notify_hwnd, slot_id, &cancel, &frame_slot, single);
        return;
    }

    // Smooth animation loop starting from frame 1 (since frame 0 was already published).
    let mut idx = 1usize % frames.len();
    sleep_interruptible(Duration::from_millis(frames[0].delay_ms), &cancel, &paused);

    while !cancel.load(Ordering::Relaxed) {
        if paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(20));
            continue;
        }

        let current = &frames[idx];
        let media_frame = MediaFrame {
            image: Arc::clone(&current.image),
            source_dims,
            is_video: false,
            is_animated: true,
            muted: true,
            paused: false,
            ffmpeg_available: ffmpeg_avail,
        };
        if !publish_frame(notify_hwnd, slot_id, &cancel, &frame_slot, media_frame) {
            break;
        }

        let delay = Duration::from_millis(current.delay_ms);
        idx = (idx + 1) % frames.len();
        sleep_interruptible(delay, &cancel, &paused);
    }
}

fn sleep_interruptible(duration: Duration, cancel: &AtomicBool, paused: &AtomicBool) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if cancel.load(Ordering::Relaxed) || paused.load(Ordering::Relaxed) {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        thread::sleep(remaining.min(Duration::from_millis(15)));
    }
}

#[allow(clippy::too_many_arguments)]
fn run_video_worker(
    notify_hwnd: isize,
    slot_id: usize,
    path: &Path,
    max_w: u32,
    max_h: u32,
    cancel: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    frame_slot: Arc<Mutex<Option<MediaFrame>>>,
    video_child_arc: Arc<Mutex<Option<KillOnDropChild>>>,
) {
    if cancel.load(Ordering::Relaxed) {
        return;
    }

    let Some(ffmpeg) = resolve_ffmpeg_path_blocking() else {
        // Graceful fallback when ffmpeg is unavailable: static Shell thumbnail.
        if let Some(thumb) = extract_shell_video_thumbnail(path, max_w, max_h) {
            let dims = (thumb.width, thumb.height);
            let frame = MediaFrame {
                image: Arc::new(thumb),
                source_dims: dims,
                is_video: true,
                is_animated: false,
                muted: true,
                paused: false,
                ffmpeg_available: false,
            };
            let _ = publish_frame(notify_hwnd, slot_id, &cancel, &frame_slot, frame);
        }
        return;
    };

    let vf = format!(
        "fps={VIDEO_TARGET_FPS},scale=w={max_w}:h={max_h}:force_original_aspect_ratio=decrease"
    );

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(["-v", "error", "-stream_loop", "-1", "-i"])
        .arg(path)
        .args([
            "-an",
            "-vf",
            &vf,
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "-",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);

    let Ok(mut child) = cmd.spawn() else {
        if let Some(thumb) = extract_shell_video_thumbnail(path, max_w, max_h) {
            let dims = (thumb.width, thumb.height);
            let frame = MediaFrame {
                image: Arc::new(thumb),
                source_dims: dims,
                is_video: true,
                is_animated: false,
                muted: true,
                paused: false,
                ffmpeg_available: true,
            };
            let _ = publish_frame(notify_hwnd, slot_id, &cancel, &frame_slot, frame);
        }
        return;
    };

    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };

    let job = JobObject::create_kill_on_close();
    let guard = KillOnDropChild::new(child, job);

    if cancel.load(Ordering::SeqCst) {
        drop(guard);
        return;
    }

    if let Ok(mut slot) = video_child_arc.lock() {
        if cancel.load(Ordering::SeqCst) {
            drop(slot);
            drop(guard);
            return;
        }
        *slot = Some(guard);
    }

    let frame_interval = Duration::from_micros(1_000_000 / VIDEO_TARGET_FPS as u64);
    let mut next_frame_at = Instant::now();
    let mut splitter = PngStreamSplitter::new();
    let mut read_buf = [0u8; 32 * 1024];

    while !cancel.load(Ordering::Relaxed) {
        if paused.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(20));
            next_frame_at = Instant::now();
            continue;
        }

        match stdout.read(&mut read_buf) {
            Ok(0) => break,
            Ok(n) => {
                splitter.push(&read_buf[..n]);
                while let Some(png_bytes) = splitter.next_frame() {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    while paused.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(20));
                        next_frame_at = Instant::now();
                    }
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }

                    let Some(dyn_img) = decode_png_frame_bounded(&png_bytes) else {
                        continue;
                    };
                    let rgba = dyn_img.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    if w == 0 || h == 0 {
                        continue;
                    }

                    // Throttle playback cleanly to ~24 FPS.
                    let now = Instant::now();
                    if next_frame_at > now {
                        let wait = next_frame_at - now;
                        sleep_interruptible(wait, &cancel, &paused);
                    }
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    next_frame_at = Instant::now() + frame_interval;

                    let frame = MediaFrame {
                        image: Arc::new(RgbaImage {
                            width: w,
                            height: h,
                            pixels: rgba.into_raw(),
                        }),
                        source_dims: (w, h),
                        is_video: true,
                        is_animated: true,
                        muted: muted.load(Ordering::Relaxed),
                        paused: paused.load(Ordering::Relaxed),
                        ffmpeg_available: true,
                    };
                    if !publish_frame(notify_hwnd, slot_id, &cancel, &frame_slot, frame) {
                        break;
                    }
                }
            }
            Err(_) => break,
        }
    }

    // Always clean up child on worker exit (idempotent if main thread already stopped it).
    // Drop the mutex guard BEFORE waiting on the child so UI-thread `stop()` never blocks.
    let child_opt = video_child_arc.lock().ok().and_then(|mut slot| slot.take());
    if let Some(mut c) = child_opt {
        c.terminate_now();
    }
}

// ── FFmpeg + Win32 waveOut Audio Streaming Worker ───────────────────────────

#[inline]
unsafe fn read_wavehdr_flags_volatile(hdr: &WAVEHDR) -> u32 {
    // WAVEHDR is #[repr(packed(1))]; reading 4 bytes via `[u8; 4]` (align=1) avoids misaligned
    // references while preventing LLVM from hoisting driver-mutated `dwFlags` out of wait loops.
    let ptr = std::ptr::addr_of!(hdr.dwFlags).cast::<[u8; 4]>();
    u32::from_ne_bytes(std::ptr::read_volatile(ptr))
}

fn run_audio_worker(
    ffmpeg: &Path,
    path: &Path,
    slot_cancel: Arc<AtomicBool>,
    audio_cancel: Arc<AtomicBool>,
    audio_child_arc: Arc<Mutex<Option<KillOnDropChild>>>,
) {
    let is_cancelled = || {
        slot_cancel.load(Ordering::Relaxed) || audio_cancel.load(Ordering::Relaxed)
    };

    if is_cancelled() {
        return;
    }

    let mut cmd = Command::new(ffmpeg);
    cmd.args(["-v", "error", "-stream_loop", "-1", "-i"])
        .arg(path)
        .args([
            "-vn",
            "-f",
            "s16le",
            "-ac",
            "2",
            "-ar",
            "44100",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);

    let Ok(mut child) = cmd.spawn() else {
        return;
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };

    let job = JobObject::create_kill_on_close();
    let guard = KillOnDropChild::new(child, job);

    if is_cancelled() {
        drop(guard);
        return;
    }

    if let Ok(mut slot) = audio_child_arc.lock() {
        if is_cancelled() {
            drop(slot);
            drop(guard);
            return;
        }
        *slot = Some(guard);
    }

    let cleanup_child = || {
        let child_opt = audio_child_arc.lock().ok().and_then(|mut slot| slot.take());
        if let Some(mut c) = child_opt {
            c.terminate_now();
        }
    };

    // Wait for first PCM chunk before opening waveOut so silent/audio-less videos
    // never touch the Windows audio device unnecessarily.
    let mut initial_pcm = [0u8; AUDIO_BUF_BYTES];
    let first_n = read_aligned_pcm(&mut stdout, &mut initial_pcm, &is_cancelled);
    if first_n == 0 || is_cancelled() {
        cleanup_child();
        return;
    }

    let event_raw = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
    if event_raw.is_null() {
        cleanup_child();
        return;
    }
    let event_handle = HANDLE(event_raw);

    let block_align = AUDIO_CHANNELS * (AUDIO_BITS_PER_SAMPLE / 8);
    let wfx = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: AUDIO_CHANNELS,
        nSamplesPerSec: AUDIO_SAMPLE_RATE,
        nAvgBytesPerSec: AUDIO_SAMPLE_RATE * block_align as u32,
        nBlockAlign: block_align,
        wBitsPerSample: AUDIO_BITS_PER_SAMPLE,
        cbSize: 0,
    };

    let mut hwo = HWAVEOUT::default();
    let open_res = unsafe {
        waveOutOpen(
            Some(&mut hwo),
            WAVE_MAPPER,
            &wfx,
            event_handle.0 as usize,
            0,
            CALLBACK_EVENT,
        )
    };
    if open_res != 0 {
        unsafe {
            let _ = CloseHandle(event_handle);
        }
        cleanup_child();
        return;
    }

    // 4 rotating heap-pinned PCM buffers + WAVEHDR structs.
    let mut buffers: Vec<Box<[u8; AUDIO_BUF_BYTES]>> = (0..AUDIO_NUM_BUFFERS)
        .map(|_| Box::new([0u8; AUDIO_BUF_BYTES]))
        .collect();
    let mut headers: Vec<Box<WAVEHDR>> = (0..AUDIO_NUM_BUFFERS)
        .map(|_| Box::new(WAVEHDR::default()))
        .collect();

    // Submit the initial PCM chunk into slot 0.
    buffers[0][..first_n].copy_from_slice(&initial_pcm[..first_n]);
    submit_wave_buffer(hwo, &mut headers[0], &mut buffers[0], first_n);

    let mut next_idx = 1usize % AUDIO_NUM_BUFFERS;
    let mut temp = [0u8; AUDIO_BUF_BYTES];

    while !is_cancelled() {
        let n = read_aligned_pcm(&mut stdout, &mut temp, &is_cancelled);
        if n == 0 || is_cancelled() {
            break;
        }

        // Wait until headers[next_idx] is no longer queued (volatile read: mutated by audio driver thread).
        while (unsafe { read_wavehdr_flags_volatile(&headers[next_idx]) } & WHDR_INQUEUE) != 0 {
            if is_cancelled() {
                break;
            }
            unsafe {
                let _ = WaitForSingleObject(event_handle, 15);
            }
        }
        if is_cancelled() {
            break;
        }

        let unprep_ok = unsafe {
            if (read_wavehdr_flags_volatile(&headers[next_idx]) & WHDR_PREPARED) != 0 {
                waveOutUnprepareHeader(
                    hwo,
                    headers[next_idx].as_mut(),
                    size_of::<WAVEHDR>() as u32,
                ) == MMSYSERR_NOERROR
            } else {
                true
            }
        };
        if !unprep_ok {
            // Driver unexpectedly still holds this header; break out to safe teardown
            // rather than overwriting or freeing an active buffer.
            break;
        }

        buffers[next_idx][..n].copy_from_slice(&temp[..n]);
        submit_wave_buffer(hwo, &mut headers[next_idx], &mut buffers[next_idx], n);
        next_idx = (next_idx + 1) % AUDIO_NUM_BUFFERS;
    }

    // Immediate audio cutoff + UAF-proof Win32 waveOut teardown:
    // 1. Reset device and wait up to 3 seconds on `event_handle` for ALL headers to clear `WHDR_INQUEUE`.
    // 2. For each header, ONLY call `waveOutUnprepareHeader` once `WHDR_INQUEUE` is clear.
    //    If a stubborn virtual audio driver (e.g. NVIDIA Broadcast / Dolby Access) never clears
    //    `WHDR_INQUEUE` or `waveOutUnprepareHeader` still returns non-zero (`WAVERR_STILLPLAYING`),
    //    intentionally `std::mem::forget` that specific boxed `WAVEHDR` + PCM buffer so we NEVER
    //    free memory the audio driver may still touch (ZERO UAF POSSIBLE).
    // 3. Retry `waveOutClose` briefly if still playing, and ONLY call `CloseHandle(event_handle)`
    //    when `waveOutClose` succeeds (`MMSYSERR_NOERROR`) and no headers remain stuck.
    unsafe {
        let _ = waveOutReset(hwo);

        let deadline = Instant::now() + Duration::from_secs(3);
        while headers
            .iter()
            .any(|hdr| (read_wavehdr_flags_volatile(hdr) & WHDR_INQUEUE) != 0)
            && Instant::now() < deadline
        {
            let _ = WaitForSingleObject(event_handle, 20);
        }

        let mut any_stuck = false;
        let hdr_size = size_of::<WAVEHDR>() as u32;
        for (mut hdr, buf) in headers.into_iter().zip(buffers.into_iter()) {
            let flags = read_wavehdr_flags_volatile(&hdr);
            let still_in_queue = (flags & WHDR_INQUEUE) != 0;
            let safe_to_free = if still_in_queue {
                false
            } else if (flags & WHDR_PREPARED) != 0 {
                let mut res = waveOutUnprepareHeader(hwo, hdr.as_mut(), hdr_size);
                if res != MMSYSERR_NOERROR {
                    let _ = WaitForSingleObject(event_handle, 30);
                    if (read_wavehdr_flags_volatile(&hdr) & WHDR_INQUEUE) == 0 {
                        res = waveOutUnprepareHeader(hwo, hdr.as_mut(), hdr_size);
                    }
                }
                res == MMSYSERR_NOERROR
            } else {
                true
            };

            if !safe_to_free {
                any_stuck = true;
                std::mem::forget(hdr);
                std::mem::forget(buf);
            }
        }

        let mut close_res = waveOutClose(hwo);
        if close_res != MMSYSERR_NOERROR {
            let close_deadline = Instant::now() + Duration::from_millis(300);
            while close_res != MMSYSERR_NOERROR && Instant::now() < close_deadline {
                let _ = WaitForSingleObject(event_handle, 20);
                close_res = waveOutClose(hwo);
            }
        }

        if close_res == MMSYSERR_NOERROR && !any_stuck {
            let _ = CloseHandle(event_handle);
        }
    }

    cleanup_child();
}

fn submit_wave_buffer(
    hwo: HWAVEOUT,
    hdr: &mut WAVEHDR,
    buf: &mut [u8; AUDIO_BUF_BYTES],
    len: usize,
) {
    *hdr = WAVEHDR {
        lpData: windows::core::PSTR(buf.as_mut_ptr()),
        dwBufferLength: len as u32,
        dwFlags: 0,
        ..Default::default()
    };
    unsafe {
        let hdr_size = size_of::<WAVEHDR>() as u32;
        if waveOutPrepareHeader(hwo, hdr, hdr_size) == 0 {
            if waveOutWrite(hwo, hdr, hdr_size) != 0 {
                let _ = waveOutUnprepareHeader(hwo, hdr, hdr_size);
            }
        }
    }
}

/// Reads PCM bytes from `stdout` in multiples of 4 bytes (stereo 16-bit frame alignment).
fn read_aligned_pcm<F: Fn() -> bool>(
    stdout: &mut impl Read,
    out: &mut [u8],
    is_cancelled: &F,
) -> usize {
    let mut filled = 0usize;
    while filled < out.len() {
        if is_cancelled() {
            return 0;
        }
        match stdout.read(&mut out[filled..]) {
            Ok(0) => break,
            Ok(n) => {
                filled += n;
                // Once we have a decent chunk (>= 2048 bytes) aligned to 4 bytes, ship immediately
                // to keep playback latency low.
                if filled >= 2048 && filled % 4 == 0 {
                    break;
                }
            }
            Err(_) => return 0,
        }
    }
    filled - (filled % 4)
}

// ── Fallback Shell Video Thumbnail Extractor ────────────────────────────────

fn extract_shell_video_thumbnail(path: &Path, max_w: u32, max_h: u32) -> Option<RgbaImage> {
    let _com = ComGuard::init_sta();
    let path_str = path.to_string_lossy();
    let wide: Vec<u16> = path_str.encode_utf16().chain(std::iter::once(0)).collect();
    let req = max_w.max(max_h).clamp(64, 512) as i32;

    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let hbitmap = factory
            .GetImage(
                SIZE { cx: req, cy: req },
                SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK,
            )
            .or_else(|_| factory.GetImage(SIZE { cx: req, cy: req }, SIIGBF_BIGGERSIZEOK))
            .ok()?;

        let read_res = read_hbitmap_rgba(hbitmap);
        let _ = DeleteObject(HGDIOBJ(hbitmap.0));
        let raw = read_res?;

        let (tw, th) = aspect_fit_dims(raw.width, raw.height, max_w, max_h);
        if tw == raw.width && th == raw.height {
            return Some(raw);
        }
        let img_buf = image::RgbaImage::from_raw(raw.width, raw.height, raw.pixels)?;
        let resized = image::imageops::resize(&img_buf, tw, th, FilterType::Lanczos3);
        Some(RgbaImage {
            width: tw,
            height: th,
            pixels: resized.into_raw(),
        })
    }
}

unsafe fn read_hbitmap_rgba(hbitmap: HBITMAP) -> Option<RgbaImage> {
    if hbitmap.0.is_null() {
        return None;
    }
    let mut bm = BITMAP::default();
    let got = GetObjectW(
        HGDIOBJ(hbitmap.0),
        size_of::<BITMAP>() as i32,
        Some((&mut bm as *mut BITMAP).cast()),
    );
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
        return None;
    }
    let w = bm.bmWidth as u32;
    let h = bm.bmHeight.unsigned_abs();

    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: -(h as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };

    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
    let screen_dc = GetDC(HWND(std::ptr::null_mut()));
    if screen_dc.0.is_null() {
        return None;
    }
    let lines = GetDIBits(
        screen_dc,
        hbitmap,
        0,
        h,
        Some(bgra.as_mut_ptr().cast()),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
    if lines == 0 {
        return None;
    }

    let any_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
    let mut rgba = vec![0u8; bgra.len()];
    for (s, d) in bgra.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = if any_alpha { s[3] } else { 255 };
    }

    Some(RgbaImage {
        width: w,
        height: h,
        pixels: rgba,
    })
}

// ── Unit Tests ──────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::Delay;

    fn encode_tiny_png(r: u8, g: u8, b: u8, w: u32, h: u32) -> Vec<u8> {
        let mut buf = Vec::new();
        let img = image::RgbaImage::from_pixel(w, h, image::Rgba([r, g, b, 255]));
        let dyn_img = image::DynamicImage::ImageRgba8(img);
        dyn_img
            .write_to(&mut std::io::Cursor::new(&mut buf), ImageFormat::Png)
            .expect("encode png");
        buf
    }

    #[test]
    fn png_stream_splitter_handles_concatenated_chunked_frames() {
        let frame1 = encode_tiny_png(255, 0, 0, 4, 4);
        let frame2 = encode_tiny_png(0, 255, 0, 6, 3);
        let frame3 = encode_tiny_png(0, 0, 255, 2, 5);

        let mut stream = Vec::new();
        // Leading noise bytes before first PNG should be skipped cleanly.
        stream.extend_from_slice(b"junk");
        stream.extend_from_slice(&frame1);
        stream.extend_from_slice(&frame2);
        stream.extend_from_slice(&frame3);

        let mut splitter = PngStreamSplitter::new();
        let mut extracted = Vec::new();

        // Feed in small irregular 13-byte slices to test partial chunk reassembly.
        for chunk in stream.chunks(13) {
            splitter.push(chunk);
            while let Some(f) = splitter.next_frame() {
                extracted.push(f);
            }
        }

        assert_eq!(extracted.len(), 3);
        assert_eq!(extracted[0], frame1);
        assert_eq!(extracted[1], frame2);
        assert_eq!(extracted[2], frame3);
        assert_eq!(splitter.buffered_len(), 0);

        // Verify each extracted frame decodes cleanly back to exact pixels.
        let img2 = image::load_from_memory_with_format(&extracted[1], ImageFormat::Png)
            .unwrap()
            .to_rgba8();
        assert_eq!(img2.dimensions(), (6, 3));
        assert_eq!(img2.get_pixel(0, 0).0, [0, 255, 0, 255]);
    }

    #[test]
    fn png_stream_splitter_ignores_iend_bytes_inside_idat_payload() {
        // Construct a synthetic PNG where a custom tEXt chunk contains the literal bytes "IEND".
        let mut png = Vec::new();
        png.extend_from_slice(&PNG_SIGNATURE);
        // tEXt chunk whose payload contains "IEND"
        let payload = b"comment\0IEND\xAE\x42\x60\x82";
        png.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        png.extend_from_slice(b"tEXt");
        png.extend_from_slice(payload);
        png.extend_from_slice(&[0, 0, 0, 0]); // dummy CRC
        // Real IEND chunk
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&[0xAE, 0x42, 0x60, 0x82]);

        let mut splitter = PngStreamSplitter::new();
        splitter.push(&png);
        let out = splitter.next_frame().expect("should extract full PNG");
        assert_eq!(out, png);
        assert!(splitter.next_frame().is_none());
    }

    #[test]
    fn gif_decode_extracts_frames_and_clamps_browser_delays() {
        let tmp_dir = std::env::temp_dir();
        let gif_path = tmp_dir.join(format!("tiledock_test_{}.gif", std::process::id()));

        {
            let file = File::create(&gif_path).expect("create temp gif");
            let mut encoder = GifEncoder::new(file);
            encoder.set_repeat(Repeat::Infinite).unwrap();

            let f1 = image::Frame::from_parts(
                image::RgbaImage::from_pixel(16, 8, image::Rgba([255, 0, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(10, 1), // < 20ms -> clamped to 80ms
            );
            let f2 = image::Frame::from_parts(
                image::RgbaImage::from_pixel(16, 8, image::Rgba([0, 0, 255, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(120, 1),
            );
            encoder.encode_frames([f1, f2]).expect("encode gif");
        }

        let decoded = decode_gif_frames(&gif_path, 8, 8, 10, None).expect("decode gif");
        let _ = std::fs::remove_file(&gif_path);

        assert_eq!(decoded.0, (16, 8));
        assert_eq!(decoded.1.len(), 2);
        // Aspect-fit 16x8 into 8x8 -> 8x4
        assert_eq!(decoded.1[0].0.width, 8);
        assert_eq!(decoded.1[0].0.height, 4);
        assert_eq!(decoded.1[0].1, 80); // clamped from 10ms
        assert_eq!(decoded.1[1].1, 120);
    }

    #[test]
    fn aspect_fit_dims_preserves_ratio_and_never_upscales() {
        assert_eq!(aspect_fit_dims(1920, 1080, 640, 640), (640, 360));
        assert_eq!(aspect_fit_dims(1080, 1920, 640, 480), (270, 480));
        assert_eq!(aspect_fit_dims(200, 100, 640, 480), (200, 100));
    }

    #[test]
    fn media_engine_static_image_and_stop_all_clean() {
        let tmp_dir = std::env::temp_dir();
        let img_path = tmp_dir.join(format!("tiledock_test_img_{}.png", std::process::id()));
        std::fs::write(&img_path, encode_tiny_png(12, 34, 56, 128, 64)).unwrap();

        let mut engine = MediaEngine::new(0);
        engine.start_preview(&img_path, ItemKind::Image, 64, true);

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut got = None;
        while Instant::now() < deadline {
            if let Some(frame) = engine.current_preview_frame() {
                got = Some(frame);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let _ = std::fs::remove_file(&img_path);

        let frame = got.expect("preview frame should decode quickly");
        assert_eq!(frame.source_dims, (128, 64));
        assert_eq!(frame.image.width, 64);
        assert_eq!(frame.image.height, 32);
        assert!(!frame.is_video);
        assert!(!frame.is_animated);

        engine.stop_all();
        assert!(engine.current_preview_frame().is_none());
        assert!(engine.current_viewer_frame().is_none());
    }

    #[test]
    fn media_engine_animated_gif_viewer_pause_and_stop() {
        let tmp_dir = std::env::temp_dir();
        let gif_path = tmp_dir.join(format!("tiledock_test_viewer_{}.gif", std::process::id()));
        {
            let file = File::create(&gif_path).expect("create temp gif");
            let mut encoder = GifEncoder::new(file);
            encoder.set_repeat(Repeat::Infinite).unwrap();
            let f1 = image::Frame::from_parts(
                image::RgbaImage::from_pixel(12, 12, image::Rgba([255, 0, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(40, 1),
            );
            let f2 = image::Frame::from_parts(
                image::RgbaImage::from_pixel(12, 12, image::Rgba([0, 255, 0, 255])),
                0,
                0,
                Delay::from_numer_denom_ms(40, 1),
            );
            encoder.encode_frames([f1, f2]).expect("encode gif");
        }

        let mut engine = MediaEngine::new(0);
        engine.start_viewer(&gif_path, ItemKind::Image, 64, 64, true);

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut got = None;
        while Instant::now() < deadline {
            if let Some(frame) = engine.current_viewer_frame() {
                got = Some(frame);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }

        let frame = got.expect("viewer gif frame should arrive");
        assert!(!frame.is_video);
        assert!(frame.is_animated);

        engine.set_viewer_paused(true);
        let paused_frame = engine.current_viewer_frame().expect("frame still present");
        assert!(paused_frame.paused);

        engine.stop_viewer();
        assert!(engine.current_viewer_frame().is_none());
        let _ = std::fs::remove_file(&gif_path);
    }

    #[test]
    fn media_engine_ffmpeg_video_decode_and_clean_stop() {
        let Some(ffmpeg) = resolve_ffmpeg_path_blocking() else {
            return;
        };

        let tmp_dir = std::env::temp_dir();
        let vid_path = tmp_dir.join(format!("tiledock_test_vid_{}.mp4", std::process::id()));
        let status = Command::new(&ffmpeg)
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=64x48:d=0.4:r=24",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&vid_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();

        if !matches!(status, Ok(s) if s.success()) {
            let _ = std::fs::remove_file(&vid_path);
            return;
        }

        let mut engine = MediaEngine::new(0);
        engine.start_preview(&vid_path, ItemKind::Video, 48, true);

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut got = None;
        while Instant::now() < deadline {
            if let Some(frame) = engine.current_preview_frame() {
                got = Some(frame);
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        let frame = got.expect("ffmpeg video preview frame should decode");
        assert!(frame.is_video);
        assert!(frame.is_animated);
        assert!(frame.ffmpeg_available);
        assert!(frame.muted);
        assert!(frame.image.width <= 48 && frame.image.height <= 48);

        engine.stop_preview();
        assert!(engine.current_preview_frame().is_none());
        // Brief pause to let child handle close before deleting temp file on Windows.
        thread::sleep(Duration::from_millis(60));
        let _ = std::fs::remove_file(&vid_path);
    }

    #[test]
    fn png_stream_splitter_caps_oversized_malformed_stream_and_recovers() {
        let mut splitter = PngStreamSplitter::new();
        let garbage = vec![0xAAu8; 4 * 1024 * 1024];
        for _ in 0..10 {
            splitter.push(&garbage);
        }
        assert!(
            splitter.buffered_len() <= MAX_SPLITTER_BUF_BYTES,
            "splitter buffer must remain bounded under malformed streams"
        );
        // After resetting on overflow, a valid PNG frame still parses cleanly.
        let png = encode_tiny_png(10, 20, 30, 8, 8);
        splitter.push(&png);
        let extracted = splitter
            .next_frame()
            .expect("valid PNG frame should still parse after malformed overflow");
        assert_eq!(extracted, png);
    }

    #[test]
    fn read_wavehdr_flags_volatile_reads_packed_flags_accurately() {
        let mut hdr = Box::new(WAVEHDR::default());
        hdr.dwFlags = WHDR_INQUEUE | WHDR_PREPARED;
        let flags = unsafe { read_wavehdr_flags_volatile(&hdr) };
        assert_eq!(flags, WHDR_INQUEUE | WHDR_PREPARED);
    }

    fn crc32_png(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                if (crc & 1) != 0 {
                    crc = (crc >> 1) ^ 0xEDB8_8320;
                } else {
                    crc >>= 1;
                }
            }
        }
        !crc
    }

    fn build_oversized_ihdr_png(width: u32, height: u32) -> Vec<u8> {
        let mut png = Vec::new();
        png.extend_from_slice(&PNG_SIGNATURE);
        let mut ihdr = Vec::with_capacity(17);
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.push(8); // bit depth
        ihdr.push(6); // RGBA
        ihdr.push(0); // compression
        ihdr.push(0); // filter
        ihdr.push(0); // interlace
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(&ihdr);
        png.extend_from_slice(&crc32_png(&ihdr).to_be_bytes());
        png.extend_from_slice(&0u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&[0xAE, 0x42, 0x60, 0x82]);
        png
    }

    #[test]
    fn image_reader_limits_reject_oversized_dimensions_and_file_size() {
        let limits = media_decode_limits();
        assert_eq!(limits.max_image_width, Some(16_384));
        assert_eq!(limits.max_image_height, Some(16_384));
        assert_eq!(limits.max_alloc, Some(64 * 1024 * 1024));

        let tmp_dir = std::env::temp_dir();
        let huge_path = tmp_dir.join(format!("tiledock_test_huge_ihdr_{}.png", std::process::id()));
        let tiny_path = tmp_dir.join(format!("tiledock_test_tiny_lim_{}.png", std::process::id()));

        // A tiny file on disk claiming 20000x20000 pixels must be rejected before allocating.
        std::fs::write(&huge_path, build_oversized_ihdr_png(20_000, 20_000)).unwrap();
        assert!(
            decode_static_image_with_max_bytes(&huge_path, MAX_STATIC_IMAGE_FILE_BYTES).is_none(),
            "oversized PNG dimensions must be rejected by ImageReader limits"
        );

        // Valid PNG succeeds under normal cap, but fails when file-size cap is exceeded.
        let valid_png = encode_tiny_png(100, 150, 200, 16, 16);
        std::fs::write(&tiny_path, &valid_png).unwrap();
        assert!(
            decode_static_image_with_max_bytes(&tiny_path, MAX_STATIC_IMAGE_FILE_BYTES).is_some()
        );
        assert!(
            decode_static_image_with_max_bytes(&tiny_path, (valid_png.len() - 1) as u64).is_none(),
            "files exceeding max_file_bytes must be rejected before decoding"
        );

        let _ = std::fs::remove_file(&huge_path);
        let _ = std::fs::remove_file(&tiny_path);
    }

    #[test]
    fn gif_decode_enforces_animation_memory_cap_and_file_size_limit() {
        let tmp_dir = std::env::temp_dir();
        let gif_path = tmp_dir.join(format!("tiledock_test_gif_cap_{}.gif", std::process::id()));

        {
            let file = File::create(&gif_path).expect("create temp gif");
            let mut encoder = GifEncoder::new(file);
            encoder.set_repeat(Repeat::Infinite).unwrap();
            let frames: Vec<image::Frame> = (0..12u8)
                .map(|i| {
                    image::Frame::from_parts(
                        image::RgbaImage::from_pixel(32, 32, image::Rgba([i * 20, 40, 200, 255])),
                        0,
                        0,
                        Delay::from_numer_denom_ms(50, 1),
                    )
                })
                .collect();
            encoder.encode_frames(frames).expect("encode gif");
        }

        // Each 32x32 RGBA frame is 4096 bytes. A 12288-byte budget must cap cleanly at 3 frames.
        let budget = 3 * 32 * 32 * 4;
        let (dims, decoded) = decode_gif_frames_with_budget(
            &gif_path,
            32,
            32,
            MAX_GIF_FRAMES,
            MAX_GIF_FILE_BYTES,
            budget,
            None,
        )
        .expect("gif decode within budget should succeed");
        assert_eq!(dims, (32, 32));
        assert_eq!(decoded.len(), 3, "decoder must stop cleanly once memory budget is reached");
        let total_bytes: usize = decoded.iter().map(|(img, _)| img.pixels.len()).sum();
        assert!(total_bytes <= budget);

        // File-size cap must reject before decoding.
        assert!(decode_gif_frames_with_budget(
            &gif_path,
            32,
            32,
            MAX_GIF_FRAMES,
            16,
            MAX_GIF_ANIMATION_MEMORY_BYTES,
            None
        )
        .is_none());

        let _ = std::fs::remove_file(&gif_path);
    }

    #[test]
    fn media_engine_stop_all_is_non_blocking_with_active_children() {
        let spawn_sleeper = || -> Option<KillOnDropChild> {
            let child = Command::new("ping")
                .args(["-n", "30", "127.0.0.1"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .ok()?;
            let job = JobObject::create_kill_on_close();
            Some(KillOnDropChild::new(child, job))
        };

        let mut engine = MediaEngine::new(0);
        if let Some(c1) = spawn_sleeper() {
            *engine.preview.video_child.lock().unwrap() = Some(c1);
        }
        if let Some(c2) = spawn_sleeper() {
            *engine.viewer.audio_child.lock().unwrap() = Some(c2);
        }

        let start = Instant::now();
        engine.stop_all();
        let elapsed = start.elapsed();

        assert!(
            elapsed < Duration::from_millis(250),
            "MediaEngine::stop_all() must be non-blocking on UI thread, took {:?}",
            elapsed
        );
        assert!(engine.current_preview_frame().is_none());
        assert!(engine.current_viewer_frame().is_none());
        assert!(engine.preview.video_child.lock().unwrap().is_none());
        assert!(engine.viewer.audio_child.lock().unwrap().is_none());
    }
}
