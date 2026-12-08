//! Monitor enumeration, DPI awareness, `Progman`/`WorkerW` desktop host lookup, and reversible
//! per-monitor `SysListView32` icon hiding via `SetWindowRgn` (`RGN_DIFF`) — zero icon or file
//! moves, leaving far-left (`DISPLAY3`) and right (`DISPLAY2`) monitors 100% untouched.
//!
//! Owned by Builder 3 (`win-host`).

use std::collections::HashSet;
use std::ffi::{c_void, OsString};
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, HANDLE, HWND, LPARAM, POINT, RECT, TRUE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CombineRgn, CreateRectRgn, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW,
    InvalidateRect, RedrawWindow, SetWindowRgn, HDC, HMONITOR, HRGN, MONITORINFOEXW,
    RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RGN_DIFF,
};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};
use windows::Win32::UI::Controls::{
    LVITEMW, LVM_GETITEMCOUNT, LVM_GETITEMPOSITION, LVM_GETITEMTEXTW, LVM_SETITEMPOSITION32,
    LVS_AUTOARRANGE,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GetClientRect, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, SendMessageW, GWL_STYLE, MONITORINFOF_PRIMARY,
};

use crate::config;
use crate::types::{AppError, AppResult, DesktopIconBackup, DesktopIconPos, MonitorInfo, ScreenRect};

/// Maximum UTF-16 code units read per desktop icon label (used for legacy backup restore & diagnostics).
const MAX_ICON_TEXT_LEN: usize = 260;

/// Enables Per-Monitor V2 DPI awareness for the current process.
/// Safe to call multiple times or in headless/isolated sessions (errors are ignored).
pub fn set_per_monitor_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Enumerates all active Windows monitors with bounds, work area, DPI, and primary flag.
pub fn enumerate_monitors() -> Vec<MonitorInfo> {
    let mut monitors: Vec<MonitorInfo> = Vec::new();

    unsafe extern "system" fn enum_proc(
        hmonitor: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        let list = &mut *(lparam.0 as *mut Vec<MonitorInfo>);

        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmonitor, &mut info.monitorInfo).as_bool() {
            let r = info.monitorInfo.rcMonitor;
            let w = info.monitorInfo.rcWork;
            let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;

            let mut dpi_x: u32 = 96;
            let mut dpi_y: u32 = 96;
            let dpi = if GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y).is_ok()
                && dpi_x >= 96
            {
                dpi_x
            } else {
                96
            };

            let nul_pos = info
                .szDevice
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szDevice.len());
            let name = OsString::from_wide(&info.szDevice[..nul_pos])
                .to_string_lossy()
                .into_owned();

            list.push(MonitorInfo {
                name,
                bounds: ScreenRect::new(r.left, r.top, r.right, r.bottom),
                work_area: ScreenRect::new(w.left, w.top, w.right, w.bottom),
                dpi,
                is_primary,
            });
        }
        TRUE
    }

    unsafe {
        let _ = EnumDisplayMonitors(
            HDC::default(),
            None,
            Some(enum_proc),
            LPARAM(&mut monitors as *mut Vec<MonitorInfo> as isize),
        );
    }

    if monitors.is_empty() {
        monitors.push(MonitorInfo::fallback_primary());
    }
    monitors
}

/// Returns the primary (`MONITORINFOF_PRIMARY`) monitor, falling back to `1920x1080` if headless.
pub fn primary_monitor() -> MonitorInfo {
    enumerate_monitors()
        .into_iter()
        .find(|m| m.is_primary)
        .unwrap_or_else(MonitorInfo::fallback_primary)
}

/// Locates the top-level desktop host window (`Progman` or `WorkerW`) and its `SHELLDLL_DefView`.
/// Handles all Windows 10 / Windows 11 23H2 / Windows 11 24H2+ desktop hierarchies:
/// 1. `Progman -> SHELLDLL_DefView` (direct child)
/// 2. `Progman -> WorkerW -> SHELLDLL_DefView` (nested child WorkerW on Win11 24H2+)
/// 3. Top-level `WorkerW -> SHELLDLL_DefView` (Win10 / Win11 23H2)
fn find_desktop_host_and_defview() -> Option<(HWND, HWND)> {
    unsafe {
        if let Ok(progman) = FindWindowW(w!("Progman"), PCWSTR::null()) {
            if !progman.0.is_null() {
                // 1. Direct child of Progman
                if let Ok(defview) = FindWindowExW(
                    progman,
                    HWND::default(),
                    w!("SHELLDLL_DefView"),
                    PCWSTR::null(),
                ) {
                    if !defview.0.is_null() {
                        return Some((progman, defview));
                    }
                }

                // 2. Child WorkerW under Progman (Win11 24H2+ layered desktop)
                let mut child_worker = HWND::default();
                while let Ok(worker) =
                    FindWindowExW(progman, child_worker, w!("WorkerW"), PCWSTR::null())
                {
                    if worker.0.is_null() {
                        break;
                    }
                    if let Ok(defview) = FindWindowExW(
                        worker,
                        HWND::default(),
                        w!("SHELLDLL_DefView"),
                        PCWSTR::null(),
                    ) {
                        if !defview.0.is_null() {
                            return Some((progman, defview));
                        }
                    }
                    child_worker = worker;
                }
            }
        }

        // 3. Fallback: enumerate top-level windows for WorkerW hosting SHELLDLL_DefView.
        let mut found: Option<(HWND, HWND)> = None;

        unsafe extern "system" fn enum_workerw(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let slot = &mut *(lparam.0 as *mut Option<(HWND, HWND)>);
            if let Ok(defview) =
                FindWindowExW(hwnd, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null())
            {
                if !defview.0.is_null() {
                    *slot = Some((hwnd, defview));
                    return BOOL(0);
                }
            }
            TRUE
        }

        let _ = EnumWindows(
            Some(enum_workerw),
            LPARAM(&mut found as *mut Option<(HWND, HWND)> as isize),
        );
        found
    }
}

