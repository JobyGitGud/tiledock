//! 100% custom dark-glass `PopupMenuWindow` (with cascade submenus, checkmarks, dividers,
//! keyboard nav, mouse-wheel scroll, click-outside dismissal) and custom dark-glass
//! `InputDialogWindow` (recessed text field, blinking caret, selection, clipboard,
//! Cancel + Confirm pills).
//!
//! Zero default Windows `TrackPopupMenu`, `CreatePopupMenu`, `EDIT`, or `BUTTON` chrome.
//!
//! Owned by Builder C (`media-and-menu`).

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tiny_skia::{
    Color as SkiaColor, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint,
    Path as SkiaPath, PathBuilder, Pixmap, Point as SkiaPoint, Rect as SkiaRect, SpreadMode,
    Stroke, Transform,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GlobalFree, COLORREF, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    DIB_RGB_COLORS,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, ReleaseCapture, SetActiveWindow, SetCapture, SetFocus,
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END,
    VK_ESCAPE, VK_HOME, VK_LBUTTON, VK_LEFT, VK_MBUTTON, VK_RBUTTON, VK_RETURN, VK_RIGHT,
    VK_SHIFT, VK_SPACE, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetForegroundWindow, GetWindowLongPtrW, KillTimer, LoadCursorW, MsgWaitForMultipleObjects,
    PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassExW, SetForegroundWindow, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, TranslateMessage, UpdateLayeredWindow,
    WindowFromPoint, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HWND_TOPMOST, IDC_ARROW,
    IDC_IBEAM, MA_NOACTIVATE, MSG, PM_REMOVE, QS_ALLINPUT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, ULW_ALPHA, WA_INACTIVE, WM_ACTIVATE,
    WM_CANCELMODE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDBLCLK,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCLBUTTONDOWN, WM_NCMBUTTONDOWN, WM_NCRBUTTONDOWN, WM_NULL, WM_QUIT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSEXW, WNDPROC, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::theme::{Color, Theme};
use crate::types::{BgraSurface, MenuEntry, MonitorInfo, Point, Rect, ScreenRect};

// ── Constants & Visual Tokens ───────────────────────────────────────────────

const POPUP_CLASS_NAME: &str = "TileDockDarkGlassPopupMenuWnd";
const DIALOG_CLASS_NAME: &str = "TileDockDarkGlassInputDialogWnd";

const CF_UNICODETEXT: u32 = 13;

const MENU_SHADOW_PAD: f32 = 14.0;
const MENU_CARD_RADIUS: f32 = 14.0;
const MENU_PAD_Y: f32 = 6.0;
const MENU_PAD_X: f32 = 6.0;
const MENU_ROW_HEIGHT: f32 = 32.0;
const MENU_SEPARATOR_HEIGHT: f32 = 11.0;
const MENU_MIN_WIDTH: f32 = 188.0;
const MENU_MAX_WIDTH: f32 = 344.0;
const MENU_FONT_SIZE: f32 = 13.0;
const MENU_SHORTCUT_FONT_SIZE: f32 = 11.5;
const MENU_WORK_AREA_MARGIN: f32 = 10.0;
const MENU_SCROLLBAR_W: f32 = 4.0;

const CARD_BG: Color = [22, 25, 34, 245]; // rgba(22, 25, 34, 0.96)
const CARD_TOP_SHEEN: Color = [255, 255, 255, 16];
const CARD_BORDER: Color = [255, 255, 255, 42];
const SEPARATOR_COLOR: Color = [255, 255, 255, 24];
const HOVER_PILL_BG: Color = [99, 179, 255, 48];
const HOVER_PILL_BORDER: Color = [99, 179, 255, 112];
const SUBMENU_OPEN_BG: Color = [99, 179, 255, 32];
const DANGER_TEXT: Color = [255, 152, 152, 255];
const DANGER_TEXT_HOVER: Color = [255, 212, 212, 255];
const DANGER_HOVER_BG: Color = [235, 87, 87, 58];
const DANGER_HOVER_BORDER: Color = [235, 102, 102, 148];
const DISABLED_TEXT: Color = [132, 140, 158, 170];
const CHEVRON_COLOR: Color = [176, 184, 202, 220];

const DIALOG_SHADOW_PAD: f32 = 18.0;
const DIALOG_CARD_W: f32 = 384.0;
const DIALOG_CARD_H: f32 = 186.0;
const DIALOG_CARD_RADIUS: f32 = 18.0;
const INPUT_BG: Color = [11, 13, 20, 236];
const INPUT_BORDER_FOCUS: Color = [99, 179, 255, 226];
const INPUT_FOCUS_GLOW: Color = [99, 179, 255, 38];
const SELECTION_BG: Color = [99, 179, 255, 96];
const BTN_CANCEL_BG: Color = [255, 255, 255, 20];
const BTN_CANCEL_HOVER_BG: Color = [255, 255, 255, 38];
const BTN_CANCEL_BORDER: Color = [255, 255, 255, 40];
const BTN_CONFIRM_BG: Color = [99, 179, 255, 224];
const BTN_CONFIRM_HOVER_BG: Color = [122, 194, 255, 248];
const BTN_CONFIRM_DISABLED_BG: Color = [99, 179, 255, 72];
const BTN_CONFIRM_TEXT: Color = [12, 16, 24, 255];
const BTN_CONFIRM_TEXT_DISABLED: Color = [180, 196, 216, 155];

const TIMER_CARET_BLINK: usize = 1;
const CARET_BLINK_MS: u32 = 530;
const TIMER_OUTSIDE_CLICK: usize = 2;
const OUTSIDE_CLICK_POLL_MS: u32 = 30;

/// Process-wide re-entrancy guard ensuring at most ONE dark-glass popup menu or input dialog
/// can ever be open at a time (prevents nested modal loops and stacked/leaked menu windows).
static MODAL_UI_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Returns `true` if a dark-glass popup menu or input dialog is currently active.
pub fn is_modal_active() -> bool {
    MODAL_UI_ACTIVE.load(Ordering::Acquire)
}

/// RAII re-entrancy lock for `show_popup_menu` and `show_input_dialog`.
struct ModalUiGuard;

impl ModalUiGuard {
    fn acquire() -> Option<Self> {
        MODAL_UI_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for ModalUiGuard {
    fn drop(&mut self) {
        MODAL_UI_ACTIVE.store(false, Ordering::Release);
    }
}

// ── Public Frozen API ───────────────────────────────────────────────────────

/// Displays a custom dark-glass modal popup menu at `anchor_screen` (physical screen coords),
/// strictly clamped inside `monitor.work_area`, and returns the chosen `Action::id` or `None`.
pub fn show_popup_menu(
    theme: &Theme,
    anchor_screen: (i32, i32),
    items: &[MenuEntry],
    monitor: &MonitorInfo,
) -> Option<u32> {
    if items.is_empty() {
        return None;
    }

    let Some(_modal_guard) = ModalUiGuard::acquire() else {
        return None;
    };

    if register_window_class(POPUP_CLASS_NAME, Some(popup_menu_wnd_proc), false).is_err() {
        return None;
    }

    let session_box = Box::new(PopupSessionBox::new(theme, monitor.clone()));
    let session_ptr: *const PopupSessionBox<'_> = &*session_box;

    if !open_popup_root_level(&session_box, session_ptr, anchor_screen, items.to_vec()) {
        destroy_all_popup_levels(&session_box.session);
        return None;
    }

    run_popup_modal_loop(&session_box, session_ptr);
    let result = session_box.session.try_borrow().ok().and_then(|s| s.result);
    // Explicit cleanup + Drop safety net ensure ZERO leaked root or submenu HWNDs.
    destroy_all_popup_levels(&session_box.session);
    result
}

/// Displays a custom dark-glass modal text input dialog centered on `monitor.work_area`.
/// Returns `Some(trimmed_non_empty)` when confirmed (`Enter` or Confirm button), or `None` on Cancel/`Esc`.
pub fn show_input_dialog(
    theme: &Theme,
    monitor: &MonitorInfo,
    title: &str,
    prompt: &str,
    initial: &str,
    confirm_label: &str,
) -> Option<String> {
    let Some(_modal_guard) = ModalUiGuard::acquire() else {
        return None;
    };

    if register_window_class(DIALOG_CLASS_NAME, Some(input_dialog_wnd_proc), true).is_err() {
        return None;
    }

    let confirm_text = if confirm_label.trim().is_empty() {
        "OK".to_string()
    } else {
        confirm_label.trim().to_string()
    };

    let layout = compute_input_dialog_layout(monitor);
    let state_box = Box::new(DialogSessionBox::new(InputDialogSession {
        theme,
        monitor: monitor.clone(),
        layout,
        title: title.to_string(),
        prompt: prompt.to_string(),
        confirm_label: confirm_text,
        edit: TextEditState::new(initial),
        text_scroll_x: 0.0,
        caret_visible: true,
        selecting_with_mouse: false,
        hovered_btn: DialogButton::None,
        pressed_btn: DialogButton::None,
        pending_high_surrogate: None,
        hwnd: 0,
        ready_for_deactivate: false,
        ever_foreground: false,
        prev_mouse_buttons_down: 0,
        prev_escape_down: false,
        done: false,
        result: None,
    }));

    let state_ptr: *const DialogSessionBox<'_> = &*state_box;
    let hwnd = create_layered_popup(
        DIALOG_CLASS_NAME,
        "TileDock Dialog",
        false,
        state_ptr as isize,
    )?;
    if let Ok(mut st) = state_box.session.try_borrow_mut() {
        st.hwnd = hwnd.0 as isize;
        st.ensure_caret_visible();
        st.present();
    } else {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        return None;
    }

    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetActiveWindow(hwnd);
        let _ = SetFocus(hwnd);
        let _ = SetTimer(hwnd, TIMER_CARET_BLINK, CARET_BLINK_MS, None);
        let _ = SetTimer(hwnd, TIMER_OUTSIDE_CLICK, OUTSIDE_CLICK_POLL_MS, None);
    }

    if let Ok(mut st) = state_box.session.try_borrow_mut() {
        st.prev_mouse_buttons_down = async_mouse_buttons_mask();
        st.prev_escape_down = is_async_key_down(VK_ESCAPE.0 as i32);
        st.ever_foreground = unsafe { st.owns_hwnd(GetForegroundWindow()) };
        st.ready_for_deactivate = true;
    }
    state_box.ready_for_deactivate.store(true, Ordering::Release);

    run_dialog_modal_loop(&state_box);
    let result = state_box
        .session
        .try_borrow()
        .ok()
        .and_then(|s| s.result.clone());
    // Explicit cleanup + Drop safety net ensure ZERO leaked dialog HWNDs.
    destroy_dialog_session_window(&state_box.session);
    result
}

/// Applies any pending atomic `dismiss_requested` flag on `session_box` and returns `true`
/// if the popup modal loop should terminate. Never panics on `RefCell` borrow contention.
fn apply_pending_popup_dismiss<'a>(
    session_box: &PopupSessionBox<'a>,
    session_ptr: *const PopupSessionBox<'a>,
) -> bool {
    let dismiss_req = session_box.dismiss_requested.load(Ordering::Acquire);
    let (done, action) = match session_box.session.try_borrow_mut() {
        Ok(mut s) => {
            if dismiss_req && !s.done {
                let act = s.dismiss();
                (true, act)
            } else {
                (s.done, PopupAction::None)
            }
        }
        Err(_) => (dismiss_req, PopupAction::None),
    };
    execute_popup_action(session_box, session_ptr, action);
    done
}

/// Applies any pending atomic `dismiss_requested` flag on `state_box` and returns `true`
/// if the dialog modal loop should terminate. Never panics on `RefCell` borrow contention.
fn apply_pending_dialog_dismiss(state_box: &DialogSessionBox<'_>) -> bool {
    let dismiss_req = state_box.dismiss_requested.load(Ordering::Acquire);
    let (done, action) = match state_box.session.try_borrow_mut() {
        Ok(mut st) => {
            if dismiss_req && !st.done {
                let act = st.cancel();
                (true, act)
            } else {
                (st.done, DialogAction::None)
            }
        }
        Err(_) => (dismiss_req, DialogAction::None),
    };
    execute_dialog_action(action);
    done
}

fn run_popup_modal_loop<'a>(
    session_box: &PopupSessionBox<'a>,
    session_ptr: *const PopupSessionBox<'a>,
) {
    let mut msg = MSG::default();
    unsafe {
        loop {
            if apply_pending_popup_dismiss(session_box, session_ptr) {
                break;
            }

            let mut got_quit = false;
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    // Re-post WM_QUIT so the host application loop exits cleanly too.
                    PostQuitMessage(msg.wParam.0 as i32);
                    got_quit = true;
                    break;
                }
                let owns = session_box
                    .session
                    .try_borrow()
                    .map(|s| s.owns_hwnd(msg.hwnd))
                    .unwrap_or(false);
                if !owns {
                    match msg.message {
                        WM_LBUTTONDOWN
                        | WM_RBUTTONDOWN
                        | WM_MBUTTONDOWN
                        | WM_NCLBUTTONDOWN
                        | WM_NCRBUTTONDOWN
                        | WM_NCMBUTTONDOWN => {
                            // Click landed on another TileDock window (dock bar / panel / preview):
                            // dismiss the popup menu cleanly and swallow the click so nothing underneath fires.
                            session_box.dismiss_requested.store(true, Ordering::Release);
                            if apply_pending_popup_dismiss(session_box, session_ptr) {
                                return;
                            }
                            continue;
                        }
                        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_MOUSEWHEEL => {
                            // Swallow stray button-up / wheel events for non-menu windows while open.
                            continue;
                        }
                        _ => {}
                    }
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);

                if apply_pending_popup_dismiss(session_box, session_ptr) {
                    return;
                }
            }

            if got_quit || apply_pending_popup_dismiss(session_box, session_ptr) {
                break;
            }

            // Fallback outside-click / Escape / foreground watchdog poll: guarantees clean
            // dismissal even if `SetTimer` failed or Windows denied `SetForegroundWindow`.
            let watchdog_action = session_box
                .session
                .try_borrow_mut()
                .map(|mut s| s.handle_outside_click_watchdog())
                .unwrap_or(PopupAction::None);
            execute_popup_action(session_box, session_ptr, watchdog_action);

            if apply_pending_popup_dismiss(session_box, session_ptr) {
                break;
            }

            let _ = MsgWaitForMultipleObjects(None, false, OUTSIDE_CLICK_POLL_MS, QS_ALLINPUT);
        }
    }
}

fn run_dialog_modal_loop(state_box: &DialogSessionBox<'_>) {
    let mut msg = MSG::default();
    unsafe {
        loop {
            if apply_pending_dialog_dismiss(state_box) {
                break;
            }

            let mut got_quit = false;
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    got_quit = true;
                    break;
                }
                let owns = state_box
                    .session
                    .try_borrow()
                    .map(|st| st.owns_hwnd(msg.hwnd))
                    .unwrap_or(false);
                if !owns {
                    match msg.message {
                        WM_LBUTTONDOWN
                        | WM_RBUTTONDOWN
                        | WM_MBUTTONDOWN
                        | WM_NCLBUTTONDOWN
                        | WM_NCRBUTTONDOWN
                        | WM_NCMBUTTONDOWN => {
                            // Click landed outside the dialog on another TileDock window:
                            // cancel cleanly and swallow the click so the dialog can never trap the app.
                            state_box.dismiss_requested.store(true, Ordering::Release);
                            if apply_pending_dialog_dismiss(state_box) {
                                return;
                            }
                            continue;
                        }
                        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_MOUSEWHEEL => {
                            continue;
                        }
                        _ => {}
                    }
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);

                if apply_pending_dialog_dismiss(state_box) {
                    return;
                }
            }

            if got_quit || apply_pending_dialog_dismiss(state_box) {
                break;
            }

            // Fallback outside-click / Escape / foreground watchdog poll: guarantees clean
            // dismissal even if `SetTimer` failed or Windows denied `SetForegroundWindow`.
            let watchdog_action = state_box
                .session
                .try_borrow_mut()
                .map(|mut st| st.handle_outside_click_watchdog())
                .unwrap_or(DialogAction::None);
            execute_dialog_action(watchdog_action);

            if apply_pending_dialog_dismiss(state_box) {
                break;
            }

            let _ = MsgWaitForMultipleObjects(None, false, OUTSIDE_CLICK_POLL_MS, QS_ALLINPUT);
        }
    }
}

// ── Pure Popup Menu Layout & Clamping Engine ────────────────────────────────

/// Computed logical & physical geometry for one dark-glass popup menu card.
#[derive(Debug, Clone)]
pub struct PopupMenuLayout {
    pub dpi_scale: f32,
    /// Full window dimensions (card + shadow padding) in logical pixels.
    pub win_w_logical: f32,
    pub win_h_logical: f32,
    /// Card rectangle inside the window in logical pixels.
    pub card_rect: Rect,
    /// Scrollable viewport inside the card in logical pixels.
    pub viewport_rect: Rect,
    /// Per-entry row rectangles in logical content coordinates (starting at `y = 0`).
    pub row_rects: Vec<Rect>,
    /// Total height of all rows in logical pixels.
    pub content_h: f32,
    /// Maximum vertical scroll offset in logical pixels (`0.0` if no scrolling needed).
    pub max_scroll: f32,
    /// True if at least one entry in this menu level has `checked == true`.
    pub has_check_gutter: bool,
    /// Top-left window position in physical screen coordinates.
    pub win_screen_x: i32,
    pub win_screen_y: i32,
    /// Visible card rectangle in physical screen coordinates (strictly clamped to `monitor.work_area`).
    pub card_screen_rect: ScreenRect,
}

