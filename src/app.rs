//! Top-level TileDock v3 application controller: multi-bar Win32 message loop, instant hover/click,
//! grid-snapped drag-to-lock across monitors, zero-spillover dock scrolling, in-app expanding
//! File Explorer with mouse Back/Forward (`WM_XBUTTONDOWN`), hover-enlarge & muted hover-play
//! video with click-to-unmute, built-in dark-glass Media Viewer, 100% uniform dark-glass menus
//! & dialogs, per-icon categorized desktop masking, and `--snapshot` / `--snapshot-demo`.
//!
//! Owned by Builder 4 (`win-host-v3`).

use std::backtrace::Backtrace;
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use image::ImageReader;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Diagnostics::Debug::{
    SetUnhandledExceptionFilter, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_M, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetWindowLongPtrW, GWLP_USERDATA, MA_NOACTIVATE, PBT_APMRESUMEAUTOMATIC,
    PBT_APMRESUMESUSPEND, WA_INACTIVE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CLOSE, WM_CONTEXTMENU,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DROPFILES, WM_ENDSESSION, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SYSKEYDOWN,
    WM_TIMER, WM_WTSSESSION_CHANGE, WM_XBUTTONDOWN,
};

use crate::catalog;
use crate::config;
use crate::desktop_icons::{self, DesktopIconManager};
use crate::icons::IconCache;
use crate::launcher;
use crate::layout::{self, DockLayout, PanelLayout, PreviewLayout};
use crate::media::{MediaEngine, MEDIA_SLOT_PREVIEW, MEDIA_SLOT_VIEWER};
use crate::menu;
use crate::render::Renderer;
use crate::theme::Theme;
use crate::tray::{TrayCommand, TrayIcon};
use crate::types::{
    is_gif_path, AppConfig, AppError, AppResult, BarDragState, BarOrientation, DockBarConfig,
    DockEdge, DockHit, DragItem, ExplorerEntry, ExplorerState, HoverPreviewState, ItemKind,
    MediaFrame, MediaItemRef, MediaViewerOrigin, MediaViewerState, MenuEntry, MonitorInfo,
    PanelHit, PanelMode, Point, Rect, RgbaImage, TileItem, UiState,
};
use crate::window::{
    self, LayeredWindow, DOCK_CLASS_NAME, HOST_CLASS_NAME, PANEL_CLASS_NAME, PREVIEW_CLASS_NAME,
    WM_APP_ICON_READY, WM_APP_MEDIA_FRAME, WM_APP_TRAY_ICON, XBUTTON1_ID, XBUTTON2_ID,
};

/// Delay before opening a flyout panel on initial dock tile hover (0ms = instant on `WM_MOUSEMOVE`).
pub const HOVER_OPEN_DELAY_MS: u64 = 0;
/// Delay when gliding across adjacent dock tiles while hover-peek is already open (0ms = instant).
pub const HOVER_SWITCH_DELAY_MS: u64 = 0;
/// Compatibility alias for `HOVER_SWITCH_DELAY_MS`.
pub const HOVER_SWITCH_DEBOUNCE_MS: u64 = HOVER_SWITCH_DELAY_MS;
/// Grace period before closing hover-peek after pointer leaves `tile ∪ hover_bridge ∪ panel ∪ preview`.
pub const LEAVE_GRACE_MS: u64 = 160;
/// Compatibility alias for `LEAVE_GRACE_MS`.
pub const HOVER_LEAVE_GRACE_MS: u64 = LEAVE_GRACE_MS;
/// Polling timer cadence (active ONLY while panel is open in hover-peek).
pub const POLL_TIMER_INTERVAL_MS: u32 = 40;
/// Gentle background desktop icon mask sync interval (~2s, cheap read-only probe with 0 injection).
pub const ICON_MASK_POLL_INTERVAL_MS: u32 = 2000;
/// Debounce window for `WM_DISPLAYCHANGE`, sleep/wake, lock/unlock, and wallpaper changes.
pub const DISPLAY_DEBOUNCE_MS: u32 = 250;
/// Self-healing watchdog cadence checking desktop anchoring, bar visibility, monitors, and tray icon.
pub const HEALTH_CHECK_INTERVAL_MS: u32 = 3000;
/// Lightweight preview visibility watchdog interval (active only while hover preview is visible).
pub const PREVIEW_WATCHDOG_INTERVAL_MS: u32 = 120;
/// Pointer movement distance in physical pixels before a press transitions into an internal drag.
pub const DRAG_THRESHOLD_PX: f32 = 6.0;
/// Maximum logical pixel size for the hover-enlarge / hover-play preview card.
pub const HOVER_PREVIEW_MAX_PX: u32 = 380;

/// Win32 `MK_LBUTTON` bitmask in `WM_MOUSEMOVE` `wParam`.
pub const MK_LBUTTON_MASK: usize = 0x0001;
/// Win32 `CREATE_NO_WINDOW` process creation flag for spawning `--worker` silently.
const CREATE_NO_WINDOW_FLAG: u32 = 0x0800_0000;

/// Win32 `WM_WTSSESSION_CHANGE` event codes requiring desktop re-anchoring / icon mask check.
const WTS_CONSOLE_CONNECT_CODE: usize = 0x1;
const WTS_REMOTE_CONNECT_CODE: usize = 0x3;
const WTS_SESSION_UNLOCK_CODE: usize = 0x8;

/// Win32 `WM_SETTINGCHANGE` `SPI_*` codes that can alter desktop wallpaper / work area.
const SPI_SETDESKWALLPAPER_CODE: usize = 0x0014;
const SPI_SETWORKAREA_CODE: usize = 0x002F;

/// Single-instance named Win32 mutex for the Guardian supervisor process.
pub const GUARDIAN_MUTEX_NAME: &str = "Local\\TileDock_Guardian";
/// Single-instance named Win32 mutex for the interactive Worker process.
pub const WORKER_MUTEX_NAME: &str = "Local\\TileDock_Worker";

/// Guardian crash-loop guard: stop restarting after 5 crashes inside a 60-second sliding window.
pub const GUARDIAN_MAX_CRASHES_IN_WINDOW: usize = 5;
pub const GUARDIAN_WINDOW_SECS: u64 = 60;
pub const GUARDIAN_BACKOFF_SECS: [u64; 3] = [1, 2, 5];

const TIMER_HOVER_POLL: usize = 1;
const TIMER_ICON_MASK_POLL: usize = 2;
const TIMER_DISPLAY_DEBOUNCE: usize = 3;
const TIMER_HEALTH_CHECK: usize = 4;
const TIMER_PREVIEW_WATCHDOG: usize = 5;

// Context menu command IDs: Bar Menu (click DragHandle when locked or right-click bar background)
const CTX_BAR_TOGGLE_LOCK: u32 = 1501;
const CTX_BAR_ORIENT_HORIZ: u32 = 1502;
const CTX_BAR_ORIENT_VERT: u32 = 1503;
const CTX_BAR_NEW_CATEGORY: u32 = 1504;
const CTX_BAR_TOGGLE_HIDE_ICONS: u32 = 1505;
const CTX_BAR_TOGGLE_EDIT_MODE: u32 = 1506;
const CTX_BAR_DELETE: u32 = 1507;
const CTX_BAR_ADD_MON_BASE: u32 = 1600;

// Context menu command IDs: panel item
const CTX_ITEM_OPEN: u32 = 2001;
const CTX_ITEM_REVEAL: u32 = 2002;
const CTX_ITEM_MOVE_EARLIER: u32 = 2003;
const CTX_ITEM_MOVE_LATER: u32 = 2004;
const CTX_ITEM_REMOVE: u32 = 2005;
const CTX_ITEM_MOVE_CAT_BASE: u32 = 2100;

// Context menu command IDs: dock tile
const CTX_TILE_OPEN: u32 = 3001;
const CTX_TILE_MOVE_LEFT: u32 = 3002;
const CTX_TILE_MOVE_RIGHT: u32 = 3003;
const CTX_TILE_NEW_CATEGORY: u32 = 3006;
const CTX_TILE_RENAME_CATEGORY: u32 = 3007;
const CTX_TILE_DELETE_CATEGORY: u32 = 3008;
const CTX_TILE_EDIT_MODE: u32 = 3004;
const CTX_TILE_OPEN_CONFIG: u32 = 3005;

// Context menu command IDs: "+ Add" popup menu in panel header
const CTX_ADD_FILES: u32 = 4001;
const CTX_ADD_FOLDER: u32 = 4002;
const CTX_ADD_NEW_CATEGORY: u32 = 4003;
const CTX_ADD_DESKTOP_BASE: u32 = 4100;
const MAX_DESKTOP_SUBMENU_ITEMS: usize = 100;

// Context menu command IDs: in-app File Explorer entry
const CTX_EXP_OPEN: u32 = 5001;
const CTX_EXP_REVEAL: u32 = 5002;
const CTX_EXP_ADD_CAT_BASE: u32 = 5100;

/// Logical keyboard navigation keys handled by the locked flyout panel, File Explorer, & Media Viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyNav {
    Left,
    Right,
    Up,
    Down,
    Tab,
    ShiftTab,
    Enter,
    Space,
    Backspace,
    Escape,
    AltLeft,
    AltRight,
    ToggleMute,
}

/// Side-effect commands returned by the pure `InteractionController` for the Win32 host to execute.
#[derive(Debug, Clone, PartialEq)]
pub enum AppAction {
    RepaintDock(usize),
    RepaintAllDocks,
    RepaintPanel,
    ShowPanelHover,
    ShowPanelLocked,
    HidePanel,
    SyncHoverPreview,
    StopHoverPreview,
    LaunchItem {
        bar_idx: usize,
        category_idx: usize,
        item_idx: usize,
    },
    OpenExplorer {
        bar_idx: usize,
        category_idx: usize,
        dir: PathBuf,
    },
    ExplorerNavigateDir {
        dir: PathBuf,
        record_history: bool,
    },
    ExplorerOpenInShell {
        dir: PathBuf,
    },
    LaunchExplorerEntry {
        entry: ExplorerEntry,
    },
    StartMediaViewer,
    MediaViewerSetPaused(bool),
    MediaViewerSetMuted(bool),
    StopMediaViewer,
    MediaViewerOpenExternal(PathBuf),
    ReorderItem {
        bar_idx: usize,
        category_idx: usize,
        from_idx: usize,
        to_idx: usize,
    },
    MoveItemAcrossBars {
        from_bar: usize,
        from_category: usize,
        item_idx: usize,
        to_bar: usize,
        to_category: usize,
    },
    ReorderCategory {
        bar_idx: usize,
        from_idx: usize,
        to_idx: usize,
    },
    SetPollTimer(bool),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PressTarget {
    PanelItem {
        bar_idx: usize,
        category_idx: usize,
        item_idx: usize,
        start_screen: Point,
    },
    ExplorerEntry {
        entry_idx: usize,
    },
    DockTile {
        bar_idx: usize,
        category_idx: usize,
        start_screen: Point,
    },
    DockAddCategory {
        bar_idx: usize,
    },
    DockScrollPrev {
        bar_idx: usize,
    },
    DockScrollNext {
        bar_idx: usize,
    },
    DockLockToggle {
        bar_idx: usize,
    },
    DockDragHandle {
        bar_idx: usize,
    },
}

/// Action outcome from releasing left mouse button on a dock bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DockUpOutcome {
    None,
    AddCategory(usize),
    OpenBarMenu(usize),
    LockBar(usize),
    ScrollBar { bar_idx: usize, delta_px: f32 },
}

/// Returns `true` if clicking or activating `item` should expand into the built-in File Explorer.
/// `ItemKind::ShellSpecial` (e.g. Recycle Bin) always returns `false` so it launches via Shell.
fn is_expandable_folder(item: &TileItem) -> bool {
    item.kind == ItemKind::Folder && item.path.is_dir()
}

/// Collects sibling media items from a category and maps `clicked_item_idx` to its playlist index.
fn build_category_media_playlist(
    items: &[TileItem],
    clicked_item_idx: usize,
) -> Option<(Vec<MediaItemRef>, usize)> {
    let mut playlist = Vec::new();
    let mut start_idx = None;
    for (idx, item) in items.iter().enumerate() {
        if item.kind.is_media() {
            if idx == clicked_item_idx {
                start_idx = Some(playlist.len());
            }
            playlist.push(MediaItemRef {
                label: item.label.clone(),
                path: item.path.clone(),
                kind: item.kind,
            });
        }
    }
    Some((playlist, start_idx?))
}

/// Collects sibling media entries from an Explorer listing and maps `clicked_entry_idx` to its playlist index.
fn build_explorer_media_playlist(
    entries: &[ExplorerEntry],
    clicked_entry_idx: usize,
) -> Option<(Vec<MediaItemRef>, usize)> {
    let mut playlist = Vec::new();
    let mut start_idx = None;
    for (idx, entry) in entries.iter().enumerate() {
        if !entry.is_dir && entry.kind.is_media() {
            if idx == clicked_entry_idx {
                start_idx = Some(playlist.len());
            }
            playlist.push(MediaItemRef {
                label: entry.name.clone(),
                path: entry.path.clone(),
                kind: entry.kind,
            });
        }
    }
    Some((playlist, start_idx?))
}

/// Finds which `(bar_idx, tile_idx)` across all bars a physical screen point falls over.
fn find_drop_tile_across_bars(
    docks: &[DockLayout],
    screen_pt: Point,
) -> Option<(usize, usize)> {
    for (b_idx, dock) in docks.iter().enumerate() {
        if let Some(t_idx) = layout::dock_drop_tile_at_screen(dock, screen_pt) {
            return Some((b_idx, t_idx));
        }
    }
    None
}

/// Pure, deterministic interaction state machine for multi-bar instant hover-peek, click-to-lock,
/// in-app expanding File Explorer with browser-style Back/Forward history, built-in Media Viewer,
/// hover-enlarge media preview, keyboard navigation, scrolling, and cross-bar drag-and-drop sorting.
#[derive(Debug, Default)]
pub struct InteractionController {
    pub ui: UiState,
    pub modal_menu_open: bool,
    leave_started_at: Option<u64>,
    press: Option<PressTarget>,
}

impl InteractionController {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets whether a modal popup menu or input dialog is currently open.
    /// While `true`, ALL dock/panel hover, click, drag, and timer triggers are suppressed.
    pub fn set_modal_menu_open(&mut self, open: bool) {
        self.modal_menu_open = open;
        if open {
            self.press = None;
            self.leave_started_at = None;
        }
    }

    pub fn is_polling_needed(&self) -> bool {
        !self.modal_menu_open && matches!(self.ui.mode, PanelMode::HoverPeek { .. })
    }

    /// Handles pointer motion over dock bar `bar_idx`. Opens/switches immediately (0ms delay).
    /// NEVER launches items. NEVER closes or overwrites a locked panel, Explorer, or Media Viewer.
    /// Suppressed completely while `self.modal_menu_open` is `true`.
    pub fn on_dock_hover(
        &mut self,
        bar_idx: usize,
        hit: DockHit,
        cat_count: usize,
        _now_ms: u64,
    ) -> Vec<AppAction> {
        if self.modal_menu_open {
            return Vec::new();
        }
        let mut actions = Vec::new();
        let new_hovered_tile = match hit {
            DockHit::Tile(i) if i < cat_count => Some(i),
            _ => None,
        };
        let new_add_hover = matches!(hit, DockHit::AddCategory);
        let new_dock_hit = match hit {
            DockHit::None => None,
            other => Some(other),
        };

        let mut dock_changed = false;
        if self.ui.hovered_bar_idx != Some(bar_idx) {
            self.ui.hovered_bar_idx = Some(bar_idx);
            dock_changed = true;
        }
        if self.ui.hovered_dock_hit != new_dock_hit {
            self.ui.hovered_dock_hit = new_dock_hit;
            dock_changed = true;
        }
        if self.ui.hovered_tile != new_hovered_tile {
            self.ui.hovered_tile = new_hovered_tile;
            dock_changed = true;
        }
        if self.ui.hovered_add_category != new_add_hover {
            self.ui.hovered_add_category = new_add_hover;
            dock_changed = true;
        }

        match self.ui.mode {
            PanelMode::Closed => {
                if let Some(tile_idx) = new_hovered_tile {
                    self.leave_started_at = None;
                    self.ui.mode = PanelMode::HoverPeek {
                        bar_idx,
                        category_idx: tile_idx,
                    };
                    self.ui.scroll_offset = 0.0;
                    self.ui.hovered_item = None;
                    self.ui.hovered_panel_hit = None;
                    self.ui.explorer = None;
                    self.ui.media_viewer = None;
                    self.ui.hover_preview = None;
                    actions.push(AppAction::StopHoverPreview);
                    actions.push(AppAction::ShowPanelHover);
                    actions.push(AppAction::RepaintAllDocks);
                    actions.push(AppAction::RepaintPanel);
                    actions.push(AppAction::SetPollTimer(true));
                    return actions;
                }
            }
            PanelMode::HoverPeek {
                bar_idx: cur_bar,
                category_idx: cur_cat,
            } => {
                if let Some(tile_idx) = new_hovered_tile {
                    self.leave_started_at = None;
                    if cur_bar != bar_idx || cur_cat != tile_idx {
                        self.ui.mode = PanelMode::HoverPeek {
                            bar_idx,
                            category_idx: tile_idx,
                        };
                        self.ui.scroll_offset = 0.0;
                        self.ui.hovered_item = None;
                        self.ui.hovered_panel_hit = None;
                        self.ui.explorer = None;
                        self.ui.media_viewer = None;
                        self.ui.hover_preview = None;
                        actions.push(AppAction::StopHoverPreview);
                        actions.push(AppAction::ShowPanelHover);
                        actions.push(AppAction::RepaintAllDocks);
                        actions.push(AppAction::RepaintPanel);
                        actions.push(AppAction::SetPollTimer(true));
                        return actions;
                    }
                }
            }
            PanelMode::Locked { .. } => {
                // Locked panels (Category, File Explorer, Media Viewer) stay untouched on dock hover.
            }
        }

        if dock_changed {
            actions.push(AppAction::RepaintAllDocks);
        }
        actions
    }

    /// Handles `WM_MOUSELEAVE` on dock bar `bar_idx`.
    pub fn on_dock_mouse_leave(&mut self, bar_idx: usize) -> Vec<AppAction> {
        let mut actions = Vec::new();
        if self.ui.hovered_bar_idx == Some(bar_idx) {
            self.ui.hovered_bar_idx = None;
            self.ui.hovered_dock_hit = None;
            self.ui.hovered_tile = None;
            self.ui.hovered_add_category = false;
            actions.push(AppAction::RepaintDock(bar_idx));
        }
        if !self.is_polling_needed() {
            actions.push(AppAction::SetPollTimer(false));
        }
        actions
    }

    /// Handles pointer motion over the open panel window. NEVER launches items.
    pub fn on_panel_hover(&mut self, hit: PanelHit) -> Vec<AppAction> {
        if self.modal_menu_open {
            return Vec::new();
        }
        let mut actions = Vec::new();
        let mut changed = false;

        let next_panel_hit = match hit {
            PanelHit::Background | PanelHit::None => None,
            other => Some(other),
        };
        if self.ui.hovered_panel_hit != next_panel_hit {
            self.ui.hovered_panel_hit = next_panel_hit;
            changed = true;
        }

        if self.ui.media_viewer.is_some() {
            if self.ui.hovered_item.take().is_some() {
                changed = true;
            }
            if self.ui.hover_preview.take().is_some() {
                actions.push(AppAction::StopHoverPreview);
            }
        } else if let Some(exp) = &mut self.ui.explorer {
            let next_exp_hover = match hit {
                PanelHit::ExplorerEntry(i) => Some(i),
                _ => None,
            };
            if exp.hovered_idx != next_exp_hover {
                exp.hovered_idx = next_exp_hover;
                changed = true;
                actions.push(AppAction::SyncHoverPreview);
            }
            if self.ui.hovered_item.take().is_some() {
                changed = true;
            }
        } else {
            let new_item = match hit {
                PanelHit::Item(i) => Some(i),
                _ => None,
            };
            if self.ui.hovered_item != new_item {
                self.ui.hovered_item = new_item;
                changed = true;
                actions.push(AppAction::SyncHoverPreview);
            }
        }

        if changed {
            actions.push(AppAction::RepaintPanel);
        }
        if matches!(self.ui.mode, PanelMode::HoverPeek { .. }) {
            self.leave_started_at = None;
        }
        actions
    }

    /// Handles `WM_MOUSELEAVE` on the panel window.
    /// `cursor_in_preview`: true when the cursor moved directly into `preview_hwnd` (e.g. to click-to-unmute),
    /// in which case the hover preview MUST stay alive!
    pub fn on_panel_mouse_leave(&mut self, cursor_in_preview: bool) -> Vec<AppAction> {
        let mut actions = Vec::new();
        let mut changed = false;
        if !cursor_in_preview {
            if self.ui.hovered_item.take().is_some() {
                changed = true;
            }
            if let Some(exp) = &mut self.ui.explorer {
                if exp.hovered_idx.take().is_some() {
                    changed = true;
                }
            }
            if self.ui.hover_preview.take().is_some() {
                actions.push(AppAction::StopHoverPreview);
            }
        }
        if self.ui.hovered_panel_hit.take().is_some() {
            changed = true;
        }
        if changed {
            actions.push(AppAction::RepaintPanel);
        }
        actions
    }

    /// Periodic tick driving smooth `LEAVE_GRACE_MS` (160ms) dismissal while in `HoverPeek`.
    /// Includes the active `preview_screen_rect` in the hover zone so moving the pointer to
    /// click-to-unmute a hover video never dismisses the panel. NEVER launches items.
    pub fn tick(
        &mut self,
        cursor_screen: Option<Point>,
        docks: &[DockLayout],
        panel: Option<&PanelLayout>,
        preview_screen_rect: Option<Rect>,
        now_ms: u64,
        modal_menu_open: bool,
    ) -> Vec<AppAction> {
        let mut actions = Vec::new();
        if modal_menu_open || self.modal_menu_open {
            return actions;
        }

        if let PanelMode::HoverPeek {
            bar_idx,
            category_idx,
        } = self.ui.mode
        {
            if self.ui.dragging_item.is_some() || self.ui.dragging_bar.is_some() {
                self.leave_started_at = None;
                return actions;
            }

            let dock = docks.get(bar_idx);
            let in_hover_zone = cursor_screen.is_some_and(|pt| {
                let in_tile_or_panel_or_bridge = dock.zip(panel).is_some_and(|(d, pl)| {
                    layout::is_cursor_in_hover_zone(pt, d, pl, category_idx)
                });
                let in_tile_only = dock.is_some_and(|d| {
                    d.tile_screen_rects
                        .get(category_idx)
                        .is_some_and(|r| r.inflate(6.0).contains(pt))
                });
                let in_preview = preview_screen_rect.is_some_and(|pr| pr.inflate(10.0).contains(pt));
                in_tile_or_panel_or_bridge || in_tile_only || in_preview
            });

            if in_hover_zone {
                self.leave_started_at = None;
            } else {
                match self.leave_started_at {
                    None => {
                        self.leave_started_at = Some(now_ms);
                    }
                    Some(started) if now_ms.saturating_sub(started) >= LEAVE_GRACE_MS => {
                        self.close_panel_internal(&mut actions);
                    }
                    Some(_) => {}
                }
            }
        } else if !self.is_polling_needed() {
            actions.push(AppAction::SetPollTimer(false));
        }

        actions
    }

    /// Handles left button press on dock bar `bar_idx`.
    pub fn on_dock_left_down(
        &mut self,
        bar_idx: usize,
        hit: DockHit,
        screen_pt: Point,
        cat_count: usize,
    ) -> Vec<AppAction> {
        if self.modal_menu_open {
            self.press = None;
            return Vec::new();
        }
        self.leave_started_at = None;
        match hit {
            DockHit::Tile(tile_idx) if tile_idx < cat_count => {
                self.press = Some(PressTarget::DockTile {
                    bar_idx,
                    category_idx: tile_idx,
                    start_screen: screen_pt,
                });
            }
            DockHit::AddCategory => {
                self.press = Some(PressTarget::DockAddCategory { bar_idx });
            }
            DockHit::ScrollPrev => {
                self.press = Some(PressTarget::DockScrollPrev { bar_idx });
            }
            DockHit::ScrollNext => {
                self.press = Some(PressTarget::DockScrollNext { bar_idx });
            }
            DockHit::LockToggle => {
                self.press = Some(PressTarget::DockLockToggle { bar_idx });
            }
            DockHit::DragHandle => {
                self.press = Some(PressTarget::DockDragHandle { bar_idx });
            }
            _ => {
                self.press = None;
            }
        }
        Vec::new()
    }

    /// Handles left button release on dock bar `bar_idx`.
    pub fn on_dock_left_up(
        &mut self,
        bar_idx: usize,
        hit: DockHit,
        logical_pt: Point,
        screen_pt: Point,
        dock: &DockLayout,
        config: &AppConfig,
    ) -> (Vec<AppAction>, DockUpOutcome) {
        if self.modal_menu_open {
            self.press = None;
            return (Vec::new(), DockUpOutcome::None);
        }
        let mut actions = Vec::new();
        let press = self.press.take();
        let bar_locked = config.bar(bar_idx).map_or(true, |b| b.locked);
        let cat_count = config.bar(bar_idx).map_or(0, |b| b.categories.len());

        if let Some((from_bar, from_tile)) = self.ui.dragging_tile.take() {
            self.ui.drop_target_tile = None;
            if from_bar == bar_idx {
                let edge = config.bar(bar_idx).map_or(DockEdge::Top, |b| b.dock_edge);
                let target_tile = layout::dock_reorder_index(dock, logical_pt, edge)
                    .or_else(|| layout::dock_drop_tile_at_screen(dock, screen_pt))
                    .or(match hit {
                        DockHit::Tile(i) => Some(i),
                        _ => None,
                    });
                if let Some(to_tile) = target_tile {
                    if to_tile != from_tile && to_tile < cat_count {
                        actions.push(AppAction::ReorderCategory {
                            bar_idx,
                            from_idx: from_tile,
                            to_idx: to_tile,
                        });
                    }
                }
            }
            actions.push(AppAction::RepaintAllDocks);
            return (actions, DockUpOutcome::None);
        }

        match press {
            Some(PressTarget::DockAddCategory { bar_idx: pb })
                if pb == bar_idx && hit == DockHit::AddCategory =>
            {
                return (actions, DockUpOutcome::AddCategory(bar_idx));
            }
            Some(PressTarget::DockLockToggle { bar_idx: pb })
                if pb == bar_idx && hit == DockHit::LockToggle =>
            {
                return (actions, DockUpOutcome::LockBar(bar_idx));
            }
            Some(PressTarget::DockDragHandle { bar_idx: pb })
                if pb == bar_idx && bar_locked && hit == DockHit::DragHandle =>
            {
                return (actions, DockUpOutcome::OpenBarMenu(bar_idx));
            }
            Some(PressTarget::DockScrollPrev { bar_idx: pb })
                if pb == bar_idx && hit == DockHit::ScrollPrev =>
            {
                return (
                    actions,
                    DockUpOutcome::ScrollBar {
                        bar_idx,
                        delta_px: -180.0,
                    },
                );
            }
            Some(PressTarget::DockScrollNext { bar_idx: pb })
                if pb == bar_idx && hit == DockHit::ScrollNext =>
            {
                return (
                    actions,
                    DockUpOutcome::ScrollBar {
                        bar_idx,
                        delta_px: 180.0,
                    },
                );
            }
            Some(PressTarget::DockTile {
                bar_idx: pb,
                category_idx,
                ..
            }) if pb == bar_idx => {
                if category_idx < cat_count {
                    if matches!(
                        self.ui.mode,
                        PanelMode::Locked {
                            bar_idx: cur_bar,
                            category_idx: cur_cat,
                            ..
                        } if cur_bar == bar_idx && cur_cat == category_idx
                    ) {
                        self.close_panel_internal(&mut actions);
                    } else {
                        self.open_locked(bar_idx, category_idx, config, &mut actions);
                    }
                }
            }
            _ => {}
        }

        (actions, DockUpOutcome::None)
    }

    /// Opens and locks a category panel on `(bar_idx, category_idx)` with keyboard focus.
    pub fn open_locked(
        &mut self,
        bar_idx: usize,
        category_idx: usize,
        config: &AppConfig,
        actions: &mut Vec<AppAction>,
    ) {
        let Some(cat) = config
            .bar(bar_idx)
            .and_then(|b| b.categories.get(category_idx))
        else {
            return;
        };
        let item_count = cat.items.len();
        self.leave_started_at = None;
        self.ui.explorer = None;
        if self.ui.media_viewer.take().is_some() {
            actions.push(AppAction::StopMediaViewer);
        }
        if self.ui.hover_preview.take().is_some() {
            actions.push(AppAction::StopHoverPreview);
        }
        self.ui.mode = PanelMode::Locked {
            bar_idx,
            category_idx,
            focus_idx: (item_count > 0).then_some(0),
        };
        self.ui.scroll_offset = 0.0;
        self.ui.hovered_item = None;
        self.ui.hovered_panel_hit = None;
        actions.push(AppAction::SetPollTimer(false));
        actions.push(AppAction::ShowPanelLocked);
        actions.push(AppAction::RepaintAllDocks);
        actions.push(AppAction::RepaintPanel);
    }

    /// Enters the in-app File Explorer rooted at `root_dir`, locking the panel in place.
    pub fn enter_explorer(
        &mut self,
        bar_idx: usize,
        category_idx: usize,
        root_dir: PathBuf,
        entries: Vec<ExplorerEntry>,
        error: Option<String>,
    ) -> Vec<AppAction> {
        let mut exp = ExplorerState::new(bar_idx, category_idx, root_dir, entries);
        exp.error = error;
        let mut actions = Vec::new();
        self.leave_started_at = None;
        self.press = None;
        self.ui.dragging_item = None;
        self.ui.drop_target_tile = None;
        self.ui.hovered_item = None;
        self.ui.hovered_panel_hit = None;
        if self.ui.media_viewer.take().is_some() {
            actions.push(AppAction::StopMediaViewer);
        }
        if self.ui.hover_preview.take().is_some() {
            actions.push(AppAction::StopHoverPreview);
        }
        self.ui.mode = PanelMode::Locked {
            bar_idx,
            category_idx,
            focus_idx: None,
        };
        self.ui.explorer = Some(exp);
        actions.extend([
            AppAction::SetPollTimer(false),
            AppAction::ShowPanelLocked,
            AppAction::RepaintAllDocks,
            AppAction::RepaintPanel,
        ]);
        actions
    }

