//! Monitor enumeration, DPI awareness, `Progman`/`WorkerW` desktop host lookup, and reversible
//! Zero-Ghost Off-Screen Icon Parking for categorized Windows Desktop `SysListView32` icons:
//! - ZERO `SetWindowRgn` cutouts (eliminates all desktop marquee ghost boxes forever!).
//! - Clears `LVS_EX_SNAPTOGRID` in-memory ONLY (never touches registry `FFlags`).
//! - Persists exact original `(name, lv_x, lv_y)` + `had_snap_to_grid` atomically before parking
//!   ONLY categorized icons on target monitors to `(orig_lv_x, stash_y)` strictly above every
//!   connected monitor.
//! - Leaves uncategorized target-monitor icons and all non-target monitors (`DISPLAY2`/`DISPLAY3`)
//!   100% untouched & visible.
//! - Cleanly restores exact original positions FIRST, THEN restores `LVS_EX_SNAPTOGRID` on exit,
//!   toggle, `--restore-icons`, panic/SEH crash, `Drop`, or Guardian recovery.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashSet;
use std::ffi::{c_void, OsString};
use std::fs::{self, File};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::os::windows::ffi::OsStringExt;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, HANDLE, HWND, LPARAM, POINT, RECT, TRUE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateRectRgn, DeleteObject, EnumDisplayMonitors, GetMonitorInfoW,
    GetWindowRgn, InvalidateRect, RedrawWindow, SetWindowRgn, HDC, HMONITOR, HRGN, MONITORINFOEXW,
    RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RGN_ERROR,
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
    EnumWindows, FindWindowExW, FindWindowW, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, SendMessageTimeoutW, GWL_STYLE, MONITORINFOF_PRIMARY,
    SMTO_ABORTIFHUNG, SMTO_NORMAL,
};

use crate::config;
use crate::types::{
    AppError, AppResult, DesktopIconBackup, DesktopIconPos, MonitorInfo, ScreenRect,
};

/// Maximum UTF-16 code units read per desktop icon label.
const MAX_ICON_TEXT_LEN: usize = 260;

/// Timeout in milliseconds for cross-process `SendMessageTimeoutW` calls into Explorer's `SysListView32`.
/// Guarantees an unresponsive Explorer window can NEVER freeze TileDock.
pub const LISTVIEW_MSG_TIMEOUT_MS: u32 = 150;

/// Win32 ListView extended style bit for "Align icons to grid" (`LVS_EX_SNAPTOGRID`).
pub const LVS_EX_SNAPTOGRID: usize = 0x0008_0000;

/// Win32 `LVM_GETEXTENDEDLISTVIEWSTYLE` message.
pub const LVM_GETEXTENDEDLISTVIEWSTYLE: u32 = 0x1037;

/// Win32 `LVM_SETEXTENDEDLISTVIEWSTYLE` message.
pub const LVM_SETEXTENDEDLISTVIEWSTYLE: u32 = 0x1036;

/// Vertical margin (in pixels) strictly above the top of all connected monitors used to park icons.
pub const STASH_Y_MARGIN_PX: i32 = 2000;

/// Tolerance window below `stash_y` (`lv_y <= stash_y + 200`) used to identify parked icons.
pub const STASH_Y_TOLERANCE_PX: i32 = 200;

static BACKUP_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

fn find_listview_under_defview(defview: HWND) -> Option<HWND> {
    unsafe {
        FindWindowExW(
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
        })
    }
}

/// Locates Explorer's desktop `SysListView32` under `SHELLDLL_DefView`.
pub fn find_desktop_listview_hwnd() -> Option<isize> {
    let (_, defview) = find_desktop_host_and_defview()?;
    find_listview_under_defview(defview).map(|lv| lv.0 as isize)
}

/// Clears any legacy custom `SetWindowRgn` on `SysListView32` (returns `true` if a region was present
/// and cleared). Never creates a cutout region.
fn clear_legacy_listview_rgn(lv_hwnd: HWND) -> bool {
    unsafe {
        let probe_rgn = CreateRectRgn(0, 0, 0, 0);
        if probe_rgn.is_invalid() {
            let _ = SetWindowRgn(lv_hwnd, HRGN::default(), true);
            return true;
        }
        let rgn_type = GetWindowRgn(lv_hwnd, probe_rgn);
        let _ = DeleteObject(probe_rgn);
        if rgn_type != RGN_ERROR {
            let _ = SetWindowRgn(lv_hwnd, HRGN::default(), true);
            return true;
        }
        false
    }
}

/// Emergency restoration of Explorer's desktop `SysListView32`:
/// 1. Immediately clears any legacy `SetWindowRgn(lv_hwnd, NULL, true)` + invalidates (allocation-free).
/// 2. Inside `catch_unwind`, loads `%APPDATA%\TileDock\icon_positions_backup.json` (if present),
///    restores every off-screen parked icon back to its exact original `(orig_lv_x, orig_lv_y)` FIRST,
///    THEN restores `LVS_EX_SNAPTOGRID` if `had_snap_to_grid == true`, deletes the backup file, and
///    repaints `SysListView32`.
///
/// Safe to invoke from `std::panic::set_hook`, Win32 `SetUnhandledExceptionFilter`, `Drop`,
/// and the Guardian supervisor whenever a worker terminates unexpectedly.
pub fn emergency_restore_listview_rgn() {
    let Some((host, defview)) = find_desktop_host_and_defview() else {
        return;
    };
    let Some(lv_hwnd) = find_listview_under_defview(defview) else {
        return;
    };

    unsafe {
        let _ = SetWindowRgn(lv_hwnd, HRGN::default(), true);
        let _ = InvalidateRect(lv_hwnd, None, true);
        let _ = InvalidateRect(defview, None, true);
        let _ = InvalidateRect(host, None, true);
    }

    let _ = panic::catch_unwind(AssertUnwindSafe(|| {
        if let Ok(backup_path) = config::icon_backup_path() {
            if backup_path.exists() {
                let mut _diag = Vec::new();
                let _ = restore_backup_on_listview(host, defview, lv_hwnd, &backup_path, &mut _diag);
            }
        }
    }));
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

fn get_listview_ex_style(lv_hwnd: HWND) -> AppResult<usize> {
    send_listview_message_timeout(
        lv_hwnd,
        LVM_GETEXTENDEDLISTVIEWSTYLE,
        WPARAM(0),
        LPARAM(0),
        LISTVIEW_MSG_TIMEOUT_MS,
    )
}

fn set_listview_snap_to_grid(lv_hwnd: HWND, enabled: bool) -> AppResult<usize> {
    let val = if enabled { LVS_EX_SNAPTOGRID } else { 0 };
    send_listview_message_timeout(
        lv_hwnd,
        LVM_SETEXTENDEDLISTVIEWSTYLE,
        WPARAM(LVS_EX_SNAPTOGRID),
        LPARAM(val as isize),
        LISTVIEW_MSG_TIMEOUT_MS,
    )
}

/// Single enumerated desktop icon with ListView-client position and virtual-screen position.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumeratedDesktopIcon {
    pub index: usize,
    pub name: String,
    pub lv_x: i32,
    pub lv_y: i32,
    pub screen_x: i32,
    pub screen_y: i32,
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

/// Computes the ListView-client Y coordinate (`stash_y = min_all_monitors_top_lv - 2000`) used to
/// park categorized desktop icons strictly above every connected monitor in virtual space, even in
/// multi-row monitor arrangements.
pub fn compute_stash_y_lv(all_monitors: &[MonitorInfo], lv_client_origin_screen: (i32, i32)) -> i32 {
    let min_top_lv = all_monitors
        .iter()
        .map(|m| m.bounds.top - lv_client_origin_screen.1)
        .min()
        .unwrap_or(0)
        .min(0);
    min_top_lv - STASH_Y_MARGIN_PX
}

/// Returns `true` if a ListView-client Y coordinate is in the off-screen parking band
/// (`lv_y <= stash_y + 200`).
pub fn is_parked_lv_y(lv_y: i32, stash_y: i32) -> bool {
    lv_y <= stash_y + STASH_Y_TOLERANCE_PX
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

/// A planned off-screen parking move for a single categorized desktop icon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParkMove {
    pub index: usize,
    pub orig_lv_x: i32,
    pub orig_lv_y: i32,
    pub target_lv_x: i32,
    pub target_lv_y: i32,
}

/// Pure incremental sync plan for Zero-Ghost Off-Screen Icon Parking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffscreenParkPlan {
    /// Updated full list of backed-up original positions for every icon that should remain parked.
    pub next_backup_icons: Vec<DesktopIconPos>,
    /// Icons to move to `(orig_lv_x, stash_y)` (either newly categorized or re-parked after snap).
    pub to_park: Vec<ParkMove>,
    /// Previously parked icons to restore immediately to `(orig_lv_x, orig_lv_y)` because they were
    /// removed from categories or their monitor is no longer a target monitor.
    pub to_restore: Vec<(usize, i32, i32)>,
    /// Count of categorized icons already parked off-screen at `stash_y` (zero move needed).
    pub already_parked_count: usize,
    /// Count of uncategorized desktop icons left 100% visible on target monitors.
    pub uncategorized_visible_count: usize,
    /// Count of icons on non-target monitors (e.g. `DISPLAY2`/`DISPLAY3`) left 100% untouched.
    pub non_target_monitor_count: usize,
    /// Sample names of visible uncategorized icons on target monitors (for diagnostics).
    pub visible_sample_names: Vec<String>,
}