impl PopupMenuLayout {
    /// Computes menu card dimensions and clamped screen coordinates anchored at `anchor_screen`.
    pub fn compute_root(
        theme: &Theme,
        items: &[MenuEntry],
        anchor_screen: (i32, i32),
        monitor: &MonitorInfo,
    ) -> Self {
        let scale = monitor.dpi_scale();
        let metrics = measure_menu_card(theme, items, monitor);

        let card_w_px = (metrics.card_w * scale).round() as i32;
        let card_h_px = (metrics.card_h * scale).round() as i32;
        let margin_px = (MENU_WORK_AREA_MARGIN * scale).round() as i32;
        let wa = monitor.work_area;

        let mut card_x = anchor_screen.0;
        if card_x + card_w_px > wa.right - margin_px {
            card_x = anchor_screen.0 - card_w_px;
        }
        let mut card_y = anchor_screen.1;
        if card_y + card_h_px > wa.bottom - margin_px {
            card_y = anchor_screen.1 - card_h_px;
        }

        let (clamped_x, clamped_y) = clamp_card_to_work_area(card_x, card_y, card_w_px, card_h_px, wa, margin_px);
        build_menu_layout(metrics, scale, clamped_x, clamped_y, card_w_px, card_h_px)
    }

    /// Computes submenu card dimensions and clamped screen coordinates beside `parent_card` at `row_top_screen_y`.
    /// Auto-flips left/right when the right side would overflow `monitor.work_area`.
    pub fn compute_submenu(
        theme: &Theme,
        items: &[MenuEntry],
        parent_card: ScreenRect,
        row_top_screen_y: i32,
        monitor: &MonitorInfo,
    ) -> Self {
        let scale = monitor.dpi_scale();
        let metrics = measure_menu_card(theme, items, monitor);

        let card_w_px = (metrics.card_w * scale).round() as i32;
        let card_h_px = (metrics.card_h * scale).round() as i32;
        let margin_px = (MENU_WORK_AREA_MARGIN * scale).round() as i32;
        let overlap_px = (4.0 * scale).round() as i32;
        let pad_y_px = (MENU_PAD_Y * scale).round() as i32;
        let wa = monitor.work_area;

        // Prefer opening to the right of parent card; auto-flip left if it overflows.
        let right_x = parent_card.right - overlap_px;
        let left_x = parent_card.left - card_w_px + overlap_px;
        let card_x = if right_x + card_w_px <= wa.right - margin_px {
            right_x
        } else if left_x >= wa.left + margin_px {
            left_x
        } else {
            right_x
        };

        let mut card_y = row_top_screen_y - pad_y_px;
        if card_y + card_h_px > wa.bottom - margin_px {
            card_y = wa.bottom - margin_px - card_h_px;
        }

        let (clamped_x, clamped_y) = clamp_card_to_work_area(card_x, card_y, card_w_px, card_h_px, wa, margin_px);
        build_menu_layout(metrics, scale, clamped_x, clamped_y, card_w_px, card_h_px)
    }

    /// Hit-tests a logical point (relative to window origin) against menu rows with `scroll_offset`.
    pub fn hit_test_row(&self, pt_logical: Point, scroll_offset: f32) -> Option<usize> {
        if !self.viewport_rect.contains(pt_logical) {
            return None;
        }
        let content_y = pt_logical.y - self.viewport_rect.y + scroll_offset;
        for (idx, row) in self.row_rects.iter().enumerate() {
            if content_y >= row.y && content_y < row.bottom() {
                return Some(idx);
            }
        }
        None
    }

    /// Returns the physical screen Y coordinate of row `idx`'s top edge.
    pub fn row_screen_top(&self, idx: usize, scroll_offset: f32) -> i32 {
        let row_y = self.row_rects.get(idx).map(|r| r.y).unwrap_or(0.0);
        let logical_y = self.viewport_rect.y + row_y - scroll_offset;
        self.win_screen_y + (logical_y * self.dpi_scale).round() as i32
    }
}

struct MeasuredMenuCard {
    card_w: f32,
    card_h: f32,
    viewport_h: f32,
    content_h: f32,
    max_scroll: f32,
    row_rects: Vec<Rect>,
    has_check_gutter: bool,
}

fn measure_menu_card(
    theme: &Theme,
    items: &[MenuEntry],
    monitor: &MonitorInfo,
) -> MeasuredMenuCard {
    let scale = monitor.dpi_scale();
    let has_check_gutter = items
        .iter()
        .any(|e| matches!(e, MenuEntry::Action { checked: true, .. }));
    let left_pad = if has_check_gutter { 30.0 } else { 14.0 };

    let mut max_row_w = MENU_MIN_WIDTH;
    for entry in items {
        match entry {
            MenuEntry::Action {
                label, shortcut, ..
            } => {
                let lw = theme.measure_text(label, MENU_FONT_SIZE, false);
                let sw = shortcut
                    .as_deref()
                    .map(|s| 18.0 + theme.measure_text(s, MENU_SHORTCUT_FONT_SIZE, false))
                    .unwrap_or(0.0);
                let total = MENU_PAD_X * 2.0 + left_pad + lw + sw + 16.0;
                if total > max_row_w {
                    max_row_w = total;
                }
            }
            MenuEntry::Submenu { label, .. } => {
                let lw = theme.measure_text(label, MENU_FONT_SIZE, false);
                let total = MENU_PAD_X * 2.0 + left_pad + lw + 30.0;
                if total > max_row_w {
                    max_row_w = total;
                }
            }
            MenuEntry::Separator => {}
        }
    }

    let wa_logical_w = (monitor.work_area.width() as f32 / scale).max(200.0);
    let wa_logical_h = (monitor.work_area.height() as f32 / scale).max(160.0);

    let max_allowed_w = (wa_logical_w - MENU_WORK_AREA_MARGIN * 2.0)
        .min(MENU_MAX_WIDTH)
        .max(140.0);
    let card_w = max_row_w.clamp(MENU_MIN_WIDTH.min(max_allowed_w), max_allowed_w);

    let mut row_rects = Vec::with_capacity(items.len());
    let mut y = 0.0f32;
    let inner_w = (card_w - MENU_PAD_X * 2.0).max(40.0);
    for entry in items {
        let h = match entry {
            MenuEntry::Separator => MENU_SEPARATOR_HEIGHT,
            MenuEntry::Action { .. } | MenuEntry::Submenu { .. } => MENU_ROW_HEIGHT,
        };
        row_rects.push(Rect::new(0.0, y, inner_w, h));
        y += h;
    }

    let content_h = y;
    let max_card_h = (wa_logical_h - MENU_WORK_AREA_MARGIN * 2.0).max(64.0);
    let card_h = (content_h + MENU_PAD_Y * 2.0).min(max_card_h);
    let viewport_h = (card_h - MENU_PAD_Y * 2.0).max(1.0);
    let max_scroll = (content_h - viewport_h).max(0.0);

    MeasuredMenuCard {
        card_w,
        card_h,
        viewport_h,
        content_h,
        max_scroll,
        row_rects,
        has_check_gutter,
    }
}

fn clamp_card_to_work_area(
    card_x: i32,
    card_y: i32,
    card_w_px: i32,
    card_h_px: i32,
    wa: ScreenRect,
    margin_px: i32,
) -> (i32, i32) {
    let min_x = wa.left + margin_px;
    let max_x = (wa.right - margin_px - card_w_px).max(min_x);
    let min_y = wa.top + margin_px;
    let max_y = (wa.bottom - margin_px - card_h_px).max(min_y);
    (card_x.clamp(min_x, max_x), card_y.clamp(min_y, max_y))
}

fn build_menu_layout(
    m: MeasuredMenuCard,
    scale: f32,
    card_x_px: i32,
    card_y_px: i32,
    card_w_px: i32,
    card_h_px: i32,
) -> PopupMenuLayout {
    let shadow_px = (MENU_SHADOW_PAD * scale).round() as i32;
    let win_w_logical = m.card_w + MENU_SHADOW_PAD * 2.0;
    let win_h_logical = m.card_h + MENU_SHADOW_PAD * 2.0;
    let card_rect = Rect::new(MENU_SHADOW_PAD, MENU_SHADOW_PAD, m.card_w, m.card_h);
    let viewport_rect = Rect::new(
        card_rect.x + MENU_PAD_X,
        card_rect.y + MENU_PAD_Y,
        (m.card_w - MENU_PAD_X * 2.0).max(1.0),
        m.viewport_h,
    );

    PopupMenuLayout {
        dpi_scale: scale,
        win_w_logical,
        win_h_logical,
        card_rect,
        viewport_rect,
        row_rects: m.row_rects,
        content_h: m.content_h,
        max_scroll: m.max_scroll,
        has_check_gutter: m.has_check_gutter,
        win_screen_x: card_x_px - shadow_px,
        win_screen_y: card_y_px - shadow_px,
        card_screen_rect: ScreenRect::new(
            card_x_px,
            card_y_px,
            card_x_px + card_w_px,
            card_y_px + card_h_px,
        ),
    }
}

// ── Popup Menu Rendering ────────────────────────────────────────────────────

/// Renders a single dark-glass popup menu level into a premultiplied `BgraSurface`.
pub fn render_popup_menu_surface(
    theme: &Theme,
    items: &[MenuEntry],
    layout: &PopupMenuLayout,
    hovered_idx: Option<usize>,
    open_submenu_idx: Option<usize>,
    scroll_offset: f32,
) -> BgraSurface {
    let scale = layout.dpi_scale.max(0.5);
    let w = (layout.win_w_logical * scale).round().max(1.0) as u32;
    let h = (layout.win_h_logical * scale).round().max(1.0) as u32;
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return BgraSurface::empty(w, h);
    };

    let card_px = scale_rect(layout.card_rect, scale);
    let radius = MENU_CARD_RADIUS * scale;

    draw_soft_shadow(&mut pixmap, card_px, radius, scale);
    draw_frosted_glass_card(
        &mut pixmap,
        card_px,
        radius,
        CARD_BG,
        CARD_TOP_SHEEN,
        CARD_BORDER,
        scale,
    );

    let vp_px = scale_rect(layout.viewport_rect, scale);
    let has_scrollbar = layout.max_scroll > 0.5;
    let content_right_inset = if has_scrollbar {
        (MENU_SCROLLBAR_W + 6.0) * scale
    } else {
        0.0
    };
    let left_text_inset = if layout.has_check_gutter {
        30.0 * scale
    } else {
        12.0 * scale
    };

    let font_sz = MENU_FONT_SIZE * scale;
    let shortcut_sz = MENU_SHORTCUT_FONT_SIZE * scale;
    let line_h = theme.line_height(font_sz, false);
    let shortcut_h = theme.line_height(shortcut_sz, false);

    for (idx, entry) in items.iter().enumerate() {
        let Some(&row_local) = layout.row_rects.get(idx) else {
            continue;
        };
        let row_y = layout.viewport_rect.y + row_local.y - scroll_offset;
        if row_y + row_local.h < layout.viewport_rect.y - 2.0
            || row_y > layout.viewport_rect.bottom() + 2.0
        {
            continue;
        }

        let row_px = Rect::new(
            vp_px.x,
            row_y * scale,
            (vp_px.w - content_right_inset).max(20.0),
            row_local.h * scale,
        );

        match entry {
            MenuEntry::Separator => {
                let sy = (row_px.y + row_px.h * 0.5).round();
                let line = Rect::new(
                    row_px.x + 8.0 * scale,
                    sy,
                    (row_px.w - 16.0 * scale).max(4.0),
                    (1.0 * scale).max(1.0),
                );
                fill_rounded_rect(&mut pixmap, line, 0.5 * scale, SEPARATOR_COLOR, Some(vp_px));
            }
            MenuEntry::Action {
                label,
                checked,
                enabled,
                danger,
                shortcut,
                ..
            } => {
                let is_hovered = *enabled && hovered_idx == Some(idx);
                if is_hovered {
                    let pill = Rect::new(
                        row_px.x,
                        row_px.y + 1.0 * scale,
                        row_px.w,
                        (row_px.h - 2.0 * scale).max(4.0),
                    );
                    let (bg, border) = if *danger {
                        (DANGER_HOVER_BG, DANGER_HOVER_BORDER)
                    } else {
                        (HOVER_PILL_BG, HOVER_PILL_BORDER)
                    };
                    fill_rounded_rect(&mut pixmap, pill, 8.0 * scale, bg, Some(vp_px));
                    stroke_rounded_rect(&mut pixmap, pill, 8.0 * scale, 1.0 * scale, border, Some(vp_px));
                }

                if *checked {
                    let check_color = if *enabled {
                        theme.accent
                    } else {
                        DISABLED_TEXT
                    };
                    draw_checkmark(
                        &mut pixmap,
                        row_px.x + 14.0 * scale,
                        row_px.y + row_px.h * 0.5,
                        scale,
                        check_color,
                        Some(vp_px),
                    );
                }

                let shortcut_w = shortcut
                    .as_deref()
                    .map(|s| theme.measure_text(s, shortcut_sz, false) + 14.0 * scale)
                    .unwrap_or(0.0);

                let text_x = row_px.x + left_text_inset;
                let max_label_w = (row_px.w - left_text_inset - shortcut_w - 10.0 * scale).max(20.0);
                let display_label = theme.truncate_single_line(label, max_label_w, font_sz, false);
                let text_y = row_px.y + (row_px.h - line_h) * 0.5;

                let label_color = if !*enabled {
                    DISABLED_TEXT
                } else if *danger {
                    if is_hovered {
                        DANGER_TEXT_HOVER
                    } else {
                        DANGER_TEXT
                    }
                } else {
                    theme.text_primary
                };

                draw_text_line(
                    theme,
                    &mut pixmap,
                    &display_label,
                    text_x,
                    text_y,
                    font_sz,
                    false,
                    label_color,
                    Some(vp_px),
                );

                if let Some(sc) = shortcut.as_deref() {
                    let sc_w = theme.measure_text(sc, shortcut_sz, false);
                    let sc_x = row_px.right() - 10.0 * scale - sc_w;
                    let sc_y = row_px.y + (row_px.h - shortcut_h) * 0.5;
                    let sc_color = if *enabled {
                        theme.text_muted
                    } else {
                        DISABLED_TEXT
                    };
                    draw_text_line(
                        theme,
                        &mut pixmap,
                        sc,
                        sc_x,
                        sc_y,
                        shortcut_sz,
                        false,
                        sc_color,
                        Some(vp_px),
                    );
                }
            }
            MenuEntry::Submenu { label, enabled, .. } => {
                let is_hovered = *enabled && hovered_idx == Some(idx);
                let is_open = *enabled && open_submenu_idx == Some(idx);
                if is_hovered || is_open {
                    let pill = Rect::new(
                        row_px.x,
                        row_px.y + 1.0 * scale,
                        row_px.w,
                        (row_px.h - 2.0 * scale).max(4.0),
                    );
                    let bg = if is_hovered {
                        HOVER_PILL_BG
                    } else {
                        SUBMENU_OPEN_BG
                    };
                    fill_rounded_rect(&mut pixmap, pill, 8.0 * scale, bg, Some(vp_px));
                    if is_hovered {
                        stroke_rounded_rect(
                            &mut pixmap,
                            pill,
                            8.0 * scale,
                            1.0 * scale,
                            HOVER_PILL_BORDER,
                            Some(vp_px),
                        );
                    }
                }

                let text_x = row_px.x + left_text_inset;
                let max_label_w = (row_px.w - left_text_inset - 26.0 * scale).max(20.0);
                let display_label = theme.truncate_single_line(label, max_label_w, font_sz, false);
                let text_y = row_px.y + (row_px.h - line_h) * 0.5;
                let label_color = if *enabled {
                    theme.text_primary
                } else {
                    DISABLED_TEXT
                };
                draw_text_line(
                    theme,
                    &mut pixmap,
                    &display_label,
                    text_x,
                    text_y,
                    font_sz,
                    false,
                    label_color,
                    Some(vp_px),
                );

                let chev_color = if *enabled {
                    if is_hovered || is_open {
                        theme.accent
                    } else {
                        CHEVRON_COLOR
                    }
                } else {
                    DISABLED_TEXT
                };
                draw_right_chevron(
                    &mut pixmap,
                    row_px.right() - 12.0 * scale,
                    row_px.y + row_px.h * 0.5,
                    scale,
                    chev_color,
                    Some(vp_px),
                );
            }
        }
    }

    // Smooth vertical scrollbar pill when items overflow the monitor height.
    if has_scrollbar && layout.content_h > 0.0 {
        let track_x = vp_px.right() - MENU_SCROLLBAR_W * scale - 1.0 * scale;
        let track = Rect::new(
            track_x,
            vp_px.y + 3.0 * scale,
            MENU_SCROLLBAR_W * scale,
            (vp_px.h - 6.0 * scale).max(8.0),
        );
        fill_rounded_rect(&mut pixmap, track, track.w * 0.5, Theme::SCROLLBAR_TRACK, None);

        let ratio = (layout.viewport_rect.h / layout.content_h).clamp(0.12, 1.0);
        let thumb_h = (track.h * ratio).max(22.0 * scale).min(track.h);
        let frac = (scroll_offset / layout.max_scroll).clamp(0.0, 1.0);
        let thumb_y = track.y + (track.h - thumb_h) * frac;
        let thumb = Rect::new(track.x, thumb_y, track.w, thumb_h);
        fill_rounded_rect(&mut pixmap, thumb, thumb.w * 0.5, Theme::SCROLLBAR_THUMB, None);
    }

    pixmap_to_bgra(&pixmap)
}

