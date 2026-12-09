//! Monitor enumeration, DPI awareness, `Progman`/`WorkerW` desktop host lookup, and reversible
//! per-icon categorized `SysListView32` masking via `SetWindowRgn` (`RGN_DIFF`) — zero icon or
//! file moves, leaving empty wallpaper 100% interactive (rubber-band selection marquee & newly
//! dragged shortcuts remain fully visible) and non-target monitors 100% untouched.
//!
//! Owned by Builder 4 (`win-host-v3`).

use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::ffi::{c_void, OsString};
use std::hash::{Hash, Hasher};
use std::os::windows::ffi::OsStringExt;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, HANDLE, HWND, LPARAM, POINT, RECT, TRUE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CombineRgn, CreateRectRgn, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW,
    GetWindowRgn, InvalidateRect, RedrawWindow, SetWindowRgn, COMPLEXREGION, HDC, HMONITOR, HRGN,
    MONITORINFOEXW, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RGN_DIFF, RGN_ERROR,
    SIMPLEREGION,
};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Memory::{
    VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};
use windows::Win32::UI::Controls::{
    LVITEMW, LVM_GETITEMCOUNT, LVM_GETITEMPOSITION, LVM_GETITEMRECT, LVM_GETITEMTEXTW,
    LVM_SETITEMPOSITION32, LVS_AUTOARRANGE,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GetClientRect, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, SendMessageTimeoutW, GWL_STYLE, MONITORINFOF_PRIMARY,
    SMTO_ABORTIFHUNG, SMTO_NORMAL,
};

use crate::config;
use crate::types::{AppError, AppResult, DesktopIconBackup, DesktopIconPos, MonitorInfo, ScreenRect};

/// Maximum UTF-16 code units read per desktop icon label.
const MAX_ICON_TEXT_LEN: usize = 260;

/// Win32 `LVIR_BOUNDS` (0): full bounding rectangle of an icon + label in `LVM_GETITEMRECT`.
const LVIR_BOUNDS_CODE: i32 = 0;

/// Timeout in milliseconds for cross-process `SendMessageTimeoutW` calls into Explorer's `SysListView32`.
/// Guarantees an unresponsive Explorer window can NEVER freeze TileDock.
pub const LISTVIEW_MSG_TIMEOUT_MS: u32 = 150;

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
        panic::catch_unwind(AssertUnwindSafe(|| {
            if lparam.0 == 0 {
                return TRUE;
            }
            let list = &mut *(lparam.0 as *mut Vec<MonitorInfo>);

            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(hmonitor, &mut info.monitorInfo).as_bool() {
                let r = info.monitorInfo.rcMonitor;
                let w = info.monitorInfo.rcWork;
                let is_primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;

                let mut dpi_x: u32 = 96;
                let mut dpi_y: u32 = 96;
                let dpi = if GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y)
                    .is_ok()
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
        }))
        .unwrap_or(TRUE)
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

/// Resolves a monitor by device name (`\\.\DISPLAY2` or `DISPLAY2`), falling back to the primary monitor.
pub fn resolve_monitor(monitors: &[MonitorInfo], name: Option<&str>) -> MonitorInfo {
    if let Some(target) = name {
        if let Some(found) = monitors.iter().find(|m| {
            m.name.eq_ignore_ascii_case(target)
                || m.short_name()
                    .eq_ignore_ascii_case(target.trim_start_matches("\\\\.\\"))
        }) {
            return found.clone();
        }
    }
    monitors
        .iter()
        .find(|m| m.is_primary)
        .or_else(|| monitors.first())
        .cloned()
        .unwrap_or_else(MonitorInfo::fallback_primary)
}

/// Finds the monitor whose bounds contain `(x, y)`, falling back to the primary monitor.
pub fn monitor_for_point(monitors: &[MonitorInfo], x: i32, y: i32) -> MonitorInfo {
    monitors
        .iter()
        .find(|m| m.bounds.contains(x, y))
        .or_else(|| monitors.iter().find(|m| m.is_primary))
        .or_else(|| monitors.first())
        .cloned()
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
            panic::catch_unwind(AssertUnwindSafe(|| {
                if lparam.0 == 0 {
                    return TRUE;
                }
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
            }))
            .unwrap_or(TRUE)
        }

        let _ = EnumWindows(
            Some(enum_workerw),
            LPARAM(&mut found as *mut Option<(HWND, HWND)> as isize),
        );
        found
    }
}

/// Locates the `Progman` or `WorkerW` window currently hosting `SHELLDLL_DefView`.
/// Used as `GWLP_HWNDPARENT` owner for dock windows so they stay on the desktop and survive Win+D.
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

/// Minimal, allocation-free emergency restoration of Explorer's desktop `SysListView32` window
/// region (`SetWindowRgn(lv_hwnd, NULL, true)` + `InvalidateRect`).
/// Safe to invoke from `std::panic::set_hook`, Win32 `SetUnhandledExceptionFilter`, `Drop`,
/// and the Guardian supervisor whenever a worker terminates unexpectedly.
pub fn emergency_restore_listview_rgn() {
    let Some((host, defview)) = find_desktop_host_and_defview() else {
        return;
    };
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
        });
        if let Some(lv_hwnd) = lv {
            let _ = SetWindowRgn(lv_hwnd, HRGN::default(), true);
            let _ = InvalidateRect(lv_hwnd, None, true);
            let _ = InvalidateRect(defview, None, true);
            let _ = InvalidateRect(host, None, true);
        }
    }
}