impl OffscreenParkPlan {
    /// Total categorized icons parked (already parked + newly parked in this sync).
    pub fn total_parked_count(&self) -> usize {
        self.next_backup_icons.len()
    }
}

fn find_matching_parked_backup_idx(
    icon: &EnumeratedDesktopIcon,
    existing: &[DesktopIconPos],
    used: &HashSet<usize>,
) -> Option<usize> {
    // 1. Exact name + exact/near lv_x (disambiguates duplicate names like two "Bambu Studio" icons!)
    if let Some((idx, _)) = existing
        .iter()
        .enumerate()
        .filter(|(i, s)| !used.contains(i) && s.name == icon.name && (s.lv_x - icon.lv_x).abs() <= 4)
        .min_by_key(|(_, s)| (s.lv_x - icon.lv_x).abs())
    {
        return Some(idx);
    }
    // 2. Case-insensitive name + exact/near lv_x
    if let Some((idx, _)) = existing
        .iter()
        .enumerate()
        .filter(|(i, s)| {
            !used.contains(i)
                && s.name.eq_ignore_ascii_case(&icon.name)
                && (s.lv_x - icon.lv_x).abs() <= 4
        })
        .min_by_key(|(_, s)| (s.lv_x - icon.lv_x).abs())
    {
        return Some(idx);
    }
    // 3. Exact name + closest lv_x
    if let Some((idx, _)) = existing
        .iter()
        .enumerate()
        .filter(|(i, s)| !used.contains(i) && s.name == icon.name)
        .min_by_key(|(_, s)| (s.lv_x - icon.lv_x).abs())
    {
        return Some(idx);
    }
    // 4. Case-insensitive name + closest lv_x
    existing
        .iter()
        .enumerate()
        .filter(|(i, s)| !used.contains(i) && s.name.eq_ignore_ascii_case(&icon.name))
        .min_by_key(|(_, s)| (s.lv_x - icon.lv_x).abs())
        .map(|(idx, _)| idx)
}

fn find_matching_original_backup_idx(
    icon: &EnumeratedDesktopIcon,
    existing: &[DesktopIconPos],
    used: &HashSet<usize>,
    target_monitors: &[MonitorInfo],
    origin: (i32, i32),
    stash_y: i32,
) -> Option<usize> {
    let is_valid_original = |s: &DesktopIconPos| {
        if is_parked_lv_y(s.lv_y, stash_y) {
            return false;
        }
        let sx = s.lv_x + origin.0;
        let sy = s.lv_y + origin.1;
        target_monitors.iter().any(|m| m.bounds.contains(sx, sy))
    };

    // Prefer exact name & closest original coords
    if let Some((idx, _)) = existing
        .iter()
        .enumerate()
        .filter(|(i, s)| !used.contains(i) && s.name == icon.name && is_valid_original(s))
        .min_by_key(|(_, s)| (s.lv_x - icon.lv_x).abs() + (s.lv_y - icon.lv_y).abs())
    {
        return Some(idx);
    }
    // Fallback to case-insensitive name & closest original coords
    existing
        .iter()
        .enumerate()
        .filter(|(i, s)| {
            !used.contains(i) && s.name.eq_ignore_ascii_case(&icon.name) && is_valid_original(s)
        })
        .min_by_key(|(_, s)| (s.lv_x - icon.lv_x).abs() + (s.lv_y - icon.lv_y).abs())
        .map(|(idx, _)| idx)
}

/// Pure incremental planner for Zero-Ghost Off-Screen Icon Parking:
/// - Pass 1 (currently parked off-screen icons, `lv_y <= stash_y + 200`):
///   - Matches against `existing_backup` (never overwrites original coords with `stash_y`!).
///   - Still categorized & original monitor in `target_monitors`: keeps parked & preserves original coords.
///   - Uncategorized or monitor removed from `target_monitors`: schedules restore to `(orig_lv_x, orig_lv_y)`
///     and removes from backup!
/// - Pass 2 (visible on-screen icons, `lv_y > stash_y + 200`):
///   - Strictly ignores icons outside `target_monitors` (`DISPLAY2`/`DISPLAY3` NEVER touched!).
///   - Categorized icons on `target_monitors`: preserves original coords if already backed up (e.g. after
///     Explorer restart / grid snap) or records current `(lv_x, lv_y)`, and schedules park at `(orig_lv_x, stash_y)`.
///   - Uncategorized icons on `target_monitors`: left 100% visible & untouched.
pub fn plan_offscreen_park_sync(
    current_icons: &[EnumeratedDesktopIcon],
    existing_backup: Option<&DesktopIconBackup>,
    target_monitors: &[MonitorInfo],
    categorized_names: &HashSet<String>,
    lv_client_origin_screen: (i32, i32),
    stash_y: i32,
) -> OffscreenParkPlan {
    let existing_list: &[DesktopIconPos] = existing_backup
        .map(|b| b.icons.as_slice())
        .unwrap_or(&[]);
    let mut used_backup: HashSet<usize> = HashSet::new();

    let mut next_backup_icons = Vec::new();
    let mut to_park = Vec::new();
    let mut to_restore = Vec::new();
    let mut already_parked_count = 0usize;
    let mut uncategorized_visible_count = 0usize;
    let mut non_target_monitor_count = 0usize;
    let mut visible_sample_names = Vec::new();

    // Pass 1: Icons already parked off-screen (`lv_y <= stash_y + 200`).
    for icon in current_icons {
        if !is_parked_lv_y(icon.lv_y, stash_y) {
            continue;
        }
        let Some(bak_idx) = find_matching_parked_backup_idx(icon, existing_list, &used_backup)
        else {
            continue;
        };
        used_backup.insert(bak_idx);
        let saved = &existing_list[bak_idx];

        let orig_screen_x = saved.lv_x + lv_client_origin_screen.0;
        let orig_screen_y = saved.lv_y + lv_client_origin_screen.1;
        let orig_on_target = target_monitors
            .iter()
            .any(|m| m.bounds.contains(orig_screen_x, orig_screen_y));

        if orig_on_target && icon_matches_categorized_names(&icon.name, categorized_names) {
            next_backup_icons.push(saved.clone());
            already_parked_count += 1;
        } else {
            to_restore.push((icon.index, saved.lv_x, saved.lv_y));
        }
    }

    // Pass 2: Visible on-screen icons (`lv_y > stash_y + 200`).
    for icon in current_icons {
        if is_parked_lv_y(icon.lv_y, stash_y) {
            continue;
        }
        let on_target = target_monitors
            .iter()
            .any(|m| m.bounds.contains(icon.screen_x, icon.screen_y));
        if !on_target {
            non_target_monitor_count += 1;
            continue;
        }

        if icon_matches_categorized_names(&icon.name, categorized_names) {
            // Preserve existing original backup coords if Explorer snapped a parked icon back on-screen;
            // NEVER overwrite original coords with a stashed Y coordinate.
            let saved = if let Some(bak_idx) = find_matching_original_backup_idx(
                icon,
                existing_list,
                &used_backup,
                target_monitors,
                lv_client_origin_screen,
                stash_y,
            ) {
                used_backup.insert(bak_idx);
                existing_list[bak_idx].clone()
            } else {
                DesktopIconPos {
                    name: icon.name.clone(),
                    lv_x: icon.lv_x,
                    lv_y: icon.lv_y,
                }
            };

            let target_x = saved.lv_x;
            let orig_x = saved.lv_x;
            let orig_y = saved.lv_y;
            next_backup_icons.push(saved);
            to_park.push(ParkMove {
                index: icon.index,
                orig_lv_x: orig_x,
                orig_lv_y: orig_y,
                target_lv_x: target_x,
                target_lv_y: stash_y,
            });
        } else {
            uncategorized_visible_count += 1;
            if visible_sample_names.len() < 12 {
                visible_sample_names.push(icon.name.clone());
            }
        }
    }

    OffscreenParkPlan {
        next_backup_icons,
        to_park,
        to_restore,
        already_parked_count,
        uncategorized_visible_count,
        non_target_monitor_count,
        visible_sample_names,
    }
}

