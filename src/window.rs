//! Per-pixel-alpha Win32 `WS_EX_LAYERED` window host (`UpdateLayeredWindow`, `DragAcceptFiles`,
//! `TrackMouseEvent`, desktop owner z-order management, hover-peek/locked flyout, hover media
//! preview, hidden tray/notification owner, and mouse XBUTTON / keyboard helpers).
//!
//! Owned by Builder 4 (`win-host-v3`).

use std::ffi::{c_void, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, DragQueryPoint, FileOpenDialog, IFileOpenDialog,
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_NODEREFERENCELINKS, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, HDROP, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, UpdateLayeredWindow, CS_HREDRAW, CS_VREDRAW, GWLP_HWNDPARENT,
    GWLP_USERDATA, GWL_EXSTYLE, HWND_BOTTOM, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, MSG,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW,
    SW_SHOWNOACTIVATE, ULW_ALPHA, WINDOWPOS, WM_MOUSEACTIVATE, WM_WINDOWPOSCHANGING, WNDCLASSEXW,
    WNDPROC, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::types::{AppError, AppResult, BgraSurface};

/// Custom window message posted by `IconCache` worker thread when new icons are ready.
pub const WM_APP_ICON_READY: u32 = 0x8001;
/// Custom window message used as `NOTIFYICONDATAW::uCallbackMessage` for the system tray icon.
pub const WM_APP_TRAY_ICON: u32 = 0x8002;
/// Custom window message posted by `MediaEngine` when a preview or viewer frame is ready.
pub const WM_APP_MEDIA_FRAME: u32 = 0x8003;

/// `HIWORD(wParam)` mouse X-button identifier for Browser Back (`XBUTTON1`).
pub const XBUTTON1_ID: u16 = 1;
/// `HIWORD(wParam)` mouse X-button identifier for Browser Forward (`XBUTTON2`).
pub const XBUTTON2_ID: u16 = 2;

/// Window class name used for desktop-anchored TileDock bars.
pub const DOCK_CLASS_NAME: &str = "TileDockBarWnd";
/// Window class name used for the flyout folder / explorer / media viewer panel window.
pub const PANEL_CLASS_NAME: &str = "TileDockPanelWnd";
/// Window class name used for the hover-enlarge image/GIF/video preview window.
pub const PREVIEW_CLASS_NAME: &str = "TileDockPreviewWnd";
/// Window class name used for the hidden top-level tray & notification host window.
pub const HOST_CLASS_NAME: &str = "TileDockHostWnd";

/// Disables Windows DWM fade/slide window transitions so hover/click popups feel instant.
fn disable_dwm_transitions(hwnd: HWND) {
    let disable: u32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&disable as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// Converts a Rust string to a NUL-terminated UTF-16 buffer for Win32 wide APIs.
pub fn to_wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// Thin handle around a Win32 popup window (`dock`, `panel`, `preview`, or hidden `host`).
#[derive(Debug, Clone, Copy)]
pub struct LayeredWindow {
    hwnd: isize,
}

impl LayeredWindow {
    /// Wraps an already-created `HWND` raw handle.
    pub fn from_raw(hwnd: isize) -> Self {
        Self { hwnd }
    }

    pub fn hwnd_raw(&self) -> isize {
        self.hwnd
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut c_void)
    }

    /// Registers a Win32 window class with the provided `wnd_proc`.
    pub fn register_class(class_name: &str, wnd_proc: WNDPROC) -> AppResult<()> {
        let wide_name = to_wide(class_name);
        unsafe {
            let hmodule = GetModuleHandleW(None)
                .map_err(|e| AppError::Win32(format!("GetModuleHandleW failed: {e}")))?;
            let hinstance = HINSTANCE(hmodule.0);
            let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();

            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: wnd_proc,
                hInstance: hinstance,
                hCursor: cursor,
                lpszClassName: PCWSTR(wide_name.as_ptr()),
                ..Default::default()
            };

            let atom = RegisterClassExW(&wc);
            if atom == 0 {
                // ERROR_CLASS_ALREADY_EXISTS (1410) is benign across reloads/tests.
                let err = windows::Win32::Foundation::GetLastError();
                if err.0 != 1410 {
                    return Err(AppError::Win32(format!(
                        "RegisterClassExW('{class_name}') failed with code {}",
                        err.0
                    )));
                }
            }
        }
        Ok(())
    }

    /// Creates a desktop-anchored layered dock bar window
    /// (`WS_POPUP | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`).
    /// Enables `DragAcceptFiles(hwnd, true)` for external file drops.
    pub fn create_dock(user_data: isize) -> AppResult<Self> {
        let class_wide = to_wide(DOCK_CLASS_NAME);
        let title_wide = to_wide("TileDock Bar");
        let ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

        let hwnd = unsafe {
            let hmodule = GetModuleHandleW(None)
                .map_err(|e| AppError::Win32(format!("GetModuleHandleW failed: {e}")))?;
            CreateWindowExW(
                ex_style,
                PCWSTR(class_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                HINSTANCE(hmodule.0),
                Some(user_data as *const c_void),
            )
        }
        .map_err(|e| AppError::Win32(format!("CreateWindowExW(dock) failed: {e}")))?;

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, user_data);
            DragAcceptFiles(hwnd, true);
        }
        disable_dwm_transitions(hwnd);

        Ok(Self {
            hwnd: hwnd.0 as isize,
        })
    }

    /// Creates the flyout panel layered window
    /// (`WS_POPUP | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST`).
    /// Enables `DragAcceptFiles(hwnd, true)` for external file drops.
    pub fn create_panel(user_data: isize) -> AppResult<Self> {
        let class_wide = to_wide(PANEL_CLASS_NAME);
        let title_wide = to_wide("TileDock Panel");
        let ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;

        let hwnd = unsafe {
            let hmodule = GetModuleHandleW(None)
                .map_err(|e| AppError::Win32(format!("GetModuleHandleW failed: {e}")))?;
            CreateWindowExW(
                ex_style,
                PCWSTR(class_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                HINSTANCE(hmodule.0),
                Some(user_data as *const c_void),
            )
        }
        .map_err(|e| AppError::Win32(format!("CreateWindowExW(panel) failed: {e}")))?;

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, user_data);
            DragAcceptFiles(hwnd, true);
        }
        disable_dwm_transitions(hwnd);

        Ok(Self {
            hwnd: hwnd.0 as isize,
        })
    }

    /// Creates the hover-enlarge / hover-play video preview layered window
    /// (`WS_POPUP | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST`).
    /// Receives `WM_LBUTTONDOWN` for instant click-to-unmute without stealing focus.
    pub fn create_preview(user_data: isize) -> AppResult<Self> {
        let class_wide = to_wide(PREVIEW_CLASS_NAME);
        let title_wide = to_wide("TileDock Preview");
        let ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;

        let hwnd = unsafe {
            let hmodule = GetModuleHandleW(None)
                .map_err(|e| AppError::Win32(format!("GetModuleHandleW failed: {e}")))?;
            CreateWindowExW(
                ex_style,
                PCWSTR(class_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                HINSTANCE(hmodule.0),
                Some(user_data as *const c_void),
            )
        }
        .map_err(|e| AppError::Win32(format!("CreateWindowExW(preview) failed: {e}")))?;

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, user_data);
        }
        disable_dwm_transitions(hwnd);

        Ok(Self {
            hwnd: hwnd.0 as isize,
        })
    }

    /// Creates a hidden top-level owner window hosting the system tray icon, timers,
    /// `WM_APP_ICON_READY`, `WM_APP_MEDIA_FRAME`, `WM_DISPLAYCHANGE`, and `TaskbarCreated`
    /// so dock bars can be added or removed freely without losing tray or async callbacks.
    pub fn create_hidden_owner(user_data: isize) -> AppResult<Self> {
        let class_wide = to_wide(HOST_CLASS_NAME);
        let title_wide = to_wide("TileDock Host");
        let ex_style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

        let hwnd = unsafe {
            let hmodule = GetModuleHandleW(None)
                .map_err(|e| AppError::Win32(format!("GetModuleHandleW failed: {e}")))?;
            CreateWindowExW(
                ex_style,
                PCWSTR(class_wide.as_ptr()),
                PCWSTR(title_wide.as_ptr()),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                HINSTANCE(hmodule.0),
                Some(user_data as *const c_void),
            )
        }
        .map_err(|e| AppError::Win32(format!("CreateWindowExW(host) failed: {e}")))?;

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, user_data);
        }

        Ok(Self {
            hwnd: hwnd.0 as isize,
        })
    }

    /// Uploads a premultiplied `BgraSurface` at `(x, y)` physical screen coordinates via
    /// `CreateDIBSection` (32bpp top-down) + `UpdateLayeredWindow` (`ULW_ALPHA`, `AC_SRC_ALPHA`).
    pub fn present(&self, surface: &BgraSurface, screen_pos: (i32, i32)) -> AppResult<()> {
        if self.hwnd == 0 || surface.width == 0 || surface.height == 0 {
            return Ok(());
        }

        let expected_bytes = (surface.width as usize)
            .checked_mul(surface.height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| AppError::Win32("surface dimensions overflow".into()))?;
        if surface.pixels.len() < expected_bytes {
            return Err(AppError::Win32(format!(
                "surface pixel buffer too small: got {}, need {expected_bytes}",
                surface.pixels.len()
            )));
        }

        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err(AppError::Win32("GetDC(NULL) failed".into()));
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            if mem_dc.is_invalid() {
                let _ = ReleaseDC(None, screen_dc);
                return Err(AppError::Win32("CreateCompatibleDC failed".into()));
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: surface.width as i32,
                    // Negative height selects a top-down DIB matching BgraSurface row order.
                    biHeight: -(surface.height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits_ptr: *mut c_void = std::ptr::null_mut();
            let hbitmap = match CreateDIBSection(
                mem_dc,
                &bmi,
                DIB_RGB_COLORS,
                &mut bits_ptr,
                None,
                0,
            ) {
                Ok(bmp) if !bmp.is_invalid() && !bits_ptr.is_null() => bmp,
                Ok(_) => {
                    let _ = DeleteDC(mem_dc);
                    let _ = ReleaseDC(None, screen_dc);
                    return Err(AppError::Win32("CreateDIBSection returned null bits".into()));
                }
                Err(e) => {
                    let _ = DeleteDC(mem_dc);
                    let _ = ReleaseDC(None, screen_dc);
                    return Err(AppError::Win32(format!("CreateDIBSection failed: {e}")));
                }
            };

            std::ptr::copy_nonoverlapping(
                surface.pixels.as_ptr(),
                bits_ptr.cast::<u8>(),
                expected_bytes,
            );

            let old_obj = SelectObject(mem_dc, hbitmap);

            let dst_pt = POINT {
                x: screen_pos.0,
                y: screen_pos.1,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let size = SIZE {
                cx: surface.width as i32,
                cy: surface.height as i32,
            };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            let res = UpdateLayeredWindow(
                self.hwnd(),
                screen_dc,
                Some(&dst_pt),
                Some(&size),
                mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );

            let _ = SelectObject(mem_dc, old_obj);
            let _ = DeleteObject(hbitmap);
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);

            res.map_err(|e| AppError::Win32(format!("UpdateLayeredWindow failed: {e}")))?;
        }
        Ok(())
    }

    /// Shows the window without taking keyboard focus (used for docks, hover-peek flyout & hover preview).
    pub fn show_no_activate(&self, topmost: bool) {
        if self.hwnd == 0 {
            return;
        }
        let hwnd = self.hwnd();
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let desired_ex = ex | (WS_EX_NOACTIVATE.0 as isize);
            if desired_ex != ex {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired_ex);
            }

            let insert_after = if topmost { HWND_TOPMOST } else { HWND_BOTTOM };
            let _ = SetWindowPos(
                hwnd,
                insert_after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }

    /// Shows the window at `HWND_TOPMOST` and gives it foreground keyboard focus (locked panel).
    pub fn show_and_focus(&self) {
        if self.hwnd == 0 {
            return;
        }
        let hwnd = self.hwnd();
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let desired_ex = ex & !(WS_EX_NOACTIVATE.0 as isize);
            if desired_ex != ex {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired_ex);
            }

            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_FRAMECHANGED,
            );
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(hwnd);
        }
    }

    /// Hides the window cleanly.
    pub fn hide(&self) {
        if self.hwnd == 0 {
            return;
        }
        unsafe {
            let _ = ShowWindow(self.hwnd(), SW_HIDE);
        }
    }

    /// Attaches a dock bar window's `GWLP_HWNDPARENT` owner to the desktop host (`Progman`/`WorkerW`)
    /// so it survives Win+D while staying behind normal/maximized windows via `HWND_BOTTOM`.
    pub fn attach_to_desktop_owner(&self, owner_hwnd: Option<isize>) {
        if self.hwnd == 0 {
            return;
        }
        let hwnd = self.hwnd();
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner_hwnd.unwrap_or(0));
            let _ = SetWindowPos(
                hwnd,
                HWND_BOTTOM,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// Clears `GWLP_USERDATA` and destroys the underlying Win32 window cleanly.
    pub fn destroy(&self) {
        if self.hwnd != 0 {
            let hwnd = self.hwnd();
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

/// Standard `WM_MOUSEACTIVATE` / `WM_WINDOWPOSCHANGING` guard for desktop-anchored dock bar windows.
/// Returns `Some(LRESULT)` if handled, or `None` to continue normal dispatch.
pub fn handle_dock_zorder_message(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Option<LRESULT> {
    match msg {
        WM_MOUSEACTIVATE => Some(LRESULT(MA_NOACTIVATE as isize)),
        WM_WINDOWPOSCHANGING => {
            if lparam.0 != 0 {
                unsafe {
                    let wp = &mut *(lparam.0 as *mut WINDOWPOS);
                    wp.hwndInsertAfter = HWND_BOTTOM;
                }
            }
            Some(unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) })
        }
        _ => None,
    }
}

/// Registers the `TaskbarCreated` broadcast message fired when `explorer.exe` restarts.
pub fn register_taskbar_created_msg() -> u32 {
    unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }
}

/// Arms `WM_MOUSELEAVE` tracking for `hwnd`.
pub fn track_mouse_leave(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: HWND(hwnd as *mut c_void),
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

/// Extracts all file paths and the client drop point from a `WM_DROPFILES` `HDROP` handle,
/// calling `DragFinish` automatically.
pub fn extract_drop_files(hdrop_raw: isize) -> (Vec<PathBuf>, (i32, i32)) {
    let hdrop = HDROP(hdrop_raw as *mut c_void);
    let mut drop_pt = POINT::default();
    let mut paths = Vec::new();
    unsafe {
        let _ = DragQueryPoint(hdrop, &mut drop_pt);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len > 0 {
                let mut buf = vec![0u16; (len as usize) + 1];
                let copied = DragQueryFileW(hdrop, i, Some(&mut buf));
                if copied > 0 {
                    let s = OsString::from_wide(&buf[..(copied as usize)]);
                    paths.push(PathBuf::from(s));
                }
            }
        }
        DragFinish(hdrop);
    }
    (paths, (drop_pt.x, drop_pt.y))
}

/// Returns the current cursor position in physical screen coordinates.
pub fn get_cursor_screen_pos() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_ok() {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

/// Converts a client-area `(x, y)` coordinate of `hwnd` into physical screen coordinates.
pub fn client_to_screen(hwnd: isize, x: i32, y: i32) -> (i32, i32) {
    let mut pt = POINT { x, y };
    unsafe {
        let _ = ClientToScreen(HWND(hwnd as *mut c_void), &mut pt);
    }
    (pt.x, pt.y)
}

/// Starts or updates a periodic Win32 timer on `hwnd`.
pub fn set_timer(hwnd: isize, id: usize, interval_ms: u32) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = SetTimer(HWND(hwnd as *mut c_void), id, interval_ms, None);
    }
}

