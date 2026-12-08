//! Per-pixel-alpha Win32 `WS_EX_LAYERED` window host (`UpdateLayeredWindow`, `DragAcceptFiles`,
//! `TrackMouseEvent`, desktop owner z-order management, hover-peek vs locked flyout modes).
//!
//! Owned by Builder 3 (`win-host`).

use std::ffi::{c_void, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    GetDC, ReleaseDC, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, BLENDFUNCTION, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, COLOR_BTNFACE, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, FF_DONTCARE, FW_NORMAL, HBRUSH, HFONT, OUT_DEFAULT_PRECIS,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE,
    TRACKMOUSEEVENT, VK_ESCAPE, VK_RETURN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, DragQueryPoint, FileOpenDialog, IFileOpenDialog,
    FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_NODEREFERENCELINKS, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, HDROP, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetCursorPos, GetMessageW, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW,
    IsDialogMessageW, KillTimer, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassExW,
    RegisterWindowMessageW, SendMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow, BS_DEFPUSHBUTTON,
    BS_PUSHBUTTON, CS_HREDRAW, CS_VREDRAW, ES_AUTOHSCROLL, GWLP_HWNDPARENT, GWLP_USERDATA,
    GWL_EXSTYLE, HMENU, HWND_BOTTOM, HWND_TOPMOST, IDCANCEL, IDC_ARROW, IDOK, MA_NOACTIVATE, MSG,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW,
    SW_SHOWNOACTIVATE, ULW_ALPHA, WINDOWPOS, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND,
    WM_KEYDOWN, WM_MOUSEACTIVATE, WM_SETFONT, WM_WINDOWPOSCHANGING, WNDCLASSEXW, WNDPROC,
    WS_BORDER, WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_CLIENTEDGE, WS_EX_DLGMODALFRAME,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_SYSMENU,
    WS_TABSTOP, WS_VISIBLE,
};

use crate::desktop_icons;
use crate::types::{AppError, AppResult, BgraSurface};

/// Custom window message posted by `IconCache` worker thread when new icons are ready.
pub const WM_APP_ICON_READY: u32 = 0x8001;
/// Custom window message used as `NOTIFYICONDATAW::uCallbackMessage` for the system tray icon.
pub const WM_APP_TRAY_ICON: u32 = 0x8002;

/// Window class name used for the desktop-anchored dock window.
pub const DOCK_CLASS_NAME: &str = "DesktopFoldersDockWnd";
/// Window class name used for the flyout folder panel window.
pub const PANEL_CLASS_NAME: &str = "DesktopFoldersPanelWnd";
/// Window class name used for the lightweight modal text prompt window.
const PROMPT_CLASS_NAME: &str = "DesktopFoldersTextPromptWnd";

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