/// Pure predicate: returns `true` ONLY when `icon` is currently parked off-screen (either in the
/// `lv_y <= stash_y + 200` off-screen band, or outside every connected monitor vertically in a
/// legacy stash band). Strictly rejects every visible icon on `DISPLAY1`, `DISPLAY2`, or `DISPLAY3`.
pub fn is_icon_parked_offscreen(
    icon: &EnumeratedDesktopIcon,
    all_monitors: &[MonitorInfo],
    stash_y: i32,
) -> bool {
    if is_parked_lv_y(icon.lv_y, stash_y) {
        return true;
    }
    if all_monitors
        .iter()
        .any(|m| m.bounds.contains(icon.screen_x, icon.screen_y))
    {
        return false;
    }
    let min_top = all_monitors.iter().map(|m| m.bounds.top).min().unwrap_or(0);
    let max_bottom = all_monitors
        .iter()
        .map(|m| m.bounds.bottom)
        .max()
        .unwrap_or(1080);
    icon.screen_y <= min_top - 100 || icon.screen_y >= max_bottom + 100
}

/// Pure matcher for off-screen restore: matches ONLY icons currently parked off-screen (strictly
/// excluding every visible icon on `DISPLAY3`, `DISPLAY2`, and `DISPLAY1`, even on name collision!).
/// Prefers exact `(name, lv_x)` matches so duplicate-name icons restore to their exact original slots.
pub fn match_parked_restore_candidates(
    saved_icons: &[DesktopIconPos],
    current_icons: &[EnumeratedDesktopIcon],
    all_monitors: &[MonitorInfo],
    stash_y: i32,
) -> Vec<(usize, i32, i32)> {
    let parked_candidates: Vec<&EnumeratedDesktopIcon> = current_icons
        .iter()
        .filter(|ic| is_icon_parked_offscreen(ic, all_monitors, stash_y))
        .collect();

    let mut used_indices: HashSet<usize> = HashSet::new();
    let mut matches = Vec::new();

    for saved in saved_icons {
        let matched = parked_candidates
            .iter()
            .filter(|ic| {
                !used_indices.contains(&ic.index)
                    && ic.name == saved.name
                    && (ic.lv_x - saved.lv_x).abs() <= 4
            })
            .min_by_key(|ic| (ic.lv_x - saved.lv_x).abs())
            .or_else(|| {
                parked_candidates
                    .iter()
                    .filter(|ic| {
                        !used_indices.contains(&ic.index)
                            && ic.name.eq_ignore_ascii_case(&saved.name)
                            && (ic.lv_x - saved.lv_x).abs() <= 4
                    })
                    .min_by_key(|ic| (ic.lv_x - saved.lv_x).abs())
            })
            .or_else(|| {
                parked_candidates
                    .iter()
                    .filter(|ic| !used_indices.contains(&ic.index) && ic.name == saved.name)
                    .min_by_key(|ic| (ic.lv_x - saved.lv_x).abs())
            })
            .or_else(|| {
                parked_candidates
                    .iter()
                    .filter(|ic| {
                        !used_indices.contains(&ic.index)
                            && ic.name.eq_ignore_ascii_case(&saved.name)
                    })
                    .min_by_key(|ic| (ic.lv_x - saved.lv_x).abs())
            });

        if let Some(icon) = matched {
            used_indices.insert(icon.index);
            matches.push((icon.index, saved.lv_x, saved.lv_y));
        }
    }

    matches
}

/// Pure predicate for single-monitor off-screen restore: returns `true` ONLY for icons stashed
/// off-screen in `main_monitor`'s X band. Strictly rejects icons on `DISPLAY3`/`DISPLAY2` or visible icons.
pub fn is_restore_candidate(icon: &EnumeratedDesktopIcon, main_monitor: ScreenRect) -> bool {
    let in_primary_x = icon.screen_x >= main_monitor.left && icon.screen_x < main_monitor.right;
    in_primary_x
        && (icon.screen_y >= main_monitor.bottom + 100 || icon.screen_y <= main_monitor.top - 100)
}

/// Pure matcher for main-monitor off-screen restore (strictly excludes non-primary monitors and
/// visible icons even on name collision).
pub fn match_restore_candidates(
    saved_icons: &[DesktopIconPos],
    current_icons: &[EnumeratedDesktopIcon],
    main_monitor: ScreenRect,
) -> Vec<(usize, i32, i32)> {
    let candidates: Vec<&EnumeratedDesktopIcon> = current_icons
        .iter()
        .filter(|ic| is_restore_candidate(ic, main_monitor))
        .collect();

    let mut used_indices: HashSet<usize> = HashSet::new();
    let mut matches = Vec::new();

    for saved in saved_icons {
        let matched = candidates
            .iter()
            .filter(|ic| {
                !used_indices.contains(&ic.index)
                    && ic.name == saved.name
                    && (ic.lv_x - saved.lv_x).abs() <= 4
            })
            .min_by_key(|ic| (ic.lv_x - saved.lv_x).abs())
            .or_else(|| {
                candidates
                    .iter()
                    .filter(|ic| !used_indices.contains(&ic.index) && ic.name == saved.name)
                    .min_by_key(|ic| (ic.lv_x - saved.lv_x).abs())
            })
            .or_else(|| {
                candidates
                    .iter()
                    .filter(|ic| {
                        !used_indices.contains(&ic.index)
                            && ic.name.eq_ignore_ascii_case(&saved.name)
                    })
                    .min_by_key(|ic| (ic.lv_x - saved.lv_x).abs())
            });

        if let Some(icon) = matched {
            used_indices.insert(icon.index);
            matches.push((icon.index, saved.lv_x, saved.lv_y));
        }
    }

    matches
}

