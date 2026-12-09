//! System tray icon (`Shell_NotifyIconW`) with programmatic rounded-grid `HICON` and
//! 100% uniform dark-glass context menu via `menu::show_popup_menu`.
//!
//! Owned by Builder 4 (`win-host-v3`).

use std::ffi::c_void;

use windows::Win32::Foundation::{HWND, TRUE};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{CreateIconIndirect, DestroyIcon, HICON, ICONINFO};

use crate::desktop_icons;
use crate::menu;
use crate::theme::Theme;
use crate::types::{AppError, AppResult, MenuEntry, MonitorInfo};
use crate::window::{self, to_wide};

const TRAY_UID: u32 = 1;

const CMD_NEW_CATEGORY: u32 = 1009;
const CMD_TOGGLE_HIDE_ICONS: u32 = 1010;
const CMD_TOGGLE_EDIT_MODE: u32 = 1011;
const CMD_RELOAD_CONFIG: u32 = 1012;
const CMD_OPEN_CONFIG: u32 = 1013;
const CMD_OPEN_CONFIG_FOLDER: u32 = 1014;
const CMD_TOGGLE_AUTOSTART: u32 = 1015;
const CMD_EXIT: u32 = 1099;
const CMD_ADD_BAR_MON_BASE: u32 = 1200;

/// User command selected from the dark-glass system tray context menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayCommand {
    /// Adds a new dock bar anchored to the specified monitor device name (e.g. `\\.\DISPLAY2`).
    AddBarOnMonitor(String),
    NewCategory,
    ToggleHideCategorizedIcons,
    ToggleEditMode,
    ReloadConfig,
    OpenConfig,
    OpenConfigFolder,
    ToggleAutostart,
    Exit,
}

/// Builds the declarative dark-glass tray menu entries (pure & unit-testable).
pub fn build_tray_menu_entries(
    monitors: &[MonitorInfo],
    hide_categorized_icons: bool,
    edit_mode: bool,
    autostart: bool,
) -> Vec<MenuEntry> {
    let monitor_items: Vec<MenuEntry> = monitors
        .iter()
        .enumerate()
        .map(|(idx, mon)| {
            let role = if mon.is_primary { "Primary · " } else { "" };
            let label = format!(
                "{} ({}{}×{} @ {},{})",
                mon.short_name(),
                role,
                mon.bounds.width(),
                mon.bounds.height(),
                mon.bounds.left,
                mon.bounds.top
            );
            MenuEntry::action(CMD_ADD_BAR_MON_BASE + idx as u32, label)
        })
        .collect();

    vec![
        MenuEntry::submenu(
            "Add Bar on Monitor",
            monitor_items,
            !monitors.is_empty(),
        ),
        MenuEntry::action(CMD_NEW_CATEGORY, "New Category..."),
        MenuEntry::separator(),
        MenuEntry::checked(
            CMD_TOGGLE_HIDE_ICONS,
            "Hide Categorized Icons",
            hide_categorized_icons,
        ),
        MenuEntry::checked(CMD_TOGGLE_EDIT_MODE, "Sort / Edit Mode", edit_mode),
        MenuEntry::separator(),
        MenuEntry::action(CMD_RELOAD_CONFIG, "Reload Config"),
        MenuEntry::action(CMD_OPEN_CONFIG, "Open Config File"),
        MenuEntry::action(CMD_OPEN_CONFIG_FOLDER, "Open Config Folder"),
        MenuEntry::checked(CMD_TOGGLE_AUTOSTART, "Start with Windows", autostart),
        MenuEntry::separator(),
        MenuEntry::danger(CMD_EXIT, "Exit", true),
    ]
}

