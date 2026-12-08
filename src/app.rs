//! Top-level application controller: Win32 message loop, instant hover/click/keyboard/drag-drop
//! state machine, in-app expanding File Explorer, category management & categorize menus,
//! `--snapshot` / `--snapshot-demo` preview renderers, and `--restore-icons`.
//!
//! Owned by Builder 3 (`win-host`).

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DefWindowProcW, DestroyMenu, GetCursorPos, GetWindowLongPtrW,
    PostMessageW, SetForegroundWindow, TrackPopupMenuEx, GWLP_USERDATA, HMENU, MA_NOACTIVATE,
    MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WA_INACTIVE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CONTEXTMENU,
    WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DROPFILES, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NULL, WM_RBUTTONUP, WM_TIMER,
};

use crate::catalog;
use crate::config;
use crate::desktop_icons::{self, DesktopIconManager};
use crate::icons::IconCache;
use crate::launcher;
use crate::layout::{self, DockLayout, PanelLayout};
use crate::render::Renderer;
use crate::theme::Theme;
use crate::tray::{TrayCommand, TrayIcon};
use crate::types::{
    AppConfig, AppError, AppResult, DockHit, DragItem, ExplorerEntry, ExplorerState, ItemKind,
    MonitorInfo, PanelHit, PanelMode, Point, TileItem, UiState,
};
use crate::window::{
    self, LayeredWindow, DOCK_CLASS_NAME, PANEL_CLASS_NAME, WM_APP_ICON_READY, WM_APP_TRAY_ICON,
};

/// Delay before opening a flyout panel on initial dock tile hover (0ms = instant on `WM_MOUSEMOVE`).
pub const HOVER_OPEN_DELAY_MS: u64 = 0;
/// Delay when gliding across adjacent dock tiles while hover-peek is already open (0ms = instant).
pub const HOVER_SWITCH_DELAY_MS: u64 = 0;
/// Compatibility alias for `HOVER_SWITCH_DELAY_MS`.
pub const HOVER_SWITCH_DEBOUNCE_MS: u64 = HOVER_SWITCH_DELAY_MS;
/// Grace period before closing hover-peek after pointer leaves `tile ∪ hover_bridge ∪ panel`.
pub const LEAVE_GRACE_MS: u64 = 160;
/// Compatibility alias for `LEAVE_GRACE_MS`.
pub const HOVER_LEAVE_GRACE_MS: u64 = LEAVE_GRACE_MS;
/// Polling timer cadence (active ONLY while panel is open in hover-peek).
pub const POLL_TIMER_INTERVAL_MS: u32 = 40;
/// Pointer movement distance in physical pixels before a press transitions into an internal drag.
pub const DRAG_THRESHOLD_PX: f32 = 6.0;

const TIMER_HOVER_POLL: usize = 1;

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

/// Logical keyboard navigation keys handled by the locked flyout panel & in-app explorer.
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
}

/// Side-effect commands returned by the pure `InteractionController` for the Win32 host to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppAction {
    RepaintDock,
    RepaintPanel,
    ShowPanelHover,
    ShowPanelLocked,
    HidePanel,
    LaunchItem {
        category_idx: usize,
        item_idx: usize,
    },
    OpenExplorer {
        category_idx: usize,
        dir: PathBuf,
    },
    ExplorerNavigateDir {
        dir: PathBuf,
        push: bool,
    },
    ExplorerOpenInShell {
        dir: PathBuf,
    },
    LaunchExplorerEntry {
        entry: ExplorerEntry,
    },
    ReorderItem {
        category_idx: usize,
        from_idx: usize,
        to_idx: usize,
    },
    MoveItemToCategory {
        from_category: usize,
        item_idx: usize,
        to_category: usize,
    },
    ReorderCategory {
        from_idx: usize,
        to_idx: usize,
    },
    SetPollTimer(bool),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PressTarget {
    PanelItem {
        category_idx: usize,
        item_idx: usize,
        start_screen: Point,
    },
    ExplorerEntry {
        entry_idx: usize,
    },
    DockTile {
        category_idx: usize,
        start_screen: Point,
    },
    DockAddCategory,
}

/// Returns `true` if clicking or activating `item` should expand into the built-in File Explorer.
/// `ItemKind::ShellSpecial` (e.g. Recycle Bin) always returns `false` so it launches via Shell.
fn is_expandable_folder(item: &TileItem) -> bool {
    item.kind == ItemKind::Folder && item.path.is_dir()
}

/// Pure, deterministic interaction state machine for instant hover-peek, click-to-lock,
/// in-app expanding File Explorer, keyboard nav, mouse wheel scrolling, and drag-and-drop sorting.
#[derive(Debug, Default)]
pub struct InteractionController {
    pub ui: UiState,
    leave_started_at: Option<u64>,
    press: Option<PressTarget>,
}