    /// Navigates to a subfolder (pushing to browser-style history) and sets loaded entries.
    pub fn navigate_explorer_to(
        &mut self,
        dir: PathBuf,
        entries: Vec<ExplorerEntry>,
        error: Option<String>,
    ) -> Vec<AppAction> {
        if let Some(exp) = &mut self.ui.explorer {
            exp.navigate_to(dir);
            exp.focus_idx = (!entries.is_empty()).then_some(0);
            exp.entries = entries;
            exp.scroll_offset = 0.0;
            exp.hovered_idx = None;
            exp.error = error;
            self.ui.hovered_panel_hit = None;
            self.ui.hover_preview = None;
            vec![AppAction::StopHoverPreview, AppAction::RepaintPanel]
        } else {
            Vec::new()
        }
    }

    /// Replaces the current explorer directory listing (after Back/Forward/Breadcrumb).
    pub fn set_explorer_entries(
        &mut self,
        entries: Vec<ExplorerEntry>,
        error: Option<String>,
    ) -> Vec<AppAction> {
        if let Some(exp) = &mut self.ui.explorer {
            exp.focus_idx = (!entries.is_empty()).then_some(0);
            exp.entries = entries;
            exp.scroll_offset = 0.0;
            exp.hovered_idx = None;
            exp.error = error;
            self.ui.hovered_panel_hit = None;
            self.ui.hover_preview = None;
            vec![AppAction::StopHoverPreview, AppAction::RepaintPanel]
        } else {
            Vec::new()
        }
    }

    /// Steps backward in Explorer browser history, or exits back to category view at history start.
    pub fn explorer_go_back(&mut self, config: &AppConfig, actions: &mut Vec<AppAction>) {
        let Some(exp) = &mut self.ui.explorer else {
            return;
        };
        if let Some(prev_dir) = exp.go_back() {
            actions.push(AppAction::ExplorerNavigateDir {
                dir: prev_dir,
                record_history: false,
            });
        } else {
            let bar_idx = exp.bar_idx;
            let cat_idx = exp.category_idx;
            self.exit_explorer_to_category(bar_idx, cat_idx, config, actions);
        }
    }

    /// Steps forward in Explorer browser history (`XBUTTON2` / `Alt+Right` / `→` button).
    pub fn explorer_go_forward(&mut self, actions: &mut Vec<AppAction>) {
        let Some(exp) = &mut self.ui.explorer else {
            return;
        };
        if let Some(next_dir) = exp.go_forward() {
            actions.push(AppAction::ExplorerNavigateDir {
                dir: next_dir,
                record_history: false,
            });
        }
    }

    /// Handles clicking breadcrumb segment `idx`:
    /// - `0` = category root (exits explorer back to category view)
    /// - `k >= 1` = `exp.stack[k - 1]` (pushed onto browser history cleanly).
    pub fn explorer_go_breadcrumb(
        &mut self,
        idx: usize,
        config: &AppConfig,
        actions: &mut Vec<AppAction>,
    ) {
        let Some(exp) = &mut self.ui.explorer else {
            return;
        };
        if idx == 0 {
            let bar_idx = exp.bar_idx;
            let cat_idx = exp.category_idx;
            self.exit_explorer_to_category(bar_idx, cat_idx, config, actions);
            return;
        }
        if let Some(dir) = exp.go_breadcrumb(idx) {
            actions.push(AppAction::ExplorerNavigateDir {
                dir,
                record_history: false,
            });
        }
    }

    fn exit_explorer_to_category(
        &mut self,
        bar_idx: usize,
        cat_idx: usize,
        config: &AppConfig,
        actions: &mut Vec<AppAction>,
    ) {
        self.ui.explorer = None;
        self.ui.hovered_panel_hit = None;
        self.ui.hovered_item = None;
        if self.ui.hover_preview.take().is_some() {
            actions.push(AppAction::StopHoverPreview);
        }
        if let Some(cat) = config.bar(bar_idx).and_then(|b| b.categories.get(cat_idx)) {
            let count = cat.items.len();
            self.ui.mode = PanelMode::Locked {
                bar_idx,
                category_idx: cat_idx,
                focus_idx: (count > 0).then_some(0),
            };
            actions.push(AppAction::ShowPanelLocked);
            actions.push(AppAction::RepaintPanel);
        } else {
            self.close_panel_internal(actions);
        }
    }

    /// Opens the built-in dark-glass Media Viewer inside `panel_hwnd`, locking the panel
    /// and preserving `ui.explorer` intact if opened from Explorer.
    pub fn open_media_viewer(
        &mut self,
        origin: MediaViewerOrigin,
        playlist: Vec<MediaItemRef>,
        start_idx: usize,
        muted: bool,
        actions: &mut Vec<AppAction>,
    ) {
        if playlist.is_empty() {
            return;
        }
        let (bar_idx, category_idx) = match origin {
            MediaViewerOrigin::Category {
                bar_idx,
                category_idx,
            }
            | MediaViewerOrigin::Explorer {
                bar_idx,
                category_idx,
            } => (bar_idx, category_idx),
        };
        let clamped_idx = start_idx.min(playlist.len() - 1);
        self.leave_started_at = None;
        self.press = None;
        self.ui.dragging_item = None;
        self.ui.drop_target_tile = None;
        self.ui.hovered_item = None;
        self.ui.hovered_panel_hit = None;
        self.ui.hover_preview = None;
        self.ui.mode = PanelMode::Locked {
            bar_idx,
            category_idx,
            focus_idx: None,
        };
        self.ui.media_viewer = Some(MediaViewerState {
            origin,
            playlist,
            current_idx: clamped_idx,
            muted,
            paused: false,
        });
        actions.push(AppAction::StopHoverPreview);
        actions.push(AppAction::SetPollTimer(false));
        actions.push(AppAction::StartMediaViewer);
        actions.push(AppAction::ShowPanelLocked);
        actions.push(AppAction::RepaintAllDocks);
        actions.push(AppAction::RepaintPanel);
    }

    /// Exits the built-in Media Viewer cleanly back to its originating Category or Explorer view.
    pub fn exit_media_viewer(&mut self, config: &AppConfig, actions: &mut Vec<AppAction>) {
        let Some(mv) = self.ui.media_viewer.take() else {
            return;
        };
        actions.push(AppAction::StopMediaViewer);
        self.ui.hovered_panel_hit = None;
        match mv.origin {
            MediaViewerOrigin::Explorer {
                bar_idx,
                category_idx,
            } => {
                if self.ui.explorer.is_some() {
                    self.ui.mode = PanelMode::Locked {
                        bar_idx,
                        category_idx,
                        focus_idx: None,
                    };
                    actions.push(AppAction::ShowPanelLocked);
                    actions.push(AppAction::RepaintPanel);
                } else {
                    self.exit_explorer_to_category(bar_idx, category_idx, config, actions);
                }
            }
            MediaViewerOrigin::Category {
                bar_idx,
                category_idx,
            } => {
                if let Some(cat) = config.bar(bar_idx).and_then(|b| b.categories.get(category_idx))
                {
                    let count = cat.items.len();
                    self.ui.mode = PanelMode::Locked {
                        bar_idx,
                        category_idx,
                        focus_idx: (count > 0).then_some(0),
                    };
                    actions.push(AppAction::ShowPanelLocked);
                    actions.push(AppAction::RepaintPanel);
                } else {
                    self.close_panel_internal(actions);
                }
            }
        }
    }

    fn media_viewer_step(&mut self, forward: bool, actions: &mut Vec<AppAction>) {
        let Some(mv) = &mut self.ui.media_viewer else {
            return;
        };
        let moved = if forward {
            mv.step_next()
        } else {
            mv.step_prev()
        };
        if moved {
            mv.paused = false;
            actions.push(AppAction::StartMediaViewer);
            actions.push(AppAction::RepaintPanel);
        }
    }

    fn media_viewer_toggle_pause(&mut self, actions: &mut Vec<AppAction>) {
        let Some(mv) = &mut self.ui.media_viewer else {
            return;
        };
        mv.paused = !mv.paused;
        actions.push(AppAction::MediaViewerSetPaused(mv.paused));
        actions.push(AppAction::RepaintPanel);
    }

    fn media_viewer_toggle_mute(&mut self, actions: &mut Vec<AppAction>) {
        let Some(mv) = &mut self.ui.media_viewer else {
            return;
        };
        mv.muted = !mv.muted;
        actions.push(AppAction::MediaViewerSetMuted(mv.muted));
        actions.push(AppAction::RepaintPanel);
    }

    /// Handles `WM_XBUTTONDOWN` (`is_back = true` for `XBUTTON1`, `false` for `XBUTTON2`).
    pub fn on_mouse_xbutton(&mut self, is_back: bool, config: &AppConfig) -> Vec<AppAction> {
        if self.modal_menu_open {
            return Vec::new();
        }
        let mut actions = Vec::new();
        if self.ui.media_viewer.is_some() {
            if is_back {
                self.exit_media_viewer(config, &mut actions);
            } else {
                self.media_viewer_step(true, &mut actions);
            }
        } else if self.ui.explorer.is_some() {
            if is_back {
                self.explorer_go_back(config, &mut actions);
            } else {
                self.explorer_go_forward(&mut actions);
            }
        }
        actions
    }

    /// Handles left button press on the flyout panel window.
    pub fn on_panel_left_down(
        &mut self,
        hit: PanelHit,
        screen_pt: Point,
        config: &AppConfig,
    ) -> Vec<AppAction> {
        if self.modal_menu_open {
            self.press = None;
            return Vec::new();
        }
        let mut actions = Vec::new();
        if self.ui.media_viewer.is_some() {
            self.press = None;
            match hit {
                PanelHit::MediaBack => self.exit_media_viewer(config, &mut actions),
                PanelHit::MediaPrev => self.media_viewer_step(false, &mut actions),
                PanelHit::MediaNext => self.media_viewer_step(true, &mut actions),
                PanelHit::MediaPlayPause => self.media_viewer_toggle_pause(&mut actions),
                PanelHit::MediaToggleMute => self.media_viewer_toggle_mute(&mut actions),
                PanelHit::MediaStage => {
                    let is_video = self
                        .ui
                        .media_viewer
                        .as_ref()
                        .and_then(|mv| mv.current())
                        .is_some_and(|m| m.kind.is_video());
                    if is_video {
                        self.media_viewer_toggle_pause(&mut actions);
                    }
                }
                PanelHit::MediaOpenExternal => {
                    if let Some(path) = self
                        .ui
                        .media_viewer
                        .as_ref()
                        .and_then(|mv| mv.current())
                        .map(|m| m.path.clone())
                    {
                        self.close_panel_internal(&mut actions);
                        actions.push(AppAction::MediaViewerOpenExternal(path));
                    }
                }
                _ => {}
            }
            return actions;
        }

        match hit {
            PanelHit::EditToggle if self.ui.explorer.is_none() => {
                self.ui.edit_mode = !self.ui.edit_mode;
                if self.ui.edit_mode && self.ui.hover_preview.take().is_some() {
                    actions.push(AppAction::StopHoverPreview);
                }
                actions.push(AppAction::RepaintAllDocks);
                actions.push(AppAction::RepaintPanel);
            }
            PanelHit::BackButton => {
                self.press = None;
                self.explorer_go_back(config, &mut actions);
            }
            PanelHit::ForwardButton => {
                self.press = None;
                self.explorer_go_forward(&mut actions);
            }
            PanelHit::Breadcrumb(idx) => {
                self.press = None;
                self.explorer_go_breadcrumb(idx, config, &mut actions);
            }
            PanelHit::OpenInExplorerButton => {
                self.press = None;
                if let Some(dir) = self
                    .ui
                    .explorer
                    .as_ref()
                    .and_then(|e| e.current_dir().map(Path::to_path_buf))
                {
                    self.close_panel_internal(&mut actions);
                    actions.push(AppAction::ExplorerOpenInShell { dir });
                }
            }
            PanelHit::ExplorerEntry(entry_idx) => {
                if self
                    .ui
                    .explorer
                    .as_ref()
                    .is_some_and(|e| entry_idx < e.entries.len())
                {
                    self.press = Some(PressTarget::ExplorerEntry { entry_idx });
                } else {
                    self.press = None;
                }
            }
            PanelHit::Item(item_idx) if self.ui.explorer.is_none() => {
                if let Some((bar_idx, category_idx)) = self.ui.mode.active_target() {
                    self.press = Some(PressTarget::PanelItem {
                        bar_idx,
                        category_idx,
                        item_idx,
                        start_screen: screen_pt,
                    });
                }
            }
            _ => {
                self.press = None;
            }
        }
        actions
    }

    /// Tracks pointer movement while left button is held, initiating internal drag beyond 6px threshold.
    pub fn on_pointer_drag_move(
        &mut self,
        screen_pt: Point,
        docks: &[DockLayout],
    ) -> Vec<AppAction> {
        if self.modal_menu_open {
            return Vec::new();
        }
        let mut actions = Vec::new();
        match self.press {
            Some(PressTarget::PanelItem {
                bar_idx,
                category_idx,
                item_idx,
                start_screen,
            }) => {
                if self.ui.dragging_item.is_none() {
                    let dist =
                        (screen_pt.x - start_screen.x).hypot(screen_pt.y - start_screen.y);
                    if dist > DRAG_THRESHOLD_PX {
                        self.ui.dragging_item = Some(DragItem {
                            from_bar: bar_idx,
                            from_category: category_idx,
                            item_idx,
                            pointer_screen: screen_pt,
                        });
                        if self.ui.hover_preview.take().is_some() {
                            actions.push(AppAction::StopHoverPreview);
                        }
                    }
                }
                if let Some(drag) = &mut self.ui.dragging_item {
                    drag.pointer_screen = screen_pt;
                    let target = find_drop_tile_across_bars(docks, screen_pt)
                        .filter(|&(b, c)| (b, c) != (drag.from_bar, drag.from_category));
                    if self.ui.drop_target_tile != target {
                        self.ui.drop_target_tile = target;
                        actions.push(AppAction::RepaintAllDocks);
                    }
                    actions.push(AppAction::RepaintPanel);
                }
            }
            Some(PressTarget::DockTile {
                bar_idx,
                category_idx,
                start_screen,
            }) if self.ui.edit_mode => {
                if self.ui.dragging_tile.is_none() {
                    let dist =
                        (screen_pt.x - start_screen.x).hypot(screen_pt.y - start_screen.y);
                    if dist > DRAG_THRESHOLD_PX {
                        self.ui.dragging_tile = Some((bar_idx, category_idx));
                    }
                }
                if let Some((from_bar, from_tile)) = self.ui.dragging_tile {
                    let target = docks
                        .get(from_bar)
                        .and_then(|d| layout::dock_drop_tile_at_screen(d, screen_pt))
                        .filter(|&i| i != from_tile)
                        .map(|i| (from_bar, i));
                    if self.ui.drop_target_tile != target {
                        self.ui.drop_target_tile = target;
                        actions.push(AppAction::RepaintDock(from_bar));
                    }
                }
            }
            _ => {}
        }
        actions
    }

    /// Handles left button release on the panel window (launch / folder expand / media viewer / drag drop).
    pub fn on_panel_left_up(
        &mut self,
        hit: PanelHit,
        logical_pt: Point,
        screen_pt: Point,
        docks: &[DockLayout],
        panel: Option<&PanelLayout>,
        config: &AppConfig,
    ) -> Vec<AppAction> {
        if self.modal_menu_open {
            self.press = None;
            return Vec::new();
        }
        let mut actions = Vec::new();
        let press = self.press.take();
        let had_drop_highlight = self.ui.drop_target_tile.take().is_some();

        if let Some(drag) = self.ui.dragging_item.take() {
            // Dropped over another dock tile (on same or different bar) -> move across bars/categories.
            let target_tile = find_drop_tile_across_bars(docks, screen_pt).filter(|&(b, c)| {
                (b, c) != (drag.from_bar, drag.from_category)
                    && config.bar(b).is_some_and(|bar| c < bar.categories.len())
            });

            if let Some((to_bar, to_category)) = target_tile {
                actions.push(AppAction::MoveItemAcrossBars {
                    from_bar: drag.from_bar,
                    from_category: drag.from_category,
                    item_idx: drag.item_idx,
                    to_bar,
                    to_category,
                });
            } else {
                let target_idx = match hit {
                    PanelHit::Item(idx) => Some(idx),
                    _ => panel.and_then(|pl| layout::panel_drop_index(pl, logical_pt)),
                };
                if let Some(to_idx) = target_idx {
                    if to_idx != drag.item_idx {
                        actions.push(AppAction::ReorderItem {
                            bar_idx: drag.from_bar,
                            category_idx: drag.from_category,
                            from_idx: drag.item_idx,
                            to_idx,
                        });
                    }
                }
            }

            actions.push(AppAction::RepaintAllDocks);
            actions.push(AppAction::RepaintPanel);
            return actions;
        }

        if had_drop_highlight {
            actions.push(AppAction::RepaintAllDocks);
        }

        match press {
            Some(PressTarget::ExplorerEntry { entry_idx })
                if hit == PanelHit::ExplorerEntry(entry_idx) =>
            {
                self.activate_explorer_entry(entry_idx, &mut actions);
            }
            Some(PressTarget::PanelItem {
                bar_idx,
                category_idx,
                item_idx,
                ..
            }) if hit == PanelHit::Item(item_idx) => {
                self.activate_category_item(bar_idx, category_idx, item_idx, config, &mut actions);
            }
            _ => {}
        }

        actions
    }

    fn activate_category_item(
        &mut self,
        bar_idx: usize,
        category_idx: usize,
        item_idx: usize,
        config: &AppConfig,
        actions: &mut Vec<AppAction>,
    ) {
        if let Some(cat) = config.bar(bar_idx).and_then(|b| b.categories.get(category_idx)) {
            if let Some(item) = cat.items.get(item_idx) {
                if is_expandable_folder(item) {
                    actions.push(AppAction::OpenExplorer {
                        bar_idx,
                        category_idx,
                        dir: item.path.clone(),
                    });
                    return;
                }
                if item.kind.is_media() {
                    if let Some((playlist, start_idx)) =
                        build_category_media_playlist(&cat.items, item_idx)
                    {
                        // User explicitly clicked a video/image -> open unmuted in built-in Media Viewer!
                        self.open_media_viewer(
                            MediaViewerOrigin::Category {
                                bar_idx,
                                category_idx,
                            },
                            playlist,
                            start_idx,
                            false,
                            actions,
                        );
                        return;
                    }
                }
            }
        }
        self.close_panel_internal(actions);
        actions.push(AppAction::LaunchItem {
            bar_idx,
            category_idx,
            item_idx,
        });
    }

    fn activate_explorer_entry(&mut self, entry_idx: usize, actions: &mut Vec<AppAction>) {
        let Some((bar_idx, category_idx, entry, playlist_opt)) =
            self.ui.explorer.as_ref().and_then(|e| {
                let entry = e.entries.get(entry_idx)?.clone();
                let pl = if !entry.is_dir && entry.kind.is_media() {
                    build_explorer_media_playlist(&e.entries, entry_idx)
                } else {
                    None
                };
                Some((e.bar_idx, e.category_idx, entry, pl))
            })
        else {
            return;
        };

        if entry.is_dir {
            actions.push(AppAction::ExplorerNavigateDir {
                dir: entry.path,
                record_history: true,
            });
        } else if let Some((playlist, start_idx)) = playlist_opt {
            self.open_media_viewer(
                MediaViewerOrigin::Explorer {
                    bar_idx,
                    category_idx,
                },
                playlist,
                start_idx,
                false,
                actions,
            );
        } else {
            self.close_panel_internal(actions);
            actions.push(AppAction::LaunchExplorerEntry { entry });
        }
    }

    /// Returns `true` if a mouse press target is currently armed.
    pub fn has_active_press(&self) -> bool {
        self.press.is_some()
    }

    /// Clears any stale press or drag state when `WM_MOUSEMOVE` arrives without `MK_LBUTTON` held.
    /// Makes stuck hover-to-peek and stuck drag state mathematically impossible.
    pub fn clear_stale_press_if_unpressed(&mut self, lbutton_down: bool) -> Vec<AppAction> {
        if lbutton_down {
            return Vec::new();
        }
        if self.press.is_none()
            && self.ui.dragging_item.is_none()
            && self.ui.dragging_tile.is_none()
            && self.ui.dragging_bar.is_none()
        {
            return Vec::new();
        }
        self.on_capture_changed()
    }

    /// Handles `WM_CAPTURECHANGED` so lost mouse capture cleanly cancels any in-flight drag.
    pub fn on_capture_changed(&mut self) -> Vec<AppAction> {
        let mut actions = Vec::new();
        let had_press = self.press.take().is_some();
        let had_item_drag = self.ui.dragging_item.take().is_some();
        let had_tile_drag = self.ui.dragging_tile.take().is_some();
        let had_bar_drag = self.ui.dragging_bar.take().is_some();
        let had_drop = self.ui.drop_target_tile.take().is_some();

        if had_tile_drag || had_drop || had_item_drag || had_bar_drag {
            actions.push(AppAction::RepaintAllDocks);
        }
        if had_item_drag || (had_press && self.ui.mode.is_open()) {
            actions.push(AppAction::RepaintPanel);
        }
        actions
    }

    /// Remaps `ui.mode`, `explorer`, and `media_viewer` after `catalog::reorder_category_in_bar`.
    pub fn sync_after_category_reorder(
        &mut self,
        bar_idx: usize,
        from_idx: usize,
        to_idx: usize,
    ) {
        let remap = |cur: usize| -> usize {
            if cur == from_idx {
                to_idx
            } else if from_idx < to_idx && cur > from_idx && cur <= to_idx {
                cur - 1
            } else if to_idx < from_idx && cur >= to_idx && cur < from_idx {
                cur + 1
            } else {
                cur
            }
        };

        self.ui.mode = match self.ui.mode {
            PanelMode::Closed => PanelMode::Closed,
            PanelMode::HoverPeek {
                bar_idx: b,
                category_idx,
            } if b == bar_idx => PanelMode::HoverPeek {
                bar_idx: b,
                category_idx: remap(category_idx),
            },
            PanelMode::Locked {
                bar_idx: b,
                category_idx,
                focus_idx,
            } if b == bar_idx => PanelMode::Locked {
                bar_idx: b,
                category_idx: remap(category_idx),
                focus_idx,
            },
            other => other,
        };
        if let Some(exp) = &mut self.ui.explorer {
            if exp.bar_idx == bar_idx {
                exp.category_idx = remap(exp.category_idx);
            }
        }
        if self.ui.hovered_bar_idx == Some(bar_idx) {
            if let Some(h) = self.ui.hovered_tile {
                self.ui.hovered_tile = Some(remap(h));
            }
        }
    }

    /// Synchronizes UI state after `catalog::delete_category_in_bar(cfg, bar_idx, deleted_idx)`.
    pub fn sync_after_category_deleted(
        &mut self,
        bar_idx: usize,
        deleted_idx: usize,
        new_cat_count: usize,
    ) -> Vec<AppAction> {
        let mut actions = Vec::new();
        self.ui.drop_target_tile = None;
        self.ui.dragging_tile = None;
        self.ui.dragging_item = None;
        self.press = None;

        if self.ui.hovered_bar_idx == Some(bar_idx) {
            self.ui.hovered_tile = match self.ui.hovered_tile {
                Some(h) if h == deleted_idx || new_cat_count == 0 => None,
                Some(h) if h > deleted_idx => Some(h - 1),
                other => other.filter(|&i| i < new_cat_count),
            };
        }

        if new_cat_count == 0 {
            if self.ui.mode.active_bar() == Some(bar_idx) {
                self.close_panel_internal(&mut actions);
            }
            actions.push(AppAction::RepaintDock(bar_idx));
            return actions;
        }

        match self.ui.mode {
            PanelMode::Closed => {
                actions.push(AppAction::RepaintDock(bar_idx));
            }
            PanelMode::HoverPeek {
                bar_idx: b,
                category_idx,
            } if b == bar_idx => {
                if category_idx == deleted_idx {
                    self.close_panel_internal(&mut actions);
                } else {
                    if category_idx > deleted_idx {
                        self.ui.mode = PanelMode::HoverPeek {
                            bar_idx: b,
                            category_idx: category_idx - 1,
                        };
                    }
                    actions.push(AppAction::RepaintDock(bar_idx));
                    actions.push(AppAction::RepaintPanel);
                }
            }
            PanelMode::Locked {
                bar_idx: b,
                category_idx,
                focus_idx,
            } if b == bar_idx => {
                if category_idx == deleted_idx {
                    self.close_panel_internal(&mut actions);
                } else {
                    if category_idx > deleted_idx {
                        self.ui.mode = PanelMode::Locked {
                            bar_idx: b,
                            category_idx: category_idx - 1,
                            focus_idx,
                        };
                        if let Some(exp) = &mut self.ui.explorer {
                            if exp.bar_idx == bar_idx {
                                exp.category_idx = exp.category_idx.saturating_sub(1);
                            }
                        }
                    }
                    actions.push(AppAction::RepaintDock(bar_idx));
                    actions.push(AppAction::RepaintPanel);
                }
            }
            _ => {
                actions.push(AppAction::RepaintDock(bar_idx));
            }
        }
        actions
    }

    /// Clamps `focus_idx` and clears `hovered_item` after an item removal or cross-bar move.
    pub fn sync_after_items_changed(&mut self, config: &AppConfig) {
        self.ui.hovered_item = None;
        if let PanelMode::Locked {
            bar_idx,
            category_idx,
            focus_idx,
        } = self.ui.mode
        {
            let count = config
                .bar(bar_idx)
                .and_then(|b| b.categories.get(category_idx))
                .map_or(0, |c| c.items.len());
            let clamped = if count == 0 {
                None
            } else {
                focus_idx.map(|i| i.min(count - 1))
            };
            self.ui.mode = PanelMode::Locked {
                bar_idx,
                category_idx,
                focus_idx: clamped,
            };
        }
    }

    /// Handles keyboard input while the flyout panel (Category, File Explorer, or Media Viewer) is locked.
    pub fn on_key_down(
        &mut self,
        key: KeyNav,
        config: &AppConfig,
        panel_layout: Option<&PanelLayout>,
    ) -> Vec<AppAction> {
        if self.modal_menu_open {
            return Vec::new();
        }
        let mut actions = Vec::new();
        let PanelMode::Locked {
            bar_idx,
            category_idx,
            focus_idx,
        } = self.ui.mode
        else {
            return actions;
        };

        // 1. Built-in Media Viewer keyboard handling (Left/Right, Space, M, Backspace, Alt+Left/Right, Esc).
        if self.ui.media_viewer.is_some() {
            match key {
                KeyNav::Escape => self.close_panel_internal(&mut actions),
                KeyNav::Backspace | KeyNav::AltLeft => self.exit_media_viewer(config, &mut actions),
                KeyNav::Left => self.media_viewer_step(false, &mut actions),
                KeyNav::Right | KeyNav::AltRight => self.media_viewer_step(true, &mut actions),
                KeyNav::Space => self.media_viewer_toggle_pause(&mut actions),
                KeyNav::ToggleMute => self.media_viewer_toggle_mute(&mut actions),
                KeyNav::Enter => {
                    if let Some(path) = self
                        .ui
                        .media_viewer
                        .as_ref()
                        .and_then(|mv| mv.current())
                        .map(|m| m.path.clone())
                    {
                        self.close_panel_internal(&mut actions);
                        actions.push(AppAction::MediaViewerOpenExternal(path));
                    }
                }
                _ => {}
            }
            return actions;
        }

        // 2. In-app File Explorer keyboard handling (5-column grid, Backspace, Alt+Left/Right, Enter/Space, Esc).
        if self.ui.explorer.is_some() {
            match key {
                KeyNav::Escape => {
                    self.close_panel_internal(&mut actions);
                }
                KeyNav::Backspace | KeyNav::AltLeft => {
                    self.explorer_go_back(config, &mut actions);
                }
                KeyNav::AltRight => {
                    self.explorer_go_forward(&mut actions);
                }
                KeyNav::Enter | KeyNav::Space => {
                    if let Some(idx) = self.ui.explorer.as_ref().and_then(|e| e.focus_idx) {
                        self.activate_explorer_entry(idx, &mut actions);
                    }
                }
                KeyNav::Tab => {
                    if let Some(exp) = &mut self.ui.explorer {
                        let count = exp.entries.len();
                        if count > 0 {
                            let next = match exp.focus_idx {
                                Some(i) => (i + 1) % count,
                                None => 0,
                            };
                            Self::set_explorer_focus(exp, Some(next), panel_layout);
                            actions.push(AppAction::RepaintPanel);
                        }
                    }
                }
                KeyNav::ShiftTab => {
                    if let Some(exp) = &mut self.ui.explorer {
                        let count = exp.entries.len();
                        if count > 0 {
                            let prev = match exp.focus_idx {
                                Some(i) => (i + count - 1) % count,
                                None => count - 1,
                            };
                            Self::set_explorer_focus(exp, Some(prev), panel_layout);
                            actions.push(AppAction::RepaintPanel);
                        }
                    }
                }
                KeyNav::Left | KeyNav::Right | KeyNav::Up | KeyNav::Down => {
                    if let Some(exp) = &mut self.ui.explorer {
                        let count = exp.entries.len();
                        if count > 0 {
                            let (dx, dy) = match key {
                                KeyNav::Left => (-1, 0),
                                KeyNav::Right => (1, 0),
                                KeyNav::Up => (0, -1),
                                KeyNav::Down => (0, 1),
                                _ => (0, 0),
                            };
                            let cols = panel_layout.map_or(layout::EXPLORER_COLS, |p| p.cols.max(1));
                            let next = layout::navigate_grid(exp.focus_idx, count, cols, dx, dy);
                            if next != exp.focus_idx {
                                Self::set_explorer_focus(exp, next, panel_layout);
                                actions.push(AppAction::RepaintPanel);
                            }
                        }
                    }
                }
                KeyNav::ToggleMute => {}
            }
            return actions;
        }

        // 3. Standard category view keyboard handling (4-column grid).
        let item_count = config
            .bar(bar_idx)
            .and_then(|b| b.categories.get(category_idx))
            .map_or(0, |c| c.items.len());

        match key {
            KeyNav::Escape => {
                self.close_panel_internal(&mut actions);
            }
            KeyNav::Backspace | KeyNav::AltLeft | KeyNav::AltRight | KeyNav::ToggleMute => {}
            KeyNav::Enter | KeyNav::Space => {
                if let Some(idx) = focus_idx {
                    if idx < item_count {
                        self.activate_category_item(
                            bar_idx,
                            category_idx,
                            idx,
                            config,
                            &mut actions,
                        );
                    }
                }
            }
            KeyNav::Tab => {
                if item_count > 0 {
                    let next = match focus_idx {
                        Some(i) => (i + 1) % item_count,
                        None => 0,
                    };
                    self.set_locked_focus(bar_idx, category_idx, Some(next), panel_layout);
                    actions.push(AppAction::RepaintPanel);
                }
            }
            KeyNav::ShiftTab => {
                if item_count > 0 {
                    let prev = match focus_idx {
                        Some(i) => (i + item_count - 1) % item_count,
                        None => item_count - 1,
                    };
                    self.set_locked_focus(bar_idx, category_idx, Some(prev), panel_layout);
                    actions.push(AppAction::RepaintPanel);
                }
            }
            KeyNav::Left | KeyNav::Right | KeyNav::Up | KeyNav::Down => {
                if item_count > 0 {
                    let (dx, dy) = match key {
                        KeyNav::Left => (-1, 0),
                        KeyNav::Right => (1, 0),
                        KeyNav::Up => (0, -1),
                        KeyNav::Down => (0, 1),
                        _ => (0, 0),
                    };
                    let cols = panel_layout.map_or(layout::PANEL_COLS, |p| p.cols.max(1));
                    let next = layout::navigate_grid(focus_idx, item_count, cols, dx, dy);
                    if next != focus_idx {
                        self.set_locked_focus(bar_idx, category_idx, next, panel_layout);
                        actions.push(AppAction::RepaintPanel);
                    }
                }
            }
        }

        actions
    }

