//! System tray icon (`Shell_NotifyIconW`) with programmatic rounded-grid `HICON` and context menu.
//!
//! Owned by Builder 3 (`win-host`).

use std::ffi::c_void;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, TRUE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, DestroyIcon, DestroyMenu, GetCursorPos,
    PostMessageW, SetForegroundWindow, TrackPopupMenuEx, HICON, HMENU, ICONINFO, MF_CHECKED,
    MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    WM_NULL,
};

use crate::types::{AppConfig, AppError, AppResult, DockEdge};
use crate::window::to_wide;

const TRAY_UID: u32 = 1;

const CMD_EDGE_TOP: u32 = 1001;
const CMD_EDGE_BOTTOM: u32 = 1002;
const CMD_EDGE_LEFT: u32 = 1003;
const CMD_EDGE_RIGHT: u32 = 1004;
const CMD_NEW_CATEGORY: u32 = 1009;
const CMD_TOGGLE_MAIN_ICONS: u32 = 1010;
const CMD_TOGGLE_EDIT_MODE: u32 = 1011;
const CMD_RELOAD_CONFIG: u32 = 1012;
const CMD_OPEN_CONFIG: u32 = 1013;
const CMD_OPEN_CONFIG_FOLDER: u32 = 1014;
const CMD_TOGGLE_AUTOSTART: u32 = 1015;
const CMD_EXIT: u32 = 1099;

/// User command selected from the system tray context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    SetDockEdge(DockEdge),
    NewCategory,
    ToggleMainIcons,
    ToggleEditMode,
    ReloadConfig,
    OpenConfig,
    OpenConfigFolder,
    ToggleAutostart,
    Exit,
}

/// Manages the Windows notification-area tray icon and its context menu.
pub struct TrayIcon {
    owner_hwnd: isize,
    callback_msg: u32,
    hicon: isize,
    added: bool,
}

impl TrayIcon {
    /// Registers the tray icon on `owner_hwnd` using `callback_msg`.
    pub fn create(owner_hwnd: isize, callback_msg: u32) -> AppResult<Self> {
        let hicon = create_folder_grid_hicon()?;
        let mut tray = Self {
            owner_hwnd,
            callback_msg,
            hicon: hicon.0 as isize,
            added: false,
        };
        tray.add_to_shell()?;
        Ok(tray)
    }

    /// Re-registers the tray icon after Explorer restarts (`TaskbarCreated`).
    pub fn re_add(&mut self) -> AppResult<()> {
        self.added = false;
        self.add_to_shell()
    }