/// Stops an active Win32 timer on `hwnd`.
pub fn kill_timer(hwnd: isize, id: usize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = KillTimer(HWND(hwnd as *mut c_void), id);
    }
}

/// Posts `WM_APP_ICON_READY` asynchronously from the icon worker thread to the host window.
pub fn post_icon_ready(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(
            HWND(hwnd as *mut c_void),
            WM_APP_ICON_READY,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Posts `WM_APP_MEDIA_FRAME` asynchronously from the media worker thread to the host window.
pub fn post_media_frame(hwnd_raw: isize, slot: usize) {
    if hwnd_raw == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(
            HWND(hwnd_raw as *mut c_void),
            WM_APP_MEDIA_FRAME,
            WPARAM(slot),
            LPARAM(0),
        );
    }
}

/// Captures mouse input for internal drag operations.
pub fn set_capture(hwnd: isize) {
    if hwnd != 0 {
        unsafe {
            let _ = SetCapture(HWND(hwnd as *mut c_void));
        }
    }
}

/// Releases mouse capture.
pub fn release_capture() {
    unsafe {
        let _ = ReleaseCapture();
    }
}

/// Returns `true` if either Shift key is currently held down.
pub fn is_shift_pressed() -> bool {
    unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 }
}

/// Returns `true` if either Alt (`VK_MENU`) key is currently held down.
pub fn is_alt_pressed() -> bool {
    unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 }
}

