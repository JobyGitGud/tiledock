//! Real Windows Shell icon, image, animated GIF first-frame, and video thumbnail extractor
//! with background worker + cache.
//!
//! Owned by Builder A (`core-data-v3`).

use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use image::imageops::FilterType;
use image::{GenericImageView, ImageReader, Limits};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, RPC_E_CHANGED_MODE, SIZE, S_FALSE, S_OK};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetDIBits, GetObjectW,
    ReleaseDC, SelectObject, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
    HBITMAP, HGDIOBJ,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
    SHGFI_USEFILEATTRIBUTES, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_THUMBNAILONLY,
};

#[link(name = "shell32")]
extern "system" {
    fn SHGetFileInfoW(
        psz_path: *const u16,
        dw_file_attributes: u32,
        psfi: *mut SHFILEINFOW,
        cb_file_info: u32,
        u_flags: u32,
    ) -> usize;
}
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, DrawIconEx, GetIconInfo, DI_NORMAL, HICON, ICONINFO,
};

use crate::types::{AppConfig, ExplorerEntry, IconProvider, ItemKind, RgbaImage};

/// Maximum number of cached icon/thumbnail entries retained in memory (LRU-evicted).
pub const MAX_CACHE_ENTRIES: usize = 512;

/// Maximum image file size (32 MiB) allowed for thumbnail decoding before falling back to Shell icon.
const MAX_IMAGE_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Maximum image width/height allowed by `image::Limits` during thumbnail decoding.
const MAX_IMAGE_DIMENSION: u32 = 16_384;
/// Maximum decoder allocation (64 MiB) allowed by `image::Limits` to prevent OOM aborts.
const MAX_IMAGE_DECODE_ALLOC: u64 = 64 * 1024 * 1024;
/// Maximum HBITMAP dimension accepted from Windows Shell before rejecting as oversized.
const MAX_SHELL_BITMAP_DIM: u32 = 4096;
/// Coalescing interval for async `on_ready` UI repaint notifications during batch decodes.
const NOTIFY_COALESCE_INTERVAL: Duration = Duration::from_millis(30);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    path_lower: String,
    kind: ItemKind,
    size_px: u32,
}

impl CacheKey {
    fn new(path: &Path, kind: ItemKind, size_px: u32) -> Self {
        Self {
            path_lower: path.to_string_lossy().to_ascii_lowercase(),
            kind,
            size_px: size_px.max(1),
        }
    }
}

enum CacheEntry {
    Pending,
    Ready(Arc<RgbaImage>),
    Failed,
}

struct CacheRecord {
    entry: CacheEntry,
    last_used: u64,
}

struct CacheState {
    generation: u64,
    access_seq: u64,
    max_entries: usize,
    entries: HashMap<CacheKey, CacheRecord>,
}

impl CacheState {
    fn new(max_entries: usize) -> Self {
        Self {
            generation: 0,
            access_seq: 0,
            max_entries: max_entries.max(1),
            entries: HashMap::new(),
        }
    }

    fn next_stamp(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1);
        self.access_seq
    }

    fn insert_and_evict(&mut self, key: CacheKey, entry: CacheEntry) {
        let stamp = self.next_stamp();
        self.entries.insert(
            key,
            CacheRecord {
                entry,
                last_used: stamp,
            },
        );
        self.evict_if_needed();
    }

    fn evict_if_needed(&mut self) {
        while self.entries.len() > self.max_entries {
            // Prefer evicting the least-recently-used settled entry (`Ready`/`Failed`) so in-flight
            // `Pending` requests remain tracked when possible; fall back to oldest `Pending` if full.
            let victim = self
                .entries
                .iter()
                .filter(|(_, rec)| !matches!(rec.entry, CacheEntry::Pending))
                .min_by_key(|(_, rec)| rec.last_used)
                .or_else(|| self.entries.iter().min_by_key(|(_, rec)| rec.last_used))
                .map(|(k, _)| k.clone());

            match victim {
                Some(k) => {
                    self.entries.remove(&k);
                }
                None => break,
            }
        }
    }
}

struct WorkItem {
    generation: u64,
    key: CacheKey,
    path: PathBuf,
    kind: ItemKind,
    size_px: u32,
}

/// RAII wrapper ensuring `CoInitializeEx(COINIT_APARTMENTTHREADED)` is balanced with `CoUninitialize`.
struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_sta() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let should_uninit = hr == S_OK || hr == S_FALSE;
        // RPC_E_CHANGED_MODE means COM is already initialized on this thread with another apartment;
        // shell calls can still proceed, and we must not call CoUninitialize.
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

/// Thread-safe icon & thumbnail cache implementing `IconProvider`.
///
/// - For `ItemKind::Image`: center-cropped aspect-fill thumbnail via `image` crate (first frame for
///   animated GIFs; fallback Shell).
/// - For `ItemKind::Video`: real Shell video thumbnail via `IShellItemImageFactory::GetImage`
///   (`SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK`) center-cropped to square, falling back to
///   `SIIGBF_ICONONLY` / `SHGetFileInfoW`.
/// - For apps/shortcuts/folders/files/shell specials: `IShellItemImageFactory::GetImage` with
///   `SHGetFileInfoW` + `HICON` fallback.
/// - Invokes `on_ready` whenever an async background decode completes so the UI thread repaints.
pub struct IconCache {
    state: Arc<Mutex<CacheState>>,
    notify_pending: Arc<AtomicBool>,
    worker_tx: Option<mpsc::Sender<WorkItem>>,
}

impl IconCache {
    /// Creates an async icon cache that invokes `on_ready` when newly decoded icons become available
    /// (coalesced to at most ~1 notification per 30ms during batch decodes).
    pub fn new(on_ready: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self::new_with_capacity(on_ready, MAX_CACHE_ENTRIES)
    }