// ── Popup Menu Win32 Session & Cascade Manager ──────────────────────────────

struct MenuWindowBinding {
    session: *const c_void,
    level: usize,
}

/// Deferred Win32 window-lifecycle side effect executed strictly outside any `RefCell` borrow
/// so synchronous Win32 re-entrancy (`ShowWindow`, `DestroyWindow`, `CreateWindowExW`, etc.)
/// can never alias `&mut PopupMenuSession`.
#[derive(Debug, Default)]
enum PopupAction {
    #[default]
    None,
    HideAndWake {
        hwnds: Vec<isize>,
        root_hwnd: Option<isize>,
    },
    OpenSubmenu {
        parent_level: usize,
        row_idx: usize,
        select_first: bool,
    },
    CloseLevelsAfter {
        keep_level: usize,
    },
}

struct MenuLevel {
    hwnd: isize,
    binding: Box<MenuWindowBinding>,
    items: Vec<MenuEntry>,
    layout: PopupMenuLayout,
    hovered_idx: Option<usize>,
    open_submenu_idx: Option<usize>,
    pressed_idx: Option<usize>,
    scroll_offset: f32,
    tracking_mouse: bool,
}

impl MenuLevel {
    fn present(&self, theme: &Theme) {
        if self.hwnd == 0 {
            return;
        }
        let surf = render_popup_menu_surface(
            theme,
            &self.items,
            &self.layout,
            self.hovered_idx,
            self.open_submenu_idx,
            self.scroll_offset,
        );
        present_layered_surface(
            HWND(self.hwnd as *mut c_void),
            &surf,
            (self.layout.win_screen_x, self.layout.win_screen_y),
        );
    }

    fn ensure_row_visible(&mut self, idx: usize) {
        if self.layout.max_scroll <= 0.0 {
            return;
        }
        let Some(&row) = self.layout.row_rects.get(idx) else {
            return;
        };
        if row.y < self.scroll_offset {
            self.scroll_offset = row.y.clamp(0.0, self.layout.max_scroll);
        } else if row.bottom() > self.scroll_offset + self.layout.viewport_rect.h {
            self.scroll_offset =
                (row.bottom() - self.layout.viewport_rect.h).clamp(0.0, self.layout.max_scroll);
        }
    }
}

fn async_mouse_buttons_mask() -> u8 {
    let mut mask = 0u8;
    unsafe {
        if (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 {
            mask |= 1;
        }
        if (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0 {
            mask |= 2;
        }
        if (GetAsyncKeyState(VK_MBUTTON.0 as i32) as u16 & 0x8000) != 0 {
            mask |= 4;
        }
    }
    mask
}

fn is_async_key_down(vk: i32) -> bool {
    unsafe { (GetAsyncKeyState(vk) as u16 & 0x8000) != 0 }
}

/// Heap-owned wrapper for `PopupMenuSession` pairing the `RefCell` with lock-free atomic
/// dismissal state so re-entrant `WM_ACTIVATE(WA_INACTIVE)` / `WM_CANCELMODE` / `WM_CLOSE`
/// messages can NEVER be dropped even if `try_borrow_mut()` is busy inside `present()`.
struct PopupSessionBox<'a> {
    session: RefCell<PopupMenuSession<'a>>,
    dismiss_requested: Arc<AtomicBool>,
    ready_for_deactivate: AtomicBool,
}

impl<'a> PopupSessionBox<'a> {
    fn new(theme: &'a Theme, monitor: MonitorInfo) -> Self {
        Self {
            session: RefCell::new(PopupMenuSession::new(theme, monitor)),
            dismiss_requested: Arc::new(AtomicBool::new(false)),
            ready_for_deactivate: AtomicBool::new(false),
        }
    }

    fn request_dismiss(&self, wake_hwnd: HWND) {
        self.dismiss_requested.store(true, Ordering::Release);
        if !wake_hwnd.0.is_null() {
            unsafe {
                let _ = PostMessageW(wake_hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Records atomic dismissal before attempting `try_borrow_mut()` so a deactivation or cancel
    /// during synchronous Win32 re-entrancy (`present()`, `SetWindowPos()`, etc.) is never lost.
    fn note_reentrant_message(&self, msg: u32, wparam: WPARAM, lparam: LPARAM, wake_hwnd: HWND) {
        match msg {
            WM_CANCELMODE | WM_CLOSE => {
                self.request_dismiss(wake_hwnd);
            }
            WM_ACTIVATE => {
                let active_state = (wparam.0 & 0xFFFF) as u32;
                if active_state == WA_INACTIVE
                    && self.ready_for_deactivate.load(Ordering::Acquire)
                {
                    let other_hwnd = HWND(lparam.0 as *mut c_void);
                    let owned_other = self
                        .session
                        .try_borrow()
                        .map(|s| s.owns_hwnd(other_hwnd))
                        .unwrap_or(false);
                    if !owned_other {
                        self.request_dismiss(wake_hwnd);
                    }
                }
            }
            _ => {}
        }
    }
}

struct PopupMenuSession<'a> {
    theme: &'a Theme,
    monitor: MonitorInfo,
    levels: Vec<MenuLevel>,
    active_level: usize,
    ready_for_deactivate: bool,
    saw_button_down: bool,
    ever_foreground: bool,
    prev_mouse_buttons_down: u8,
    prev_escape_down: bool,
    done: bool,
    result: Option<u32>,
}

impl Drop for PopupMenuSession<'_> {
    fn drop(&mut self) {
        self.destroy_all_levels();
    }
}

impl<'a> PopupMenuSession<'a> {
    fn new(theme: &'a Theme, monitor: MonitorInfo) -> Self {
        Self {
            theme,
            monitor,
            levels: Vec::new(),
            active_level: 0,
            ready_for_deactivate: false,
            saw_button_down: false,
            ever_foreground: false,
            prev_mouse_buttons_down: 0,
            prev_escape_down: false,
            done: false,
            result: None,
        }
    }

    fn finish(&mut self, result: Option<u32>) -> PopupAction {
        if self.done {
            return PopupAction::None;
        }
        self.result = result;
        self.done = true;
        let hwnds: Vec<isize> = self
            .levels
            .iter()
            .map(|l| l.hwnd)
            .filter(|&h| h != 0)
            .collect();
        let root_hwnd = self.levels.first().map(|l| l.hwnd).filter(|&h| h != 0);
        PopupAction::HideAndWake { hwnds, root_hwnd }
    }

    fn dismiss(&mut self) -> PopupAction {
        self.finish(None)
    }

    fn destroy_level(lvl: MenuLevel) {
        if lvl.hwnd != 0 {
            let hwnd = HWND(lvl.hwnd as *mut c_void);
            unsafe {
                let _ = KillTimer(hwnd, TIMER_OUTSIDE_CLICK);
                let _ = ShowWindow(hwnd, SW_HIDE);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
        drop(lvl.binding);
    }

    fn take_levels_after(&mut self, keep_level: usize) -> Vec<MenuLevel> {
        let mut removed = Vec::new();
        while self.levels.len() > keep_level + 1 {
            if let Some(lvl) = self.levels.pop() {
                removed.push(lvl);
            }
        }
        if let Some(lvl) = self.levels.get_mut(keep_level) {
            if lvl.open_submenu_idx.is_some() {
                lvl.open_submenu_idx = None;
                lvl.present(self.theme);
            }
        }
        if self.active_level > keep_level {
            self.active_level = keep_level;
        }
        removed
    }

    fn destroy_all_levels(&mut self) {
        while let Some(lvl) = self.levels.pop() {
            Self::destroy_level(lvl);
        }
    }

    fn owns_hwnd(&self, hwnd: HWND) -> bool {
        let raw = hwnd.0 as isize;
        raw != 0 && self.levels.iter().any(|l| l.hwnd == raw)
    }

    fn point_in_any_card_screen(&self, sx: i32, sy: i32) -> bool {
        self.levels
            .iter()
            .any(|l| l.layout.card_screen_rect.contains(sx, sy))
    }

    /// Resolves a client-space point on `level_idx` to `(target_level_idx, logical_pt_in_target)`,
    /// checking cards top-down so overlapping shadow margins never swallow clicks meant for a parent card.
    fn resolve_card_target(
        &self,
        level_idx: usize,
        client_x: i32,
        client_y: i32,
    ) -> Option<(usize, Point)> {
        let src = self.levels.get(level_idx)?;
        let sx = src.layout.win_screen_x + client_x;
        let sy = src.layout.win_screen_y + client_y;

        if src.layout.card_screen_rect.contains(sx, sy) {
            let scale = src.layout.dpi_scale.max(0.5);
            return Some((
                level_idx,
                Point::new(client_x as f32 / scale, client_y as f32 / scale),
            ));
        }

        for (idx, lvl) in self.levels.iter().enumerate().rev() {
            if lvl.layout.card_screen_rect.contains(sx, sy) {
                let scale = lvl.layout.dpi_scale.max(0.5);
                let rel_x = sx - lvl.layout.win_screen_x;
                let rel_y = sy - lvl.layout.win_screen_y;
                return Some((idx, Point::new(rel_x as f32 / scale, rel_y as f32 / scale)));
            }
        }

        None
    }

    fn handle_outside_click_watchdog(&mut self) -> PopupAction {
        if self.done || !self.ready_for_deactivate {
            return PopupAction::None;
        }
        let fg = unsafe { GetForegroundWindow() };
        if self.owns_hwnd(fg) {
            self.ever_foreground = true;
        } else if self.ever_foreground && !fg.0.is_null() {
            return self.dismiss();
        }

        // Edge-triggered Escape poll so Esc ALWAYS dismisses even if Windows denied foreground focus.
        let esc_down = is_async_key_down(VK_ESCAPE.0 as i32);
        let freshly_escaped = esc_down && !self.prev_escape_down;
        self.prev_escape_down = esc_down;
        if freshly_escaped {
            return self.dismiss();
        }

        let cur_mask = async_mouse_buttons_mask();
        let freshly_pressed = cur_mask & !self.prev_mouse_buttons_down;
        self.prev_mouse_buttons_down = cur_mask;

        if freshly_pressed != 0 {
            let mut cursor = POINT::default();
            if unsafe { GetCursorPos(&mut cursor).is_ok() }
                && !self.point_in_any_card_screen(cursor.x, cursor.y)
            {
                let under = unsafe { WindowFromPoint(cursor) };
                if !self.owns_hwnd(under) {
                    return self.dismiss();
                }
            }
        }
        PopupAction::None
    }

    fn handle_mouse_move(
        &mut self,
        level_idx: usize,
        client_x: i32,
        client_y: i32,
    ) -> PopupAction {
        if self.done {
            return PopupAction::None;
        }
        if let Some(src) = self.levels.get_mut(level_idx) {
            if !src.tracking_mouse {
                src.tracking_mouse = true;
                arm_mouse_leave(src.hwnd);
            }
        } else {
            return PopupAction::None;
        }

        let Some((target_idx, pt)) = self.resolve_card_target(level_idx, client_x, client_y) else {
            if let Some(lvl) = self.levels.get_mut(level_idx) {
                let desired = lvl.open_submenu_idx;
                if lvl.hovered_idx != desired {
                    lvl.hovered_idx = desired;
                    lvl.present(self.theme);
                }
            }
            return PopupAction::None;
        };

        let hoverable = {
            let Some(lvl) = self.levels.get_mut(target_idx) else {
                return PopupAction::None;
            };
            let hit = lvl.layout.hit_test_row(pt, lvl.scroll_offset);
            let h = hit.filter(|&i| lvl.items.get(i).is_some_and(is_entry_selectable));
            self.active_level = target_idx;
            if lvl.hovered_idx != h {
                lvl.hovered_idx = h;
                lvl.present(self.theme);
            }
            h
        };

        if let Some(row_idx) = hoverable {
            match self.levels.get(target_idx).and_then(|l| l.items.get(row_idx)) {
                Some(MenuEntry::Submenu { enabled: true, .. }) => {
                    return PopupAction::OpenSubmenu {
                        parent_level: target_idx,
                        row_idx,
                        select_first: false,
                    };
                }
                _ => {
                    if self.levels.len() > target_idx + 1 {
                        return PopupAction::CloseLevelsAfter {
                            keep_level: target_idx,
                        };
                    }
                }
            }
        }
        PopupAction::None
    }

    fn handle_mouse_leave(&mut self, level_idx: usize) {
        if self.done {
            return;
        }
        if let Some(lvl) = self.levels.get_mut(level_idx) {
            lvl.tracking_mouse = false;
            // Keep parent row highlighted while its submenu is open.
            let desired = lvl.open_submenu_idx;
            if lvl.hovered_idx != desired {
                lvl.hovered_idx = desired;
                lvl.present(self.theme);
            }
        }
    }

    fn handle_mouse_down(
        &mut self,
        level_idx: usize,
        client_x: i32,
        client_y: i32,
    ) -> PopupAction {
        if self.done {
            return PopupAction::None;
        }
        let Some((target_idx, pt)) = self.resolve_card_target(level_idx, client_x, client_y) else {
            return self.dismiss();
        };

        self.saw_button_down = true;
        self.active_level = target_idx;

        let hit = {
            let Some(lvl) = self.levels.get_mut(target_idx) else {
                return PopupAction::None;
            };
            let h = lvl
                .layout
                .hit_test_row(pt, lvl.scroll_offset)
                .filter(|&i| lvl.items.get(i).is_some_and(is_entry_selectable));
            lvl.pressed_idx = h;
            if lvl.hovered_idx != h {
                lvl.hovered_idx = h;
                lvl.present(self.theme);
            }
            h
        };

        if let Some(row_idx) = hit {
            if matches!(
                self.levels.get(target_idx).and_then(|l| l.items.get(row_idx)),
                Some(MenuEntry::Submenu { enabled: true, .. })
            ) {
                return PopupAction::OpenSubmenu {
                    parent_level: target_idx,
                    row_idx,
                    select_first: false,
                };
            }
        }
        PopupAction::None
    }

    fn handle_mouse_up(
        &mut self,
        level_idx: usize,
        client_x: i32,
        client_y: i32,
    ) -> PopupAction {
        if self.done {
            return PopupAction::None;
        }
        let had_down = self.saw_button_down;
        self.saw_button_down = false;
        for lvl in &mut self.levels {
            lvl.pressed_idx = None;
        }
        if !had_down {
            // Ignore stray button-up from the click that opened the menu (e.g. panel `+ Add` button).
            return PopupAction::None;
        }

        let Some((target_idx, pt)) = self.resolve_card_target(level_idx, client_x, client_y) else {
            return PopupAction::None;
        };
        let hit = self.levels.get(target_idx).and_then(|lvl| {
            lvl.layout
                .hit_test_row(pt, lvl.scroll_offset)
                .filter(|&i| lvl.items.get(i).is_some_and(is_entry_selectable))
        });

        if let Some(row_idx) = hit {
            return self.activate_row(target_idx, row_idx);
        }
        PopupAction::None
    }

    fn handle_mouse_wheel(&mut self, delta: i16) {
        if self.done {
            return;
        }
        let mut cursor = POINT::default();
        let target_level = if unsafe { GetCursorPos(&mut cursor).is_ok() } {
            self.levels
                .iter()
                .enumerate()
                .rev()
                .find(|(_, l)| l.layout.card_screen_rect.contains(cursor.x, cursor.y))
                .map(|(i, _)| i)
                .unwrap_or(self.active_level)
        } else {
            self.active_level
        };

        if let Some(lvl) = self.levels.get_mut(target_level) {
            if lvl.layout.max_scroll > 0.0 {
                let steps = -(delta as f32 / 120.0);
                let next = (lvl.scroll_offset + steps * MENU_ROW_HEIGHT * 2.0)
                    .clamp(0.0, lvl.layout.max_scroll);
                if (next - lvl.scroll_offset).abs() > 0.1 {
                    lvl.scroll_offset = next;
                    lvl.present(self.theme);
                }
            }
        }
    }

    fn handle_key_down(&mut self, vk: u16) -> PopupAction {
        if self.done {
            return PopupAction::None;
        }
        let lvl_idx = self.active_level.min(self.levels.len().saturating_sub(1));
        match vk {
            x if x == VK_ESCAPE.0 => self.dismiss(),
            x if x == VK_DOWN.0 => {
                if let Some(lvl) = self.levels.get_mut(lvl_idx) {
                    if let Some(next) = step_enabled_index(&lvl.items, lvl.hovered_idx, 1) {
                        lvl.hovered_idx = Some(next);
                        lvl.ensure_row_visible(next);
                        lvl.present(self.theme);
                    }
                }
                if self.levels.len() > lvl_idx + 1 {
                    PopupAction::CloseLevelsAfter {
                        keep_level: lvl_idx,
                    }
                } else {
                    PopupAction::None
                }
            }
            x if x == VK_UP.0 => {
                if let Some(lvl) = self.levels.get_mut(lvl_idx) {
                    if let Some(prev) = step_enabled_index(&lvl.items, lvl.hovered_idx, -1) {
                        lvl.hovered_idx = Some(prev);
                        lvl.ensure_row_visible(prev);
                        lvl.present(self.theme);
                    }
                }
                if self.levels.len() > lvl_idx + 1 {
                    PopupAction::CloseLevelsAfter {
                        keep_level: lvl_idx,
                    }
                } else {
                    PopupAction::None
                }
            }
            x if x == VK_RIGHT.0 => {
                if let Some(row_idx) = self.levels.get(lvl_idx).and_then(|l| l.hovered_idx) {
                    if matches!(
                        self.levels.get(lvl_idx).and_then(|l| l.items.get(row_idx)),
                        Some(MenuEntry::Submenu { enabled: true, .. })
                    ) {
                        return PopupAction::OpenSubmenu {
                            parent_level: lvl_idx,
                            row_idx,
                            select_first: true,
                        };
                    }
                }
                PopupAction::None
            }
            x if x == VK_LEFT.0 => {
                if lvl_idx > 0 {
                    PopupAction::CloseLevelsAfter {
                        keep_level: lvl_idx - 1,
                    }
                } else {
                    PopupAction::None
                }
            }
            x if x == VK_RETURN.0 || x == VK_SPACE.0 => {
                if let Some(row_idx) = self.levels.get(lvl_idx).and_then(|l| l.hovered_idx) {
                    self.activate_row(lvl_idx, row_idx)
                } else {
                    PopupAction::None
                }
            }
            _ => PopupAction::None,
        }
    }

    fn activate_row(&mut self, level_idx: usize, row_idx: usize) -> PopupAction {
        let Some(entry) = self
            .levels
            .get(level_idx)
            .and_then(|l| l.items.get(row_idx))
            .cloned()
        else {
            return PopupAction::None;
        };

        match entry {
            MenuEntry::Action {
                id, enabled: true, ..
            } => self.finish(Some(id)),
            MenuEntry::Submenu { enabled: true, .. } => PopupAction::OpenSubmenu {
                parent_level: level_idx,
                row_idx,
                select_first: true,
            },
            _ => PopupAction::None,
        }
    }
}

fn open_popup_root_level<'a>(
    session_box: &PopupSessionBox<'a>,
    session_ptr: *const PopupSessionBox<'a>,
    anchor_screen: (i32, i32),
    items: Vec<MenuEntry>,
) -> bool {
    let layout = {
        let Ok(s) = session_box.session.try_borrow() else {
            return false;
        };
        PopupMenuLayout::compute_root(s.theme, &items, anchor_screen, &s.monitor)
    };
    let mut binding = Box::new(MenuWindowBinding {
        session: session_ptr.cast(),
        level: 0,
    });
    let binding_ptr: *mut MenuWindowBinding = &mut *binding;

    let Some(hwnd) = create_layered_popup(
        POPUP_CLASS_NAME,
        "TileDock Menu",
        false,
        binding_ptr as isize,
    ) else {
        return false;
    };

    if let Ok(mut s) = session_box.session.try_borrow_mut() {
        let level = MenuLevel {
            hwnd: hwnd.0 as isize,
            binding,
            items,
            layout,
            hovered_idx: None,
            open_submenu_idx: None,
            pressed_idx: None,
            scroll_offset: 0.0,
            tracking_mouse: false,
        };
        level.present(s.theme);
        s.levels.push(level);
        s.active_level = 0;
    } else {
        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
        drop(binding);
        return false;
    }

    unsafe {
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetActiveWindow(hwnd);
        let _ = SetFocus(hwnd);
        let _ = SetTimer(hwnd, TIMER_OUTSIDE_CLICK, OUTSIDE_CLICK_POLL_MS, None);
    }

    if let Ok(mut s) = session_box.session.try_borrow_mut() {
        s.prev_mouse_buttons_down = async_mouse_buttons_mask();
        s.prev_escape_down = is_async_key_down(VK_ESCAPE.0 as i32);
        s.ever_foreground = unsafe { s.owns_hwnd(GetForegroundWindow()) };
        s.ready_for_deactivate = true;
    }
    session_box.ready_for_deactivate.store(true, Ordering::Release);
    true
}

fn destroy_all_popup_levels(session_cell: &RefCell<PopupMenuSession<'_>>) {
    let levels: Vec<MenuLevel> = {
        let Ok(mut s) = session_cell.try_borrow_mut() else {
            return;
        };
        s.levels.drain(..).collect()
    };
    for lvl in levels.into_iter().rev() {
        PopupMenuSession::destroy_level(lvl);
    }
}

fn close_popup_levels_after(session_cell: &RefCell<PopupMenuSession<'_>>, keep_level: usize) {
    let removed = {
        let Ok(mut s) = session_cell.try_borrow_mut() else {
            return;
        };
        s.take_levels_after(keep_level)
    };
    for lvl in removed {
        PopupMenuSession::destroy_level(lvl);
    }
}

fn open_popup_submenu<'a>(
    session_box: &PopupSessionBox<'a>,
    session_ptr: *const PopupSessionBox<'a>,
    parent_level: usize,
    row_idx: usize,
    select_first: bool,
) {
    let session_cell = &session_box.session;
    // Fast path: submenu for this exact row is already open.
    {
        let Ok(mut s) = session_cell.try_borrow_mut() else {
            return;
        };
        if s.done {
            return;
        }
        if s.levels.get(parent_level).and_then(|l| l.open_submenu_idx) == Some(row_idx)
            && s.levels.len() > parent_level + 1
        {
            if select_first {
                s.active_level = parent_level + 1;
                let theme = s.theme;
                if let Some(child) = s.levels.get_mut(parent_level + 1) {
                    if child.hovered_idx.is_none() {
                        child.hovered_idx = first_enabled_index(&child.items);
                        child.present(theme);
                    }
                }
            }
            return;
        }
    }

    close_popup_levels_after(session_cell, parent_level);

    let prep = {
        let Ok(mut s) = session_cell.try_borrow_mut() else {
            return;
        };
        if s.done {
            return;
        }
        let Some(parent) = s.levels.get_mut(parent_level) else {
            return;
        };
        let Some(MenuEntry::Submenu {
            enabled: true,
            items,
            ..
        }) = parent.items.get(row_idx)
        else {
            return;
        };
        if items.is_empty() {
            return;
        }
        parent.open_submenu_idx = Some(row_idx);
        let card = parent.layout.card_screen_rect;
        let row_y = parent.layout.row_screen_top(row_idx, parent.scroll_offset);
        let sub_items = items.clone();
        let theme = s.theme;
        if let Some(p) = s.levels.get(parent_level) {
            p.present(theme);
        }
        let layout = PopupMenuLayout::compute_submenu(theme, &sub_items, card, row_y, &s.monitor);
        Some((sub_items, layout))
    };

    let Some((sub_items, layout)) = prep else {
        return;
    };

    let child_idx = parent_level + 1;
    let mut binding = Box::new(MenuWindowBinding {
        session: session_ptr.cast(),
        level: child_idx,
    });
    let binding_ptr: *mut MenuWindowBinding = &mut *binding;

    // Child submenus use WS_EX_NOACTIVATE so root retains keyboard focus without triggering WA_INACTIVE.
    let Some(hwnd) = create_layered_popup(
        POPUP_CLASS_NAME,
        "TileDock Submenu",
        true,
        binding_ptr as isize,
    ) else {
        return;
    };

    let initial_hover = if select_first {
        first_enabled_index(&sub_items)
    } else {
        None
    };

    let show_child = {
        match session_cell.try_borrow_mut() {
            Ok(mut s) if !s.done => {
                let child = MenuLevel {
                    hwnd: hwnd.0 as isize,
                    binding,
                    items: sub_items,
                    layout,
                    hovered_idx: initial_hover,
                    open_submenu_idx: None,
                    pressed_idx: None,
                    scroll_offset: 0.0,
                    tracking_mouse: false,
                };
                child.present(s.theme);
                s.levels.push(child);
                if select_first {
                    s.active_level = child_idx;
                }
                true
            }
            _ => {
                // Clear GWLP_USERDATA and destroy hwnd BEFORE `binding` drops.
                unsafe {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(hwnd);
                }
                drop(binding);
                false
            }
        }
    };

    if show_child {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
    }
}

fn execute_popup_action<'a>(
    session_box: &PopupSessionBox<'a>,
    session_ptr: *const PopupSessionBox<'a>,
    action: PopupAction,
) {
    match action {
        PopupAction::None => {}
        PopupAction::HideAndWake { hwnds, root_hwnd } => {
            for h in hwnds {
                unsafe {
                    let _ = ShowWindow(HWND(h as *mut c_void), SW_HIDE);
                }
            }
            if let Some(root) = root_hwnd {
                unsafe {
                    let _ = PostMessageW(HWND(root as *mut c_void), WM_NULL, WPARAM(0), LPARAM(0));
                }
            }
        }
        PopupAction::OpenSubmenu {
            parent_level,
            row_idx,
            select_first,
        } => {
            open_popup_submenu(session_box, session_ptr, parent_level, row_idx, select_first);
        }
        PopupAction::CloseLevelsAfter { keep_level } => {
            close_popup_levels_after(&session_box.session, keep_level);
        }
    }
}

fn is_entry_selectable(entry: &MenuEntry) -> bool {
    match entry {
        MenuEntry::Action { enabled, .. } | MenuEntry::Submenu { enabled, .. } => *enabled,
        MenuEntry::Separator => false,
    }
}

fn first_enabled_index(items: &[MenuEntry]) -> Option<usize> {
    items.iter().position(is_entry_selectable)
}

fn step_enabled_index(items: &[MenuEntry], current: Option<usize>, delta: isize) -> Option<usize> {
    let n = items.len();
    if n == 0 {
        return None;
    }
    let start = match current {
        Some(idx) => idx as isize,
        None => {
            if delta >= 0 {
                -1
            } else {
                n as isize
            }
        }
    };
    for step in 1..=n {
        let idx = (start + delta * step as isize).rem_euclid(n as isize) as usize;
        if is_entry_selectable(&items[idx]) {
            return Some(idx);
        }
    }
    None
}

unsafe extern "system" fn popup_menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    panic::catch_unwind(AssertUnwindSafe(|| {
        let binding_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const MenuWindowBinding;
        if binding_ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let session_ptr = (*binding_ptr).session as *const PopupSessionBox<'_>;
        let level_idx = (*binding_ptr).level;
        if session_ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let session_box = &*session_ptr;
        // Record dismissal atomically BEFORE trying `RefCell::try_borrow_mut()` so a re-entrant
        // deactivation/cancel/close during `present()` can NEVER be lost.
        session_box.note_reentrant_message(msg, wparam, lparam, hwnd);

        let mut action = PopupAction::None;
        let mut handled: Option<LRESULT> = None;

        if let Ok(mut session) = session_box.session.try_borrow_mut() {
            if session.done {
                return match msg {
                    WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
                    WM_ACTIVATE | WM_CANCELMODE | WM_CLOSE | WM_TIMER | WM_MOUSEMOVE
                    | WM_MOUSELEAVE | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN
                    | WM_LBUTTONUP | WM_RBUTTONUP | WM_MOUSEWHEEL | WM_KEYDOWN => LRESULT(0),
                    _ => DefWindowProcW(hwnd, msg, wparam, lparam),
                };
            }
            match msg {
                WM_MOUSEACTIVATE => {
                    if level_idx > 0 {
                        handled = Some(LRESULT(MA_NOACTIVATE as isize));
                    }
                }
                WM_ACTIVATE => {
                    let active_state = (wparam.0 & 0xFFFF) as u32;
                    if active_state == WA_INACTIVE && session.ready_for_deactivate {
                        let other_hwnd = HWND(lparam.0 as *mut c_void);
                        if !session.owns_hwnd(other_hwnd) {
                            action = session.dismiss();
                        }
                    } else if active_state != WA_INACTIVE {
                        session.ever_foreground = true;
                    }
                    handled = Some(LRESULT(0));
                }
                WM_TIMER if wparam.0 == TIMER_OUTSIDE_CLICK => {
                    action = session.handle_outside_click_watchdog();
                    handled = Some(LRESULT(0));
                }
                WM_CANCELMODE | WM_CLOSE => {
                    action = session.dismiss();
                    handled = Some(LRESULT(0));
                }
                WM_MOUSEMOVE => {
                    let (x, y) = unpack_lparam_xy(lparam);
                    action = session.handle_mouse_move(level_idx, x, y);
                    handled = Some(LRESULT(0));
                }
                WM_MOUSELEAVE => {
                    session.handle_mouse_leave(level_idx);
                    handled = Some(LRESULT(0));
                }
                WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                    let (x, y) = unpack_lparam_xy(lparam);
                    action = session.handle_mouse_down(level_idx, x, y);
                    handled = Some(LRESULT(0));
                }
                WM_LBUTTONUP | WM_RBUTTONUP => {
                    let (x, y) = unpack_lparam_xy(lparam);
                    action = session.handle_mouse_up(level_idx, x, y);
                    handled = Some(LRESULT(0));
                }
                WM_MOUSEWHEEL => {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                    session.handle_mouse_wheel(delta);
                    handled = Some(LRESULT(0));
                }
                WM_KEYDOWN => {
                    let vk = (wparam.0 & 0xFFFF) as u16;
                    action = session.handle_key_down(vk);
                    handled = Some(LRESULT(0));
                }
                _ => {}
            }
        }

        // Execute Win32 window-lifecycle side effects strictly after releasing the RefCell borrow.
        execute_popup_action(session_box, session_ptr, action);

        if let Some(res) = handled {
            res
        } else {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }))
    .unwrap_or_else(|_| DefWindowProcW(hwnd, msg, wparam, lparam))
}

// ── Pure Text Editing State Machine (Unit-Tested) ───────────────────────────

/// Pure Unicode single-line text editing state machine with selection, word jumps,
/// clipboard helpers, and cursor clamping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEditState {
    pub text: String,
    /// Caret position in Unicode scalar (`char`) units (`0..=char_len`).
    pub cursor: usize,
    /// Selection anchor in `char` units (`anchor == cursor` means no selection).
    pub anchor: usize,
}