/// Executes the strictly ordered restore sequence:
/// 1. Moves every matched icon back to its exact original `(orig_lv_x, orig_lv_y)` FIRST (while
///    `LVS_EX_SNAPTOGRID` is still disabled so Explorer never snaps/bumps icons prematurely).
/// 2. ONLY AFTER all positions are restored, re-enables `LVS_EX_SNAPTOGRID` if `had_snap_to_grid`.
pub fn execute_restore_sequence<FM, FS>(
    matches: &[(usize, i32, i32)],
    had_snap_to_grid: bool,
    mut move_icon: FM,
    mut restore_snap_to_grid: FS,
) -> usize
where
    FM: FnMut(usize, i32, i32) -> bool,
    FS: FnMut(),
{
    let mut restored = 0usize;
    for &(index, lv_x, lv_y) in matches {
        if move_icon(index, lv_x, lv_y) {
            restored += 1;
        }
    }
    if had_snap_to_grid {
        restore_snap_to_grid();
    }
    restored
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
    let text_region_size = ((std::mem::size_of::<LVITEMW>() + 7) & !7)
        + MAX_ICON_TEXT_LEN * std::mem::size_of::<u16>()
        + 16;
    let text_buf = RemoteBuffer::alloc(hproc.0, text_region_size)?;

    let count = count.min(8192);
    let mut items = Vec::with_capacity(count);
    for idx in 0..count {
        // Desktop icons can be added/removed concurrently by Explorer during enumeration;
        // skip transient missing indices cleanly instead of failing the entire pass.
        let Ok((lv_x, lv_y)) = read_icon_position(lv_hwnd, hproc.0, pt_buf.ptr, idx) else {
            continue;
        };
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
        });
    }
    Ok(items)
}

fn load_backup(path: &Path) -> Option<DesktopIconBackup> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

/// Atomically writes `DesktopIconBackup` to disk (temp file + `sync_all` + rename).
pub fn save_backup_atomic(backup: &DesktopIconBackup, path: &Path) -> AppResult<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let json = serde_json::to_string_pretty(backup)?;
    let seq = BACKUP_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "icon_positions_backup.json".to_string());
    let tmp_name = format!("{file_name}.{pid}.{seq}.tmp");
    let tmp_path = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    };

    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp_path)?;
        f.write_all(json.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(AppError::Io(err));
    }

    if let Err(rename_err) = fs::rename(&tmp_path, path) {
        if let Err(copy_err) = fs::copy(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(AppError::Io(std::io::Error::new(
                copy_err.kind(),
                format!(
                    "atomic backup save failed (rename: {rename_err}; fallback copy: {copy_err})"
                ),
            )));
        }
        let _ = fs::remove_file(&tmp_path);
    }

    Ok(())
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