    fn new_with_capacity(on_ready: Arc<dyn Fn() + Send + Sync>, max_entries: usize) -> Self {
        let state = Arc::new(Mutex::new(CacheState::new(max_entries)));
        let notify_pending = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<WorkItem>();
        let worker_state = Arc::clone(&state);
        let worker_notify = Arc::clone(&notify_pending);

        let _ = thread::Builder::new()
            .name("tiledock-icons".to_string())
            .spawn(move || {
                let _com = ComGuard::init_sta();
                let mut last_notify: Option<Instant> = None;
                let mut batch_started: Option<Instant> = None;
                let mut queued_job: Option<WorkItem> = None;

                loop {
                    let job = if let Some(next) = queued_job.take() {
                        next
                    } else if worker_notify.load(Ordering::Acquire) {
                        let now = Instant::now();
                        let remaining = match last_notify {
                            Some(t) => NOTIFY_COALESCE_INTERVAL.saturating_sub(now.saturating_duration_since(t)),
                            None => Duration::ZERO,
                        };
                        if remaining.is_zero() {
                            if worker_notify.swap(false, Ordering::AcqRel) {
                                (on_ready)();
                                last_notify = Some(Instant::now());
                            }
                            batch_started = None;
                            continue;
                        }
                        match rx.recv_timeout(remaining) {
                            Ok(j) => j,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                if worker_notify.swap(false, Ordering::AcqRel) {
                                    (on_ready)();
                                    last_notify = Some(Instant::now());
                                }
                                batch_started = None;
                                continue;
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    } else {
                        match rx.recv() {
                            Ok(j) => j,
                            Err(_) => break,
                        }
                    };

                    // Skip stale work items from a previous `clear()` generation before touching disk/COM.
                    let is_stale = {
                        let guard = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                        guard.generation != job.generation
                    };
                    if is_stale {
                        continue;
                    }

                    let extracted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        extract_icon_or_thumbnail(&job.path, job.kind, job.size_px)
                    }))
                    .ok()
                    .flatten()
                    .map(Arc::new);

                    let decoded_ready = {
                        let mut guard = worker_state.lock().unwrap_or_else(|e| e.into_inner());
                        if guard.generation != job.generation {
                            false
                        } else {
                            match extracted {
                                Some(img) => {
                                    guard.insert_and_evict(job.key, CacheEntry::Ready(img));
                                    true
                                }
                                None => {
                                    guard.insert_and_evict(job.key, CacheEntry::Failed);
                                    false
                                }
                            }
                        }
                    };

                    if decoded_ready {
                        worker_notify.store(true, Ordering::Release);
                        let now = Instant::now();
                        if batch_started.is_none() {
                            batch_started = Some(now);
                        }

                        // Peek without blocking: if another item is already queued, keep draining
                        // until the coalescing window elapses so a burst of 40 icons coalesces cleanly.
                        match rx.try_recv() {
                            Ok(next) => {
                                queued_job = Some(next);
                                let ref_instant = last_notify.or(batch_started).unwrap_or(now);
                                if now.saturating_duration_since(ref_instant) >= NOTIFY_COALESCE_INTERVAL
                                    && worker_notify.swap(false, Ordering::AcqRel)
                                {
                                    (on_ready)();
                                    last_notify = Some(Instant::now());
                                    batch_started = None;
                                }
                            }
                            Err(mpsc::TryRecvError::Empty) => {
                                // Queue drained: notify immediately if cooldown has elapsed (0ms latency
                                // for single icons or bursts that took >= 30ms), otherwise let the
                                // recv_timeout branch above fire the trailing notification cleanly.
                                let cooldown_ok = last_notify
                                    .map(|t| now.saturating_duration_since(t) >= NOTIFY_COALESCE_INTERVAL)
                                    .unwrap_or(true);
                                if cooldown_ok && worker_notify.swap(false, Ordering::AcqRel) {
                                    (on_ready)();
                                    last_notify = Some(Instant::now());
                                    batch_started = None;
                                }
                            }
                            Err(mpsc::TryRecvError::Disconnected) => {
                                if worker_notify.swap(false, Ordering::AcqRel) {
                                    (on_ready)();
                                }
                                break;
                            }
                        }
                    }
                }
            });

        Self {
            state,
            notify_pending,
            worker_tx: Some(tx),
        }
    }

    /// Creates a cache suitable for deterministic synchronous `--snapshot` rendering.
    pub fn new_sync() -> Self {
        Self::new_sync_with_capacity(MAX_CACHE_ENTRIES)
    }

    fn new_sync_with_capacity(max_entries: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(CacheState::new(max_entries))),
            notify_pending: Arc::new(AtomicBool::new(false)),
            worker_tx: None,
        }
    }

    /// Enqueues background fetches for all 2×2 tile previews and panel items in `config`.
    /// If created with `new_sync()`, loads them synchronously instead.
    pub fn prefetch_config(&self, config: &AppConfig, preview_size_px: u32, item_size_px: u32) {
        if self.worker_tx.is_none() {
            self.preload_config_sync(config, &[preview_size_px, item_size_px]);
            return;
        }

        // Priority 1: first 4 items of each category across all bars at preview size so dock tiles populate immediately.
        for (_, _, cat) in config.all_categories() {
            for item in cat.items.iter().take(4) {
                let _ = self.get(&item.path, item.kind, preview_size_px);
            }
        }
        // Priority 2: all items across all bars at panel item size.
        for (_, _, cat) in config.all_categories() {
            for item in &cat.items {
                let _ = self.get(&item.path, item.kind, item_size_px);
            }
        }
    }

    /// Synchronously decodes and caches every item in `config` for every requested size in `sizes`.
    /// Intended for `--snapshot` so PNG previews contain 100% real Windows icons and thumbnails.
    pub fn preload_config_sync(&self, config: &AppConfig, sizes: &[u32]) {
        let _com = ComGuard::init_sta();
        let mut unique_sizes = Vec::new();
        let mut seen_sizes = HashSet::new();
        for &s in sizes {
            let clamped = s.max(1);
            if seen_sizes.insert(clamped) {
                unique_sizes.push(clamped);
            }
        }

        for (_, _, cat) in config.all_categories() {
            for item in &cat.items {
                for &sz in &unique_sizes {
                    let _ = self.load_sync(&item.path, item.kind, sz);
                }
            }
        }
    }

    /// Queues uncached `ExplorerEntry` items on the async icon worker thread.
    /// If created with `new_sync()`, loads them synchronously instead.
    pub fn prefetch_entries(&self, entries: &[ExplorerEntry], size_px: u32) {
        let size_px = size_px.max(1);
        if self.worker_tx.is_none() {
            self.preload_entries_sync(entries, size_px);
            return;
        }
        for entry in entries {
            let _ = self.get(&entry.path, entry.kind, size_px);
        }
    }

    /// Synchronously decodes and caches every `ExplorerEntry` at `size_px`
    /// for deterministic snapshot rendering.
    pub fn preload_entries_sync(&self, entries: &[ExplorerEntry], size_px: u32) {
        let _com = ComGuard::init_sta();
        let size_px = size_px.max(1);
        for entry in entries {
            let _ = self.load_sync(&entry.path, entry.kind, size_px);
        }
    }

    /// Synchronously decodes (and caches) a single icon or thumbnail.
    pub fn load_sync(&self, path: &Path, kind: ItemKind, size_px: u32) -> Option<Arc<RgbaImage>> {
        let size_px = size_px.max(1);
        let key = CacheKey::new(path, kind, size_px);

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let stamp = guard.next_stamp();
            if let Some(rec) = guard.entries.get_mut(&key) {
                if let CacheEntry::Ready(img) = &rec.entry {
                    rec.last_used = stamp;
                    return Some(Arc::clone(img));
                }
            }
        }

        let _com = ComGuard::init_sta();
        let extracted = extract_icon_or_thumbnail(path, kind, size_px).map(Arc::new);

        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match &extracted {
            Some(img) => {
                guard.insert_and_evict(key, CacheEntry::Ready(Arc::clone(img)));
            }
            None => {
                guard.insert_and_evict(key, CacheEntry::Failed);
            }
        }
        extracted
    }

    /// Clears cached entries (e.g. on config reload or DPI change).
    pub fn clear(&self) {
        self.notify_pending.store(false, Ordering::Release);
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.generation = guard.generation.wrapping_add(1);
        guard.access_seq = 0;
        guard.entries.clear();
    }
}