impl TextEditState {
    /// Initializes the field with `initial` and selects all text for instant replacement.
    pub fn new(initial: &str) -> Self {
        let sanitized = sanitize_single_line(initial);
        let len = sanitized.chars().count();
        Self {
            text: sanitized,
            cursor: len,
            anchor: 0,
        }
    }

    pub fn char_len(&self) -> usize {
        self.text.chars().count()
    }

    /// Returns ordered selection `(start_char, end_char)` if non-empty.
    pub fn selection_range(&self) -> Option<(usize, usize)> {
        if self.cursor == self.anchor {
            None
        } else if self.anchor < self.cursor {
            Some((self.anchor, self.cursor))
        } else {
            Some((self.cursor, self.anchor))
        }
    }

    pub fn byte_offset_for_char(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }

    pub fn selected_text(&self) -> String {
        let Some((s, e)) = self.selection_range() else {
            return String::new();
        };
        let sb = self.byte_offset_for_char(s);
        let eb = self.byte_offset_for_char(e);
        self.text[sb..eb].to_string()
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.char_len();
    }

    pub fn set_cursor(&mut self, char_idx: usize, extend_selection: bool) {
        let clamped = char_idx.min(self.char_len());
        self.cursor = clamped;
        if !extend_selection {
            self.anchor = clamped;
        }
    }

    pub fn delete_selection(&mut self) -> bool {
        let Some((s, e)) = self.selection_range() else {
            return false;
        };
        let sb = self.byte_offset_for_char(s);
        let eb = self.byte_offset_for_char(e);
        self.text.replace_range(sb..eb, "");
        self.cursor = s;
        self.anchor = s;
        true
    }

    pub fn insert_str(&mut self, s: &str) {
        let clean = sanitize_single_line(s);
        if clean.is_empty() {
            return;
        }
        self.delete_selection();
        let insert_byte = self.byte_offset_for_char(self.cursor);
        let added_chars = clean.chars().count();
        self.text.insert_str(insert_byte, &clean);
        self.cursor += added_chars;
        self.anchor = self.cursor;
    }