    /// Handles `WM_ACTIVATE(WA_INACTIVE)` on the locked panel (outside click dismiss).
    pub fn on_panel_deactivated(&mut self, modal_menu_open: bool) -> Vec<AppAction> {
        let mut actions = Vec::new();
        if !modal_menu_open
            && !self.modal_menu_open
            && self.ui.mode.is_locked()
            && self.ui.dragging_item.is_none()
        {
            self.close_panel_internal(&mut actions);
        }
        actions
    }

    /// Handles `WM_MOUSEWHEEL` vertical scrolling inside overflow categories or in-app File Explorer.
    pub fn on_mouse_wheel(&mut self, delta: i16, panel_layout: &PanelLayout) -> Vec<AppAction> {
        if self.ui.media_viewer.is_some() || panel_layout.max_scroll <= 0.0 {
            return Vec::new();
        }
        let step = (delta as f32 / 120.0) * 56.0;
        let offset = if let Some(exp) = &mut self.ui.explorer {
            &mut exp.scroll_offset
        } else {
            &mut self.ui.scroll_offset
        };
        let next = (*offset - step).clamp(0.0, panel_layout.max_scroll);
        if (next - *offset).abs() > 0.1 {
            *offset = next;
            vec![AppAction::RepaintPanel]
        } else {
            Vec::new()
        }
    }

    /// Explicitly closes the open panel (exiting any open Explorer, Media Viewer, or Hover Preview).
    pub fn close_panel(&mut self) -> Vec<AppAction> {
        let mut actions = Vec::new();
        if self.ui.mode.is_open()
            || self.ui.hover_preview.is_some()
            || self.ui.media_viewer.is_some()
        {
            self.close_panel_internal(&mut actions);
        }
        actions
    }

    fn close_panel_internal(&mut self, actions: &mut Vec<AppAction>) {
        self.ui.mode = PanelMode::Closed;
        self.ui.hovered_item = None;
        self.ui.hovered_panel_hit = None;
        self.ui.scroll_offset = 0.0;
        self.ui.dragging_item = None;
        self.ui.drop_target_tile = None;
        self.ui.explorer = None;
        if self.ui.media_viewer.take().is_some() {
            actions.push(AppAction::StopMediaViewer);
        }
        if self.ui.hover_preview.take().is_some() {
            actions.push(AppAction::StopHoverPreview);
        }
        self.leave_started_at = None;
        self.press = None;
        actions.push(AppAction::HidePanel);
        actions.push(AppAction::RepaintAllDocks);
        actions.push(AppAction::SetPollTimer(false));
    }

    fn set_locked_focus(
        &mut self,
        bar_idx: usize,
        category_idx: usize,
        focus_idx: Option<usize>,
        panel_layout: Option<&PanelLayout>,
    ) {
        self.ui.mode = PanelMode::Locked {
            bar_idx,
            category_idx,
            focus_idx,
        };
        if let (Some(idx), Some(pl)) = (focus_idx, panel_layout) {
            if let Some(rect) = pl.item_rects.get(idx) {
                if rect.y < pl.viewport_rect.y {
                    let diff = pl.viewport_rect.y - rect.y;
                    self.ui.scroll_offset = (self.ui.scroll_offset - diff).clamp(0.0, pl.max_scroll);
                } else if rect.bottom() > pl.viewport_rect.bottom() {
                    let diff = rect.bottom() - pl.viewport_rect.bottom();
                    self.ui.scroll_offset = (self.ui.scroll_offset + diff).clamp(0.0, pl.max_scroll);
                }
            }
        }
    }

    fn set_explorer_focus(
        exp: &mut ExplorerState,
        focus_idx: Option<usize>,
        panel_layout: Option<&PanelLayout>,
    ) {
        exp.focus_idx = focus_idx;
        if let (Some(idx), Some(pl)) = (focus_idx, panel_layout) {
            if let Some(rect) = pl.item_rects.get(idx) {
                if rect.y < pl.viewport_rect.y {
                    let diff = pl.viewport_rect.y - rect.y;
                    exp.scroll_offset = (exp.scroll_offset - diff).clamp(0.0, pl.max_scroll);
                } else if rect.bottom() > pl.viewport_rect.bottom() {
                    let diff = rect.bottom() - pl.viewport_rect.bottom();
                    exp.scroll_offset = (exp.scroll_offset + diff).clamp(0.0, pl.max_scroll);
                }
            }
        }
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(
        lp_mutex_attributes: *const c_void,
        b_initial_owner: i32,
        lp_name: *const u16,
    ) -> *mut c_void;
}

/// RAII single-instance Win32 named mutex guard (`Local\TileDock_Guardian` / `Local\TileDock_Worker`).
struct SingleInstanceGuard(HANDLE);

impl SingleInstanceGuard {
    fn acquire_named(mutex_name: &str) -> AppResult<Option<Self>> {
        let name = window::to_wide(mutex_name);
        let raw = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if raw.is_null() {
            return Err(AppError::Win32(format!(
                "CreateMutexW('{mutex_name}') returned null handle"
            )));
        }
        let handle = HANDLE(raw);
        let already_exists = unsafe { GetLastError() == ERROR_ALREADY_EXISTS };
        if already_exists {
            unsafe {
                let _ = CloseHandle(handle);
            }
            return Ok(None);
        }
        Ok(Some(Self(handle)))
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// RAII COM apartment initialization guard.
struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        let hr = unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
        };
        Self(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Per-bar runtime window state aligned 1-to-1 with `AppConfig::bars`.
struct BarWindowEntry {
    window: LayeredWindow,
    monitor: MonitorInfo,
    layout: DockLayout,
    tracking_leave: bool,
}

struct AppRuntime {
    start_instant: Instant,
    user_data: isize,
    config: AppConfig,
    config_read_only: bool,
    monitors: Vec<MonitorInfo>,
    bars: Vec<BarWindowEntry>,
    panel_layout: Option<PanelLayout>,
    preview_layout: Option<PreviewLayout>,
    controller: InteractionController,
    renderer: Renderer,
    icons: IconCache,
    media: MediaEngine,
    icon_manager: DesktopIconManager,
    host_window: LayeredWindow,
    panel_window: LayeredWindow,
    preview_window: LayeredWindow,
    tray: Option<TrayIcon>,
    tray_retry_failures: u32,
    taskbar_created_msg: u32,
    wts_registered: bool,
    last_desktop_host: Option<isize>,
    display_debounce_re_add_tray: bool,
    present_retry_needed: bool,
    poll_timer_active: bool,
    preview_visible: bool,
    preview_watchdog_active: bool,
    modal_open: Arc<AtomicBool>,
    panel_tracking_leave: bool,
    preview_tracking_leave: bool,
}

impl AppRuntime {
    fn is_modal_open(&self) -> bool {
        self.modal_open.load(Ordering::SeqCst) || menu::is_modal_active()
    }

    /// Reconciles `controller.modal_menu_open` with the authoritative atomic `modal_open` flag
    /// (self-healing if `ModalMenuFlagGuard` cleared `modal_open` while `RefCell` was borrowed).
    fn sync_modal_state(&mut self) -> bool {
        let open = self.is_modal_open();
        if !open && self.controller.modal_menu_open {
            self.controller.set_modal_menu_open(false);
        }
        open
    }

    fn set_modal_menu_open(&mut self, open: bool) {
        self.modal_open.store(open, Ordering::SeqCst);
        self.controller.set_modal_menu_open(open);
    }

    /// Closes any open hover panel / hover preview and clears dock hover state before opening
    /// a dock bar, dock tile, or tray context menu so no panel ever fights with the popup menu.
    fn prepare_for_dock_or_tray_menu(&mut self) {
        self.stop_hover_preview();
        let close_actions = self.controller.close_panel();
        self.execute_actions(close_actions);
        let mut dock_dirty = false;
        if self.controller.ui.hovered_bar_idx.take().is_some() {
            dock_dirty = true;
        }
        if self.controller.ui.hovered_dock_hit.take().is_some() {
            dock_dirty = true;
        }
        if self.controller.ui.hovered_tile.take().is_some() {
            dock_dirty = true;
        }
        if self.controller.ui.hovered_add_category {
            self.controller.ui.hovered_add_category = false;
            dock_dirty = true;
        }
        if dock_dirty {
            self.repaint_all_bars();
        }
        self.set_modal_menu_open(true);
    }

    /// Stops any hover preview and suppresses background dock/panel input before opening
    /// a context menu or dialog owned by the currently open panel.
    fn prepare_for_panel_menu(&mut self) {
        self.stop_hover_preview();
        self.set_modal_menu_open(true);
    }

    fn now_ms(&self) -> u64 {
        self.start_instant.elapsed().as_millis() as u64
    }

    fn primary_monitor(&self) -> MonitorInfo {
        desktop_icons::resolve_monitor(&self.monitors, None)
    }

    fn bar_idx_for_hwnd(&self, hwnd: HWND) -> Option<usize> {
        let raw = hwnd.0 as isize;
        self.bars.iter().position(|b| b.window.hwnd_raw() == raw)
    }

    fn active_panel_monitor(&self) -> MonitorInfo {
        if let Some(bar_idx) = self.controller.ui.mode.active_bar() {
            if let Some(entry) = self.bars.get(bar_idx) {
                return entry.monitor.clone();
            }
        }
        self.primary_monitor()
    }

    fn max_dpi_scale(&self) -> f32 {
        self.monitors
            .iter()
            .map(|m| m.dpi_scale())
            .fold(1.0f32, f32::max)
    }

    fn preview_icon_px(&self) -> u32 {
        layout::preview_icon_px(self.max_dpi_scale())
    }

    fn panel_icon_px(&self) -> u32 {
        layout::item_icon_px(self.max_dpi_scale())
    }

    fn dock_layouts_snapshot(&self) -> Vec<DockLayout> {
        self.bars.iter().map(|b| b.layout.clone()).collect()
    }

    /// Ensures `self.bars` matches `self.config.bars` 1-to-1, creating or destroying Win32 dock windows cleanly.
    fn sync_bar_windows(&mut self) {
        let desktop_host = desktop_icons::find_desktop_host_hwnd();
        if desktop_host.is_some() {
            self.last_desktop_host = desktop_host;
        }

        while self.bars.len() > self.config.bars.len() {
            if let Some(removed) = self.bars.pop() {
                removed.window.destroy();
            }
        }

        while self.bars.len() < self.config.bars.len() {
            let idx = self.bars.len();
            let bar_cfg = &self.config.bars[idx];
            let monitor =
                desktop_icons::resolve_monitor(&self.monitors, bar_cfg.monitor_name.as_deref());
            let scroll = self.controller.ui.bar_scroll_offset(idx);
            let drag = self
                .controller
                .ui
                .dragging_bar
                .as_ref()
                .filter(|d| d.bar_idx == idx);
            let dock_layout = layout::compute_dock_layout(bar_cfg, &monitor, scroll, drag);
            match LayeredWindow::create_dock(self.user_data) {
                Ok(win) => {
                    if let Some(host) = desktop_host {
                        win.attach_to_desktop_owner(Some(host));
                    }
                    self.bars.push(BarWindowEntry {
                        window: win,
                        monitor,
                        layout: dock_layout,
                        tracking_leave: false,
                    });
                }
                Err(err) => {
                    config::append_event_log(
                        "window",
                        &format!("Failed to create dock bar {idx}: {err}"),
                    );
                    break;
                }
            }
        }

        // Refresh monitor assignments for all existing bars.
        for (idx, entry) in self.bars.iter_mut().enumerate() {
            if let Some(bar_cfg) = self.config.bars.get(idx) {
                entry.monitor = desktop_icons::resolve_monitor(
                    &self.monitors,
                    bar_cfg.monitor_name.as_deref(),
                );
            }
        }
    }

    fn recompute_bar_layout(&mut self, bar_idx: usize) {
        let (Some(bar_cfg), Some(entry)) =
            (self.config.bars.get(bar_idx), self.bars.get_mut(bar_idx))
        else {
            return;
        };
        entry.monitor =
            desktop_icons::resolve_monitor(&self.monitors, bar_cfg.monitor_name.as_deref());
        let scroll = self.controller.ui.bar_scroll_offset(bar_idx);
        let drag = self
            .controller
            .ui
            .dragging_bar
            .as_ref()
            .filter(|d| d.bar_idx == bar_idx);
        let dl = layout::compute_dock_layout(bar_cfg, &entry.monitor, scroll, drag);
        self.controller
            .ui
            .set_bar_scroll_offset(bar_idx, dl.tile_scroll_offset);
        entry.layout = dl;
    }

    fn recompute_all_layouts(&mut self) {
        self.sync_bar_windows();
        for idx in 0..self.bars.len() {
            self.recompute_bar_layout(idx);
        }
        self.recompute_panel_layout();
    }

    fn recompute_panel_layout(&mut self) {
        if let Some((bar_idx, cat_idx)) = self.controller.ui.mode.active_target() {
            if let (Some(bar_cfg), Some(bar_entry)) =
                (self.config.bars.get(bar_idx), self.bars.get(bar_idx))
            {
                if let Some(cat) = bar_cfg.categories.get(cat_idx) {
                    let mut pl = layout::compute_panel_layout_for_state(
                        cat,
                        &bar_entry.layout,
                        cat_idx,
                        bar_cfg.dock_edge,
                        &bar_entry.monitor,
                        &self.controller.ui,
                    );
                    let mut clamped = false;
                    if self.controller.ui.media_viewer.is_none() {
                        if let Some(exp) = &mut self.controller.ui.explorer {
                            if exp.scroll_offset > pl.max_scroll {
                                exp.scroll_offset = pl.max_scroll;
                                clamped = true;
                            }
                        } else if self.controller.ui.scroll_offset > pl.max_scroll {
                            self.controller.ui.scroll_offset = pl.max_scroll;
                            clamped = true;
                        }
                    }
                    if clamped {
                        pl = layout::compute_panel_layout_for_state(
                            cat,
                            &bar_entry.layout,
                            cat_idx,
                            bar_cfg.dock_edge,
                            &bar_entry.monitor,
                            &self.controller.ui,
                        );
                    }
                    self.panel_layout = Some(pl);
                    return;
                }
            }
        }
        self.panel_layout = None;
    }

    fn repaint_bar(&mut self, bar_idx: usize) {
        self.recompute_bar_layout(bar_idx);
        let (Some(bar_cfg), Some(entry)) =
            (self.config.bars.get(bar_idx), self.bars.get(bar_idx))
        else {
            return;
        };
        let surface = self.renderer.render_dock(
            bar_cfg,
            &entry.layout,
            &self.controller.ui,
            bar_idx,
            &self.icons,
            entry.monitor.dpi_scale(),
        );
        let pos = (
            entry.layout.screen_rect.left,
            entry.layout.screen_rect.top,
        );
        if let Err(err) = entry.window.present(&surface, pos) {
            config::append_event_log(
                "render",
                &format!("UpdateLayeredWindow failed for bar {bar_idx}: {err}"),
            );
            self.present_retry_needed = true;
        }
    }

    fn repaint_all_bars(&mut self) {
        self.sync_bar_windows();
        for idx in 0..self.bars.len() {
            self.repaint_bar(idx);
        }
    }

    fn repaint_panel(&mut self) {
        self.recompute_panel_layout();
        let Some((bar_idx, cat_idx)) = self.controller.ui.mode.active_target() else {
            return;
        };
        let Some(cat) = self
            .config
            .bars
            .get(bar_idx)
            .and_then(|b| b.categories.get(cat_idx))
        else {
            return;
        };
        let Some(pl) = &self.panel_layout else {
            return;
        };
        let scale = self
            .bars
            .get(bar_idx)
            .map_or(1.0, |b| b.monitor.dpi_scale());
        let media_frame = if self.controller.ui.media_viewer.is_some() {
            self.media.current_viewer_frame()
        } else {
            None
        };
        let surface = self.renderer.render_panel(
            cat,
            pl,
            &self.controller.ui,
            &self.icons,
            media_frame.as_ref(),
            scale,
        );
        let pos = (pl.screen_rect.left, pl.screen_rect.top);
        if let Err(err) = self.panel_window.present(&surface, pos) {
            config::append_event_log(
                "render",
                &format!("UpdateLayeredWindow failed for panel: {err}"),
            );
            self.present_retry_needed = true;
        }
    }

    /// Refreshes hover-enlarge / muted hover-play video preview window based on current hovered item.
    fn sync_hover_preview(&mut self) {
        if self.controller.ui.edit_mode
            || self.controller.ui.media_viewer.is_some()
            || self.controller.ui.dragging_item.is_some()
            || self.is_modal_open()
        {
            self.stop_hover_preview();
            return;
        }

        let Some((bar_idx, cat_idx)) = self.controller.ui.mode.active_target() else {
            self.stop_hover_preview();
            return;
        };
        let Some(pl) = &self.panel_layout else {
            self.stop_hover_preview();
            return;
        };
        let scale = self
            .bars
            .get(bar_idx)
            .map_or(1.0, |b| b.monitor.dpi_scale());

        let hovered_media: Option<(PathBuf, String, ItemKind, Rect)> =
            if let Some(exp) = &self.controller.ui.explorer {
                exp.hovered_idx.and_then(|idx| {
                    let entry = exp.entries.get(idx)?;
                    if entry.is_dir || !entry.kind.is_media() {
                        return None;
                    }
                    let r = pl.item_rects.get(idx)?;
                    let sr = Rect::new(
                        pl.screen_rect.left as f32 + r.x * scale,
                        pl.screen_rect.top as f32 + r.y * scale,
                        r.w * scale,
                        r.h * scale,
                    );
                    Some((entry.path.clone(), entry.name.clone(), entry.kind, sr))
                })
            } else {
                self.controller.ui.hovered_item.and_then(|idx| {
                    let item = self
                        .config
                        .bars
                        .get(bar_idx)?
                        .categories
                        .get(cat_idx)?
                        .items
                        .get(idx)?;
                    if !item.kind.is_media() {
                        return None;
                    }
                    let r = pl.item_rects.get(idx)?;
                    let sr = Rect::new(
                        pl.screen_rect.left as f32 + r.x * scale,
                        pl.screen_rect.top as f32 + r.y * scale,
                        r.w * scale,
                        r.h * scale,
                    );
                    Some((item.path.clone(), item.label.clone(), item.kind, sr))
                })
            };

        let Some((path, label, kind, item_screen_rect)) = hovered_media else {
            self.stop_hover_preview();
            return;
        };

        // Already previewing this exact path — just refresh item rect without restarting playback.
        if let Some(existing) = &mut self.controller.ui.hover_preview {
            if existing.path == path {
                existing.item_screen_rect = item_screen_rect;
                return;
            }
        }

        // Start new hover preview (always muted by default; click preview to unmute!).
        self.controller.ui.hover_preview = Some(HoverPreviewState {
            path: path.clone(),
            label,
            kind,
            item_screen_rect,
            muted: true,
        });
        let max_phys_px = ((HOVER_PREVIEW_MAX_PX as f32) * scale).round().max(180.0) as u32;
        self.media.start_preview(&path, kind, max_phys_px, true);
        self.repaint_hover_preview();
    }

    fn repaint_hover_preview(&mut self) {
        if self.is_modal_open() {
            self.preview_window.hide();
            self.preview_visible = false;
            self.set_preview_watchdog(false);
            self.preview_layout = None;
            return;
        }
        let Some(preview) = self.controller.ui.hover_preview.clone() else {
            self.preview_window.hide();
            self.preview_visible = false;
            self.set_preview_watchdog(false);
            self.preview_layout = None;
            return;
        };
        let Some(pl) = &self.panel_layout else {
            self.stop_hover_preview();
            return;
        };
        let monitor = self.active_panel_monitor();
        let frame = self.media.current_preview_frame();
        let media_dims = frame
            .as_ref()
            .map(|f| f.source_dims)
            .unwrap_or((320, 220));
        let layout = layout::compute_preview_layout(
            preview.item_screen_rect,
            pl.screen_rect,
            media_dims,
            &monitor,
        );
        let surface = self
            .renderer
            .render_hover_preview(&preview, frame.as_ref(), &layout);
        let pos = (layout.screen_rect.left, layout.screen_rect.top);
        self.preview_layout = Some(layout);
        if let Err(err) = self.preview_window.present(&surface, pos) {
            config::append_event_log(
                "render",
                &format!("UpdateLayeredWindow failed for preview: {err}"),
            );
            self.present_retry_needed = true;
            return;
        }
        // Only issue ShowWindow/SetWindowPos when transitioning hidden -> visible (zero 24fps SWP_FRAMECHANGED churn).
        if !self.preview_visible || !self.preview_window.is_visible() {
            self.preview_window.show_no_activate(true);
            self.preview_visible = true;
            self.set_preview_watchdog(true);
        }
    }

    fn stop_hover_preview(&mut self) {
        self.controller.ui.hover_preview = None;
        self.media.stop_preview();
        if self.preview_visible || self.preview_window.is_visible() {
            self.preview_window.hide();
        }
        self.preview_visible = false;
        self.set_preview_watchdog(false);
        self.preview_layout = None;
        self.preview_tracking_leave = false;
    }

    fn set_preview_watchdog(&mut self, enable: bool) {
        if enable && !self.preview_watchdog_active {
            window::set_timer(
                self.host_window.hwnd_raw(),
                TIMER_PREVIEW_WATCHDOG,
                PREVIEW_WATCHDOG_INTERVAL_MS,
            );
            self.preview_watchdog_active = true;
        } else if !enable && self.preview_watchdog_active {
            window::kill_timer(self.host_window.hwnd_raw(), TIMER_PREVIEW_WATCHDOG);
            self.preview_watchdog_active = false;
        }
    }

    /// Lightweight watchdog active ONLY while `preview_window` is visible (including `Locked` mode):
    /// checks `WindowFromPoint` so a topmost preview can NEVER remain stuck over another application.
    fn check_preview_watchdog(&mut self) {
        if !self.preview_visible || self.controller.ui.hover_preview.is_none() || self.is_modal_open() {
            self.stop_hover_preview();
            return;
        }
        let Some((cx, cy)) = window::get_cursor_screen_pos() else {
            self.stop_hover_preview();
            return;
        };
        let hwnd_under = window::window_from_point(cx, cy);
        let over_panel = hwnd_under == self.panel_window.hwnd_raw()
            && self
                .panel_layout
                .as_ref()
                .is_some_and(|pl| pl.screen_rect.contains(cx, cy));
        let over_preview = hwnd_under == self.preview_window.hwnd_raw()
            && self.preview_layout.as_ref().is_some_and(|pr| {
                pr.screen_rect
                    .to_rect()
                    .inflate(14.0)
                    .contains(Point::new(cx as f32, cy as f32))
            });
        if !over_panel && !over_preview {
            self.stop_hover_preview();
        }
    }

    fn start_active_media_viewer(&mut self) {
        let Some(mv) = self.controller.ui.media_viewer.clone() else {
            self.media.stop_viewer();
            return;
        };
        let Some(item) = mv.current() else {
            self.media.stop_viewer();
            return;
        };
        self.recompute_panel_layout();
        let monitor = self.active_panel_monitor();
        let scale = monitor.dpi_scale();
        let (max_w, max_h) = self
            .panel_layout
            .as_ref()
            .and_then(|pl| pl.media_stage_rect)
            .map(|r| {
                (
                    (r.w * scale).round().max(240.0) as u32,
                    (r.h * scale).round().max(180.0) as u32,
                )
            })
            .unwrap_or((
                (680.0 * scale).round() as u32,
                (440.0 * scale).round() as u32,
            ));
        self.media
            .start_viewer(&item.path, item.kind, max_w, max_h, mv.muted);
    }

    fn set_poll_timer(&mut self, enable: bool) {
        if enable && !self.poll_timer_active {
            window::set_timer(
                self.host_window.hwnd_raw(),
                TIMER_HOVER_POLL,
                POLL_TIMER_INTERVAL_MS,
            );
            self.poll_timer_active = true;
        } else if !enable && self.poll_timer_active {
            window::kill_timer(self.host_window.hwnd_raw(), TIMER_HOVER_POLL);
            self.poll_timer_active = false;
        }
    }

    fn save_config_silent(&mut self) {
        if self.config_read_only {
            config::append_event_log(
                "config",
                "Skipped saving config.json while running in read-only fallback mode",
            );
            return;
        }
        if let Err(err) = config::save_config(&self.config) {
            config::append_event_log("config", &format!("Failed to save config.json: {err}"));
            self.controller.ui.status_banner = Some(format!("Failed to save config: {err}"));
        }
    }

    /// Collects all unique monitors whose bar has `hide_monitor_icons == true`.
    fn target_icon_mask_monitors(&self) -> Vec<MonitorInfo> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for bar in &self.config.bars {
            if bar.hide_monitor_icons {
                let mon =
                    desktop_icons::resolve_monitor(&self.monitors, bar.monitor_name.as_deref());
                if seen.insert(mon.name.to_ascii_lowercase()) {
                    out.push(mon);
                }
            }
        }
        out
    }

    fn any_bar_hides_icons(&self) -> bool {
        self.config.bars.iter().any(|b| b.hide_monitor_icons)
    }

    /// Applies or refreshes the per-icon categorized desktop mask across all target monitors.
    fn refresh_icon_mask(&mut self, force: bool) {
        if !self.icon_manager.is_desktop_available() {
            return;
        }
        let target_monitors = self.target_icon_mask_monitors();
        if target_monitors.is_empty() {
            if self.icon_manager.is_stashed() || self.icon_manager.backup_path().exists() {
                let _ = self.icon_manager.restore_main_monitor_icons();
            }
            return;
        }
        let names = catalog::categorized_desktop_names(&self.config);
        if force {
            let _ = self
                .icon_manager
                .apply_categorized_icon_mask(&target_monitors, &names);
        } else {
            let _ = self
                .icon_manager
                .refresh_categorized_mask_if_changed(&target_monitors, &names);
        }
    }

    fn create_and_open_category(&mut self, bar_idx: usize, name: String) {
        let Some(new_idx) = catalog::add_category_in_bar(&mut self.config, bar_idx, name) else {
            return;
        };
        self.save_config_silent();
        self.recompute_all_layouts();
        self.repaint_bar(bar_idx);
        let mut actions = Vec::new();
        self.controller
            .open_locked(bar_idx, new_idx, &self.config, &mut actions);
        self.execute_actions(actions);
    }

    fn add_bar_on_monitor(&mut self, monitor_name: String) {
        let short = monitor_name.trim_start_matches("\\\\.\\");
        let bar_name = format!("{short} Bar");
        let new_bar_idx =
            catalog::add_bar(&mut self.config, bar_name, Some(monitor_name), DockEdge::Top);
        // Seed a helpful starter category so the new bar is immediately interactive.
        let _ = catalog::add_category_in_bar(&mut self.config, new_bar_idx, "Shortcuts");
        // Keep new bars unlocked initially? No, locked by default; user can unlock via bar menu!
        self.save_config_silent();
        self.sync_bar_windows();
        self.repaint_all_bars();
        if let Some(entry) = self.bars.get(new_bar_idx) {
            entry.window.show_no_activate(false);
        }
    }

    fn add_paths_to_category(&mut self, bar_idx: usize, cat_idx: usize, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let mut added = 0usize;
        for path in paths {
            if catalog::add_path_in_bar(&mut self.config, bar_idx, cat_idx, path).is_some() {
                added += 1;
            }
        }
        if added > 0 {
            self.save_config_silent();
            self.refresh_icon_mask(true);
            self.icons.prefetch_config(
                &self.config,
                self.preview_icon_px(),
                self.panel_icon_px(),
            );
            self.repaint_bar(bar_idx);
            if self.controller.ui.mode.active_target() == Some((bar_idx, cat_idx)) {
                self.repaint_panel();
            }
        }
    }

    fn open_explorer_dir(&mut self, bar_idx: usize, category_idx: usize, dir: PathBuf) {
        let (entries, err) = match catalog::list_directory_entries(&dir) {
            Ok(list) => {
                self.icons.prefetch_entries(&list, self.panel_icon_px());
                (list, None)
            }
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        let actions = self
            .controller
            .enter_explorer(bar_idx, category_idx, dir, entries, err);
        self.execute_actions(actions);
    }

    fn navigate_explorer_dir(&mut self, dir: PathBuf, record_history: bool) {
        let (entries, err) = match catalog::list_directory_entries(&dir) {
            Ok(list) => {
                self.icons.prefetch_entries(&list, self.panel_icon_px());
                (list, None)
            }
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        let actions = if record_history {
            self.controller.navigate_explorer_to(dir, entries, err)
        } else {
            self.controller.set_explorer_entries(entries, err)
        };
        self.execute_actions(actions);
    }

    fn scroll_dock_bar(&mut self, bar_idx: usize, delta_px: f32) {
        let Some(entry) = self.bars.get(bar_idx) else {
            return;
        };
        let max_scroll = entry.layout.max_tile_scroll;
        if max_scroll <= 0.0 {
            return;
        }
        let cur = self.controller.ui.bar_scroll_offset(bar_idx);
        let next = (cur + delta_px).clamp(0.0, max_scroll);
        if (next - cur).abs() > 0.1 {
            self.controller.ui.set_bar_scroll_offset(bar_idx, next);
            self.repaint_bar(bar_idx);
            if self.controller.ui.mode.active_bar() == Some(bar_idx) {
                self.repaint_panel();
            }
        }
    }

    fn execute_actions(&mut self, actions: Vec<AppAction>) {
        let mut repaint_all_docks = false;
        let mut repaint_docks: Vec<usize> = Vec::new();
        let mut need_panel = false;
        let mut show_hover = false;
        let mut show_locked = false;
        let mut hide_panel = false;
        let mut sync_preview = false;
        let mut stop_preview = false;
        let mut start_viewer = false;
        let mut stop_viewer = false;

        for action in actions {
            match action {
                AppAction::RepaintAllDocks => repaint_all_docks = true,
                AppAction::RepaintDock(b) => repaint_docks.push(b),
                AppAction::RepaintPanel => need_panel = true,
                AppAction::ShowPanelHover => {
                    show_hover = true;
                    need_panel = true;
                }
                AppAction::ShowPanelLocked => {
                    show_locked = true;
                    need_panel = true;
                }
                AppAction::HidePanel => hide_panel = true,
                AppAction::SyncHoverPreview => sync_preview = true,
                AppAction::StopHoverPreview => stop_preview = true,
                AppAction::SetPollTimer(on) => self.set_poll_timer(on),
                AppAction::StartMediaViewer => {
                    start_viewer = true;
                    stop_preview = true;
                    need_panel = true;
                }
                AppAction::StopMediaViewer => stop_viewer = true,
                AppAction::MediaViewerSetPaused(p) => self.media.set_viewer_paused(p),
                AppAction::MediaViewerSetMuted(m) => self.media.set_viewer_muted(m),
                AppAction::MediaViewerOpenExternal(path) => {
                    if let Err(err) = launcher::open_path_external(&path) {
                        self.controller.ui.status_banner =
                            Some(format!("Could not open externally: {err}"));
                        repaint_all_docks = true;
                    }
                }
                AppAction::LaunchItem {
                    bar_idx,
                    category_idx,
                    item_idx,
                } => {
                    if let Some(item) = self
                        .config
                        .bar(bar_idx)
                        .and_then(|b| b.categories.get(category_idx))
                        .and_then(|c| c.items.get(item_idx))
                        .cloned()
                    {
                        if let Err(err) = launcher::launch_item(&item) {
                            self.controller.ui.status_banner =
                                Some(format!("Could not open '{}': {err}", item.label));
                            repaint_all_docks = true;
                        } else {
                            self.controller.ui.status_banner = None;
                        }
                    }
                }
                AppAction::OpenExplorer {
                    bar_idx,
                    category_idx,
                    dir,
                } => {
                    let (entries, err) = match catalog::list_directory_entries(&dir) {
                        Ok(list) => {
                            self.icons.prefetch_entries(&list, self.panel_icon_px());
                            (list, None)
                        }
                        Err(e) => (Vec::new(), Some(e.to_string())),
                    };
                    let _ =
                        self.controller
                            .enter_explorer(bar_idx, category_idx, dir, entries, err);
                    self.set_poll_timer(false);
                    stop_preview = true;
                    show_locked = true;
                    repaint_all_docks = true;
                    need_panel = true;
                }
                AppAction::ExplorerNavigateDir {
                    dir,
                    record_history,
                } => {
                    let (entries, err) = match catalog::list_directory_entries(&dir) {
                        Ok(list) => {
                            self.icons.prefetch_entries(&list, self.panel_icon_px());
                            (list, None)
                        }
                        Err(e) => (Vec::new(), Some(e.to_string())),
                    };
                    if record_history {
                        let _ = self.controller.navigate_explorer_to(dir, entries, err);
                    } else {
                        let _ = self.controller.set_explorer_entries(entries, err);
                    }
                    stop_preview = true;
                    need_panel = true;
                }
                AppAction::ExplorerOpenInShell { dir } => {
                    if let Err(err) = launcher::open_path_external(&dir) {
                        self.controller.ui.status_banner =
                            Some(format!("Could not open Explorer: {err}"));
                        repaint_all_docks = true;
                    } else {
                        self.controller.ui.status_banner = None;
                    }
                }
                AppAction::LaunchExplorerEntry { entry } => {
                    let item = TileItem {
                        id: String::new(),
                        label: entry.name.clone(),
                        path: entry.path,
                        kind: entry.kind,
                    };
                    if let Err(err) = launcher::launch_item(&item) {
                        self.controller.ui.status_banner =
                            Some(format!("Could not open '{}': {err}", item.label));
                        repaint_all_docks = true;
                    } else {
                        self.controller.ui.status_banner = None;
                    }
                }
                AppAction::ReorderItem {
                    bar_idx,
                    category_idx,
                    from_idx,
                    to_idx,
                } => {
                    if catalog::reorder_item_in_bar(
                        &mut self.config,
                        bar_idx,
                        category_idx,
                        from_idx,
                        to_idx,
                    ) {
                        self.controller.sync_after_items_changed(&self.config);
                        self.save_config_silent();
                        repaint_docks.push(bar_idx);
                        need_panel = true;
                    }
                }
                AppAction::MoveItemAcrossBars {
                    from_bar,
                    from_category,
                    item_idx,
                    to_bar,
                    to_category,
                } => {
                    if catalog::move_item_across_bars(
                        &mut self.config,
                        from_bar,
                        from_category,
                        item_idx,
                        to_bar,
                        to_category,
                    )
                    .is_some()
                    {
                        self.controller.sync_after_items_changed(&self.config);
                        self.save_config_silent();
                        repaint_all_docks = true;
                        need_panel = true;
                    }
                }
                AppAction::ReorderCategory {
                    bar_idx,
                    from_idx,
                    to_idx,
                } => {
                    if catalog::reorder_category_in_bar(
                        &mut self.config,
                        bar_idx,
                        from_idx,
                        to_idx,
                    ) {
                        self.controller
                            .sync_after_category_reorder(bar_idx, from_idx, to_idx);
                        self.save_config_silent();
                        repaint_docks.push(bar_idx);
                        if self.controller.ui.mode.is_open() {
                            need_panel = true;
                        }
                    }
                }
            }
        }

        if stop_viewer {
            self.media.stop_viewer();
        }
        if stop_preview || hide_panel {
            self.stop_hover_preview();
        }
        if hide_panel {
            self.panel_window.hide();
            self.panel_layout = None;
            self.panel_tracking_leave = false;
        }
        if repaint_all_docks {
            self.repaint_all_bars();
        } else {
            repaint_docks.sort_unstable();
            repaint_docks.dedup();
            for b in repaint_docks {
                self.repaint_bar(b);
            }
        }
        if start_viewer {
            self.start_active_media_viewer();
        }
        if need_panel && self.controller.ui.mode.is_open() {
            self.repaint_panel();
            if !self.is_modal_open() {
                if show_locked {
                    self.panel_window.show_and_focus();
                } else if show_hover {
                    self.panel_window.show_no_activate(true);
                }
            }
        }
        if sync_preview && !stop_preview && !hide_panel && !self.is_modal_open() {
            self.sync_hover_preview();
        }
    }

    fn handle_drop_files_on_dock(
        &mut self,
        bar_idx: usize,
        paths: Vec<PathBuf>,
        client_pt: (i32, i32),
    ) {
        let Some(bar_cfg) = self.config.bars.get(bar_idx) else {
            return;
        };
        if paths.is_empty() || bar_cfg.categories.is_empty() {
            return;
        }
        let Some(entry) = self.bars.get(bar_idx) else {
            return;
        };
        let scale = entry.monitor.dpi_scale();
        let logical = Point::new(client_pt.0 as f32 / scale, client_pt.1 as f32 / scale);
        let cat_idx = match layout::hit_test_dock(&entry.layout, logical) {
            DockHit::Tile(i) if i < bar_cfg.categories.len() => i,
            _ => entry
                .layout
                .tile_rects
                .iter()
                .enumerate()
                .min_by(|(_, a), (_, b)| {
                    let ca = a.center();
                    let cb = b.center();
                    let da = (ca.x - logical.x).hypot(ca.y - logical.y);
                    let db = (cb.x - logical.x).hypot(cb.y - logical.y);
                    da.total_cmp(&db)
                })
                .map(|(i, _)| i)
                .unwrap_or(0),
        };

        self.add_paths_to_category(bar_idx, cat_idx, paths);
    }

    fn handle_drop_files_on_panel(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let Some((bar_idx, cat_idx)) = self.controller.ui.mode.active_target() else {
            return;
        };
        self.add_paths_to_category(bar_idx, cat_idx, paths);
    }

    fn schedule_display_debounce(&mut self, re_add_tray: bool) {
        self.display_debounce_re_add_tray |= re_add_tray;
        window::set_timer(
            self.host_window.hwnd_raw(),
            TIMER_DISPLAY_DEBOUNCE,
            DISPLAY_DEBOUNCE_MS,
        );
    }

    fn try_ensure_tray(&mut self, reason: &str) {
        if self.tray.is_some() {
            return;
        }
        match TrayIcon::create(self.host_window.hwnd_raw(), WM_APP_TRAY_ICON) {
            Ok(tray) => {
                self.tray = Some(tray);
                self.tray_retry_failures = 0;
                config::append_event_log(
                    "tray",
                    &format!("TrayIcon registered successfully ({reason})"),
                );
            }
            Err(err) => {
                self.tray_retry_failures = self.tray_retry_failures.saturating_add(1);
                if self.tray_retry_failures <= 3 || self.tray_retry_failures % 20 == 0 {
                    config::append_event_log(
                        "tray",
                        &format!(
                            "TrayIcon registration failed ({reason}, attempt {}): {err}",
                            self.tray_retry_failures
                        ),
                    );
                }
            }
        }
    }

    fn handle_display_or_shell_change(&mut self, re_add_tray: bool) {
        self.monitors = desktop_icons::enumerate_monitors();
        let desktop_host = desktop_icons::find_desktop_host_hwnd();
        self.sync_bar_windows();
        // Never detach a bar on transient desktop_host == None; keep existing owner and retry in health check.
        if let Some(host) = desktop_host {
            self.last_desktop_host = Some(host);
            for entry in &self.bars {
                entry.window.attach_to_desktop_owner(Some(host));
            }
        }
        if self.tray.is_none() {
            self.try_ensure_tray("display_or_shell_change");
        } else if re_add_tray {
            if let Some(tray) = &mut self.tray {
                if let Err(err) = tray.re_add() {
                    config::append_event_log("tray", &format!("TrayIcon::re_add failed: {err}"));
                } else {
                    config::append_event_log("tray", "TrayIcon re-added after shell event");
                }
            }
        }
        self.recompute_all_layouts();
        self.refresh_icon_mask(true);
        self.repaint_all_bars();
        for entry in &self.bars {
            entry.window.show_no_activate(false);
        }
        if self.controller.ui.mode.is_open() {
            if let Some(exp) = &self.controller.ui.explorer {
                self.icons
                    .prefetch_entries(&exp.entries, self.panel_icon_px());
            }
            self.repaint_panel();
        }
    }

    /// Periodic 3-second self-healing watchdog:
    /// - Retries `TrayIcon` creation if startup raced Explorer's taskbar.
    /// - Detects `Progman`/`WorkerW` desktop host rebuilds (Win11 24H2 / Explorer restart / wallpaper change)
    ///   and re-anchors every dock bar cleanly.
    /// - Verifies every dock bar HWND is alive, visible, properly owned, and on a valid monitor.
    /// - Retries any failed `UpdateLayeredWindow` (`present()`) calls.
    fn run_health_check(&mut self) {
        if self.tray.is_none() {
            self.try_ensure_tray("health_check");
        }

        let current_monitors = desktop_icons::enumerate_monitors();
        if current_monitors != self.monitors {
            config::append_event_log(
                "self_heal",
                &format!(
                    "Monitor topology changed ({} -> {} monitors); refreshing layouts",
                    self.monitors.len(),
                    current_monitors.len()
                ),
            );
            self.monitors = current_monitors;
            self.recompute_all_layouts();
            self.refresh_icon_mask(true);
            self.repaint_all_bars();
            for entry in &self.bars {
                entry.window.show_no_activate(false);
            }
        }

        let current_host = desktop_icons::find_desktop_host_hwnd();
        let host_changed = current_host.is_some() && current_host != self.last_desktop_host;
        if host_changed {
            config::append_event_log(
                "self_heal",
                &format!(
                    "Desktop host changed ({:?} -> {:?}); re-anchoring {} bar(s)",
                    self.last_desktop_host,
                    current_host,
                    self.bars.len()
                ),
            );
            self.last_desktop_host = current_host;
            for idx in 0..self.bars.len() {
                self.bars[idx].window.attach_to_desktop_owner(current_host);
                self.repaint_bar(idx);
                self.bars[idx].window.show_no_activate(false);
            }
        }

        let mut healed_bars: Vec<usize> = Vec::new();
        for idx in 0..self.bars.len() {
            let is_live = self.bars[idx].window.is_window();
            if !is_live {
                config::append_event_log(
                    "self_heal",
                    &format!("Dock bar {idx} HWND lost; recreating window"),
                );
                if let Ok(new_win) = LayeredWindow::create_dock(self.user_data) {
                    new_win.attach_to_desktop_owner(current_host);
                    self.bars[idx].window = new_win;
                    self.bars[idx].tracking_leave = false;
                    healed_bars.push(idx);
                }
                continue;
            }

            if let Some(host) = current_host {
                if self.bars[idx].window.owner_hwnd_raw() != host {
                    config::append_event_log(
                        "self_heal",
                        &format!("Dock bar {idx} detached from desktop owner; re-attaching"),
                    );
                    self.bars[idx].window.attach_to_desktop_owner(Some(host));
                    healed_bars.push(idx);
                }
            }

            if !self.bars[idx].window.is_visible() {
                config::append_event_log(
                    "self_heal",
                    &format!("Dock bar {idx} was hidden; re-showing and repainting"),
                );
                healed_bars.push(idx);
            }

            let sr = self.bars[idx].layout.screen_rect;
            let on_any_monitor = self.monitors.iter().any(|m| {
                sr.right > m.bounds.left
                    && sr.left < m.bounds.right
                    && sr.bottom > m.bounds.top
                    && sr.top < m.bounds.bottom
            });
            if !on_any_monitor {
                config::append_event_log(
                    "self_heal",
                    &format!("Dock bar {idx} orphaned off-screen ({sr:?}); re-centering on monitor"),
                );
                if let Some(bar_cfg) = self.config.bar_mut(idx) {
                    bar_cfg.position = None;
                }
                healed_bars.push(idx);
            }
        }

        healed_bars.sort_unstable();
        healed_bars.dedup();
        for idx in healed_bars {
            self.repaint_bar(idx);
            if let Some(entry) = self.bars.get(idx) {
                entry.window.show_no_activate(false);
            }
        }

        if self.present_retry_needed {
            self.present_retry_needed = false;
            config::append_event_log("self_heal", "Retrying layered window present after prior error");
            self.repaint_all_bars();
            for entry in &self.bars {
                if !entry.window.is_visible() {
                    entry.window.show_no_activate(false);
                }
            }
            if self.controller.ui.mode.is_open() {
                self.repaint_panel();
            }
        }
    }

    fn handle_tray_command(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::AddBarOnMonitor(mon_name) => {
                self.add_bar_on_monitor(mon_name);
            }
            TrayCommand::NewCategory => {
                // Handled outside RefCell borrow in dispatch_modal_menu.
            }
            TrayCommand::ToggleHideCategorizedIcons => {
                let next = !self.any_bar_hides_icons();
                if let Some(primary) = self.config.primary_bar_mut() {
                    primary.hide_monitor_icons = next;
                }
                if !next {
                    for bar in &mut self.config.bars {
                        bar.hide_monitor_icons = false;
                    }
                    let _ = self.icon_manager.restore_main_monitor_icons();
                } else {
                    self.refresh_icon_mask(true);
                }
                self.controller.ui.status_banner = None;
                self.save_config_silent();
                self.repaint_all_bars();
            }
            TrayCommand::ToggleEditMode => {
                self.controller.ui.edit_mode = !self.controller.ui.edit_mode;
                if self.controller.ui.edit_mode {
                    self.stop_hover_preview();
                }
                self.repaint_all_bars();
                if self.controller.ui.mode.is_open() {
                    self.repaint_panel();
                }
            }
            TrayCommand::ReloadConfig => {
                match config::load_or_create_config() {
                    Ok(mut cfg) => {
                        cfg.normalize_bars();
                        self.config = cfg;
                        self.config_read_only = false;
                        self.controller.ui.status_banner = None;
                        config::append_event_log("config", "Reloaded config.json via tray command");
                        let actions = self.controller.close_panel();
                        self.execute_actions(actions);
                        self.icons.clear();
                        self.icons.prefetch_config(
                            &self.config,
                            self.preview_icon_px(),
                            self.panel_icon_px(),
                        );
                        self.recompute_all_layouts();
                        self.refresh_icon_mask(true);
                        self.repaint_all_bars();
                        for entry in &self.bars {
                            entry.window.show_no_activate(false);
                        }
                    }
                    Err(err) => {
                        config::append_event_log(
                            "config",
                            &format!("ReloadConfig failed: {err}"),
                        );
                        self.controller.ui.status_banner =
                            Some(format!("Config reload failed: {err}"));
                        self.repaint_all_bars();
                    }
                }
            }
            TrayCommand::OpenConfig => {
                let _ = config::open_config_in_editor();
            }
            TrayCommand::OpenConfigFolder => {
                let _ = config::open_config_folder();
            }
            TrayCommand::ToggleAutostart => {
                let next = !config::is_autostart_enabled();
                let _ = config::set_autostart_enabled(next);
            }
            TrayCommand::Exit => {
                config::append_event_log("lifecycle", "User selected Exit from tray menu");
                self.shutdown_cleanup();
                window::post_quit();
            }
        }
    }

    fn shutdown_cleanup(&mut self) {
        self.media.stop_all();
        if self.icon_manager.is_stashed() || self.icon_manager.backup_path().exists() {
            if let Err(err) = self.icon_manager.restore_main_monitor_icons() {
                config::append_event_log(
                    "icon_park",
                    &format!("restore_main_monitor_icons failed on shutdown ({err}); running emergency restore"),
                );
                desktop_icons::emergency_restore_listview_rgn();
            }
        }
        self.set_poll_timer(false);
        self.set_preview_watchdog(false);
        let host_raw = self.host_window.hwnd_raw();
        window::kill_timer(host_raw, TIMER_ICON_MASK_POLL);
        window::kill_timer(host_raw, TIMER_DISPLAY_DEBOUNCE);
        window::kill_timer(host_raw, TIMER_HEALTH_CHECK);
        if self.wts_registered {
            window::unregister_session_notification(host_raw);
            self.wts_registered = false;
        }
        if let Some(tray) = &mut self.tray {
            tray.destroy();
        }
        self.preview_window.destroy();
        self.panel_window.destroy();
        for entry in self.bars.drain(..) {
            entry.window.destroy();
        }
        self.host_window.destroy();
    }

    /// Lists all categories across all bars for "Move to Category" / "Add to Category" submenus.
    fn all_category_targets(&self) -> Vec<(usize, usize, String)> {
        let multi = self.config.bars.len() > 1;
        let mut out = Vec::new();
        for (b_idx, bar) in self.config.bars.iter().enumerate() {
            for (c_idx, cat) in bar.categories.iter().enumerate() {
                let label = if multi {
                    format!("{} · {}", bar.name, cat.name)
                } else {
                    cat.name.clone()
                };
                out.push((b_idx, c_idx, label));
            }
        }
        out
    }
}

/// Snapshot of data needed to show a custom dark-glass popup menu or input dialog
/// outside any `RefCell` borrow (preventing re-entrancy borrow panics).
enum PendingModalMenu {
    Tray {
        monitors: Vec<MonitorInfo>,
        hide_icons: bool,
        edit_mode: bool,
        autostart: bool,
    },
    BarMenu {
        bar_idx: usize,
        bar_locked: bool,
        orientation: BarOrientation,
        hide_monitor_icons: bool,
        edit_mode: bool,
        can_delete: bool,
        monitors: Vec<MonitorInfo>,
        anchor_monitor: MonitorInfo,
    },
    NewCategory {
        bar_idx: usize,
        monitor: MonitorInfo,
    },
    DockTile {
        bar_idx: usize,
        tile_idx: usize,
        cat_count: usize,
        current_name: String,
        edit_mode: bool,
        monitor: MonitorInfo,
    },
    PanelItem {
        bar_idx: usize,
        category_idx: usize,
        item_idx: usize,
        item_count: usize,
        targets: Vec<(usize, usize, String)>,
        monitor: MonitorInfo,
    },
    AddItems {
        owner_hwnd: isize,
        bar_idx: usize,
        category_idx: usize,
        uncategorized: Vec<PathBuf>,
        monitor: MonitorInfo,
    },
    ExplorerEntry {
        entry: ExplorerEntry,
        targets: Vec<(usize, usize, String)>,
        monitor: MonitorInfo,
    },
}

fn build_bar_menu_entries(
    bar_locked: bool,
    orientation: BarOrientation,
    hide_monitor_icons: bool,
    edit_mode: bool,
    can_delete: bool,
    monitors: &[MonitorInfo],
) -> Vec<MenuEntry> {
    let lock_label = if bar_locked {
        "Unlock to Move Bar"
    } else {
        "Lock Bar Position"
    };
    let orient_items = vec![
        MenuEntry::checked(
            CTX_BAR_ORIENT_HORIZ,
            "Horizontal",
            orientation == BarOrientation::Horizontal,
        ),
        MenuEntry::checked(
            CTX_BAR_ORIENT_VERT,
            "Vertical",
            orientation == BarOrientation::Vertical,
        ),
    ];
    let mon_items: Vec<MenuEntry> = monitors
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let role = if m.is_primary { "Primary · " } else { "" };
            let label = format!(
                "{} ({}{}×{})",
                m.short_name(),
                role,
                m.bounds.width(),
                m.bounds.height()
            );
            MenuEntry::action(CTX_BAR_ADD_MON_BASE + i as u32, label)
        })
        .collect();