/// Thin handle around a layered Win32 popup window (`dock_hwnd` or `panel_hwnd`).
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

    /// Creates the desktop-anchored layered dock window (`WS_POPUP | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`).
    /// Enables `DragAcceptFiles(hwnd, true)` for external file drops.
    pub fn create_dock(user_data: isize) -> AppResult<Self> {
        let class_wide = to_wide(DOCK_CLASS_NAME);
        let title_wide = to_wide("Desktop Folders Dock");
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

    /// Creates the flyout panel layered window (`WS_POPUP | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST`).
    /// Enables `DragAcceptFiles(hwnd, true)` for external file drops.
    pub fn create_panel(user_data: isize) -> AppResult<Self> {
        let class_wide = to_wide(PANEL_CLASS_NAME);
        let title_wide = to_wide("Desktop Folders Panel");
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

    /// Shows the window without taking keyboard focus (used for dock & hover-peek flyout).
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

    /// Attaches the dock window's `GWLP_HWNDPARENT` owner to the desktop host (`Progman`/`WorkerW`)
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

    /// Destroys the underlying Win32 window.
    pub fn destroy(&self) {
        if self.hwnd != 0 {
            unsafe {
                let _ = DestroyWindow(self.hwnd());
            }
        }
    }
}

/// Standard `WM_MOUSEACTIVATE` / `WM_WINDOWPOSCHANGING` guard for the desktop-anchored dock window.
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

/// Posts `WM_APP_ICON_READY` asynchronously from the icon worker thread to the UI window.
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

/// Signals the Win32 message loop to exit cleanly.
pub fn post_quit() {
    unsafe {
        PostQuitMessage(0);
    }
}

/// Runs the standard Win32 message loop until `WM_QUIT`.
pub fn run_message_loop() {
    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

struct TextPromptState {
    edit_hwnd: HWND,
    result: Option<String>,
    done: bool,
}

unsafe extern "system" fn text_prompt_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TextPromptState;
    if !state_ptr.is_null() {
        let state = &mut *state_ptr;
        match msg {
            WM_COMMAND => {
                let cmd_id = (wparam.0 & 0xFFFF) as i32;
                if cmd_id == IDOK.0 {
                    let len = GetWindowTextLengthW(state.edit_hwnd);
                    let text = if len > 0 {
                        let mut buf = vec![0u16; (len as usize) + 1];
                        let copied = GetWindowTextW(state.edit_hwnd, &mut buf);
                        OsString::from_wide(&buf[..(copied as usize)])
                            .to_string_lossy()
                            .trim()
                            .to_string()
                    } else {
                        String::new()
                    };
                    state.result = (!text.is_empty()).then_some(text);
                    state.done = true;
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                } else if cmd_id == IDCANCEL.0 {
                    state.result = None;
                    state.done = true;
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
            }
            WM_CLOSE => {
                state.result = None;
                state.done = true;
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Shows a lightweight, DPI-aware Win32 modal text input dialog centered on the primary monitor.
/// Returns `Some(trimmed_non_empty)` when the user confirms (`OK` or `Enter`), or `None` on Cancel/`Esc`.
pub fn prompt_text_input(
    owner: isize,
    title: &str,
    prompt: &str,
    initial: &str,
) -> Option<String> {
    unsafe {
        let hmodule = GetModuleHandleW(None).ok()?;
        let hinstance = HINSTANCE(hmodule.0);

        let class_wide = to_wide(PROMPT_CLASS_NAME);
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(text_prompt_wnd_proc),
            hInstance: hinstance,
            hCursor: cursor,
            hbrBackground: HBRUSH((COLOR_BTNFACE.0 + 1) as *mut c_void),
            lpszClassName: PCWSTR(class_wide.as_ptr()),
            ..Default::default()
        };
        let atom = RegisterClassExW(&wc);
        if atom == 0 && windows::Win32::Foundation::GetLastError().0 != 1410 {
            return None;
        }

        let monitor = desktop_icons::primary_monitor();
        let scale = monitor.dpi_scale();
        let sx = |v: f32| (v * scale).round() as i32;

        let client_w = sx(368.0);
        let client_h = sx(126.0);
        let style = WS_CAPTION | WS_SYSMENU | WS_POPUP | WS_CLIPCHILDREN;
        let ex_style = WS_EX_DLGMODALFRAME | WS_EX_TOPMOST;

        let mut win_rc = RECT {
            left: 0,
            top: 0,
            right: client_w,
            bottom: client_h,
        };
        let _ = AdjustWindowRectEx(&mut win_rc, style, false, ex_style);
        let win_w = win_rc.right - win_rc.left;
        let win_h = win_rc.bottom - win_rc.top;
        let win_x = monitor.work_area.left + (monitor.work_area.width() - win_w) / 2;
        let win_y = monitor.work_area.top + (monitor.work_area.height() - win_h) / 2;

        let title_wide = to_wide(title);
        let owner_hwnd = HWND(owner as *mut c_void);

        let dlg = CreateWindowExW(
            ex_style,
            PCWSTR(class_wide.as_ptr()),
            PCWSTR(title_wide.as_ptr()),
            style,
            win_x,
            win_y,
            win_w,
            win_h,
            owner_hwnd,
            None,
            hinstance,
            None,
        )
        .ok()?;
        disable_dwm_transitions(dlg);

        let font_name = to_wide("Segoe UI");
        let hfont: HFONT = CreateFontW(
            -sx(14.5),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            PCWSTR(font_name.as_ptr()),
        );

        let static_cls = to_wide("STATIC");
        let prompt_wide = to_wide(prompt);
        let label_hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(static_cls.as_ptr()),
            PCWSTR(prompt_wide.as_ptr()),
            WS_CHILD | WS_VISIBLE,
            sx(16.0),
            sx(14.0),
            sx(336.0),
            sx(20.0),
            dlg,
            None,
            hinstance,
            None,
        )
        .ok();

        let edit_cls = to_wide("EDIT");
        let init_wide = to_wide(initial);
        let edit_hwnd = match CreateWindowExW(
            WS_EX_CLIENTEDGE,
            PCWSTR(edit_cls.as_ptr()),
            PCWSTR(init_wide.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WS_TABSTOP | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            sx(16.0),
            sx(38.0),
            sx(336.0),
            sx(28.0),
            dlg,
            None,
            hinstance,
            None,
        ) {
            Ok(h) => h,
            Err(_) => {
                if !hfont.is_invalid() {
                    let _ = DeleteObject(hfont);
                }
                let _ = DestroyWindow(dlg);
                return None;
            }
        };

        let btn_cls = to_wide("BUTTON");
        let ok_wide = to_wide("OK");
        let ok_hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(btn_cls.as_ptr()),
            PCWSTR(ok_wide.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            sx(182.0),
            sx(82.0),
            sx(80.0),
            sx(28.0),
            dlg,
            HMENU(IDOK.0 as *mut c_void),
            hinstance,
            None,
        )
        .ok();

        let cancel_wide = to_wide("Cancel");
        let cancel_hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(btn_cls.as_ptr()),
            PCWSTR(cancel_wide.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            sx(272.0),
            sx(82.0),
            sx(80.0),
            sx(28.0),
            dlg,
            HMENU(IDCANCEL.0 as *mut c_void),
            hinstance,
            None,
        )
        .ok();

        if !hfont.is_invalid() {
            let font_wp = WPARAM(hfont.0 as usize);
            if let Some(h) = label_hwnd {
                let _ = SendMessageW(h, WM_SETFONT, font_wp, LPARAM(1));
            }
            let _ = SendMessageW(edit_hwnd, WM_SETFONT, font_wp, LPARAM(1));
            if let Some(h) = ok_hwnd {
                let _ = SendMessageW(h, WM_SETFONT, font_wp, LPARAM(1));
            }
            if let Some(h) = cancel_hwnd {
                let _ = SendMessageW(h, WM_SETFONT, font_wp, LPARAM(1));
            }
        }

        let mut state = TextPromptState {
            edit_hwnd,
            result: None,
            done: false,
        };
        SetWindowLongPtrW(dlg, GWLP_USERDATA, &mut state as *mut TextPromptState as isize);

        let _ = ShowWindow(dlg, SW_SHOW);
        let _ = SetForegroundWindow(dlg);
        let _ = SetFocus(edit_hwnd);
        let _ = SendMessageW(edit_hwnd, EM_SETSEL, WPARAM(0), LPARAM(-1));

        let mut msg = MSG::default();
        while !state.done {
            let gm = GetMessageW(&mut msg, None, 0, 0);
            if gm.0 == 0 {
                PostQuitMessage(msg.wParam.0 as i32);
                break;
            }
            if gm.0 < 0 {
                break;
            }
            if msg.message == WM_KEYDOWN {
                let vk = msg.wParam.0 as u16;
                if vk == VK_ESCAPE.0 {
                    let _ = SendMessageW(dlg, WM_COMMAND, WPARAM(IDCANCEL.0 as usize), LPARAM(0));
                    continue;
                }
                if vk == VK_RETURN.0 && msg.hwnd == edit_hwnd {
                    let _ = SendMessageW(dlg, WM_COMMAND, WPARAM(IDOK.0 as usize), LPARAM(0));
                    continue;
                }
            }
            if !IsDialogMessageW(dlg, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if !state.done {
            SetWindowLongPtrW(dlg, GWLP_USERDATA, 0);
            let _ = DestroyWindow(dlg);
        }
        if !hfont.is_invalid() {
            let _ = DeleteObject(hfont);
        }

        state.result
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