    pub fn insert_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        let mut buf = [0u8; 4];
        self.insert_str(ch.encode_utf8(&mut buf));
    }

    pub fn backspace(&mut self, word: bool) {
        if self.delete_selection() {
            return;
        }
        if self.cursor == 0 {
            return;
        }
        let target = if word {
            self.prev_word_boundary(self.cursor)
        } else {
            self.cursor - 1
        };
        let sb = self.byte_offset_for_char(target);
        let eb = self.byte_offset_for_char(self.cursor);
        self.text.replace_range(sb..eb, "");
        self.cursor = target;
        self.anchor = target;
    }

    pub fn delete_forward(&mut self, word: bool) {
        if self.delete_selection() {
            return;
        }
        let len = self.char_len();
        if self.cursor >= len {
            return;
        }
        let target = if word {
            self.next_word_boundary(self.cursor)
        } else {
            self.cursor + 1
        };
        let sb = self.byte_offset_for_char(self.cursor);
        let eb = self.byte_offset_for_char(target);
        self.text.replace_range(sb..eb, "");
        self.anchor = self.cursor;
    }

    pub fn move_left(&mut self, extend_selection: bool, word: bool) {
        if !extend_selection {
            if let Some((s, _)) = self.selection_range() {
                self.cursor = s;
                self.anchor = s;
                return;
            }
        }
        let target = if word {
            self.prev_word_boundary(self.cursor)
        } else {
            self.cursor.saturating_sub(1)
        };
        self.set_cursor(target, extend_selection);
    }

    pub fn move_right(&mut self, extend_selection: bool, word: bool) {
        if !extend_selection {
            if let Some((_, e)) = self.selection_range() {
                self.cursor = e;
                self.anchor = e;
                return;
            }
        }
        let len = self.char_len();
        let target = if word {
            self.next_word_boundary(self.cursor)
        } else {
            (self.cursor + 1).min(len)
        };
        self.set_cursor(target, extend_selection);
    }

    pub fn move_home(&mut self, extend_selection: bool) {
        self.set_cursor(0, extend_selection);
    }

    pub fn move_end(&mut self, extend_selection: bool) {
        self.set_cursor(self.char_len(), extend_selection);
    }

    pub fn copy(&self) -> Option<String> {
        let sel = self.selected_text();
        (!sel.is_empty()).then_some(sel)
    }

    pub fn cut(&mut self) -> Option<String> {
        let sel = self.copy()?;
        self.delete_selection();
        Some(sel)
    }

    pub fn confirmed_trimmed(&self) -> Option<String> {
        let trimmed = self.text.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }

    fn prev_word_boundary(&self, from: usize) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = from.min(chars.len());
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    }

    fn next_word_boundary(&self, from: usize) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = from.min(chars.len());
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        i
    }
}

fn sanitize_single_line(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch == '\r' || ch == '\n' || ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

// ── Dark-Glass Input Dialog Layout & Renderer ───────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DialogButton {
    None,
    Input,
    Cancel,
    Confirm,
}

#[derive(Debug, Clone, Copy)]
pub struct InputDialogLayout {
    pub dpi_scale: f32,
    pub win_w_logical: f32,
    pub win_h_logical: f32,
    pub card_rect: Rect,
    pub input_rect: Rect,
    pub input_text_rect: Rect,
    pub cancel_rect: Rect,
    pub confirm_rect: Rect,
    pub win_screen_x: i32,
    pub win_screen_y: i32,
    pub card_screen_rect: ScreenRect,
}

pub fn compute_input_dialog_layout(monitor: &MonitorInfo) -> InputDialogLayout {
    let scale = monitor.dpi_scale();
    let wa = monitor.work_area;
    let wa_w_logical = (wa.width() as f32 / scale).max(260.0);
    let wa_h_logical = (wa.height() as f32 / scale).max(160.0);

    let card_w = DIALOG_CARD_W.min(wa_w_logical - 24.0).max(260.0);
    let card_h = DIALOG_CARD_H.min(wa_h_logical - 24.0).max(164.0);
    let win_w = card_w + DIALOG_SHADOW_PAD * 2.0;
    let win_h = card_h + DIALOG_SHADOW_PAD * 2.0;

    let card_rect = Rect::new(DIALOG_SHADOW_PAD, DIALOG_SHADOW_PAD, card_w, card_h);
    let pad_x = 22.0;
    let input_rect = Rect::new(
        card_rect.x + pad_x,
        card_rect.y + 72.0,
        (card_w - pad_x * 2.0).max(100.0),
        38.0,
    );
    let input_text_rect = Rect::new(
        input_rect.x + 12.0,
        input_rect.y + 4.0,
        (input_rect.w - 24.0).max(40.0),
        input_rect.h - 8.0,
    );

    let btn_h = 34.0;
    let btn_y = card_rect.bottom() - 20.0 - btn_h;
    let confirm_w = 96.0;
    let cancel_w = 84.0;
    let confirm_rect = Rect::new(card_rect.right() - pad_x - confirm_w, btn_y, confirm_w, btn_h);
    let cancel_rect = Rect::new(confirm_rect.x - 10.0 - cancel_w, btn_y, cancel_w, btn_h);

    let card_w_px = (card_w * scale).round() as i32;
    let card_h_px = (card_h * scale).round() as i32;
    let shadow_px = (DIALOG_SHADOW_PAD * scale).round() as i32;
    let margin_px = (12.0 * scale).round() as i32;

    let centered_x = wa.left + (wa.width() - card_w_px) / 2;
    let centered_y = wa.top + (wa.height() - card_h_px) / 2;
    let (card_x, card_y) = clamp_card_to_work_area(centered_x, centered_y, card_w_px, card_h_px, wa, margin_px);

    InputDialogLayout {
        dpi_scale: scale,
        win_w_logical: win_w,
        win_h_logical: win_h,
        card_rect,
        input_rect,
        input_text_rect,
        cancel_rect,
        confirm_rect,
        win_screen_x: card_x - shadow_px,
        win_screen_y: card_y - shadow_px,
        card_screen_rect: ScreenRect::new(card_x, card_y, card_x + card_w_px, card_y + card_h_px),
    }
}

/// Deferred Win32 side effect for `InputDialogSession` executed strictly outside any `RefCell` borrow.
#[derive(Debug, Default)]
enum DialogAction {
    #[default]
    None,
    SetCapture(isize),
    ReleaseCapture,
    HideAndWake {
        hwnd: isize,
        release_capture: bool,
    },
}