    vec![
        MenuEntry::action(CTX_BAR_TOGGLE_LOCK, lock_label),
        MenuEntry::submenu("Orientation", orient_items, true),
        MenuEntry::submenu("Add Bar on Monitor", mon_items, !monitors.is_empty()),
        MenuEntry::separator(),
        MenuEntry::action(CTX_BAR_NEW_CATEGORY, "New Category..."),
        MenuEntry::checked(
            CTX_BAR_TOGGLE_HIDE_ICONS,
            "Hide Categorized Icons on This Monitor",
            hide_monitor_icons,
        ),
        MenuEntry::checked(CTX_BAR_TOGGLE_EDIT_MODE, "Sort / Edit Mode", edit_mode),
        MenuEntry::separator(),
        MenuEntry::danger(CTX_BAR_DELETE, "Delete Bar", can_delete),
    ]
}

fn build_dock_tile_menu_entries(
    tile_idx: usize,
    cat_count: usize,
    edit_mode: bool,
) -> Vec<MenuEntry> {
    vec![
        MenuEntry::action(CTX_TILE_OPEN, "Open"),
        MenuEntry::action_enabled(CTX_TILE_MOVE_LEFT, "Move Left", tile_idx > 0),
        MenuEntry::action_enabled(
            CTX_TILE_MOVE_RIGHT,
            "Move Right",
            tile_idx + 1 < cat_count,
        ),
        MenuEntry::separator(),
        MenuEntry::action(CTX_TILE_NEW_CATEGORY, "New Category..."),
        MenuEntry::action(CTX_TILE_RENAME_CATEGORY, "Rename Category..."),
        MenuEntry::danger(CTX_TILE_DELETE_CATEGORY, "Delete Category", true),
        MenuEntry::separator(),
        MenuEntry::checked(CTX_TILE_EDIT_MODE, "Sort / Edit Mode", edit_mode),
        MenuEntry::action(CTX_TILE_OPEN_CONFIG, "Open Config"),
    ]
}

fn build_panel_item_menu_entries(
    bar_idx: usize,
    category_idx: usize,
    item_idx: usize,
    item_count: usize,
    targets: &[(usize, usize, String)],
) -> Vec<MenuEntry> {
    let move_items: Vec<MenuEntry> = targets
        .iter()
        .enumerate()
        .filter(|(_, (b, c, _))| (*b, *c) != (bar_idx, category_idx))
        .map(|(i, (_, _, name))| {
            MenuEntry::action(CTX_ITEM_MOVE_CAT_BASE + i as u32, name.clone())
        })
        .collect();
    let has_other = !move_items.is_empty();

    vec![
        MenuEntry::action(CTX_ITEM_OPEN, "Open"),
        MenuEntry::action(CTX_ITEM_REVEAL, "Open File Location"),
        MenuEntry::separator(),
        MenuEntry::submenu("Move to Category", move_items, has_other),
        MenuEntry::action_enabled(CTX_ITEM_MOVE_EARLIER, "Move Earlier", item_idx > 0),
        MenuEntry::action_enabled(
            CTX_ITEM_MOVE_LATER,
            "Move Later",
            item_idx + 1 < item_count,
        ),
        MenuEntry::separator(),
        MenuEntry::danger(CTX_ITEM_REMOVE, "Remove from Folder", true),
    ]
}

fn build_add_items_menu_entries(uncategorized: &[PathBuf]) -> Vec<MenuEntry> {
    let desktop_items: Vec<MenuEntry> = if uncategorized.is_empty() {
        vec![MenuEntry::action_enabled(
            0,
            "(All Desktop items categorized)",
            false,
        )]
    } else {
        uncategorized
            .iter()
            .take(MAX_DESKTOP_SUBMENU_ITEMS)
            .enumerate()
            .map(|(i, p)| MenuEntry::action(CTX_ADD_DESKTOP_BASE + i as u32, catalog::infer_label(p)))
            .collect()
    };

    vec![
        MenuEntry::action(CTX_ADD_FILES, "Add Files or Shortcuts..."),
        MenuEntry::action(CTX_ADD_FOLDER, "Add Folder..."),
        MenuEntry::submenu("Add from Desktop", desktop_items, true),
        MenuEntry::separator(),
        MenuEntry::action(CTX_ADD_NEW_CATEGORY, "New Category..."),
    ]
}

fn build_explorer_entry_menu_entries(targets: &[(usize, usize, String)]) -> Vec<MenuEntry> {
    let add_items: Vec<MenuEntry> = targets
        .iter()
        .enumerate()
        .map(|(i, (_, _, name))| MenuEntry::action(CTX_EXP_ADD_CAT_BASE + i as u32, name.clone()))
        .collect();

    vec![
        MenuEntry::action(CTX_EXP_OPEN, "Open"),
        MenuEntry::submenu("Add to Category", add_items, !targets.is_empty()),
        MenuEntry::separator(),
        MenuEntry::action(CTX_EXP_REVEAL, "Open File Location"),
    ]
}

/// Shared holder passed via `GWLP_USERDATA` to all TileDock window procedures.
type SharedRuntime = Rc<RefCell<Option<AppRuntime>>>;

unsafe fn runtime_from_hwnd(hwnd: HWND) -> Option<SharedRuntime> {
    let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    if raw == 0 {
        return None;
    }
    let ptr = raw as *const RefCell<Option<AppRuntime>>;
    Rc::increment_strong_count(ptr);
    Some(Rc::from_raw(ptr))
}

/// RAII safety guard guaranteeing the atomic `modal_open` flag is ALWAYS reset to `false` on any
/// exit path (normal return, early return, or panic unwind), even if `SharedRuntime` is borrowed.
pub struct ModalMenuFlagGuard<'a> {
    modal_open: Arc<AtomicBool>,
    shared: Option<&'a SharedRuntime>,
}

impl<'a> ModalMenuFlagGuard<'a> {
    fn new(modal_open: Arc<AtomicBool>, shared: &'a SharedRuntime) -> Self {
        Self {
            modal_open,
            shared: Some(shared),
        }
    }

    #[cfg(test)]
    fn new_atomic_only(modal_open: Arc<AtomicBool>) -> Self {
        Self {
            modal_open,
            shared: None,
        }
    }
}