    fn build_nid(&self) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: HWND(self.owner_hwnd as *mut c_void),
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: self.callback_msg,
            hIcon: HICON(self.hicon as *mut c_void),
            ..Default::default()
        };

        let tip = to_wide("Desktop Folders");
        let len = tip.len().min(nid.szTip.len());
        nid.szTip[..len].copy_from_slice(&tip[..len]);
        nid
    }

    fn add_to_shell(&mut self) -> AppResult<()> {
        let nid = self.build_nid();
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        if !ok {
            return Err(AppError::Win32("Shell_NotifyIconW(NIM_ADD) failed".into()));
        }
        self.added = true;
        Ok(())
    }

    /// Displays the system tray popup menu at the current cursor position and returns the chosen command.
    pub fn show_context_menu(
        &self,
        owner_hwnd: isize,
        config: &AppConfig,
        icons_stashed: bool,
        edit_mode: bool,
        autostart: bool,
    ) -> Option<TrayCommand> {
        unsafe {
            let hmenu = CreatePopupMenu().ok()?;
            let dock_sub = CreatePopupMenu().ok()?;

            let edge_flags = |edge: DockEdge| {
                MF_STRING
                    | if config.dock_edge == edge {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    }
            };

            append_menu_str(dock_sub, edge_flags(DockEdge::Top), CMD_EDGE_TOP as usize, "Top");
            append_menu_str(
                dock_sub,
                edge_flags(DockEdge::Bottom),
                CMD_EDGE_BOTTOM as usize,
                "Bottom",
            );
            append_menu_str(
                dock_sub,
                edge_flags(DockEdge::Left),
                CMD_EDGE_LEFT as usize,
                "Left",
            );
            append_menu_str(
                dock_sub,
                edge_flags(DockEdge::Right),
                CMD_EDGE_RIGHT as usize,
                "Right",
            );

            append_menu_str(hmenu, MF_POPUP, dock_sub.0 as usize, "Dock Position");
            append_menu_str(
                hmenu,
                MF_STRING,
                CMD_NEW_CATEGORY as usize,
                "New Category...",
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

            let icons_label = if icons_stashed {
                "Restore Main-Monitor Icons"
            } else {
                "Hide Main-Monitor Icons"
            };
            append_menu_str(
                hmenu,
                MF_STRING | if icons_stashed { MF_CHECKED } else { MF_UNCHECKED },
                CMD_TOGGLE_MAIN_ICONS as usize,
                icons_label,
            );
            append_menu_str(
                hmenu,
                MF_STRING | if edit_mode { MF_CHECKED } else { MF_UNCHECKED },
                CMD_TOGGLE_EDIT_MODE as usize,
                "Sort / Edit Mode",
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

            append_menu_str(hmenu, MF_STRING, CMD_RELOAD_CONFIG as usize, "Reload Config");
            append_menu_str(
                hmenu,
                MF_STRING,
                CMD_OPEN_CONFIG as usize,
                "Open Config File",
            );
            append_menu_str(
                hmenu,
                MF_STRING,
                CMD_OPEN_CONFIG_FOLDER as usize,
                "Open Config Folder",
            );
            append_menu_str(
                hmenu,
                MF_STRING | if autostart { MF_CHECKED } else { MF_UNCHECKED },
                CMD_TOGGLE_AUTOSTART as usize,
                "Start with Windows",
            );
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            append_menu_str(hmenu, MF_STRING, CMD_EXIT as usize, "Exit");

            let hwnd = HWND(owner_hwnd as *mut c_void);
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            // Standard Win32 tray menu sequence so clicking outside dismisses the menu cleanly.
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenuEx(
                hmenu,
                (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0,
                pt.x,
                pt.y,
                hwnd,
                None,
            );
            let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(hmenu);

            match cmd.0 as u32 {
                CMD_EDGE_TOP => Some(TrayCommand::SetDockEdge(DockEdge::Top)),
                CMD_EDGE_BOTTOM => Some(TrayCommand::SetDockEdge(DockEdge::Bottom)),
                CMD_EDGE_LEFT => Some(TrayCommand::SetDockEdge(DockEdge::Left)),
                CMD_EDGE_RIGHT => Some(TrayCommand::SetDockEdge(DockEdge::Right)),
                CMD_NEW_CATEGORY => Some(TrayCommand::NewCategory),
                CMD_TOGGLE_MAIN_ICONS => Some(TrayCommand::ToggleMainIcons),
                CMD_TOGGLE_EDIT_MODE => Some(TrayCommand::ToggleEditMode),
                CMD_RELOAD_CONFIG => Some(TrayCommand::ReloadConfig),
                CMD_OPEN_CONFIG => Some(TrayCommand::OpenConfig),
                CMD_OPEN_CONFIG_FOLDER => Some(TrayCommand::OpenConfigFolder),
                CMD_TOGGLE_AUTOSTART => Some(TrayCommand::ToggleAutostart),
                CMD_EXIT => Some(TrayCommand::Exit),
                _ => None,
            }
        }
    }

    /// Removes the tray icon and frees the programmatic `HICON` cleanly on shutdown.
    pub fn destroy(&mut self) {
        if self.added {
            let nid = self.build_nid();
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            }
            self.added = false;
        }
        if self.hicon != 0 {
            unsafe {
                let _ = DestroyIcon(HICON(self.hicon as *mut c_void));
            }
            self.hicon = 0;
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        self.destroy();
    }
}

unsafe fn append_menu_str(
    menu: HMENU,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
    id: usize,
    label: &str,
) {
    let wide = to_wide(label);
    let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
}

/// Renders a crisp 32×32 Android-style 2×2 folder-grid icon into a Win32 `HICON`.
fn create_folder_grid_hicon() -> AppResult<HICON> {
    const SIZE: i32 = 32;
    let pixels = render_folder_grid_icon_bgra(SIZE as u32);

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err(AppError::Win32("GetDC failed for tray icon".into()));
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return Err(AppError::Win32(
                "CreateCompatibleDC failed for tray icon".into(),
            ));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: SIZE,
                biHeight: -SIZE,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let hbm_color = match CreateDIBSection(
            mem_dc,
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        ) {
            Ok(bmp) if !bmp.is_invalid() && !bits_ptr.is_null() => bmp,
            _ => {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return Err(AppError::Win32("CreateDIBSection failed for tray icon".into()));
            }
        };

        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits_ptr.cast::<u8>(), pixels.len());

        // 32×32 monochrome 1bpp mask (4 bytes/row * 32 rows = 128 zeroed bytes).
        let mask_bits = [0u8; 128];
        let hbm_mask = CreateBitmap(SIZE, SIZE, 1, 1, Some(mask_bits.as_ptr().cast()));
        if hbm_mask.is_invalid() {
            let _ = DeleteObject(hbm_color);
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return Err(AppError::Win32("CreateBitmap(mask) failed for tray icon".into()));
        }

        let icon_info = ICONINFO {
            fIcon: TRUE,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: hbm_mask,
            hbmColor: hbm_color,
        };

        let icon_res = CreateIconIndirect(&icon_info);

        let _ = DeleteObject(hbm_mask);
        let _ = DeleteObject(hbm_color);
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);

        icon_res.map_err(|e| AppError::Win32(format!("CreateIconIndirect failed: {e}")))
    }
}