fn execute_dialog_action(action: DialogAction) {
    match action {
        DialogAction::None => {}
        DialogAction::SetCapture(h) => {
            if h != 0 {
                unsafe {
                    let _ = SetCapture(HWND(h as *mut c_void));
                }
            }
        }
        DialogAction::ReleaseCapture => unsafe {
            let _ = ReleaseCapture();
        },
        DialogAction::HideAndWake {
            hwnd,
            release_capture,
        } => {
            if release_capture {
                unsafe {
                    let _ = ReleaseCapture();
                }
            }
            if hwnd != 0 {
                let h = HWND(hwnd as *mut c_void);
                unsafe {
                    let _ = ShowWindow(h, SW_HIDE);
                    let _ = PostMessageW(h, WM_NULL, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
}

fn destroy_dialog_session_window(state_cell: &RefCell<InputDialogSession<'_>>) {
    let (hwnd_raw, release_cap) = {
        let Ok(mut st) = state_cell.try_borrow_mut() else {
            return;
        };
        let cap = st.selecting_with_mouse;
        st.selecting_with_mouse = false;
        let h = st.hwnd;
        st.hwnd = 0;
        (h, cap)
    };
    if release_cap {
        unsafe {
            let _ = ReleaseCapture();
        }
    }
    if hwnd_raw != 0 {
        let hwnd = HWND(hwnd_raw as *mut c_void);
        unsafe {
            let _ = KillTimer(hwnd, TIMER_CARET_BLINK);
            let _ = KillTimer(hwnd, TIMER_OUTSIDE_CLICK);
            let _ = ShowWindow(hwnd, SW_HIDE);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(hwnd);
        }
    }
}

/// Heap-owned wrapper for `InputDialogSession` pairing the `RefCell` with lock-free atomic
/// dismissal state so re-entrant `WM_ACTIVATE(WA_INACTIVE)` / `WM_CANCELMODE` / `WM_CLOSE`
/// messages can NEVER be dropped even if `try_borrow_mut()` is busy inside `present()`.
struct DialogSessionBox<'a> {
    session: RefCell<InputDialogSession<'a>>,
    dismiss_requested: Arc<AtomicBool>,
    ready_for_deactivate: AtomicBool,
}

impl<'a> DialogSessionBox<'a> {
    fn new(session: InputDialogSession<'a>) -> Self {
        Self {
            session: RefCell::new(session),
            dismiss_requested: Arc::new(AtomicBool::new(false)),
            ready_for_deactivate: AtomicBool::new(false),
        }
    }

    fn request_dismiss(&self, wake_hwnd: HWND) {
        self.dismiss_requested.store(true, Ordering::Release);
        if !wake_hwnd.0.is_null() {
            unsafe {
                let _ = PostMessageW(wake_hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn note_reentrant_message(&self, msg: u32, wparam: WPARAM, lparam: LPARAM, wake_hwnd: HWND) {
        match msg {
            WM_CANCELMODE | WM_CLOSE => {
                self.request_dismiss(wake_hwnd);
            }
            WM_ACTIVATE => {
                let active_state = (wparam.0 & 0xFFFF) as u32;
                if active_state == WA_INACTIVE
                    && self.ready_for_deactivate.load(Ordering::Acquire)
                {
                    let other_hwnd = HWND(lparam.0 as *mut c_void);
                    let owned_other = self
                        .session
                        .try_borrow()
                        .map(|s| s.owns_hwnd(other_hwnd))
                        .unwrap_or(false);
                    if !owned_other {
                        self.request_dismiss(wake_hwnd);
                    }
                }
            }
            _ => {}
        }
    }
}

struct InputDialogSession<'a> {
    theme: &'a Theme,
    monitor: MonitorInfo,
    layout: InputDialogLayout,
    title: String,
    prompt: String,
    confirm_label: String,
    edit: TextEditState,
    text_scroll_x: f32,
    caret_visible: bool,
    selecting_with_mouse: bool,
    hovered_btn: DialogButton,
    pressed_btn: DialogButton,
    pending_high_surrogate: Option<u16>,
    hwnd: isize,
    ready_for_deactivate: bool,
    ever_foreground: bool,
    prev_mouse_buttons_down: u8,
    prev_escape_down: bool,
    done: bool,
    result: Option<String>,
}

impl<'a> InputDialogSession<'a> {
    fn input_font_sz_logical(&self) -> f32 {
        13.5
    }

    fn ensure_caret_visible(&mut self) {
        let font_sz = self.input_font_sz_logical();
        let caret_byte = self.edit.byte_offset_for_char(self.edit.cursor);
        let caret_x = self
            .theme
            .measure_text(&self.edit.text[..caret_byte], font_sz, false);
        let visible_w = self.layout.input_text_rect.w.max(20.0);

        if caret_x < self.text_scroll_x {
            self.text_scroll_x = (caret_x - 8.0).max(0.0);
        } else if caret_x > self.text_scroll_x + visible_w - 4.0 {
            self.text_scroll_x = (caret_x - visible_w + 12.0).max(0.0);
        }

        let total_w = self.theme.measure_text(&self.edit.text, font_sz, false);
        let max_scroll = (total_w - visible_w + 12.0).max(0.0);
        self.text_scroll_x = self.text_scroll_x.clamp(0.0, max_scroll);
    }

    fn char_index_at_logical_x(&self, logical_x: f32) -> usize {
        let rel_x = (logical_x - self.layout.input_text_rect.x + self.text_scroll_x).max(0.0);
        let font_sz = self.input_font_sz_logical();
        let mut prev_w = 0.0f32;
        let mut char_idx = 0usize;
        for (byte_idx, ch) in self.edit.text.char_indices() {
            let next_end = byte_idx + ch.len_utf8();
            let next_w = self
                .theme
                .measure_text(&self.edit.text[..next_end], font_sz, false);
            let mid = (prev_w + next_w) * 0.5;
            if rel_x < mid {
                return char_idx;
            }
            prev_w = next_w;
            char_idx += 1;
        }
        char_idx
    }

    fn reset_caret_blink(&mut self) {
        self.caret_visible = true;
        if self.hwnd != 0 {
            unsafe {
                let _ = SetTimer(
                    HWND(self.hwnd as *mut c_void),
                    TIMER_CARET_BLINK,
                    CARET_BLINK_MS,
                    None,
                );
            }
        }
    }

    fn hit_test(&self, pt_logical: Point) -> DialogButton {
        if self.layout.confirm_rect.contains(pt_logical) {
            DialogButton::Confirm
        } else if self.layout.cancel_rect.contains(pt_logical) {
            DialogButton::Cancel
        } else if self.layout.input_rect.contains(pt_logical) {
            DialogButton::Input
        } else {
            DialogButton::None
        }
    }

    fn owns_hwnd(&self, hwnd: HWND) -> bool {
        let raw = hwnd.0 as isize;
        raw != 0 && self.hwnd == raw
    }

    fn finish(&mut self, result: Option<String>) -> DialogAction {
        if self.done {
            return DialogAction::None;
        }
        self.result = result;
        self.done = true;
        let release_capture = self.selecting_with_mouse;
        self.selecting_with_mouse = false;
        DialogAction::HideAndWake {
            hwnd: self.hwnd,
            release_capture,
        }
    }

    fn destroy_window(&mut self) {
        if self.selecting_with_mouse {
            self.selecting_with_mouse = false;
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        if self.hwnd != 0 {
            let hwnd = HWND(self.hwnd as *mut c_void);
            self.hwnd = 0;
            unsafe {
                let _ = KillTimer(hwnd, TIMER_CARET_BLINK);
                let _ = KillTimer(hwnd, TIMER_OUTSIDE_CLICK);
                let _ = ShowWindow(hwnd, SW_HIDE);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(hwnd);
            }
        }
    }

    fn handle_outside_click_watchdog(&mut self) -> DialogAction {
        if self.done || !self.ready_for_deactivate {
            return DialogAction::None;
        }
        let fg = unsafe { GetForegroundWindow() };
        if self.owns_hwnd(fg) {
            self.ever_foreground = true;
        } else if self.ever_foreground && !fg.0.is_null() {
            return self.cancel();
        }

        // Edge-triggered Escape poll so Esc ALWAYS cancels even if Windows denied foreground focus.
        let esc_down = is_async_key_down(VK_ESCAPE.0 as i32);
        let freshly_escaped = esc_down && !self.prev_escape_down;
        self.prev_escape_down = esc_down;
        if freshly_escaped {
            return self.cancel();
        }

        let cur_mask = async_mouse_buttons_mask();
        let freshly_pressed = cur_mask & !self.prev_mouse_buttons_down;
        self.prev_mouse_buttons_down = cur_mask;

        if freshly_pressed != 0 && !self.selecting_with_mouse {
            let mut cursor = POINT::default();
            if unsafe { GetCursorPos(&mut cursor).is_ok() }
                && !self.layout.card_screen_rect.contains(cursor.x, cursor.y)
            {
                let under = unsafe { WindowFromPoint(cursor) };
                if !self.owns_hwnd(under) {
                    return self.cancel();
                }
            }
        }
        DialogAction::None
    }

    fn try_confirm(&mut self) -> DialogAction {
        if let Some(val) = self.edit.confirmed_trimmed() {
            self.finish(Some(val))
        } else {
            DialogAction::None
        }
    }

    fn cancel(&mut self) -> DialogAction {
        self.finish(None)
    }

    fn present(&self) {
        if self.hwnd == 0 {
            return;
        }
        let surf = self.render_surface();
        present_layered_surface(
            HWND(self.hwnd as *mut c_void),
            &surf,
            (self.layout.win_screen_x, self.layout.win_screen_y),
        );
    }

    fn render_surface(&self) -> BgraSurface {
        let scale = self.monitor.dpi_scale().max(0.5);
        let w = (self.layout.win_w_logical * scale).round().max(1.0) as u32;
        let h = (self.layout.win_h_logical * scale).round().max(1.0) as u32;
        let Some(mut pixmap) = Pixmap::new(w, h) else {
            return BgraSurface::empty(w, h);
        };

        let card_px = scale_rect(self.layout.card_rect, scale);
        let radius = DIALOG_CARD_RADIUS * scale;

        draw_soft_shadow(&mut pixmap, card_px, radius, scale);
        draw_frosted_glass_card(
            &mut pixmap,
            card_px,
            radius,
            CARD_BG,
            CARD_TOP_SHEEN,
            CARD_BORDER,
            scale,
        );

        // Title
        let title_sz = 16.0 * scale;
        let title_max_w = (self.layout.card_rect.w - 44.0) * scale;
        let title_txt = self
            .theme
            .truncate_single_line(&self.title, title_max_w, title_sz, true);
        draw_text_line(
            self.theme,
            &mut pixmap,
            &title_txt,
            (self.layout.card_rect.x + 22.0) * scale,
            (self.layout.card_rect.y + 18.0) * scale,
            title_sz,
            true,
            self.theme.text_primary,
            None,
        );

        // Prompt subtitle
        let prompt_sz = 12.5 * scale;
        let prompt_txt = self
            .theme
            .truncate_single_line(&self.prompt, title_max_w, prompt_sz, false);
        draw_text_line(
            self.theme,
            &mut pixmap,
            &prompt_txt,
            (self.layout.card_rect.x + 22.0) * scale,
            (self.layout.card_rect.y + 44.0) * scale,
            prompt_sz,
            false,
            self.theme.text_muted,
            None,
        );

        // Recessed rounded dark input box with cool-blue focus glow & border
        let input_px = scale_rect(self.layout.input_rect, scale);
        let input_radius = 10.0 * scale;
        fill_rounded_rect(
            &mut pixmap,
            input_px.inflate(2.5 * scale),
            input_radius + 2.0 * scale,
            INPUT_FOCUS_GLOW,
            None,
        );
        fill_rounded_rect(&mut pixmap, input_px, input_radius, INPUT_BG, None);
        stroke_rounded_rect(
            &mut pixmap,
            input_px,
            input_radius,
            1.5 * scale,
            INPUT_BORDER_FOCUS,
            None,
        );

        // Selection highlight, text, and blinking caret clipped cleanly inside input_text_rect
        let text_clip = scale_rect(self.layout.input_text_rect, scale);
        let input_font_logical = self.input_font_sz_logical();
        let input_font_px = input_font_logical * scale;
        let line_h = self.theme.line_height(input_font_px, false);
        let text_x = text_clip.x - self.text_scroll_x * scale;
        let text_y = input_px.y + (input_px.h - line_h) * 0.5;

        if let Some((sel_s, sel_e)) = self.edit.selection_range() {
            let sb = self.edit.byte_offset_for_char(sel_s);
            let eb = self.edit.byte_offset_for_char(sel_e);
            let sx = self
                .theme
                .measure_text(&self.edit.text[..sb], input_font_logical, false)
                * scale;
            let ex = self
                .theme
                .measure_text(&self.edit.text[..eb], input_font_logical, false)
                * scale;
            let sel_rect = Rect::new(
                text_x + sx,
                input_px.y + 7.0 * scale,
                (ex - sx).max(2.0 * scale),
                input_px.h - 14.0 * scale,
            );
            fill_rounded_rect(&mut pixmap, sel_rect, 4.0 * scale, SELECTION_BG, Some(text_clip));
        }

        if !self.edit.text.is_empty() {
            draw_text_line(
                self.theme,
                &mut pixmap,
                &self.edit.text,
                text_x,
                text_y,
                input_font_px,
                false,
                self.theme.text_primary,
                Some(text_clip),
            );
        }

        if self.caret_visible {
            let cb = self.edit.byte_offset_for_char(self.edit.cursor);
            let caret_off = self
                .theme
                .measure_text(&self.edit.text[..cb], input_font_logical, false)
                * scale;
            let caret_rect = Rect::new(
                (text_x + caret_off).round(),
                input_px.y + 8.0 * scale,
                (1.5 * scale).max(1.5),
                input_px.h - 16.0 * scale,
            );
            fill_rounded_rect(
                &mut pixmap,
                caret_rect,
                0.75 * scale,
                self.theme.text_primary,
                Some(text_clip.inflate(2.0 * scale)),
            );
        }

        // Footer Cancel + Confirm pill buttons
        let can_confirm = self.edit.confirmed_trimmed().is_some();
        let btn_font_sz = 13.0 * scale;
        let btn_line_h = self.theme.line_height(btn_font_sz, true);
        let btn_radius = 10.0 * scale;

        // Cancel pill
        let cancel_px = scale_rect(self.layout.cancel_rect, scale);
        let cancel_bg = if self.hovered_btn == DialogButton::Cancel {
            BTN_CANCEL_HOVER_BG
        } else {
            BTN_CANCEL_BG
        };
        fill_rounded_rect(&mut pixmap, cancel_px, btn_radius, cancel_bg, None);
        stroke_rounded_rect(
            &mut pixmap,
            cancel_px,
            btn_radius,
            1.0 * scale,
            BTN_CANCEL_BORDER,
            None,
        );
        let cancel_w = self.theme.measure_text("Cancel", btn_font_sz, false);
        draw_text_line(
            self.theme,
            &mut pixmap,
            "Cancel",
            cancel_px.x + (cancel_px.w - cancel_w) * 0.5,
            cancel_px.y + (cancel_px.h - self.theme.line_height(btn_font_sz, false)) * 0.5,
            btn_font_sz,
            false,
            self.theme.text_primary,
            None,
        );

        // Confirm accent pill
        let confirm_px = scale_rect(self.layout.confirm_rect, scale);
        let (confirm_bg, confirm_fg) = if !can_confirm {
            (BTN_CONFIRM_DISABLED_BG, BTN_CONFIRM_TEXT_DISABLED)
        } else if self.hovered_btn == DialogButton::Confirm {
            (BTN_CONFIRM_HOVER_BG, BTN_CONFIRM_TEXT)
        } else {
            (BTN_CONFIRM_BG, BTN_CONFIRM_TEXT)
        };
        fill_rounded_rect(&mut pixmap, confirm_px, btn_radius, confirm_bg, None);
        let confirm_lbl = self.theme.truncate_single_line(
            &self.confirm_label,
            confirm_px.w - 16.0 * scale,
            btn_font_sz,
            true,
        );
        let confirm_w = self.theme.measure_text(&confirm_lbl, btn_font_sz, true);
        draw_text_line(
            self.theme,
            &mut pixmap,
            &confirm_lbl,
            confirm_px.x + (confirm_px.w - confirm_w) * 0.5,
            confirm_px.y + (confirm_px.h - btn_line_h) * 0.5,
            btn_font_sz,
            true,
            confirm_fg,
            None,
        );

        pixmap_to_bgra(&pixmap)
    }

    fn handle_key_down(&mut self, vk: u16) -> DialogAction {
        let ctrl = is_key_down(VK_CONTROL.0 as i32);
        let shift = is_key_down(VK_SHIFT.0 as i32);

        if ctrl {
            match vk {
                // Ctrl+A
                0x41 => {
                    self.edit.select_all();
                    self.ensure_caret_visible();
                    self.reset_caret_blink();
                    self.present();
                    return DialogAction::None;
                }
                // Ctrl+C
                0x43 => {
                    if let Some(sel) = self.edit.copy() {
                        write_clipboard_text(HWND(self.hwnd as *mut c_void), &sel);
                    }
                    return DialogAction::None;
                }
                // Ctrl+X
                0x58 => {
                    if let Some(sel) = self.edit.cut() {
                        write_clipboard_text(HWND(self.hwnd as *mut c_void), &sel);
                        self.ensure_caret_visible();
                        self.reset_caret_blink();
                        self.present();
                    }
                    return DialogAction::None;
                }
                // Ctrl+V
                0x56 => {
                    if let Some(clip) = read_clipboard_text(HWND(self.hwnd as *mut c_void)) {
                        self.edit.insert_str(&clip);
                        self.ensure_caret_visible();
                        self.reset_caret_blink();
                        self.present();
                    }
                    return DialogAction::None;
                }
                _ => {}
            }
        }

        match vk {
            x if x == VK_RETURN.0 => return self.try_confirm(),
            x if x == VK_ESCAPE.0 => return self.cancel(),
            x if x == VK_LEFT.0 => {
                self.edit.move_left(shift, ctrl);
                self.ensure_caret_visible();
                self.reset_caret_blink();
                self.present();
            }
            x if x == VK_RIGHT.0 => {
                self.edit.move_right(shift, ctrl);
                self.ensure_caret_visible();
                self.reset_caret_blink();
                self.present();
            }
            x if x == VK_HOME.0 => {
                self.edit.move_home(shift);
                self.ensure_caret_visible();
                self.reset_caret_blink();
                self.present();
            }
            x if x == VK_END.0 => {
                self.edit.move_end(shift);
                self.ensure_caret_visible();
                self.reset_caret_blink();
                self.present();
            }
            x if x == VK_BACK.0 => {
                self.edit.backspace(ctrl);
                self.ensure_caret_visible();
                self.reset_caret_blink();
                self.present();
            }
            x if x == VK_DELETE.0 => {
                self.edit.delete_forward(ctrl);
                self.ensure_caret_visible();
                self.reset_caret_blink();
                self.present();
            }
            _ => {}
        }
        DialogAction::None
    }

    fn handle_char(&mut self, code_unit: u16) {
        if is_key_down(VK_CONTROL.0 as i32) {
            return;
        }
        // Handle UTF-16 surrogate pairs for emoji/astral Unicode input.
        if (0xD800..=0xDBFF).contains(&code_unit) {
            self.pending_high_surrogate = Some(code_unit);
            return;
        }
        let ch = if (0xDC00..=0xDFFF).contains(&code_unit) {
            let Some(high) = self.pending_high_surrogate.take() else {
                return;
            };
            let pair = [high, code_unit];
            match std::char::decode_utf16(pair).next() {
                Some(Ok(c)) => c,
                _ => return,
            }
        } else {
            self.pending_high_surrogate = None;
            let Some(c) = char::from_u32(code_unit as u32) else {
                return;
            };
            c
        };

        if ch < ' ' || ch == '\x7F' {
            return;
        }

        self.edit.insert_char(ch);
        self.ensure_caret_visible();
        self.reset_caret_blink();
        self.present();
    }
}

impl Drop for InputDialogSession<'_> {
    fn drop(&mut self) {
        self.destroy_window();
    }
}

unsafe extern "system" fn input_dialog_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    panic::catch_unwind(AssertUnwindSafe(|| {
        let state_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const DialogSessionBox<'_>;
        if state_ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let state_box = &*state_ptr;
        // Record dismissal atomically BEFORE trying `RefCell::try_borrow_mut()` so a re-entrant
        // deactivation/cancel/close during `present()` can NEVER be lost.
        state_box.note_reentrant_message(msg, wparam, lparam, hwnd);

        let mut action = DialogAction::None;
        let mut handled: Option<LRESULT> = None;

        if let Ok(mut state) = state_box.session.try_borrow_mut() {
            if state.done {
                return match msg {
                    WM_ACTIVATE | WM_CANCELMODE | WM_CLOSE | WM_TIMER | WM_KEYDOWN | WM_CHAR
                    | WM_MOUSEMOVE | WM_LBUTTONDBLCLK | WM_LBUTTONDOWN | WM_LBUTTONUP
                    | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_CAPTURECHANGED => LRESULT(0),
                    _ => DefWindowProcW(hwnd, msg, wparam, lparam),
                };
            }
            match msg {
                WM_ACTIVATE => {
                    let active_state = (wparam.0 & 0xFFFF) as u32;
                    if active_state == WA_INACTIVE && state.ready_for_deactivate {
                        let other_hwnd = HWND(lparam.0 as *mut c_void);
                        if !state.owns_hwnd(other_hwnd) {
                            action = state.cancel();
                        }
                    } else if active_state != WA_INACTIVE {
                        state.ever_foreground = true;
                    }
                    handled = Some(LRESULT(0));
                }
                WM_CANCELMODE | WM_CLOSE => {
                    action = state.cancel();
                    handled = Some(LRESULT(0));
                }
                WM_CAPTURECHANGED => {
                    state.selecting_with_mouse = false;
                    state.pressed_btn = DialogButton::None;
                    handled = Some(LRESULT(0));
                }
                WM_TIMER => {
                    if wparam.0 == TIMER_CARET_BLINK {
                        state.caret_visible = !state.caret_visible;
                        state.present();
                    } else if wparam.0 == TIMER_OUTSIDE_CLICK {
                        action = state.handle_outside_click_watchdog();
                    }
                    handled = Some(LRESULT(0));
                }
                WM_KEYDOWN => {
                    let vk = (wparam.0 & 0xFFFF) as u16;
                    action = state.handle_key_down(vk);
                    handled = Some(LRESULT(0));
                }
                WM_CHAR => {
                    let unit = (wparam.0 & 0xFFFF) as u16;
                    state.handle_char(unit);
                    handled = Some(LRESULT(0));
                }
                WM_SETCURSOR => {
                    let cursor_id = if state.hovered_btn == DialogButton::Input {
                        IDC_IBEAM
                    } else {
                        IDC_ARROW
                    };
                    if let Ok(hcur) = LoadCursorW(None, cursor_id) {
                        windows::Win32::UI::WindowsAndMessaging::SetCursor(hcur);
                    }
                    handled = Some(LRESULT(1));
                }
                WM_MOUSEMOVE => {
                    let (x, y) = unpack_lparam_xy(lparam);
                    let scale = state.layout.dpi_scale.max(0.5);
                    let pt = Point::new(x as f32 / scale, y as f32 / scale);
                    if state.selecting_with_mouse {
                        let idx = state.char_index_at_logical_x(pt.x);
                        state.edit.set_cursor(idx, true);
                        state.ensure_caret_visible();
                        state.reset_caret_blink();
                        state.present();
                        handled = Some(LRESULT(0));
                    } else {
                        let hit = state.hit_test(pt);
                        if state.hovered_btn != hit {
                            state.hovered_btn = hit;
                            state.present();
                        }
                        handled = Some(LRESULT(0));
                    }
                }
                WM_LBUTTONDBLCLK => {
                    let (x, y) = unpack_lparam_xy(lparam);
                    let scale = state.layout.dpi_scale.max(0.5);
                    let pt = Point::new(x as f32 / scale, y as f32 / scale);
                    if state.hit_test(pt) == DialogButton::Input {
                        state.edit.select_all();
                        state.ensure_caret_visible();
                        state.reset_caret_blink();
                        state.present();
                    }
                    handled = Some(LRESULT(0));
                }
                WM_LBUTTONDOWN => {
                    let (x, y) = unpack_lparam_xy(lparam);
                    let scale = state.layout.dpi_scale.max(0.5);
                    let pt = Point::new(x as f32 / scale, y as f32 / scale);
                    if !state.layout.card_rect.contains(pt) {
                        action = state.cancel();
                    } else {
                        let hit = state.hit_test(pt);
                        state.pressed_btn = hit;
                        if hit == DialogButton::Input {
                            let shift = is_key_down(VK_SHIFT.0 as i32);
                            let idx = state.char_index_at_logical_x(pt.x);
                            state.edit.set_cursor(idx, shift);
                            state.selecting_with_mouse = true;
                            action = DialogAction::SetCapture(hwnd.0 as isize);
                            state.ensure_caret_visible();
                            state.reset_caret_blink();
                            state.present();
                        }
                    }
                    handled = Some(LRESULT(0));
                }
                WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                    let (x, y) = unpack_lparam_xy(lparam);
                    let scale = state.layout.dpi_scale.max(0.5);
                    let pt = Point::new(x as f32 / scale, y as f32 / scale);
                    if !state.layout.card_rect.contains(pt) {
                        action = state.cancel();
                    }
                    handled = Some(LRESULT(0));
                }
                WM_LBUTTONUP => {
                    let had_cap = state.selecting_with_mouse;
                    state.selecting_with_mouse = false;
                    let (x, y) = unpack_lparam_xy(lparam);
                    let scale = state.layout.dpi_scale.max(0.5);
                    let pt = Point::new(x as f32 / scale, y as f32 / scale);
                    let hit = state.hit_test(pt);
                    let pressed = state.pressed_btn;
                    state.pressed_btn = DialogButton::None;
                    if hit == pressed {
                        action = match hit {
                            DialogButton::Cancel => state.cancel(),
                            DialogButton::Confirm => state.try_confirm(),
                            _ => {
                                if had_cap {
                                    DialogAction::ReleaseCapture
                                } else {
                                    DialogAction::None
                                }
                            }
                        };
                        if had_cap {
                            if let DialogAction::HideAndWake {
                                ref mut release_capture,
                                ..
                            } = action
                            {
                                *release_capture = true;
                            }
                        }
                    } else if had_cap {
                        action = DialogAction::ReleaseCapture;
                    }
                    handled = Some(LRESULT(0));
                }
                _ => {}
            }
        }

        // Execute SetCapture / ReleaseCapture / ShowWindow strictly after dropping RefCell borrow.
        execute_dialog_action(action);

        if let Some(res) = handled {
            res
        } else {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }))
    .unwrap_or_else(|_| DefWindowProcW(hwnd, msg, wparam, lparam))
}

// ── Win32 Clipboard Helpers ─────────────────────────────────────────────────

fn read_clipboard_text(hwnd: HWND) -> Option<String> {
    unsafe {
        OpenClipboard(hwnd).ok()?;
        let data = GetClipboardData(CF_UNICODETEXT).ok();
        let text = data.and_then(|handle| {
            let hglobal = HGLOBAL(handle.0);
            let byte_size = GlobalSize(hglobal);
            let max_units = (byte_size / size_of::<u16>()).min(65_536);
            if max_units == 0 {
                return None;
            }
            let ptr = GlobalLock(hglobal) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let raw_slice = std::slice::from_raw_parts(ptr, max_units);
            let len = raw_slice.iter().position(|&c| c == 0).unwrap_or(max_units);
            let s = String::from_utf16_lossy(&raw_slice[..len]);
            let _ = GlobalUnlock(hglobal);
            Some(s)
        });
        let _ = CloseClipboard();
        text
    }
}

fn write_clipboard_text(hwnd: HWND, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * size_of::<u16>();

    unsafe {
        if OpenClipboard(hwnd).is_err() {
            return;
        }
        if EmptyClipboard().is_err() {
            let _ = CloseClipboard();
            return;
        }
        if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
            let dst = GlobalLock(hmem) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                let _ = GlobalUnlock(hmem);
                if SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)).is_err() {
                    let _ = GlobalFree(hmem);
                }
            } else {
                let _ = GlobalFree(hmem);
            }
        }
        let _ = CloseClipboard();
    }
}

// ── Self-Contained Win32 Layered Window Utilities ───────────────────────────

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn register_window_class(class_name: &str, wnd_proc: WNDPROC, dbl_clicks: bool) -> Result<(), ()> {
    let wide_name = to_wide(class_name);
    unsafe {
        let hmodule = GetModuleHandleW(None).map_err(|_| ())?;
        let hinstance = HINSTANCE(hmodule.0);
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let mut style = CS_HREDRAW | CS_VREDRAW;
        if dbl_clicks {
            style |= CS_DBLCLKS;
        }
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style,
            lpfnWndProc: wnd_proc,
            hInstance: hinstance,
            hCursor: cursor,
            lpszClassName: PCWSTR(wide_name.as_ptr()),
            ..Default::default()
        };
        let atom = RegisterClassExW(&wc);
        if atom == 0 && windows::Win32::Foundation::GetLastError().0 != 1410 {
            return Err(());
        }
    }
    Ok(())
}

fn create_layered_popup(
    class_name: &str,
    title: &str,
    no_activate: bool,
    user_data: isize,
) -> Option<HWND> {
    let class_wide = to_wide(class_name);
    let title_wide = to_wide(title);
    let mut ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
    if no_activate {
        ex_style |= WS_EX_NOACTIVATE;
    }

    unsafe {
        let hmodule = GetModuleHandleW(None).ok()?;
        let hwnd = CreateWindowExW(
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
        .ok()?;

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, user_data);

        let disable: u32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            (&disable as *const u32).cast(),
            size_of::<u32>() as u32,
        );
        Some(hwnd)
    }
}