/// Unpacks signed 16-bit `(x, y)` coordinates from Win32 mouse `LPARAM`.
pub fn unpack_lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as u32;
    let x = (raw & 0xFFFF) as i16 as i32;
    let y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

/// Unpacks signed wheel delta from `WM_MOUSEWHEEL` `WPARAM`.
pub fn unpack_wheel_delta(wparam: WPARAM) -> i16 {
    ((wparam.0 >> 16) & 0xFFFF) as i16
}

/// Unpacks the X-button identifier (`XBUTTON1 = 1`, `XBUTTON2 = 2`) from `WM_XBUTTONDOWN` `WPARAM`.
pub fn unpack_xbutton(wparam: WPARAM) -> u16 {
    ((wparam.0 >> 16) & 0xFFFF) as u16
}

/// Signals the Win32 message loop to exit cleanly.
pub fn post_quit() {
    unsafe {
        PostQuitMessage(0);
    }
}

/// Runs the standard Win32 message loop until `WM_QUIT` (or error `-1`).
pub fn run_message_loop() {
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Ensures COM is initialized for the duration of a shell dialog call if not already initialized.
struct LocalComGuard(bool);

impl LocalComGuard {
    fn ensure() -> Self {
        let hr = unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
        };
        Self(hr.is_ok())
    }
}