/// Shared restore routine used by `DesktopIconManager::restore_main_monitor_icons` and
/// `emergency_restore_listview_rgn`:
/// 1. Clears any legacy `SetWindowRgn(lv_hwnd, NULL, true)`.
/// 2. Loads `DesktopIconBackup` (if present), matches ONLY currently parked off-screen icons
///    (strictly excluding `DISPLAY3`/`DISPLAY2`/visible icons), moves every backed-up icon back to
///    its exact original `(orig_lv_x, orig_lv_y)` FIRST, THEN restores `LVS_EX_SNAPTOGRID` if
///    `backup.had_snap_to_grid == true`, deletes the backup file, and repaints `SysListView32`.
fn restore_backup_on_listview(
    host: HWND,
    defview: HWND,
    lv_hwnd: HWND,
    backup_path: &Path,
    diagnostics: &mut Vec<String>,
) -> AppResult<usize> {
    let set_rc = unsafe { SetWindowRgn(lv_hwnd, HRGN::default(), true) };
    diagnostics.push(format!("SetWindowRgn(NULL) restore set_rc={set_rc}"));

    let mut restored = 0usize;
    if let Some(backup) = load_backup(backup_path) {
        diagnostics.push(format!(
            "backup_restore: path={} icons={} had_snap_to_grid={}",
            backup_path.display(),
            backup.icons.len(),
            backup.had_snap_to_grid
        ));

        let all_monitors = enumerate_monitors();
        let mut client_origin = POINT { x: 0, y: 0 };
        unsafe {
            let _ = ClientToScreen(lv_hwnd, &mut client_origin);
        }
        let stash_y = compute_stash_y_lv(&all_monitors, (client_origin.x, client_origin.y));

        if let Ok(current_icons) = enumerate_listview_icons(lv_hwnd) {
            let matches = match_parked_restore_candidates(
                &backup.icons,
                &current_icons,
                &all_monitors,
                stash_y,
            );
            diagnostics.push(format!(
                "backup_restore: matched_parked={} total_current={} stash_y={stash_y}",
                matches.len(),
                current_icons.len()
            ));

            if let Ok(hproc) = open_listview_process(lv_hwnd) {
                if let Ok(pt_buf) = RemoteBuffer::alloc(hproc.0, std::mem::size_of::<POINT>()) {
                    restored = execute_restore_sequence(
                        &matches,
                        backup.had_snap_to_grid,
                        |index, lv_x, lv_y| {
                            write_icon_position(lv_hwnd, hproc.0, pt_buf.ptr, index, lv_x, lv_y)
                                .is_ok()
                        },
                        || {
                            let _ = set_listview_snap_to_grid(lv_hwnd, true);
                        },
                    );
                } else if backup.had_snap_to_grid {
                    let _ = set_listview_snap_to_grid(lv_hwnd, true);
                }
            } else if backup.had_snap_to_grid {
                let _ = set_listview_snap_to_grid(lv_hwnd, true);
            }
        } else if backup.had_snap_to_grid {
            let _ = set_listview_snap_to_grid(lv_hwnd, true);
        }

        let _ = fs::remove_file(backup_path);
        diagnostics.push(format!(
            "backup_restore_complete: restored={restored} restored_snap_to_grid={}",
            backup.had_snap_to_grid
        ));
    }

    repaint_desktop_surfaces(host, defview, lv_hwnd);
    Ok(restored)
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
    let mtime = fs::metadata(dir)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos());
    let count = fs::read_dir(dir).ok().map(|rd| rd.count()).unwrap_or(0);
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct CheapParkProbeState {
    lv_hwnd: isize,
    lv_win_screen: ScreenRect,
    item_count: usize,
    snap_to_grid_enabled: bool,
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

/// Manages reversible Zero-Ghost Off-Screen Icon Parking & restoration of categorized desktop icons
/// on Explorer's `SysListView32` (ZERO `SetWindowRgn` cutouts, ZERO marquee ghost boxes, ZERO file
/// moves, leaving empty wallpaper, uncategorized icons, and non-target monitors 100% untouched).
pub struct DesktopIconManager {
    backup_path: PathBuf,
    stashed: bool,
    last_diagnostics: Vec<String>,
    /// Cached cheap read-only probe state so periodic timer ticks perform ZERO
    /// `OpenProcess`/`VirtualAllocEx` calls when nothing changed.
    last_probe_state: Option<CheapParkProbeState>,
}

impl Drop for DesktopIconManager {
    fn drop(&mut self) {
        if self.stashed || self.backup_path.exists() {
            if self.restore_main_monitor_icons().is_err() {
                emergency_restore_listview_rgn();
            }
            self.stashed = false;
        }
    }
}

impl DesktopIconManager {
    pub fn new(backup_path: PathBuf) -> Self {
        let existing_stashed = load_backup(&backup_path).is_some_and(|b| b.stashed);
        Self {
            backup_path,
            stashed: existing_stashed,
            last_diagnostics: Vec::new(),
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

    /// Returns whether off-screen categorized icon parking is currently active.
    pub fn is_stashed(&self) -> bool {
        self.stashed
    }

    /// Applies incremental Zero-Ghost Off-Screen Icon Parking on Explorer's `SysListView32`:
    /// 1. Clears any legacy `SetWindowRgn` (never creates region cutouts!).
    /// 2. Rejects cleanly if `LVS_AUTOARRANGE` is enabled.
    /// 3. Captures/preserves `had_snap_to_grid` and original `(name, lv_x, lv_y)` positions.
    /// 4. Parks ONLY categorized icons on `target_monitors` to `(orig_lv_x, stash_y)` after clearing
    ///    `LVS_EX_SNAPTOGRID` in-memory ONLY, verifying readback on the first moved icon.
    /// 5. Restores any previously parked icons that were removed from categories or target monitors.
    /// 6. Leaves uncategorized target-monitor icons and non-target monitors (`DISPLAY2`/`DISPLAY3`)
    ///    100% untouched & visible.
    pub fn apply_categorized_icon_mask(
        &mut self,
        target_monitors: &[MonitorInfo],
        categorized_names: &HashSet<String>,
    ) -> AppResult<usize> {
        self.last_diagnostics.clear();

        let Some((host, defview)) = find_desktop_host_and_defview() else {
            let msg = "Explorer desktop host/SHELLDLL_DefView is unavailable in this session";
            self.last_diagnostics.push(format!("error: {msg}"));
            return Err(AppError::Win32(msg.into()));
        };
        let Some(lv_hwnd) = find_listview_under_defview(defview) else {
            let msg = "Explorer desktop SysListView32 is unavailable in this session";
            self.last_diagnostics.push(format!("error: {msg}"));
            return Err(AppError::Win32(msg.into()));
        };

        // 1. Always ensure ZERO SetWindowRgn cutouts exist (clear any legacy region once).
        let cleared_legacy_rgn = clear_legacy_listview_rgn(lv_hwnd);

        // 2. Never corrupt an Auto-Arranged desktop.
        let style = unsafe { GetWindowLongW(lv_hwnd, GWL_STYLE) } as u32;
        if (style & LVS_AUTOARRANGE) != 0 {
            let msg = "Desktop Auto-Arrange (LVS_AUTOARRANGE) is enabled; disable 'Auto arrange icons' to hide categorized icons";
            self.last_diagnostics.push(format!("error: {msg}"));
            return Err(AppError::Win32(msg.into()));
        }

        // 3. Query current extended style via non-blocking SendMessageTimeoutW.
        let ex_style_before = get_listview_ex_style(lv_hwnd)?;
        let snap_before = (ex_style_before & LVS_EX_SNAPTOGRID) != 0;

        // 4. Load existing backup & preserve had_snap_to_grid across syncs/restarts.
        let existing_backup = load_backup(&self.backup_path);
        let had_snap_to_grid = match &existing_backup {
            Some(b) if b.stashed && !b.icons.is_empty() => b.had_snap_to_grid,
            _ => snap_before,
        };

        let mut win_rc = RECT::default();
        unsafe {
            GetWindowRect(lv_hwnd, &mut win_rc)
                .map_err(|e| AppError::Win32(format!("GetWindowRect(SysListView32) failed: {e}")))?;
        }
        let lv_win_screen = ScreenRect::new(win_rc.left, win_rc.top, win_rc.right, win_rc.bottom);

        let mut client_origin = POINT { x: 0, y: 0 };
        unsafe {
            let _ = ClientToScreen(lv_hwnd, &mut client_origin);
        }
        let origin = (client_origin.x, client_origin.y);

        let all_monitors = enumerate_monitors();
        let stash_y = compute_stash_y_lv(&all_monitors, origin);

        // 5. Enumerate all desktop icons via SendMessageTimeoutW + VirtualAllocEx.
        let icons = enumerate_listview_icons(lv_hwnd)?;
        let total_icons = icons.len();

        // 6. Compute incremental sync plan.
        let plan = plan_offscreen_park_sync(
            &icons,
            existing_backup.as_ref(),
            target_monitors,
            categorized_names,
            origin,
            stash_y,
        );

        let target_names: Vec<&str> = target_monitors.iter().map(|m| m.short_name()).collect();
        self.last_diagnostics.push(format!(
            "strategy=offscreen_park stash_y={stash_y} had_snap_to_grid={had_snap_to_grid} snap_before={snap_before} cleared_legacy_rgn={cleared_legacy_rgn}"
        ));
        self.last_diagnostics.push(format!(
            "handles: host={} defview={} listview={}",
            host.0 as isize, defview.0 as isize, lv_hwnd.0 as isize
        ));
        self.last_diagnostics.push(format!(
            "target_monitors={target_names:?} categorized_name_keys={}",
            categorized_names.len()
        ));
        self.last_diagnostics.push(format!(
            "lv_win_rect=({},{},{},{}) lv_client_origin=({},{})",
            lv_win_screen.left,
            lv_win_screen.top,
            lv_win_screen.right,
            lv_win_screen.bottom,
            origin.0,
            origin.1
        ));
        self.last_diagnostics.push(format!(
            "offscreen_park: total_icons={total_icons} parked_count={} already_parked={} newly_parked={} restored_uncategorized={} uncategorized_visible={} non_target_monitors={}",
            plan.total_parked_count(),
            plan.already_parked_count,
            plan.to_park.len(),
            plan.to_restore.len(),
            plan.uncategorized_visible_count,
            plan.non_target_monitor_count
        ));
        if !plan.visible_sample_names.is_empty() {
            self.last_diagnostics.push(format!(
                "uncategorized_visible_sample={:?}",
                plan.visible_sample_names
            ));
        }

        let main_monitor_rect = all_monitors
            .iter()
            .find(|m| m.is_primary)
            .or_else(|| target_monitors.first())
            .map(|m| m.bounds)
            .unwrap_or_else(|| MonitorInfo::fallback_primary().bounds);

        let mut did_mutate_listview = cleared_legacy_rgn;
        let mut final_snap_enabled = snap_before;

        // Open remote handle lazily ONLY if we actually need to move icons.
        let need_moves = !plan.to_restore.is_empty() || !plan.to_park.is_empty();
        let remote_ctx = if need_moves {
            let hproc = open_listview_process(lv_hwnd)?;
            let pt_buf = RemoteBuffer::alloc(hproc.0, std::mem::size_of::<POINT>())?;
            Some((hproc, pt_buf))
        } else {
            None
        };

        // 6b. Restore any previously parked icons that are no longer categorized or on a target monitor.
        if !plan.to_restore.is_empty() {
            if let Some((hproc, pt_buf)) = &remote_ctx {
                for &(idx, orig_x, orig_y) in &plan.to_restore {
                    let _ = write_icon_position(lv_hwnd, hproc.0, pt_buf.ptr, idx, orig_x, orig_y);
                }
                did_mutate_listview = true;
            }
        }

        // 7 & 8. Apply parking or clean up empty backup.
        if !plan.next_backup_icons.is_empty() {
            let next_backup = DesktopIconBackup {
                virtual_origin_x: origin.0,
                virtual_origin_y: origin.1,
                main_monitor: main_monitor_rect,
                stashed: true,
                had_snap_to_grid,
                icons: plan.next_backup_icons.clone(),
            };

            let backup_changed = existing_backup.as_ref() != Some(&next_backup);
            if backup_changed || !self.backup_path.exists() {
                // Save updated backup atomically to disk FIRST before moving any icon!
                save_backup_atomic(&next_backup, &self.backup_path)?;
            }

            // Clear LVS_EX_SNAPTOGRID in-memory ONLY (NEVER touch registry FFlags!).
            if snap_before || !plan.to_park.is_empty() {
                set_listview_snap_to_grid(lv_hwnd, false)?;
                final_snap_enabled = false;
                if snap_before {
                    did_mutate_listview = true;
                }
            }

            // Move target icons to (orig_lv_x, stash_y) with verification readback on first moved icon.
            if let Some(first_move) = plan.to_park.first() {
                if let Some((hproc, pt_buf)) = &remote_ctx {
                    write_icon_position(
                        lv_hwnd,
                        hproc.0,
                        pt_buf.ptr,
                        first_move.index,
                        first_move.target_lv_x,
                        first_move.target_lv_y,
                    )?;

                    let (verify_x, verify_y) =
                        read_icon_position(lv_hwnd, hproc.0, pt_buf.ptr, first_move.index)?;
                    if !is_parked_lv_y(verify_y, stash_y) {
                        // Roll back cleanly!
                        let _ = write_icon_position(
                            lv_hwnd,
                            hproc.0,
                            pt_buf.ptr,
                            first_move.index,
                            first_move.orig_lv_x,
                            first_move.orig_lv_y,
                        );
                        if plan.already_parked_count == 0 {
                            if had_snap_to_grid {
                                let _ = set_listview_snap_to_grid(lv_hwnd, true);
                            }
                            let _ = fs::remove_file(&self.backup_path);
                            self.stashed = false;
                        } else if let Some(prev) = &existing_backup {
                            let _ = save_backup_atomic(prev, &self.backup_path);
                        }
                        repaint_desktop_surfaces(host, defview, lv_hwnd);
                        let msg = format!(
                            "Off-screen parking verification failed for icon index {}: expected y<={} got ({verify_x},{verify_y}); rolled back cleanly",
                            first_move.index,
                            stash_y + STASH_Y_TOLERANCE_PX
                        );
                        self.last_diagnostics.push(format!("error: {msg}"));
                        config::append_event_log("icon_park", &msg);
                        return Err(AppError::Win32(msg));
                    }

                    for mv in &plan.to_park[1..] {
                        let _ = write_icon_position(
                            lv_hwnd,
                            hproc.0,
                            pt_buf.ptr,
                            mv.index,
                            mv.target_lv_x,
                            mv.target_lv_y,
                        );
                    }
                    did_mutate_listview = true;
                }
            }

            self.stashed = true;
            if did_mutate_listview {
                repaint_desktop_surfaces(host, defview, lv_hwnd);
                config::append_event_log(
                    "icon_park",
                    &format!(
                        "strategy=offscreen_park stash_y={stash_y} had_snap_to_grid={had_snap_to_grid} parked_count={} newly_parked={} restored={} uncategorized_visible={} non_target_monitors={}",
                        plan.total_parked_count(),
                        plan.to_park.len(),
                        plan.to_restore.len(),
                        plan.uncategorized_visible_count,
                        plan.non_target_monitor_count
                    ),
                );
            }
        } else {
            // Backup is now empty (0 icons parked): restore LVS_EX_SNAPTOGRID AFTER any restores,
            // and delete the backup file!
            if had_snap_to_grid && !snap_before {
                let _ = set_listview_snap_to_grid(lv_hwnd, true);
                final_snap_enabled = true;
                did_mutate_listview = true;
            }
            if self.backup_path.exists() {
                let _ = fs::remove_file(&self.backup_path);
            }
            self.stashed = false;
            if did_mutate_listview {
                repaint_desktop_surfaces(host, defview, lv_hwnd);
                config::append_event_log(
                    "icon_park",
                    &format!(
                        "strategy=offscreen_park parked_count=0 restored={} had_snap_to_grid={had_snap_to_grid}",
                        plan.to_restore.len()
                    ),
                );
            }
        }

        // Update cheap probe snapshot (zero injection on unchanged ticks).
        self.last_probe_state = Some(CheapParkProbeState {
            lv_hwnd: lv_hwnd.0 as isize,
            lv_win_screen,
            item_count: total_icons,
            snap_to_grid_enabled: final_snap_enabled,
            folder_fp: probe_desktop_folders(),
            monitors_key: build_monitors_key(target_monitors),
            categorized_fp: compute_categorized_fingerprint(categorized_names),
        });

        Ok(plan.total_parked_count())
    }

    /// Zero-injection periodic background watchdog (~2s timer):
    /// 1. Checks ONLY cheap read-only signals (ZERO `OpenProcess`/`VirtualAllocEx`!):
    ///    - `LVM_GETEXTENDEDLISTVIEWSTYLE` — detects if `LVS_EX_SNAPTOGRID` got re-enabled
    ///      (e.g. Explorer restarted or user clicked "Align icons to grid") while icons are parked,
    ///    - `LVM_GETITEMCOUNT` via non-blocking `SendMessageTimeoutW`,
    ///    - `%USERPROFILE%\Desktop` & `%PUBLIC%\Desktop` folder mtime/entry count,
    ///    - `SysListView32` HWND / window rect, target monitor set, and categorized-name fingerprint.
    /// 2. ONLY runs full `OpenProcess` + `VirtualAllocEx` sync when one of those signals changed!
    /// Returns `Ok(None)` when unchanged (zero injection, zero flicker, zero repaints).
    pub fn refresh_categorized_mask_if_changed(
        &mut self,
        target_monitors: &[MonitorInfo],
        categorized_names: &HashSet<String>,
    ) -> AppResult<Option<usize>> {
        let Some((_host, defview)) = find_desktop_host_and_defview() else {
            return Err(AppError::Win32(
                "Explorer desktop host/SHELLDLL_DefView is unavailable in this session".into(),
            ));
        };
        let Some(lv_hwnd) = find_listview_under_defview(defview) else {
            return Err(AppError::Win32(
                "Explorer desktop SysListView32 is unavailable in this session".into(),
            ));
        };

        let mut win_rc = RECT::default();
        unsafe {
            GetWindowRect(lv_hwnd, &mut win_rc)
                .map_err(|e| AppError::Win32(format!("GetWindowRect(SysListView32) failed: {e}")))?;
        }
        let lv_win_screen = ScreenRect::new(win_rc.left, win_rc.top, win_rc.right, win_rc.bottom);
        let item_count = query_listview_item_count(lv_hwnd)?;
        let ex_style = get_listview_ex_style(lv_hwnd)?;
        let snap_to_grid_enabled = (ex_style & LVS_EX_SNAPTOGRID) != 0;

        let probe_state = CheapParkProbeState {
            lv_hwnd: lv_hwnd.0 as isize,
            lv_win_screen,
            item_count,
            snap_to_grid_enabled,
            folder_fp: probe_desktop_folders(),
            monitors_key: build_monitors_key(target_monitors),
            categorized_fp: compute_categorized_fingerprint(categorized_names),
        };

        let snap_reenabled_while_parked = self.stashed && snap_to_grid_enabled;
        if !snap_reenabled_while_parked && self.last_probe_state.as_ref() == Some(&probe_state) {
            return Ok(None);
        }

        if snap_reenabled_while_parked {
            config::append_event_log(
                "icon_park",
                "LVS_EX_SNAPTOGRID re-enabled while icons are parked; re-applying off-screen parking",
            );
        }

        let count = self.apply_categorized_icon_mask(target_monitors, categorized_names)?;
        Ok(Some(count))
    }

    /// Cleanly clears any legacy `SetWindowRgn`, restores every off-screen parked icon from
    /// `DesktopIconBackup` back to its exact original `(orig_lv_x, orig_lv_y)` FIRST, THEN restores
    /// `LVS_EX_SNAPTOGRID` if `had_snap_to_grid == true`, deletes the backup file, and repaints
    /// `SysListView32`. Strictly excludes `DISPLAY2`/`DISPLAY3` and all visible icons.
    pub fn restore_main_monitor_icons(&mut self) -> AppResult<usize> {
        self.last_diagnostics.clear();
        self.last_probe_state = None;
        let Some((host, defview)) = find_desktop_host_and_defview() else {
            self.stashed = false;
            return Err(AppError::Win32(
                "Explorer desktop host/SHELLDLL_DefView is unavailable in this session".into(),
            ));
        };
        let Some(lv_hwnd) = find_listview_under_defview(defview) else {
            self.stashed = false;
            return Err(AppError::Win32(
                "Explorer desktop SysListView32 is unavailable in this session".into(),
            ));
        };

        let mut diag = Vec::new();
        let restored =
            restore_backup_on_listview(host, defview, lv_hwnd, &self.backup_path, &mut diag)?;
        self.last_diagnostics = diag;
        self.stashed = false;
        Ok(restored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        }
    }

    #[test]
    fn stash_y_is_strictly_above_every_connected_monitor_across_layouts() {
        // Horizontal 3-monitor layout: all monitors top=0, client origin=(-1920, 0)
        let (_, horiz_mons) = three_monitor_setup();
        assert_eq!(compute_stash_y_lv(&horiz_mons, (-1920, 0)), -2000);

        // Multi-row layout: top monitor at y=-1440..0, primary at y=0..1080, client origin=(0, -1440)
        let stacked_mons = vec![
            MonitorInfo {
                name: "\\\\.\\DISPLAY_TOP".into(),
                bounds: ScreenRect::new(0, -1440, 2560, 0),
                work_area: ScreenRect::new(0, -1440, 2560, 0),
                dpi: 96,
                is_primary: false,
            },
            MonitorInfo {
                name: "\\\\.\\DISPLAY1".into(),
                bounds: ScreenRect::new(0, 0, 1920, 1080),
                work_area: ScreenRect::new(0, 0, 1920, 1032),
                dpi: 96,
                is_primary: true,
            },
        ];
        let stash_stacked = compute_stash_y_lv(&stacked_mons, (0, -1440));
        assert_eq!(stash_stacked, -2000);
        // Converted back to virtual screen Y: -2000 + (-1440) = -3440, 2000px above -1440!
        assert_eq!(stash_stacked + (-1440), -3440);

        // Even if client origin were (0, 0) with a monitor at top=-1080, stash_y is -3080!
        assert_eq!(compute_stash_y_lv(&stacked_mons, (0, 0)), -3440);

        // Empty monitor list still produces safe -2000
        assert_eq!(compute_stash_y_lv(&[], (0, 0)), -2000);
    }

    #[test]
    fn backup_had_snap_to_grid_round_trips_and_defaults_false_for_legacy_json() {
        let backup = DesktopIconBackup {
            virtual_origin_x: -1920,
            virtual_origin_y: 0,
            main_monitor: ScreenRect::new(0, 0, 1920, 1080),
            stashed: true,
            had_snap_to_grid: true,
            icons: vec![DesktopIconPos {
                name: "Recycle Bin".into(),
                lv_x: 1920,
                lv_y: 2,
            }],
        };
        let json = serde_json::to_string_pretty(&backup).unwrap();
        let parsed: DesktopIconBackup = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, backup);
        assert!(parsed.had_snap_to_grid);

        // Legacy JSON without `had_snap_to_grid` field deserializes cleanly with default false.
        let legacy_json = r#"{
            "virtual_origin_x": -1920,
            "virtual_origin_y": 0,
            "main_monitor": { "left": 0, "top": 0, "right": 1920, "bottom": 1080 },
            "stashed": true,
            "icons": [
                { "name": "Notes", "lv_x": 2000, "lv_y": 100 }
            ]
        }"#;
        let legacy_parsed: DesktopIconBackup = serde_json::from_str(legacy_json).unwrap();
        assert!(!legacy_parsed.had_snap_to_grid);
        assert_eq!(legacy_parsed.icons.len(), 1);
    }

    #[test]
    fn incremental_add_and_remove_preserves_original_coords_and_never_touches_other_monitors() {
        let (primary, all_mons) = three_monitor_setup();
        let origin = (-1920, 0);
        let stash_y = compute_stash_y_lv(&all_mons, origin);
        assert_eq!(stash_y, -2000);

        // Initial desktop state:
        // - DISPLAY3 (-1920..0): "Code Editor" (shares categorized name -> MUST NEVER be touched!)
        // - DISPLAY1 (0..1920): 2 categorized ("Code Editor", "Recycle Bin") + 2 uncategorized ("PowerShell", "Notes")
        // - DISPLAY2 (1920..3840): "Code Editor" (shares categorized name -> MUST NEVER be touched!)
        let initial_icons = vec![
            make_icon(0, "Code Editor", 520, 120, -1400, 120),   // DISPLAY3
            make_icon(1, "Code Editor", 1960, 40, 40, 40),       // DISPLAY1 categorized
            make_icon(2, "Recycle Bin", 1960, 140, 40, 140),     // DISPLAY1 categorized
            make_icon(3, "PowerShell", 2160, 40, 240, 40),       // DISPLAY1 uncategorized
            make_icon(4, "Notes", 2160, 140, 240, 140),          // DISPLAY1 uncategorized
            make_icon(5, "Code Editor", 3900, 40, 1980, 40),     // DISPLAY2
        ];

        let cat1: HashSet<String> = ["code editor", "recycle bin"]
            .into_iter()
            .map(String::from)
            .collect();

        // Step 1: First stash
        let plan1 =
            plan_offscreen_park_sync(&initial_icons, None, &[primary.clone()], &cat1, origin, stash_y);
        assert_eq!(plan1.to_park.len(), 2);
        assert_eq!(plan1.to_restore.len(), 0);
        assert_eq!(plan1.already_parked_count, 0);
        assert_eq!(plan1.uncategorized_visible_count, 2);
        assert_eq!(plan1.non_target_monitor_count, 2); // DISPLAY3 + DISPLAY2
        assert_eq!(plan1.next_backup_icons.len(), 2);
        assert_eq!(plan1.to_park[0].index, 1);
        assert_eq!((plan1.to_park[0].target_lv_x, plan1.to_park[0].target_lv_y), (1960, -2000));
        assert_eq!(plan1.to_park[1].index, 2);
        assert_eq!((plan1.to_park[1].target_lv_x, plan1.to_park[1].target_lv_y), (1960, -2000));

        let backup1 = DesktopIconBackup {
            virtual_origin_x: origin.0,
            virtual_origin_y: origin.1,
            main_monitor: primary.bounds,
            stashed: true,
            had_snap_to_grid: true,
            icons: plan1.next_backup_icons.clone(),
        };

        // Step 2: Simulate icons 1 & 2 now parked at y=-2000, and user adds "Notes" to categories!
        let icons_after_step1 = vec![
            make_icon(0, "Code Editor", 520, 120, -1400, 120),     // DISPLAY3 untouched
            make_icon(1, "Code Editor", 1960, -2000, 40, -2000),   // Parked
            make_icon(2, "Recycle Bin", 1960, -2000, 40, -2000),   // Parked
            make_icon(3, "PowerShell", 2160, 40, 240, 40),         // Visible uncategorized
            make_icon(4, "Notes", 2160, 140, 240, 140),            // Newly categorized
            make_icon(5, "Code Editor", 3900, 40, 1980, 40),       // DISPLAY2 untouched
        ];
        let cat2: HashSet<String> = ["code editor", "recycle bin", "notes"]
            .into_iter()
            .map(String::from)
            .collect();

        let plan2 = plan_offscreen_park_sync(
            &icons_after_step1,
            Some(&backup1),
            &[primary.clone()],
            &cat2,
            origin,
            stash_y,
        );
        // Existing 2 parked icons are NOT moved again AND their original Y (40, 140) is NEVER overwritten with -2000!
        assert_eq!(plan2.already_parked_count, 2);
        assert_eq!(plan2.to_park.len(), 1);
        assert_eq!(plan2.to_park[0].index, 4);
        assert_eq!((plan2.to_park[0].target_lv_x, plan2.to_park[0].target_lv_y), (2160, -2000));
        assert_eq!(plan2.to_restore.len(), 0);
        assert_eq!(plan2.uncategorized_visible_count, 1);
        assert_eq!(plan2.non_target_monitor_count, 2);
        assert_eq!(plan2.next_backup_icons.len(), 3);
        assert!(plan2
            .next_backup_icons
            .iter()
            .all(|b| b.lv_y > stash_y + STASH_Y_TOLERANCE_PX));
        assert_eq!(
            plan2.next_backup_icons,
            vec![
                DesktopIconPos { name: "Code Editor".into(), lv_x: 1960, lv_y: 40 },
                DesktopIconPos { name: "Recycle Bin".into(), lv_x: 1960, lv_y: 140 },
                DesktopIconPos { name: "Notes".into(), lv_x: 2160, lv_y: 140 },
            ]
        );

        let backup2 = DesktopIconBackup {
            icons: plan2.next_backup_icons.clone(),
            ..backup1.clone()
        };

        // Step 3: User removes "Recycle Bin" from categories -> restored immediately to (1960, 140)!
        let icons_after_step2 = vec![
            make_icon(0, "Code Editor", 520, 120, -1400, 120),     // DISPLAY3 untouched
            make_icon(1, "Code Editor", 1960, -2000, 40, -2000),   // Parked
            make_icon(2, "Recycle Bin", 1960, -2000, 40, -2000),   // Parked -> will restore!
            make_icon(3, "PowerShell", 2160, 40, 240, 40),         // Visible uncategorized
            make_icon(4, "Notes", 2160, -2000, 240, -2000),        // Parked
            make_icon(5, "Code Editor", 3900, 40, 1980, 40),       // DISPLAY2 untouched
        ];
        let cat3: HashSet<String> = ["code editor", "notes"]
            .into_iter()
            .map(String::from)
            .collect();

        let plan3 = plan_offscreen_park_sync(
            &icons_after_step2,
            Some(&backup2),
            &[primary.clone()],
            &cat3,
            origin,
            stash_y,
        );
        assert_eq!(plan3.already_parked_count, 2);
        assert_eq!(plan3.to_park.len(), 0);
        assert_eq!(plan3.to_restore, vec![(2, 1960, 140)]);
        assert_eq!(plan3.next_backup_icons.len(), 2);
        assert_eq!(
            plan3.next_backup_icons,
            vec![
                DesktopIconPos { name: "Code Editor".into(), lv_x: 1960, lv_y: 40 },
                DesktopIconPos { name: "Notes".into(), lv_x: 2160, lv_y: 140 },
            ]
        );

        // Step 4: Simulate Explorer re-enabling snap-to-grid (snapping parked icons onto DISPLAY1 at different Y):
        // Re-sync MUST preserve original (40, 140) from backup rather than overwriting with Explorer's snapped Y!
        let icons_after_explorer_snap = vec![
            make_icon(0, "Code Editor", 520, 120, -1400, 120),   // DISPLAY3 untouched
            make_icon(1, "Code Editor", 1960, 2, 40, 2),         // Explorer snapped to y=2!
            make_icon(4, "Notes", 2160, 98, 240, 98),            // Explorer snapped to y=98!
            make_icon(5, "Code Editor", 3900, 40, 1980, 40),     // DISPLAY2 untouched
        ];
        let backup3 = DesktopIconBackup {
            icons: plan3.next_backup_icons.clone(),
            ..backup2
        };
        let plan4 = plan_offscreen_park_sync(
            &icons_after_explorer_snap,
            Some(&backup3),
            &[primary],
            &cat3,
            origin,
            stash_y,
        );
        assert_eq!(plan4.to_park.len(), 2);
        assert_eq!(
            plan4.next_backup_icons,
            vec![
                DesktopIconPos { name: "Code Editor".into(), lv_x: 1960, lv_y: 40 },
                DesktopIconPos { name: "Notes".into(), lv_x: 2160, lv_y: 140 },
            ]
        );
    }

    #[test]
    fn duplicate_name_icons_park_and_restore_to_their_exact_distinct_slots() {
        let (primary, all_mons) = three_monitor_setup();
        let origin = (-1920, 0);
        let stash_y = compute_stash_y_lv(&all_mons, origin);

        let initial = vec![
            make_icon(0, "Bambu Studio", 2148, 296, 228, 296),
            make_icon(1, "Bambu Studio", 2224, 394, 304, 394),
        ];
        let cats: HashSet<String> = ["bambu studio".into()].into_iter().collect();
        let plan = plan_offscreen_park_sync(&initial, None, &[primary], &cats, origin, stash_y);
        assert_eq!(plan.next_backup_icons.len(), 2);

        // Now both icons are parked at their preserved lv_x and stash_y=-2000 (even in reversed index order!)
        let parked = vec![
            make_icon(10, "Bambu Studio", 2224, -2000, 304, -2000),
            make_icon(11, "Bambu Studio", 2148, -2000, 228, -2000),
        ];
        let restored =
            match_parked_restore_candidates(&plan.next_backup_icons, &parked, &all_mons, stash_y);
        assert_eq!(restored, vec![(11, 2148, 296), (10, 2224, 394)]);
    }

    #[test]
    fn restore_strictly_excludes_display3_display2_and_visible_display1_icons() {
        let (primary, all_mons) = three_monitor_setup();
        let stash_y = compute_stash_y_lv(&all_mons, (-1920, 0));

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
            make_icon(0, "SharedName.jpg", 1125, 980, -795, 980),   // DISPLAY3 visible -> NEVER match!
            make_icon(1, "Photo Editor", 4020, 100, 2100, 100),     // DISPLAY2 visible -> NEVER match!
            make_icon(2, "SharedName.jpg", 2220, 196, 300, 196),    // DISPLAY1 visible -> NEVER match!
            make_icon(3, "Photo Editor", 2520, -2000, 600, -2000),  // Parked off-screen -> MUST match!
        ];

        let matches = match_parked_restore_candidates(&saved, &current, &all_mons, stash_y);
        assert_eq!(matches, vec![(3, 2520, 98)]);

        // Legacy main-monitor matcher also rejects DISPLAY3/DISPLAY2 and visible DISPLAY1 icons
        let legacy_current = vec![
            make_icon(0, "SharedName.jpg", 1125, 980, -795, 980),  // DISPLAY3
            make_icon(1, "Photo Editor", 4020, 100, 2100, 100),    // DISPLAY2
            make_icon(2, "Photo Editor", 2520, 2280, 600, 2280),   // Legacy stashed below DISPLAY1
        ];
        let legacy_matches = match_restore_candidates(&saved, &legacy_current, primary.bounds);
        assert_eq!(legacy_matches, vec![(2, 2520, 98)]);
    }

    #[test]
    fn restore_sequence_moves_all_icons_strictly_before_restoring_snap_to_grid() {
        let matches = vec![(1, 1960, 40), (2, 1960, 140), (4, 2160, 140)];
        let events = std::cell::RefCell::new(Vec::<String>::new());

        let restored = execute_restore_sequence(
            &matches,
            true,
            |idx, x, y| {
                events.borrow_mut().push(format!("move:{idx}:{x},{y}"));
                true
            },
            || {
                events.borrow_mut().push("restore_snap_to_grid".into());
            },
        );

        assert_eq!(restored, 3);
        assert_eq!(
            events.into_inner(),
            vec![
                "move:1:1960,40",
                "move:2:1960,140",
                "move:4:2160,140",
                "restore_snap_to_grid",
            ]
        );

        // When had_snap_to_grid is false, LVS_EX_SNAPTOGRID must NOT be enabled.
        let events_no_snap = std::cell::RefCell::new(Vec::<String>::new());
        let restored2 = execute_restore_sequence(
            &matches,
            false,
            |idx, x, y| {
                events_no_snap
                    .borrow_mut()
                    .push(format!("move:{idx}:{x},{y}"));
                true
            },
            || {
                events_no_snap
                    .borrow_mut()
                    .push("restore_snap_to_grid".into());
            },
        );
        assert_eq!(restored2, 3);
        assert!(!events_no_snap
            .into_inner()
            .iter()
            .any(|e| e == "restore_snap_to_grid"));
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
    fn categorized_fingerprint_is_order_independent_and_detects_changes() {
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