fn present_layered_surface(hwnd: HWND, surface: &BgraSurface, screen_pos: (i32, i32)) {
    if hwnd.0.is_null() || surface.width == 0 || surface.height == 0 {
        return;
    }
    let expected_bytes = (surface.width as usize) * (surface.height as usize) * 4;
    if surface.pixels.len() < expected_bytes {
        return;
    }

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: surface.width as i32,
                biHeight: -(surface.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        if let Ok(hbitmap) =
            CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        {
            if !hbitmap.is_invalid() && !bits_ptr.is_null() {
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
                let _ = UpdateLayeredWindow(
                    hwnd,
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
            }
            let _ = DeleteObject(hbitmap);
        }

        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
    }
}

fn arm_mouse_leave(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    let mut tme = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: HWND(hwnd as *mut c_void),
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

fn unpack_lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let raw = lparam.0 as u32;
    let x = (raw & 0xFFFF) as i16 as i32;
    let y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

fn is_key_down(vk: i32) -> bool {
    unsafe { (GetKeyState(vk) as u16 & 0x8000) != 0 }
}

// ── 2D Dark-Glass Drawing Primitives (`tiny-skia` + `fontdue`) ──────────────

fn scale_rect(r: Rect, scale: f32) -> Rect {
    Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale)
}

fn color_to_skia(c: Color) -> SkiaColor {
    SkiaColor::from_rgba8(c[0], c[1], c[2], c[3])
}

fn pixmap_to_bgra(pixmap: &Pixmap) -> BgraSurface {
    let src = pixmap.data();
    let mut pixels = vec![0u8; src.len()];
    for (s, d) in src.chunks_exact(4).zip(pixels.chunks_exact_mut(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
    BgraSurface {
        width: pixmap.width(),
        height: pixmap.height(),
        pixels,
    }
}

fn rounded_rect_path(rect: Rect, radius: f32) -> Option<SkiaPath> {
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return None;
    }
    let r = radius.max(0.0).min(rect.w * 0.5).min(rect.h * 0.5);
    if r <= 0.01 {
        let sr = SkiaRect::from_xywh(rect.x, rect.y, rect.w, rect.h)?;
        return Some(PathBuilder::from_rect(sr));
    }
    let k = r * 0.44771525;
    let x0 = rect.x;
    let y0 = rect.y;
    let x1 = rect.right();
    let y1 = rect.bottom();

    let mut pb = PathBuilder::new();
    pb.move_to(x0 + r, y0);
    pb.line_to(x1 - r, y0);
    pb.cubic_to(x1 - k, y0, x1, y0 + k, x1, y0 + r);
    pb.line_to(x1, y1 - r);
    pb.cubic_to(x1, y1 - k, x1 - k, y1, x1 - r, y1);
    pb.line_to(x0 + r, y1);
    pb.cubic_to(x0 + k, y1, x0, y1 - k, x0, y1 - r);
    pb.line_to(x0, y0 + r);
    pb.cubic_to(x0, y0 + k, x0 + k, y0, x0 + r, y0);
    pb.close();
    pb.finish()
}

fn build_clip_mask(pixmap: &Pixmap, clip_rect: Rect) -> Option<tiny_skia::Mask> {
    let mut mask = tiny_skia::Mask::new(pixmap.width(), pixmap.height())?;
    let sr = SkiaRect::from_xywh(clip_rect.x, clip_rect.y, clip_rect.w, clip_rect.h)?;
    let path = PathBuilder::from_rect(sr);
    mask.fill_path(&path, FillRule::Winding, false, Transform::identity());
    Some(mask)
}

fn fill_rounded_rect(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    color: Color,
    clip_rect: Option<Rect>,
) {
    let Some(path) = rounded_rect_path(rect, radius) else {
        return;
    };
    let mask = clip_rect.and_then(|c| build_clip_mask(pixmap, c));
    let mut paint = Paint::default();
    paint.set_color(color_to_skia(color));
    paint.anti_alias = true;
    pixmap.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        mask.as_ref(),
    );
}

fn stroke_rounded_rect(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    width: f32,
    color: Color,
    clip_rect: Option<Rect>,
) {
    let inset = width * 0.5;
    let r = Rect::new(
        rect.x + inset,
        rect.y + inset,
        (rect.w - width).max(0.0),
        (rect.h - width).max(0.0),
    );
    let Some(path) = rounded_rect_path(r, (radius - inset).max(0.0)) else {
        return;
    };
    let mask = clip_rect.and_then(|c| build_clip_mask(pixmap, c));
    let mut paint = Paint::default();
    paint.set_color(color_to_skia(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), mask.as_ref());
}

fn draw_soft_shadow(pixmap: &mut Pixmap, rect: Rect, radius: f32, scale: f32) {
    let layers: &[(f32, f32, u8)] = &[
        (11.0, 5.0, 12),
        (7.5, 4.0, 20),
        (4.5, 2.5, 32),
        (2.0, 1.5, 44),
    ];
    for &(spread, dy, alpha) in layers {
        let mut r = rect.inflate(spread * scale);
        r.y += dy * scale;
        let shadow_col = [
            Theme::SHADOW_COLOR[0],
            Theme::SHADOW_COLOR[1],
            Theme::SHADOW_COLOR[2],
            alpha,
        ];
        fill_rounded_rect(pixmap, r, radius + spread * 0.7 * scale, shadow_col, None);
    }
}

fn draw_frosted_glass_card(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    bg: Color,
    sheen: Color,
    border: Color,
    scale: f32,
) {
    fill_rounded_rect(pixmap, rect, radius, bg, None);

    // Subtle top specular glass sheen
    if let Some(path) = rounded_rect_path(rect, radius) {
        if let Some(shader) = LinearGradient::new(
            SkiaPoint::from_xy(rect.x, rect.y),
            SkiaPoint::from_xy(rect.x, rect.y + rect.h * 0.44),
            vec![
                GradientStop::new(0.0, color_to_skia(sheen)),
                GradientStop::new(1.0, SkiaColor::from_rgba8(255, 255, 255, 0)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            let mut paint = Paint::default();
            paint.shader = shader;
            paint.anti_alias = true;
            pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    stroke_rounded_rect(pixmap, rect, radius, (1.0 * scale).max(1.0), border, None);
}

fn draw_checkmark(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Color,
    clip_rect: Option<Rect>,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 4.5 * scale, cy + 0.2 * scale);
    pb.line_to(cx - 1.3 * scale, cy + 3.4 * scale);
    pb.line_to(cx + 4.8 * scale, cy - 3.3 * scale);
    let Some(path) = pb.finish() else {
        return;
    };
    let mask = clip_rect.and_then(|c| build_clip_mask(pixmap, c));
    let mut paint = Paint::default();
    paint.set_color(color_to_skia(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: (1.8 * scale).max(1.5),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), mask.as_ref());
}

fn draw_right_chevron(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    scale: f32,
    color: Color,
    clip_rect: Option<Rect>,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - 2.2 * scale, cy - 4.0 * scale);
    pb.line_to(cx + 2.2 * scale, cy);
    pb.line_to(cx - 2.2 * scale, cy + 4.0 * scale);
    let Some(path) = pb.finish() else {
        return;
    };
    let mask = clip_rect.and_then(|c| build_clip_mask(pixmap, c));
    let mut paint = Paint::default();
    paint.set_color(color_to_skia(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: (1.6 * scale).max(1.4),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), mask.as_ref());
}

#[allow(clippy::too_many_arguments)]
fn draw_text_line(
    theme: &Theme,
    pixmap: &mut Pixmap,
    text: &str,
    x: f32,
    y: f32,
    size_px: f32,
    semibold: bool,
    color: Color,
    clip_rect: Option<Rect>,
) {
    let (_, _, glyphs) = theme.rasterize_line(text, size_px, semibold);
    if glyphs.is_empty() {
        return;
    }

    let pm_w = pixmap.width() as i32;
    let pm_h = pixmap.height() as i32;
    let (clip_min_x, clip_min_y, clip_max_x, clip_max_y) = match clip_rect {
        Some(c) => (
            (c.x.floor() as i32).max(0),
            (c.y.floor() as i32).max(0),
            (c.right().ceil() as i32).min(pm_w),
            (c.bottom().ceil() as i32).min(pm_h),
        ),
        None => (0, 0, pm_w, pm_h),
    };

    if !x.is_finite() || !y.is_finite() {
        return;
    }
    let origin_x = x.round() as i32;
    let origin_y = y.round() as i32;
    let data = pixmap.data_mut();

    let cr = color[0] as u32;
    let cg = color[1] as u32;
    let cb = color[2] as u32;
    let ca = color[3] as u32;

    for g in glyphs {
        let base_x = origin_x.saturating_add(g.x);
        let base_y = origin_y.saturating_add(g.y);
        for gy in 0..g.height {
            let py = base_y.saturating_add(gy as i32);
            if py < clip_min_y || py >= clip_max_y {
                continue;
            }
            let row_off = gy * g.width;
            for gx in 0..g.width {
                let px = base_x.saturating_add(gx as i32);
                if px < clip_min_x || px >= clip_max_x {
                    continue;
                }
                let Some(&cov_u8) = g.bitmap.get(row_off + gx) else {
                    continue;
                };
                let cov = cov_u8 as u32;
                if cov == 0 {
                    continue;
                }
                let eff_a = (ca * cov + 127) / 255;
                if eff_a == 0 {
                    continue;
                }
                let sr = (cr * eff_a + 127) / 255;
                let sg = (cg * eff_a + 127) / 255;
                let sb = (cb * eff_a + 127) / 255;
                let inv_a = 255 - eff_a;

                let idx = ((py as usize) * (pm_w as usize) + (px as usize)) * 4;
                let dr = data[idx] as u32;
                let dg = data[idx + 1] as u32;
                let db = data[idx + 2] as u32;
                let da = data[idx + 3] as u32;

                data[idx] = (sr + (dr * inv_a + 127) / 255).min(255) as u8;
                data[idx + 1] = (sg + (dg * inv_a + 127) / 255).min(255) as u8;
                data[idx + 2] = (sb + (db * inv_a + 127) / 255).min(255) as u8;
                data[idx + 3] = (eff_a + (da * inv_a + 127) / 255).min(255) as u8;
            }
        }
    }
}

// ── Unit Tests ──────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_entries() -> Vec<MenuEntry> {
        vec![
            MenuEntry::checked(1, "Lock Bar", true),
            MenuEntry::submenu(
                "Add from Desktop",
                vec![
                    MenuEntry::action(10, "Screenshot 1.png"),
                    MenuEntry::action(11, "Notes.txt"),
                ],
                true,
            ),
            MenuEntry::separator(),
            MenuEntry::action_enabled(2, "Disabled Item", false),
            MenuEntry::danger(3, "Delete Category", true),
        ]
    }

    #[test]
    fn popup_menu_layout_clamps_inside_monitor_and_flips_near_edges() {
        let theme = Theme::without_fonts();
        let monitor = MonitorInfo::fallback_primary(); // 1920x1032 work area
        let entries = sample_entries();

        // Anchor right at bottom-right corner -> must flip left & up inside work area.
        let layout = PopupMenuLayout::compute_root(&theme, &entries, (1915, 1028), &monitor);
        assert!(layout.card_screen_rect.left >= monitor.work_area.left);
        assert!(layout.card_screen_rect.top >= monitor.work_area.top);
        assert!(layout.card_screen_rect.right <= monitor.work_area.right);
        assert!(layout.card_screen_rect.bottom <= monitor.work_area.bottom);
        assert!(layout.has_check_gutter);

        // Submenu near right edge must auto-flip to the left of the parent card.
        let sub_items = vec![
            MenuEntry::action(100, "Item A"),
            MenuEntry::action(101, "Item B"),
        ];
        let sub_layout = PopupMenuLayout::compute_submenu(
            &theme,
            &sub_items,
            layout.card_screen_rect,
            layout.card_screen_rect.top + 38,
            &monitor,
        );
        assert!(
            sub_layout.card_screen_rect.left < layout.card_screen_rect.left,
            "submenu should flip left when parent is at right monitor edge"
        );
        assert!(sub_layout.card_screen_rect.left >= monitor.work_area.left);
        assert!(sub_layout.card_screen_rect.right <= monitor.work_area.right);
        assert!(sub_layout.card_screen_rect.bottom <= monitor.work_area.bottom);
    }

    #[test]
    fn popup_menu_long_list_enables_scrolling_and_renders_nonempty_surface() {
        let theme = Theme::default_dark();
        let monitor = MonitorInfo {
            name: "\\\\.\\DISPLAY2".into(),
            bounds: ScreenRect::new(-1920, 0, 0, 600),
            work_area: ScreenRect::new(-1920, 0, 0, 560),
            dpi: 96,
            is_primary: false,
        };
        let items: Vec<MenuEntry> = (0..40)
            .map(|i| MenuEntry::action(i, format!("Desktop Item {i}")))
            .collect();

        let layout = PopupMenuLayout::compute_root(&theme, &items, (-100, 100), &monitor);
        assert!(layout.max_scroll > 0.0);
        assert!(layout.card_screen_rect.left >= monitor.work_area.left);
        assert!(layout.card_screen_rect.right <= monitor.work_area.right);
        assert!(layout.card_screen_rect.bottom <= monitor.work_area.bottom);

        let surface = render_popup_menu_surface(&theme, &items, &layout, Some(1), None, 32.0);
        assert!(surface.width > 100 && surface.height > 100);
        assert!(surface.pixels.iter().any(|&b| b > 0));
    }

    #[test]
    fn menu_keyboard_step_skips_separators_and_disabled_items() {
        let entries = sample_entries();
        // Index 0 = checked action, 1 = submenu, 2 = separator, 3 = disabled, 4 = danger action
        assert_eq!(step_enabled_index(&entries, None, 1), Some(0));
        assert_eq!(step_enabled_index(&entries, Some(0), 1), Some(1));
        assert_eq!(step_enabled_index(&entries, Some(1), 1), Some(4)); // skips 2 & 3
        assert_eq!(step_enabled_index(&entries, Some(4), 1), Some(0)); // wraps
        assert_eq!(step_enabled_index(&entries, Some(0), -1), Some(4)); // wraps backward
    }

    #[test]
    fn text_edit_state_machine_editing_selection_and_clipboard() {
        let mut st = TextEditState::new("Hello World");
        // Starts with all text selected
        assert_eq!(st.selected_text(), "Hello World");
        assert_eq!(st.selection_range(), Some((0, 11)));

        // Typing replaces selection cleanly
        st.insert_str("Games");
        assert_eq!(st.text, "Games");
        assert_eq!(st.cursor, 5);
        assert_eq!(st.selection_range(), None);

        // Cursor navigation + Shift selection + Cut/Copy/Paste
        st.move_left(true, false);
        st.move_left(true, false);
        assert_eq!(st.selected_text(), "es");
        let cut = st.cut().expect("cut should return selection");
        assert_eq!(cut, "es");
        assert_eq!(st.text, "Gam");
        st.insert_str(&cut);
        assert_eq!(st.text, "Games");

        // Home, End, Backspace, Delete, Unicode
        st.move_home(false);
        st.insert_str("🔥 ");
        assert_eq!(st.text, "🔥 Games");
        st.move_end(false);
        st.backspace(false);
        assert_eq!(st.text, "🔥 Game");
        st.move_home(false);
        st.delete_forward(false);
        assert_eq!(st.text, " Game");
        assert_eq!(st.confirmed_trimmed(), Some("Game".to_string()));

        // Whitespace-only input does not confirm
        st.select_all();
        st.insert_str("   \n\t  ");
        assert_eq!(st.confirmed_trimmed(), None);
    }

    #[test]
    fn input_dialog_layout_centers_cleanly_on_negative_coord_monitor() {
        let monitor = MonitorInfo {
            name: "\\\\.\\DISPLAY3".into(),
            bounds: ScreenRect::new(-1920, -200, 0, 880),
            work_area: ScreenRect::new(-1920, -200, 0, 840),
            dpi: 120, // 125% DPI
            is_primary: false,
        };
        let layout = compute_input_dialog_layout(&monitor);
        assert!(layout.card_screen_rect.left >= monitor.work_area.left);
        assert!(layout.card_screen_rect.right <= monitor.work_area.right);
        assert!(layout.card_screen_rect.top >= monitor.work_area.top);
        assert!(layout.card_screen_rect.bottom <= monitor.work_area.bottom);
    }

    fn make_headless_level(
        items: Vec<MenuEntry>,
        layout: PopupMenuLayout,
        level: usize,
    ) -> MenuLevel {
        MenuLevel {
            hwnd: 0,
            binding: Box::new(MenuWindowBinding {
                session: std::ptr::null(),
                level,
            }),
            items,
            layout,
            hovered_idx: None,
            open_submenu_idx: None,
            pressed_idx: None,
            scroll_offset: 0.0,
            tracking_mouse: false,
        }
    }

    #[test]
    fn popup_menu_hit_testing_root_and_submenu_with_shadow_padding_and_dpi() {
        let theme = Theme::without_fonts();
        for dpi in [96u32, 144u32] {
            let monitor = MonitorInfo {
                name: "\\\\.\\DISPLAY1".into(),
                bounds: ScreenRect::new(0, 0, 1920, 1080),
                work_area: ScreenRect::new(0, 0, 1920, 1032),
                dpi,
                is_primary: true,
            };
            let scale = monitor.dpi_scale();
            let entries = sample_entries();
            let root_layout = PopupMenuLayout::compute_root(&theme, &entries, (120, 140), &monitor);

            // Point in outer shadow padding (before card_rect) must NOT hit any row.
            assert_eq!(root_layout.hit_test_row(Point::new(4.0, 4.0), 0.0), None);

            // Center of every row in logical window coordinates must hit its exact index.
            for (idx, row) in root_layout.row_rects.iter().enumerate() {
                let pt = Point::new(
                    root_layout.viewport_rect.x + row.w * 0.5,
                    root_layout.viewport_rect.y + row.y + row.h * 0.5,
                );
                assert_eq!(
                    root_layout.hit_test_row(pt, 0.0),
                    Some(idx),
                    "dpi={dpi} root row {idx} should hit"
                );
            }

            // Submenu positioned next to row 1 ("Add from Desktop") at the same DPI.
            let sub_items = vec![
                MenuEntry::checked(1502, "Horizontal", true),
                MenuEntry::checked(1503, "Vertical", false),
            ];
            let sub_top = root_layout.row_screen_top(1, 0.0);
            let sub_layout = PopupMenuLayout::compute_submenu(
                &theme,
                &sub_items,
                root_layout.card_screen_rect,
                sub_top,
                &monitor,
            );

            // Verify submenu hit-testing via client physical pixels -> logical conversion.
            for (idx, row) in sub_layout.row_rects.iter().enumerate() {
                let client_x = ((sub_layout.viewport_rect.x + row.w * 0.5) * scale).round() as i32;
                let client_y =
                    ((sub_layout.viewport_rect.y + row.y + row.h * 0.5) * scale).round() as i32;
                let pt = Point::new(client_x as f32 / scale, client_y as f32 / scale);
                assert_eq!(
                    sub_layout.hit_test_row(pt, 0.0),
                    Some(idx),
                    "dpi={dpi} submenu row {idx} should hit"
                );
            }

            // Verify resolve_card_target routes clicks in submenu's left shadow padding back to root card.
            let mut session = PopupMenuSession::new(&theme, monitor.clone());
            session.levels.push(make_headless_level(entries, root_layout.clone(), 0));
            session.levels.push(make_headless_level(sub_items, sub_layout.clone(), 1));

            // Pick a point inside submenu window's left shadow margin that overlaps root's right side.
            let shadow_client_x = 2i32;
            let shadow_client_y =
                ((sub_layout.viewport_rect.y + sub_layout.row_rects[0].h * 0.5) * scale).round()
                    as i32;
            let sx = sub_layout.win_screen_x + shadow_client_x;
            let sy = sub_layout.win_screen_y + shadow_client_y;
            assert!(
                root_layout.card_screen_rect.contains(sx, sy),
                "expected submenu shadow margin to overlap parent card"
            );
            let resolved = session.resolve_card_target(1, shadow_client_x, shadow_client_y);
            assert_eq!(resolved.map(|(lvl, _)| lvl), Some(0));
        }
    }

    #[test]
    fn popup_menu_clicking_root_and_submenu_items_selects_id_and_terminates() {
        let theme = Theme::without_fonts();
        let monitor = MonitorInfo {
            name: "\\\\.\\DISPLAY1".into(),
            bounds: ScreenRect::new(0, 0, 1920, 1080),
            work_area: ScreenRect::new(0, 0, 1920, 1032),
            dpi: 120, // 125% DPI
            is_primary: true,
        };
        let scale = monitor.dpi_scale();
        let root_items = vec![
            MenuEntry::action(1501, "Unlock to Move Bar"),
            MenuEntry::submenu(
                "Orientation",
                vec![
                    MenuEntry::checked(1502, "Horizontal", false),
                    MenuEntry::checked(1503, "Vertical", true),
                ],
                true,
            ),
            MenuEntry::separator(),
            MenuEntry::action_enabled(1507, "Delete Bar", false),
        ];
        let sub_items = vec![
            MenuEntry::checked(1502, "Horizontal", false),
            MenuEntry::checked(1503, "Vertical", true),
        ];

        let root_layout = PopupMenuLayout::compute_root(&theme, &root_items, (40, 120), &monitor);
        let sub_layout = PopupMenuLayout::compute_submenu(
            &theme,
            &sub_items,
            root_layout.card_screen_rect,
            root_layout.row_screen_top(1, 0.0),
            &monitor,
        );

        let row_center_client = |layout: &PopupMenuLayout, row_idx: usize| -> (i32, i32) {
            let r = layout.row_rects[row_idx];
            (
                ((layout.viewport_rect.x + r.w * 0.5) * scale).round() as i32,
                ((layout.viewport_rect.y + r.y + r.h * 0.5) * scale).round() as i32,
            )
        };

        // 1. Stray WM_LBUTTONUP without prior button-down must NOT fire an item.
        {
            let mut session = PopupMenuSession::new(&theme, monitor.clone());
            session
                .levels
                .push(make_headless_level(root_items.clone(), root_layout.clone(), 0));
            let (cx, cy) = row_center_client(&root_layout, 0);
            let _ = session.handle_mouse_up(0, cx, cy);
            assert!(!session.done);
            assert_eq!(session.result, None);
        }

        // 2. Clicking a disabled item or separator must NOT select or close.
        {
            let mut session = PopupMenuSession::new(&theme, monitor.clone());
            session
                .levels
                .push(make_headless_level(root_items.clone(), root_layout.clone(), 0));
            for row_idx in [2usize, 3usize] {
                let (cx, cy) = row_center_client(&root_layout, row_idx);
                let _ = session.handle_mouse_down(0, cx, cy);
                let _ = session.handle_mouse_up(0, cx, cy);
                assert!(!session.done);
                assert_eq!(session.result, None);
            }
        }

        // 3. Clicking an enabled root item selects its exact ID and terminates immediately.
        {
            let mut session = PopupMenuSession::new(&theme, monitor.clone());
            session
                .levels
                .push(make_headless_level(root_items.clone(), root_layout.clone(), 0));
            let (cx, cy) = row_center_client(&root_layout, 0);
            let _ = session.handle_mouse_down(0, cx, cy);
            let _ = session.handle_mouse_up(0, cx, cy);
            assert!(session.done);
            assert_eq!(session.result, Some(1501));
        }

        // 4. Clicking an enabled submenu item ("Horizontal") selects ID 1502 and terminates immediately.
        {
            let mut session = PopupMenuSession::new(&theme, monitor.clone());
            session
                .levels
                .push(make_headless_level(root_items.clone(), root_layout.clone(), 0));
            session
                .levels
                .push(make_headless_level(sub_items.clone(), sub_layout.clone(), 1));
            let (cx, cy) = row_center_client(&sub_layout, 0);
            let _ = session.handle_mouse_down(1, cx, cy);
            let _ = session.handle_mouse_up(1, cx, cy);
            assert!(session.done);
            assert_eq!(session.result, Some(1502));
        }

        // 5. Clicking outside all menu cards (outer shadow) dismisses cleanly with None.
        {
            let mut session = PopupMenuSession::new(&theme, monitor.clone());
            session
                .levels
                .push(make_headless_level(root_items, root_layout, 0));
            let _ = session.handle_mouse_down(0, 1, 1);
            assert!(session.done);
            assert_eq!(session.result, None);
        }
    }

    #[test]
    fn modal_ui_reentrancy_guard_blocks_duplicate_menus_and_dialogs() {
        let theme = Theme::without_fonts();
        let monitor = MonitorInfo::fallback_primary();
        let entries = sample_entries();

        assert!(!is_modal_active());
        let guard = ModalUiGuard::acquire().expect("first modal guard acquisition should succeed");
        assert!(is_modal_active());
        assert!(ModalUiGuard::acquire().is_none(), "nested guard must be rejected");

        // Re-entrant show_popup_menu and show_input_dialog must immediately return None.
        assert_eq!(show_popup_menu(&theme, (100, 100), &entries, &monitor), None);
        assert_eq!(
            show_input_dialog(&theme, &monitor, "Title", "Prompt", "", "OK"),
            None
        );
        assert!(is_modal_active());

        drop(guard);
        assert!(!is_modal_active());
        assert!(ModalUiGuard::acquire().is_some());
        assert!(!is_modal_active());
    }

    #[test]
    fn popup_and_dialog_refcell_actions_defer_win32_reentrancy_cleanly() {
        let theme = Theme::without_fonts();
        let monitor = MonitorInfo::fallback_primary();
        let items = sample_entries();
        let root_layout = PopupMenuLayout::compute_root(&theme, &items, (100, 100), &monitor);
        let scale = monitor.dpi_scale();

        let session_cell = RefCell::new(PopupMenuSession::new(&theme, monitor.clone()));
        session_cell
            .borrow_mut()
            .levels
            .push(make_headless_level(items, root_layout.clone(), 0));

        // Hovering submenu row returns PopupAction::OpenSubmenu instead of mutating Win32 windows
        // while RefCell is borrowed (preventing aliased &mut UB on synchronous Win32 re-entrancy).
        let sub_row = root_layout.row_rects[1];
        let cx = ((root_layout.viewport_rect.x + sub_row.w * 0.5) * scale).round() as i32;
        let cy = ((root_layout.viewport_rect.y + sub_row.y + sub_row.h * 0.5) * scale).round() as i32;
        let action = session_cell.borrow_mut().handle_mouse_move(0, cx, cy);
        assert!(matches!(
            action,
            PopupAction::OpenSubmenu {
                parent_level: 0,
                row_idx: 1,
                select_first: false
            }
        ));

        // Clicking an enabled action returns PopupAction::HideAndWake after dropping the borrow.
        let act_row = root_layout.row_rects[0];
        let ax = ((root_layout.viewport_rect.x + act_row.w * 0.5) * scale).round() as i32;
        let ay = ((root_layout.viewport_rect.y + act_row.y + act_row.h * 0.5) * scale).round() as i32;
        let _ = session_cell.borrow_mut().handle_mouse_down(0, ax, ay);
        let up_action = session_cell.borrow_mut().handle_mouse_up(0, ax, ay);
        assert!(matches!(up_action, PopupAction::HideAndWake { .. }));
        assert!(session_cell.borrow().done);
        assert_eq!(session_cell.borrow().result, Some(1));

        // InputDialogSession inside RefCell likewise returns DialogAction::HideAndWake cleanly.
        let dlg_cell = RefCell::new(InputDialogSession {
            theme: &theme,
            monitor: monitor.clone(),
            layout: compute_input_dialog_layout(&monitor),
            title: "New Category".into(),
            prompt: "Name:".into(),
            confirm_label: "Create".into(),
            edit: TextEditState::new("Utilities"),
            text_scroll_x: 0.0,
            caret_visible: true,
            selecting_with_mouse: true,
            hovered_btn: DialogButton::None,
            pressed_btn: DialogButton::None,
            pending_high_surrogate: None,
            hwnd: 0,
            ready_for_deactivate: false,
            ever_foreground: false,
            prev_mouse_buttons_down: 0,
            prev_escape_down: false,
            done: false,
            result: None,
        });
        let dlg_action = dlg_cell.borrow_mut().try_confirm();
        assert!(matches!(
            dlg_action,
            DialogAction::HideAndWake {
                hwnd: 0,
                release_capture: true
            }
        ));
        assert!(dlg_cell.borrow().done);
        assert_eq!(dlg_cell.borrow().result.as_deref(), Some("Utilities"));
    }

    #[test]
    fn popup_session_dismiss_requested_survives_reentrant_refcell_borrow() {
        let theme = Theme::without_fonts();
        let monitor = MonitorInfo::fallback_primary();
        let items = sample_entries();
        let root_layout = PopupMenuLayout::compute_root(&theme, &items, (100, 100), &monitor);

        // 1. WM_ACTIVATE(WA_INACTIVE) during an active RefCell borrow_mut() (e.g. inside present())
        //    must NEVER panic or drop dismissal once ready_for_deactivate is true.
        let session_box = PopupSessionBox::new(&theme, monitor.clone());
        let session_ptr: *const PopupSessionBox<'_> = &session_box;
        session_box
            .session
            .borrow_mut()
            .levels
            .push(make_headless_level(items.clone(), root_layout.clone(), 0));

        {
            let _active_borrow = session_box.session.borrow_mut();

            // Before ready_for_deactivate is true, WA_INACTIVE must not prematurely dismiss.
            session_box.note_reentrant_message(
                WM_ACTIVATE,
                WPARAM(WA_INACTIVE as usize),
                LPARAM(0),
                HWND(std::ptr::null_mut()),
            );
            assert!(!session_box.dismiss_requested.load(Ordering::Acquire));

            // Once ready, WA_INACTIVE sets dismiss_requested atomically even while RefCell is borrowed!
            session_box
                .ready_for_deactivate
                .store(true, Ordering::Release);
            session_box.note_reentrant_message(
                WM_ACTIVATE,
                WPARAM(WA_INACTIVE as usize),
                LPARAM(0),
                HWND(std::ptr::null_mut()),
            );
            assert!(session_box.dismiss_requested.load(Ordering::Acquire));
            // Modal loop check while still borrowed does not panic and reports done=true.
            assert!(apply_pending_popup_dismiss(&session_box, session_ptr));
        }

        // Once the borrow ends, modal loop applies the pending dismissal cleanly.
        assert!(apply_pending_popup_dismiss(&session_box, session_ptr));
        assert!(session_box.session.borrow().done);
        assert_eq!(session_box.session.borrow().result, None);

        // 2. WM_CANCELMODE and WM_CLOSE always request dismissal even while borrowed & not ready.
        for msg in [WM_CANCELMODE, WM_CLOSE] {
            let sb = PopupSessionBox::new(&theme, monitor.clone());
            let ptr: *const PopupSessionBox<'_> = &sb;
            sb.session
                .borrow_mut()
                .levels
                .push(make_headless_level(items.clone(), root_layout.clone(), 0));
            {
                let _active_borrow = sb.session.borrow_mut();
                sb.note_reentrant_message(msg, WPARAM(0), LPARAM(0), HWND(std::ptr::null_mut()));
                assert!(sb.dismiss_requested.load(Ordering::Acquire));
            }
            assert!(apply_pending_popup_dismiss(&sb, ptr));
            assert!(sb.session.borrow().done);
            assert_eq!(sb.session.borrow().result, None);
        }
    }

    #[test]
    fn dialog_session_dismiss_requested_survives_reentrant_refcell_borrow() {
        let theme = Theme::without_fonts();
        let monitor = MonitorInfo::fallback_primary();

        let make_box = || {
            DialogSessionBox::new(InputDialogSession {
                theme: &theme,
                monitor: monitor.clone(),
                layout: compute_input_dialog_layout(&monitor),
                title: "Rename".into(),
                prompt: "Enter name:".into(),
                confirm_label: "Save".into(),
                edit: TextEditState::new("Work"),
                text_scroll_x: 0.0,
                caret_visible: true,
                selecting_with_mouse: false,
                hovered_btn: DialogButton::None,
                pressed_btn: DialogButton::None,
                pending_high_surrogate: None,
                hwnd: 0,
                ready_for_deactivate: false,
                ever_foreground: false,
                prev_mouse_buttons_down: 0,
                prev_escape_down: false,
                done: false,
                result: None,
            })
        };

        // 1. WM_ACTIVATE(WA_INACTIVE) while RefCell is borrowed must set dismiss_requested without panic.
        let state_box = make_box();
        {
            let _active_borrow = state_box.session.borrow_mut();

            // Ignored before ready_for_deactivate.
            state_box.note_reentrant_message(
                WM_ACTIVATE,
                WPARAM(WA_INACTIVE as usize),
                LPARAM(0),
                HWND(std::ptr::null_mut()),
            );
            assert!(!state_box.dismiss_requested.load(Ordering::Acquire));

            // Honored after ready_for_deactivate even while RefCell is mutably borrowed.
            state_box
                .ready_for_deactivate
                .store(true, Ordering::Release);
            state_box.note_reentrant_message(
                WM_ACTIVATE,
                WPARAM(WA_INACTIVE as usize),
                LPARAM(0),
                HWND(std::ptr::null_mut()),
            );
            assert!(state_box.dismiss_requested.load(Ordering::Acquire));
            assert!(apply_pending_dialog_dismiss(&state_box));
        }

        assert!(apply_pending_dialog_dismiss(&state_box));
        assert!(state_box.session.borrow().done);
        assert_eq!(state_box.session.borrow().result, None);

        // 2. WM_CANCELMODE and WM_CLOSE always request dismissal even while borrowed.
        for msg in [WM_CANCELMODE, WM_CLOSE] {
            let sb = make_box();
            {
                let _active_borrow = sb.session.borrow_mut();
                sb.note_reentrant_message(msg, WPARAM(0), LPARAM(0), HWND(std::ptr::null_mut()));
                assert!(sb.dismiss_requested.load(Ordering::Acquire));
            }
            assert!(apply_pending_dialog_dismiss(&sb));
            assert!(sb.session.borrow().done);
            assert_eq!(sb.session.borrow().result, None);
        }
    }
}