/// Locates the `Progman` or `WorkerW` window currently hosting `SHELLDLL_DefView`.
/// Used as `GWLP_HWNDPARENT` owner for the dock window so it stays on the desktop and survives Win+D.
pub fn find_desktop_host_hwnd() -> Option<isize> {
    find_desktop_host_and_defview().map(|(host, _)| host.0 as isize)
}

/// Locates `SHELLDLL_DefView` under the desktop host.
pub fn find_desktop_defview_hwnd() -> Option<isize> {
    find_desktop_host_and_defview().map(|(_, defview)| defview.0 as isize)
}

/// Locates Explorer's desktop `SysListView32` under `SHELLDLL_DefView`.
pub fn find_desktop_listview_hwnd() -> Option<isize> {
    let (_, defview) = find_desktop_host_and_defview()?;
    unsafe {
        let lv = FindWindowExW(
            defview,
            HWND::default(),
            w!("SysListView32"),
            w!("FolderView"),
        )
        .ok()
        .filter(|h| !h.0.is_null())
        .or_else(|| {
            FindWindowExW(defview, HWND::default(), w!("SysListView32"), PCWSTR::null())
                .ok()
                .filter(|h| !h.0.is_null())
        })?;
        Some(lv.0 as isize)
    }
}

/// Single enumerated desktop icon with both ListView-client and virtual-screen coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumeratedDesktopIcon {
    pub index: usize,
    pub name: String,
    pub lv_x: i32,
    pub lv_y: i32,
    pub screen_x: i32,
    pub screen_y: i32,
}

/// Pure geometry helper computing the `SysListView32` window-relative bounds and primary-monitor
/// exclusion rectangle for `SetWindowRgn(..., RGN_DIFF)`.
///
/// `lv_window_screen` is `GetWindowRect(lv_hwnd)` in virtual screen coordinates (e.g. `(-1920, 0, 3840, 1080)`).
/// Returns `(lv_local_bounds, primary_exclusion_rect)` where both are in `lv_hwnd`-local window coords.
pub fn compute_primary_exclusion_rect(
    lv_window_screen: ScreenRect,
    primary_bounds: ScreenRect,
) -> (ScreenRect, ScreenRect) {
    let lv_w = lv_window_screen.width();
    let lv_h = lv_window_screen.height();
    let lv_local = ScreenRect::new(0, 0, lv_w, lv_h);

    let excl_left = (primary_bounds.left - lv_window_screen.left).clamp(0, lv_w);
    let excl_top = (primary_bounds.top - lv_window_screen.top).clamp(0, lv_h);
    let excl_right = (primary_bounds.right - lv_window_screen.left).clamp(0, lv_w);
    let excl_bottom = (primary_bounds.bottom - lv_window_screen.top).clamp(0, lv_h);

    let primary_local = ScreenRect::new(excl_left, excl_top, excl_right, excl_bottom);
    (lv_local, primary_local)
}

/// Pure predicate: returns `true` if a `SysListView32`-local coordinate `(x, y)` remains visible
/// after subtracting `primary_local` from `lv_local` (`RGN_DIFF`).
pub fn is_point_visible_after_rgn_diff(
    x: i32,
    y: i32,
    lv_local: ScreenRect,
    primary_local: ScreenRect,
) -> bool {
    lv_local.contains(x, y) && !primary_local.contains(x, y)
}

/// Pure predicate: returns `true` ONLY when `(screen_x, screen_y)` falls strictly inside `primary_bounds`.
/// Far-left monitor icons (`x < 0`, e.g. `DISPLAY3`) and right-monitor icons (`x >= 1920`) always return `false`.
pub fn is_icon_on_primary_monitor(screen_x: i32, screen_y: i32, primary_bounds: ScreenRect) -> bool {
    primary_bounds.contains(screen_x, screen_y)
}