impl IconProvider for IconCache {
    fn get(&self, path: &Path, kind: ItemKind, size_px: u32) -> Option<Arc<RgbaImage>> {
        let size_px = size_px.max(1);
        let key = CacheKey::new(path, kind, size_px);

        let job = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let stamp = guard.next_stamp();
            if let Some(rec) = guard.entries.get_mut(&key) {
                rec.last_used = stamp;
                return match &rec.entry {
                    CacheEntry::Ready(img) => Some(Arc::clone(img)),
                    CacheEntry::Pending | CacheEntry::Failed => None,
                };
            }
            if self.worker_tx.is_none() {
                return None;
            }
            let generation = guard.generation;
            guard.insert_and_evict(key.clone(), CacheEntry::Pending);
            WorkItem {
                generation,
                key,
                path: path.to_path_buf(),
                kind,
                size_px,
            }
        };

        if let Some(tx) = &self.worker_tx {
            let _ = tx.send(job);
        }
        None
    }
}

fn extract_icon_or_thumbnail(path: &Path, kind: ItemKind, size_px: u32) -> Option<RgbaImage> {
    let size_px = size_px.max(1);
    match kind {
        ItemKind::Image => {
            if let Some(thumb) = decode_image_thumbnail(path, size_px) {
                return Some(thumb);
            }
        }
        ItemKind::Video => {
            if let Some(thumb) = extract_windows_video_thumbnail(path, size_px) {
                return Some(thumb);
            }
        }
        _ => {}
    }
    extract_windows_shell_icon(path, kind, size_px)
}

/// Decodes an image file (including first frame of animated `.gif`), center-crops to square,
/// and resizes smoothly to `size_px × size_px` RGBA.
///
/// Enforces a 32 MiB file size cap and strict `image::Limits` (`16384×16384` max dimensions,
/// `64 MiB` max decode allocation) so malformed or huge images return `None` cleanly instead
/// of risking a Rust OOM abort.
fn decode_image_thumbnail(path: &Path, size_px: u32) -> Option<RgbaImage> {
    let size_px = size_px.clamp(1, 2048);
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_FILE_BYTES {
        return None;
    }

    let mut reader = ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_DECODE_ALLOC);
    reader.limits(limits);

    let dyn_img = reader.decode().ok()?;
    let (w, h) = dyn_img.dimensions();
    if w == 0 || h == 0 || w > MAX_IMAGE_DIMENSION || h > MAX_IMAGE_DIMENSION {
        return None;
    }

    let side = w.min(h);
    let crop_x = (w - side) / 2;
    let crop_y = (h - side) / 2;
    let square = dyn_img.crop_imm(crop_x, crop_y, side, side);
    let resized = square.resize_exact(size_px, size_px, FilterType::Lanczos3);
    let rgba = resized.to_rgba8();

    Some(RgbaImage {
        width: size_px,
        height: size_px,
        pixels: rgba.into_raw(),
    })
}