/// Non-blocking cross-process message send into Explorer's `SysListView32` using
/// `SendMessageTimeoutW(..., SMTO_ABORTIFHUNG | SMTO_NORMAL, timeout_ms, ...)`.
pub fn send_listview_message_timeout(
    lv_hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    timeout_ms: u32,
) -> AppResult<usize> {
    if lv_hwnd.0.is_null() {
        return Err(AppError::Win32(
            "SendMessageTimeoutW called with null SysListView32 HWND".into(),
        ));
    }
    let mut result: usize = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            lv_hwnd,
            msg,
            wparam,
            lparam,
            SMTO_ABORTIFHUNG | SMTO_NORMAL,
            timeout_ms,
            Some(&mut result),
        )
    };
    if ok.0 == 0 {
        return Err(AppError::Win32(format!(
            "SendMessageTimeoutW(msg=0x{msg:X}, timeout={timeout_ms}ms) timed out or failed"
        )));
    }
    Ok(result)
}

/// Single enumerated desktop icon with ListView-client position, virtual-screen position, and
/// client-relative bounding rect (`LVM_GETITEMRECT` with `LVIR_BOUNDS`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumeratedDesktopIcon {
    pub index: usize,
    pub name: String,
    pub lv_x: i32,
    pub lv_y: i32,
    pub screen_x: i32,
    pub screen_y: i32,
    pub bounds_lv: ScreenRect,
}

/// Pure predicate: checks whether a desktop icon's display label matches any normalized entry
/// in `categorized_names` (exact lowercased match, stripped `.lnk`/`.url` stem, plus `"recycle bin"`).
pub fn icon_matches_categorized_names(
    icon_name: &str,
    categorized_names: &HashSet<String>,
) -> bool {
    let lower = icon_name.trim().to_lowercase();
    if lower.is_empty() {
        return false;
    }
    if categorized_names.contains(&lower) {
        return true;
    }
    if let Some(stem) = lower
        .strip_suffix(".lnk")
        .or_else(|| lower.strip_suffix(".url"))
    {
        if !stem.is_empty() && categorized_names.contains(stem) {
            return true;
        }
    }
    if lower == "recycle bin" && categorized_names.contains("shell:recyclebinfolder") {
        return true;
    }
    false
}

/// Computed per-icon cutout geometry for `SetWindowRgn` (`RGN_DIFF`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategorizedMaskPlan {
    /// Full `SysListView32` window-relative bounds `(0, 0, lv_w, lv_h)`.
    pub lv_local: ScreenRect,
    /// Window-relative bounding rects of ONLY categorized icons sitting on target `monitors`.
    pub cutout_rects: Vec<ScreenRect>,
    /// Number of categorized desktop icons matched and masked on target `monitors`.
    pub matched_count: usize,
    /// Number of uncategorized desktop icons left 100% visible on target `monitors`.
    pub uncategorized_visible_count: usize,
    /// Sample display names of visible uncategorized icons (for diagnostics).
    pub visible_sample_names: Vec<String>,
}

/// Pure geometry planner computing per-icon `SysListView32` window-relative cutout rects.
///
/// - STRICTLY filters to icons whose `(screen_x, screen_y)` lies inside one of `monitors`
///   (non-target monitors such as far-left `DISPLAY3` are NEVER touched).
/// - STRICTLY selects only icons matching `categorized_names` so empty wallpaper and newly
///   dragged uncategorized shortcuts remain 100% visible & interactive.
/// - Clamps every cutout rect to both `lv_local` and its owning monitor's window-relative bounds.
pub fn compute_categorized_icon_cutouts(
    icons: &[EnumeratedDesktopIcon],
    lv_window_screen: ScreenRect,
    lv_client_origin_screen: (i32, i32),
    monitors: &[MonitorInfo],
    categorized_names: &HashSet<String>,
) -> CategorizedMaskPlan {
    let lv_w = lv_window_screen.width();
    let lv_h = lv_window_screen.height();
    let lv_local = ScreenRect::new(0, 0, lv_w, lv_h);

    if lv_w <= 0 || lv_h <= 0 || monitors.is_empty() {
        return CategorizedMaskPlan {
            lv_local,
            cutout_rects: Vec::new(),
            matched_count: 0,
            uncategorized_visible_count: 0,
            visible_sample_names: Vec::new(),
        };
    }

    let client_to_win_x = lv_client_origin_screen.0 - lv_window_screen.left;
    let client_to_win_y = lv_client_origin_screen.1 - lv_window_screen.top;

    let mut cutout_rects = Vec::new();
    let mut matched_count = 0usize;
    let mut uncategorized_visible_count = 0usize;
    let mut visible_sample_names = Vec::new();

    for icon in icons {
        let Some(target_mon) = monitors
            .iter()
            .find(|m| m.bounds.contains(icon.screen_x, icon.screen_y))
        else {
            continue;
        };

        if icon_matches_categorized_names(&icon.name, categorized_names) {
            let mon_min_x = (target_mon.bounds.left - lv_window_screen.left).clamp(0, lv_w);
            let mon_min_y = (target_mon.bounds.top - lv_window_screen.top).clamp(0, lv_h);
            let mon_max_x = (target_mon.bounds.right - lv_window_screen.left).clamp(0, lv_w);
            let mon_max_y = (target_mon.bounds.bottom - lv_window_screen.top).clamp(0, lv_h);
            if mon_max_x <= mon_min_x || mon_max_y <= mon_min_y {
                continue;
            }

            let left = (icon.bounds_lv.left + client_to_win_x).clamp(mon_min_x, mon_max_x);
            let top = (icon.bounds_lv.top + client_to_win_y).clamp(mon_min_y, mon_max_y);
            let right = (icon.bounds_lv.right + client_to_win_x).clamp(mon_min_x, mon_max_x);
            let bottom = (icon.bounds_lv.bottom + client_to_win_y).clamp(mon_min_y, mon_max_y);

            if right > left && bottom > top {
                cutout_rects.push(ScreenRect::new(left, top, right, bottom));
                matched_count += 1;
            }
        } else {
            uncategorized_visible_count += 1;
            if visible_sample_names.len() < 12 {
                visible_sample_names.push(icon.name.clone());
            }
        }
    }

    CategorizedMaskPlan {
        lv_local,
        cutout_rects,
        matched_count,
        uncategorized_visible_count,
        visible_sample_names,
    }
}