impl Drop for ModalMenuFlagGuard<'_> {
    fn drop(&mut self) {
        // Unconditionally clear the atomic flag — can NEVER be skipped by try_borrow_mut()!
        self.modal_open.store(false, Ordering::SeqCst);
        if let Some(shared) = self.shared {
            if let Ok(mut guard) = shared.try_borrow_mut() {
                if let Some(rt) = guard.as_mut() {
                    rt.controller.set_modal_menu_open(false);
                }
            }
        }
    }
}

fn dispatch_modal_menu(
    shared: &SharedRuntime,
    modal_open: Arc<AtomicBool>,
    theme: Theme,
    modal: PendingModalMenu,
) {
    let _flag_guard = ModalMenuFlagGuard::new(modal_open, shared);
    let cursor = window::get_cursor_screen_pos().unwrap_or((32, 32));

    match modal {
        PendingModalMenu::Tray {
            monitors,
            hide_icons,
            edit_mode,
            autostart,
        } => {
            // Never hold a RefCell borrow across `show_popup_menu`'s modal Win32 message loop!
            let target_monitor = desktop_icons::monitor_for_point(&monitors, cursor.0, cursor.1);
            let entries =
                crate::tray::build_tray_menu_entries(&monitors, hide_icons, edit_mode, autostart);
            let tray_cmd = menu::show_popup_menu(&theme, cursor, &entries, &target_monitor)
                .and_then(|cmd_id| crate::tray::decode_tray_command(cmd_id, &monitors));
            if tray_cmd == Some(TrayCommand::NewCategory) {
                let mon = desktop_icons::monitor_for_point(&monitors, cursor.0, cursor.1);
                let name_opt = menu::show_input_dialog(
                    &theme,
                    &mon,
                    "New Category",
                    "Category name:",
                    "",
                    "Create",
                );
                if let Ok(mut guard) = shared.try_borrow_mut() {
                    if let Some(rt) = guard.as_mut() {
                        rt.set_modal_menu_open(false);
                        if let Some(name) = name_opt {
                            rt.create_and_open_category(0, name);
                        }
                    }
                }
                return;
            }
            if let Ok(mut guard) = shared.try_borrow_mut() {
                if let Some(rt) = guard.as_mut() {
                    rt.set_modal_menu_open(false);
                    if let Some(cmd) = tray_cmd {
                        rt.handle_tray_command(cmd);
                    }
                }
            }
        }
        PendingModalMenu::BarMenu {
            bar_idx,
            bar_locked,
            orientation,
            hide_monitor_icons,
            edit_mode,
            can_delete,
            monitors,
            anchor_monitor,
        } => {
            let entries = build_bar_menu_entries(
                bar_locked,
                orientation,
                hide_monitor_icons,
                edit_mode,
                can_delete,
                &monitors,
            );
            let cmd = menu::show_popup_menu(&theme, cursor, &entries, &anchor_monitor);
            if cmd == Some(CTX_BAR_NEW_CATEGORY) {
                let name_opt = menu::show_input_dialog(
                    &theme,
                    &anchor_monitor,
                    "New Category",
                    "Category name:",
                    "",
                    "Create",
                );
                if let Ok(mut guard) = shared.try_borrow_mut() {
                    if let Some(rt) = guard.as_mut() {
                        rt.set_modal_menu_open(false);
                        if let Some(name) = name_opt {
                            rt.create_and_open_category(bar_idx, name);
                        }
                    }
                }
                return;
            }
            if let Ok(mut guard) = shared.try_borrow_mut() {
                if let Some(rt) = guard.as_mut() {
                    rt.set_modal_menu_open(false);
                    match cmd {
                        Some(CTX_BAR_TOGGLE_LOCK) => {
                            if let Some(bar) = rt.config.bar_mut(bar_idx) {
                                bar.locked = !bar.locked;
                                rt.save_config_silent();
                                rt.repaint_bar(bar_idx);
                            }
                        }
                        Some(CTX_BAR_ORIENT_HORIZ) => {
                            if let Some(bar) = rt.config.bar_mut(bar_idx) {
                                bar.orientation = BarOrientation::Horizontal;
                                bar.dock_edge = DockEdge::Top;
                                bar.position = None;
                                rt.save_config_silent();
                                let actions = rt.controller.close_panel();
                                rt.execute_actions(actions);
                                rt.repaint_bar(bar_idx);
                            }
                        }
                        Some(CTX_BAR_ORIENT_VERT) => {
                            if let Some(bar) = rt.config.bar_mut(bar_idx) {
                                bar.orientation = BarOrientation::Vertical;
                                bar.dock_edge = DockEdge::Left;
                                bar.position = None;
                                rt.save_config_silent();
                                let actions = rt.controller.close_panel();
                                rt.execute_actions(actions);
                                rt.repaint_bar(bar_idx);
                            }
                        }
                        Some(CTX_BAR_TOGGLE_HIDE_ICONS) => {
                            if let Some(bar) = rt.config.bar_mut(bar_idx) {
                                bar.hide_monitor_icons = !bar.hide_monitor_icons;
                                rt.save_config_silent();
                                rt.refresh_icon_mask(true);
                                rt.repaint_bar(bar_idx);
                            }
                        }
                        Some(CTX_BAR_TOGGLE_EDIT_MODE) => {
                            rt.controller.ui.edit_mode = !rt.controller.ui.edit_mode;
                            if rt.controller.ui.edit_mode {
                                rt.stop_hover_preview();
                            }
                            rt.repaint_all_bars();
                            if rt.controller.ui.mode.is_open() {
                                rt.repaint_panel();
                            }
                        }
                        Some(CTX_BAR_DELETE) => {
                            if catalog::delete_bar(&mut rt.config, bar_idx).is_some() {
                                rt.controller.ui.dragging_bar = None;
                                rt.controller.ui.dragging_tile = None;
                                rt.controller.ui.dragging_item = None;
                                rt.controller.ui.drop_target_tile = None;
                                rt.controller.ui.hovered_bar_idx = None;
                                rt.controller.ui.hovered_dock_hit = None;
                                rt.controller.ui.hovered_tile = None;
                                if bar_idx < rt.controller.ui.bar_scroll_offsets.len() {
                                    rt.controller.ui.bar_scroll_offsets.remove(bar_idx);
                                }
                                let actions = rt.controller.close_panel();
                                rt.execute_actions(actions);
                                rt.save_config_silent();
                                rt.sync_bar_windows();
                                rt.refresh_icon_mask(true);
                                rt.repaint_all_bars();
                            }
                        }
                        Some(c) if c >= CTX_BAR_ADD_MON_BASE => {
                            let mon_idx = (c - CTX_BAR_ADD_MON_BASE) as usize;
                            if let Some(m) = monitors.get(mon_idx) {
                                rt.add_bar_on_monitor(m.name.clone());
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        PendingModalMenu::NewCategory { bar_idx, monitor } => {
            let name_opt = menu::show_input_dialog(
                &theme,
                &monitor,
                "New Category",
                "Category name:",
                "",
                "Create",
            );
            if let Ok(mut guard) = shared.try_borrow_mut() {
                if let Some(rt) = guard.as_mut() {
                    rt.set_modal_menu_open(false);
                    if let Some(name) = name_opt {
                        rt.create_and_open_category(bar_idx, name);
                    }
                }
            }
        }
        PendingModalMenu::DockTile {
            bar_idx,
            tile_idx,
            cat_count,
            current_name,
            edit_mode,
            monitor,
        } => {
            let entries = build_dock_tile_menu_entries(tile_idx, cat_count, edit_mode);
            let cmd = menu::show_popup_menu(&theme, cursor, &entries, &monitor);
            match cmd {
                Some(CTX_TILE_NEW_CATEGORY) => {
                    let name_opt = menu::show_input_dialog(
                        &theme,
                        &monitor,
                        "New Category",
                        "Category name:",
                        "",
                        "Create",
                    );
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.set_modal_menu_open(false);
                            if let Some(name) = name_opt {
                                rt.create_and_open_category(bar_idx, name);
                            }
                        }
                    }
                    return;
                }
                Some(CTX_TILE_RENAME_CATEGORY) => {
                    let name_opt = menu::show_input_dialog(
                        &theme,
                        &monitor,
                        "Rename Category",
                        "Category name:",
                        &current_name,
                        "Rename",
                    );
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.set_modal_menu_open(false);
                            if let Some(new_name) = name_opt {
                                if catalog::rename_category_in_bar(
                                    &mut rt.config,
                                    bar_idx,
                                    tile_idx,
                                    new_name,
                                ) {
                                    rt.save_config_silent();
                                    rt.repaint_bar(bar_idx);
                                    if rt.controller.ui.mode.is_open() {
                                        rt.repaint_panel();
                                    }
                                }
                            }
                        }
                    }
                    return;
                }
                _ => {}
            }
            if let Ok(mut guard) = shared.try_borrow_mut() {
                if let Some(rt) = guard.as_mut() {
                    rt.set_modal_menu_open(false);
                    match cmd {
                        Some(CTX_TILE_OPEN) => {
                            let mut actions = Vec::new();
                            rt.controller
                                .open_locked(bar_idx, tile_idx, &rt.config, &mut actions);
                            rt.execute_actions(actions);
                        }
                        Some(CTX_TILE_MOVE_LEFT) if tile_idx > 0 => {
                            if catalog::reorder_category_in_bar(
                                &mut rt.config,
                                bar_idx,
                                tile_idx,
                                tile_idx - 1,
                            ) {
                                rt.controller.sync_after_category_reorder(
                                    bar_idx,
                                    tile_idx,
                                    tile_idx - 1,
                                );
                                rt.save_config_silent();
                                rt.repaint_bar(bar_idx);
                                if rt.controller.ui.mode.is_open() {
                                    rt.repaint_panel();
                                }
                            }
                        }
                        Some(CTX_TILE_MOVE_RIGHT) => {
                            let len = rt.config.bar(bar_idx).map_or(0, |b| b.categories.len());
                            if tile_idx + 1 < len
                                && catalog::reorder_category_in_bar(
                                    &mut rt.config,
                                    bar_idx,
                                    tile_idx,
                                    tile_idx + 1,
                                )
                            {
                                rt.controller.sync_after_category_reorder(
                                    bar_idx,
                                    tile_idx,
                                    tile_idx + 1,
                                );
                                rt.save_config_silent();
                                rt.repaint_bar(bar_idx);
                                if rt.controller.ui.mode.is_open() {
                                    rt.repaint_panel();
                                }
                            }
                        }
                        Some(CTX_TILE_DELETE_CATEGORY) => {
                            if catalog::delete_category_in_bar(&mut rt.config, bar_idx, tile_idx)
                                .is_some()
                            {
                                let new_len =
                                    rt.config.bar(bar_idx).map_or(0, |b| b.categories.len());
                                let actions = rt.controller.sync_after_category_deleted(
                                    bar_idx, tile_idx, new_len,
                                );
                                rt.save_config_silent();
                                rt.refresh_icon_mask(true);
                                rt.recompute_all_layouts();
                                rt.execute_actions(actions);
                            }
                        }
                        Some(CTX_TILE_EDIT_MODE) => {
                            rt.controller.ui.edit_mode = !rt.controller.ui.edit_mode;
                            if rt.controller.ui.edit_mode {
                                rt.stop_hover_preview();
                            }
                            rt.repaint_all_bars();
                            if rt.controller.ui.mode.is_open() {
                                rt.repaint_panel();
                            }
                        }
                        Some(CTX_TILE_OPEN_CONFIG) => {
                            let _ = config::open_config_in_editor();
                        }
                        _ => {}
                    }
                }
            }
        }
        PendingModalMenu::PanelItem {
            bar_idx,
            category_idx,
            item_idx,
            item_count,
            targets,
            monitor,
        } => {
            let entries = build_panel_item_menu_entries(
                bar_idx,
                category_idx,
                item_idx,
                item_count,
                &targets,
            );
            let cmd = menu::show_popup_menu(&theme, cursor, &entries, &monitor);
            if let Ok(mut guard) = shared.try_borrow_mut() {
                if let Some(rt) = guard.as_mut() {
                    rt.set_modal_menu_open(false);
                    match cmd {
                        Some(CTX_ITEM_OPEN) => {
                            if let Some(cat) = rt
                                .config
                                .bar(bar_idx)
                                .and_then(|b| b.categories.get(category_idx))
                                .cloned()
                            {
                                if let Some(item) = cat.items.get(item_idx).cloned() {
                                    if is_expandable_folder(&item) {
                                        rt.open_explorer_dir(bar_idx, category_idx, item.path);
                                    } else if item.kind.is_media() {
                                        if let Some((playlist, start_idx)) =
                                            build_category_media_playlist(&cat.items, item_idx)
                                        {
                                            let mut actions = Vec::new();
                                            rt.controller.open_media_viewer(
                                                MediaViewerOrigin::Category {
                                                    bar_idx,
                                                    category_idx,
                                                },
                                                playlist,
                                                start_idx,
                                                false,
                                                &mut actions,
                                            );
                                            rt.execute_actions(actions);
                                        }
                                    } else {
                                        let actions = rt.controller.close_panel();
                                        rt.execute_actions(actions);
                                        if let Err(err) = launcher::launch_item(&item) {
                                            rt.controller.ui.status_banner = Some(format!(
                                                "Could not open '{}': {err}",
                                                item.label
                                            ));
                                            rt.repaint_all_bars();
                                        }
                                    }
                                }
                            }
                        }
                        Some(CTX_ITEM_REVEAL) => {
                            let path_opt = rt
                                .config
                                .bar(bar_idx)
                                .and_then(|b| b.categories.get(category_idx))
                                .and_then(|c| c.items.get(item_idx))
                                .map(|i| i.path.clone());
                            let actions = rt.controller.close_panel();
                            rt.execute_actions(actions);
                            if let Some(p) = path_opt {
                                let _ = launcher::open_file_location(&p);
                            }
                        }
                        Some(CTX_ITEM_MOVE_EARLIER) if item_idx > 0 => {
                            if catalog::reorder_item_in_bar(
                                &mut rt.config,
                                bar_idx,
                                category_idx,
                                item_idx,
                                item_idx - 1,
                            ) {
                                rt.save_config_silent();
                                rt.repaint_bar(bar_idx);
                                rt.repaint_panel();
                            }
                        }
                        Some(CTX_ITEM_MOVE_LATER) => {
                            let len = rt
                                .config
                                .bar(bar_idx)
                                .and_then(|b| b.categories.get(category_idx))
                                .map_or(0, |c| c.items.len());
                            if item_idx + 1 < len
                                && catalog::reorder_item_in_bar(
                                    &mut rt.config,
                                    bar_idx,
                                    category_idx,
                                    item_idx,
                                    item_idx + 1,
                                )
                            {
                                rt.save_config_silent();
                                rt.repaint_bar(bar_idx);
                                rt.repaint_panel();
                            }
                        }
                        Some(CTX_ITEM_REMOVE) => {
                            if catalog::remove_item_in_bar(
                                &mut rt.config,
                                bar_idx,
                                category_idx,
                                item_idx,
                            )
                            .is_some()
                            {
                                rt.controller.sync_after_items_changed(&rt.config);
                                rt.save_config_silent();
                                rt.refresh_icon_mask(true);
                                rt.repaint_bar(bar_idx);
                                rt.repaint_panel();
                            }
                        }
                        Some(c) if c >= CTX_ITEM_MOVE_CAT_BASE => {
                            let idx = (c - CTX_ITEM_MOVE_CAT_BASE) as usize;
                            if let Some(&(to_bar, to_cat, _)) = targets.get(idx) {
                                if catalog::move_item_across_bars(
                                    &mut rt.config,
                                    bar_idx,
                                    category_idx,
                                    item_idx,
                                    to_bar,
                                    to_cat,
                                )
                                .is_some()
                                {
                                    rt.controller.sync_after_items_changed(&rt.config);
                                    rt.save_config_silent();
                                    rt.repaint_all_bars();
                                    rt.repaint_panel();
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        PendingModalMenu::AddItems {
            owner_hwnd,
            bar_idx,
            category_idx,
            uncategorized,
            monitor,
        } => {
            let entries = build_add_items_menu_entries(&uncategorized);
            let cmd = menu::show_popup_menu(&theme, cursor, &entries, &monitor);
            match cmd {
                Some(CTX_ADD_FILES) => {
                    // Temporarily hide the WS_EX_TOPMOST panel_window so the native IFileOpenDialog
                    // (owned by non-topmost host_hwnd) NEVER opens behind the panel!
                    if let Ok(guard) = shared.try_borrow() {
                        if let Some(rt) = guard.as_ref() {
                            rt.panel_window.hide();
                        }
                    }
                    let paths = window::pick_files_or_shortcuts(owner_hwnd);
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.set_modal_menu_open(false);
                            rt.add_paths_to_category(bar_idx, category_idx, paths);
                            if rt.controller.ui.mode.is_open() {
                                rt.repaint_panel();
                                if rt.controller.ui.mode.is_locked() {
                                    rt.panel_window.show_and_focus();
                                } else {
                                    rt.panel_window.show_no_activate(true);
                                }
                            }
                        }
                    }
                }
                Some(CTX_ADD_FOLDER) => {
                    // Temporarily hide the WS_EX_TOPMOST panel_window so the native folder picker
                    // (owned by non-topmost host_hwnd) NEVER opens behind the panel!
                    if let Ok(guard) = shared.try_borrow() {
                        if let Some(rt) = guard.as_ref() {
                            rt.panel_window.hide();
                        }
                    }
                    let folder = window::pick_folder(owner_hwnd);
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.set_modal_menu_open(false);
                            if let Some(dir) = folder {
                                rt.add_paths_to_category(bar_idx, category_idx, vec![dir]);
                            }
                            if rt.controller.ui.mode.is_open() {
                                rt.repaint_panel();
                                if rt.controller.ui.mode.is_locked() {
                                    rt.panel_window.show_and_focus();
                                } else {
                                    rt.panel_window.show_no_activate(true);
                                }
                            }
                        }
                    }
                }
                Some(CTX_ADD_NEW_CATEGORY) => {
                    let name_opt = menu::show_input_dialog(
                        &theme,
                        &monitor,
                        "New Category",
                        "Category name:",
                        "",
                        "Create",
                    );
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.set_modal_menu_open(false);
                            if let Some(name) = name_opt {
                                rt.create_and_open_category(bar_idx, name);
                            }
                        }
                    }
                }
                Some(c) if c >= CTX_ADD_DESKTOP_BASE => {
                    let idx = (c - CTX_ADD_DESKTOP_BASE) as usize;
                    let path_opt = uncategorized.get(idx).cloned();
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.set_modal_menu_open(false);
                            if let Some(path) = path_opt {
                                rt.add_paths_to_category(bar_idx, category_idx, vec![path]);
                            }
                        }
                    }
                }
                _ => {
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.set_modal_menu_open(false);
                        }
                    }
                }
            }
        }
        PendingModalMenu::ExplorerEntry {
            entry,
            targets,
            monitor,
        } => {
            let entries = build_explorer_entry_menu_entries(&targets);
            let cmd = menu::show_popup_menu(&theme, cursor, &entries, &monitor);
            if let Ok(mut guard) = shared.try_borrow_mut() {
                if let Some(rt) = guard.as_mut() {
                    rt.set_modal_menu_open(false);
                    match cmd {
                        Some(CTX_EXP_OPEN) => {
                            if entry.is_dir {
                                rt.navigate_explorer_dir(entry.path, true);
                            } else if entry.kind.is_media() {
                                if let Some((bar_idx, cat_idx, pl, idx)) =
                                    rt.controller.ui.explorer.as_ref().and_then(|e| {
                                        let pos = e
                                            .entries
                                            .iter()
                                            .position(|x| x.path == entry.path)?;
                                        let (pl, start_idx) =
                                            build_explorer_media_playlist(&e.entries, pos)?;
                                        Some((e.bar_idx, e.category_idx, pl, start_idx))
                                    })
                                {
                                    let mut actions = Vec::new();
                                    rt.controller.open_media_viewer(
                                        MediaViewerOrigin::Explorer {
                                            bar_idx,
                                            category_idx: cat_idx,
                                        },
                                        pl,
                                        idx,
                                        false,
                                        &mut actions,
                                    );
                                    rt.execute_actions(actions);
                                }
                            } else {
                                let actions = rt.controller.close_panel();
                                rt.execute_actions(actions);
                                let item = TileItem {
                                    id: String::new(),
                                    label: entry.name.clone(),
                                    path: entry.path,
                                    kind: entry.kind,
                                };
                                if let Err(err) = launcher::launch_item(&item) {
                                    rt.controller.ui.status_banner =
                                        Some(format!("Could not open '{}': {err}", item.label));
                                    rt.repaint_all_bars();
                                }
                            }
                        }
                        Some(CTX_EXP_REVEAL) => {
                            let actions = rt.controller.close_panel();
                            rt.execute_actions(actions);
                            let _ = launcher::open_file_location(&entry.path);
                        }
                        Some(c) if c >= CTX_EXP_ADD_CAT_BASE => {
                            let idx = (c - CTX_EXP_ADD_CAT_BASE) as usize;
                            if let Some(&(to_bar, to_cat, _)) = targets.get(idx) {
                                rt.add_paths_to_category(to_bar, to_cat, vec![entry.path]);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

/// Hidden top-level host window procedure: owns TrayIcon, async icon/media callbacks,
/// periodic timers, `WM_DISPLAYCHANGE`, and `TaskbarCreated`.
unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    panic::catch_unwind(AssertUnwindSafe(|| {
        if msg == WM_CLOSE {
            // Never allow stray WM_CLOSE to silently destroy the hidden host window & exit.
            return LRESULT(0);
        }
        if msg == WM_QUERYENDSESSION {
            return LRESULT(1);
        }

        let Some(shared) = runtime_from_hwnd(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };

        let mut pending_modal: Option<(Arc<AtomicBool>, Theme, PendingModalMenu)> = None;

        if let Ok(mut guard) = shared.try_borrow_mut() {
            if let Some(rt) = guard.as_mut() {
                let _ = rt.sync_modal_state();

                if msg == rt.taskbar_created_msg && rt.taskbar_created_msg != 0 {
                    config::append_event_log("shell", "TaskbarCreated received; re-anchoring bars and tray");
                    rt.handle_display_or_shell_change(true);
                    return LRESULT(0);
                }

                match msg {
                    WM_ENDSESSION => {
                        if wparam.0 != 0 {
                            config::append_event_log(
                                "lifecycle",
                                "WM_ENDSESSION received; restoring desktop icons and exiting cleanly",
                            );
                            rt.media.stop_all();
                            if rt.icon_manager.is_stashed()
                                || rt.icon_manager.backup_path().exists()
                            {
                                if rt.icon_manager.restore_main_monitor_icons().is_err() {
                                    desktop_icons::emergency_restore_listview_rgn();
                                }
                            }
                            window::post_quit();
                        }
                        return LRESULT(0);
                    }
                    WM_TIMER if wparam.0 == TIMER_HOVER_POLL => {
                        if rt.is_modal_open() {
                            return LRESULT(0);
                        }
                        let cursor = window::get_cursor_screen_pos()
                            .map(|(x, y)| Point::new(x as f32, y as f32));
                        let now = rt.now_ms();
                        let docks = rt.dock_layouts_snapshot();
                        let preview_rect = rt.preview_layout.as_ref().map(|p| p.screen_rect.to_rect());
                        let modal_open = rt.is_modal_open();
                        let actions = rt.controller.tick(
                            cursor,
                            &docks,
                            rt.panel_layout.as_ref(),
                            preview_rect,
                            now,
                            modal_open,
                        );
                        rt.execute_actions(actions);
                        return LRESULT(0);
                    }
                    WM_TIMER if wparam.0 == TIMER_ICON_MASK_POLL => {
                        if rt.any_bar_hides_icons() && !rt.is_modal_open() {
                            rt.refresh_icon_mask(false);
                        }
                        return LRESULT(0);
                    }
                    WM_TIMER if wparam.0 == TIMER_DISPLAY_DEBOUNCE => {
                        window::kill_timer(hwnd.0 as isize, TIMER_DISPLAY_DEBOUNCE);
                        let re_add_tray = std::mem::take(&mut rt.display_debounce_re_add_tray);
                        rt.handle_display_or_shell_change(re_add_tray);
                        return LRESULT(0);
                    }
                    WM_TIMER if wparam.0 == TIMER_HEALTH_CHECK => {
                        if !rt.is_modal_open() {
                            rt.run_health_check();
                        }
                        return LRESULT(0);
                    }
                    WM_TIMER if wparam.0 == TIMER_PREVIEW_WATCHDOG => {
                        rt.check_preview_watchdog();
                        return LRESULT(0);
                    }
                    WM_APP_ICON_READY => {
                        rt.repaint_all_bars();
                        if rt.controller.ui.mode.is_open() {
                            rt.repaint_panel();
                        }
                        return LRESULT(0);
                    }
                    WM_APP_MEDIA_FRAME => {
                        let slot = wparam.0;
                        if slot == MEDIA_SLOT_PREVIEW {
                            if !rt.is_modal_open() && rt.controller.ui.hover_preview.is_some() {
                                rt.repaint_hover_preview();
                            }
                        } else if slot == MEDIA_SLOT_VIEWER {
                            if rt.controller.ui.media_viewer.is_some()
                                && rt.controller.ui.mode.is_open()
                            {
                                rt.repaint_panel();
                            }
                        }
                        return LRESULT(0);
                    }
                    WM_APP_TRAY_ICON => {
                        if rt.is_modal_open() {
                            return LRESULT(0);
                        }
                        let event = (lparam.0 & 0xFFFF) as u32;
                        if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                            rt.prepare_for_dock_or_tray_menu();
                            pending_modal = Some((
                                Arc::clone(&rt.modal_open),
                                rt.renderer.theme.clone(),
                                PendingModalMenu::Tray {
                                    monitors: rt.monitors.clone(),
                                    hide_icons: rt.any_bar_hides_icons(),
                                    edit_mode: rt.controller.ui.edit_mode,
                                    autostart: config::is_autostart_enabled(),
                                },
                            ));
                        }
                    }
                    WM_DISPLAYCHANGE => {
                        config::append_event_log(
                            "display",
                            "WM_DISPLAYCHANGE received; scheduling 250ms debounced refresh",
                        );
                        rt.schedule_display_debounce(false);
                        return LRESULT(0);
                    }
                    WM_POWERBROADCAST => {
                        if wparam.0 == PBT_APMRESUMEAUTOMATIC as usize
                            || wparam.0 == PBT_APMRESUMESUSPEND as usize
                        {
                            config::append_event_log(
                                "power",
                                &format!(
                                    "WM_POWERBROADCAST resume (event=0x{:X}); scheduling debounced self-heal",
                                    wparam.0
                                ),
                            );
                            rt.schedule_display_debounce(true);
                        }
                        return LRESULT(1);
                    }
                    WM_WTSSESSION_CHANGE => {
                        config::append_event_log(
                            "session",
                            &format!("WM_WTSSESSION_CHANGE (event=0x{:X})", wparam.0),
                        );
                        if matches!(
                            wparam.0,
                            WTS_SESSION_UNLOCK_CODE
                                | WTS_CONSOLE_CONNECT_CODE
                                | WTS_REMOTE_CONNECT_CODE
                        ) {
                            rt.schedule_display_debounce(true);
                        }
                        return LRESULT(0);
                    }
                    WM_SETTINGCHANGE => {
                        if wparam.0 == SPI_SETDESKWALLPAPER_CODE
                            || wparam.0 == SPI_SETWORKAREA_CODE
                            || wparam.0 == 0
                        {
                            config::append_event_log(
                                "setting",
                                &format!(
                                    "WM_SETTINGCHANGE (spi=0x{:X}); scheduling debounced refresh",
                                    wparam.0
                                ),
                            );
                            rt.schedule_display_debounce(false);
                        }
                        return LRESULT(0);
                    }
                    WM_DESTROY => {
                        rt.media.stop_all();
                        rt.set_poll_timer(false);
                        rt.set_preview_watchdog(false);
                        window::kill_timer(hwnd.0 as isize, TIMER_ICON_MASK_POLL);
                        window::kill_timer(hwnd.0 as isize, TIMER_DISPLAY_DEBOUNCE);
                        window::kill_timer(hwnd.0 as isize, TIMER_HEALTH_CHECK);
                        if rt.wts_registered {
                            window::unregister_session_notification(hwnd.0 as isize);
                            rt.wts_registered = false;
                        }
                        window::post_quit();
                        return LRESULT(0);
                    }
                    _ => {}
                }
            }
        }

        if let Some((modal_open, theme, modal)) = pending_modal {
            dispatch_modal_menu(&shared, modal_open, theme, modal);
            return LRESULT(0);
        }

        DefWindowProcW(hwnd, msg, wparam, lparam)
    }))
    .unwrap_or_else(|_| DefWindowProcW(hwnd, msg, wparam, lparam))
}

unsafe extern "system" fn dock_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    panic::catch_unwind(AssertUnwindSafe(|| {
        if msg == WM_CLOSE {
            return LRESULT(0);
        }
        if let Some(res) = window::handle_dock_zorder_message(hwnd, msg, wparam, lparam) {
            return res;
        }

        let Some(shared) = runtime_from_hwnd(hwnd) else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };

        let mut pending_modal: Option<(Arc<AtomicBool>, Theme, PendingModalMenu)> = None;

        if let Ok(mut guard) = shared.try_borrow_mut() {
            if let Some(rt) = guard.as_mut() {
                let Some(bar_idx) = rt.bar_idx_for_hwnd(hwnd) else {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                };
                if bar_idx >= rt.bars.len() || bar_idx >= rt.config.bars.len() {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                }

                // While ANY modal popup menu or dialog is open, suppress ALL dock hover, click,
                // drag, wheel, and context-menu triggers so nothing opens behind/over the menu.
                // STILL clear any in-flight press / dragging_* state on WM_CAPTURECHANGED / WM_LBUTTONUP!
                if rt.sync_modal_state() {
                    match msg {
                        WM_MOUSELEAVE => {
                            if let Some(entry) = rt.bars.get_mut(bar_idx) {
                                entry.tracking_leave = false;
                            }
                            return LRESULT(0);
                        }
                        WM_CAPTURECHANGED => {
                            let actions = rt.controller.on_capture_changed();
                            rt.execute_actions(actions);
                            return LRESULT(0);
                        }
                        WM_LBUTTONUP => {
                            window::release_capture();
                            let actions = rt.controller.on_capture_changed();
                            rt.execute_actions(actions);
                            return LRESULT(0);
                        }
                        WM_MOUSEMOVE | WM_MOUSEWHEEL | WM_LBUTTONDOWN | WM_RBUTTONUP => {
                            return LRESULT(0);
                        }
                        WM_DROPFILES => {
                            let _ = window::extract_drop_files(wparam.0 as isize);
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }

                match msg {
                    WM_MOUSEMOVE => {
                        if let Some(entry) = rt.bars.get_mut(bar_idx) {
                            if !entry.tracking_leave {
                                window::track_mouse_leave(hwnd.0 as isize);
                                entry.tracking_leave = true;
                            }
                        }
                        // Mathematically impossible stuck hover / stuck drag:
                        // if MK_LBUTTON is not held, ALWAYS clear stale press / dragging_* first!
                        let lbutton_down = (wparam.0 & MK_LBUTTON_MASK) != 0;
                        let stale_actions = rt.controller.clear_stale_press_if_unpressed(lbutton_down);
                        if !stale_actions.is_empty() {
                            window::release_capture();
                            rt.execute_actions(stale_actions);
                        }

                        let (cx, cy) = window::unpack_lparam_xy(lparam);
                        let Some(bar_entry) = rt.bars.get(bar_idx) else {
                            return LRESULT(0);
                        };
                        let scale = bar_entry.monitor.dpi_scale();
                        let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                        let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                        let screen_pt = Point::new(sx as f32, sy as f32);

                        // Live grid-snapped unlocked bar dragging across ALL connected monitors!
                        if let Some(drag) = rt.controller.ui.dragging_bar.clone() {
                            if drag.bar_idx == bar_idx {
                                let desired_x = (screen_pt.x - drag.grab_offset_px.x).round() as i32;
                                let desired_y = (screen_pt.y - drag.grab_offset_px.y).round() as i32;
                                let bar_size = (bar_entry.layout.width, bar_entry.layout.height);
                                let snap = layout::snap_bar_position(
                                    (desired_x, desired_y),
                                    bar_size,
                                    &rt.monitors,
                                );
                                rt.controller.ui.dragging_bar = Some(BarDragState {
                                    bar_idx,
                                    grab_offset_px: drag.grab_offset_px,
                                    target_monitor_name: snap.monitor_name.clone(),
                                    snapped_rel_pos: snap.rel_pos,
                                    inferred_edge: snap.inferred_edge,
                                    snapped_x: snap.snapped_x,
                                    snapped_y: snap.snapped_y,
                                    hint_label: snap.hint_label,
                                });
                                if let Some(bar_cfg) = rt.config.bar_mut(bar_idx) {
                                    bar_cfg.monitor_name = Some(snap.monitor_name);
                                    bar_cfg.position = Some(snap.rel_pos);
                                    bar_cfg.dock_edge = snap.inferred_edge;
                                }
                                rt.repaint_bar(bar_idx);
                                return LRESULT(0);
                            }
                        }

                        if rt.controller.press.is_some() {
                            let docks = rt.dock_layouts_snapshot();
                            let actions = rt.controller.on_pointer_drag_move(screen_pt, &docks);
                            rt.execute_actions(actions);
                        } else {
                            let hit = layout::hit_test_dock(&bar_entry.layout, logical);
                            let now = rt.now_ms();
                            let cat_count = rt.config.bar(bar_idx).map_or(0, |b| b.categories.len());
                            let actions = rt.controller.on_dock_hover(bar_idx, hit, cat_count, now);
                            rt.execute_actions(actions);
                        }
                        return LRESULT(0);
                    }
                    WM_MOUSELEAVE => {
                        if let Some(entry) = rt.bars.get_mut(bar_idx) {
                            entry.tracking_leave = false;
                        }
                        let actions = rt.controller.on_dock_mouse_leave(bar_idx);
                        rt.execute_actions(actions);
                        return LRESULT(0);
                    }
                    WM_MOUSEWHEEL => {
                        let delta = window::unpack_wheel_delta(wparam);
                        let delta_px = -(delta as f32 / 120.0) * 110.0;
                        rt.scroll_dock_bar(bar_idx, delta_px);
                        return LRESULT(0);
                    }
                    WM_LBUTTONDOWN => {
                        let (cx, cy) = window::unpack_lparam_xy(lparam);
                        let Some(bar_entry) = rt.bars.get(bar_idx) else {
                            return LRESULT(0);
                        };
                        let scale = bar_entry.monitor.dpi_scale();
                        let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                        let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                        let hit = layout::hit_test_dock(&bar_entry.layout, logical);
                        let (bar_locked, cat_count) = rt
                            .config
                            .bar(bar_idx)
                            .map_or((true, 0), |b| (b.locked, b.categories.len()));

                        // Unlocked bar drag-to-move on DragHandle or Background.
                        if !bar_locked && matches!(hit, DockHit::DragHandle | DockHit::Background) {
                            let close_actions = rt.controller.close_panel();
                            rt.execute_actions(close_actions);
                            let Some(bar_entry) = rt.bars.get(bar_idx) else {
                                return LRESULT(0);
                            };
                            let sr = bar_entry.layout.screen_rect;
                            let grab_offset =
                                Point::new((sx - sr.left) as f32, (sy - sr.top) as f32);
                            let bar_size = (bar_entry.layout.width, bar_entry.layout.height);
                            let snap = layout::snap_bar_position(
                                (sr.left, sr.top),
                                bar_size,
                                &rt.monitors,
                            );
                            rt.controller.ui.dragging_bar = Some(BarDragState {
                                bar_idx,
                                grab_offset_px: grab_offset,
                                target_monitor_name: snap.monitor_name,
                                snapped_rel_pos: snap.rel_pos,
                                inferred_edge: snap.inferred_edge,
                                snapped_x: snap.snapped_x,
                                snapped_y: snap.snapped_y,
                                hint_label: snap.hint_label,
                            });
                            window::set_capture(hwnd.0 as isize);
                            rt.repaint_bar(bar_idx);
                            return LRESULT(0);
                        }

                        let actions = rt.controller.on_dock_left_down(
                            bar_idx,
                            hit,
                            Point::new(sx as f32, sy as f32),
                            cat_count,
                        );
                        if rt.controller.has_active_press() {
                            window::set_capture(hwnd.0 as isize);
                        }
                        rt.execute_actions(actions);
                        return LRESULT(0);
                    }
                    WM_LBUTTONUP => {
                        window::release_capture();
                        // Commit unlocked bar drag!
                        if let Some(drag) = rt.controller.ui.dragging_bar.take() {
                            if drag.bar_idx == bar_idx {
                                if let Some(bar_cfg) = rt.config.bar_mut(bar_idx) {
                                    bar_cfg.monitor_name = Some(drag.target_monitor_name);
                                    bar_cfg.position = Some(drag.snapped_rel_pos);
                                    bar_cfg.dock_edge = drag.inferred_edge;
                                }
                                rt.save_config_silent();
                                rt.refresh_icon_mask(true);
                                rt.repaint_bar(bar_idx);
                                return LRESULT(0);
                            }
                        }

                        let (cx, cy) = window::unpack_lparam_xy(lparam);
                        let Some(bar_entry) = rt.bars.get(bar_idx) else {
                            return LRESULT(0);
                        };
                        let scale = bar_entry.monitor.dpi_scale();
                        let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                        let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                        let hit = layout::hit_test_dock(&bar_entry.layout, logical);
                        let dock_clone = bar_entry.layout.clone();
                        let (actions, outcome) = rt.controller.on_dock_left_up(
                            bar_idx,
                            hit,
                            logical,
                            Point::new(sx as f32, sy as f32),
                            &dock_clone,
                            &rt.config,
                        );
                        rt.execute_actions(actions);

                        match outcome {
                            DockUpOutcome::AddCategory(b) => {
                                if let Some(entry) = rt.bars.get(b) {
                                    let monitor = entry.monitor.clone();
                                    rt.prepare_for_dock_or_tray_menu();
                                    pending_modal = Some((
                                        Arc::clone(&rt.modal_open),
                                        rt.renderer.theme.clone(),
                                        PendingModalMenu::NewCategory {
                                            bar_idx: b,
                                            monitor,
                                        },
                                    ));
                                }
                            }
                            DockUpOutcome::OpenBarMenu(b) => {
                                if let (Some(bar_cfg), Some(entry)) =
                                    (rt.config.bar(b), rt.bars.get(b))
                                {
                                    let (bar_locked, orientation, hide_monitor_icons) = (
                                        bar_cfg.locked,
                                        bar_cfg.orientation,
                                        bar_cfg.hide_monitor_icons,
                                    );
                                    let edit_mode = rt.controller.ui.edit_mode;
                                    let can_delete = rt.config.bars.len() > 1;
                                    let monitors = rt.monitors.clone();
                                    let anchor_monitor = entry.monitor.clone();
                                    rt.prepare_for_dock_or_tray_menu();
                                    pending_modal = Some((
                                        Arc::clone(&rt.modal_open),
                                        rt.renderer.theme.clone(),
                                        PendingModalMenu::BarMenu {
                                            bar_idx: b,
                                            bar_locked,
                                            orientation,
                                            hide_monitor_icons,
                                            edit_mode,
                                            can_delete,
                                            monitors,
                                            anchor_monitor,
                                        },
                                    ));
                                }
                            }
                            DockUpOutcome::LockBar(b) => {
                                if let Some(bar_cfg) = rt.config.bar_mut(b) {
                                    bar_cfg.locked = true;
                                    rt.save_config_silent();
                                    rt.repaint_bar(b);
                                }
                                return LRESULT(0);
                            }
                            DockUpOutcome::ScrollBar {
                                bar_idx: b,
                                delta_px,
                            } => {
                                rt.scroll_dock_bar(b, delta_px);
                                return LRESULT(0);
                            }
                            DockUpOutcome::None => return LRESULT(0),
                        }
                    }
                    WM_CAPTURECHANGED => {
                        let actions = rt.controller.on_capture_changed();
                        rt.execute_actions(actions);
                        return LRESULT(0);
                    }
                    WM_RBUTTONUP => {
                        let (cx, cy) = window::unpack_lparam_xy(lparam);
                        let Some(bar_entry) = rt.bars.get(bar_idx) else {
                            return LRESULT(0);
                        };
                        let scale = bar_entry.monitor.dpi_scale();
                        let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                        match layout::hit_test_dock(&bar_entry.layout, logical) {
                            DockHit::Tile(tile_idx) => {
                                if let Some(bar_cfg) = rt.config.bar(bar_idx) {
                                    if let Some(cat) = bar_cfg.categories.get(tile_idx) {
                                        let cat_count = bar_cfg.categories.len();
                                        let current_name = cat.name.clone();
                                        let edit_mode = rt.controller.ui.edit_mode;
                                        let monitor = bar_entry.monitor.clone();
                                        rt.prepare_for_dock_or_tray_menu();
                                        pending_modal = Some((
                                            Arc::clone(&rt.modal_open),
                                            rt.renderer.theme.clone(),
                                            PendingModalMenu::DockTile {
                                                bar_idx,
                                                tile_idx,
                                                cat_count,
                                                current_name,
                                                edit_mode,
                                                monitor,
                                            },
                                        ));
                                    }
                                }
                            }
                            DockHit::DragHandle | DockHit::Background | DockHit::LockToggle => {
                                if let Some(bar_cfg) = rt.config.bar(bar_idx) {
                                    let (bar_locked, orientation, hide_monitor_icons) = (
                                        bar_cfg.locked,
                                        bar_cfg.orientation,
                                        bar_cfg.hide_monitor_icons,
                                    );
                                    let edit_mode = rt.controller.ui.edit_mode;
                                    let can_delete = rt.config.bars.len() > 1;
                                    let monitors = rt.monitors.clone();
                                    let anchor_monitor = bar_entry.monitor.clone();
                                    rt.prepare_for_dock_or_tray_menu();
                                    pending_modal = Some((
                                        Arc::clone(&rt.modal_open),
                                        rt.renderer.theme.clone(),
                                        PendingModalMenu::BarMenu {
                                            bar_idx,
                                            bar_locked,
                                            orientation,
                                            hide_monitor_icons,
                                            edit_mode,
                                            can_delete,
                                            monitors,
                                            anchor_monitor,
                                        },
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                    WM_DROPFILES => {
                        let (paths, client_pt) = window::extract_drop_files(wparam.0 as isize);
                        rt.handle_drop_files_on_dock(bar_idx, paths, client_pt);
                        return LRESULT(0);
                    }
                    WM_DPICHANGED => {
                        rt.icons.clear();
                        rt.handle_display_or_shell_change(false);
                        rt.icons.prefetch_config(
                            &rt.config,
                            rt.preview_icon_px(),
                            rt.panel_icon_px(),
                        );
                        return LRESULT(0);
                    }
                    _ => {}
                }
            }
        }

        if let Some((modal_open, theme, modal)) = pending_modal {
            dispatch_modal_menu(&shared, modal_open, theme, modal);
            return LRESULT(0);
        }

        DefWindowProcW(hwnd, msg, wparam, lparam)
    }))
    .unwrap_or_else(|_| DefWindowProcW(hwnd, msg, wparam, lparam))
}

unsafe extern "system" fn panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    panic::catch_unwind(AssertUnwindSafe(|| {
        let Some(shared) = runtime_from_hwnd(hwnd) else {
            if msg == WM_CLOSE {
                return LRESULT(0);
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };

        let mut pending_modal: Option<(Arc<AtomicBool>, Theme, PendingModalMenu)> = None;

        if let Ok(mut guard) = shared.try_borrow_mut() {
            if let Some(rt) = guard.as_mut() {
                if msg == WM_CLOSE {
                    // Alt+F4 or WM_CLOSE on the focused panel hides it cleanly instead of destroying the HWND.
                    let actions = rt.controller.close_panel();
                    rt.execute_actions(actions);
                    return LRESULT(0);
                }

                // While a modal popup menu or dialog is open, suppress ALL panel hover, click,
                // drag, wheel, and keyboard input so nothing behind the menu can fire or steal focus.
                // STILL clear any in-flight press / dragging_* state on WM_CAPTURECHANGED / WM_LBUTTONUP!
                if rt.sync_modal_state() {
                    match msg {
                        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
                        WM_MOUSELEAVE => {
                            rt.panel_tracking_leave = false;
                            return LRESULT(0);
                        }
                        WM_CAPTURECHANGED => {
                            let actions = rt.controller.on_capture_changed();
                            rt.execute_actions(actions);
                            return LRESULT(0);
                        }
                        WM_LBUTTONUP => {
                            window::release_capture();
                            let actions = rt.controller.on_capture_changed();
                            rt.execute_actions(actions);
                            return LRESULT(0);
                        }
                        WM_MOUSEMOVE | WM_XBUTTONDOWN | WM_LBUTTONDOWN | WM_RBUTTONUP
                        | WM_MOUSEWHEEL | WM_KEYDOWN | WM_SYSKEYDOWN => {
                            return LRESULT(0);
                        }
                        WM_DROPFILES => {
                            let _ = window::extract_drop_files(wparam.0 as isize);
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }

                match msg {
                    WM_MOUSEACTIVATE => {
                        if !rt.controller.ui.mode.is_locked() {
                            return LRESULT(MA_NOACTIVATE as isize);
                        }
                    }
                    WM_MOUSEMOVE => {
                        if !rt.panel_tracking_leave {
                            window::track_mouse_leave(hwnd.0 as isize);
                            rt.panel_tracking_leave = true;
                        }
                        // Mathematically impossible stuck drag/press in panel:
                        // if MK_LBUTTON is not held, ALWAYS clear stale press / dragging_* first!
                        let lbutton_down = (wparam.0 & MK_LBUTTON_MASK) != 0;
                        let stale_actions = rt.controller.clear_stale_press_if_unpressed(lbutton_down);
                        if !stale_actions.is_empty() {
                            window::release_capture();
                            rt.execute_actions(stale_actions);
                        }

                        let (cx, cy) = window::unpack_lparam_xy(lparam);
                        let scale = rt.active_panel_monitor().dpi_scale();
                        let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                        let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                        let screen_pt = Point::new(sx as f32, sy as f32);

                        if matches!(rt.controller.press, Some(PressTarget::PanelItem { .. })) {
                            let docks = rt.dock_layouts_snapshot();
                            let actions = rt.controller.on_pointer_drag_move(screen_pt, &docks);
                            rt.execute_actions(actions);
                        } else if let Some(pl) = &rt.panel_layout {
                            let hit = layout::hit_test_panel(pl, logical);
                            let actions = rt.controller.on_panel_hover(hit);
                            rt.execute_actions(actions);
                        }
                        return LRESULT(0);
                    }
                    WM_MOUSELEAVE => {
                        rt.panel_tracking_leave = false;
                        // Keep hover preview alive if pointer moved directly into preview_hwnd (e.g. click-to-unmute).
                        let cursor_in_preview = window::get_cursor_screen_pos()
                            .zip(rt.preview_layout.as_ref())
                            .is_some_and(|((cx, cy), pr)| {
                                pr.screen_rect
                                    .to_rect()
                                    .inflate(14.0)
                                    .contains(Point::new(cx as f32, cy as f32))
                            });
                        let actions = rt.controller.on_panel_mouse_leave(cursor_in_preview);
                        rt.execute_actions(actions);
                        return LRESULT(0);
                    }
                    WM_XBUTTONDOWN => {
                        let xbtn = window::unpack_xbutton(wparam);
                        if xbtn == XBUTTON1_ID || xbtn == XBUTTON2_ID {
                            let actions = rt
                                .controller
                                .on_mouse_xbutton(xbtn == XBUTTON1_ID, &rt.config);
                            rt.execute_actions(actions);
                            return LRESULT(1);
                        }
                    }
                    WM_LBUTTONDOWN => {
                        let (cx, cy) = window::unpack_lparam_xy(lparam);
                        let scale = rt.active_panel_monitor().dpi_scale();
                        let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                        let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                        if let Some(pl) = &rt.panel_layout {
                            let hit = layout::hit_test_panel(pl, logical);
                            if hit == PanelHit::AddItemsButton
                                && rt.controller.ui.explorer.is_none()
                                && rt.controller.ui.media_viewer.is_none()
                            {
                                if let Some((bar_idx, cat_idx)) =
                                    rt.controller.ui.mode.active_target()
                                {
                                    if !rt.controller.ui.mode.is_locked() {
                                        let mut lock_actions = Vec::new();
                                        rt.controller.open_locked(
                                            bar_idx,
                                            cat_idx,
                                            &rt.config,
                                            &mut lock_actions,
                                        );
                                        rt.execute_actions(lock_actions);
                                    }
                                    rt.prepare_for_panel_menu();
                                    let uncategorized =
                                        catalog::find_uncategorized_desktop_items(&rt.config);
                                    // Pass non-topmost host_hwnd as IFileOpenDialog owner so the native
                                    // file/folder picker NEVER opens behind WS_EX_TOPMOST panel_hwnd!
                                    pending_modal = Some((
                                        Arc::clone(&rt.modal_open),
                                        rt.renderer.theme.clone(),
                                        PendingModalMenu::AddItems {
                                            owner_hwnd: rt.host_window.hwnd_raw(),
                                            bar_idx,
                                            category_idx: cat_idx,
                                            uncategorized,
                                            monitor: rt.active_panel_monitor(),
                                        },
                                    ));
                                }
                            } else {
                                let actions = rt.controller.on_panel_left_down(
                                    hit,
                                    Point::new(sx as f32, sy as f32),
                                    &rt.config,
                                );
                                if rt.controller.has_active_press() {
                                    window::set_capture(hwnd.0 as isize);
                                }
                                rt.execute_actions(actions);
                                return LRESULT(0);
                            }
                        } else {
                            return LRESULT(0);
                        }
                    }
                    WM_LBUTTONUP => {
                        window::release_capture();
                        let (cx, cy) = window::unpack_lparam_xy(lparam);
                        let scale = rt.active_panel_monitor().dpi_scale();
                        let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                        let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                        let hit = rt
                            .panel_layout
                            .as_ref()
                            .map_or(PanelHit::None, |pl| layout::hit_test_panel(pl, logical));
                        let docks = rt.dock_layouts_snapshot();
                        let actions = rt.controller.on_panel_left_up(
                            hit,
                            logical,
                            Point::new(sx as f32, sy as f32),
                            &docks,
                            rt.panel_layout.as_ref(),
                            &rt.config,
                        );
                        rt.execute_actions(actions);
                        return LRESULT(0);
                    }
                    WM_CAPTURECHANGED => {
                        let actions = rt.controller.on_capture_changed();
                        rt.execute_actions(actions);
                        return LRESULT(0);
                    }
                    WM_RBUTTONUP => {
                        let (cx, cy) = window::unpack_lparam_xy(lparam);
                        let scale = rt.active_panel_monitor().dpi_scale();
                        let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                        if let (Some((bar_idx, cat_idx)), Some(pl)) =
                            (rt.controller.ui.mode.active_target(), &rt.panel_layout)
                        {
                            match layout::hit_test_panel(pl, logical) {
                                PanelHit::Item(item_idx)
                                    if rt.controller.ui.explorer.is_none()
                                        && rt.controller.ui.media_viewer.is_none() =>
                                {
                                    let item_count = rt
                                        .config
                                        .bar(bar_idx)
                                        .and_then(|b| b.categories.get(cat_idx))
                                        .map_or(0, |c| c.items.len());
                                    if item_idx < item_count {
                                        rt.prepare_for_panel_menu();
                                        let targets = rt.all_category_targets();
                                        pending_modal = Some((
                                            Arc::clone(&rt.modal_open),
                                            rt.renderer.theme.clone(),
                                            PendingModalMenu::PanelItem {
                                                bar_idx,
                                                category_idx: cat_idx,
                                                item_idx,
                                                item_count,
                                                targets,
                                                monitor: rt.active_panel_monitor(),
                                            },
                                        ));
                                    }
                                }
                                PanelHit::ExplorerEntry(entry_idx)
                                    if rt.controller.ui.media_viewer.is_none() =>
                                {
                                    if let Some(entry) = rt
                                        .controller
                                        .ui
                                        .explorer
                                        .as_ref()
                                        .and_then(|e| e.entries.get(entry_idx))
                                        .cloned()
                                    {
                                        rt.prepare_for_panel_menu();
                                        let targets = rt.all_category_targets();
                                        pending_modal = Some((
                                            Arc::clone(&rt.modal_open),
                                            rt.renderer.theme.clone(),
                                            PendingModalMenu::ExplorerEntry {
                                                entry,
                                                targets,
                                                monitor: rt.active_panel_monitor(),
                                            },
                                        ));
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    WM_MOUSEWHEEL => {
                        let delta = window::unpack_wheel_delta(wparam);
                        if let Some(pl) = rt.panel_layout.clone() {
                            let actions = rt.controller.on_mouse_wheel(delta, &pl);
                            rt.execute_actions(actions);
                        }
                        return LRESULT(0);
                    }
                    WM_KEYDOWN | WM_SYSKEYDOWN => {
                        let vk = wparam.0 as u16;
                        let alt = window::is_alt_pressed();
                        let nav = if vk == VK_LEFT.0 {
                            Some(if alt { KeyNav::AltLeft } else { KeyNav::Left })
                        } else if vk == VK_RIGHT.0 {
                            Some(if alt { KeyNav::AltRight } else { KeyNav::Right })
                        } else if vk == VK_UP.0 {
                            Some(KeyNav::Up)
                        } else if vk == VK_DOWN.0 {
                            Some(KeyNav::Down)
                        } else if vk == VK_TAB.0 {
                            if window::is_shift_pressed() {
                                Some(KeyNav::ShiftTab)
                            } else {
                                Some(KeyNav::Tab)
                            }
                        } else if vk == VK_RETURN.0 {
                            Some(KeyNav::Enter)
                        } else if vk == VK_SPACE.0 {
                            Some(KeyNav::Space)
                        } else if vk == VK_BACK.0 {
                            Some(KeyNav::Backspace)
                        } else if vk == VK_ESCAPE.0 {
                            Some(KeyNav::Escape)
                        } else if vk == VK_M.0 {
                            Some(KeyNav::ToggleMute)
                        } else {
                            None
                        };
                        if let Some(key) = nav {
                            let pl = rt.panel_layout.clone();
                            let actions = rt.controller.on_key_down(key, &rt.config, pl.as_ref());
                            rt.execute_actions(actions);
                            return LRESULT(0);
                        }
                    }
                    WM_ACTIVATE => {
                        let state = (wparam.0 & 0xFFFF) as u32;
                        if state == WA_INACTIVE {
                            let actions = rt.controller.on_panel_deactivated(rt.is_modal_open());
                            rt.execute_actions(actions);
                        }
                        return LRESULT(0);
                    }
                    WM_DROPFILES => {
                        let (paths, _) = window::extract_drop_files(wparam.0 as isize);
                        rt.handle_drop_files_on_panel(paths);
                        return LRESULT(0);
                    }
                    WM_DPICHANGED => {
                        rt.icons.clear();
                        rt.handle_display_or_shell_change(false);
                        rt.icons.prefetch_config(
                            &rt.config,
                            rt.preview_icon_px(),
                            rt.panel_icon_px(),
                        );
                        return LRESULT(0);
                    }
                    _ => {}
                }
            }
        }

        if let Some((modal_open, theme, modal)) = pending_modal {
            dispatch_modal_menu(&shared, modal_open, theme, modal);
            return LRESULT(0);
        }

        DefWindowProcW(hwnd, msg, wparam, lparam)
    }))
    .unwrap_or_else(|_| DefWindowProcW(hwnd, msg, wparam, lparam))
}

/// Hover-enlarge / hover-play video preview window procedure.
/// Supports click-to-unmute (`WM_LBUTTONDOWN`) without ever stealing focus from the panel!
unsafe extern "system" fn preview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    panic::catch_unwind(AssertUnwindSafe(|| {
        if msg == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATE as isize);
        }

        let Some(shared) = runtime_from_hwnd(hwnd) else {
            if msg == WM_CLOSE {
                return LRESULT(0);
            }
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };

        if let Ok(mut guard) = shared.try_borrow_mut() {
            if let Some(rt) = guard.as_mut() {
                if msg == WM_CLOSE {
                    rt.stop_hover_preview();
                    return LRESULT(0);
                }
                if rt.sync_modal_state() {
                    match msg {
                        WM_MOUSELEAVE => {
                            rt.preview_tracking_leave = false;
                            return LRESULT(0);
                        }
                        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP => {
                            return LRESULT(0);
                        }
                        _ => {}
                    }
                }

                match msg {
                    WM_MOUSEMOVE => {
                        if !rt.preview_tracking_leave {
                            window::track_mouse_leave(hwnd.0 as isize);
                            rt.preview_tracking_leave = true;
                        }
                        return LRESULT(0);
                    }
                    WM_MOUSELEAVE => {
                        rt.preview_tracking_leave = false;
                        // Verify both geometry AND WindowFromPoint so another app covering panel_hwnd
                        // immediately dismisses the topmost preview!
                        let cursor_in_panel = window::get_cursor_screen_pos()
                            .zip(rt.panel_layout.as_ref())
                            .is_some_and(|((cx, cy), pl)| {
                                pl.screen_rect.contains(cx, cy)
                                    && window::window_from_point(cx, cy)
                                        == rt.panel_window.hwnd_raw()
                            });
                        if !cursor_in_panel {
                            rt.stop_hover_preview();
                        }
                        return LRESULT(0);
                    }
                    WM_LBUTTONDOWN => {
                        // Click preview card -> toggle video mute immediately so audio plays!
                        if let Some(hp) = &mut rt.controller.ui.hover_preview {
                            if hp.kind.is_video() {
                                hp.muted = !hp.muted;
                                let next_muted = hp.muted;
                                rt.media.set_preview_muted(next_muted);
                                rt.repaint_hover_preview();
                            }
                        }
                        return LRESULT(0);
                    }
                    _ => {}
                }
            }
        }

        DefWindowProcW(hwnd, msg, wparam, lparam)
    }))
    .unwrap_or_else(|_| DefWindowProcW(hwnd, msg, wparam, lparam))
}

static CRASH_HOOK_INIT: Once = Once::new();

/// Formats a structured crash / panic log entry with epoch timestamp, thread name, message,
/// optional source location, and captured backtrace.
pub fn format_crash_entry(
    thread_name: &str,
    message: &str,
    location: Option<&str>,
    backtrace: &str,
) -> String {
    let epoch_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut out = format!(
        "=== TileDock Crash Report (unix_ts={epoch_secs}, pid={}, thread={thread_name}) ===\n",
        std::process::id()
    );
    if let Some(loc) = location {
        out.push_str(&format!("location: {loc}\n"));
    }
    out.push_str(&format!("message: {message}\n"));
    if !backtrace.trim().is_empty() {
        out.push_str("backtrace:\n");
        out.push_str(backtrace);
        if !backtrace.ends_with('\n') {
            out.push('\n');
        }
    }
    out.push('\n');
    out
}

/// Appends a formatted crash entry to `log_path`, creating parent directories if needed.
pub fn append_crash_log_to(log_path: &Path, entry: &str) -> std::io::Result<()> {
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    file.write_all(entry.as_bytes())?;
    file.flush()
}

/// Formats a structured Win32 SEH native crash entry with hex exception code, faulting address,
/// optional x86_64 RIP register, and PID.
pub fn format_seh_crash_entry(
    exception_code: u32,
    fault_addr: usize,
    rip: Option<usize>,
    pid: u32,
) -> String {
    let epoch_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut out = format!(
        "=== TileDock Native SEH Crash Report (unix_ts={epoch_secs}, pid={pid}) ===\n\
         exception_code: 0x{exception_code:08X}\n\
         fault_address: 0x{fault_addr:016X}\n"
    );
    if let Some(rip_val) = rip {
        out.push_str(&format!("rip: 0x{rip_val:016X}\n"));
    }
    out.push('\n');
    out
}

unsafe extern "system" fn unhandled_seh_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    // 1. Immediately restore Explorer's SysListView32 region BEFORE any allocation/IO so desktop
    // icons are NEVER left stuck hidden on an access violation, stack overflow, or native crash.
    desktop_icons::emergency_restore_listview_rgn();

    let (code, addr, rip) = if !info.is_null() {
        let rec = (*info).ExceptionRecord;
        let ctx = (*info).ContextRecord;
        let (code, addr) = if !rec.is_null() {
            (
                (*rec).ExceptionCode.0 as u32,
                (*rec).ExceptionAddress as usize,
            )
        } else {
            (0u32, 0usize)
        };
        #[cfg(target_arch = "x86_64")]
        let rip = if !ctx.is_null() {
            Some((*ctx).Rip as usize)
        } else {
            None
        };
        #[cfg(not(target_arch = "x86_64"))]
        let rip: Option<usize> = {
            let _ = ctx;
            None
        };
        (code, addr, rip)
    } else {
        (0u32, 0usize, None)
    };

    let pid = std::process::id();
    let entry = format_seh_crash_entry(code, addr, rip, pid);
    if let Ok(path) = config::crash_log_path() {
        let _ = append_crash_log_to(&path, &entry);
    }
    config::append_event_log(
        "seh",
        &format!(
            "Unhandled native exception 0x{code:08X} at 0x{addr:016X} (rip={rip:?}); desktop icons restored"
        ),
    );
    EXCEPTION_CONTINUE_SEARCH
}

/// Appends a diagnostic crash/error message with a forced backtrace to `%APPDATA%\TileDock\crash.log`.
pub fn log_crash_message(message: &str) {
    let thread_name = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_string();
    let bt = Backtrace::force_capture().to_string();
    let entry = format_crash_entry(&thread_name, message, None, &bt);
    if let Ok(path) = config::crash_log_path() {
        let _ = append_crash_log_to(&path, &entry);
    }
}

/// Installs BOTH a process-wide `std::panic::set_hook` AND Win32 `SetUnhandledExceptionFilter`
/// (once). Both immediately restore `SysListView32` desktop icons via
/// `desktop_icons::emergency_restore_listview_rgn()` and record diagnostics into
/// `%APPDATA%\TileDock\crash.log` + `events.log`.
pub fn install_crash_hook() {
    CRASH_HOOK_INIT.call_once(|| {
        let prev_hook = panic::take_hook();
        panic::set_hook(Box::new(move |info| {
            desktop_icons::emergency_restore_listview_rgn();
            let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "non-string panic payload".to_string()
            };
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
            let thread_name = std::thread::current()
                .name()
                .unwrap_or("unnamed")
                .to_string();
            let bt = Backtrace::force_capture().to_string();
            let entry = format_crash_entry(&thread_name, &payload, loc.as_deref(), &bt);
            if let Ok(path) = config::crash_log_path() {
                let _ = append_crash_log_to(&path, &entry);
            }
            config::append_event_log(
                "panic",
                &format!("Panic in thread '{thread_name}' ({loc:?}): {payload}"),
            );
            prev_hook(info);
        }));

        unsafe {
            SetUnhandledExceptionFilter(Some(unhandled_seh_filter));
        }
    });
}

/// Pure sliding-window restart backoff tracker for the built-in Guardian supervisor:
/// restarts with backoff `1s`, `2s`, `5s` and halts after 5 crashes inside 60 seconds.
#[derive(Debug, Default, Clone)]
pub struct GuardianRestartTracker {
    crash_times_secs: Vec<u64>,
}

impl GuardianRestartTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a worker crash at monotonic timestamp `now_secs`.
    /// Returns `Some(backoff_secs)` to wait before respawning `--worker`, or `None` when
    /// `>= GUARDIAN_MAX_CRASHES_IN_WINDOW` (5) crashes occurred inside `GUARDIAN_WINDOW_SECS` (60s).
    pub fn record_crash(&mut self, now_secs: u64) -> Option<u64> {
        self.crash_times_secs
            .retain(|&t| now_secs.saturating_sub(t) <= GUARDIAN_WINDOW_SECS);
        self.crash_times_secs.push(now_secs);
        if self.crash_times_secs.len() >= GUARDIAN_MAX_CRASHES_IN_WINDOW {
            return None;
        }
        let idx = (self.crash_times_secs.len() - 1).min(GUARDIAN_BACKOFF_SECS.len() - 1);
        Some(GUARDIAN_BACKOFF_SECS[idx])
    }

    pub fn recent_crash_count(&self) -> usize {
        self.crash_times_secs.len()
    }
}

/// Runs the zero-overhead built-in Guardian supervisor (`Local\TileDock_Guardian`):
/// - Spawns the current executable with `--worker` (`CREATE_NO_WINDOW`) and sleeps in
///   `WaitForSingleObject` (`Child::wait`, 0% CPU, 0 GDI handles).
/// - Exits `0` cleanly when `--worker` exits with code `0` (user Exit or `WM_ENDSESSION`).
/// - On any unexpected non-zero exit / crash / kill: IMMEDIATELY restores desktop icons via
///   `desktop_icons::emergency_restore_listview_rgn()`, logs to `events.log`, and restarts
///   `--worker` with backoff (`1s`, `2s`, `5s`), stopping after 5 crashes inside 60s.
pub fn run_guardian() -> AppResult<()> {
    install_crash_hook();
    desktop_icons::set_per_monitor_dpi_awareness();

    let Some(_guardian_guard) = SingleInstanceGuard::acquire_named(GUARDIAN_MUTEX_NAME)? else {
        // Another Guardian supervisor is already running.
        return Ok(());
    };

    let exe_path = std::env::current_exe()?;
    let start_time = Instant::now();
    let mut tracker = GuardianRestartTracker::new();
    config::append_event_log(
        "guardian",
        &format!("Guardian started (pid={})", std::process::id()),
    );

    loop {
        let mut child = match Command::new(&exe_path)
            .arg("--worker")
            .creation_flags(CREATE_NO_WINDOW_FLAG)
            .spawn()
        {
            Ok(c) => c,
            Err(err) => {
                desktop_icons::emergency_restore_listview_rgn();
                config::append_event_log(
                    "guardian",
                    &format!("Failed to spawn --worker: {err}"),
                );
                return Err(AppError::Io(err));
            }
        };

        let worker_pid = child.id();
        config::append_event_log(
            "guardian",
            &format!("Spawned --worker (pid={worker_pid})"),
        );

        let status = child.wait()?;
        let exit_code = status.code();
        if status.success() {
            config::append_event_log(
                "guardian",
                &format!("Worker pid={worker_pid} exited cleanly (code 0); guardian exiting"),
            );
            return Ok(());
        }

        // Unexpected crash or external kill: IMMEDIATELY restore desktop icons!
        desktop_icons::emergency_restore_listview_rgn();
        let elapsed_secs = start_time.elapsed().as_secs();
        config::append_event_log(
            "guardian",
            &format!(
                "Worker pid={worker_pid} exited unexpectedly (code={exit_code:?}); restored desktop icons"
            ),
        );

        match tracker.record_crash(elapsed_secs) {
            Some(delay_secs) => {
                config::append_event_log(
                    "guardian",
                    &format!(
                        "Restarting --worker in {delay_secs}s (crash {}/{} in {}s window)",
                        tracker.recent_crash_count(),
                        GUARDIAN_MAX_CRASHES_IN_WINDOW,
                        GUARDIAN_WINDOW_SECS
                    ),
                );
                std::thread::sleep(Duration::from_secs(delay_secs));
            }
            None => {
                desktop_icons::emergency_restore_listview_rgn();
                config::append_event_log(
                    "guardian",
                    &format!(
                        "Crash loop limit reached ({} crashes within {}s); stopping supervisor with desktop icons restored",
                        GUARDIAN_MAX_CRASHES_IN_WINDOW, GUARDIAN_WINDOW_SECS
                    ),
                );
                return Ok(());
            }
        }
    }
}

/// Default entry point launching the Guardian supervisor (kept for backwards compatibility).
pub fn run_app() -> AppResult<()> {
    run_guardian()
}

/// RAII guard ensuring any HWNDs created before `AppRuntime` takes ownership have `GWLP_USERDATA`
/// cleared and are destroyed on any early `?` error return BEFORE `SharedRuntime` drops.
struct EarlyWindowCleanup {
    hwnds: Vec<isize>,
    armed: bool,
}

impl EarlyWindowCleanup {
    fn new() -> Self {
        Self {
            hwnds: Vec::new(),
            armed: true,
        }
    }

    fn track(&mut self, hwnd: isize) {
        if hwnd != 0 {
            self.hwnds.push(hwnd);
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
        self.hwnds.clear();
    }
}

impl Drop for EarlyWindowCleanup {
    fn drop(&mut self) {
        if self.armed {
            for &hwnd in self.hwnds.iter().rev() {
                LayeredWindow::from_raw(hwnd).destroy();
            }
        }
    }
}

/// Starts the interactive Windows TileDock worker process (`Local\TileDock_Worker`, COM, message loop).
pub fn run_app_worker() -> AppResult<()> {
    install_crash_hook();
    desktop_icons::set_per_monitor_dpi_awareness();

    let Some(_instance_guard) = SingleInstanceGuard::acquire_named(WORKER_MUTEX_NAME)? else {
        // Another TileDock worker instance is already running.
        return Ok(());
    };
    let _com_guard = ComGuard::init();

    config::append_event_log(
        "lifecycle",
        &format!("TileDock worker starting (pid={})", std::process::id()),
    );

    let mut initial_banner: Option<String> = None;
    let mut config_read_only = false;
    let mut cfg = match config::load_or_create_config() {
        Ok(c) => c,
        Err(err) => {
            config::append_event_log(
                "config",
                &format!(
                    "load_or_create_config() failed ({err}); falling back to defaults in read-only config mode"
                ),
            );
            initial_banner = Some(format!("Config read error (read-only fallback): {err}"));
            config_read_only = true;
            config::default_config()
        }
    };
    cfg.normalize_bars();
    let monitors = desktop_icons::enumerate_monitors();

    let backup_path = config::icon_backup_path()
        .unwrap_or_else(|_| PathBuf::from("icon_positions_backup.json"));
    let mut icon_manager = DesktopIconManager::new(backup_path.clone());

    let mut diag_lines: Vec<String> = Vec::new();
    for m in &monitors {
        diag_lines.push(format!(
            "monitor: name='{}' primary={} bounds=({},{},{},{}) work_area=({},{},{},{}) dpi={}",
            m.name,
            m.is_primary,
            m.bounds.left,
            m.bounds.top,
            m.bounds.right,
            m.bounds.bottom,
            m.work_area.left,
            m.work_area.top,
            m.work_area.right,
            m.work_area.bottom,
            m.dpi
        ));
    }

    let desktop_host = desktop_icons::find_desktop_host_hwnd();
    let desktop_defview = desktop_icons::find_desktop_defview_hwnd();
    let desktop_lv = desktop_icons::find_desktop_listview_hwnd();
    diag_lines.push(format!(
        "startup_handles: host={desktop_host:?} defview={desktop_defview:?} listview={desktop_lv:?}"
    ));

    // Apply per-icon categorized desktop masking on ONLY monitors with `hide_monitor_icons == true`.
    let mut target_monitors = Vec::new();
    let mut seen_mons = HashSet::new();
    for bar in &cfg.bars {
        if bar.hide_monitor_icons {
            let m = desktop_icons::resolve_monitor(&monitors, bar.monitor_name.as_deref());
            if seen_mons.insert(m.name.to_ascii_lowercase()) {
                target_monitors.push(m);
            }
        }
    }
    diag_lines.push(format!(
        "bars={} hide_icon_monitors={} desktop_available={}",
        cfg.bars.len(),
        target_monitors.len(),
        icon_manager.is_desktop_available()
    ));

    if !target_monitors.is_empty() && icon_manager.is_desktop_available() {
        let categorized_names = catalog::categorized_desktop_names(&cfg);
        match icon_manager.apply_categorized_icon_mask(&target_monitors, &categorized_names) {
            Ok(n) => {
                diag_lines.extend(icon_manager.last_diagnostics().iter().cloned());
                diag_lines.push(format!("offscreen_park_result: Ok({n})"));
            }
            Err(err) => {
                diag_lines.extend(icon_manager.last_diagnostics().iter().cloned());
                diag_lines.push(format!("offscreen_park_result: Err({err})"));
                if initial_banner.is_none() {
                    initial_banner = Some(format!("Desktop icon parking unavailable: {err}"));
                }
            }
        }
    } else if !icon_manager.is_desktop_available() {
        diag_lines.push("offscreen_park_skipped: desktop SysListView32 unavailable".into());
    } else {
        // Ensure any legacy SetWindowRgn cutout or stale parked backup is cleanly restored.
        let _ = icon_manager.restore_main_monitor_icons();
        diag_lines.extend(icon_manager.last_diagnostics().iter().cloned());
        diag_lines.push("offscreen_park_skipped: hide_monitor_icons=false on all bars".into());
    }
    diag_lines.push(format!(
        "icon_backup_exists={} path={}",
        backup_path.exists(),
        backup_path.display()
    ));

    if let Ok(app_dir) = config::app_data_dir() {
        let log_path = app_dir.join("last_run.log");
        let _ = std::fs::write(&log_path, diag_lines.join("\n") + "\n");
    }

    LayeredWindow::register_class(HOST_CLASS_NAME, Some(host_wnd_proc))?;
    LayeredWindow::register_class(DOCK_CLASS_NAME, Some(dock_wnd_proc))?;
    LayeredWindow::register_class(PANEL_CLASS_NAME, Some(panel_wnd_proc))?;
    LayeredWindow::register_class(PREVIEW_CLASS_NAME, Some(preview_wnd_proc))?;

    let shared: SharedRuntime = Rc::new(RefCell::new(None));
    let user_data = Rc::as_ptr(&shared) as isize;

    // EarlyWindowCleanup drops BEFORE `shared` (reverse declaration order), so any early `?`
    // cleanly clears GWLP_USERDATA and destroys every created HWND before `shared` frees!
    let mut early_cleanup = EarlyWindowCleanup::new();

    let host_window = LayeredWindow::create_hidden_owner(user_data)?;
    early_cleanup.track(host_window.hwnd_raw());
    let panel_window = LayeredWindow::create_panel(user_data)?;
    early_cleanup.track(panel_window.hwnd_raw());
    let preview_window = LayeredWindow::create_preview(user_data)?;
    early_cleanup.track(preview_window.hwnd_raw());

    let host_hwnd_raw = host_window.hwnd_raw();
    let icons = IconCache::new(Arc::new(move || {
        window::post_icon_ready(host_hwnd_raw);
    }));
    let media = MediaEngine::new(host_hwnd_raw);

    let tray = match TrayIcon::create(host_hwnd_raw, WM_APP_TRAY_ICON) {
        Ok(t) => Some(t),
        Err(err) => {
            config::append_event_log(
                "tray",
                &format!("Startup TrayIcon::create failed (will retry on TaskbarCreated/health-check): {err}"),
            );
            None
        }
    };
    let taskbar_created_msg = window::register_taskbar_created_msg();
    let wts_registered = window::register_session_notification(host_hwnd_raw);

    let mut controller = InteractionController::new();
    controller.ui.status_banner = initial_banner;

    let renderer = Renderer::new(Theme::default_dark());
    let modal_open = Arc::new(AtomicBool::new(false));

    {
        let mut rt = AppRuntime {
            start_instant: Instant::now(),
            user_data,
            config: cfg,
            config_read_only,
            monitors,
            bars: Vec::new(),
            panel_layout: None,
            preview_layout: None,
            controller,
            renderer,
            icons,
            media,
            icon_manager,
            host_window,
            panel_window,
            preview_window,
            tray,
            tray_retry_failures: 0,
            taskbar_created_msg,
            wts_registered,
            last_desktop_host: desktop_host,
            display_debounce_re_add_tray: false,
            present_retry_needed: false,
            poll_timer_active: false,
            preview_visible: false,
            preview_watchdog_active: false,
            modal_open,
            panel_tracking_leave: false,
            preview_tracking_leave: false,
        };

        rt.sync_bar_windows();
        rt.icons
            .prefetch_config(&rt.config, rt.preview_icon_px(), rt.panel_icon_px());
        rt.repaint_all_bars();
        for entry in &rt.bars {
            entry.window.show_no_activate(false);
        }

        // Gentle ~2s read-only desktop icon mask check (0 injection when unchanged) +
        // 3s self-healing watchdog (re-anchors after Explorer/WorkerW rebuilds, retries tray & present).
        window::set_timer(
            rt.host_window.hwnd_raw(),
            TIMER_ICON_MASK_POLL,
            ICON_MASK_POLL_INTERVAL_MS,
        );
        window::set_timer(
            rt.host_window.hwnd_raw(),
            TIMER_HEALTH_CHECK,
            HEALTH_CHECK_INTERVAL_MS,
        );

        *shared.borrow_mut() = Some(rt);
        early_cleanup.disarm();
    }

    config::append_event_log("lifecycle", "TileDock worker entered message loop");
    window::run_message_loop();

    // Ensure media processes, tray, windows (GWLP_USERDATA cleared), & SysListView32 region
    // are torn down cleanly BEFORE `shared` Rc drops so zero live HWNDs hold dangling pointers.
    if let Some(mut rt) = shared.borrow_mut().take() {
        rt.shutdown_cleanup();
    }
    config::append_event_log("lifecycle", "TileDock worker exited cleanly");

    Ok(())
}

/// Synchronously loads a static image or first GIF frame into a `MediaFrame` for deterministic snapshots.
fn load_snapshot_media_frame(path: &Path) -> Option<MediaFrame> {
    let dyn_img = ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    let rgba = dyn_img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Some(MediaFrame {
        image: Arc::new(RgbaImage {
            width: w,
            height: h,
            pixels: rgba.into_raw(),
        }),
        source_dims: (w, h),
        is_video: false,
        is_animated: is_gif_path(path),
        muted: true,
        paused: false,
        ffmpeg_available: true,
    })
}

/// Finds a category index by case-insensitive name in bar 0, falling back to `fallback_idx`.
fn find_category_index(config: &AppConfig, name: &str, fallback_idx: usize) -> Option<usize> {
    let cats = &config.primary_bar()?.categories;
    if cats.is_empty() {
        return None;
    }
    cats.iter()
        .position(|c| c.name.eq_ignore_ascii_case(name))
        .or_else(|| Some(fallback_idx.min(cats.len() - 1)))
}

/// Renders deterministic visual verification PNGs into `out_dir` from the active config.
pub fn run_snapshot(out_dir: &Path) -> AppResult<()> {
    desktop_icons::set_per_monitor_dpi_awareness();
    let _com_guard = ComGuard::init();

    std::fs::create_dir_all(out_dir)?;

    let mut cfg = config::load_or_create_config()
        .ok()
        .filter(|c| c.primary_bar().is_some_and(|b| !b.categories.is_empty()))
        .unwrap_or_else(config::default_config);
    cfg.normalize_bars();

    let monitor = MonitorInfo::fallback_primary();
    let icons = IconCache::new_sync();
    let preview_px = layout::preview_icon_px(monitor.dpi_scale());
    let item_px = layout::item_icon_px(monitor.dpi_scale());
    icons.preload_config_sync(&cfg, &[preview_px, item_px]);

    let renderer = Renderer::new(Theme::default_dark());

    // 1. Dock idle (clear center wallpaper)
    let state_idle = UiState::default();
    let surf_idle =
        renderer.render_composite_preview(&cfg, &monitor, &state_idle, &icons, None, None);
    Renderer::save_surface_png(&surf_idle, &out_dir.join("01_dock_idle.png"))?;

    // 2. Hover-to-peek on Games
    let games_idx = find_category_index(&cfg, "Games", 0);
    let state_hover_games = UiState {
        mode: games_idx.map_or(PanelMode::Closed, |category_idx| PanelMode::HoverPeek {
            bar_idx: 0,
            category_idx,
        }),
        hovered_bar_idx: Some(0),
        hovered_tile: games_idx,
        ..Default::default()
    };
    let surf_hover = renderer.render_composite_preview(
        &cfg,
        &monitor,
        &state_hover_games,
        &icons,
        None,
        None,
    );
    Renderer::save_surface_png(&surf_hover, &out_dir.join("02_hover_games.png"))?;

    // 3. Locked Images panel with keyboard focus ring + image thumbnails
    let images_idx = find_category_index(&cfg, "Images", 4);
    let state_images = UiState {
        mode: images_idx.map_or(PanelMode::Closed, |category_idx| PanelMode::Locked {
            bar_idx: 0,
            category_idx,
            focus_idx: Some(0),
        }),
        hovered_bar_idx: Some(0),
        hovered_tile: images_idx,
        ..Default::default()
    };
    let surf_images =
        renderer.render_composite_preview(&cfg, &monitor, &state_images, &icons, None, None);
    Renderer::save_surface_png(&surf_images, &out_dir.join("03_locked_images.png"))?;

    // 4. Work panel open in Sort/Edit mode + drop highlight on another tile
    let work_idx = find_category_index(&cfg, "Work", 1);
    let target_idx = find_category_index(&cfg, "Tools", 2).map(|c| (0, c));
    let state_sort_work = UiState {
        mode: work_idx.map_or(PanelMode::Closed, |category_idx| PanelMode::Locked {
            bar_idx: 0,
            category_idx,
            focus_idx: Some(1),
        }),
        edit_mode: true,
        drop_target_tile: target_idx,
        ..Default::default()
    };
    let surf_sort =
        renderer.render_composite_preview(&cfg, &monitor, &state_sort_work, &icons, None, None);
    Renderer::save_surface_png(&surf_sort, &out_dir.join("04_sort_work.png"))?;

    Ok(())
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Picks the richest directory inside the demo workspace for the in-app File Explorer showcase.
fn pick_demo_explorer_target(config: &AppConfig) -> Option<(usize, PathBuf, Vec<ExplorerEntry>)> {
    let preferred_cats = ["Work", "Files", "Photos", "Creative"];
    let cats = &config.primary_bar()?.categories;
    let mut best: Option<(usize, usize, PathBuf, Vec<ExplorerEntry>)> = None;

    for (cat_idx, cat) in cats.iter().enumerate() {
        let cat_bonus = preferred_cats
            .iter()
            .position(|n| cat.name.eq_ignore_ascii_case(n))
            .map_or(0usize, |pos| (preferred_cats.len() - pos) * 10);

        for item in &cat.items {
            if item.kind == ItemKind::Folder && item.path.is_dir() {
                if let Ok(entries) = catalog::list_directory_entries(&item.path) {
                    if entries.is_empty() {
                        continue;
                    }
                    let img_count = entries.iter().filter(|e| e.kind.is_media()).count();
                    let dir_count = entries.iter().filter(|e| e.is_dir).count();
                    let distinct_name_bonus = if !item.label.eq_ignore_ascii_case(&cat.name) {
                        25
                    } else {
                        0
                    };
                    let score = cat_bonus
                        + distinct_name_bonus
                        + entries.len()
                        + img_count * 4
                        + dir_count * 2;
                    if best.as_ref().is_none_or(|b| score > b.0) {
                        best = Some((score, cat_idx, item.path.clone(), entries));
                    }
                }
            }
        }
    }

    best.map(|(_, cat_idx, dir, entries)| (cat_idx, dir, entries))
}

/// Finds a media-rich category in the demo workspace for the hover-enlarge and Media Viewer showcases.
fn pick_demo_media_category(config: &AppConfig) -> Option<(usize, Vec<MediaItemRef>)> {
    let cats = &config.primary_bar()?.categories;
    let mut best: Option<(usize, Vec<MediaItemRef>)> = None;
    for (idx, cat) in cats.iter().enumerate() {
        let playlist: Vec<MediaItemRef> = cat
            .items
            .iter()
            .filter(|i| i.kind.is_media())
            .map(|i| MediaItemRef {
                label: i.label.clone(),
                path: i.path.clone(),
                kind: i.kind,
            })
            .collect();
        if !playlist.is_empty() && best.as_ref().is_none_or(|(_, b)| playlist.len() > b.len()) {
            best = Some((idx, playlist));
        }
    }
    best
}

/// Renders 5 clean, privacy-safe showcase PNGs into `out_dir` for the public GitHub README:
/// 1. `01_dock_overview.png` — Centered TileDock bar with `+` button and clear center wallpaper.
/// 2. `02_instant_hover_panel.png` — Instant hover panel with `+ Add`, `Sort`, and hover-enlarged image preview beside it!
/// 3. `03_in_app_explorer.png` — Expanded 5-column File Explorer with `←` `→` back/forward buttons, breadcrumbs, folders, and thumbnails.
/// 4. `04_media_viewer.png` — Built-in dark-glass Image / GIF Viewer open inside the expanded panel with `← Back`, `◀ Prev` / `Next ▶`, and `Open ↗`.
/// 5. `05_sort_and_multi_bar.png` — Sort Mode / Unlocked Grid-Snapped Bar placement preview with alignment guide pill & drag handles.
pub fn run_snapshot_demo(out_dir: &Path) -> AppResult<()> {
    desktop_icons::set_per_monitor_dpi_awareness();
    let _com_guard = ComGuard::init();

    std::fs::create_dir_all(out_dir)?;

    let temp_dir = std::env::temp_dir().join(format!("tiledock-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir)?;
    let _temp_guard = TempDirGuard(temp_dir.clone());

    let mut cfg = config::build_demo_workspace(&temp_dir)?;
    cfg.normalize_bars();
    let monitor = MonitorInfo::fallback_primary();

    let icons = IconCache::new_sync();
    let preview_px = layout::preview_icon_px(monitor.dpi_scale());
    let item_px = layout::item_icon_px(monitor.dpi_scale());
    icons.preload_config_sync(&cfg, &[preview_px, item_px]);

    let renderer = Renderer::new(Theme::default_dark());

    // 1. Dock overview (centered TileDock bar + '+' button + clear center wallpaper)
    let state_overview = UiState::default();
    let surf_overview =
        renderer.render_composite_preview(&cfg, &monitor, &state_overview, &icons, None, None);
    Renderer::save_surface_png(&surf_overview, &out_dir.join("01_dock_overview.png"))?;

    // 2. Instant hover panel with '+ Add', 'Sort', and hover-enlarged image preview beside it!
    let media_cat = pick_demo_media_category(&cfg);
    let (hover_cat_idx, hover_preview_state, hover_frame) =
        if let Some((cat_idx, ref playlist)) = media_cat {
            let bar = &cfg.bars[0];
            let dock = layout::compute_dock_layout(bar, &monitor, 0.0, None);
            let hover_item_idx = bar.categories[cat_idx]
                .items
                .iter()
                .position(|i| i.kind.is_media())
                .unwrap_or(0);
            let tmp_ui = UiState {
                mode: PanelMode::HoverPeek {
                    bar_idx: 0,
                    category_idx: cat_idx,
                },
                hovered_bar_idx: Some(0),
                hovered_tile: Some(cat_idx),
                hovered_item: Some(hover_item_idx),
                ..Default::default()
            };
            let pl = layout::compute_panel_layout_for_state(
                &bar.categories[cat_idx],
                &dock,
                cat_idx,
                bar.dock_edge,
                &monitor,
                &tmp_ui,
            );
            let scale = monitor.dpi_scale();
            let item_sr = pl.item_rects.get(hover_item_idx).copied().map(|r| {
                Rect::new(
                    pl.screen_rect.left as f32 + r.x * scale,
                    pl.screen_rect.top as f32 + r.y * scale,
                    r.w * scale,
                    r.h * scale,
                )
            });
            let first = &playlist[0];
            let frame = load_snapshot_media_frame(&first.path);
            let hp = item_sr.map(|sr| HoverPreviewState {
                path: first.path.clone(),
                label: first.label.clone(),
                kind: first.kind,
                item_screen_rect: sr,
                muted: true,
            });
            (Some(cat_idx), hp, frame)
        } else {
            (find_category_index(&cfg, "Work", 1), None, None)
        };
    let state_hover = UiState {
        mode: hover_cat_idx.map_or(PanelMode::Closed, |category_idx| PanelMode::HoverPeek {
            bar_idx: 0,
            category_idx,
        }),
        hovered_bar_idx: Some(0),
        hovered_tile: hover_cat_idx,
        hovered_item: hover_preview_state.as_ref().map(|_| 0),
        hover_preview: hover_preview_state,
        ..Default::default()
    };
    let surf_hover = renderer.render_composite_preview(
        &cfg,
        &monitor,
        &state_hover,
        &icons,
        None,
        hover_frame.as_ref(),
    );
    Renderer::save_surface_png(&surf_hover, &out_dir.join("02_instant_hover_panel.png"))?;

    // 3. Expanded 5-column File Explorer with ← → back/forward buttons, breadcrumbs, folders & thumbnails
    let explorer_state =
        if let Some((cat_idx, root_dir, entries)) = pick_demo_explorer_target(&cfg) {
            icons.preload_entries_sync(&entries, item_px);
            let mut exp = ExplorerState::new(0, cat_idx, root_dir.clone(), entries);
            // Populate a clean forward history entry so both ← and → buttons render crisply!
            if let Some(sub) = exp.entries.iter().find(|e| e.is_dir).map(|e| e.path.clone()) {
                exp.history.push(sub);
            }
            exp.hovered_idx = (!exp.entries.is_empty()).then_some(0);
            exp.focus_idx = None;
            UiState {
                mode: PanelMode::Locked {
                    bar_idx: 0,
                    category_idx: cat_idx,
                    focus_idx: None,
                },
                hovered_bar_idx: Some(0),
                hovered_tile: Some(cat_idx),
                explorer: Some(exp),
                ..Default::default()
            }
        } else {
            let fallback_cat = find_category_index(&cfg, "Photos", 4).unwrap_or(0);
            UiState {
                mode: PanelMode::Locked {
                    bar_idx: 0,
                    category_idx: fallback_cat,
                    focus_idx: Some(0),
                },
                hovered_bar_idx: Some(0),
                hovered_tile: Some(fallback_cat),
                ..Default::default()
            }
        };
    let surf_explorer = renderer.render_composite_preview(
        &cfg,
        &monitor,
        &explorer_state,
        &icons,
        None,
        None,
    );
    Renderer::save_surface_png(&surf_explorer, &out_dir.join("03_in_app_explorer.png"))?;

    // 4. Built-in dark-glass Image / GIF Viewer inside the expanded panel
    let (viewer_state, viewer_frame) = if let Some((cat_idx, playlist)) = media_cat {
        // Prefer an animated GIF if present in the playlist, else first image.
        let start_idx = playlist
            .iter()
            .position(|m| is_gif_path(&m.path))
            .unwrap_or(0);
        let frame = load_snapshot_media_frame(&playlist[start_idx].path);
        let mv = MediaViewerState {
            origin: MediaViewerOrigin::Category {
                bar_idx: 0,
                category_idx: cat_idx,
            },
            playlist,
            current_idx: start_idx,
            muted: false,
            paused: false,
        };
        let ui = UiState {
            mode: PanelMode::Locked {
                bar_idx: 0,
                category_idx: cat_idx,
                focus_idx: None,
            },
            hovered_bar_idx: Some(0),
            hovered_tile: Some(cat_idx),
            media_viewer: Some(mv),
            ..Default::default()
        };
        (ui, frame)
    } else {
        (UiState::default(), None)
    };
    let surf_viewer = renderer.render_composite_preview(
        &cfg,
        &monitor,
        &viewer_state,
        &icons,
        viewer_frame.as_ref(),
        None,
    );
    Renderer::save_surface_png(&surf_viewer, &out_dir.join("04_media_viewer.png"))?;

    // 5. Sort Mode (unlocked top bar + drag handles + drop highlight) & multi-bar grid-snapped
    //    placement preview (second unlocked horizontal bar snapped to Bottom Center with live hint pill)
    let mut cfg_sort = cfg.clone();
    if let Some(primary) = cfg_sort.primary_bar_mut() {
        primary.locked = false;
        primary.position = None;
    }
    let second_cats = cfg_sort
        .primary_bar()
        .map(|b| {
            let take_n = b.categories.len().min(3);
            let start = b.categories.len().saturating_sub(take_n);
            b.categories[start..].to_vec()
        })
        .unwrap_or_default();
    let mut second_bar = DockBarConfig {
        id: "quick-bar".to_string(),
        name: "Quick Bar".to_string(),
        monitor_name: Some(monitor.name.clone()),
        dock_edge: DockEdge::Bottom,
        orientation: BarOrientation::Horizontal,
        position: None,
        locked: false,
        hide_monitor_icons: false,
        categories: second_cats,
    };
    let second_natural = layout::compute_dock_layout(&second_bar, &monitor, 0.0, None);
    let desired_bottom_center = (
        monitor.work_area.left
            + ((monitor.work_area.width() as f32 - second_natural.width * monitor.dpi_scale())
                * 0.5)
                .round() as i32,
        monitor.work_area.bottom
            - (second_natural.height * monitor.dpi_scale()).round() as i32
            - 12,
    );
    let snap = layout::snap_bar_position(
        desired_bottom_center,
        (second_natural.width, second_natural.height),
        &[monitor.clone()],
    );
    second_bar.position = Some(snap.rel_pos);
    second_bar.dock_edge = snap.inferred_edge;
    cfg_sort.bars.push(second_bar);

    let sort_cat = find_category_index(&cfg_sort, "Work", 1);
    let drop_cat = find_category_index(&cfg_sort, "Creative", 2)
        .filter(|&i| Some(i) != sort_cat)
        .map(|i| (0, i));
    let state_sort = UiState {
        mode: sort_cat.map_or(PanelMode::Closed, |category_idx| PanelMode::Locked {
            bar_idx: 0,
            category_idx,
            focus_idx: Some(0),
        }),
        edit_mode: true,
        drop_target_tile: drop_cat,
        dragging_bar: Some(BarDragState {
            bar_idx: 1,
            grab_offset_px: Point::new(24.0, 24.0),
            target_monitor_name: snap.monitor_name,
            snapped_rel_pos: snap.rel_pos,
            inferred_edge: snap.inferred_edge,
            snapped_x: snap.snapped_x,
            snapped_y: snap.snapped_y,
            hint_label: snap.hint_label,
        }),
        ..Default::default()
    };
    let surf_sort =
        renderer.render_composite_preview(&cfg_sort, &monitor, &state_sort, &icons, None, None);
    Renderer::save_surface_png(&surf_sort, &out_dir.join("05_sort_and_multi_bar.png"))?;

    Ok(())
}

/// Restores any masked/backed-up desktop icon regions and exits.
pub fn run_restore_icons() -> AppResult<()> {
    let _ = DesktopIconManager::restore_main_icons()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Category, DockBarConfig, DockEdge, ItemKind, Rect, TileItem};

    fn sample_config() -> AppConfig {
        let make_item = |id: &str, label: &str, kind: ItemKind, ext: &str| TileItem {
            id: id.into(),
            label: label.into(),
            path: PathBuf::from(format!("C:\\Demo\\Desktop\\{label}.{ext}")),
            kind,
        };
        AppConfig {
            version: 3,
            bars: vec![
                DockBarConfig {
                    id: "main".into(),
                    name: "Main Bar".into(),
                    monitor_name: None,
                    dock_edge: DockEdge::Top,
                    orientation: BarOrientation::Horizontal,
                    position: None,
                    locked: true,
                    hide_monitor_icons: true,
                    categories: vec![
                        Category {
                            id: "games".into(),
                            name: "Games".into(),
                            items: vec![
                                make_item("g1", "Arcade", ItemKind::App, "lnk"),
                                make_item("g2", "Racing", ItemKind::App, "lnk"),
                                make_item("g3", "Puzzle", ItemKind::App, "lnk"),
                                make_item("g4", "Strategy", ItemKind::App, "lnk"),
                                make_item("g5", "Co-op", ItemKind::App, "lnk"),
                            ],
                        },
                        Category {
                            id: "work".into(),
                            name: "Work".into(),
                            items: vec![
                                make_item("w1", "Code Editor", ItemKind::App, "lnk"),
                                make_item("w2", "Terminal", ItemKind::App, "lnk"),
                            ],
                        },
                        Category {
                            id: "media".into(),
                            name: "Media".into(),
                            items: vec![
                                make_item("m1", "Sunset", ItemKind::Image, "png"),
                                make_item("m2", "Clip", ItemKind::Video, "mp4"),
                            ],
                        },
                    ],
                },
                DockBarConfig {
                    id: "side".into(),
                    name: "Side Bar".into(),
                    monitor_name: Some("\\\\.\\DISPLAY2".into()),
                    dock_edge: DockEdge::Top,
                    orientation: BarOrientation::Horizontal,
                    position: None,
                    locked: true,
                    hide_monitor_icons: false,
                    categories: vec![Category {
                        id: "notes".into(),
                        name: "Notes".into(),
                        items: vec![make_item("n1", "Journal", ItemKind::File, "txt")],
                    }],
                },
            ],
            dock_edge: DockEdge::Top,
            hide_main_icons: true,
            categories: Vec::new(),
        }
    }

    fn sample_dock_layout() -> DockLayout {
        let cfg = sample_config();
        let mon = MonitorInfo::fallback_primary();
        layout::compute_dock_layout(&cfg.bars[0], &mon, 0.0, None)
    }

    fn sample_panel_layout(cfg: &AppConfig, cat_idx: usize, dock: &DockLayout) -> PanelLayout {
        let mon = MonitorInfo::fallback_primary();
        let ui = UiState {
            mode: PanelMode::Locked {
                bar_idx: 0,
                category_idx: cat_idx,
                focus_idx: Some(0),
            },
            ..Default::default()
        };
        layout::compute_panel_layout_for_state(
            &cfg.bars[0].categories[cat_idx],
            dock,
            cat_idx,
            DockEdge::Top,
            &mon,
            &ui,
        )
    }

    #[test]
    fn instant_hover_open_switch_and_leave_grace_never_launches() {
        assert_eq!(HOVER_OPEN_DELAY_MS, 0);
        assert_eq!(HOVER_SWITCH_DELAY_MS, 0);
        assert_eq!(LEAVE_GRACE_MS, 160);

        let cfg = sample_config();
        let dock = sample_dock_layout();
        let panel = sample_panel_layout(&cfg, 0, &dock);
        let docks = vec![dock];
        let mut ctrl = InteractionController::new();

        // Hover over tile 0 at t=100ms: opens IMMEDIATELY (0ms delay).
        let a1 = ctrl.on_dock_hover(0, DockHit::Tile(0), 3, 100);
        assert_eq!(
            ctrl.ui.mode,
            PanelMode::HoverPeek {
                bar_idx: 0,
                category_idx: 0
            }
        );
        assert!(a1.contains(&AppAction::ShowPanelHover));
        assert!(a1.contains(&AppAction::SetPollTimer(true)));
        assert!(!a1.iter().any(|a| matches!(a, AppAction::LaunchItem { .. })));

        // Hover over an item inside the panel: NEVER launches anything!
        let a_item_hover = ctrl.on_panel_hover(PanelHit::Item(0));
        assert_eq!(ctrl.ui.hovered_item, Some(0));
        assert!(!a_item_hover
            .iter()
            .any(|a| matches!(a, AppAction::LaunchItem { .. })));

        // Glide to tile 1 at t=200ms: switches IMMEDIATELY (0ms delay).
        let a2 = ctrl.on_dock_hover(0, DockHit::Tile(1), 3, 200);
        assert_eq!(
            ctrl.ui.mode,
            PanelMode::HoverPeek {
                bar_idx: 0,
                category_idx: 1
            }
        );
        assert!(a2.contains(&AppAction::ShowPanelHover));

        // Cursor sitting inside hover preview window keeps HoverPeek open!
        let preview_rect = Rect::new(1200.0, 200.0, 320.0, 240.0);
        let in_preview = Point::new(1300.0, 300.0);
        let _ = ctrl.tick(Some(in_preview), &docks, Some(&panel), Some(preview_rect), 400, false);
        let _ = ctrl.tick(Some(in_preview), &docks, Some(&panel), Some(preview_rect), 700, false);
        assert_eq!(
            ctrl.ui.mode,
            PanelMode::HoverPeek {
                bar_idx: 0,
                category_idx: 1
            }
        );

        // Pointer leaves hover zone (far away on wallpaper) -> 160ms leave grace then closes.
        let far = Point::new(40.0, 900.0);
        let _ = ctrl.tick(Some(far), &docks, Some(&panel), None, 800, false);
        let _ = ctrl.tick(Some(far), &docks, Some(&panel), None, 950, false);
        assert!(ctrl.ui.mode.is_open());
        let a_close = ctrl.tick(Some(far), &docks, Some(&panel), None, 960, false);
        assert_eq!(ctrl.ui.mode, PanelMode::Closed);
        assert!(a_close.contains(&AppAction::HidePanel));
        assert!(a_close.contains(&AppAction::SetPollTimer(false)));
    }

    #[test]
    fn explorer_xbutton_back_and_forward_history_works() {
        let cfg = sample_config();
        let mut ctrl = InteractionController::new();

        let root_dir = PathBuf::from("C:\\Demo\\Projects");
        let sub_a = root_dir.join("Design");
        let sub_b = sub_a.join("Exports");

        let _ = ctrl.enter_explorer(0, 1, root_dir.clone(), Vec::new(), None);
        let _ = ctrl.navigate_explorer_to(sub_a.clone(), Vec::new(), None);
        let _ = ctrl.navigate_explorer_to(sub_b.clone(), Vec::new(), None);
        assert_eq!(
            ctrl.ui.explorer.as_ref().unwrap().current_dir(),
            Some(sub_b.as_path())
        );

        // Mouse XBUTTON1 (Back) -> navigates to Design without pushing history!
        let a_back1 = ctrl.on_mouse_xbutton(true, &cfg);
        assert!(a_back1.contains(&AppAction::ExplorerNavigateDir {
            dir: sub_a.clone(),
            record_history: false,
        }));
        assert!(ctrl.ui.explorer.as_ref().unwrap().can_go_forward());

        // Mouse XBUTTON2 (Forward) -> returns to Exports!
        let a_fwd = ctrl.on_mouse_xbutton(false, &cfg);
        assert!(a_fwd.contains(&AppAction::ExplorerNavigateDir {
            dir: sub_b.clone(),
            record_history: false,
        }));

        // Alt+Left twice -> back to Design, then back to root_dir, then exits to Category 1!
        let _ = ctrl.on_key_down(KeyNav::AltLeft, &cfg, None);
        let _ = ctrl.on_key_down(KeyNav::AltLeft, &cfg, None);
        assert_eq!(
            ctrl.ui.explorer.as_ref().unwrap().current_dir(),
            Some(root_dir.as_path())
        );
        let a_exit = ctrl.on_key_down(KeyNav::AltLeft, &cfg, None);
        assert!(!ctrl.ui.is_explorer_open());
        assert_eq!(ctrl.ui.mode.active_target(), Some((0, 1)));
        assert!(a_exit.contains(&AppAction::RepaintPanel));
    }

    #[test]
    fn clicking_media_opens_builtin_viewer_unmuted_with_prev_next_and_xbutton_back() {
        let cfg = sample_config();
        let dock = sample_dock_layout();
        let panel = sample_panel_layout(&cfg, 2, &dock);
        let docks = vec![dock];
        let mut ctrl = InteractionController::new();

        // Lock Media category (bar 0, cat 2: [Sunset.png, Clip.mp4]).
        let mut open_a = Vec::new();
        ctrl.open_locked(0, 2, &cfg, &mut open_a);

        // Click item 1 (Clip.mp4) -> opens Media Viewer UNMUTED with 2-item playlist!
        let _ = ctrl.on_panel_left_down(PanelHit::Item(1), Point::new(700.0, 220.0), &cfg);
        let a_open = ctrl.on_panel_left_up(
            PanelHit::Item(1),
            Point::new(120.0, 80.0),
            Point::new(700.0, 220.0),
            &docks,
            Some(&panel),
            &cfg,
        );
        assert!(a_open.contains(&AppAction::StartMediaViewer));
        let mv = ctrl.ui.media_viewer.as_ref().unwrap();
        assert_eq!(mv.playlist.len(), 2);
        assert_eq!(mv.current_idx, 1);
        assert!(!mv.muted);
        assert!(!mv.paused);

        // Space toggles pause, M toggles mute.
        let a_pause = ctrl.on_key_down(KeyNav::Space, &cfg, None);
        assert!(a_pause.contains(&AppAction::MediaViewerSetPaused(true)));
        let a_mute = ctrl.on_key_down(KeyNav::ToggleMute, &cfg, None);
        assert!(a_mute.contains(&AppAction::MediaViewerSetMuted(true)));

        // XBUTTON2 steps to next item (wraps 1 -> 0).
        let a_next = ctrl.on_mouse_xbutton(false, &cfg);
        assert!(a_next.contains(&AppAction::StartMediaViewer));
        assert_eq!(ctrl.ui.media_viewer.as_ref().unwrap().current_idx, 0);

        // XBUTTON1 exits Media Viewer back to originating Media category (bar 0, cat 2).
        let a_back = ctrl.on_mouse_xbutton(true, &cfg);
        assert!(a_back.contains(&AppAction::StopMediaViewer));
        assert!(ctrl.ui.media_viewer.is_none());
        assert_eq!(ctrl.ui.mode.active_target(), Some((0, 2)));
    }

    #[test]
    fn dock_controls_and_bar_menu_entries_are_wired() {
        let cfg = sample_config();
        let dock = sample_dock_layout();
        let mut ctrl = InteractionController::new();

        // Clicking DragHandle when bar is locked opens Bar Menu.
        let _ = ctrl.on_dock_left_down(0, DockHit::DragHandle, Point::new(100.0, 50.0), 3);
        let (_, outcome) = ctrl.on_dock_left_up(
            0,
            DockHit::DragHandle,
            Point::new(20.0, 50.0),
            Point::new(100.0, 50.0),
            &dock,
            &cfg,
        );
        assert_eq!(outcome, DockUpOutcome::OpenBarMenu(0));

        // Clicking AddCategory triggers AddCategory(0).
        let _ = ctrl.on_dock_left_down(0, DockHit::AddCategory, Point::new(980.0, 60.0), 3);
        let (_, outcome_add) = ctrl.on_dock_left_up(
            0,
            DockHit::AddCategory,
            Point::new(320.0, 50.0),
            Point::new(980.0, 60.0),
            &dock,
            &cfg,
        );
        assert_eq!(outcome_add, DockUpOutcome::AddCategory(0));

        // Clicking LockToggle triggers LockBar(0).
        let _ = ctrl.on_dock_left_down(0, DockHit::LockToggle, Point::new(200.0, 60.0), 3);
        let (_, outcome_lock) = ctrl.on_dock_left_up(
            0,
            DockHit::LockToggle,
            Point::new(50.0, 50.0),
            Point::new(200.0, 60.0),
            &dock,
            &cfg,
        );
        assert_eq!(outcome_lock, DockUpOutcome::LockBar(0));

        // Dark-glass Bar Menu contains all expected entries.
        let monitors = vec![MonitorInfo::fallback_primary()];
        let entries = build_bar_menu_entries(
            true,
            BarOrientation::Horizontal,
            true,
            false,
            true,
            &monitors,
        );
        assert!(entries.iter().any(|e| matches!(
            e,
            MenuEntry::Action { label, .. } if label == "Unlock to Move Bar"
        )));
        assert!(entries.iter().any(|e| matches!(
            e,
            MenuEntry::Action { label, danger: true, .. } if label == "Delete Bar"
        )));
    }

    #[test]
    fn modal_menu_open_suppresses_dock_hover_clicks_and_nested_menus() {
        let cfg = sample_config();
        let dock = sample_dock_layout();
        let panel = sample_panel_layout(&cfg, 0, &dock);
        let docks = vec![dock.clone()];
        let mut ctrl = InteractionController::new();

        // While modal_menu_open is true, hovering a dock tile must NEVER open a HoverPeek panel.
        ctrl.set_modal_menu_open(true);
        assert!(ctrl.modal_menu_open);

        let a_hover = ctrl.on_dock_hover(0, DockHit::Tile(0), 3, 100);
        assert!(a_hover.is_empty());
        assert_eq!(ctrl.ui.mode, PanelMode::Closed);
        assert_eq!(ctrl.ui.hovered_tile, None);

        // Clicking DragHandle while modal_menu_open is true must NEVER queue a nested BarMenu.
        let a_down = ctrl.on_dock_left_down(0, DockHit::DragHandle, Point::new(100.0, 50.0), 3);
        assert!(a_down.is_empty());
        let (a_up, outcome_bar) = ctrl.on_dock_left_up(
            0,
            DockHit::DragHandle,
            Point::new(20.0, 50.0),
            Point::new(100.0, 50.0),
            &dock,
            &cfg,
        );
        assert!(a_up.is_empty());
        assert_eq!(outcome_bar, DockUpOutcome::None);

        // Clicking AddCategory or Tile while modal_menu_open is true must also do nothing.
        let _ = ctrl.on_dock_left_down(0, DockHit::AddCategory, Point::new(980.0, 60.0), 3);
        let (_, outcome_add) = ctrl.on_dock_left_up(
            0,
            DockHit::AddCategory,
            Point::new(320.0, 50.0),
            Point::new(980.0, 60.0),
            &dock,
            &cfg,
        );
        assert_eq!(outcome_add, DockUpOutcome::None);

        let _ = ctrl.on_dock_left_down(0, DockHit::Tile(1), Point::new(200.0, 50.0), 3);
        let (a_tile_up, _) = ctrl.on_dock_left_up(
            0,
            DockHit::Tile(1),
            Point::new(200.0, 50.0),
            Point::new(200.0, 50.0),
            &dock,
            &cfg,
        );
        assert!(a_tile_up.is_empty());
        assert_eq!(ctrl.ui.mode, PanelMode::Closed);

        // Panel hover, click, key, and tick must also be suppressed while modal_menu_open is true.
        assert!(ctrl.on_panel_hover(PanelHit::Item(0)).is_empty());
        assert!(ctrl
            .on_panel_left_down(PanelHit::Item(0), Point::new(400.0, 200.0), &cfg)
            .is_empty());
        assert!(ctrl
            .on_panel_left_up(
                PanelHit::Item(0),
                Point::new(100.0, 100.0),
                Point::new(400.0, 200.0),
                &docks,
                Some(&panel),
                &cfg,
            )
            .is_empty());
        assert!(ctrl
            .on_key_down(KeyNav::Escape, &cfg, Some(&panel))
            .is_empty());
        assert!(ctrl
            .tick(Some(Point::new(10.0, 10.0)), &docks, Some(&panel), None, 500, false)
            .is_empty());

        // Once modal_menu_open clears, normal hover and DragHandle bar menu clicks work immediately.
        ctrl.set_modal_menu_open(false);
        let a_hover_after = ctrl.on_dock_hover(0, DockHit::Tile(0), 3, 600);
        assert!(a_hover_after.contains(&AppAction::ShowPanelHover));
        assert_eq!(
            ctrl.ui.mode,
            PanelMode::HoverPeek {
                bar_idx: 0,
                category_idx: 0
            }
        );

        let _ = ctrl.on_dock_left_down(0, DockHit::DragHandle, Point::new(100.0, 50.0), 3);
        let (_, outcome_after) = ctrl.on_dock_left_up(
            0,
            DockHit::DragHandle,
            Point::new(20.0, 50.0),
            Point::new(100.0, 50.0),
            &dock,
            &cfg,
        );
        assert_eq!(outcome_after, DockUpOutcome::OpenBarMenu(0));
    }

    #[test]
    fn crash_log_formatting_and_append_writes_structured_report() {
        let entry1 = format_crash_entry(
            "main",
            "simulated panic payload",
            Some("src/app.rs:42:5"),
            "0: tiledock::test_frame\n",
        );
        assert!(entry1.contains("thread=main"));
        assert!(entry1.contains("location: src/app.rs:42:5"));
        assert!(entry1.contains("message: simulated panic payload"));
        assert!(entry1.contains("tiledock::test_frame"));

        let tmp = std::env::temp_dir()
            .join(format!("tiledock-crash-log-test-{}", std::process::id()))
            .join("nested")
            .join("crash.log");
        if let Some(parent) = tmp.parent().and_then(|p| p.parent()) {
            let _ = std::fs::remove_dir_all(parent);
        }

        append_crash_log_to(&tmp, &entry1).expect("first crash log append should succeed");
        let entry2 = format_crash_entry("worker", "second crash", None, "bt2");
        append_crash_log_to(&tmp, &entry2).expect("second crash log append should succeed");

        let content = std::fs::read_to_string(&tmp).expect("crash.log should be readable");
        assert!(content.contains("simulated panic payload"));
        assert!(content.contains("second crash"));

        if let Some(parent) = tmp.parent().and_then(|p| p.parent()) {
            let _ = std::fs::remove_dir_all(parent);
        }
    }

    #[test]
    fn vertical_bar_user_geometry_and_panel_interactions_never_panic() {
        let mut cfg = sample_config();
        let bar = &mut cfg.bars[0];
        bar.orientation = BarOrientation::Vertical;
        bar.dock_edge = DockEdge::Left;
        bar.position = Some((570, 12));
        bar.locked = true;

        let mon = MonitorInfo {
            name: "\\\\.\\DISPLAY1".into(),
            bounds: crate::types::ScreenRect::new(0, 0, 1920, 1080),
            work_area: crate::types::ScreenRect::new(0, 0, 1920, 1080),
            dpi: 96,
            is_primary: true,
        };
        let dock = layout::compute_dock_layout(&cfg.bars[0], &mon, 0.0, None);
        assert!(!dock.is_horizontal);
        assert!(dock.screen_rect.width() > 0 && dock.screen_rect.height() > 0);

        let mut ctrl = InteractionController::new();
        let hover_actions = ctrl.on_dock_hover(0, DockHit::Tile(0), cfg.bars[0].categories.len(), 0);
        assert!(hover_actions.contains(&AppAction::ShowPanelHover));
        let panel = layout::compute_panel_layout_for_state(
            &cfg.bars[0].categories[0],
            &dock,
            0,
            cfg.bars[0].dock_edge,
            &mon,
            &ctrl.ui,
        );
        assert!(panel.screen_rect.width() > 0 && panel.screen_rect.height() > 0);
    }

    #[test]
    fn stale_press_clears_on_mousemove_without_mk_lbutton_restoring_hover_peek() {
        let cfg = sample_config();
        let mut ctrl = InteractionController::new();

        // Simulate user pressing down on dock tile 0 and releasing outside without WM_LBUTTONUP.
        let _ = ctrl.on_dock_left_down(0, DockHit::Tile(0), Point::new(120.0, 40.0), 3);
        assert!(ctrl.has_active_press());

        // While MK_LBUTTON is still held, clear_stale_press_if_unpressed must keep press intact.
        let keep_actions = ctrl.clear_stale_press_if_unpressed(true);
        assert!(keep_actions.is_empty());
        assert!(ctrl.has_active_press());

        // Next WM_MOUSEMOVE arrives with MK_LBUTTON == 0 -> stale press MUST be cleared immediately!
        let _ = ctrl.clear_stale_press_if_unpressed(false);
        assert!(!ctrl.has_active_press());

        // Hover-to-peek now works immediately instead of being permanently dead!
        let hover_actions = ctrl.on_dock_hover(0, DockHit::Tile(1), 3, 250);
        assert!(hover_actions.contains(&AppAction::ShowPanelHover));
        assert_eq!(
            ctrl.ui.mode,
            PanelMode::HoverPeek {
                bar_idx: 0,
                category_idx: 1
            }
        );

        // Also verify stale dragging_bar / dragging_item clears when MK_LBUTTON == 0!
        ctrl.ui.dragging_bar = Some(BarDragState {
            bar_idx: 0,
            grab_offset_px: Point::new(10.0, 10.0),
            target_monitor_name: "\\\\.\\DISPLAY1".into(),
            snapped_rel_pos: (100, 12),
            inferred_edge: DockEdge::Top,
            snapped_x: None,
            snapped_y: None,
            hint_label: String::new(),
        });
        let clear_drag = ctrl.clear_stale_press_if_unpressed(false);
        assert!(ctrl.ui.dragging_bar.is_none());
        assert!(clear_drag.contains(&AppAction::RepaintAllDocks));

        // Also verify panel ExplorerEntry press arms capture and clears cleanly on unpressed move.
        let _ = ctrl.enter_explorer(
            0,
            0,
            PathBuf::from("C:\\Demo"),
            vec![ExplorerEntry {
                name: "Notes.txt".into(),
                path: PathBuf::from("C:\\Demo\\Notes.txt"),
                kind: ItemKind::File,
                is_dir: false,
                size_bytes: Some(12),
            }],
            None,
        );
        let _ = ctrl.on_panel_left_down(
            PanelHit::ExplorerEntry(0),
            Point::new(200.0, 200.0),
            &cfg,
        );
        assert!(ctrl.has_active_press());
        let _ = ctrl.clear_stale_press_if_unpressed(false);
        assert!(!ctrl.has_active_press());
    }

    #[test]
    fn guardian_backoff_schedule_and_crash_loop_stop_limit() {
        let mut tracker = GuardianRestartTracker::new();
        // Crashes 1..4 inside 60s follow 1s, 2s, 5s, 5s backoff.
        assert_eq!(tracker.record_crash(10), Some(1));
        assert_eq!(tracker.record_crash(12), Some(2));
        assert_eq!(tracker.record_crash(15), Some(5));
        assert_eq!(tracker.record_crash(25), Some(5));
        // 5th crash inside 60s window halts restarts (returns None) so icons stay restored.
        assert_eq!(tracker.record_crash(50), None);

        // Once > 60s elapses since previous crashes, sliding window clears and restarts resume at 1s.
        let mut fresh_window = GuardianRestartTracker::new();
        assert_eq!(fresh_window.record_crash(0), Some(1));
        assert_eq!(fresh_window.record_crash(5), Some(2));
        assert_eq!(fresh_window.record_crash(100), Some(1));
        assert_eq!(fresh_window.recent_crash_count(), 1);
    }

    #[test]
    fn modal_open_atomic_guard_always_resets_even_on_panic_or_borrowed_runtime() {
        let modal_open = Arc::new(AtomicBool::new(true));
        {
            let _guard = ModalMenuFlagGuard::new_atomic_only(Arc::clone(&modal_open));
            assert!(modal_open.load(Ordering::SeqCst));
        }
        assert!(!modal_open.load(Ordering::SeqCst));

        // Even when SharedRuntime is mutably borrowed AND the scope unwinds via panic,
        // ModalMenuFlagGuard MUST unconditionally reset the atomic flag to false!
        let shared: SharedRuntime = Rc::new(RefCell::new(None));
        let _active_borrow = shared.borrow_mut();
        modal_open.store(true, Ordering::SeqCst);
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            let _guard = ModalMenuFlagGuard::new(Arc::clone(&modal_open), &shared);
            panic!("simulated modal menu panic while runtime is borrowed");
        }));
        assert!(res.is_err());
        assert!(
            !modal_open.load(Ordering::SeqCst),
            "atomic modal_open flag must ALWAYS clear on Drop even under RefCell borrow + panic"
        );
    }

    #[test]
    fn seh_crash_entry_formats_hex_code_rip_and_pid() {
        let report = format_seh_crash_entry(0xC000_0005, 0x0000_7FF6_1234_5678, Some(0x0000_7FF6_1234_5678), 4242);
        assert!(report.contains("0xC0000005"));
        assert!(report.contains("0x00007FF612345678"));
        assert!(report.contains("rip: 0x00007FF612345678"));
        assert!(report.contains("pid=4242"));
    }
}