impl Drop for LocalComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

unsafe fn pwstr_to_pathbuf_and_free(pwstr: PWSTR) -> Option<PathBuf> {
    if pwstr.0.is_null() {
        return None;
    }
    let mut len = 0usize;
    while *pwstr.0.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(pwstr.0, len);
    let path = PathBuf::from(OsString::from_wide(slice));
    CoTaskMemFree(Some(pwstr.0.cast()));
    Some(path)
}

/// Opens the native Windows multi-file picker (`IFileOpenDialog`) preserving `.lnk` shortcuts
/// (`FOS_ALLOWMULTISELECT | FOS_NODEREFERENCELINKS | FOS_FILEMUSTEXIST`).
pub fn pick_files_or_shortcuts(owner: isize) -> Vec<PathBuf> {
    let _com = LocalComGuard::ensure();
    unsafe {
        let Ok(dialog): windows::core::Result<IFileOpenDialog> =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
        else {
            return Vec::new();
        };

        if let Ok(opts) = dialog.GetOptions() {
            let _ = dialog.SetOptions(
                opts | FOS_ALLOWMULTISELECT | FOS_NODEREFERENCELINKS | FOS_FILEMUSTEXIST,
            );
        }
        let title = to_wide("Add Files or Shortcuts");
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));

        let owner_hwnd = HWND(owner as *mut c_void);
        if dialog.Show(owner_hwnd).is_err() {
            return Vec::new();
        }

        let Ok(results) = dialog.GetResults() else {
            return Vec::new();
        };
        let Ok(count) = results.GetCount() else {
            return Vec::new();
        };

        let mut paths = Vec::with_capacity(count as usize);
        for i in 0..count {
            if let Ok(item) = results.GetItemAt(i) {
                if let Ok(pwstr) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                    if let Some(p) = pwstr_to_pathbuf_and_free(pwstr) {
                        paths.push(p);
                    }
                }
            }
        }
        paths
    }
}

/// Opens the native Windows folder picker (`IFileOpenDialog` with `FOS_PICKFOLDERS | FOS_PATHMUSTEXIST`).
pub fn pick_folder(owner: isize) -> Option<PathBuf> {
    let _com = LocalComGuard::ensure();
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;

        if let Ok(opts) = dialog.GetOptions() {
            let _ = dialog.SetOptions(opts | FOS_PICKFOLDERS | FOS_PATHMUSTEXIST);
        }
        let title = to_wide("Add Folder");
        let _ = dialog.SetTitle(PCWSTR(title.as_ptr()));

        let owner_hwnd = HWND(owner as *mut c_void);
        dialog.Show(owner_hwnd).ok()?;

        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        pwstr_to_pathbuf_and_free(pwstr)
    }
}