/// Pure predicate: returns `true` if a `SysListView32`-local coordinate `(x, y)` remains active
/// (visible & receiving mouse rubber-band marquee / right-click) after subtracting all `cutouts`.
pub fn is_point_visible_after_cutouts(
    x: i32,
    y: i32,
    lv_local: ScreenRect,
    cutouts: &[ScreenRect],
) -> bool {
    lv_local.contains(x, y) && !cutouts.iter().any(|c| c.contains(x, y))
}

/// Pure geometry helper computing the `SysListView32` window-relative bounds and primary-monitor
/// rectangle.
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

/// Pure predicate: returns `true` ONLY when `(screen_x, screen_y)` falls strictly inside `primary_bounds`.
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
    let ok = send_listview_message_timeout(
        lv_hwnd,
        LVM_GETITEMPOSITION,
        WPARAM(index),
        LPARAM(remote_pt as isize),
        LISTVIEW_MSG_TIMEOUT_MS,
    )?;
    if ok == 0 {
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

fn read_icon_rect(
    lv_hwnd: HWND,
    hproc: HANDLE,
    remote_rect: *mut c_void,
    index: usize,
) -> AppResult<ScreenRect> {
    // Win32 LVM_GETITEMRECT contract: caller sets RECT.left = LVIR_BOUNDS (0) before sending.
    let req = RECT {
        left: LVIR_BOUNDS_CODE,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let mut written = 0usize;
    unsafe {
        WriteProcessMemory(
            hproc,
            remote_rect,
            (&req as *const RECT).cast(),
            std::mem::size_of::<RECT>(),
            Some(&mut written),
        )
    }
    .map_err(|e| AppError::Win32(format!("WriteProcessMemory(RECT) failed: {e}")))?;

    let ok = send_listview_message_timeout(
        lv_hwnd,
        LVM_GETITEMRECT,
        WPARAM(index),
        LPARAM(remote_rect as isize),
        LISTVIEW_MSG_TIMEOUT_MS,
    )?;
    if ok == 0 {
        return Err(AppError::Win32(format!(
            "LVM_GETITEMRECT failed for icon index {index}"
        )));
    }

    let mut out = RECT::default();
    let mut read_bytes = 0usize;
    unsafe {
        ReadProcessMemory(
            hproc,
            remote_rect,
            (&mut out as *mut RECT).cast(),
            std::mem::size_of::<RECT>(),
            Some(&mut read_bytes),
        )
    }
    .map_err(|e| AppError::Win32(format!("ReadProcessMemory(RECT) failed: {e}")))?;

    Ok(ScreenRect::new(out.left, out.top, out.right, out.bottom))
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

    let _ = send_listview_message_timeout(
        lv_hwnd,
        LVM_SETITEMPOSITION32,
        WPARAM(index),
        LPARAM(remote_pt as isize),
        LISTVIEW_MSG_TIMEOUT_MS,
    )?;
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

    let char_count = send_listview_message_timeout(
        lv_hwnd,
        LVM_GETITEMTEXTW,
        WPARAM(index),
        LPARAM(remote_buf as isize),
        LISTVIEW_MSG_TIMEOUT_MS,
    )?;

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

fn query_listview_item_count(lv_hwnd: HWND) -> AppResult<usize> {
    let raw = send_listview_message_timeout(
        lv_hwnd,
        LVM_GETITEMCOUNT,
        WPARAM(0),
        LPARAM(0),
        LISTVIEW_MSG_TIMEOUT_MS,
    )?;
    Ok((raw as isize).max(0) as usize)
}

fn enumerate_listview_icons(lv_hwnd: HWND) -> AppResult<Vec<EnumeratedDesktopIcon>> {
    let count = query_listview_item_count(lv_hwnd)?;
    if count == 0 {
        return Ok(Vec::new());
    }

    let hproc = open_listview_process(lv_hwnd)?;
    let pt_buf = RemoteBuffer::alloc(hproc.0, std::mem::size_of::<POINT>())?;
    let rect_buf = RemoteBuffer::alloc(hproc.0, std::mem::size_of::<RECT>())?;
    let text_region_size = ((std::mem::size_of::<LVITEMW>() + 7) & !7)
        + MAX_ICON_TEXT_LEN * std::mem::size_of::<u16>()
        + 16;
    let text_buf = RemoteBuffer::alloc(hproc.0, text_region_size)?;

    let count = (count as usize).min(8192);
    let mut items = Vec::with_capacity(count);
    for idx in 0..count {
        // Desktop icons can be added/removed concurrently by Explorer during enumeration;
        // skip transient missing indices cleanly instead of failing the entire pass.
        let Ok((lv_x, lv_y)) = read_icon_position(lv_hwnd, hproc.0, pt_buf.ptr, idx) else {
            continue;
        };
        let bounds_lv = read_icon_rect(lv_hwnd, hproc.0, rect_buf.ptr, idx)
            .unwrap_or_else(|_| ScreenRect::new(lv_x - 24, lv_y - 4, lv_x + 56, lv_y + 72));
        let Ok(name) = read_icon_text(lv_hwnd, hproc.0, text_buf.ptr, idx) else {
            continue;
        };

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
            bounds_lv,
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

/// Read-only Desktop folder metadata fingerprint used to detect newly added/removed shortcuts
/// without calling `OpenProcess`/`VirtualAllocEx` on `explorer.exe`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopFolderFingerprint {
    pub user_mtime_nanos: Option<u128>,
    pub user_entry_count: usize,
    pub public_mtime_nanos: Option<u128>,
    pub public_entry_count: usize,
}

fn fingerprint_single_dir(dir: &Path) -> (Option<u128>, usize) {
    let mtime = std::fs::metadata(dir)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    let count = std::fs::read_dir(dir)
        .ok()
        .map(|rd| rd.count())
        .unwrap_or(0);
    (mtime, count)
}

/// Probes `%USERPROFILE%\Desktop` and `%PUBLIC%\Desktop` using read-only filesystem metadata.
pub fn probe_desktop_folders() -> DesktopFolderFingerprint {
    let (user_mtime_nanos, user_entry_count) = std::env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Desktop"))
        .map(|p| fingerprint_single_dir(&p))
        .unwrap_or((None, 0));
    let (public_mtime_nanos, public_entry_count) = std::env::var_os("PUBLIC")
        .map(|p| PathBuf::from(p).join("Desktop"))
        .map(|p| fingerprint_single_dir(&p))
        .unwrap_or((None, 0));
    DesktopFolderFingerprint {
        user_mtime_nanos,
        user_entry_count,
        public_mtime_nanos,
        public_entry_count,
    }
}

/// Pure order-independent fingerprint of `categorized_names`.
pub fn compute_categorized_fingerprint(categorized_names: &HashSet<String>) -> (usize, u64) {
    let mut xor_acc: u64 = 0;
    let mut sum_acc: u64 = 0;
    for name in categorized_names {
        let mut hasher = DefaultHasher::new();
        name.hash(&mut hasher);
        let h = hasher.finish();
        xor_acc ^= h;
        sum_acc = sum_acc.wrapping_add(h.rotate_left(17));
    }
    (categorized_names.len(), xor_acc ^ sum_acc)
}

/// Pure predicate checking whether a Win32 `GetWindowRgn` return code indicates our mask is intact.
/// When `expected_cutouts > 0`, Explorer wiping our region returns `RGN_ERROR` (0), `NULLREGION` (1),
/// or `SIMPLEREGION` (2) instead of `COMPLEXREGION` (3).
pub fn is_window_rgn_type_intact(rgn_type: i32, expected_cutouts: usize) -> bool {
    if expected_cutouts > 0 {
        rgn_type == COMPLEXREGION.0
    } else {
        rgn_type == RGN_ERROR.0 || rgn_type == SIMPLEREGION.0
    }
}

fn probe_listview_region_intact(lv_hwnd: HWND, expected_cutouts: usize) -> bool {
    unsafe {
        let probe_rgn = CreateRectRgn(0, 0, 0, 0);
        if probe_rgn.is_invalid() {
            return true;
        }
        let rgn_type = GetWindowRgn(lv_hwnd, probe_rgn);
        let _ = DeleteObject(probe_rgn);
        is_window_rgn_type_intact(rgn_type.0, expected_cutouts)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CheapMaskProbeState {
    lv_hwnd: isize,
    lv_win_screen: ScreenRect,
    item_count: usize,
    folder_fp: DesktopFolderFingerprint,
    monitors_key: Vec<(String, ScreenRect)>,
    categorized_fp: (usize, u64),
}

fn build_monitors_key(monitors: &[MonitorInfo]) -> Vec<(String, ScreenRect)> {
    monitors
        .iter()
        .map(|m| (m.name.to_ascii_lowercase(), m.bounds))
        .collect()
}

/// Manages reversible per-icon masking & restoration of categorized desktop icons via
/// `SetWindowRgn(..., RGN_DIFF)` on Explorer's `SysListView32` (zero icon or file moves;
/// empty wallpaper & uncategorized desktop icons remain 100% interactive and visible).
pub struct DesktopIconManager {
    backup_path: PathBuf,
    stashed: bool,
    last_diagnostics: Vec<String>,
    /// Cached `(lv_window_screen, cutout_rects)` from the most recent applied mask so periodic
    /// background checks do zero `SetWindowRgn`/repaints when nothing changed.
    last_mask_signature: Option<(ScreenRect, Vec<ScreenRect>)>,
    /// Cached cheap read-only probe state so periodic timer ticks perform ZERO
    /// `OpenProcess`/`VirtualAllocEx` calls when nothing changed.
    last_probe_state: Option<CheapMaskProbeState>,
}

impl Drop for DesktopIconManager {
    fn drop(&mut self) {
        if self.stashed {
            if self.restore_main_monitor_icons().is_err() {
                emergency_restore_listview_rgn();
            }
            self.stashed = false;
        }
    }
}

impl DesktopIconManager {
    pub fn new(backup_path: PathBuf) -> Self {
        let legacy_stashed = load_backup(&backup_path).is_some_and(|b| b.stashed);
        Self {
            backup_path,
            stashed: legacy_stashed,
            last_diagnostics: Vec::new(),
            last_mask_signature: None,
            last_probe_state: None,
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

    /// Returns whether per-icon desktop masking is currently active.
    pub fn is_stashed(&self) -> bool {
        self.stashed
    }

    fn query_plan(
        monitors: &[MonitorInfo],
        categorized_names: &HashSet<String>,
    ) -> AppResult<(HWND, HWND, HWND, ScreenRect, RECT, usize, CategorizedMaskPlan)> {
        let Some((host, defview)) = find_desktop_host_and_defview() else {
            return Err(AppError::Win32(
                "Explorer desktop host/SHELLDLL_DefView is unavailable in this session".into(),
            ));
        };
        let lv_raw = find_desktop_listview_hwnd().ok_or_else(|| {
            AppError::Win32("Explorer desktop SysListView32 is unavailable in this session".into())
        })?;
        let lv_hwnd = HWND(lv_raw as *mut c_void);

        let mut win_rc = RECT::default();
        unsafe {
            GetWindowRect(lv_hwnd, &mut win_rc)
                .map_err(|e| AppError::Win32(format!("GetWindowRect(SysListView32) failed: {e}")))?;
        }
        let mut client_rc = RECT::default();
        unsafe {
            let _ = GetClientRect(lv_hwnd, &mut client_rc);
        }
        let mut client_origin = POINT { x: 0, y: 0 };
        unsafe {
            let _ = ClientToScreen(lv_hwnd, &mut client_origin);
        }

        let lv_win_screen = ScreenRect::new(win_rc.left, win_rc.top, win_rc.right, win_rc.bottom);
        let icons = enumerate_listview_icons(lv_hwnd)?;
        let total_icons = icons.len();

        let plan = compute_categorized_icon_cutouts(
            &icons,
            lv_win_screen,
            (client_origin.x, client_origin.y),
            monitors,
            categorized_names,
        );

        Ok((host, defview, lv_hwnd, lv_win_screen, client_rc, total_icons, plan))
    }

    /// Internal helper applying an already-computed `CategorizedMaskPlan` without re-enumerating
    /// `SysListView32` a second time.
    #[allow(clippy::too_many_arguments)]
    fn apply_plan(
        &mut self,
        host: HWND,
        defview: HWND,
        lv_hwnd: HWND,
        lv_win_screen: ScreenRect,
        client_rc: RECT,
        total_icons: usize,
        plan: CategorizedMaskPlan,
        monitors: &[MonitorInfo],
        categorized_names: &HashSet<String>,
        probe_state: CheapMaskProbeState,
    ) -> AppResult<usize> {
        self.last_diagnostics.clear();
        let target_names: Vec<&str> = monitors.iter().map(|m| m.short_name()).collect();
        self.last_diagnostics.push(format!(
            "handles: host={} defview={} listview={}",
            host.0 as isize, defview.0 as isize, lv_hwnd.0 as isize
        ));
        self.last_diagnostics.push(format!(
            "target_monitors={target_names:?} categorized_name_keys={}",
            categorized_names.len()
        ));
        self.last_diagnostics.push(format!(
            "lv_win_rect=({},{},{},{}) lv_client_rect=({},{},{},{})",
            lv_win_screen.left,
            lv_win_screen.top,
            lv_win_screen.right,
            lv_win_screen.bottom,
            client_rc.left,
            client_rc.top,
            client_rc.right,
            client_rc.bottom
        ));
        self.last_diagnostics.push(format!(
            "per_icon_mask: total_icons={} matched_hidden={} uncategorized_visible={} non_target_monitors={}",
            total_icons,
            plan.matched_count,
            plan.uncategorized_visible_count,
            total_icons.saturating_sub(plan.matched_count + plan.uncategorized_visible_count)
        ));
        if !plan.visible_sample_names.is_empty() {
            self.last_diagnostics.push(format!(
                "uncategorized_visible_sample={:?}",
                plan.visible_sample_names
            ));
        }

        if plan.lv_local.width() <= 0 || plan.lv_local.height() <= 0 {
            let msg = "SysListView32 reported empty bounds";
            self.last_diagnostics.push(format!("error: {msg}"));
            return Err(AppError::Win32(msg.into()));
        }

        if plan.cutout_rects.is_empty() {
            let set_rc = unsafe { SetWindowRgn(lv_hwnd, HRGN::default(), true) };
            self.last_diagnostics.push(format!(
                "SetWindowRgn(NULL, no cutouts): set_rc={set_rc}"
            ));
            repaint_desktop_surfaces(host, defview, lv_hwnd);
            self.stashed = false;
            self.last_mask_signature = Some((lv_win_screen, Vec::new()));
            self.last_probe_state = Some(probe_state);
            config::append_event_log(
                "icon_mask",
                &format!("Applied empty mask (0 cutouts across {total_icons} desktop icons)"),
            );
            return Ok(0);
        }

        unsafe {
            let rgn_result = CreateRectRgn(
                plan.lv_local.left,
                plan.lv_local.top,
                plan.lv_local.right,
                plan.lv_local.bottom,
            );
            if rgn_result.is_invalid() {
                let msg = "CreateRectRgn(lv_local) failed";
                self.last_diagnostics.push(format!("error: {msg}"));
                return Err(AppError::Win32(msg.into()));
            }

            let mut subtracted = 0usize;
            for rc in &plan.cutout_rects {
                let rgn_icon = CreateRectRgn(rc.left, rc.top, rc.right, rc.bottom);
                if rgn_icon.is_invalid() {
                    continue;
                }
                let combine_rc = CombineRgn(rgn_result, rgn_result, rgn_icon, RGN_DIFF);
                let _ = DeleteObject(rgn_icon);
                if combine_rc.0 != 0 {
                    subtracted += 1;
                }
            }

            let set_rc = SetWindowRgn(lv_hwnd, rgn_result, true);
            self.last_diagnostics.push(format!(
                "SetWindowRgn(per_icon RGN_DIFF): cutouts={} subtracted={} set_rc={set_rc}",
                plan.cutout_rects.len(),
                subtracted
            ));

            if set_rc == 0 {
                let _ = DeleteObject(rgn_result);
                let msg = "SetWindowRgn(SysListView32) returned 0";
                self.last_diagnostics.push(format!("error: {msg}"));
                return Err(AppError::Win32(msg.into()));
            }
        }

        // Win32 now owns `rgn_result`. Repaint desktop surfaces cleanly.
        repaint_desktop_surfaces(host, defview, lv_hwnd);
        self.stashed = true;
        self.last_mask_signature = Some((lv_win_screen, plan.cutout_rects));
        self.last_probe_state = Some(probe_state);
        config::append_event_log(
            "icon_mask",
            &format!(
                "Applied per-icon mask: matched_hidden={} uncategorized_visible={} total={total_icons}",
                plan.matched_count, plan.uncategorized_visible_count
            ),
        );
        Ok(plan.matched_count)
    }

    /// Applies per-icon bounding-rect `SetWindowRgn` masking on Explorer's `SysListView32`:
    /// - Subtracts **ONLY** the `LVIR_BOUNDS` bounding rects of icons sitting inside `monitors`
    ///   whose display name matches `categorized_names`.
    /// - Empty desktop wallpaper remains 100% active `SysListView32` (rubber-band selection marquee
    ///   and desktop right-click work normally!).
    /// - Newly dragged / uncategorized desktop shortcuts remain 100% VISIBLE until categorized!
    /// - Non-target monitors (e.g. far-left `DISPLAY3`) are NEVER touched!
    pub fn apply_categorized_icon_mask(
        &mut self,
        monitors: &[MonitorInfo],
        categorized_names: &HashSet<String>,
    ) -> AppResult<usize> {
        self.last_diagnostics.clear();
        let (host, defview, lv_hwnd, lv_win_screen, client_rc, total_icons, plan) =
            match Self::query_plan(monitors, categorized_names) {
                Ok(v) => v,
                Err(err) => {
                    self.last_diagnostics.push(format!("error: {err}"));
                    return Err(err);
                }
            };

        let probe_state = CheapMaskProbeState {
            lv_hwnd: lv_hwnd.0 as isize,
            lv_win_screen,
            item_count: total_icons,
            folder_fp: probe_desktop_folders(),
            monitors_key: build_monitors_key(monitors),
            categorized_fp: compute_categorized_fingerprint(categorized_names),
        };
        self.apply_plan(
            host,
            defview,
            lv_hwnd,
            lv_win_screen,
            client_rc,
            total_icons,
            plan,
            monitors,
            categorized_names,
            probe_state,
        )
    }

    /// Zero-injection periodic background refresh (~2s timer):
    /// 1. First checks ONLY cheap read-only signals (ZERO `OpenProcess`/`VirtualAllocEx`):
    ///    - `GetWindowRgn(lv_hwnd, probe_rgn)` (detects if Explorer wiped our region),
    ///    - `LVM_GETITEMCOUNT` via non-blocking `SendMessageTimeoutW`,
    ///    - `%USERPROFILE%\Desktop` & `%PUBLIC%\Desktop` folder mtime/entry count,
    ///    - `SysListView32` window rect, monitor set, and categorized-name fingerprint.
    /// 2. ONLY runs full `OpenProcess` + `VirtualAllocEx` enumeration (once!) when one of
    ///    those signals changed or Explorer wiped our region.
    /// Returns `Ok(None)` when unchanged (zero injection, zero flicker, zero repaints).
    pub fn refresh_categorized_mask_if_changed(
        &mut self,
        monitors: &[MonitorInfo],
        categorized_names: &HashSet<String>,
    ) -> AppResult<Option<usize>> {
        let Some((_host, _defview)) = find_desktop_host_and_defview() else {
            return Err(AppError::Win32(
                "Explorer desktop host/SHELLDLL_DefView is unavailable in this session".into(),
            ));
        };
        let lv_raw = find_desktop_listview_hwnd().ok_or_else(|| {
            AppError::Win32("Explorer desktop SysListView32 is unavailable in this session".into())
        })?;
        let lv_hwnd = HWND(lv_raw as *mut c_void);

        let mut win_rc = RECT::default();
        unsafe {
            GetWindowRect(lv_hwnd, &mut win_rc)
                .map_err(|e| AppError::Win32(format!("GetWindowRect(SysListView32) failed: {e}")))?;
        }
        let lv_win_screen = ScreenRect::new(win_rc.left, win_rc.top, win_rc.right, win_rc.bottom);
        let item_count = query_listview_item_count(lv_hwnd)?;
        let expected_cutouts = self
            .last_mask_signature
            .as_ref()
            .map_or(0, |(_, cutouts)| cutouts.len());
        let region_intact = if self.last_mask_signature.is_some() {
            probe_listview_region_intact(lv_hwnd, expected_cutouts)
        } else {
            false
        };

        let probe_state = CheapMaskProbeState {
            lv_hwnd: lv_raw,
            lv_win_screen,
            item_count,
            folder_fp: probe_desktop_folders(),
            monitors_key: build_monitors_key(monitors),
            categorized_fp: compute_categorized_fingerprint(categorized_names),
        };

        if self.last_mask_signature.is_some()
            && region_intact
            && self.last_probe_state.as_ref() == Some(&probe_state)
        {
            return Ok(None);
        }

        if !region_intact && self.last_mask_signature.is_some() {
            config::append_event_log(
                "icon_mask",
                "Explorer wiped SysListView32 window region; re-enumerating and re-applying mask",
            );
        }

        // Single query_plan() pass — never enumerate twice back-to-back!
        let (host, defview, lv_hwnd, lv_win_screen, client_rc, total_icons, plan) =
            Self::query_plan(monitors, categorized_names)?;

        let updated_probe = CheapMaskProbeState {
            lv_hwnd: lv_hwnd.0 as isize,
            lv_win_screen,
            item_count: total_icons,
            folder_fp: probe_state.folder_fp,
            monitors_key: probe_state.monitors_key,
            categorized_fp: probe_state.categorized_fp,
        };

        if region_intact {
            if let Some((prev_lv, prev_cutouts)) = &self.last_mask_signature {
                if *prev_lv == lv_win_screen && *prev_cutouts == plan.cutout_rects {
                    self.last_probe_state = Some(updated_probe);
                    return Ok(None);
                }
            }
        }

        let count = self.apply_plan(
            host,
            defview,
            lv_hwnd,
            lv_win_screen,
            client_rc,
            total_icons,
            plan,
            monitors,
            categorized_names,
            updated_probe,
        )?;
        Ok(Some(count))
    }

    /// Restores the full `SysListView32` window region (`SetWindowRgn(lv_hwnd, NULL, true)`),
    /// repaints the desktop cleanly, and also restores & removes any legacy
    /// `icon_positions_backup.json` from earlier versions if present.
    pub fn restore_main_monitor_icons(&mut self) -> AppResult<usize> {
        self.last_diagnostics.clear();
        self.last_mask_signature = None;
        self.last_probe_state = None;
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

    fn make_icon(
        index: usize,
        name: &str,
        lv_x: i32,
        lv_y: i32,
        screen_x: i32,
        screen_y: i32,
    ) -> EnumeratedDesktopIcon {
        EnumeratedDesktopIcon {
            index,
            name: name.into(),
            lv_x,
            lv_y,
            screen_x,
            screen_y,
            bounds_lv: ScreenRect::new(lv_x - 16, lv_y - 4, lv_x + 60, lv_y + 72),
        }
    }

    #[test]
    fn per_icon_mask_keeps_wallpaper_marquee_uncategorized_shortcuts_and_other_monitors_active() {
        let (primary, _) = three_monitor_setup();
        // Virtual screen across DISPLAY3 (-1920..0), DISPLAY1 (0..1920), DISPLAY2 (1920..3840).
        let lv_win_screen = ScreenRect::new(-1920, 0, 3840, 1080);
        let lv_client_origin = (-1920, 0);

        let icons = vec![
            // Far-left DISPLAY3 icon sharing a categorized name -> MUST stay 100% VISIBLE!
            make_icon(0, "Code Editor", 520, 120, -1400, 120),
            // Main DISPLAY1 categorized icons -> MUST be masked out!
            make_icon(1, "Code Editor", 1960, 40, 40, 40),
            make_icon(2, "Recycle Bin", 1960, 140, 40, 140),
            make_icon(3, "Notes.lnk", 2060, 40, 140, 40),
            // Main DISPLAY1 brand-new uncategorized shortcut (e.g. PowerShell) -> MUST stay 100% VISIBLE!
            make_icon(4, "PowerShell", 2160, 40, 240, 40),
            // Right DISPLAY2 icon sharing a categorized name -> MUST stay 100% VISIBLE!
            make_icon(5, "Code Editor", 3900, 40, 1980, 40),
        ];

        let categorized: HashSet<String> = ["code editor", "recycle bin", "notes"]
            .into_iter()
            .map(String::from)
            .collect();

        let plan = compute_categorized_icon_cutouts(
            &icons,
            lv_win_screen,
            lv_client_origin,
            &[primary],
            &categorized,
        );

        assert_eq!(plan.lv_local, ScreenRect::new(0, 0, 5760, 1080));
        assert_eq!(plan.matched_count, 3);
        assert_eq!(plan.uncategorized_visible_count, 1);
        assert_eq!(plan.visible_sample_names, vec!["PowerShell"]);
        assert_eq!(plan.cutout_rects.len(), 3);

        // Verify pure predicate AND real Win32 HRGN + CombineRgn(RGN_DIFF) + PtInRegion!
        unsafe {
            let rgn = CreateRectRgn(
                plan.lv_local.left,
                plan.lv_local.top,
                plan.lv_local.right,
                plan.lv_local.bottom,
            );
            assert!(!rgn.is_invalid());
            for rc in &plan.cutout_rects {
                let rgn_icon = CreateRectRgn(rc.left, rc.top, rc.right, rc.bottom);
                assert!(!rgn_icon.is_invalid());
                let combine = CombineRgn(rgn, rgn, rgn_icon, RGN_DIFF);
                assert_ne!(combine.0, 0);
                let _ = DeleteObject(rgn_icon);
            }

            // Categorized icons on DISPLAY1 are EXCLUDED (hidden):
            assert!(!is_point_visible_after_cutouts(1960, 40, plan.lv_local, &plan.cutout_rects));
            assert!(!PtInRegion(rgn, 1960, 40).as_bool());
            assert!(!PtInRegion(rgn, 1960, 140).as_bool());
            assert!(!PtInRegion(rgn, 2060, 40).as_bool());

            // Uncategorized PowerShell shortcut on DISPLAY1 stays 100% ACTIVE & VISIBLE:
            assert!(is_point_visible_after_cutouts(2160, 40, plan.lv_local, &plan.cutout_rects));
            assert!(PtInRegion(rgn, 2160, 40).as_bool());

            // Empty wallpaper on DISPLAY1 stays 100% ACTIVE (rubber-band selection marquee works!):
            assert!(is_point_visible_after_cutouts(2800, 540, plan.lv_local, &plan.cutout_rects));
            assert!(PtInRegion(rgn, 2800, 540).as_bool());
            assert!(PtInRegion(rgn, 3400, 900).as_bool());

            // Far-left DISPLAY3 & right DISPLAY2 icons stay 100% ACTIVE & VISIBLE even on name match:
            assert!(PtInRegion(rgn, 520, 120).as_bool());
            assert!(PtInRegion(rgn, 3900, 40).as_bool());

            let _ = DeleteObject(rgn);
        }
    }

    #[test]
    fn icon_name_matching_handles_case_lnk_url_and_recycle_bin() {
        let names: HashSet<String> = [
            "terminal",
            "web docs",
            "photo.png",
            "recycle bin",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        assert!(icon_matches_categorized_names("Terminal", &names));
        assert!(icon_matches_categorized_names("Terminal.lnk", &names));
        assert!(icon_matches_categorized_names("Web Docs.url", &names));
        assert!(icon_matches_categorized_names("Photo.PNG", &names));
        assert!(icon_matches_categorized_names("Recycle Bin", &names));
        assert!(!icon_matches_categorized_names("PowerShell", &names));
        assert!(!icon_matches_categorized_names("", &names));
    }

    #[test]
    fn primary_monitor_filter_never_selects_far_left_or_right_icons() {
        let (primary, _) = three_monitor_setup();

        let icons = vec![
            // Far-left DISPLAY3 icons (x < 0) — MUST NEVER be selected
            make_icon(0, "sample_photo.webp", 525, 980, -1395, 980),
            make_icon(1, "Workspace Shortcut.lnk", 1650, 980, -270, 980),
            make_icon(2, "BoundaryLeftEdge", 1919, 500, -1, 500),
            // Main DISPLAY1 icons (0 <= x < 1920, 0 <= y < 1080) — MUST be selected
            make_icon(3, "Recycle Bin", 1920, 0, 0, 0),
            make_icon(4, "Studio Recorder", 2520, 392, 600, 392),
            make_icon(5, "MainBottomRight", 3839, 1079, 1919, 1079),
            // Right DISPLAY2 icon (x >= 1920) — MUST NEVER be selected
            make_icon(6, "RightMonitorIcon", 3840, 100, 1920, 100),
        ];

        let filtered = filter_primary_monitor_icons(&icons, primary.bounds);
        let names: Vec<&str> = filtered.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["Recycle Bin", "Studio Recorder", "MainBottomRight"]);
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
            make_icon(0, "SharedName.jpg", 1125, 980, -795, 980), // DISPLAY3
            make_icon(1, "Photo Editor", 4020, 100, 2100, 100),   // DISPLAY2
            make_icon(2, "Photo Editor", 2520, 2280, 600, 2280),  // Stashed off DISPLAY1
        ];

        let matches = match_restore_candidates(&saved, &current, primary.bounds);
        assert_eq!(matches, vec![(2, 2520, 98)]);
    }

    #[test]
    fn resolve_monitor_matches_full_and_short_device_names() {
        let (_, monitors) = three_monitor_setup();
        assert_eq!(
            resolve_monitor(&monitors, Some("\\\\.\\DISPLAY2")).name,
            "\\\\.\\DISPLAY2"
        );
        assert_eq!(
            resolve_monitor(&monitors, Some("DISPLAY3")).name,
            "\\\\.\\DISPLAY3"
        );
        assert!(resolve_monitor(&monitors, Some("DISPLAY99")).is_primary);
        assert!(resolve_monitor(&monitors, None).is_primary);
    }

    #[test]
    fn per_icon_mask_handles_empty_or_inverted_monitor_bounds_without_panic() {
        let degenerate_mon = MonitorInfo {
            name: "\\\\.\\DISPLAY_BAD".into(),
            bounds: ScreenRect::new(500, 500, 500, 500),
            work_area: ScreenRect::new(500, 500, 500, 500),
            dpi: 96,
            is_primary: true,
        };
        let icons = vec![make_icon(0, "Games", 500, 500, 500, 500)];
        let names: HashSet<String> = ["games".to_string()].into_iter().collect();
        let plan = compute_categorized_icon_cutouts(
            &icons,
            ScreenRect::new(0, 0, 1920, 1080),
            (0, 0),
            &[degenerate_mon],
            &names,
        );
        assert!(plan.cutout_rects.is_empty());
    }

    #[test]
    fn send_listview_message_timeout_fails_cleanly_on_invalid_hwnd() {
        let res = send_listview_message_timeout(
            HWND::default(),
            LVM_GETITEMCOUNT,
            WPARAM(0),
            LPARAM(0),
            LISTVIEW_MSG_TIMEOUT_MS,
        );
        assert!(res.is_err());

        // Bogus non-null HWND must fail cleanly rather than hanging or panicking.
        let res_bogus = send_listview_message_timeout(
            HWND(0xDEAD_BEEFu64 as usize as *mut c_void),
            LVM_GETITEMCOUNT,
            WPARAM(0),
            LPARAM(0),
            50,
        );
        assert!(res_bogus.is_err());
    }

    #[test]
    fn region_intact_predicate_and_categorized_fingerprint_detect_changes() {
        // When cutouts > 0, only COMPLEXREGION (3) means our mask is intact;
        // RGN_ERROR (0), NULLREGION (1), and SIMPLEREGION (2) mean Explorer wiped it!
        assert!(is_window_rgn_type_intact(COMPLEXREGION.0, 5));
        assert!(!is_window_rgn_type_intact(RGN_ERROR.0, 5));
        assert!(!is_window_rgn_type_intact(1, 5)); // NULLREGION
        assert!(!is_window_rgn_type_intact(SIMPLEREGION.0, 5));

        // When cutouts == 0, RGN_ERROR (no custom region) or SIMPLEREGION is intact.
        assert!(is_window_rgn_type_intact(RGN_ERROR.0, 0));
        assert!(is_window_rgn_type_intact(SIMPLEREGION.0, 0));

        // Order-independent fingerprint
        let set_a: HashSet<String> = ["games", "work", "notes"].into_iter().map(String::from).collect();
        let set_b: HashSet<String> = ["notes", "games", "work"].into_iter().map(String::from).collect();
        let set_c: HashSet<String> = ["games", "work", "media"].into_iter().map(String::from).collect();
        assert_eq!(
            compute_categorized_fingerprint(&set_a),
            compute_categorized_fingerprint(&set_b)
        );
        assert_ne!(
            compute_categorized_fingerprint(&set_a),
            compute_categorized_fingerprint(&set_c)
        );
    }
}