/// Signed distance to a rounded rectangle centered at `(cx, cy)` with half-extents `(hx, hy)` and corner radius `r`.
fn sd_rounded_box(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hx - r);
    let qy = (py - cy).abs() - (hy - r);
    let outside = (qx.max(0.0).hypot(qy.max(0.0))) - r;
    let inside = qx.max(qy).min(0.0);
    outside + inside
}

fn alpha_blend_bgra(dst: &mut [u8; 4], src_rgba: [u8; 4], coverage: f32) {
    let a = ((src_rgba[3] as f32 / 255.0) * coverage).clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let da = dst[3] as f32 / 255.0;
    let out_a = a + da * (1.0 - a);
    if out_a <= 0.0 {
        *dst = [0, 0, 0, 0];
        return;
    }
    let blend = |sc: u8, dc: u8| -> u8 {
        let s = sc as f32 / 255.0;
        let d = dc as f32 / 255.0;
        let v = (s * a + d * da * (1.0 - a)) / out_a;
        (v * 255.0).round().clamp(0.0, 255.0) as u8
    };
    dst[0] = blend(src_rgba[2], dst[0]);
    dst[1] = blend(src_rgba[1], dst[1]);
    dst[2] = blend(src_rgba[0], dst[2]);
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Generates a crisp anti-aliased 32×32 BGRA folder-grid bitmap (straight alpha for `CreateIconIndirect`).
fn render_folder_grid_icon_bgra(size: u32) -> Vec<u8> {
    let s = size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];

    let cells: [(f32, f32, [u8; 4]); 4] = [
        (s * 0.34, s * 0.34, [110, 178, 255, 255]), // top-left sky blue
        (s * 0.66, s * 0.34, [146, 224, 178, 255]), // top-right mint
        (s * 0.34, s * 0.66, [255, 198, 118, 255]), // bottom-left amber
        (s * 0.66, s * 0.66, [196, 152, 255, 255]), // bottom-right violet
    ];

    for y in 0..size {
        for x in 0..size {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let mut pixel = [0u8; 4];

            // Outer rounded dark-glass squircle
            let d_outer = sd_rounded_box(px, py, s * 0.5, s * 0.5, s * 0.45, s * 0.45, s * 0.22);
            let outer_cov = (0.5 - d_outer).clamp(0.0, 1.0);
            if outer_cov > 0.0 {
                alpha_blend_bgra(&mut pixel, [28, 32, 44, 248], outer_cov);
                // Crisp 1.2px specular rim
                let rim_cov = (1.1 - (d_outer + 0.7).abs()).clamp(0.0, 1.0) * outer_cov;
                if rim_cov > 0.0 {
                    alpha_blend_bgra(&mut pixel, [255, 255, 255, 95], rim_cov);
                }
            }

            // 4 rounded mini-tiles (2x2 folder preview)
            for &(cx, cy, color) in &cells {
                let d_cell = sd_rounded_box(px, py, cx, cy, s * 0.125, s * 0.125, s * 0.05);
                let cov = (0.5 - d_cell).clamp(0.0, 1.0);
                if cov > 0.0 {
                    alpha_blend_bgra(&mut pixel, color, cov);
                }
            }

            let idx = ((y * size + x) * 4) as usize;
            out[idx..idx + 4].copy_from_slice(&pixel);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programmatic_tray_icon_has_non_empty_pixels() {
        let pixels = render_folder_grid_icon_bgra(32);
        assert_eq!(pixels.len(), 32 * 32 * 4);
        let opaque_pixels = pixels.chunks_exact(4).filter(|p| p[3] > 200).count();
        assert!(opaque_pixels > 400);
        // Corner (0, 0) should remain transparent due to rounded squircle corners.
        assert_eq!(pixels[3], 0);
    }
}
