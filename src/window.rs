//! Per-pixel-alpha Win32 `WS_EX_LAYERED` window host (`UpdateLayeredWindow`, `DragAcceptFiles`,
//! `TrackMouseEvent`, desktop owner z-order management, hover-peek/locked flyout, hover media
//! preview, hidden tray/notification owner, and mouse XBUTTON / keyboard helpers).
//!
//! Owned by Builder 4 (`win-host-v3`).

use std::cell::RefCell;
use std::ffi::{c_void, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION,
};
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
    GetWindowLongPtrW, IsWindow, IsWindowVisible, KillTimer, LoadCursorW, PostMessageW,
    PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow,
    WindowFromPoint, CS_HREDRAW, CS_VREDRAW, GWLP_HWNDPARENT, GWLP_USERDATA, GWL_EXSTYLE,
    HWND_BOTTOM, HWND_TOPMOST, IDC_ARROW, MA_NOACTIVATE, MSG, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, ULW_ALPHA,
    WINDOWPOS, WM_MOUSEACTIVATE, WM_WINDOWPOSCHANGING, WNDCLASSEXW, WNDPROC, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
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

/// Reusable per-window GDI memory DC + 32bpp top-down DIBSection so `present()` avoids
/// allocating & destroying GDI bitmaps on every frame (zero GDI churn during 24fps video).
#[derive(Debug)]
struct CachedDib {
    mem_dc: HDC,
    dib_bmp: HBITMAP,
    old_obj: HGDIOBJ,
    dib_bits: *mut u8,
    dib_size: (u32, u32),
}

impl CachedDib {
    unsafe fn create(screen_dc: HDC, width: u32, height: u32) -> AppResult<Self> {
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            return Err(AppError::Win32("CreateCompatibleDC failed".into()));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                // Negative height selects a top-down DIB matching BgraSurface row order.
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let dib_bmp = match CreateDIBSection(
            mem_dc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        ) {
            Ok(bmp) if !bmp.is_invalid() && !bits_ptr.is_null() => bmp,
            Ok(bmp) => {
                if !bmp.is_invalid() {
                    let _ = DeleteObject(bmp);
                }
                let _ = DeleteDC(mem_dc);
                return Err(AppError::Win32("CreateDIBSection returned null bits".into()));
            }
            Err(e) => {
                let _ = DeleteDC(mem_dc);
                return Err(AppError::Win32(format!("CreateDIBSection failed: {e}")));
            }
        };

        let old_obj = SelectObject(mem_dc, dib_bmp);
        Ok(Self {
            mem_dc,
            dib_bmp,
            old_obj,
            dib_bits: bits_ptr.cast::<u8>(),
            dib_size: (width, height),
        })
    }
}

impl Drop for CachedDib {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.old_obj.is_invalid() {
                    let _ = SelectObject(self.mem_dc, self.old_obj);
                }
                if !self.dib_bmp.is_invalid() {
                    let _ = DeleteObject(self.dib_bmp);
                }
                let _ = DeleteDC(self.mem_dc);
            } else if !self.dib_bmp.is_invalid() {
                let _ = DeleteObject(self.dib_bmp);
            }
        }
    }
}

/// Handle around a Win32 popup window (`dock`, `panel`, `preview`, or hidden `host`)
/// with a cached reusable GDI `DIBSection` for zero-churn `UpdateLayeredWindow` presents.
#[derive(Debug)]
pub struct LayeredWindow {
    hwnd: isize,
    dib_cache: RefCell<Option<CachedDib>>,
}

impl Drop for LayeredWindow {
    fn drop(&mut self) {
        self.release_dib_cache();
    }
}

impl LayeredWindow {
    /// Wraps an already-created `HWND` raw handle.
    pub fn from_raw(hwnd: isize) -> Self {
        Self {
            hwnd,
            dib_cache: RefCell::new(None),
        }
    }

    pub fn hwnd_raw(&self) -> isize {
        self.hwnd
    }

    fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut c_void)
    }

    /// Returns `true` if the underlying Win32 `HWND` is still a valid live window.
    pub fn is_window(&self) -> bool {
        self.hwnd != 0 && unsafe { IsWindow(self.hwnd()).as_bool() }
    }

    /// Returns `true` if the underlying Win32 `HWND` currently has `WS_VISIBLE`.
    pub fn is_visible(&self) -> bool {
        self.hwnd != 0 && unsafe { IsWindowVisible(self.hwnd()).as_bool() }
    }

    /// Returns the current `GWLP_HWNDPARENT` owner handle (or `0` if unowned).
    pub fn owner_hwnd_raw(&self) -> isize {
        if self.hwnd == 0 {
            return 0;
        }
        unsafe { GetWindowLongPtrW(self.hwnd(), GWLP_HWNDPARENT) }
    }

    /// Releases any cached GDI DIBSection and memory DC immediately.
    pub fn release_dib_cache(&self) {
        if let Ok(mut cache) = self.dib_cache.try_borrow_mut() {
            *cache = None;
        }
    }

    /// Returns the dimensions of the currently cached GDI DIBSection, if allocated.
    pub fn cached_dib_size(&self) -> Option<(u32, u32)> {
        self.dib_cache
            .try_borrow()
            .ok()
            .and_then(|c| c.as_ref().map(|d| d.dib_size))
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
            dib_cache: RefCell::new(None),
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
            dib_cache: RefCell::new(None),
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
            dib_cache: RefCell::new(None),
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
            dib_cache: RefCell::new(None),
        })
    }

    /// Uploads a premultiplied `BgraSurface` at `(x, y)` physical screen coordinates via
    /// a cached reusable 32bpp top-down `DIBSection` + `UpdateLayeredWindow` (`ULW_ALPHA`, `AC_SRC_ALPHA`).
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

            let mut cache = self
                .dib_cache
                .try_borrow_mut()
                .map_err(|_| AppError::Win32("re-entrant present() on LayeredWindow".into()))?;

            let needs_realloc = cache
                .as_ref()
                .is_none_or(|c| c.dib_size != (surface.width, surface.height));
            if needs_realloc {
                *cache = None;
                match CachedDib::create(screen_dc, surface.width, surface.height) {
                    Ok(dib) => *cache = Some(dib),
                    Err(err) => {
                        let _ = ReleaseDC(None, screen_dc);
                        return Err(err);
                    }
                }
            }

            let cached = cache.as_ref().expect("cached DIB just allocated");
            std::ptr::copy_nonoverlapping(
                surface.pixels.as_ptr(),
                cached.dib_bits,
                expected_bytes,
            );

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
                cached.mem_dc,
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );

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
    /// Never detaches from an existing desktop owner when `owner_hwnd` is transiently `None`/`0`.
    pub fn attach_to_desktop_owner(&self, owner_hwnd: Option<isize>) {
        if self.hwnd == 0 {
            return;
        }
        let Some(owner) = owner_hwnd.filter(|&h| h != 0) else {
            return;
        };
        let hwnd = self.hwnd();
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, owner);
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

    /// Releases cached GDI objects, clears `GWLP_USERDATA`, and destroys the underlying Win32 window cleanly.
    pub fn destroy(&self) {
        self.release_dib_cache();
        if self.hwnd != 0 {
            let hwnd = self.hwnd();
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
    }
}

/// Returns the `HWND` (as raw `isize`, or `0` if none) directly under physical screen point `(x, y)`.
pub fn window_from_point(x: i32, y: i32) -> isize {
    unsafe { WindowFromPoint(POINT { x, y }).0 as isize }
}

/// Registers `hwnd` to receive `WM_WTSSESSION_CHANGE` notifications for the current session
/// (lock/unlock/console connect/disconnect).
pub fn register_session_notification(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        WTSRegisterSessionNotification(HWND(hwnd as *mut c_void), NOTIFY_FOR_THIS_SESSION).is_ok()
    }
}

/// Unregisters `hwnd` from `WM_WTSSESSION_CHANGE` notifications cleanly on shutdown.
pub fn unregister_session_notification(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = WTSUnRegisterSessionNotification(HWND(hwnd as *mut c_void));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_dib_allocates_reuses_and_reallocates_cleanly() {
        unsafe {
            let screen_dc = GetDC(None);
            assert!(!screen_dc.is_invalid(), "GetDC(NULL) must succeed");

            let win = LayeredWindow::from_raw(0);
            assert_eq!(win.cached_dib_size(), None);

            // First allocation at 64x32
            {
                let mut cache = win.dib_cache.borrow_mut();
                *cache = Some(CachedDib::create(screen_dc, 64, 32).expect("create 64x32 DIB"));
            }
            assert_eq!(win.cached_dib_size(), Some((64, 32)));
            let (dc1, bmp1, bits1) = {
                let c = win.dib_cache.borrow();
                let d = c.as_ref().unwrap();
                assert!(!d.dib_bits.is_null());
                (d.mem_dc.0 as isize, d.dib_bmp.0 as isize, d.dib_bits as usize)
            };

            // Same size check: should NOT reallocate
            let needs_realloc_same = win
                .dib_cache
                .borrow()
                .as_ref()
                .is_none_or(|c| c.dib_size != (64, 32));
            assert!(!needs_realloc_same);
            {
                let c = win.dib_cache.borrow();
                let d = c.as_ref().unwrap();
                assert_eq!(d.mem_dc.0 as isize, dc1);
                assert_eq!(d.dib_bmp.0 as isize, bmp1);
                assert_eq!(d.dib_bits as usize, bits1);
            }

            // Resize to 128x48: drops old DIB and allocates fresh one
            {
                let mut cache = win.dib_cache.borrow_mut();
                *cache = None;
                *cache = Some(CachedDib::create(screen_dc, 128, 48).expect("create 128x48 DIB"));
            }
            assert_eq!(win.cached_dib_size(), Some((128, 48)));

            // Explicit release clears cache cleanly
            win.release_dib_cache();
            assert_eq!(win.cached_dib_size(), None);

            let _ = ReleaseDC(None, screen_dc);
        }
    }
}