/// Center-crops a straight-RGBA buffer to a square and resizes smoothly to `target_px × target_px`.
/// Preserves aspect ratio for widescreen/portrait video thumbnails returned by Windows Shell.
fn crop_square_and_resize_rgba(img: RgbaImage, target_px: u32) -> RgbaImage {
    let target_px = target_px.max(1);
    if img.width == target_px && img.height == target_px {
        return img;
    }
    if let Some(buf) = image::RgbaImage::from_raw(img.width, img.height, img.pixels) {
        let side = img.width.min(img.height).max(1);
        let crop_x = (img.width.saturating_sub(side)) / 2;
        let crop_y = (img.height.saturating_sub(side)) / 2;
        let cropped = image::imageops::crop_imm(&buf, crop_x, crop_y, side, side).to_image();
        let resized = if side == target_px {
            cropped
        } else {
            image::imageops::resize(&cropped, target_px, target_px, FilterType::Lanczos3)
        };
        RgbaImage {
            width: target_px,
            height: target_px,
            pixels: resized.into_raw(),
        }
    } else {
        RgbaImage {
            width: target_px,
            height: target_px,
            pixels: vec![0u8; (target_px as usize) * (target_px as usize) * 4],
        }
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16()
        .filter(|&u| u != 0)
        .chain(std::iter::once(0))
        .collect()
}

fn path_to_wide_null(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .filter(|&u| u != 0)
        .chain(std::iter::once(0))
        .collect()
}

/// Resizes a straight-RGBA buffer to `target_px × target_px` smoothly if dimensions differ.
fn resize_rgba_if_needed(img: RgbaImage, target_px: u32) -> RgbaImage {
    if img.width == target_px && img.height == target_px {
        return img;
    }
    if let Some(buf) = image::RgbaImage::from_raw(img.width, img.height, img.pixels) {
        let resized = image::imageops::resize(&buf, target_px, target_px, FilterType::Lanczos3);
        RgbaImage {
            width: target_px,
            height: target_px,
            pixels: resized.into_raw(),
        }
    } else {
        RgbaImage {
            width: target_px,
            height: target_px,
            pixels: vec![0u8; (target_px as usize) * (target_px as usize) * 4],
        }
    }
}

/// Converts a 32bpp top-down BGRA buffer to straight RGBA.
/// Returns `None` if all pixels are completely zero (blank) or if all alpha bytes are 0
/// while RGB is non-zero (so caller can distinguish legacy no-alpha bitmaps).
enum BgraConversion {
    Valid(Vec<u8>),
    LegacyAllZeroAlpha(Vec<u8>),
    CompletelyEmpty,
}

fn convert_bgra_to_straight_rgba(bgra: &[u8]) -> BgraConversion {
    let mut any_non_zero_alpha = false;
    let mut any_non_zero_rgb = false;
    let mut looks_straight = false;

    for px in bgra.chunks_exact(4) {
        let b = px[0];
        let g = px[1];
        let r = px[2];
        let a = px[3];
        if a != 0 {
            any_non_zero_alpha = true;
            if r > a || g > a || b > a {
                looks_straight = true;
            }
        }
        if (r | g | b) != 0 {
            any_non_zero_rgb = true;
        }
    }

    if !any_non_zero_alpha && !any_non_zero_rgb {
        return BgraConversion::CompletelyEmpty;
    }

    let mut out = vec![0u8; bgra.len()];
    if !any_non_zero_alpha {
        // Legacy 24/32-bit RGB bitmap without an alpha channel.
        for (src, dst) in bgra.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        }
        return BgraConversion::LegacyAllZeroAlpha(out);
    }

    for (src, dst) in bgra.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
        let b = src[0];
        let g = src[1];
        let r = src[2];
        let a = src[3];
        if a == 0 {
            dst.copy_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 || looks_straight {
            dst[0] = r;
            dst[1] = g;
            dst[2] = b;
            dst[3] = a;
        } else {
            // Unpremultiply PARGB -> straight RGBA
            let af = a as f32 / 255.0;
            dst[0] = (r as f32 / af).round().clamp(0.0, 255.0) as u8;
            dst[1] = (g as f32 / af).round().clamp(0.0, 255.0) as u8;
            dst[2] = (b as f32 / af).round().clamp(0.0, 255.0) as u8;
            dst[3] = a;
        }
    }

    BgraConversion::Valid(out)
}

unsafe fn read_hbitmap_bgra(hbitmap: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    if hbitmap.0.is_null() {
        return None;
    }

    let mut bm = BITMAP::default();
    let got = GetObjectW(
        HGDIOBJ(hbitmap.0),
        size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut BITMAP as *mut _),
    );
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight == 0 {
        return None;
    }

    let w = bm.bmWidth as u32;
    let h = bm.bmHeight.unsigned_abs();
    if w == 0 || h == 0 || w > MAX_SHELL_BITMAP_DIM || h > MAX_SHELL_BITMAP_DIM {
        return None;
    }

    let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;

    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: -(h as i32), // top-down DIB
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };

    let mut buf = vec![0u8; byte_len];
    let screen_dc = GetDC(HWND(std::ptr::null_mut()));
    if screen_dc.0.is_null() {
        return None;
    }
    let lines = GetDIBits(
        screen_dc,
        hbitmap,
        0,
        h,
        Some(buf.as_mut_ptr() as *mut _),
        &mut bmi,
        DIB_RGB_COLORS,
    );
    let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);

    if lines == 0 {
        return None;
    }
    Some((w, h, buf))
}

/// Primary extractor: `IShellItemImageFactory::GetImage(SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)`.
fn extract_via_shell_item_image_factory(
    parsing_name: &str,
    size_px: u32,
) -> Option<(RgbaImage, bool)> {
    let wide = to_wide_null(parsing_name);
    let req = size_px.max(32) as i32;

    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let hbitmap = factory
            .GetImage(
                SIZE { cx: req, cy: req },
                SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;

        let read_res = read_hbitmap_bgra(hbitmap);
        let _ = DeleteObject(HGDIOBJ(hbitmap.0));

        let (w, h, bgra) = read_res?;
        match convert_bgra_to_straight_rgba(&bgra) {
            BgraConversion::Valid(rgba) => {
                let img = resize_rgba_if_needed(
                    RgbaImage {
                        width: w,
                        height: h,
                        pixels: rgba,
                    },
                    size_px,
                );
                Some((img, false))
            }
            BgraConversion::LegacyAllZeroAlpha(rgba) => {
                let img = resize_rgba_if_needed(
                    RgbaImage {
                        width: w,
                        height: h,
                        pixels: rgba,
                    },
                    size_px,
                );
                // Flag as legacy-no-alpha so caller can prefer HICON mask transparency if available
                Some((img, true))
            }
            BgraConversion::CompletelyEmpty => None,
        }
    }
}