/// Pure filter: selects ONLY desktop icons whose virtual-screen coordinates lie inside `primary_bounds`.
pub fn filter_primary_monitor_icons(
    icons: &[EnumeratedDesktopIcon],
    primary_bounds: ScreenRect,
) -> Vec<EnumeratedDesktopIcon> {
    icons
        .iter()
        .filter(|icon| is_icon_on_primary_monitor(icon.screen_x, icon.screen_y, primary_bounds))
        .cloned()
        .collect()
}

/// Pure predicate for legacy backup restoration: returns `true` ONLY for icons on or stashed off
/// `main_monitor`. Strictly rejects icons on far-left (`x < main_monitor.left`) or right monitors.
pub fn is_restore_candidate(icon: &EnumeratedDesktopIcon, main_monitor: ScreenRect) -> bool {
    let in_primary_x = icon.screen_x >= main_monitor.left && icon.screen_x < main_monitor.right;
    let is_stashed_offscreen = in_primary_x
        && (icon.screen_y >= main_monitor.bottom + 100 || icon.screen_y <= main_monitor.top - 100);
    let is_on_primary = main_monitor.contains(icon.screen_x, icon.screen_y);
    is_stashed_offscreen || is_on_primary
}

/// Pure matcher for legacy backup restoration: maps backed-up primary-monitor icons to current
/// ListView indices while strictly excluding non-primary monitors even on name collision.
pub fn match_restore_candidates(
    saved_icons: &[DesktopIconPos],
    current_icons: &[EnumeratedDesktopIcon],
    main_monitor: ScreenRect,
) -> Vec<(usize, i32, i32)> {
    let in_primary_x = |ic: &EnumeratedDesktopIcon| {
        ic.screen_x >= main_monitor.left && ic.screen_x < main_monitor.right
    };
    let is_stashed_offscreen = |ic: &EnumeratedDesktopIcon| {
        in_primary_x(ic)
            && (ic.screen_y >= main_monitor.bottom + 100 || ic.screen_y <= main_monitor.top - 100)
    };

    let candidates: Vec<&EnumeratedDesktopIcon> = current_icons
        .iter()
        .filter(|ic| is_restore_candidate(ic, main_monitor))
        .collect();

    let mut used_indices: HashSet<usize> = HashSet::new();
    let mut matches = Vec::new();

    for saved in saved_icons {
        let matched = candidates
            .iter()
            .find(|ic| {
                !used_indices.contains(&ic.index) && is_stashed_offscreen(ic) && ic.name == saved.name
            })
            .or_else(|| {
                candidates.iter().find(|ic| {
                    !used_indices.contains(&ic.index)
                        && is_stashed_offscreen(ic)
                        && ic.name.eq_ignore_ascii_case(&saved.name)
                })
            })
            .or_else(|| {
                candidates
                    .iter()
                    .find(|ic| !used_indices.contains(&ic.index) && ic.name == saved.name)
            })
            .or_else(|| {
                candidates.iter().find(|ic| {
                    !used_indices.contains(&ic.index) && ic.name.eq_ignore_ascii_case(&saved.name)
                })
            });

        if let Some(icon) = matched {
            used_indices.insert(icon.index);
            matches.push((icon.index, saved.lv_x, saved.lv_y));
        }
    }

    matches
}

/// RAII guard for a Win32 process handle.
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// RAII guard for memory allocated in Explorer's address space via `VirtualAllocEx`.
struct RemoteBuffer {
    process: HANDLE,
    ptr: *mut c_void,
}

impl RemoteBuffer {
    fn alloc(process: HANDLE, size: usize) -> AppResult<Self> {
        let ptr = unsafe {
            VirtualAllocEx(
                process,
                None,
                size,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        if ptr.is_null() {
            return Err(AppError::Win32(
                "VirtualAllocEx failed for desktop SysListView32".into(),
            ));
        }
        Ok(Self { process, ptr })
    }
}

impl Drop for RemoteBuffer {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                let _ = VirtualFreeEx(self.process, self.ptr, 0, MEM_RELEASE);
            }
        }
    }
}