impl InteractionController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_polling_needed(&self) -> bool {
        matches!(self.ui.mode, PanelMode::HoverPeek { .. })
    }

    /// Handles pointer motion over the dock window. Opens/switches immediately (0ms delay).
    /// NEVER launches items. NEVER closes or overwrites a locked panel or locked File Explorer.
    pub fn on_dock_hover(
        &mut self,
        hit: DockHit,
        cat_count: usize,
        _now_ms: u64,
    ) -> Vec<AppAction> {
        let mut actions = Vec::new();
        let new_hovered = match hit {
            DockHit::Tile(i) if i < cat_count => Some(i),
            _ => None,
        };
        let new_add_hover = matches!(hit, DockHit::AddCategory);

        let mut dock_changed = false;
        if self.ui.hovered_tile != new_hovered {
            self.ui.hovered_tile = new_hovered;
            dock_changed = true;
        }
        if self.ui.hovered_add_category != new_add_hover {
            self.ui.hovered_add_category = new_add_hover;
            dock_changed = true;
        }

        match self.ui.mode {
            PanelMode::Closed => {
                if let Some(tile_idx) = new_hovered {
                    self.leave_started_at = None;
                    self.ui.mode = PanelMode::HoverPeek {
                        category_idx: tile_idx,
                    };
                    self.ui.scroll_offset = 0.0;
                    self.ui.hovered_item = None;
                    self.ui.hovered_panel_hit = None;
                    self.ui.explorer = None;
                    actions.push(AppAction::ShowPanelHover);
                    actions.push(AppAction::RepaintDock);
                    actions.push(AppAction::RepaintPanel);
                    actions.push(AppAction::SetPollTimer(true));
                    return actions;
                }
            }
            PanelMode::HoverPeek { category_idx } => {
                if let Some(tile_idx) = new_hovered {
                    self.leave_started_at = None;
                    if tile_idx != category_idx {
                        self.ui.mode = PanelMode::HoverPeek {
                            category_idx: tile_idx,
                        };
                        self.ui.scroll_offset = 0.0;
                        self.ui.hovered_item = None;
                        self.ui.hovered_panel_hit = None;
                        self.ui.explorer = None;
                        actions.push(AppAction::ShowPanelHover);
                        actions.push(AppAction::RepaintDock);
                        actions.push(AppAction::RepaintPanel);
                        actions.push(AppAction::SetPollTimer(true));
                        return actions;
                    }
                }
            }
            PanelMode::Locked { .. } => {
                // Locked panels (including an open in-app File Explorer) stay untouched on dock hover.
            }
        }

        if dock_changed {
            actions.push(AppAction::RepaintDock);
        }
        actions
    }

    /// Handles `WM_MOUSELEAVE` on the dock window.
    pub fn on_dock_mouse_leave(&mut self) -> Vec<AppAction> {
        let mut actions = Vec::new();
        let had_tile = self.ui.hovered_tile.take().is_some();
        let had_add = std::mem::replace(&mut self.ui.hovered_add_category, false);
        if had_tile || had_add {
            actions.push(AppAction::RepaintDock);
        }
        if !self.is_polling_needed() {
            actions.push(AppAction::SetPollTimer(false));
        }
        actions
    }

    /// Handles pointer motion over the open panel window. NEVER launches items.
    pub fn on_panel_hover(&mut self, hit: PanelHit) -> Vec<AppAction> {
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

        if let Some(exp) = &mut self.ui.explorer {
            let next_exp_hover = match hit {
                PanelHit::ExplorerEntry(i) => Some(i),
                _ => None,
            };
            if exp.hovered_idx != next_exp_hover {
                exp.hovered_idx = next_exp_hover;
                changed = true;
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
    pub fn on_panel_mouse_leave(&mut self) -> Vec<AppAction> {
        let mut changed = false;
        if self.ui.hovered_item.take().is_some() {
            changed = true;
        }
        if self.ui.hovered_panel_hit.take().is_some() {
            changed = true;
        }
        if let Some(exp) = &mut self.ui.explorer {
            if exp.hovered_idx.take().is_some() {
                changed = true;
            }
        }
        if changed {
            vec![AppAction::RepaintPanel]
        } else {
            Vec::new()
        }
    }

    /// Periodic tick driving smooth `LEAVE_GRACE_MS` (160ms) dismissal while in `HoverPeek`.
    /// NEVER launches items.
    pub fn tick(
        &mut self,
        cursor_screen: Option<Point>,
        dock: &DockLayout,
        panel: Option<&PanelLayout>,
        _cat_count: usize,
        now_ms: u64,
        modal_menu_open: bool,
    ) -> Vec<AppAction> {
        let mut actions = Vec::new();
        if modal_menu_open {
            return actions;
        }

        if let PanelMode::HoverPeek { category_idx } = self.ui.mode {
            if self.ui.dragging_item.is_some() {
                self.leave_started_at = None;
                return actions;
            }

            let in_hover_zone = cursor_screen.is_some_and(|pt| {
                let in_tile_or_panel_or_bridge = panel
                    .is_some_and(|pl| layout::is_cursor_in_hover_zone(pt, dock, pl, category_idx));
                let in_tile_only = dock
                    .tile_screen_rects
                    .get(category_idx)
                    .is_some_and(|r| r.inflate(6.0).contains(pt));
                in_tile_or_panel_or_bridge || in_tile_only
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

    /// Handles left button press on the dock window.
    pub fn on_dock_left_down(
        &mut self,
        hit: DockHit,
        screen_pt: Point,
        cat_count: usize,
    ) -> Vec<AppAction> {
        self.leave_started_at = None;
        match hit {
            DockHit::Tile(tile_idx) if tile_idx < cat_count => {
                self.press = Some(PressTarget::DockTile {
                    category_idx: tile_idx,
                    start_screen: screen_pt,
                });
            }
            DockHit::AddCategory => {
                self.press = Some(PressTarget::DockAddCategory);
            }
            _ => {
                self.press = None;
            }
        }
        Vec::new()
    }

    /// Handles left button release on the dock window (click-to-lock toggle or edit-mode tile reorder).
    /// Returns `(actions, clicked_add_category)` so the host can open the modal New Category dialog.
    pub fn on_dock_left_up(
        &mut self,
        hit: DockHit,
        logical_pt: Point,
        screen_pt: Point,
        dock: &DockLayout,
        config: &AppConfig,
    ) -> (Vec<AppAction>, bool) {
        let mut actions = Vec::new();
        let press = self.press.take();

        if let Some(from_tile) = self.ui.dragging_tile.take() {
            self.ui.drop_target_tile = None;
            let target_tile = layout::dock_reorder_index(dock, logical_pt, config.dock_edge)
                .or_else(|| layout::dock_drop_tile_at_screen(dock, screen_pt))
                .or(match hit {
                    DockHit::Tile(i) => Some(i),
                    _ => None,
                });
            if let Some(to_tile) = target_tile {
                if to_tile != from_tile && to_tile < config.categories.len() {
                    actions.push(AppAction::ReorderCategory {
                        from_idx: from_tile,
                        to_idx: to_tile,
                    });
                }
            }
            actions.push(AppAction::RepaintDock);
            return (actions, false);
        }

        match press {
            Some(PressTarget::DockAddCategory) if hit == DockHit::AddCategory => {
                return (actions, true);
            }
            Some(PressTarget::DockTile { category_idx, .. }) => {
                if category_idx < config.categories.len() {
                    if matches!(self.ui.mode, PanelMode::Locked { category_idx: cur, .. } if cur == category_idx)
                    {
                        self.close_panel_internal(&mut actions);
                    } else {
                        self.open_locked(category_idx, config, &mut actions);
                    }
                }
            }
            _ => {}
        }

        (actions, false)
    }

    /// Opens and locks a category panel with keyboard focus (exiting any open explorer).
    pub fn open_locked(
        &mut self,
        category_idx: usize,
        config: &AppConfig,
        actions: &mut Vec<AppAction>,
    ) {
        if category_idx >= config.categories.len() {
            return;
        }
        let item_count = config.categories[category_idx].items.len();
        self.leave_started_at = None;
        self.ui.explorer = None;
        self.ui.mode = PanelMode::Locked {
            category_idx,
            focus_idx: (item_count > 0).then_some(0),
        };
        self.ui.scroll_offset = 0.0;
        self.ui.hovered_item = None;
        self.ui.hovered_panel_hit = None;
        actions.push(AppAction::SetPollTimer(false));
        actions.push(AppAction::ShowPanelLocked);
        actions.push(AppAction::RepaintDock);
        actions.push(AppAction::RepaintPanel);
    }

    /// Enters the in-app File Explorer rooted at `root_dir`, locking the panel in place.
    pub fn enter_explorer(
        &mut self,
        category_idx: usize,
        root_dir: PathBuf,
        entries: Vec<ExplorerEntry>,
        error: Option<String>,
    ) -> Vec<AppAction> {
        let mut exp = ExplorerState::new(category_idx, root_dir, entries);
        exp.error = error;
        self.leave_started_at = None;
        self.press = None;
        self.ui.dragging_item = None;
        self.ui.drop_target_tile = None;
        self.ui.hovered_item = None;
        self.ui.hovered_panel_hit = None;
        self.ui.mode = PanelMode::Locked {
            category_idx,
            focus_idx: None,
        };
        self.ui.explorer = Some(exp);
        vec![
            AppAction::SetPollTimer(false),
            AppAction::ShowPanelLocked,
            AppAction::RepaintDock,
            AppAction::RepaintPanel,
        ]
    }

    /// Pushes a subfolder onto the active explorer navigation stack with freshly loaded `entries`.
    pub fn push_explorer_dir(
        &mut self,
        dir: PathBuf,
        entries: Vec<ExplorerEntry>,
        error: Option<String>,
    ) -> Vec<AppAction> {
        if let Some(exp) = &mut self.ui.explorer {
            exp.stack.push(dir);
            exp.focus_idx = (!entries.is_empty()).then_some(0);
            exp.entries = entries;
            exp.scroll_offset = 0.0;
            exp.hovered_idx = None;
            exp.error = error;
            self.ui.hovered_panel_hit = None;
            vec![AppAction::RepaintPanel]
        } else {
            Vec::new()
        }
    }

    /// Replaces the current explorer directory listing (after popping or clicking a breadcrumb).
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
            vec![AppAction::RepaintPanel]
        } else {
            Vec::new()
        }
    }

    /// Pops one directory level in the explorer, or exits back to category view if at depth 1.
    pub fn explorer_go_back(&mut self, config: &AppConfig, actions: &mut Vec<AppAction>) {
        let Some(exp) = &mut self.ui.explorer else {
            return;
        };
        if exp.stack.len() <= 1 {
            let cat_idx = exp.category_idx;
            self.exit_explorer_to_category(cat_idx, config, actions);
        } else {
            exp.stack.pop();
            if let Some(dir) = exp.current_dir().map(Path::to_path_buf) {
                actions.push(AppAction::ExplorerNavigateDir { dir, push: false });
            }
        }
    }

    /// Handles clicking breadcrumb segment `idx`:
    /// - `0` = category root (exits explorer back to category view)
    /// - `k >= 1` = `exp.stack[k - 1]` (truncates `stack` to `k` and reloads `stack[k - 1]`).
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
            let cat_idx = exp.category_idx;
            self.exit_explorer_to_category(cat_idx, config, actions);
            return;
        }
        if idx < exp.stack.len() {
            exp.stack.truncate(idx);
            if let Some(dir) = exp.current_dir().map(Path::to_path_buf) {
                actions.push(AppAction::ExplorerNavigateDir { dir, push: false });
            }
        }
    }

    fn exit_explorer_to_category(
        &mut self,
        cat_idx: usize,
        config: &AppConfig,
        actions: &mut Vec<AppAction>,
    ) {
        self.ui.explorer = None;
        self.ui.hovered_panel_hit = None;
        self.ui.hovered_item = None;
        if cat_idx < config.categories.len() {
            let count = config.categories[cat_idx].items.len();
            self.ui.mode = PanelMode::Locked {
                category_idx: cat_idx,
                focus_idx: (count > 0).then_some(0),
            };
            actions.push(AppAction::ShowPanelLocked);
            actions.push(AppAction::RepaintPanel);
        } else {
            self.close_panel_internal(actions);
        }
    }

    /// Handles left button press on the flyout panel window.
    pub fn on_panel_left_down(
        &mut self,
        hit: PanelHit,
        screen_pt: Point,
        config: &AppConfig,
    ) -> Vec<AppAction> {
        let mut actions = Vec::new();
        match hit {
            PanelHit::EditToggle if self.ui.explorer.is_none() => {
                self.ui.edit_mode = !self.ui.edit_mode;
                actions.push(AppAction::RepaintDock);
                actions.push(AppAction::RepaintPanel);
            }
            PanelHit::BackButton => {
                self.press = None;
                self.explorer_go_back(config, &mut actions);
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
                if let Some(category_idx) = self.ui.mode.active_category() {
                    self.press = Some(PressTarget::PanelItem {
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
        dock: &DockLayout,
    ) -> Vec<AppAction> {
        let mut actions = Vec::new();
        match self.press {
            Some(PressTarget::PanelItem {
                category_idx,
                item_idx,
                start_screen,
            }) => {
                if self.ui.dragging_item.is_none() {
                    let dist =
                        (screen_pt.x - start_screen.x).hypot(screen_pt.y - start_screen.y);
                    if dist > DRAG_THRESHOLD_PX {
                        self.ui.dragging_item = Some(DragItem {
                            from_category: category_idx,
                            item_idx,
                            pointer_screen: screen_pt,
                        });
                    }
                }
                if let Some(drag) = &mut self.ui.dragging_item {
                    drag.pointer_screen = screen_pt;
                    let target = layout::dock_drop_tile_at_screen(dock, screen_pt)
                        .filter(|&i| i != drag.from_category);
                    if self.ui.drop_target_tile != target {
                        self.ui.drop_target_tile = target;
                        actions.push(AppAction::RepaintDock);
                    }
                    actions.push(AppAction::RepaintPanel);
                }
            }
            Some(PressTarget::DockTile {
                category_idx,
                start_screen,
            }) if self.ui.edit_mode => {
                if self.ui.dragging_tile.is_none() {
                    let dist =
                        (screen_pt.x - start_screen.x).hypot(screen_pt.y - start_screen.y);
                    if dist > DRAG_THRESHOLD_PX {
                        self.ui.dragging_tile = Some(category_idx);
                    }
                }
                if let Some(from_tile) = self.ui.dragging_tile {
                    let target = layout::dock_drop_tile_at_screen(dock, screen_pt)
                        .filter(|&i| i != from_tile);
                    if self.ui.drop_target_tile != target {
                        self.ui.drop_target_tile = target;
                        actions.push(AppAction::RepaintDock);
                    }
                }
            }
            _ => {}
        }
        actions
    }

    /// Handles left button release on the panel window (explicit item launch / folder expand /
    /// explorer entry click / internal drag drop).
    pub fn on_panel_left_up(
        &mut self,
        hit: PanelHit,
        logical_pt: Point,
        screen_pt: Point,
        dock: &DockLayout,
        panel: Option<&PanelLayout>,
        config: &AppConfig,
    ) -> Vec<AppAction> {
        let mut actions = Vec::new();
        let press = self.press.take();
        let had_drop_highlight = self.ui.drop_target_tile.take().is_some();
        let cat_count = config.categories.len();

        if let Some(drag) = self.ui.dragging_item.take() {
            // Dropped over another dock tile -> move to that category.
            let target_tile = layout::dock_drop_tile_at_screen(dock, screen_pt)
                .filter(|&i| i < cat_count && i != drag.from_category);

            if let Some(to_category) = target_tile {
                actions.push(AppAction::MoveItemToCategory {
                    from_category: drag.from_category,
                    item_idx: drag.item_idx,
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
                            category_idx: drag.from_category,
                            from_idx: drag.item_idx,
                            to_idx,
                        });
                    }
                }
            }

            actions.push(AppAction::RepaintDock);
            actions.push(AppAction::RepaintPanel);
            return actions;
        }

        if had_drop_highlight {
            actions.push(AppAction::RepaintDock);
        }

        match press {
            Some(PressTarget::ExplorerEntry { entry_idx })
                if hit == PanelHit::ExplorerEntry(entry_idx) =>
            {
                self.activate_explorer_entry(entry_idx, &mut actions);
            }
            Some(PressTarget::PanelItem {
                category_idx,
                item_idx,
                ..
            }) if hit == PanelHit::Item(item_idx) => {
                self.activate_category_item(category_idx, item_idx, config, &mut actions);
            }
            _ => {}
        }

        actions
    }

    fn activate_category_item(
        &mut self,
        category_idx: usize,
        item_idx: usize,
        config: &AppConfig,
        actions: &mut Vec<AppAction>,
    ) {
        if let Some(item) = config
            .categories
            .get(category_idx)
            .and_then(|c| c.items.get(item_idx))
        {
            if is_expandable_folder(item) {
                actions.push(AppAction::OpenExplorer {
                    category_idx,
                    dir: item.path.clone(),
                });
                return;
            }
        }
        self.close_panel_internal(actions);
        actions.push(AppAction::LaunchItem {
            category_idx,
            item_idx,
        });
    }

    fn activate_explorer_entry(&mut self, entry_idx: usize, actions: &mut Vec<AppAction>) {
        let entry_opt = self
            .ui
            .explorer
            .as_ref()
            .and_then(|e| e.entries.get(entry_idx))
            .cloned();
        let Some(entry) = entry_opt else {
            return;
        };
        if entry.is_dir {
            actions.push(AppAction::ExplorerNavigateDir {
                dir: entry.path,
                push: true,
            });
        } else {
            self.close_panel_internal(actions);
            actions.push(AppAction::LaunchExplorerEntry { entry });
        }
    }

    /// Handles `WM_CAPTURECHANGED` so lost mouse capture cleanly cancels any in-flight drag.
    pub fn on_capture_changed(&mut self) -> Vec<AppAction> {
        let mut actions = Vec::new();
        let had_press = self.press.take().is_some();
        let had_item_drag = self.ui.dragging_item.take().is_some();
        let had_tile_drag = self.ui.dragging_tile.take().is_some();
        let had_drop = self.ui.drop_target_tile.take().is_some();

        if had_tile_drag || had_drop || had_item_drag {
            actions.push(AppAction::RepaintDock);
        }
        if had_item_drag || (had_press && self.ui.mode.is_open()) {
            actions.push(AppAction::RepaintPanel);
        }
        actions
    }

    /// Remaps `ui.mode`'s active `category_idx` and `explorer.category_idx` after `catalog::reorder_category`.
    pub fn sync_after_category_reorder(&mut self, from_idx: usize, to_idx: usize) {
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
            PanelMode::HoverPeek { category_idx } => PanelMode::HoverPeek {
                category_idx: remap(category_idx),
            },
            PanelMode::Locked {
                category_idx,
                focus_idx,
            } => PanelMode::Locked {
                category_idx: remap(category_idx),
                focus_idx,
            },
        };
        if let Some(exp) = &mut self.ui.explorer {
            exp.category_idx = remap(exp.category_idx);
        }
        if let Some(h) = self.ui.hovered_tile {
            self.ui.hovered_tile = Some(remap(h));
        }
    }

    /// Synchronizes UI state after `catalog::delete_category(cfg, deleted_idx)`.
    /// Closes the panel if the deleted category was open (or if no categories remain),
    /// otherwise shifts indices above `deleted_idx` down by 1.
    pub fn sync_after_category_deleted(
        &mut self,
        deleted_idx: usize,
        new_cat_count: usize,
    ) -> Vec<AppAction> {
        let mut actions = Vec::new();
        self.ui.drop_target_tile = None;
        self.ui.dragging_tile = None;
        self.ui.dragging_item = None;
        self.press = None;

        self.ui.hovered_tile = match self.ui.hovered_tile {
            Some(h) if h == deleted_idx || new_cat_count == 0 => None,
            Some(h) if h > deleted_idx => Some(h - 1),
            other => other.filter(|&i| i < new_cat_count),
        };

        if new_cat_count == 0 {
            if self.ui.mode.is_open() {
                self.close_panel_internal(&mut actions);
            }
            actions.push(AppAction::RepaintDock);
            return actions;
        }

        match self.ui.mode {
            PanelMode::Closed => {
                actions.push(AppAction::RepaintDock);
            }
            PanelMode::HoverPeek { category_idx } => {
                if category_idx == deleted_idx {
                    self.close_panel_internal(&mut actions);
                } else {
                    if category_idx > deleted_idx {
                        self.ui.mode = PanelMode::HoverPeek {
                            category_idx: category_idx - 1,
                        };
                    }
                    actions.push(AppAction::RepaintDock);
                    actions.push(AppAction::RepaintPanel);
                }
            }
            PanelMode::Locked {
                category_idx,
                focus_idx,
            } => {
                if category_idx == deleted_idx {
                    self.close_panel_internal(&mut actions);
                } else {
                    if category_idx > deleted_idx {
                        self.ui.mode = PanelMode::Locked {
                            category_idx: category_idx - 1,
                            focus_idx,
                        };
                        if let Some(exp) = &mut self.ui.explorer {
                            exp.category_idx = exp.category_idx.saturating_sub(1);
                        }
                    }
                    actions.push(AppAction::RepaintDock);
                    actions.push(AppAction::RepaintPanel);
                }
            }
        }
        actions
    }

    /// Clamps `focus_idx` and clears `hovered_item` after an item removal or cross-category move.
    pub fn sync_after_items_changed(&mut self, config: &AppConfig) {
        self.ui.hovered_item = None;
        if let PanelMode::Locked {
            category_idx,
            focus_idx,
        } = self.ui.mode
        {
            let count = config
                .categories
                .get(category_idx)
                .map_or(0, |c| c.items.len());
            let clamped = if count == 0 {
                None
            } else {
                focus_idx.map(|i| i.min(count - 1))
            };
            self.ui.mode = PanelMode::Locked {
                category_idx,
                focus_idx: clamped,
            };
        }
    }

    /// Handles keyboard input while the flyout panel (category view or in-app File Explorer) is locked.
    pub fn on_key_down(
        &mut self,
        key: KeyNav,
        config: &AppConfig,
        panel_layout: Option<&PanelLayout>,
    ) -> Vec<AppAction> {
        let mut actions = Vec::new();
        let PanelMode::Locked {
            category_idx,
            focus_idx,
        } = self.ui.mode
        else {
            return actions;
        };

        // In-app File Explorer keyboard handling (5-column grid, Backspace, Enter/Space, Esc).
        if self.ui.explorer.is_some() {
            match key {
                KeyNav::Escape => {
                    self.close_panel_internal(&mut actions);
                }
                KeyNav::Backspace => {
                    self.explorer_go_back(config, &mut actions);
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
            }
            return actions;
        }

        // Standard category view keyboard handling (4-column grid).
        let item_count = config
            .categories
            .get(category_idx)
            .map_or(0, |c| c.items.len());

        match key {
            KeyNav::Escape => {
                self.close_panel_internal(&mut actions);
            }
            KeyNav::Backspace => {}
            KeyNav::Enter | KeyNav::Space => {
                if let Some(idx) = focus_idx {
                    if idx < item_count {
                        self.activate_category_item(category_idx, idx, config, &mut actions);
                    }
                }
            }
            KeyNav::Tab => {
                if item_count > 0 {
                    let next = match focus_idx {
                        Some(i) => (i + 1) % item_count,
                        None => 0,
                    };
                    self.set_locked_focus(category_idx, Some(next), panel_layout);
                    actions.push(AppAction::RepaintPanel);
                }
            }
            KeyNav::ShiftTab => {
                if item_count > 0 {
                    let prev = match focus_idx {
                        Some(i) => (i + item_count - 1) % item_count,
                        None => item_count - 1,
                    };
                    self.set_locked_focus(category_idx, Some(prev), panel_layout);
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
                        self.set_locked_focus(category_idx, next, panel_layout);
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
        if !modal_menu_open && self.ui.mode.is_locked() && self.ui.dragging_item.is_none() {
            self.close_panel_internal(&mut actions);
        }
        actions
    }

    /// Handles `WM_MOUSEWHEEL` vertical scrolling inside overflow categories or in-app File Explorer.
    pub fn on_mouse_wheel(&mut self, delta: i16, panel_layout: &PanelLayout) -> Vec<AppAction> {
        if panel_layout.max_scroll <= 0.0 {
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

    /// Explicitly closes the open panel (and exits any open explorer).
    pub fn close_panel(&mut self) -> Vec<AppAction> {
        let mut actions = Vec::new();
        if self.ui.mode.is_open() {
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
        self.leave_started_at = None;
        self.press = None;
        actions.push(AppAction::HidePanel);
        actions.push(AppAction::RepaintDock);
        actions.push(AppAction::SetPollTimer(false));
    }

    fn set_locked_focus(
        &mut self,
        category_idx: usize,
        focus_idx: Option<usize>,
        panel_layout: Option<&PanelLayout>,
    ) {
        self.ui.mode = PanelMode::Locked {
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

/// RAII single-instance Win32 mutex guard (`Local\DesktopFolders_SingleInstance`).
struct SingleInstanceGuard(HANDLE);

impl SingleInstanceGuard {
    fn acquire() -> AppResult<Option<Self>> {
        let name = window::to_wide("Local\\DesktopFolders_SingleInstance");
        let raw = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if raw.is_null() {
            return Err(AppError::Win32("CreateMutexW returned null handle".into()));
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

struct AppRuntime {
    start_instant: Instant,
    config: AppConfig,
    monitor: MonitorInfo,
    dock_layout: DockLayout,
    panel_layout: Option<PanelLayout>,
    controller: InteractionController,
    renderer: Renderer,
    icons: IconCache,
    icon_manager: DesktopIconManager,
    dock_window: LayeredWindow,
    panel_window: LayeredWindow,
    tray: Option<TrayIcon>,
    taskbar_created_msg: u32,
    poll_timer_active: bool,
    modal_menu_open: bool,
    dock_tracking_leave: bool,
    panel_tracking_leave: bool,
}

impl AppRuntime {
    fn now_ms(&self) -> u64 {
        self.start_instant.elapsed().as_millis() as u64
    }

    fn dpi_scale(&self) -> f32 {
        self.monitor.dpi_scale()
    }

    fn preview_icon_px(&self) -> u32 {
        layout::preview_icon_px(self.dpi_scale())
    }

    fn panel_icon_px(&self) -> u32 {
        layout::item_icon_px(self.dpi_scale())
    }

    fn recompute_layouts(&mut self) {
        self.dock_layout = layout::compute_dock_layout(&self.config, &self.monitor);
        self.recompute_panel_layout();
    }

    fn recompute_panel_layout(&mut self) {
        if let Some(cat_idx) = self.controller.ui.mode.active_category() {
            if let Some(cat) = self.config.categories.get(cat_idx) {
                let mut pl = layout::compute_panel_layout_for_state(
                    cat,
                    &self.dock_layout,
                    cat_idx,
                    self.config.dock_edge,
                    &self.monitor,
                    &self.controller.ui,
                );
                let mut clamped = false;
                if let Some(exp) = &mut self.controller.ui.explorer {
                    if exp.scroll_offset > pl.max_scroll {
                        exp.scroll_offset = pl.max_scroll;
                        clamped = true;
                    }
                } else if self.controller.ui.scroll_offset > pl.max_scroll {
                    self.controller.ui.scroll_offset = pl.max_scroll;
                    clamped = true;
                }
                if clamped {
                    pl = layout::compute_panel_layout_for_state(
                        cat,
                        &self.dock_layout,
                        cat_idx,
                        self.config.dock_edge,
                        &self.monitor,
                        &self.controller.ui,
                    );
                }
                self.panel_layout = Some(pl);
                return;
            }
        }
        self.panel_layout = None;
    }

    fn repaint_dock(&mut self) {
        self.dock_layout = layout::compute_dock_layout(&self.config, &self.monitor);
        let surface = self.renderer.render_dock(
            &self.config,
            &self.dock_layout,
            &self.controller.ui,
            &self.icons,
            self.dpi_scale(),
        );
        let pos = (
            self.dock_layout.screen_rect.left,
            self.dock_layout.screen_rect.top,
        );
        let _ = self.dock_window.present(&surface, pos);
    }

    fn repaint_panel(&mut self) {
        self.recompute_panel_layout();
        let Some(cat_idx) = self.controller.ui.mode.active_category() else {
            return;
        };
        let Some(cat) = self.config.categories.get(cat_idx) else {
            return;
        };
        let Some(pl) = &self.panel_layout else {
            return;
        };
        let surface = self.renderer.render_panel(
            cat,
            pl,
            &self.controller.ui,
            &self.icons,
            self.dpi_scale(),
        );
        let pos = (pl.screen_rect.left, pl.screen_rect.top);
        let _ = self.panel_window.present(&surface, pos);
    }

    fn set_poll_timer(&mut self, enable: bool) {
        if enable && !self.poll_timer_active {
            window::set_timer(
                self.dock_window.hwnd_raw(),
                TIMER_HOVER_POLL,
                POLL_TIMER_INTERVAL_MS,
            );
            self.poll_timer_active = true;
        } else if !enable && self.poll_timer_active {
            window::kill_timer(self.dock_window.hwnd_raw(), TIMER_HOVER_POLL);
            self.poll_timer_active = false;
        }
    }

    fn save_config_silent(&mut self) {
        if let Err(err) = config::save_config(&self.config) {
            self.controller.ui.status_banner = Some(format!("Failed to save config: {err}"));
        }
    }

    fn create_and_open_category(&mut self, name: String) {
        let new_idx = catalog::add_category(&mut self.config, name);
        self.save_config_silent();
        self.recompute_layouts();
        self.repaint_dock();
        let mut actions = Vec::new();
        self.controller
            .open_locked(new_idx, &self.config, &mut actions);
        self.execute_actions(actions);
    }

    fn add_paths_to_category(&mut self, cat_idx: usize, paths: Vec<PathBuf>) {
        if paths.is_empty() || cat_idx >= self.config.categories.len() {
            return;
        }
        let mut added = 0usize;
        for path in paths {
            if catalog::add_path(&mut self.config, cat_idx, path).is_some() {
                added += 1;
            }
        }
        if added > 0 {
            self.save_config_silent();
            self.icons.prefetch_config(
                &self.config,
                self.preview_icon_px(),
                self.panel_icon_px(),
            );
            self.repaint_dock();
            if self.controller.ui.mode.active_category() == Some(cat_idx) {
                self.repaint_panel();
            }
        }
    }

    fn open_explorer_dir(&mut self, category_idx: usize, dir: PathBuf) {
        let (entries, err) = match catalog::list_directory_entries(&dir) {
            Ok(list) => {
                self.icons.prefetch_entries(&list, self.panel_icon_px());
                (list, None)
            }
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        let actions = self.controller.enter_explorer(category_idx, dir, entries, err);
        self.execute_actions(actions);
    }

    fn navigate_explorer_dir(&mut self, dir: PathBuf, push: bool) {
        let (entries, err) = match catalog::list_directory_entries(&dir) {
            Ok(list) => {
                self.icons.prefetch_entries(&list, self.panel_icon_px());
                (list, None)
            }
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        let actions = if push {
            self.controller.push_explorer_dir(dir, entries, err)
        } else {
            self.controller.set_explorer_entries(entries, err)
        };
        self.execute_actions(actions);
    }

    fn execute_actions(&mut self, actions: Vec<AppAction>) {
        let mut need_dock = false;
        let mut need_panel = false;
        let mut show_hover = false;
        let mut show_locked = false;
        let mut hide_panel = false;

        for action in actions {
            match action {
                AppAction::RepaintDock => need_dock = true,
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
                AppAction::SetPollTimer(on) => self.set_poll_timer(on),
                AppAction::LaunchItem {
                    category_idx,
                    item_idx,
                } => {
                    if let Some(item) = self
                        .config
                        .categories
                        .get(category_idx)
                        .and_then(|c| c.items.get(item_idx))
                        .cloned()
                    {
                        if let Err(err) = launcher::launch_item(&item) {
                            self.controller.ui.status_banner =
                                Some(format!("Could not open '{}': {err}", item.label));
                            need_dock = true;
                        } else {
                            self.controller.ui.status_banner = None;
                        }
                    }
                }
                AppAction::OpenExplorer { category_idx, dir } => {
                    let (entries, err) = match catalog::list_directory_entries(&dir) {
                        Ok(list) => {
                            self.icons.prefetch_entries(&list, self.panel_icon_px());
                            (list, None)
                        }
                        Err(e) => (Vec::new(), Some(e.to_string())),
                    };
                    let _ = self.controller.enter_explorer(category_idx, dir, entries, err);
                    self.set_poll_timer(false);
                    show_locked = true;
                    need_dock = true;
                    need_panel = true;
                }
                AppAction::ExplorerNavigateDir { dir, push } => {
                    let (entries, err) = match catalog::list_directory_entries(&dir) {
                        Ok(list) => {
                            self.icons.prefetch_entries(&list, self.panel_icon_px());
                            (list, None)
                        }
                        Err(e) => (Vec::new(), Some(e.to_string())),
                    };
                    if push {
                        let _ = self.controller.push_explorer_dir(dir, entries, err);
                    } else {
                        let _ = self.controller.set_explorer_entries(entries, err);
                    }
                    need_panel = true;
                }
                AppAction::ExplorerOpenInShell { dir } => {
                    let folder_item = TileItem {
                        id: String::new(),
                        label: dir
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("Explorer")
                            .to_string(),
                        path: dir,
                        kind: ItemKind::Folder,
                    };
                    if let Err(err) = launcher::launch_item(&folder_item) {
                        self.controller.ui.status_banner =
                            Some(format!("Could not open Explorer: {err}"));
                        need_dock = true;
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
                        need_dock = true;
                    } else {
                        self.controller.ui.status_banner = None;
                    }
                }
                AppAction::ReorderItem {
                    category_idx,
                    from_idx,
                    to_idx,
                } => {
                    if catalog::reorder_item(&mut self.config, category_idx, from_idx, to_idx) {
                        self.controller.sync_after_items_changed(&self.config);
                        self.save_config_silent();
                        need_dock = true;
                        need_panel = true;
                    }
                }
                AppAction::MoveItemToCategory {
                    from_category,
                    item_idx,
                    to_category,
                } => {
                    if catalog::move_item_to_category(
                        &mut self.config,
                        from_category,
                        item_idx,
                        to_category,
                    ) {
                        self.controller.sync_after_items_changed(&self.config);
                        self.save_config_silent();
                        need_dock = true;
                        need_panel = true;
                    }
                }
                AppAction::ReorderCategory { from_idx, to_idx } => {
                    if catalog::reorder_category(&mut self.config, from_idx, to_idx) {
                        self.controller.sync_after_category_reorder(from_idx, to_idx);
                        self.save_config_silent();
                        need_dock = true;
                        if self.controller.ui.mode.is_open() {
                            need_panel = true;
                        }
                    }
                }
            }
        }

        if hide_panel {
            self.panel_window.hide();
            self.panel_layout = None;
            self.panel_tracking_leave = false;
        }
        if need_dock {
            self.repaint_dock();
        }
        if need_panel && self.controller.ui.mode.is_open() {
            self.repaint_panel();
            if show_locked {
                self.panel_window.show_and_focus();
            } else if show_hover {
                self.panel_window.show_no_activate(true);
            }
        }
    }

    fn handle_drop_files_on_dock(&mut self, paths: Vec<PathBuf>, client_pt: (i32, i32)) {
        if paths.is_empty() || self.config.categories.is_empty() {
            return;
        }
        let scale = self.dpi_scale();
        let logical = Point::new(client_pt.0 as f32 / scale, client_pt.1 as f32 / scale);
        let cat_idx = match layout::hit_test_dock(&self.dock_layout, logical) {
            DockHit::Tile(i) if i < self.config.categories.len() => i,
            _ => {
                // Fallback to nearest tile horizontally/vertically.
                self.dock_layout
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
                    .unwrap_or(0)
            }
        };

        self.add_paths_to_category(cat_idx, paths);
    }

    fn handle_drop_files_on_panel(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let Some(cat_idx) = self.controller.ui.mode.active_category() else {
            return;
        };
        self.add_paths_to_category(cat_idx, paths);
    }

    fn handle_display_or_shell_change(&mut self, re_add_tray: bool) {
        self.monitor = desktop_icons::primary_monitor();
        self.dock_window
            .attach_to_desktop_owner(desktop_icons::find_desktop_host_hwnd());
        if re_add_tray {
            if let Some(tray) = &mut self.tray {
                let _ = tray.re_add();
            }
        }
        self.recompute_layouts();
        if self.config.hide_main_icons && self.icon_manager.is_desktop_available() {
            let _ = self
                .icon_manager
                .stash_main_monitor_icons(&self.monitor, Some(self.dock_layout.screen_rect));
        }
        self.repaint_dock();
        self.dock_window.show_no_activate(false);
        if self.controller.ui.mode.is_open() {
            if let Some(exp) = &self.controller.ui.explorer {
                self.icons
                    .prefetch_entries(&exp.entries, self.panel_icon_px());
            }
            self.repaint_panel();
        }
    }

    fn handle_tray_command(&mut self, cmd: TrayCommand) {
        match cmd {
            TrayCommand::SetDockEdge(edge) => {
                if self.config.dock_edge != edge {
                    self.config.dock_edge = edge;
                    self.save_config_silent();
                    let actions = self.controller.close_panel();
                    self.execute_actions(actions);
                    self.recompute_layouts();
                    self.repaint_dock();
                }
            }
            TrayCommand::NewCategory => {
                // Handled outside RefCell borrow in dispatch_modal_menu.
            }
            TrayCommand::ToggleMainIcons => {
                if self.icon_manager.is_stashed() {
                    match self.icon_manager.restore_main_monitor_icons() {
                        Ok(_) => {
                            self.config.hide_main_icons = false;
                            self.controller.ui.status_banner = None;
                            self.save_config_silent();
                        }
                        Err(err) => {
                            self.controller.ui.status_banner =
                                Some(format!("Restore icons failed: {err}"));
                        }
                    }
                } else {
                    match self.icon_manager.stash_main_monitor_icons(
                        &self.monitor,
                        Some(self.dock_layout.screen_rect),
                    ) {
                        Ok(_) => {
                            self.config.hide_main_icons = true;
                            self.controller.ui.status_banner = None;
                            self.save_config_silent();
                        }
                        Err(err) => {
                            self.controller.ui.status_banner =
                                Some(format!("Hide icons unavailable: {err}"));
                        }
                    }
                }
                self.repaint_dock();
            }
            TrayCommand::ToggleEditMode => {
                self.controller.ui.edit_mode = !self.controller.ui.edit_mode;
                self.repaint_dock();
                if self.controller.ui.mode.is_open() {
                    self.repaint_panel();
                }
            }
            TrayCommand::ReloadConfig => {
                if let Ok(cfg) = config::load_or_create_config() {
                    self.config = cfg;
                    let actions = self.controller.close_panel();
                    self.execute_actions(actions);
                    self.icons.clear();
                    self.icons.prefetch_config(
                        &self.config,
                        self.preview_icon_px(),
                        self.panel_icon_px(),
                    );
                    self.recompute_layouts();
                    self.repaint_dock();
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
                if self.icon_manager.is_stashed() {
                    let _ = self.icon_manager.restore_main_monitor_icons();
                }
                self.set_poll_timer(false);
                if let Some(tray) = &mut self.tray {
                    tray.destroy();
                }
                self.panel_window.destroy();
                self.dock_window.destroy();
                window::post_quit();
            }
        }
    }
}

/// Snapshot of data needed to show a modal Win32 popup menu or dialog without holding `RefCell` borrows.
enum PendingModalMenu {
    Tray {
        owner_hwnd: isize,
        config: AppConfig,
        icons_stashed: bool,
        edit_mode: bool,
        autostart: bool,
    },
    NewCategory {
        owner_hwnd: isize,
    },
    DockTile {
        owner_hwnd: isize,
        tile_idx: usize,
        cat_count: usize,
        current_name: String,
        edit_mode: bool,
    },
    PanelItem {
        owner_hwnd: isize,
        category_idx: usize,
        item_idx: usize,
        item_count: usize,
        categories: Vec<(usize, String)>,
    },
    AddItems {
        owner_hwnd: isize,
        category_idx: usize,
        uncategorized: Vec<PathBuf>,
    },
    ExplorerEntry {
        owner_hwnd: isize,
        entry: ExplorerEntry,
        categories: Vec<(usize, String)>,
    },
}

fn show_dock_tile_context_menu(
    owner_hwnd: isize,
    tile_idx: usize,
    cat_count: usize,
    edit_mode: bool,
) -> Option<u32> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;
        append_ctx_str(hmenu, MF_STRING, CTX_TILE_OPEN as usize, "Open");
        append_ctx_str(
            hmenu,
            MF_STRING | if tile_idx == 0 { MF_GRAYED } else { MF_UNCHECKED },
            CTX_TILE_MOVE_LEFT as usize,
            "Move Left",
        );
        append_ctx_str(
            hmenu,
            MF_STRING
                | if tile_idx + 1 >= cat_count {
                    MF_GRAYED
                } else {
                    MF_UNCHECKED
                },
            CTX_TILE_MOVE_RIGHT as usize,
            "Move Right",
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        append_ctx_str(
            hmenu,
            MF_STRING,
            CTX_TILE_NEW_CATEGORY as usize,
            "New Category...",
        );
        append_ctx_str(
            hmenu,
            MF_STRING,
            CTX_TILE_RENAME_CATEGORY as usize,
            "Rename Category...",
        );
        append_ctx_str(
            hmenu,
            MF_STRING,
            CTX_TILE_DELETE_CATEGORY as usize,
            "Delete Category",
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        append_ctx_str(
            hmenu,
            MF_STRING | if edit_mode { MF_CHECKED } else { MF_UNCHECKED },
            CTX_TILE_EDIT_MODE as usize,
            "Sort / Edit Mode",
        );
        append_ctx_str(
            hmenu,
            MF_STRING,
            CTX_TILE_OPEN_CONFIG as usize,
            "Open Config",
        );

        track_popup_at_cursor(owner_hwnd, hmenu)
    }
}

fn show_panel_item_context_menu(
    owner_hwnd: isize,
    category_idx: usize,
    item_idx: usize,
    item_count: usize,
    categories: &[(usize, String)],
) -> Option<u32> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;
        let move_sub = CreatePopupMenu().ok()?;

        append_ctx_str(hmenu, MF_STRING, CTX_ITEM_OPEN as usize, "Open");
        append_ctx_str(
            hmenu,
            MF_STRING,
            CTX_ITEM_REVEAL as usize,
            "Open File Location",
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

        let mut has_other_cats = false;
        for (idx, name) in categories {
            if *idx != category_idx {
                has_other_cats = true;
                append_ctx_str(
                    move_sub,
                    MF_STRING,
                    (CTX_ITEM_MOVE_CAT_BASE + (*idx as u32)) as usize,
                    name,
                );
            }
        }
        append_ctx_str(
            hmenu,
            MF_POPUP | if has_other_cats { MF_UNCHECKED } else { MF_GRAYED },
            move_sub.0 as usize,
            "Move to Category",
        );

        append_ctx_str(
            hmenu,
            MF_STRING | if item_idx == 0 { MF_GRAYED } else { MF_UNCHECKED },
            CTX_ITEM_MOVE_EARLIER as usize,
            "Move Earlier",
        );
        append_ctx_str(
            hmenu,
            MF_STRING
                | if item_idx + 1 >= item_count {
                    MF_GRAYED
                } else {
                    MF_UNCHECKED
                },
            CTX_ITEM_MOVE_LATER as usize,
            "Move Later",
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        append_ctx_str(
            hmenu,
            MF_STRING,
            CTX_ITEM_REMOVE as usize,
            "Remove from Folder",
        );

        track_popup_at_cursor(owner_hwnd, hmenu)
    }
}

fn show_add_items_context_menu(owner_hwnd: isize, uncategorized: &[PathBuf]) -> Option<u32> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;
        let desktop_sub = CreatePopupMenu().ok()?;

        append_ctx_str(
            hmenu,
            MF_STRING,
            CTX_ADD_FILES as usize,
            "Add Files or Shortcuts...",
        );
        append_ctx_str(hmenu, MF_STRING, CTX_ADD_FOLDER as usize, "Add Folder...");

        if uncategorized.is_empty() {
            append_ctx_str(
                desktop_sub,
                MF_STRING | MF_GRAYED,
                0,
                "(All Desktop items categorized)",
            );
        } else {
            for (i, path) in uncategorized.iter().take(MAX_DESKTOP_SUBMENU_ITEMS).enumerate() {
                let label = catalog::infer_label(path);
                append_ctx_str(
                    desktop_sub,
                    MF_STRING,
                    (CTX_ADD_DESKTOP_BASE + (i as u32)) as usize,
                    &label,
                );
            }
        }
        append_ctx_str(
            hmenu,
            MF_POPUP,
            desktop_sub.0 as usize,
            "Add from Desktop",
        );

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        append_ctx_str(
            hmenu,
            MF_STRING,
            CTX_ADD_NEW_CATEGORY as usize,
            "New Category...",
        );

        track_popup_at_cursor(owner_hwnd, hmenu)
    }
}

fn show_explorer_entry_context_menu(
    owner_hwnd: isize,
    categories: &[(usize, String)],
) -> Option<u32> {
    unsafe {
        let hmenu = CreatePopupMenu().ok()?;
        let add_sub = CreatePopupMenu().ok()?;

        append_ctx_str(hmenu, MF_STRING, CTX_EXP_OPEN as usize, "Open");

        for (idx, name) in categories {
            append_ctx_str(
                add_sub,
                MF_STRING,
                (CTX_EXP_ADD_CAT_BASE + (*idx as u32)) as usize,
                name,
            );
        }
        append_ctx_str(
            hmenu,
            MF_POPUP
                | if categories.is_empty() {
                    MF_GRAYED
                } else {
                    MF_UNCHECKED
                },
            add_sub.0 as usize,
            "Add to Category",
        );

        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        append_ctx_str(
            hmenu,
            MF_STRING,
            CTX_EXP_REVEAL as usize,
            "Open File Location",
        );

        track_popup_at_cursor(owner_hwnd, hmenu)
    }
}

unsafe fn track_popup_at_cursor(owner_hwnd: isize, hmenu: HMENU) -> Option<u32> {
    let hwnd = HWND(owner_hwnd as *mut c_void);
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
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
    (cmd.0 != 0).then_some(cmd.0 as u32)
}

unsafe fn append_ctx_str(
    menu: HMENU,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
    id: usize,
    label: &str,
) {
    let wide = window::to_wide(label);
    let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
}

/// Shared holder passed via `GWLP_USERDATA` to both `dock_wnd_proc` and `panel_wnd_proc`.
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

fn dispatch_modal_menu(shared: &SharedRuntime, modal: PendingModalMenu) {
    match modal {
        PendingModalMenu::Tray {
            owner_hwnd,
            config,
            icons_stashed,
            edit_mode,
            autostart,
        } => {
            // Show tray context menu outside RefMut borrow to prevent re-entrancy borrow panics.
            let tray_cmd = {
                let borrow = shared.borrow();
                borrow.as_ref().and_then(|rt| {
                    rt.tray.as_ref().and_then(|t| {
                        t.show_context_menu(owner_hwnd, &config, icons_stashed, edit_mode, autostart)
                    })
                })
            };
            if tray_cmd == Some(TrayCommand::NewCategory) {
                let name_opt =
                    window::prompt_text_input(owner_hwnd, "New Category", "Category name:", "");
                if let Ok(mut guard) = shared.try_borrow_mut() {
                    if let Some(rt) = guard.as_mut() {
                        rt.modal_menu_open = false;
                        if let Some(name) = name_opt {
                            rt.create_and_open_category(name);
                        }
                    }
                }
                return;
            }
            if let Ok(mut guard) = shared.try_borrow_mut() {
                if let Some(rt) = guard.as_mut() {
                    rt.modal_menu_open = false;
                    if let Some(cmd) = tray_cmd {
                        rt.handle_tray_command(cmd);
                    }
                }
            }
        }
        PendingModalMenu::NewCategory { owner_hwnd } => {
            let name_opt =
                window::prompt_text_input(owner_hwnd, "New Category", "Category name:", "");
            if let Ok(mut guard) = shared.try_borrow_mut() {
                if let Some(rt) = guard.as_mut() {
                    rt.modal_menu_open = false;
                    if let Some(name) = name_opt {
                        rt.create_and_open_category(name);
                    }
                }
            }
        }
        PendingModalMenu::DockTile {
            owner_hwnd,
            tile_idx,
            cat_count,
            current_name,
            edit_mode,
        } => {
            let cmd = show_dock_tile_context_menu(owner_hwnd, tile_idx, cat_count, edit_mode);
            match cmd {
                Some(CTX_TILE_NEW_CATEGORY) => {
                    let name_opt = window::prompt_text_input(
                        owner_hwnd,
                        "New Category",
                        "Category name:",
                        "",
                    );
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.modal_menu_open = false;
                            if let Some(name) = name_opt {
                                rt.create_and_open_category(name);
                            }
                        }
                    }
                    return;
                }
                Some(CTX_TILE_RENAME_CATEGORY) => {
                    let name_opt = window::prompt_text_input(
                        owner_hwnd,
                        "Rename Category",
                        "Category name:",
                        &current_name,
                    );
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.modal_menu_open = false;
                            if let Some(new_name) = name_opt {
                                if catalog::rename_category(&mut rt.config, tile_idx, new_name) {
                                    rt.save_config_silent();
                                    rt.repaint_dock();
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
                    rt.modal_menu_open = false;
                    match cmd {
                        Some(CTX_TILE_OPEN) => {
                            let mut actions = Vec::new();
                            rt.controller.open_locked(tile_idx, &rt.config, &mut actions);
                            rt.execute_actions(actions);
                        }
                        Some(CTX_TILE_MOVE_LEFT) if tile_idx > 0 => {
                            if catalog::reorder_category(&mut rt.config, tile_idx, tile_idx - 1) {
                                rt.controller
                                    .sync_after_category_reorder(tile_idx, tile_idx - 1);
                                rt.save_config_silent();
                                rt.repaint_dock();
                                if rt.controller.ui.mode.is_open() {
                                    rt.repaint_panel();
                                }
                            }
                        }
                        Some(CTX_TILE_MOVE_RIGHT) if tile_idx + 1 < rt.config.categories.len() => {
                            if catalog::reorder_category(&mut rt.config, tile_idx, tile_idx + 1) {
                                rt.controller
                                    .sync_after_category_reorder(tile_idx, tile_idx + 1);
                                rt.save_config_silent();
                                rt.repaint_dock();
                                if rt.controller.ui.mode.is_open() {
                                    rt.repaint_panel();
                                }
                            }
                        }
                        Some(CTX_TILE_DELETE_CATEGORY) => {
                            if catalog::delete_category(&mut rt.config, tile_idx).is_some() {
                                let new_len = rt.config.categories.len();
                                let actions = rt
                                    .controller
                                    .sync_after_category_deleted(tile_idx, new_len);
                                rt.save_config_silent();
                                rt.recompute_layouts();
                                rt.execute_actions(actions);
                            }
                        }
                        Some(CTX_TILE_EDIT_MODE) => {
                            rt.controller.ui.edit_mode = !rt.controller.ui.edit_mode;
                            rt.repaint_dock();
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
            owner_hwnd,
            category_idx,
            item_idx,
            item_count,
            categories,
        } => {
            let cmd = show_panel_item_context_menu(
                owner_hwnd,
                category_idx,
                item_idx,
                item_count,
                &categories,
            );
            if let Ok(mut guard) = shared.try_borrow_mut() {
                if let Some(rt) = guard.as_mut() {
                    rt.modal_menu_open = false;
                    match cmd {
                        Some(CTX_ITEM_OPEN) => {
                            if let Some(item) = rt
                                .config
                                .categories
                                .get(category_idx)
                                .and_then(|c| c.items.get(item_idx))
                                .cloned()
                            {
                                if is_expandable_folder(&item) {
                                    rt.open_explorer_dir(category_idx, item.path);
                                } else {
                                    let actions = rt.controller.close_panel();
                                    rt.execute_actions(actions);
                                    if let Err(err) = launcher::launch_item(&item) {
                                        rt.controller.ui.status_banner =
                                            Some(format!("Could not open '{}': {err}", item.label));
                                        rt.repaint_dock();
                                    }
                                }
                            }
                        }
                        Some(CTX_ITEM_REVEAL) => {
                            let path_opt = rt
                                .config
                                .categories
                                .get(category_idx)
                                .and_then(|c| c.items.get(item_idx))
                                .map(|i| i.path.clone());
                            let actions = rt.controller.close_panel();
                            rt.execute_actions(actions);
                            if let Some(p) = path_opt {
                                let _ = launcher::open_file_location(&p);
                            }
                        }
                        Some(CTX_ITEM_MOVE_EARLIER) if item_idx > 0 => {
                            if catalog::reorder_item(
                                &mut rt.config,
                                category_idx,
                                item_idx,
                                item_idx - 1,
                            ) {
                                rt.save_config_silent();
                                rt.repaint_dock();
                                rt.repaint_panel();
                            }
                        }
                        Some(CTX_ITEM_MOVE_LATER) => {
                            let len = rt
                                .config
                                .categories
                                .get(category_idx)
                                .map_or(0, |c| c.items.len());
                            if item_idx + 1 < len
                                && catalog::reorder_item(
                                    &mut rt.config,
                                    category_idx,
                                    item_idx,
                                    item_idx + 1,
                                )
                            {
                                rt.save_config_silent();
                                rt.repaint_dock();
                                rt.repaint_panel();
                            }
                        }
                        Some(CTX_ITEM_REMOVE) => {
                            if catalog::remove_item(&mut rt.config, category_idx, item_idx).is_some()
                            {
                                rt.controller.sync_after_items_changed(&rt.config);
                                rt.save_config_silent();
                                rt.repaint_dock();
                                rt.repaint_panel();
                            }
                        }
                        Some(c) if c >= CTX_ITEM_MOVE_CAT_BASE => {
                            let to_cat = (c - CTX_ITEM_MOVE_CAT_BASE) as usize;
                            if catalog::move_item_to_category(
                                &mut rt.config,
                                category_idx,
                                item_idx,
                                to_cat,
                            ) {
                                rt.controller.sync_after_items_changed(&rt.config);
                                rt.save_config_silent();
                                rt.repaint_dock();
                                rt.repaint_panel();
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        PendingModalMenu::AddItems {
            owner_hwnd,
            category_idx,
            uncategorized,
        } => {
            let cmd = show_add_items_context_menu(owner_hwnd, &uncategorized);
            match cmd {
                Some(CTX_ADD_FILES) => {
                    let paths = window::pick_files_or_shortcuts(owner_hwnd);
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.modal_menu_open = false;
                            rt.add_paths_to_category(category_idx, paths);
                        }
                    }
                }
                Some(CTX_ADD_FOLDER) => {
                    let folder = window::pick_folder(owner_hwnd);
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.modal_menu_open = false;
                            if let Some(dir) = folder {
                                rt.add_paths_to_category(category_idx, vec![dir]);
                            }
                        }
                    }
                }
                Some(CTX_ADD_NEW_CATEGORY) => {
                    let name_opt = window::prompt_text_input(
                        owner_hwnd,
                        "New Category",
                        "Category name:",
                        "",
                    );
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.modal_menu_open = false;
                            if let Some(name) = name_opt {
                                rt.create_and_open_category(name);
                            }
                        }
                    }
                }
                Some(c) if c >= CTX_ADD_DESKTOP_BASE => {
                    let idx = (c - CTX_ADD_DESKTOP_BASE) as usize;
                    let path_opt = uncategorized.get(idx).cloned();
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.modal_menu_open = false;
                            if let Some(path) = path_opt {
                                rt.add_paths_to_category(category_idx, vec![path]);
                            }
                        }
                    }
                }
                _ => {
                    if let Ok(mut guard) = shared.try_borrow_mut() {
                        if let Some(rt) = guard.as_mut() {
                            rt.modal_menu_open = false;
                        }
                    }
                }
            }
        }
        PendingModalMenu::ExplorerEntry {
            owner_hwnd,
            entry,
            categories,
        } => {
            let cmd = show_explorer_entry_context_menu(owner_hwnd, &categories);
            if let Ok(mut guard) = shared.try_borrow_mut() {
                if let Some(rt) = guard.as_mut() {
                    rt.modal_menu_open = false;
                    match cmd {
                        Some(CTX_EXP_OPEN) => {
                            if entry.is_dir {
                                rt.navigate_explorer_dir(entry.path, true);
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
                                    rt.repaint_dock();
                                }
                            }
                        }
                        Some(CTX_EXP_REVEAL) => {
                            let actions = rt.controller.close_panel();
                            rt.execute_actions(actions);
                            let _ = launcher::open_file_location(&entry.path);
                        }
                        Some(c) if c >= CTX_EXP_ADD_CAT_BASE => {
                            let to_cat = (c - CTX_EXP_ADD_CAT_BASE) as usize;
                            rt.add_paths_to_category(to_cat, vec![entry.path]);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

unsafe extern "system" fn dock_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(res) = window::handle_dock_zorder_message(hwnd, msg, wparam, lparam) {
        return res;
    }

    let Some(shared) = runtime_from_hwnd(hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };

    let mut pending_modal: Option<PendingModalMenu> = None;

    if let Ok(mut guard) = shared.try_borrow_mut() {
        if let Some(rt) = guard.as_mut() {
            if msg == rt.taskbar_created_msg && rt.taskbar_created_msg != 0 {
                rt.handle_display_or_shell_change(true);
                return LRESULT(0);
            }

            match msg {
                WM_MOUSEACTIVATE => {
                    if !rt.controller.ui.mode.is_locked() {
                        return LRESULT(MA_NOACTIVATE as isize);
                    }
                }
                WM_MOUSEMOVE => {
                    if !rt.dock_tracking_leave {
                        window::track_mouse_leave(hwnd.0 as isize);
                        rt.dock_tracking_leave = true;
                    }
                    let (cx, cy) = window::unpack_lparam_xy(lparam);
                    let scale = rt.dpi_scale();
                    let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                    let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                    let screen_pt = Point::new(sx as f32, sy as f32);

                    if rt.controller.press.is_some() {
                        let actions = rt
                            .controller
                            .on_pointer_drag_move(screen_pt, &rt.dock_layout);
                        rt.execute_actions(actions);
                    } else {
                        let hit = layout::hit_test_dock(&rt.dock_layout, logical);
                        let now = rt.now_ms();
                        let cat_count = rt.config.categories.len();
                        let actions = rt.controller.on_dock_hover(hit, cat_count, now);
                        rt.execute_actions(actions);
                    }
                    return LRESULT(0);
                }
                WM_MOUSELEAVE => {
                    rt.dock_tracking_leave = false;
                    let actions = rt.controller.on_dock_mouse_leave();
                    rt.execute_actions(actions);
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN => {
                    let (cx, cy) = window::unpack_lparam_xy(lparam);
                    let scale = rt.dpi_scale();
                    let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                    let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                    let hit = layout::hit_test_dock(&rt.dock_layout, logical);
                    if rt.controller.ui.edit_mode && matches!(hit, DockHit::Tile(_)) {
                        window::set_capture(hwnd.0 as isize);
                    }
                    let cat_count = rt.config.categories.len();
                    let actions = rt.controller.on_dock_left_down(
                        hit,
                        Point::new(sx as f32, sy as f32),
                        cat_count,
                    );
                    rt.execute_actions(actions);
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    window::release_capture();
                    let (cx, cy) = window::unpack_lparam_xy(lparam);
                    let scale = rt.dpi_scale();
                    let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                    let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                    let hit = layout::hit_test_dock(&rt.dock_layout, logical);
                    let (actions, clicked_add_category) = rt.controller.on_dock_left_up(
                        hit,
                        logical,
                        Point::new(sx as f32, sy as f32),
                        &rt.dock_layout,
                        &rt.config,
                    );
                    rt.execute_actions(actions);
                    if clicked_add_category {
                        rt.modal_menu_open = true;
                        pending_modal = Some(PendingModalMenu::NewCategory {
                            owner_hwnd: hwnd.0 as isize,
                        });
                    } else {
                        return LRESULT(0);
                    }
                }
                WM_CAPTURECHANGED => {
                    let actions = rt.controller.on_capture_changed();
                    rt.execute_actions(actions);
                    return LRESULT(0);
                }
                WM_RBUTTONUP => {
                    let (cx, cy) = window::unpack_lparam_xy(lparam);
                    let scale = rt.dpi_scale();
                    let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                    if let DockHit::Tile(tile_idx) = layout::hit_test_dock(&rt.dock_layout, logical)
                    {
                        if let Some(cat) = rt.config.categories.get(tile_idx) {
                            rt.modal_menu_open = true;
                            pending_modal = Some(PendingModalMenu::DockTile {
                                owner_hwnd: hwnd.0 as isize,
                                tile_idx,
                                cat_count: rt.config.categories.len(),
                                current_name: cat.name.clone(),
                                edit_mode: rt.controller.ui.edit_mode,
                            });
                        }
                    }
                }
                WM_DROPFILES => {
                    let (paths, client_pt) = window::extract_drop_files(wparam.0 as isize);
                    rt.handle_drop_files_on_dock(paths, client_pt);
                    return LRESULT(0);
                }
                WM_TIMER if wparam.0 == TIMER_HOVER_POLL => {
                    let cursor = window::get_cursor_screen_pos()
                        .map(|(x, y)| Point::new(x as f32, y as f32));
                    let now = rt.now_ms();
                    let cat_count = rt.config.categories.len();
                    let modal_open = rt.modal_menu_open;
                    let actions = rt.controller.tick(
                        cursor,
                        &rt.dock_layout,
                        rt.panel_layout.as_ref(),
                        cat_count,
                        now,
                        modal_open,
                    );
                    rt.execute_actions(actions);
                    return LRESULT(0);
                }
                WM_APP_ICON_READY => {
                    rt.repaint_dock();
                    if rt.controller.ui.mode.is_open() {
                        rt.repaint_panel();
                    }
                    return LRESULT(0);
                }
                WM_APP_TRAY_ICON => {
                    let event = (lparam.0 & 0xFFFF) as u32;
                    if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                        rt.modal_menu_open = true;
                        pending_modal = Some(PendingModalMenu::Tray {
                            owner_hwnd: hwnd.0 as isize,
                            config: rt.config.clone(),
                            icons_stashed: rt.icon_manager.is_stashed(),
                            edit_mode: rt.controller.ui.edit_mode,
                            autostart: config::is_autostart_enabled(),
                        });
                    }
                }
                WM_DISPLAYCHANGE => {
                    rt.handle_display_or_shell_change(false);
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
                WM_DESTROY => {
                    rt.set_poll_timer(false);
                    window::post_quit();
                    return LRESULT(0);
                }
                _ => {}
            }
        }
    }

    if let Some(modal) = pending_modal {
        dispatch_modal_menu(&shared, modal);
        return LRESULT(0);
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let Some(shared) = runtime_from_hwnd(hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };

    let mut pending_modal: Option<PendingModalMenu> = None;

    if let Ok(mut guard) = shared.try_borrow_mut() {
        if let Some(rt) = guard.as_mut() {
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
                    let (cx, cy) = window::unpack_lparam_xy(lparam);
                    let scale = rt.dpi_scale();
                    let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                    let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                    let screen_pt = Point::new(sx as f32, sy as f32);

                    if matches!(rt.controller.press, Some(PressTarget::PanelItem { .. })) {
                        let actions = rt
                            .controller
                            .on_pointer_drag_move(screen_pt, &rt.dock_layout);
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
                    let actions = rt.controller.on_panel_mouse_leave();
                    rt.execute_actions(actions);
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN => {
                    let (cx, cy) = window::unpack_lparam_xy(lparam);
                    let scale = rt.dpi_scale();
                    let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                    let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                    if let Some(pl) = &rt.panel_layout {
                        let hit = layout::hit_test_panel(pl, logical);
                        if hit == PanelHit::AddItemsButton && rt.controller.ui.explorer.is_none() {
                            if let Some(cat_idx) = rt.controller.ui.mode.active_category() {
                                if !rt.controller.ui.mode.is_locked() {
                                    let mut lock_actions = Vec::new();
                                    rt.controller
                                        .open_locked(cat_idx, &rt.config, &mut lock_actions);
                                    rt.execute_actions(lock_actions);
                                }
                                rt.modal_menu_open = true;
                                let uncategorized =
                                    catalog::find_uncategorized_desktop_items(&rt.config);
                                pending_modal = Some(PendingModalMenu::AddItems {
                                    owner_hwnd: hwnd.0 as isize,
                                    category_idx: cat_idx,
                                    uncategorized,
                                });
                            }
                        } else {
                            if matches!(hit, PanelHit::Item(_))
                                && rt.controller.ui.explorer.is_none()
                            {
                                window::set_capture(hwnd.0 as isize);
                            }
                            let actions = rt.controller.on_panel_left_down(
                                hit,
                                Point::new(sx as f32, sy as f32),
                                &rt.config,
                            );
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
                    let scale = rt.dpi_scale();
                    let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                    let (sx, sy) = window::client_to_screen(hwnd.0 as isize, cx, cy);
                    let hit = rt
                        .panel_layout
                        .as_ref()
                        .map_or(PanelHit::None, |pl| layout::hit_test_panel(pl, logical));
                    let actions = rt.controller.on_panel_left_up(
                        hit,
                        logical,
                        Point::new(sx as f32, sy as f32),
                        &rt.dock_layout,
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
                    let scale = rt.dpi_scale();
                    let logical = Point::new(cx as f32 / scale, cy as f32 / scale);
                    if let (Some(cat_idx), Some(pl)) =
                        (rt.controller.ui.mode.active_category(), &rt.panel_layout)
                    {
                        match layout::hit_test_panel(pl, logical) {
                            PanelHit::Item(item_idx) if rt.controller.ui.explorer.is_none() => {
                                let item_count = rt
                                    .config
                                    .categories
                                    .get(cat_idx)
                                    .map_or(0, |c| c.items.len());
                                if item_idx < item_count {
                                    rt.modal_menu_open = true;
                                    let categories = rt
                                        .config
                                        .categories
                                        .iter()
                                        .enumerate()
                                        .map(|(i, c)| (i, c.name.clone()))
                                        .collect();
                                    pending_modal = Some(PendingModalMenu::PanelItem {
                                        owner_hwnd: hwnd.0 as isize,
                                        category_idx: cat_idx,
                                        item_idx,
                                        item_count,
                                        categories,
                                    });
                                }
                            }
                            PanelHit::ExplorerEntry(entry_idx) => {
                                if let Some(entry) = rt
                                    .controller
                                    .ui
                                    .explorer
                                    .as_ref()
                                    .and_then(|e| e.entries.get(entry_idx))
                                    .cloned()
                                {
                                    rt.modal_menu_open = true;
                                    let categories = rt
                                        .config
                                        .categories
                                        .iter()
                                        .enumerate()
                                        .map(|(i, c)| (i, c.name.clone()))
                                        .collect();
                                    pending_modal = Some(PendingModalMenu::ExplorerEntry {
                                        owner_hwnd: hwnd.0 as isize,
                                        entry,
                                        categories,
                                    });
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
                WM_KEYDOWN => {
                    let vk = wparam.0 as u16;
                    let nav = if vk == VK_LEFT.0 {
                        Some(KeyNav::Left)
                    } else if vk == VK_RIGHT.0 {
                        Some(KeyNav::Right)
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
                        let actions = rt.controller.on_panel_deactivated(rt.modal_menu_open);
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

    if let Some(modal) = pending_modal {
        dispatch_modal_menu(&shared, modal);
        return LRESULT(0);
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Starts the interactive Windows desktop folder tiles app (single-instance mutex, COM, message loop).
pub fn run_app() -> AppResult<()> {
    desktop_icons::set_per_monitor_dpi_awareness();

    let Some(_instance_guard) = SingleInstanceGuard::acquire()? else {
        // Another instance of Desktop Folders is already running.
        return Ok(());
    };
    let _com_guard = ComGuard::init();

    let cfg = config::load_or_create_config().unwrap_or_else(|_| config::default_config());
    let monitor = desktop_icons::primary_monitor();
    let dock_layout = layout::compute_dock_layout(&cfg, &monitor);

    let backup_path = config::icon_backup_path()
        .unwrap_or_else(|_| PathBuf::from("icon_positions_backup.json"));
    let mut icon_manager = DesktopIconManager::new(backup_path.clone());
    let mut initial_banner: Option<String> = None;

    let mut diag_lines: Vec<String> = Vec::new();
    diag_lines.push(format!(
        "monitor: name='{}' bounds=({},{},{},{}) work_area=({},{},{},{}) dpi={}",
        monitor.name,
        monitor.bounds.left,
        monitor.bounds.top,
        monitor.bounds.right,
        monitor.bounds.bottom,
        monitor.work_area.left,
        monitor.work_area.top,
        monitor.work_area.right,
        monitor.work_area.bottom,
        monitor.dpi
    ));
    diag_lines.push(format!(
        "dock_screen_rect=({},{},{},{})",
        dock_layout.screen_rect.left,
        dock_layout.screen_rect.top,
        dock_layout.screen_rect.right,
        dock_layout.screen_rect.bottom
    ));
    let desktop_host = desktop_icons::find_desktop_host_hwnd();
    let desktop_defview = desktop_icons::find_desktop_defview_hwnd();
    let desktop_lv = desktop_icons::find_desktop_listview_hwnd();
    diag_lines.push(format!(
        "startup_handles: host={desktop_host:?} defview={desktop_defview:?} listview={desktop_lv:?}"
    ));
    diag_lines.push(format!(
        "config: hide_main_icons={} already_stashed={} desktop_available={}",
        cfg.hide_main_icons,
        icon_manager.is_stashed(),
        icon_manager.is_desktop_available()
    ));

    if cfg.hide_main_icons && icon_manager.is_desktop_available() {
        match icon_manager.stash_main_monitor_icons(&monitor, Some(dock_layout.screen_rect)) {
            Ok(n) => {
                diag_lines.extend(icon_manager.last_diagnostics().iter().cloned());
                diag_lines.push(format!("hide_result: Ok({n})"));
            }
            Err(err) => {
                diag_lines.extend(icon_manager.last_diagnostics().iter().cloned());
                diag_lines.push(format!("hide_result: Err({err})"));
                initial_banner = Some(format!("Main-monitor icons not hidden: {err}"));
            }
        }
    } else if !icon_manager.is_desktop_available() {
        diag_lines.push("hide_skipped: desktop SysListView32 unavailable".into());
    } else {
        diag_lines.push("hide_skipped: hide_main_icons=false".into());
    }
    diag_lines.push(format!(
        "legacy_backup_exists={} path={}",
        backup_path.exists(),
        backup_path.display()
    ));

    if let Ok(app_dir) = config::app_data_dir() {
        let log_path = app_dir.join("last_run.log");
        let _ = std::fs::write(&log_path, diag_lines.join("\n") + "\n");
    }

    LayeredWindow::register_class(DOCK_CLASS_NAME, Some(dock_wnd_proc))?;
    LayeredWindow::register_class(PANEL_CLASS_NAME, Some(panel_wnd_proc))?;

    let shared: SharedRuntime = Rc::new(RefCell::new(None));
    let user_data = Rc::as_ptr(&shared) as isize;

    let dock_window = LayeredWindow::create_dock(user_data)?;
    let panel_window = LayeredWindow::create_panel(user_data)?;

    dock_window.attach_to_desktop_owner(desktop_host);

    let dock_hwnd_raw = dock_window.hwnd_raw();
    let icons = IconCache::new(Arc::new(move || {
        window::post_icon_ready(dock_hwnd_raw);
    }));

    let tray = TrayIcon::create(dock_hwnd_raw, WM_APP_TRAY_ICON).ok();
    let taskbar_created_msg = window::register_taskbar_created_msg();

    let mut controller = InteractionController::new();
    controller.ui.status_banner = initial_banner;

    let renderer = Renderer::new(Theme::default_dark());

    {
        let mut rt = AppRuntime {
            start_instant: Instant::now(),
            config: cfg,
            monitor,
            dock_layout,
            panel_layout: None,
            controller,
            renderer,
            icons,
            icon_manager,
            dock_window,
            panel_window,
            tray,
            taskbar_created_msg,
            poll_timer_active: false,
            modal_menu_open: false,
            dock_tracking_leave: false,
            panel_tracking_leave: false,
        };

        rt.icons
            .prefetch_config(&rt.config, rt.preview_icon_px(), rt.panel_icon_px());
        rt.repaint_dock();
        rt.dock_window.show_no_activate(false);

        *shared.borrow_mut() = Some(rt);
    }

    window::run_message_loop();

    // Ensure tray & main-monitor SysListView32 region are restored cleanly on loop exit.
    if let Some(mut rt) = shared.borrow_mut().take() {
        if rt.icon_manager.is_stashed() {
            let _ = rt.icon_manager.restore_main_monitor_icons();
        }
        rt.set_poll_timer(false);
        if let Some(tray) = &mut rt.tray {
            tray.destroy();
        }
    }

    Ok(())
}

/// Finds a category index by case-insensitive name, falling back to `fallback_idx` clamped to range.
fn find_category_index(config: &AppConfig, name: &str, fallback_idx: usize) -> Option<usize> {
    if config.categories.is_empty() {
        return None;
    }
    config
        .categories
        .iter()
        .position(|c| c.name.eq_ignore_ascii_case(name))
        .or_else(|| Some(fallback_idx.min(config.categories.len() - 1)))
}

/// Renders deterministic visual verification PNGs into `out_dir` from the active config.
pub fn run_snapshot(out_dir: &Path) -> AppResult<()> {
    desktop_icons::set_per_monitor_dpi_awareness();
    let _com_guard = ComGuard::init();

    std::fs::create_dir_all(out_dir)?;

    let config = config::load_or_create_config()
        .ok()
        .filter(|c| !c.categories.is_empty())
        .unwrap_or_else(config::default_config);

    // Deterministic 1920x1080 primary monitor (1920x1032 work area @ 96 DPI).
    let monitor = MonitorInfo::fallback_primary();

    // Synchronously preload real Shell icons & image thumbnails using exact renderer sizes.
    let icons = IconCache::new_sync();
    let preview_px = layout::preview_icon_px(monitor.dpi_scale());
    let item_px = layout::item_icon_px(monitor.dpi_scale());
    for category in &config.categories {
        for (idx, item) in category.items.iter().enumerate() {
            if idx < 4 {
                let _ = icons.load_sync(&item.path, item.kind, preview_px);
            }
            let _ = icons.load_sync(&item.path, item.kind, item_px);
        }
    }

    let renderer = Renderer::new(Theme::default_dark());

    // 1. Dock idle (clear center wallpaper)
    let state_idle = UiState::default();
    let surf_idle = renderer.render_composite_preview(&config, &monitor, &state_idle, &icons);
    Renderer::save_surface_png(&surf_idle, &out_dir.join("01_dock_idle.png"))?;

    // 2. Hover-to-peek on Games
    let games_idx = find_category_index(&config, "Games", 0);
    let state_hover_games = UiState {
        mode: games_idx.map_or(PanelMode::Closed, |category_idx| PanelMode::HoverPeek {
            category_idx,
        }),
        hovered_tile: games_idx,
        ..Default::default()
    };
    let surf_hover =
        renderer.render_composite_preview(&config, &monitor, &state_hover_games, &icons);
    Renderer::save_surface_png(&surf_hover, &out_dir.join("02_hover_games.png"))?;

    // 3. Locked Images/Reactions panel with keyboard focus ring + image thumbnails
    let images_idx = find_category_index(&config, "Images", 4);
    let state_images = UiState {
        mode: images_idx.map_or(PanelMode::Closed, |category_idx| PanelMode::Locked {
            category_idx,
            focus_idx: Some(0),
        }),
        hovered_tile: images_idx,
        ..Default::default()
    };
    let surf_images = renderer.render_composite_preview(&config, &monitor, &state_images, &icons);
    Renderer::save_surface_png(&surf_images, &out_dir.join("03_locked_reactions.png"))?;

    // 4. Work panel open in Sort/Edit mode + drop highlight on another tile
    let work_idx = find_category_index(&config, "Work", 1);
    let target_idx = find_category_index(&config, "Tools", 2);
    let state_sort_work = UiState {
        mode: work_idx.map_or(PanelMode::Closed, |category_idx| PanelMode::Locked {
            category_idx,
            focus_idx: Some(1),
        }),
        edit_mode: true,
        drop_target_tile: target_idx,
        ..Default::default()
    };
    let surf_sort = renderer.render_composite_preview(&config, &monitor, &state_sort_work, &icons);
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
    let mut best: Option<(usize, usize, PathBuf, Vec<ExplorerEntry>)> = None;

    for (cat_idx, cat) in config.categories.iter().enumerate() {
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
                    let img_count = entries
                        .iter()
                        .filter(|e| e.kind == ItemKind::Image)
                        .count();
                    let dir_count = entries.iter().filter(|e| e.is_dir).count();
                    let distinct_name_bonus = if !item.label.eq_ignore_ascii_case(&cat.name) {
                        25
                    } else {
                        0
                    };
                    let score =
                        cat_bonus + distinct_name_bonus + entries.len() + img_count * 4 + dir_count * 2;
                    if best.as_ref().is_none_or(|b| score > b.0) {
                        best = Some((score, cat_idx, item.path.clone(), entries));
                    }
                }
            }
        }
    }

    best.map(|(_, cat_idx, dir, entries)| (cat_idx, dir, entries))
}

/// Renders 4 clean, privacy-safe showcase PNGs into `out_dir` for the public GitHub README:
/// 1. `01_dock_overview.png` — Top-centered 6-tile Android folder dock with `+` button & clear center wallpaper.
/// 2. `02_instant_hover_panel.png` — Instant hover panel open on `Work` showing `+ Add` & `Sort`.
/// 3. `03_in_app_explorer.png` — Expanded in-app File Explorer with breadcrumbs, `← Back`, `Explorer ↗`, subfolders, and crisp colorful image thumbnails.
/// 4. `04_sort_and_categorize.png` — Sort Mode open with drag handles & drop-target highlight on another tile.
pub fn run_snapshot_demo(out_dir: &Path) -> AppResult<()> {
    desktop_icons::set_per_monitor_dpi_awareness();
    let _com_guard = ComGuard::init();

    std::fs::create_dir_all(out_dir)?;

    let temp_dir = std::env::temp_dir().join(format!(
        "desktop-folders-demo-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_dir);
    std::fs::create_dir_all(&temp_dir)?;
    let _temp_guard = TempDirGuard(temp_dir.clone());

    let config = config::build_demo_workspace(&temp_dir)?;
    let monitor = MonitorInfo::fallback_primary();

    let icons = IconCache::new_sync();
    let preview_px = layout::preview_icon_px(monitor.dpi_scale());
    let item_px = layout::item_icon_px(monitor.dpi_scale());

    for category in &config.categories {
        for (idx, item) in category.items.iter().enumerate() {
            if idx < 4 {
                let _ = icons.load_sync(&item.path, item.kind, preview_px);
            }
            let _ = icons.load_sync(&item.path, item.kind, item_px);
        }
    }

    let renderer = Renderer::new(Theme::default_dark());

    // 1. Dock overview (6-tile top dock + '+' button + clear center wallpaper)
    let state_overview = UiState::default();
    let surf_overview =
        renderer.render_composite_preview(&config, &monitor, &state_overview, &icons);
    Renderer::save_surface_png(&surf_overview, &out_dir.join("01_dock_overview.png"))?;

    // 2. Instant hover panel open on Work (showing '+ Add' and 'Sort')
    let work_idx = find_category_index(&config, "Work", 1);
    let state_hover = UiState {
        mode: work_idx.map_or(PanelMode::Closed, |category_idx| PanelMode::HoverPeek {
            category_idx,
        }),
        hovered_tile: work_idx,
        ..Default::default()
    };
    let surf_hover = renderer.render_composite_preview(&config, &monitor, &state_hover, &icons);
    Renderer::save_surface_png(&surf_hover, &out_dir.join("02_instant_hover_panel.png"))?;

    // 3. Expanded in-app File Explorer showing breadcrumbs, Back, Explorer, subfolders & image thumbnails
    let explorer_state = if let Some((cat_idx, root_dir, entries)) =
        pick_demo_explorer_target(&config)
    {
        icons.preload_entries_sync(&entries, item_px);
        let mut exp = ExplorerState::new(cat_idx, root_dir, entries);
        exp.hovered_idx = (!exp.entries.is_empty()).then_some(0);
        exp.focus_idx = None;
        UiState {
            mode: PanelMode::Locked {
                category_idx: cat_idx,
                focus_idx: None,
            },
            hovered_tile: Some(cat_idx),
            explorer: Some(exp),
            ..Default::default()
        }
    } else {
        let fallback_cat = find_category_index(&config, "Photos", 4).unwrap_or(0);
        UiState {
            mode: PanelMode::Locked {
                category_idx: fallback_cat,
                focus_idx: Some(0),
            },
            hovered_tile: Some(fallback_cat),
            ..Default::default()
        }
    };
    let surf_explorer =
        renderer.render_composite_preview(&config, &monitor, &explorer_state, &icons);
    Renderer::save_surface_png(&surf_explorer, &out_dir.join("03_in_app_explorer.png"))?;

    // 4. Sort & Categorize mode open with drag handles & drop-target highlight on another tile
    let sort_cat = find_category_index(&config, "Work", 1);
    let drop_cat = find_category_index(&config, "Creative", 2).filter(|&i| Some(i) != sort_cat);
    let state_sort = UiState {
        mode: sort_cat.map_or(PanelMode::Closed, |category_idx| PanelMode::Locked {
            category_idx,
            focus_idx: Some(0),
        }),
        edit_mode: true,
        drop_target_tile: drop_cat,
        ..Default::default()
    };
    let surf_sort = renderer.render_composite_preview(&config, &monitor, &state_sort, &icons);
    Renderer::save_surface_png(&surf_sort, &out_dir.join("04_sort_and_categorize.png"))?;

    Ok(())
}

/// Restores any backed-up main-monitor desktop icon positions and exits.
pub fn run_restore_icons() -> AppResult<()> {
    let _ = DesktopIconManager::restore_main_icons()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Category, DockEdge, ItemKind, Rect, ScreenRect, TileItem};

    fn sample_config() -> AppConfig {
        let make_item = |id: &str, label: &str| TileItem {
            id: id.into(),
            label: label.into(),
            path: PathBuf::from(format!("C:\\Demo\\Desktop\\{label}.lnk")),
            kind: ItemKind::App,
        };
        AppConfig {
            version: 1,
            dock_edge: DockEdge::Top,
            hide_main_icons: true,
            categories: vec![
                Category {
                    id: "games".into(),
                    name: "Games".into(),
                    items: vec![
                        make_item("g1", "Arcade"),
                        make_item("g2", "Racing"),
                        make_item("g3", "Puzzle"),
                        make_item("g4", "Strategy"),
                        make_item("g5", "Co-op"),
                    ],
                },
                Category {
                    id: "work".into(),
                    name: "Work".into(),
                    items: vec![make_item("w1", "Code Editor"), make_item("w2", "Terminal")],
                },
                Category {
                    id: "creative".into(),
                    name: "Creative".into(),
                    items: vec![make_item("c1", "Photo Editor")],
                },
            ],
        }
    }

    fn sample_dock_layout() -> DockLayout {
        DockLayout {
            screen_rect: ScreenRect::new(660, 14, 1340, 140),
            width: 680.0,
            height: 126.0,
            container_rect: Rect::new(16.0, 12.0, 648.0, 102.0),
            tile_rects: vec![
                Rect::new(24.0, 16.0, 84.0, 94.0),
                Rect::new(116.0, 16.0, 84.0, 94.0),
                Rect::new(208.0, 16.0, 84.0, 94.0),
            ],
            tile_screen_rects: vec![
                Rect::new(684.0, 30.0, 84.0, 94.0),
                Rect::new(776.0, 30.0, 84.0, 94.0),
                Rect::new(868.0, 30.0, 84.0, 94.0),
            ],
            preview_rects: vec![
                Rect::new(28.0, 20.0, 76.0, 76.0),
                Rect::new(120.0, 20.0, 76.0, 76.0),
                Rect::new(212.0, 20.0, 76.0, 76.0),
            ],
            add_category_rect: Rect::new(300.0, 16.0, 64.0, 94.0),
        }
    }

    fn sample_panel_layout(item_count: usize) -> PanelLayout {
        PanelLayout {
            screen_rect: ScreenRect::new(660, 146, 1080, 446),
            width: 420.0,
            height: 300.0,
            container_rect: Rect::new(16.0, 12.0, 388.0, 276.0),
            header_rect: Rect::new(28.0, 20.0, 364.0, 34.0),
            edit_toggle_rect: Rect::new(320.0, 24.0, 64.0, 24.0),
            add_items_button_rect: Some(Rect::new(248.0, 24.0, 64.0, 24.0)),
            is_explorer: false,
            back_button_rect: None,
            open_explorer_button_rect: None,
            breadcrumb_rects: Vec::new(),
            viewport_rect: Rect::new(24.0, 58.0, 372.0, 216.0),
            item_rects: (0..item_count)
                .map(|i| {
                    Rect::new(
                        28.0 + (i % 4) as f32 * 88.0,
                        64.0 + (i / 4) as f32 * 88.0,
                        80.0,
                        80.0,
                    )
                })
                .collect(),
            cols: 4,
            rows: item_count.div_ceil(4),
            max_scroll: 0.0,
            hover_bridge_screen: Rect::new(670.0, 118.0, 120.0, 36.0),
        }
    }

    fn sample_explorer_layout(entry_count: usize, max_scroll: f32) -> PanelLayout {
        PanelLayout {
            screen_rect: ScreenRect::new(600, 146, 1280, 666),
            width: 680.0,
            height: 520.0,
            container_rect: Rect::new(16.0, 12.0, 648.0, 496.0),
            header_rect: Rect::new(28.0, 20.0, 624.0, 36.0),
            edit_toggle_rect: Rect::default(),
            add_items_button_rect: None,
            is_explorer: true,
            back_button_rect: Some(Rect::new(28.0, 24.0, 68.0, 26.0)),
            open_explorer_button_rect: Some(Rect::new(560.0, 24.0, 92.0, 26.0)),
            breadcrumb_rects: vec![
                (Rect::new(28.0, 62.0, 60.0, 22.0), 0, "Work".into()),
                (Rect::new(96.0, 62.0, 80.0, 22.0), 1, "Projects".into()),
            ],
            viewport_rect: Rect::new(24.0, 92.0, 632.0, 400.0),
            item_rects: (0..entry_count)
                .map(|i| {
                    Rect::new(
                        28.0 + (i % 5) as f32 * 124.0,
                        96.0 + (i / 5) as f32 * 108.0,
                        116.0,
                        100.0,
                    )
                })
                .collect(),
            cols: 5,
            rows: entry_count.div_ceil(5),
            max_scroll,
            hover_bridge_screen: Rect::new(670.0, 118.0, 120.0, 36.0),
        }
    }

    #[test]
    fn instant_hover_open_switch_and_leave_grace_never_launches() {
        assert_eq!(HOVER_OPEN_DELAY_MS, 0);
        assert_eq!(HOVER_SWITCH_DELAY_MS, 0);
        assert_eq!(LEAVE_GRACE_MS, 160);

        let dock = sample_dock_layout();
        let panel = sample_panel_layout(5);
        let mut ctrl = InteractionController::new();

        // Hover over tile 0 at t=100ms: opens IMMEDIATELY (0ms delay, zero timer wait!).
        let a1 = ctrl.on_dock_hover(DockHit::Tile(0), 3, 100);
        assert_eq!(ctrl.ui.mode, PanelMode::HoverPeek { category_idx: 0 });
        assert!(a1.contains(&AppAction::ShowPanelHover));
        assert!(a1.contains(&AppAction::SetPollTimer(true)));
        assert!(!a1.iter().any(|a| matches!(a, AppAction::LaunchItem { .. })));

        // Hover over an item inside the panel: NEVER launches anything!
        let a_item_hover = ctrl.on_panel_hover(PanelHit::Item(0));
        assert_eq!(ctrl.ui.hovered_item, Some(0));
        assert!(!a_item_hover
            .iter()
            .any(|a| matches!(a, AppAction::LaunchItem { .. })));

        // Glide to tile 1 at t=200ms: switches IMMEDIATELY (0ms delay!).
        let a2 = ctrl.on_dock_hover(DockHit::Tile(1), 3, 200);
        assert_eq!(ctrl.ui.mode, PanelMode::HoverPeek { category_idx: 1 });
        assert!(a2.contains(&AppAction::ShowPanelHover));
        assert!(!a2.iter().any(|a| matches!(a, AppAction::LaunchItem { .. })));

        // Pointer leaves hover zone (far away on wallpaper) at t=400ms: starts 160ms leave grace.
        let far = Point::new(100.0, 800.0);
        let _ = ctrl.tick(Some(far), &dock, Some(&panel), 3, 400, false);
        assert_eq!(ctrl.ui.mode, PanelMode::HoverPeek { category_idx: 1 });

        // Still inside 160ms grace at t=550ms -> remains open.
        let _ = ctrl.tick(Some(far), &dock, Some(&panel), 3, 550, false);
        assert_eq!(ctrl.ui.mode, PanelMode::HoverPeek { category_idx: 1 });

        // At t=560ms (160ms elapsed) -> closes cleanly and turns off timer.
        let a5 = ctrl.tick(Some(far), &dock, Some(&panel), 3, 560, false);
        assert_eq!(ctrl.ui.mode, PanelMode::Closed);
        assert!(a5.contains(&AppAction::HidePanel));
        assert!(a5.contains(&AppAction::SetPollTimer(false)));
    }

    #[test]
    fn click_to_lock_toggle_and_keyboard_navigation() {
        let cfg = sample_config();
        let dock = sample_dock_layout();
        let panel = sample_panel_layout(cfg.categories[0].items.len());
        let mut ctrl = InteractionController::new();

        // Click tile 0 -> locks panel with focus on item 0.
        let _ = ctrl.on_dock_left_down(DockHit::Tile(0), Point::new(710.0, 60.0), 3);
        let (a1, add_clicked) = ctrl.on_dock_left_up(
            DockHit::Tile(0),
            Point::new(50.0, 50.0),
            Point::new(710.0, 60.0),
            &dock,
            &cfg,
        );
        assert!(!add_clicked);
        assert_eq!(
            ctrl.ui.mode,
            PanelMode::Locked {
                category_idx: 0,
                focus_idx: Some(0)
            }
        );
        assert!(a1.contains(&AppAction::ShowPanelLocked));

        // 2D arrow-key navigation across 4-column grid (5 items: row 0 = 0..3, row 1 = 4)
        let _ = ctrl.on_key_down(KeyNav::Right, &cfg, Some(&panel));
        assert_eq!(ctrl.ui.mode.focus_idx(), Some(1));
        let _ = ctrl.on_key_down(KeyNav::Left, &cfg, Some(&panel));
        assert_eq!(ctrl.ui.mode.focus_idx(), Some(0));
        let _ = ctrl.on_key_down(KeyNav::Down, &cfg, Some(&panel));
        assert_eq!(ctrl.ui.mode.focus_idx(), Some(4));
        let _ = ctrl.on_key_down(KeyNav::Up, &cfg, Some(&panel));
        assert_eq!(ctrl.ui.mode.focus_idx(), Some(0));

        // Tab advances focus 0 -> 1 -> 2, Shift+Tab goes back 2 -> 1.
        let _ = ctrl.on_key_down(KeyNav::Tab, &cfg, Some(&panel));
        assert_eq!(ctrl.ui.mode.focus_idx(), Some(1));
        let _ = ctrl.on_key_down(KeyNav::Tab, &cfg, Some(&panel));
        assert_eq!(ctrl.ui.mode.focus_idx(), Some(2));
        let _ = ctrl.on_key_down(KeyNav::ShiftTab, &cfg, Some(&panel));
        assert_eq!(ctrl.ui.mode.focus_idx(), Some(1));

        // Enter launches focused item 1 and closes panel.
        let a_launch = ctrl.on_key_down(KeyNav::Enter, &cfg, Some(&panel));
        assert_eq!(ctrl.ui.mode, PanelMode::Closed);
        assert!(a_launch.contains(&AppAction::LaunchItem {
            category_idx: 0,
            item_idx: 1
        }));
        assert!(a_launch.contains(&AppAction::HidePanel));

        // Re-lock tile 0, then click tile 0 again -> closes it.
        let _ = ctrl.on_dock_left_down(DockHit::Tile(0), Point::new(710.0, 60.0), 3);
        let _ = ctrl.on_dock_left_up(
            DockHit::Tile(0),
            Point::new(50.0, 50.0),
            Point::new(710.0, 60.0),
            &dock,
            &cfg,
        );
        assert!(ctrl.ui.mode.is_locked());

        let _ = ctrl.on_dock_left_down(DockHit::Tile(0), Point::new(710.0, 60.0), 3);
        let (a_toggle, _) = ctrl.on_dock_left_up(
            DockHit::Tile(0),
            Point::new(50.0, 50.0),
            Point::new(710.0, 60.0),
            &dock,
            &cfg,
        );
        assert_eq!(ctrl.ui.mode, PanelMode::Closed);
        assert!(a_toggle.contains(&AppAction::HidePanel));

        // Re-lock and press Escape -> closes without launching.
        let _ = ctrl.on_dock_left_down(DockHit::Tile(1), Point::new(800.0, 60.0), 3);
        let _ = ctrl.on_dock_left_up(
            DockHit::Tile(1),
            Point::new(150.0, 50.0),
            Point::new(800.0, 60.0),
            &dock,
            &cfg,
        );
        let a_esc = ctrl.on_key_down(KeyNav::Escape, &cfg, Some(&panel));
        assert_eq!(ctrl.ui.mode, PanelMode::Closed);
        assert!(!a_esc
            .iter()
            .any(|a| matches!(a, AppAction::LaunchItem { .. })));
    }

    #[test]
    fn explorer_drill_down_back_breadcrumb_nav_and_locked_hover_protection() {
        let cfg = sample_config();
        let dock = sample_dock_layout();
        let mut ctrl = InteractionController::new();

        let root_dir = PathBuf::from("C:\\Demo\\Projects");
        let sub_a = root_dir.join("Design");
        let sub_b = sub_a.join("Exports");
        let file_entry = ExplorerEntry {
            name: "readme.md".into(),
            path: sub_b.join("readme.md"),
            kind: ItemKind::File,
            is_dir: false,
            size_bytes: Some(512),
        };

        let root_entries = vec![
            ExplorerEntry {
                name: "Design".into(),
                path: sub_a.clone(),
                kind: ItemKind::Folder,
                is_dir: true,
                size_bytes: None,
            },
            ExplorerEntry {
                name: "a.png".into(),
                path: root_dir.join("a.png"),
                kind: ItemKind::Image,
                is_dir: false,
                size_bytes: Some(1024),
            },
            ExplorerEntry {
                name: "b.png".into(),
                path: root_dir.join("b.png"),
                kind: ItemKind::Image,
                is_dir: false,
                size_bytes: Some(1024),
            },
            ExplorerEntry {
                name: "c.png".into(),
                path: root_dir.join("c.png"),
                kind: ItemKind::Image,
                is_dir: false,
                size_bytes: Some(1024),
            },
            ExplorerEntry {
                name: "d.png".into(),
                path: root_dir.join("d.png"),
                kind: ItemKind::Image,
                is_dir: false,
                size_bytes: Some(1024),
            },
            ExplorerEntry {
                name: "e.png".into(),
                path: root_dir.join("e.png"),
                kind: ItemKind::Image,
                is_dir: false,
                size_bytes: Some(1024),
            },
        ];

        // Enter explorer at depth 1 (Locks panel on category 1).
        let a_enter = ctrl.enter_explorer(1, root_dir.clone(), root_entries.clone(), None);
        assert!(a_enter.contains(&AppAction::ShowPanelLocked));
        assert!(ctrl.ui.mode.is_locked());
        assert_eq!(ctrl.ui.mode.active_category(), Some(1));
        assert_eq!(ctrl.ui.explorer.as_ref().unwrap().depth(), 1);

        // Hovering another dock tile (tile 0) MUST NOT close or overwrite locked File Explorer!
        let _ = ctrl.on_dock_hover(DockHit::Tile(0), 3, 500);
        assert_eq!(ctrl.ui.mode.active_category(), Some(1));
        assert!(ctrl.ui.is_explorer_open());

        // 5-column keyboard nav & mouse wheel scrolling inside explorer.
        let exp_layout = sample_explorer_layout(root_entries.len(), 200.0);
        let _ = ctrl.on_key_down(KeyNav::Down, &cfg, Some(&exp_layout));
        assert_eq!(ctrl.ui.explorer.as_ref().unwrap().focus_idx, Some(5));
        let _ = ctrl.on_key_down(KeyNav::Up, &cfg, Some(&exp_layout));
        assert_eq!(ctrl.ui.explorer.as_ref().unwrap().focus_idx, Some(0));

        let a_scroll = ctrl.on_mouse_wheel(-120, &exp_layout);
        assert!(a_scroll.contains(&AppAction::RepaintPanel));
        assert!(ctrl.ui.explorer.as_ref().unwrap().scroll_offset > 0.0);

        // Click entry 0 ("Design" folder) -> emits ExplorerNavigateDir { push: true }.
        let _ = ctrl.on_panel_left_down(PanelHit::ExplorerEntry(0), Point::new(700.0, 260.0), &cfg);
        let a_drill = ctrl.on_panel_left_up(
            PanelHit::ExplorerEntry(0),
            Point::new(50.0, 120.0),
            Point::new(700.0, 260.0),
            &dock,
            Some(&exp_layout),
            &cfg,
        );
        assert!(a_drill.contains(&AppAction::ExplorerNavigateDir {
            dir: sub_a.clone(),
            push: true
        }));

        // Push Design -> depth 2, then push Exports -> depth 3.
        let _ = ctrl.push_explorer_dir(sub_a.clone(), vec![], None);
        let _ = ctrl.push_explorer_dir(sub_b.clone(), vec![file_entry.clone()], None);
        assert_eq!(ctrl.ui.explorer.as_ref().unwrap().depth(), 3);

        // Backspace pops Exports -> reloads Design (depth 2).
        let a_back = ctrl.on_key_down(KeyNav::Backspace, &cfg, Some(&exp_layout));
        assert_eq!(ctrl.ui.explorer.as_ref().unwrap().depth(), 2);
        assert!(a_back.contains(&AppAction::ExplorerNavigateDir {
            dir: sub_a.clone(),
            push: false
        }));

        // Breadcrumb(1) truncates to stack[0] (root_dir, depth 1).
        let a_bc1 = ctrl.on_panel_left_down(PanelHit::Breadcrumb(1), Point::new(700.0, 210.0), &cfg);
        assert_eq!(ctrl.ui.explorer.as_ref().unwrap().depth(), 1);
        assert!(a_bc1.contains(&AppAction::ExplorerNavigateDir {
            dir: root_dir.clone(),
            push: false
        }));

        // BackButton at depth 1 exits explorer cleanly back to locked category 1 view!
        let a_exit = ctrl.on_panel_left_down(PanelHit::BackButton, Point::new(640.0, 180.0), &cfg);
        assert!(!ctrl.ui.is_explorer_open());
        assert_eq!(ctrl.ui.mode.active_category(), Some(1));
        assert!(a_exit.contains(&AppAction::RepaintPanel));

        // Re-enter and click Breadcrumb(0) -> exits explorer back to category view.
        let _ = ctrl.enter_explorer(1, root_dir, vec![file_entry.clone()], None);
        let _ = ctrl.on_panel_left_down(PanelHit::Breadcrumb(0), Point::new(640.0, 210.0), &cfg);
        assert!(!ctrl.ui.is_explorer_open());
        assert_eq!(ctrl.ui.mode.active_category(), Some(1));

        // Re-enter and press Enter on file entry -> launches file and closes panel.
        let _ = ctrl.enter_explorer(1, sub_b, vec![file_entry.clone()], None);
        let a_open_file = ctrl.on_key_down(KeyNav::Enter, &cfg, Some(&exp_layout));
        assert_eq!(ctrl.ui.mode, PanelMode::Closed);
        assert!(!ctrl.ui.is_explorer_open());
        assert!(a_open_file.contains(&AppAction::LaunchExplorerEntry { entry: file_entry }));
    }

    #[test]
    fn category_create_button_and_delete_sync_keep_state_consistent() {
        let mut cfg = sample_config();
        let dock = sample_dock_layout();
        let mut ctrl = InteractionController::new();

        // Clicking DockHit::AddCategory reports clicked_add_category = true.
        let _ = ctrl.on_dock_left_down(DockHit::AddCategory, Point::new(980.0, 60.0), 3);
        let (_, add_clicked) = ctrl.on_dock_left_up(
            DockHit::AddCategory,
            Point::new(320.0, 50.0),
            Point::new(980.0, 60.0),
            &dock,
            &cfg,
        );
        assert!(add_clicked);

        // Add category -> index 3; lock open category 3.
        let new_idx = catalog::add_category(&mut cfg, "Utilities".into());
        assert_eq!(new_idx, 3);
        let mut open_actions = Vec::new();
        ctrl.open_locked(new_idx, &cfg, &mut open_actions);
        assert_eq!(ctrl.ui.mode.active_category(), Some(3));

        // Delete category 1 -> active category shifts from 3 to 2!
        assert!(catalog::delete_category(&mut cfg, 1).is_some());
        let a_shift = ctrl.sync_after_category_deleted(1, cfg.categories.len());
        assert_eq!(ctrl.ui.mode.active_category(), Some(2));
        assert!(a_shift.contains(&AppAction::RepaintDock));
        assert!(a_shift.contains(&AppAction::RepaintPanel));

        // Delete active category 2 -> closes panel cleanly!
        assert!(catalog::delete_category(&mut cfg, 2).is_some());
        let a_close = ctrl.sync_after_category_deleted(2, cfg.categories.len());
        assert_eq!(ctrl.ui.mode, PanelMode::Closed);
        assert!(a_close.contains(&AppAction::HidePanel));
    }

    #[test]
    fn internal_drag_reorders_or_moves_category_without_launching() {
        let cfg = sample_config();
        let dock = sample_dock_layout();
        let panel = sample_panel_layout(cfg.categories[0].items.len());
        let mut ctrl = InteractionController::new();

        // Lock Games (cat 0).
        let _ = ctrl.on_dock_left_down(DockHit::Tile(0), Point::new(710.0, 60.0), 3);
        let _ = ctrl.on_dock_left_up(
            DockHit::Tile(0),
            Point::new(50.0, 50.0),
            Point::new(710.0, 60.0),
            &dock,
            &cfg,
        );

        // Press item 0, drag >6px into the gap next to item 3 -> panel_drop_index snaps to item 3!
        let _ = ctrl.on_panel_left_down(PanelHit::Item(0), Point::new(700.0, 220.0), &cfg);
        let _ = ctrl.on_pointer_drag_move(Point::new(750.0, 220.0), &dock);
        assert!(ctrl.ui.dragging_item.is_some());

        let a_reorder = ctrl.on_panel_left_up(
            PanelHit::Background,
            Point::new(290.0, 100.0),
            Point::new(950.0, 220.0),
            &dock,
            Some(&panel),
            &cfg,
        );
        assert!(a_reorder.contains(&AppAction::ReorderItem {
            category_idx: 0,
            from_idx: 0,
            to_idx: 3
        }));
        assert!(!a_reorder
            .iter()
            .any(|a| matches!(a, AppAction::LaunchItem { .. })));

        // Press item 1, drag onto outer 6px halo of dock tile 2 -> MoveItemToCategory!
        let _ = ctrl.on_panel_left_down(PanelHit::Item(1), Point::new(790.0, 220.0), &cfg);
        let _ = ctrl.on_pointer_drag_move(Point::new(955.0, 70.0), &dock);
        assert_eq!(ctrl.ui.drop_target_tile, Some(2));

        let a_move = ctrl.on_panel_left_up(
            PanelHit::None,
            Point::new(295.0, -76.0),
            Point::new(955.0, 70.0),
            &dock,
            Some(&panel),
            &cfg,
        );
        assert!(a_move.contains(&AppAction::MoveItemToCategory {
            from_category: 0,
            item_idx: 1,
            to_category: 2
        }));
        assert!(!a_move
            .iter()
            .any(|a| matches!(a, AppAction::LaunchItem { .. })));
    }

    #[test]
    fn capture_changed_and_mutation_sync_keep_state_consistent() {
        let mut cfg = sample_config();
        let dock = sample_dock_layout();
        let mut ctrl = InteractionController::new();

        // Lock Games (cat 0), start dragging item 0, then lose mouse capture -> drag cleanly cleared.
        let _ = ctrl.on_dock_left_down(DockHit::Tile(0), Point::new(710.0, 60.0), 3);
        let _ = ctrl.on_dock_left_up(
            DockHit::Tile(0),
            Point::new(50.0, 50.0),
            Point::new(710.0, 60.0),
            &dock,
            &cfg,
        );
        let _ = ctrl.on_panel_left_down(PanelHit::Item(0), Point::new(700.0, 220.0), &cfg);
        let _ = ctrl.on_pointer_drag_move(Point::new(900.0, 70.0), &dock);
        assert!(ctrl.ui.dragging_item.is_some());
        assert_eq!(ctrl.ui.drop_target_tile, Some(2));

        let cancel = ctrl.on_capture_changed();
        assert!(ctrl.ui.dragging_item.is_none());
        assert!(ctrl.ui.drop_target_tile.is_none());
        assert!(cancel.contains(&AppAction::RepaintDock));
        assert!(cancel.contains(&AppAction::RepaintPanel));

        // Category reorder remaps locked active category index (0 moved to 2 -> locked follows to 2).
        ctrl.sync_after_category_reorder(0, 2);
        assert_eq!(ctrl.ui.mode.active_category(), Some(2));

        // Item removal clamps focus_idx to valid range.
        ctrl.ui.mode = PanelMode::Locked {
            category_idx: 1,
            focus_idx: Some(1),
        };
        cfg.categories[1].items.pop(); // Now length 1
        ctrl.sync_after_items_changed(&cfg);
        assert_eq!(ctrl.ui.mode.focus_idx(), Some(0));
        cfg.categories[1].items.clear(); // Now empty
        ctrl.sync_after_items_changed(&cfg);
        assert_eq!(ctrl.ui.mode.focus_idx(), None);
    }

    #[test]
    fn explicit_click_without_drag_launches_item() {
        let cfg = sample_config();
        let dock = sample_dock_layout();
        let panel = sample_panel_layout(cfg.categories[0].items.len());
        let mut ctrl = InteractionController::new();

        let _ = ctrl.on_dock_left_down(DockHit::Tile(0), Point::new(710.0, 60.0), 3);
        let _ = ctrl.on_dock_left_up(
            DockHit::Tile(0),
            Point::new(50.0, 50.0),
            Point::new(710.0, 60.0),
            &dock,
            &cfg,
        );

        // Press item 2 and release within 2px (below 6px threshold) -> LaunchItem!
        let _ = ctrl.on_panel_left_down(PanelHit::Item(2), Point::new(700.0, 220.0), &cfg);
        let _ = ctrl.on_pointer_drag_move(Point::new(702.0, 221.0), &dock);
        assert!(ctrl.ui.dragging_item.is_none());

        let actions = ctrl.on_panel_left_up(
            PanelHit::Item(2),
            Point::new(42.0, 75.0),
            Point::new(702.0, 221.0),
            &dock,
            Some(&panel),
            &cfg,
        );
        assert!(actions.contains(&AppAction::LaunchItem {
            category_idx: 0,
            item_idx: 2
        }));
        assert_eq!(ctrl.ui.mode, PanelMode::Closed);
    }
}