/// Converts a Win32 `HICON` to straight RGBA, preserving alpha for both 32-bit ARGB icons
/// and legacy color+mask icons.
unsafe fn hicon_to_rgba(hicon: HICON, size_px: u32) -> Option<RgbaImage> {
    if hicon.0.is_null() {
        return None;
    }

    let mut info = ICONINFO::default();
    if GetIconInfo(hicon, &mut info).is_ok() {
        let color_res = if !info.hbmColor.0.is_null() {
            read_hbitmap_bgra(info.hbmColor)
        } else {
            None
        };
        let mask_res = if !info.hbmMask.0.is_null() {
            read_hbitmap_bgra(info.hbmMask)
        } else {
            None
        };

        if !info.hbmColor.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(info.hbmColor.0));
        }
        if !info.hbmMask.0.is_null() {
            let _ = DeleteObject(HGDIOBJ(info.hbmMask.0));
        }

        if let Some((w, h, color_bgra)) = color_res {
            match convert_bgra_to_straight_rgba(&color_bgra) {
                BgraConversion::Valid(rgba) => {
                    return Some(resize_rgba_if_needed(
                        RgbaImage {
                            width: w,
                            height: h,
                            pixels: rgba,
                        },
                        size_px,
                    ));
                }
                BgraConversion::LegacyAllZeroAlpha(mut rgba) => {
                    // Apply monochrome AND mask: white (0xFF) = transparent, black (0x00) = opaque
                    if let Some((mw, mh, mask_bgra)) = mask_res {
                        if mw == w && mh >= h {
                            for (dst, mask_px) in rgba
                                .chunks_exact_mut(4)
                                .zip(mask_bgra.chunks_exact(4))
                            {
                                let transparent = (mask_px[0] | mask_px[1] | mask_px[2]) != 0;
                                if transparent {
                                    dst.copy_from_slice(&[0, 0, 0, 0]);
                                } else {
                                    dst[3] = 255;
                                }
                            }
                        }
                    }
                    return Some(resize_rgba_if_needed(
                        RgbaImage {
                            width: w,
                            height: h,
                            pixels: rgba,
                        },
                        size_px,
                    ));
                }
                BgraConversion::CompletelyEmpty => {}
            }
        }
    }

    // Fallback: DrawIconEx into a fresh 32bpp DIB section.
    let draw_sz = size_px.clamp(32, 2048);
    let screen_dc = GetDC(HWND(std::ptr::null_mut()));
    if screen_dc.0.is_null() {
        return None;
    }
    let mem_dc = CreateCompatibleDC(screen_dc);
    let _ = ReleaseDC(HWND(std::ptr::null_mut()), screen_dc);
    if mem_dc.0.is_null() {
        return None;
    }

    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: draw_sz as i32,
        biHeight: -(draw_sz as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };

    let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0).ok();
    let Some(hbm) = dib else {
        let _ = DeleteDC(mem_dc);
        return None;
    };
    if bits_ptr.is_null() {
        let _ = DeleteObject(HGDIOBJ(hbm.0));
        let _ = DeleteDC(mem_dc);
        return None;
    }

    let byte_len = (draw_sz as usize) * (draw_sz as usize) * 4;
    std::ptr::write_bytes(bits_ptr as *mut u8, 0, byte_len);

    let old = SelectObject(mem_dc, HGDIOBJ(hbm.0));
    let drew = DrawIconEx(
        mem_dc,
        0,
        0,
        hicon,
        draw_sz as i32,
        draw_sz as i32,
        0,
        None,
        DI_NORMAL,
    )
    .is_ok();
    let _ = SelectObject(mem_dc, old);

    let bgra = if drew {
        std::slice::from_raw_parts(bits_ptr as *const u8, byte_len).to_vec()
    } else {
        Vec::new()
    };

    let _ = DeleteObject(HGDIOBJ(hbm.0));
    let _ = DeleteDC(mem_dc);

    if bgra.is_empty() {
        return None;
    }

    match convert_bgra_to_straight_rgba(&bgra) {
        BgraConversion::Valid(rgba) | BgraConversion::LegacyAllZeroAlpha(rgba) => {
            Some(resize_rgba_if_needed(
                RgbaImage {
                    width: draw_sz,
                    height: draw_sz,
                    pixels: rgba,
                },
                size_px,
            ))
        }
        BgraConversion::CompletelyEmpty => None,
    }
}

/// Fallback extractor via `SHGetFileInfoW(SHGFI_ICON | SHGFI_LARGEICON)`.
fn extract_via_shgetfileinfo(path: &Path, size_px: u32, use_file_attributes: bool) -> Option<RgbaImage> {
    let wide = path_to_wide_null(path);
    let mut flags = SHGFI_ICON | SHGFI_LARGEICON;
    if use_file_attributes {
        flags |= SHGFI_USEFILEATTRIBUTES;
    }

    unsafe {
        let mut sfi = SHFILEINFOW::default();
        let res = SHGetFileInfoW(
            wide.as_ptr(),
            0,
            &mut sfi,
            size_of::<SHFILEINFOW>() as u32,
            flags.0,
        );
        if res == 0 || sfi.hIcon.0.is_null() {
            return None;
        }
        let img = hicon_to_rgba(sfi.hIcon, size_px);
        let _ = DestroyIcon(sfi.hIcon);
        img
    }
}

static SHELL_ICON_LOCK: Mutex<()> = Mutex::new(());

/// Extracts a real video frame thumbnail via Windows Shell
/// (`IShellItemImageFactory::GetImage(SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK)`),
/// center-cropped to square so widescreen video thumbnails are never distorted.
fn extract_windows_video_thumbnail(path: &Path, size_px: u32) -> Option<RgbaImage> {
    if !path.exists() {
        return None;
    }
    let _shell_guard = SHELL_ICON_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let wide = path_to_wide_null(path);
    // Request a slightly larger thumbnail so widescreen aspect-fill center crop remains sharp.
    let req = size_px.max(96) as i32;

    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let hbitmap = factory
            .GetImage(
                SIZE { cx: req, cy: req },
                SIIGBF_THUMBNAILONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;

        let read_res = read_hbitmap_bgra(hbitmap);
        let _ = DeleteObject(HGDIOBJ(hbitmap.0));

        let (w, h, bgra) = read_res?;
        match convert_bgra_to_straight_rgba(&bgra) {
            BgraConversion::Valid(rgba) | BgraConversion::LegacyAllZeroAlpha(rgba) => {
                Some(crop_square_and_resize_rgba(
                    RgbaImage {
                        width: w,
                        height: h,
                        pixels: rgba,
                    },
                    size_px,
                ))
            }
            BgraConversion::CompletelyEmpty => None,
        }
    }
}