fn open_listview_process(lv_hwnd: HWND) -> AppResult<OwnedHandle> {
    let mut pid: u32 = 0;
    unsafe {
        GetWindowThreadProcessId(lv_hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return Err(AppError::Win32(
            "failed to resolve owning Explorer PID for SysListView32".into(),
        ));
    }
    let handle = unsafe {
        OpenProcess(
            PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE,
            false,
            pid,
        )
    }
    .map_err(|e| AppError::Win32(format!("OpenProcess(Explorer) failed: {e}")))?;
    Ok(OwnedHandle(handle))
}

fn read_icon_position(
    lv_hwnd: HWND,
    hproc: HANDLE,
    remote_pt: *mut c_void,
    index: usize,
) -> AppResult<(i32, i32)> {
    let ok = unsafe {
        SendMessageW(
            lv_hwnd,
            LVM_GETITEMPOSITION,
            WPARAM(index),
            LPARAM(remote_pt as isize),
        )
    };
    if ok.0 == 0 {
        return Err(AppError::Win32(format!(
            "LVM_GETITEMPOSITION failed for icon index {index}"
        )));
    }
    let mut pt = POINT::default();
    let mut read_bytes = 0usize;
    unsafe {
        ReadProcessMemory(
            hproc,
            remote_pt,
            (&mut pt as *mut POINT).cast(),
            std::mem::size_of::<POINT>(),
            Some(&mut read_bytes),
        )
    }
    .map_err(|e| AppError::Win32(format!("ReadProcessMemory(POINT) failed: {e}")))?;
    Ok((pt.x, pt.y))
}

fn write_icon_position(
    lv_hwnd: HWND,
    hproc: HANDLE,
    remote_pt: *mut c_void,
    index: usize,
    lv_x: i32,
    lv_y: i32,
) -> AppResult<()> {
    let pt = POINT { x: lv_x, y: lv_y };
    let mut written = 0usize;
    unsafe {
        WriteProcessMemory(
            hproc,
            remote_pt,
            (&pt as *const POINT).cast(),
            std::mem::size_of::<POINT>(),
            Some(&mut written),
        )
    }
    .map_err(|e| AppError::Win32(format!("WriteProcessMemory(POINT) failed: {e}")))?;

    unsafe {
        let _ = SendMessageW(
            lv_hwnd,
            LVM_SETITEMPOSITION32,
            WPARAM(index),
            LPARAM(remote_pt as isize),
        );
    }
    Ok(())
}

fn read_icon_text(
    lv_hwnd: HWND,
    hproc: HANDLE,
    remote_buf: *mut c_void,
    index: usize,
) -> AppResult<String> {
    let lvitem_size = std::mem::size_of::<LVITEMW>();
    let text_offset = (lvitem_size + 7) & !7;
    let remote_text_ptr = unsafe { (remote_buf as *mut u8).add(text_offset) as *mut u16 };

    let lvitem = LVITEMW {
        iSubItem: 0,
        cchTextMax: MAX_ICON_TEXT_LEN as i32,
        pszText: PWSTR(remote_text_ptr),
        ..Default::default()
    };

    let mut written = 0usize;
    unsafe {
        WriteProcessMemory(
            hproc,
            remote_buf,
            (&lvitem as *const LVITEMW).cast(),
            lvitem_size,
            Some(&mut written),
        )
    }
    .map_err(|e| AppError::Win32(format!("WriteProcessMemory(LVITEMW) failed: {e}")))?;

    let char_count = unsafe {
        SendMessageW(
            lv_hwnd,
            LVM_GETITEMTEXTW,
            WPARAM(index),
            LPARAM(remote_buf as isize),
        )
    }
    .0
    .max(0) as usize;

    let read_len = char_count.min(MAX_ICON_TEXT_LEN);
    let mut text_buf = vec![0u16; MAX_ICON_TEXT_LEN];
    let mut read_bytes = 0usize;
    unsafe {
        ReadProcessMemory(
            hproc,
            remote_text_ptr.cast(),
            text_buf.as_mut_ptr().cast(),
            MAX_ICON_TEXT_LEN * std::mem::size_of::<u16>(),
            Some(&mut read_bytes),
        )
    }
    .map_err(|e| AppError::Win32(format!("ReadProcessMemory(text) failed: {e}")))?;

    let nul = text_buf
        .iter()
        .take(read_len.max(1).min(MAX_ICON_TEXT_LEN))
        .position(|&c| c == 0)
        .unwrap_or(read_len);
    Ok(OsString::from_wide(&text_buf[..nul])
        .to_string_lossy()
        .into_owned())
}

fn enumerate_listview_icons(lv_hwnd: HWND) -> AppResult<Vec<EnumeratedDesktopIcon>> {
    let count = unsafe { SendMessageW(lv_hwnd, LVM_GETITEMCOUNT, WPARAM(0), LPARAM(0)).0 };
    if count <= 0 {
        return Ok(Vec::new());
    }

    let hproc = open_listview_process(lv_hwnd)?;
    let pt_buf = RemoteBuffer::alloc(hproc.0, std::mem::size_of::<POINT>())?;
    let text_region_size = ((std::mem::size_of::<LVITEMW>() + 7) & !7)
        + MAX_ICON_TEXT_LEN * std::mem::size_of::<u16>()
        + 16;
    let text_buf = RemoteBuffer::alloc(hproc.0, text_region_size)?;

    let mut items = Vec::with_capacity(count as usize);
    for idx in 0..(count as usize) {
        let (lv_x, lv_y) = read_icon_position(lv_hwnd, hproc.0, pt_buf.ptr, idx)?;
        let name = read_icon_text(lv_hwnd, hproc.0, text_buf.ptr, idx)?;

        let mut screen_pt = POINT { x: lv_x, y: lv_y };
        let mapped = unsafe { ClientToScreen(lv_hwnd, &mut screen_pt).as_bool() };
        if !mapped {
            return Err(AppError::Win32(
                "ClientToScreen failed on desktop SysListView32".into(),
            ));
        }

        items.push(EnumeratedDesktopIcon {
            index: idx,
            name,
            lv_x,
            lv_y,
            screen_x: screen_pt.x,
            screen_y: screen_pt.y,
        });
    }
    Ok(items)
}

fn load_backup(path: &Path) -> Option<DesktopIconBackup> {
    let content = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

fn repaint_desktop_surfaces(host: HWND, defview: HWND, lv_hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(lv_hwnd, None, true);
        let _ = InvalidateRect(defview, None, true);
        let _ = InvalidateRect(host, None, true);
        let _ = RedrawWindow(
            defview,
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
        let _ = RedrawWindow(
            host,
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_UPDATENOW,
        );
    }
}

/// Manages reversible per-monitor hiding & restoration of main-monitor desktop icons via
/// `SetWindowRgn(..., RGN_DIFF)` on Explorer's `SysListView32` (zero icon or file moves).
pub struct DesktopIconManager {
    backup_path: PathBuf,
    stashed: bool,
    last_diagnostics: Vec<String>,
}

impl DesktopIconManager {
    pub fn new(backup_path: PathBuf) -> Self {
        let legacy_stashed = load_backup(&backup_path).is_some_and(|b| b.stashed);
        Self {
            backup_path,
            stashed: legacy_stashed,
            last_diagnostics: Vec::new(),
        }
    }

    pub fn backup_path(&self) -> &PathBuf {
        &self.backup_path
    }

    /// Returns diagnostic lines recorded during the most recent hide/restore call.
    pub fn last_diagnostics(&self) -> &[String] {
        &self.last_diagnostics
    }

    /// Convenience helper used by `--restore-icons` CLI command.
    pub fn restore_main_icons() -> AppResult<usize> {
        let path = config::icon_backup_path()?;
        let mut mgr = Self::new(path);
        mgr.restore_main_monitor_icons()
    }

    /// Returns `true` if Explorer's desktop `SysListView32` is reachable in this desktop session.
    pub fn is_desktop_available(&self) -> bool {
        find_desktop_listview_hwnd().is_some()
    }

    /// Queries whether Windows Desktop Auto-Arrange (`LVS_AUTOARRANGE`) is currently enabled.
    pub fn is_auto_arrange_enabled(&self) -> AppResult<bool> {
        let lv_raw = find_desktop_listview_hwnd().ok_or_else(|| {
            AppError::Win32("Explorer desktop SysListView32 is unavailable in this session".into())
        })?;
        let lv_hwnd = HWND(lv_raw as *mut c_void);
        let style = unsafe { GetWindowLongW(lv_hwnd, GWL_STYLE) } as u32;
        Ok((style & LVS_AUTOARRANGE) != 0)
    }

    /// Returns whether main-monitor icons are currently hidden/clipped.
    pub fn is_stashed(&self) -> bool {
        self.stashed
    }

    /// Hides ONLY desktop icons on `main_monitor.bounds` using `SetWindowRgn` (`RGN_DIFF`) on
    /// Explorer's `SysListView32`. Leaves far-left (`DISPLAY3`) and right (`DISPLAY2`) monitors
    /// 100% untouched and NEVER moves any icon coordinates or files on disk.
    /// Returns the number of primary-monitor icons hidden (or 1 if region clipped without icon count).
    pub fn stash_main_monitor_icons(
        &mut self,
        main_monitor: &MonitorInfo,
        _dock_rect: Option<ScreenRect>,
    ) -> AppResult<usize> {
        self.last_diagnostics.clear();
        let Some((host, defview)) = find_desktop_host_and_defview() else {
            let msg = "Explorer desktop host/SHELLDLL_DefView is unavailable in this session";
            self.last_diagnostics.push(format!("error: {msg}"));
            return Err(AppError::Win32(msg.into()));
        };
        let lv_raw = find_desktop_listview_hwnd().ok_or_else(|| {
            let msg = "Explorer desktop SysListView32 is unavailable in this session";
            self.last_diagnostics.push(format!("error: {msg}"));
            AppError::Win32(msg.into())
        })?;
        let lv_hwnd = HWND(lv_raw as *mut c_void);

        self.last_diagnostics.push(format!(
            "handles: host={} defview={} listview={}",
            host.0 as isize, defview.0 as isize, lv_raw
        ));

        let legacy_backup_exists = self.backup_path.exists();
        self.last_diagnostics
            .push(format!("legacy_backup_exists={legacy_backup_exists}"));

        // Query SysListView32 window & client rects.
        let mut win_rc = RECT::default();
        unsafe {
            GetWindowRect(lv_hwnd, &mut win_rc)
                .map_err(|e| AppError::Win32(format!("GetWindowRect(SysListView32) failed: {e}")))?;
        }
        let mut client_rc = RECT::default();
        unsafe {
            let _ = GetClientRect(lv_hwnd, &mut client_rc);
        }

        let lv_win_screen = ScreenRect::new(win_rc.left, win_rc.top, win_rc.right, win_rc.bottom);
        let (lv_local, main_local) =
            compute_primary_exclusion_rect(lv_win_screen, main_monitor.bounds);

        self.last_diagnostics.push(format!(
            "lv_win_rect=({},{},{},{}) lv_client_rect=({},{},{},{})",
            win_rc.left,
            win_rc.top,
            win_rc.right,
            win_rc.bottom,
            client_rc.left,
            client_rc.top,
            client_rc.right,
            client_rc.bottom
        ));
        self.last_diagnostics.push(format!(
            "rgn_diff: lv_local=({},{},{},{}) main_excl_rect=({},{},{},{})",
            lv_local.left,
            lv_local.top,
            lv_local.right,
            lv_local.bottom,
            main_local.left,
            main_local.top,
            main_local.right,
            main_local.bottom
        ));

        if lv_local.width() <= 0 || lv_local.height() <= 0 {
            let msg = "SysListView32 reported empty bounds";
            self.last_diagnostics.push(format!("error: {msg}"));
            return Err(AppError::Win32(msg.into()));
        }

        // Count primary icons purely for diagnostics/return value (non-fatal if enumeration fails).
        let primary_count = match enumerate_listview_icons(lv_hwnd) {
            Ok(all_icons) => {
                let prim = filter_primary_monitor_icons(&all_icons, main_monitor.bounds);
                self.last_diagnostics.push(format!(
                    "icons: total={} primary={} non_primary={}",
                    all_icons.len(),
                    prim.len(),
                    all_icons.len().saturating_sub(prim.len())
                ));
                prim.len()
            }
            Err(err) => {
                self.last_diagnostics
                    .push(format!("icon_count_note: {err} (continuing with SetWindowRgn)"));
                0
            }
        };

        unsafe {
            let rgn_result = CreateRectRgn(
                lv_local.left,
                lv_local.top,
                lv_local.right,
                lv_local.bottom,
            );
            if rgn_result.is_invalid() {
                let msg = "CreateRectRgn(lv_local) failed";
                self.last_diagnostics.push(format!("error: {msg}"));
                return Err(AppError::Win32(msg.into()));
            }

            let rgn_main = CreateRectRgn(
                main_local.left,
                main_local.top,
                main_local.right,
                main_local.bottom,
            );
            if rgn_main.is_invalid() {
                let _ = DeleteObject(rgn_result);
                let msg = "CreateRectRgn(main_local) failed";
                self.last_diagnostics.push(format!("error: {msg}"));
                return Err(AppError::Win32(msg.into()));
            }

            let combine_rc = CombineRgn(rgn_result, rgn_result, rgn_main, RGN_DIFF);
            // Always free rgn_main; rgn_result is freed ONLY if CombineRgn or SetWindowRgn fails.
            let _ = DeleteObject(rgn_main);

            if combine_rc.0 == 0 {
                let _ = DeleteObject(rgn_result);
                let msg = "CombineRgn(RGN_DIFF) failed";
                self.last_diagnostics.push(format!("error: {msg}"));
                return Err(AppError::Win32(msg.into()));
            }

            let set_rc = SetWindowRgn(lv_hwnd, rgn_result, true);
            self.last_diagnostics.push(format!(
                "SetWindowRgn(RGN_DIFF): combine_type={} set_rc={set_rc}",
                combine_rc.0
            ));

            if set_rc == 0 {
                let _ = DeleteObject(rgn_result);
                let msg = "SetWindowRgn(SysListView32) returned 0";
                self.last_diagnostics.push(format!("error: {msg}"));
                return Err(AppError::Win32(msg.into()));
            }
        }

        // Win32 now owns `rgn_result`. Repaint desktop wallpaper so clipped icons vanish cleanly.
        repaint_desktop_surfaces(host, defview, lv_hwnd);
        self.stashed = true;
        Ok(primary_count)
    }

    /// Restores the full `SysListView32` window region (`SetWindowRgn(lv_hwnd, NULL, true)`),
    /// repaints the desktop cleanly, and also restores & removes any legacy
    /// `icon_positions_backup.json` from earlier versions if present.
    pub fn restore_main_monitor_icons(&mut self) -> AppResult<usize> {
        self.last_diagnostics.clear();
        let Some((host, defview)) = find_desktop_host_and_defview() else {
            self.stashed = false;
            return Err(AppError::Win32(
                "Explorer desktop host/SHELLDLL_DefView is unavailable in this session".into(),
            ));
        };
        let lv_raw = find_desktop_listview_hwnd().ok_or_else(|| {
            AppError::Win32("Explorer desktop SysListView32 is unavailable in this session".into())
        })?;
        let lv_hwnd = HWND(lv_raw as *mut c_void);

        let set_rc = unsafe { SetWindowRgn(lv_hwnd, HRGN::default(), true) };
        self.last_diagnostics
            .push(format!("SetWindowRgn(NULL) restore set_rc={set_rc}"));

        let mut restored = 0usize;

        // If a legacy icon_positions_backup.json exists from an earlier version, restore those
        // exact positions too (strictly excluding non-primary monitors) and remove the file.
        if let Some(backup) = load_backup(&self.backup_path) {
            self.last_diagnostics.push(format!(
                "legacy_backup_found: {} ({} icons)",
                self.backup_path.display(),
                backup.icons.len()
            ));
            if let Ok(current_icons) = enumerate_listview_icons(lv_hwnd) {
                if let Ok(hproc) = open_listview_process(lv_hwnd) {
                    if let Ok(pt_buf) = RemoteBuffer::alloc(hproc.0, std::mem::size_of::<POINT>()) {
                        let matches = match_restore_candidates(
                            &backup.icons,
                            &current_icons,
                            backup.main_monitor,
                        );
                        for (index, lv_x, lv_y) in matches {
                            if write_icon_position(lv_hwnd, hproc.0, pt_buf.ptr, index, lv_x, lv_y)
                                .is_ok()
                            {
                                restored += 1;
                            }
                        }
                    }
                }
            }
            let _ = std::fs::remove_file(&self.backup_path);
        }

        repaint_desktop_surfaces(host, defview, lv_hwnd);
        self.stashed = false;
        Ok(restored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Gdi::PtInRegion;

    fn three_monitor_setup() -> (MonitorInfo, Vec<MonitorInfo>) {
        let far_left = MonitorInfo {
            name: "\\\\.\\DISPLAY3".to_string(),
            bounds: ScreenRect::new(-1920, 0, 0, 1080),
            work_area: ScreenRect::new(-1920, 0, -92, 1080),
            dpi: 96,
            is_primary: false,
        };
        let primary = MonitorInfo {
            name: "\\\\.\\DISPLAY1".to_string(),
            bounds: ScreenRect::new(0, 0, 1920, 1080),
            work_area: ScreenRect::new(0, 0, 1920, 1032),
            dpi: 96,
            is_primary: true,
        };
        let right = MonitorInfo {
            name: "\\\\.\\DISPLAY2".to_string(),
            bounds: ScreenRect::new(1920, 0, 3840, 1080),
            work_area: ScreenRect::new(1920, 0, 3840, 1080),
            dpi: 96,
            is_primary: false,
        };
        (primary.clone(), vec![far_left, primary, right])
    }

    #[test]
    fn rgn_diff_math_keeps_far_left_and_right_monitors_and_excludes_main() {
        let (primary, _) = three_monitor_setup();
        // Virtual screen across DISPLAY3 (-1920..0), DISPLAY1 (0..1920), DISPLAY2 (1920..3840).
        let lv_win_screen = ScreenRect::new(-1920, 0, 3840, 1080);

        let (lv_local, main_local) = compute_primary_exclusion_rect(lv_win_screen, primary.bounds);
        assert_eq!(lv_local, ScreenRect::new(0, 0, 5760, 1080));
        assert_eq!(main_local, ScreenRect::new(1920, 0, 3840, 1080));

        // Pure predicate checks:
        // Far-left DISPLAY3 (local x=0..1920) -> VISIBLE
        assert!(is_point_visible_after_rgn_diff(0, 0, lv_local, main_local));
        assert!(is_point_visible_after_rgn_diff(525, 980, lv_local, main_local));
        assert!(is_point_visible_after_rgn_diff(1919, 1079, lv_local, main_local));

        // Main DISPLAY1 (local x=1920..3840) -> EXCLUDED (hidden)
        assert!(!is_point_visible_after_rgn_diff(1920, 0, lv_local, main_local));
        assert!(!is_point_visible_after_rgn_diff(2520, 392, lv_local, main_local));
        assert!(!is_point_visible_after_rgn_diff(3839, 1079, lv_local, main_local));

        // Right DISPLAY2 (local x=3840..5760) -> VISIBLE
        assert!(is_point_visible_after_rgn_diff(3840, 0, lv_local, main_local));
        assert!(is_point_visible_after_rgn_diff(4500, 500, lv_local, main_local));
        assert!(is_point_visible_after_rgn_diff(5759, 1079, lv_local, main_local));

        // Verify with real Win32 HRGN + CombineRgn(RGN_DIFF) + PtInRegion!
        unsafe {
            let rgn_all =
                CreateRectRgn(lv_local.left, lv_local.top, lv_local.right, lv_local.bottom);
            let rgn_main = CreateRectRgn(
                main_local.left,
                main_local.top,
                main_local.right,
                main_local.bottom,
            );
            assert!(!rgn_all.is_invalid() && !rgn_main.is_invalid());
            let rc = CombineRgn(rgn_all, rgn_all, rgn_main, RGN_DIFF);
            assert_ne!(rc.0, 0);
            let _ = DeleteObject(rgn_main);

            // Far-left DISPLAY3 icons stay inside region
            assert!(PtInRegion(rgn_all, 525, 980).as_bool());
            assert!(PtInRegion(rgn_all, 1919, 980).as_bool());
            // Primary DISPLAY1 icons excluded from region
            assert!(!PtInRegion(rgn_all, 1920, 0).as_bool());
            assert!(!PtInRegion(rgn_all, 2520, 392).as_bool());
            assert!(!PtInRegion(rgn_all, 3839, 1079).as_bool());
            // Right DISPLAY2 icons stay inside region
            assert!(PtInRegion(rgn_all, 3840, 100).as_bool());
            assert!(PtInRegion(rgn_all, 5759, 1079).as_bool());

            let _ = DeleteObject(rgn_all);
        }
    }

    #[test]
    fn primary_monitor_filter_never_selects_far_left_or_right_icons() {
        let (primary, _) = three_monitor_setup();

        let icons = vec![
            // Far-left DISPLAY3 icons (x < 0) — MUST NEVER be selected
            EnumeratedDesktopIcon {
                index: 0,
                name: "sample_photo.webp".into(),
                lv_x: 525,
                lv_y: 980,
                screen_x: -1395,
                screen_y: 980,
            },
            EnumeratedDesktopIcon {
                index: 1,
                name: "Workspace Shortcut.lnk".into(),
                lv_x: 1650,
                lv_y: 980,
                screen_x: -270,
                screen_y: 980,
            },
            EnumeratedDesktopIcon {
                index: 2,
                name: "BoundaryLeftEdge".into(),
                lv_x: 1919,
                lv_y: 500,
                screen_x: -1,
                screen_y: 500,
            },
            // Main DISPLAY1 icons (0 <= x < 1920, 0 <= y < 1080) — MUST be selected
            EnumeratedDesktopIcon {
                index: 3,
                name: "Recycle Bin".into(),
                lv_x: 1920,
                lv_y: 0,
                screen_x: 0,
                screen_y: 0,
            },
            EnumeratedDesktopIcon {
                index: 4,
                name: "OBS Studio".into(),
                lv_x: 2520,
                lv_y: 392,
                screen_x: 600,
                screen_y: 392,
            },
            EnumeratedDesktopIcon {
                index: 5,
                name: "MainBottomRight".into(),
                lv_x: 3839,
                lv_y: 1079,
                screen_x: 1919,
                screen_y: 1079,
            },
            // Right DISPLAY2 icon (x >= 1920) — MUST NEVER be selected
            EnumeratedDesktopIcon {
                index: 6,
                name: "RightMonitorIcon".into(),
                lv_x: 3840,
                lv_y: 100,
                screen_x: 1920,
                screen_y: 100,
            },
        ];

        let filtered = filter_primary_monitor_icons(&icons, primary.bounds);
        let names: Vec<&str> = filtered.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Recycle Bin", "OBS Studio", "MainBottomRight"]);
        assert!(filtered.iter().all(|i| i.screen_x >= 0 && i.screen_x < 1920));
    }

    #[test]
    fn restore_never_matches_far_left_icon_even_on_name_collision() {
        let (primary, _) = three_monitor_setup();

        let saved = vec![
            DesktopIconPos {
                name: "Photo Editor".into(),
                lv_x: 2520,
                lv_y: 98,
            },
            DesktopIconPos {
                name: "SharedName.jpg".into(),
                lv_x: 2220,
                lv_y: 196,
            },
        ];

        let current = vec![
            EnumeratedDesktopIcon {
                index: 0,
                name: "SharedName.jpg".into(),
                lv_x: 1125,
                lv_y: 980,
                screen_x: -795, // Far-left DISPLAY3 — MUST NEVER be touched!
                screen_y: 980,
            },
            EnumeratedDesktopIcon {
                index: 1,
                name: "Photo Editor".into(),
                lv_x: 4020,
                lv_y: 100,
                screen_x: 2100, // Right DISPLAY2 — MUST NEVER be touched!
                screen_y: 100,
            },
            EnumeratedDesktopIcon {
                index: 2,
                name: "Photo Editor".into(),
                lv_x: 2520,
                lv_y: 2280,
                screen_x: 600,
                screen_y: 2280,
            },
        ];

        let matches = match_restore_candidates(&saved, &current, primary.bounds);
        assert_eq!(matches, vec![(2, 2520, 98)]);
    }
}