/// Decodes a chosen `MenuEntry` action ID into a strongly typed `TrayCommand`.
pub fn decode_tray_command(cmd_id: u32, monitors: &[MonitorInfo]) -> Option<TrayCommand> {
    if cmd_id >= CMD_ADD_BAR_MON_BASE {
        let idx = (cmd_id - CMD_ADD_BAR_MON_BASE) as usize;
        return monitors
            .get(idx)
            .map(|m| TrayCommand::AddBarOnMonitor(m.name.clone()));
    }
    match cmd_id {
        CMD_NEW_CATEGORY => Some(TrayCommand::NewCategory),
        CMD_TOGGLE_HIDE_ICONS => Some(TrayCommand::ToggleHideCategorizedIcons),
        CMD_TOGGLE_EDIT_MODE => Some(TrayCommand::ToggleEditMode),
        CMD_RELOAD_CONFIG => Some(TrayCommand::ReloadConfig),
        CMD_OPEN_CONFIG => Some(TrayCommand::OpenConfig),
        CMD_OPEN_CONFIG_FOLDER => Some(TrayCommand::OpenConfigFolder),
        CMD_TOGGLE_AUTOSTART => Some(TrayCommand::ToggleAutostart),
        CMD_EXIT => Some(TrayCommand::Exit),
        _ => None,
    }
}

/// Manages the Windows notification-area tray icon and its dark-glass context menu.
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

        let tip = to_wide("TileDock");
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

    /// Displays the custom dark-glass tray popup menu at the current cursor position
    /// and returns the chosen command.
    pub fn show_context_menu(
        &self,
        theme: &Theme,
        monitors: &[MonitorInfo],
        hide_categorized_icons: bool,
        edit_mode: bool,
        autostart: bool,
    ) -> Option<TrayCommand> {
        let cursor_pos = window::get_cursor_screen_pos().unwrap_or((16, 16));
        let target_monitor = desktop_icons::monitor_for_point(monitors, cursor_pos.0, cursor_pos.1);
        let entries = build_tray_menu_entries(
            monitors,
            hide_categorized_icons,
            edit_mode,
            autostart,
        );
        let cmd_id = menu::show_popup_menu(theme, cursor_pos, &entries, &target_monitor)?;
        decode_tray_command(cmd_id, monitors)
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
            Ok(bmp) => {
                if !bmp.is_invalid() {
                    let _ = DeleteObject(bmp);
                }
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return Err(AppError::Win32(
                    "CreateDIBSection returned null bits for tray icon".into(),
                ));
            }
            Err(e) => {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
                return Err(AppError::Win32(format!(
                    "CreateDIBSection failed for tray icon: {e}"
                )));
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
    use crate::types::ScreenRect;

    #[test]
    fn programmatic_tray_icon_has_non_empty_pixels() {
        let pixels = render_folder_grid_icon_bgra(32);
        assert_eq!(pixels.len(), 32 * 32 * 4);
        let opaque_pixels = pixels.chunks_exact(4).filter(|p| p[3] > 200).count();
        assert!(opaque_pixels > 400);
        // Corner (0, 0) should remain transparent due to rounded squircle corners.
        assert_eq!(pixels[3], 0);
    }

    #[test]
    fn tray_menu_lists_all_monitors_and_decodes_commands() {
        let monitors = vec![
            MonitorInfo {
                name: "\\\\.\\DISPLAY1".into(),
                bounds: ScreenRect::new(0, 0, 1920, 1080),
                work_area: ScreenRect::new(0, 0, 1920, 1032),
                dpi: 96,
                is_primary: true,
            },
            MonitorInfo {
                name: "\\\\.\\DISPLAY2".into(),
                bounds: ScreenRect::new(1920, 0, 3840, 1080),
                work_area: ScreenRect::new(1920, 0, 3840, 1080),
                dpi: 96,
                is_primary: false,
            },
        ];

        let entries = build_tray_menu_entries(&monitors, true, false, true);
        let MenuEntry::Submenu { label, items, enabled } = &entries[0] else {
            panic!("first tray entry should be Add Bar on Monitor submenu");
        };
        assert_eq!(label, "Add Bar on Monitor");
        assert!(*enabled);
        assert_eq!(items.len(), 2);

        assert_eq!(
            decode_tray_command(CMD_ADD_BAR_MON_BASE + 1, &monitors),
            Some(TrayCommand::AddBarOnMonitor("\\\\.\\DISPLAY2".into()))
        );
        assert_eq!(
            decode_tray_command(CMD_TOGGLE_HIDE_ICONS, &monitors),
            Some(TrayCommand::ToggleHideCategorizedIcons)
        );
        assert_eq!(
            decode_tray_command(CMD_EXIT, &monitors),
            Some(TrayCommand::Exit)
        );
    }
}