fn extract_windows_shell_icon(path: &Path, kind: ItemKind, size_px: u32) -> Option<RgbaImage> {
    // Windows Shell's per-process icon cache / image list initialization is not thread-safe
    // when invoked concurrently across multiple STA threads; serialize shell extraction.
    let _shell_guard = SHELL_ICON_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let raw = path.to_string_lossy();
    let mut candidates: Vec<String> = vec![raw.to_string()];

    // Provide CLSID fallback for Recycle Bin if `shell:RecycleBinFolder` fails to parse.
    if kind == ItemKind::ShellSpecial
        && raw.eq_ignore_ascii_case("shell:RecycleBinFolder")
    {
        candidates.push("shell:::{645FF040-5081-101B-9F08-00AA002F954E}".to_string());
        candidates.push("::{645FF040-5081-101B-9F08-00AA002F954E}".to_string());
    }

    let mut legacy_fallback: Option<RgbaImage> = None;

    for candidate in &candidates {
        if let Some((img, is_legacy)) = extract_via_shell_item_image_factory(candidate, size_px) {
            if !is_legacy {
                return Some(img);
            }
            if legacy_fallback.is_none() {
                legacy_fallback = Some(img);
            }
        }
    }

    // Fallback: SHGetFileInfoW (handles `.url`, legacy mask icons, or shell objects cleanly)
    if let Some(img) = extract_via_shgetfileinfo(path, size_px, false) {
        return Some(img);
    }

    if kind != ItemKind::ShellSpecial {
        if let Some(img) = extract_via_shgetfileinfo(path, size_px, true) {
            return Some(img);
        }
    }

    legacy_fallback
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::list_directory_entries;
    use crate::config::build_demo_workspace;
    use image::{ImageBuffer, ImageFormat, Rgba};
    use std::fs;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    static ICON_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn make_temp_dir(label: &str) -> PathBuf {
        let seq = ICON_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tiledock-icons-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_test_image(path: &Path, fmt: ImageFormat, w: u32, h: u32) {
        let img = ImageBuffer::from_fn(w, h, |x, y| {
            let r = ((x * 255) / w.max(1)) as u8;
            let g = ((y * 255) / h.max(1)) as u8;
            let b = 180u8;
            Rgba([r, g, b, 255])
        });
        if fmt == ImageFormat::Jpeg {
            let rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
            rgb.save_with_format(path, fmt).unwrap();
        } else {
            img.save_with_format(path, fmt).unwrap();
        }
    }

    fn has_visible_pixels(img: &RgbaImage) -> bool {
        img.pixels
            .chunks_exact(4)
            .any(|px| px[3] > 0 && (px[0] > 0 || px[1] > 0 || px[2] > 0))
    }

    #[test]
    fn extracts_real_image_thumbnails_from_generated_png_jpg_and_bmp() {
        let tmp = make_temp_dir("thumbs");
        let png_path = tmp.join("sample_wide.png");
        let jpg_path = tmp.join("sample_tall.jpg");
        let bmp_path = tmp.join("sample_sq.bmp");

        write_test_image(&png_path, ImageFormat::Png, 160, 96);
        write_test_image(&jpg_path, ImageFormat::Jpeg, 80, 140);
        write_test_image(&bmp_path, ImageFormat::Bmp, 64, 64);

        let cache = IconCache::new_sync();
        for p in [&png_path, &jpg_path, &bmp_path] {
            let img = cache
                .load_sync(p, ItemKind::Image, 64)
                .unwrap_or_else(|| panic!("failed to decode thumbnail for {}", p.display()));
            assert_eq!(img.width, 64);
            assert_eq!(img.height, 64);
            assert_eq!(img.pixels.len(), 64 * 64 * 4);
            assert!(
                has_visible_pixels(&img),
                "thumbnail blank for {}",
                p.display()
            );
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn extracts_real_shell_icons_for_exe_url_folder_and_recycle_bin() {
        let tmp = make_temp_dir("shell");
        let sub_folder = tmp.join("SampleFolder");
        fs::create_dir_all(&sub_folder).unwrap();
        let url_file = tmp.join("Example.url");
        fs::write(&url_file, "[InternetShortcut]\r\nURL=https://example.com\r\n").unwrap();

        let cache = IconCache::new_sync();
        let samples = [
            (PathBuf::from(r"C:\Windows\notepad.exe"), ItemKind::App),
            (PathBuf::from(r"C:\Windows\explorer.exe"), ItemKind::App),
            (url_file.clone(), ItemKind::Url),
            (sub_folder.clone(), ItemKind::Folder),
            (
                PathBuf::from("shell:RecycleBinFolder"),
                ItemKind::ShellSpecial,
            ),
        ];

        for (p, kind) in samples {
            let img = cache
                .load_sync(&p, kind, 48)
                .unwrap_or_else(|| panic!("failed to extract icon for {}", p.display()));
            assert_eq!(img.width, 48);
            assert_eq!(img.height, 48);
            assert_eq!(img.pixels.len(), 48 * 48 * 4);
            assert!(has_visible_pixels(&img), "icon blank for {}", p.display());
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn preload_config_sync_populates_all_demo_workspace_items() {
        let tmp = make_temp_dir("demo-preload");
        let cfg = build_demo_workspace(&tmp).unwrap();
        let cache = IconCache::new_sync();
        cache.preload_config_sync(&cfg, &[24, 48]);

        let mut loaded = 0usize;
        let mut total = 0usize;
        for (_, _, cat) in cfg.all_categories() {
            for item in &cat.items {
                total += 1;
                if let Some(img) = cache.get(&item.path, item.kind, 48) {
                    assert_eq!(img.width, 48);
                    assert_eq!(img.height, 48);
                    assert!(
                        has_visible_pixels(&img),
                        "blank 48px icon for {}",
                        item.path.display()
                    );
                    loaded += 1;
                }
                assert!(
                    cache.get(&item.path, item.kind, 24).is_some(),
                    "missing 24px preview for {}",
                    item.path.display()
                );
            }
        }
        assert_eq!(
            loaded, total,
            "every demo workspace item should extract an icon/thumbnail"
        );

        // Verify the multi-frame demo animated GIF decoded its first frame cleanly
        let gif_path = tmp.join("Photos").join("Pulse_Wave.gif");
        let gif_thumb = cache
            .get(&gif_path, ItemKind::Image, 48)
            .expect("animated GIF thumbnail should be preloaded");
        assert_eq!(gif_thumb.width, 48);
        assert_eq!(gif_thumb.height, 48);
        assert!(has_visible_pixels(&gif_thumb));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn video_kind_falls_back_cleanly_to_shell_icon_and_square_crops_widescreen() {
        let tmp = make_temp_dir("video");
        let video_placeholder = tmp.join("SampleClip.mp4");
        fs::write(&video_placeholder, b"not-a-real-mp4-stream").unwrap();

        // Invalid video bytes cannot produce a Shell thumbnail, so it must fall back cleanly to Shell icon.
        let cache = IconCache::new_sync();
        let icon = cache
            .load_sync(&video_placeholder, ItemKind::Video, 48)
            .expect("video fallback icon should succeed");
        assert_eq!(icon.width, 48);
        assert_eq!(icon.height, 48);
        assert!(has_visible_pixels(&icon));

        // Verify widescreen center-crop preserves center pixels cleanly without squashing.
        let mut wide_pixels = vec![0u8; 160 * 80 * 4];
        for y in 0..80usize {
            for x in 0..160usize {
                let idx = (y * 160 + x) * 4;
                // Center 80x80 square is bright teal; left/right wings are dark red.
                if (40..120).contains(&x) {
                    wide_pixels[idx..idx + 4].copy_from_slice(&[20, 220, 200, 255]);
                } else {
                    wide_pixels[idx..idx + 4].copy_from_slice(&[220, 20, 20, 255]);
                }
            }
        }
        let cropped = crop_square_and_resize_rgba(
            RgbaImage {
                width: 160,
                height: 80,
                pixels: wide_pixels,
            },
            48,
        );
        assert_eq!(cropped.width, 48);
        assert_eq!(cropped.height, 48);
        // Every pixel inside the center-cropped square should be bright teal (G > 180, R < 60)
        let center_px = &cropped.pixels[(24 * 48 + 24) * 4..(24 * 48 + 24) * 4 + 4];
        assert!(center_px[1] > 180 && center_px[0] < 60);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn preload_and_prefetch_explorer_entries() {
        let tmp = make_temp_dir("entries");
        fs::create_dir_all(tmp.join("Subfolder")).unwrap();
        write_test_image(&tmp.join("Artwork.png"), ImageFormat::Png, 96, 96);
        fs::write(tmp.join("notes.txt"), b"hello").unwrap();

        let entries = list_directory_entries(&tmp).unwrap();
        assert_eq!(entries.len(), 3);

        // Synchronous preload populates every explorer entry immediately
        let sync_cache = IconCache::new_sync();
        sync_cache.preload_entries_sync(&entries, 48);
        for entry in &entries {
            let img = sync_cache
                .get(&entry.path, entry.kind, 48)
                .unwrap_or_else(|| panic!("missing sync entry icon for {}", entry.name));
            assert_eq!(img.width, 48);
            assert_eq!(img.height, 48);
            assert!(has_visible_pixels(&img));
        }

        // Async prefetch queues every entry and populates cache on background thread
        let ready_count = Arc::new(AtomicUsize::new(0));
        let ready_clone = Arc::clone(&ready_count);
        let async_cache = IconCache::new(Arc::new(move || {
            ready_clone.fetch_add(1, Ordering::SeqCst);
        }));
        async_cache.prefetch_entries(&entries, 48);

        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if entries
                .iter()
                .all(|e| async_cache.get(&e.path, e.kind, 48).is_some())
            {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        for entry in &entries {
            let img = async_cache
                .get(&entry.path, entry.kind, 48)
                .unwrap_or_else(|| panic!("missing async entry icon for {}", entry.name));
            assert_eq!(img.width, 48);
            assert_eq!(img.height, 48);
        }
        assert!(ready_count.load(Ordering::SeqCst) >= 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn async_icon_cache_triggers_on_ready_and_serves_cached_image() {
        let ready_count = Arc::new(AtomicUsize::new(0));
        let ready_clone = Arc::clone(&ready_count);
        let cache = IconCache::new(Arc::new(move || {
            ready_clone.fetch_add(1, Ordering::SeqCst);
        }));

        let target = Path::new(r"C:\Windows\notepad.exe");
        assert!(cache.get(target, ItemKind::App, 48).is_none());

        let start = Instant::now();
        let mut found = None;
        while start.elapsed() < Duration::from_secs(5) {
            if let Some(img) = cache.get(target, ItemKind::App, 48) {
                found = Some(img);
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        let img = found.expect("async icon should load within 5s");
        assert_eq!(img.width, 48);
        assert!(ready_count.load(Ordering::SeqCst) >= 1);

        cache.clear();
        assert!(cache.get(target, ItemKind::App, 48).is_none());
    }

    fn dummy_rgba(tag: u8) -> Arc<RgbaImage> {
        Arc::new(RgbaImage {
            width: 2,
            height: 2,
            pixels: vec![tag; 16],
        })
    }

    fn crc32_ieee(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &byte in data {
            crc ^= byte as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn write_png_header_with_dimensions(path: &Path, width: u32, height: u32) {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let mut ihdr = Vec::with_capacity(17);
        ihdr.extend_from_slice(b"IHDR");
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA, deflate, standard filter, non-interlaced
        let crc = crc32_ieee(&ihdr);
        bytes.extend_from_slice(&(13u32).to_be_bytes());
        bytes.extend_from_slice(&ihdr);
        bytes.extend_from_slice(&crc.to_be_bytes());
        // Minimal IEND chunk
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(b"IEND");
        bytes.extend_from_slice(&crc32_ieee(b"IEND").to_be_bytes());
        fs::write(path, bytes).unwrap();
    }

    #[test]
    fn bounded_lru_cache_evicts_least_recently_used_and_caps_at_512() {
        // 1. Verify exact LRU eviction order with a small 3-entry capacity.
        let small = IconCache::new_sync_with_capacity(3);
        let p_a = PathBuf::from(r"C:\Virtual\a.png");
        let p_b = PathBuf::from(r"C:\Virtual\b.png");
        let p_c = PathBuf::from(r"C:\Virtual\c.png");
        let p_d = PathBuf::from(r"C:\Virtual\d.png");

        {
            let mut st = small.state.lock().unwrap();
            st.insert_and_evict(
                CacheKey::new(&p_a, ItemKind::Image, 48),
                CacheEntry::Ready(dummy_rgba(1)),
            );
            st.insert_and_evict(
                CacheKey::new(&p_b, ItemKind::Image, 48),
                CacheEntry::Ready(dummy_rgba(2)),
            );
            st.insert_and_evict(
                CacheKey::new(&p_c, ItemKind::Image, 48),
                CacheEntry::Ready(dummy_rgba(3)),
            );
        }

        // Touch A via `get` so B becomes the least-recently-used entry.
        assert_eq!(small.get(&p_a, ItemKind::Image, 48).unwrap().pixels[0], 1);

        {
            let mut st = small.state.lock().unwrap();
            st.insert_and_evict(
                CacheKey::new(&p_d, ItemKind::Image, 48),
                CacheEntry::Ready(dummy_rgba(4)),
            );
            assert_eq!(st.entries.len(), 3);
        }

        assert!(small.get(&p_a, ItemKind::Image, 48).is_some(), "recently touched A must stay");
        assert!(small.get(&p_b, ItemKind::Image, 48).is_none(), "oldest B must be evicted");
        assert!(small.get(&p_c, ItemKind::Image, 48).is_some(), "C must stay");
        assert!(small.get(&p_d, ItemKind::Image, 48).is_some(), "newly inserted D must stay");

        // 2. Verify default `MAX_CACHE_ENTRIES` (512) hard cap across 650 unique paths.
        let bounded = IconCache::new_sync();
        {
            let mut st = bounded.state.lock().unwrap();
            for i in 0..650usize {
                let p = PathBuf::from(format!(r"C:\Virtual\img_{i:04}.png"));
                st.insert_and_evict(
                    CacheKey::new(&p, ItemKind::Image, 48),
                    CacheEntry::Ready(dummy_rgba((i % 251) as u8)),
                );
            }
            assert_eq!(st.entries.len(), MAX_CACHE_ENTRIES);
        }
        // Oldest entry (0) must have been evicted; newest entry (649) must remain.
        assert!(bounded
            .get(Path::new(r"C:\Virtual\img_0000.png"), ItemKind::Image, 48)
            .is_none());
        assert!(bounded
            .get(Path::new(r"C:\Virtual\img_0649.png"), ItemKind::Image, 48)
            .is_some());
    }

    #[test]
    fn decode_image_thumbnail_rejects_oversized_huge_dimension_and_malformed_files() {
        let tmp = make_temp_dir("limits");

        // 1. Malformed / garbage PNG bytes
        let corrupt_png = tmp.join("corrupt.png");
        fs::write(&corrupt_png, b"\x89PNG\r\n\x1a\nnot-valid-chunks-at-all").unwrap();
        assert!(decode_image_thumbnail(&corrupt_png, 48).is_none());

        // 2. Empty 0-byte file
        let empty_png = tmp.join("empty.png");
        fs::write(&empty_png, b"").unwrap();
        assert!(decode_image_thumbnail(&empty_png, 48).is_none());

        // 3. Oversized file (> 32 MiB cap)
        let huge_file = tmp.join("huge_33mib.png");
        let f = fs::File::create(&huge_file).unwrap();
        f.set_len(MAX_IMAGE_FILE_BYTES + 1024 * 1024).unwrap();
        drop(f);
        assert!(decode_image_thumbnail(&huge_file, 48).is_none());

        // 4. Dimension bomb PNG header (20000x20000 > 16384 limit and > 64 MiB alloc limit)
        let bomb_png = tmp.join("bomb_20k.png");
        write_png_header_with_dimensions(&bomb_png, 20_000, 20_000);
        assert!(decode_image_thumbnail(&bomb_png, 48).is_none());

        // 5. Within 16384x16384 dimension limit (10000x10000 RGBA = 400 MiB) > 64 MiB alloc limit
        let alloc_bomb_png = tmp.join("bomb_10k.png");
        write_png_header_with_dimensions(&alloc_bomb_png, 10_000, 10_000);
        assert!(decode_image_thumbnail(&alloc_bomb_png, 48).is_none());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn async_batch_coalesces_on_ready_notifications() {
        let tmp = make_temp_dir("coalesce");
        let mut entries = Vec::new();
        for i in 0..24usize {
            let p = tmp.join(format!("tile_{i:02}.png"));
            write_test_image(&p, ImageFormat::Png, 16, 16);
            entries.push(ExplorerEntry {
                name: format!("tile_{i:02}.png"),
                path: p,
                kind: ItemKind::Image,
                is_dir: false,
                size_bytes: None,
            });
        }

        let ready_count = Arc::new(AtomicUsize::new(0));
        let ready_clone = Arc::clone(&ready_count);
        let cache = IconCache::new(Arc::new(move || {
            ready_clone.fetch_add(1, Ordering::SeqCst);
        }));

        cache.prefetch_entries(&entries, 32);

        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            if entries
                .iter()
                .all(|e| cache.get(&e.path, e.kind, 32).is_some())
            {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        // Allow any trailing coalesced notification to flush.
        thread::sleep(Duration::from_millis(60));

        assert!(entries
            .iter()
            .all(|e| cache.get(&e.path, e.kind, 32).is_some()));
        let notifications = ready_count.load(Ordering::SeqCst);
        assert!(
            notifications >= 1 && notifications < entries.len(),
            "expected coalesced notifications in 1..{}, got {}",
            entries.len(),
            notifications
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
