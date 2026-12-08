//! Pure geometry layout engine for the dock, flyout panel, hover bridge, hit-testing,
//! and 2D keyboard grid navigation. Zero Win32 dependencies.
//!
//! Owned by Builder 2 (`ui-render`).

use crate::types::{
    AppConfig, Category, DockEdge, DockHit, ExplorerState, MonitorInfo, PanelHit, Point, Rect,
    ScreenRect, UiState,
};

// ── Dock geometry constants (logical px) ────────────────────────────────────

/// Rounded squircle preview box dimensions (Android folder style).
pub const TILE_PREVIEW_SIZE: f32 = 84.0;
/// Outer tile hit/label cell width.
pub const TILE_WIDTH: f32 = 92.0;
/// Outer tile hit/label cell height (4px top + 84px squircle + 6px gap + 20px label).
pub const TILE_HEIGHT: f32 = 114.0;
/// Trailing `+` New Category button width in horizontal docks (`Top`/`Bottom`).
pub const ADD_CATEGORY_H_WIDTH: f32 = 58.0;
/// Trailing `+` New Category button height in vertical docks (`Left`/`Right`).
pub const ADD_CATEGORY_V_HEIGHT: f32 = 54.0;
/// Gap between neighboring tiles along the dock axis.
pub const TILE_GAP_H: f32 = 10.0;
pub const TILE_GAP_V: f32 = 8.0;
/// Inner padding inside the frosted glass dock pill.
pub const DOCK_INNER_PAD_X: f32 = 14.0;
pub const DOCK_INNER_PAD_Y: f32 = 12.0;
/// Outer shadow padding around the dock pill inside the layered dock window.
/// Keeping `DOCK_SHADOW_TOP == 14.0` places the visible glass pill 14 logical px below
/// the top of `work_area` while keeping `screen_rect` strictly inside `work_area`.
pub const DOCK_SHADOW_X: f32 = 16.0;
pub const DOCK_SHADOW_TOP: f32 = 14.0;
pub const DOCK_SHADOW_BOTTOM: f32 = 18.0;

// ── Panel geometry constants (logical px) ───────────────────────────────────

/// Fixed 4-column item grid inside the category flyout panel.
pub const PANEL_COLS: usize = 4;
/// Maximum visible rows in category mode before vertical scrolling activates.
pub const PANEL_MAX_VISIBLE_ROWS: usize = 4;
/// Logical dimensions of a single item cell inside the category panel grid.
pub const PANEL_ITEM_W: f32 = 92.0;
pub const PANEL_ITEM_H: f32 = 102.0;
pub const PANEL_ITEM_GAP_X: f32 = 8.0;
pub const PANEL_ITEM_GAP_Y: f32 = 8.0;
/// Inner padding of the panel glass card.
pub const PANEL_PAD_X: f32 = 16.0;
pub const PANEL_PAD_TOP: f32 = 10.0;
pub const PANEL_PAD_BOTTOM: f32 = 14.0;
pub const PANEL_HEADER_H: f32 = 42.0;
pub const PANEL_HEADER_GAP: f32 = 10.0;
pub const PANEL_VIEWPORT_PAD_Y: f32 = 4.0;
/// Visual gap between the dock pill and the flyout panel card.
pub const PANEL_GAP: f32 = 10.0;
/// Outer shadow padding inside the layered panel window.
pub const PANEL_SHADOW_X: f32 = 18.0;
pub const PANEL_SHADOW_TOP: f32 = 14.0;
pub const PANEL_SHADOW_BOTTOM: f32 = 22.0;

// ── Expanded In-App File Explorer geometry constants (logical px) ───────────

/// 5-column entry grid inside the expanded in-app File Explorer.
pub const EXPLORER_COLS: usize = 5;
/// Maximum visible rows in explorer mode before vertical scrolling activates.
pub const EXPLORER_MAX_VISIBLE_ROWS: usize = 4;
/// Logical dimensions of a single entry cell inside the explorer grid.
pub const EXPLORER_ITEM_W: f32 = 120.0;
pub const EXPLORER_ITEM_H: f32 = 106.0;
pub const EXPLORER_ITEM_GAP_X: f32 = 10.0;
pub const EXPLORER_ITEM_GAP_Y: f32 = 8.0;
pub const EXPLORER_PAD_X: f32 = 18.0;
/// Combined height of explorer header row 1 (`← Back`, title, `Explorer ↗`) + row 2 (breadcrumbs).
pub const EXPLORER_HEADER_H: f32 = 70.0;

/// Canonical physical pixel size to request for 2×2 folder preview icons/thumbnails.
pub fn preview_icon_px(dpi_scale: f32) -> u32 {
    ((32.0 * dpi_scale.max(0.5)).round() as u32).max(16)
}

/// Canonical physical pixel size to request for panel item icons/thumbnails.
pub fn item_icon_px(dpi_scale: f32) -> u32 {
    ((48.0 * dpi_scale.max(0.5)).round() as u32).max(24)
}

/// Computed geometry for the tile dock window.
#[derive(Debug, Clone)]
pub struct DockLayout {
    /// Physical screen coordinates of the dock window (including shadow padding).
    pub screen_rect: ScreenRect,
    /// Logical width/height of the dock window.
    pub width: f32,
    pub height: f32,
    /// Logical pill container rect inside the dock window.
    pub container_rect: Rect,
    /// Logical rect for each category tile inside the dock window.
    pub tile_rects: Vec<Rect>,
    /// Physical screen rect for each category tile (for cross-window hover/drag hit-testing).
    pub tile_screen_rects: Vec<Rect>,
    /// Logical squircle preview box inside each tile (`tile_rects[i]` subset).
    pub preview_rects: Vec<Rect>,
    /// Logical rect for the trailing `+` New Category pill button inside the dock window.
    pub add_category_rect: Rect,
}

impl DockLayout {
    /// Physical screen rectangle of the visible frosted glass dock pill (excluding outer shadow).
    pub fn container_screen_rect(&self, dpi_scale: f32) -> Rect {
        let scale = dpi_scale.max(0.5);
        Rect::new(
            self.screen_rect.left as f32 + self.container_rect.x * scale,
            self.screen_rect.top as f32 + self.container_rect.y * scale,
            self.container_rect.w * scale,
            self.container_rect.h * scale,
        )
    }

    /// Physical screen rectangle of the `+` New Category button.
    pub fn add_category_screen_rect(&self, dpi_scale: f32) -> Rect {
        let scale = dpi_scale.max(0.5);
        Rect::new(
            self.screen_rect.left as f32 + self.add_category_rect.x * scale,
            self.screen_rect.top as f32 + self.add_category_rect.y * scale,
            self.add_category_rect.w * scale,
            self.add_category_rect.h * scale,
        )
    }
}

/// Computed geometry for the flyout panel window (supports both category and in-app explorer modes).
#[derive(Debug, Clone)]
pub struct PanelLayout {
    /// Physical screen coordinates of the panel window (clamped strictly inside `monitor.work_area`).
    pub screen_rect: ScreenRect,
    /// Logical width/height of the panel window.
    pub width: f32,
    pub height: f32,
    /// Logical glass container rect inside the panel window.
    pub container_rect: Rect,
    /// Logical header rect (title + controls; includes breadcrumb row in explorer mode).
    pub header_rect: Rect,
    /// Logical Edit/Sort toggle pill rect inside header (category mode).
    pub edit_toggle_rect: Rect,
    /// Logical `+ Add` pill rect beside `Sort` in category mode (`None` in explorer mode).
    pub add_items_button_rect: Option<Rect>,
    /// Logical `← Back` pill rect in explorer mode (`None` in category mode).
    pub back_button_rect: Option<Rect>,
    /// Logical `Explorer ↗` pill rect in explorer mode (`None` in category mode).
    pub open_explorer_button_rect: Option<Rect>,
    /// Clickable breadcrumb segments `(logical_rect, breadcrumb_idx, label)` in explorer mode.
    /// `breadcrumb_idx == 0` is the parent category root; `k >= 1` maps to `explorer.stack[k - 1]`.
    pub breadcrumb_rects: Vec<(Rect, usize, String)>,
    /// Logical scrollable item viewport rect.
    pub viewport_rect: Rect,
    /// Logical rect for each item/entry cell inside the panel window (already offset by scroll).
    pub item_rects: Vec<Rect>,
    /// True when the panel is displaying the expanded in-app File Explorer.
    pub is_explorer: bool,
    /// Number of columns in the grid (`PANEL_COLS` = 4 in category mode, `EXPLORER_COLS` = 5 in explorer mode).
    pub cols: usize,
    /// Total number of rows in the item grid.
    pub rows: usize,
    /// Maximum vertical scroll offset in logical px (`0.0` when all items fit).
    pub max_scroll: f32,
    /// Forgiving physical-screen bridge corridor connecting the anchor tile to the panel.
    pub hover_bridge_screen: Rect,
}

impl PanelLayout {
    /// Logical cell height for the current panel mode.
    pub fn item_height(&self) -> f32 {
        if self.is_explorer {
            EXPLORER_ITEM_H
        } else {
            PANEL_ITEM_H
        }
    }

    /// Logical vertical gap between grid rows for the current panel mode.
    pub fn item_gap_y(&self) -> f32 {
        if self.is_explorer {
            EXPLORER_ITEM_GAP_Y
        } else {
            PANEL_ITEM_GAP_Y
        }
    }

    /// Total scrollable logical height of the grid content.
    pub fn content_height(&self) -> f32 {
        let rows = self.rows.max(1);
        PANEL_VIEWPORT_PAD_Y * 2.0
            + rows as f32 * self.item_height()
            + rows.saturating_sub(1) as f32 * self.item_gap_y()
    }

    /// Logical rect of the thin vertical scrollbar track when scrolling is active.
    pub fn scrollbar_track_rect(&self) -> Option<Rect> {
        if self.max_scroll <= 0.5 {
            return None;
        }
        let track_w = 4.0;
        let track_x = (self.container_rect.right() - 8.0).max(self.viewport_rect.right() + 2.0);
        let track_y = self.viewport_rect.y + 4.0;
        let track_h = (self.viewport_rect.h - 8.0).max(16.0);
        Some(Rect::new(track_x, track_y, track_w, track_h))
    }

    /// Logical rect of the vertical scrollbar thumb for the given `scroll_offset`.
    pub fn scrollbar_thumb_rect(&self, scroll_offset: f32) -> Option<Rect> {
        let track = self.scrollbar_track_rect()?;
        let content_h = self.content_height().max(self.viewport_rect.h.max(1.0));
        let ratio = (self.viewport_rect.h / content_h).clamp(0.15, 1.0);
        let thumb_h = (track.h * ratio).max(24.0).min(track.h);
        let progress = if self.max_scroll > 0.0 {
            (scroll_offset / self.max_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let thumb_y = track.y + (track.h - thumb_h) * progress;
        Some(Rect::new(track.x, thumb_y, track.w, thumb_h))
    }

    /// Physical screen rectangle of the visible glass panel card (excluding outer shadow).
    pub fn container_screen_rect(&self, dpi_scale: f32) -> Rect {
        let scale = dpi_scale.max(0.5);
        Rect::new(
            self.screen_rect.left as f32 + self.container_rect.x * scale,
            self.screen_rect.top as f32 + self.container_rect.y * scale,
            self.container_rect.w * scale,
            self.container_rect.h * scale,
        )
    }
}

/// Computes dock placement along `config.dock_edge` of `monitor.work_area`, keeping the center clear.
pub fn compute_dock_layout(config: &AppConfig, monitor: &MonitorInfo) -> DockLayout {
    let scale = monitor.dpi_scale();
    let count = config.categories.len();
    let horizontal = config.dock_edge.is_horizontal();

    let (container_w, container_h, gap) = if count == 0 {
        if horizontal {
            (256.0, 68.0, TILE_GAP_H)
        } else {
            (120.0, 120.0, TILE_GAP_V)
        }
    } else if horizontal {
        let gap = TILE_GAP_H;
        let w = DOCK_INNER_PAD_X * 2.0
            + count as f32 * TILE_WIDTH
            + count as f32 * gap
            + ADD_CATEGORY_H_WIDTH;
        let h = DOCK_INNER_PAD_Y * 2.0 + TILE_HEIGHT;
        (w, h, gap)
    } else {
        // Vertical dock: gently tighten gap if many categories would otherwise exceed work area height.
        let avail_logical_h = (monitor.work_area.height() as f32 / scale)
            - DOCK_SHADOW_TOP
            - DOCK_SHADOW_BOTTOM
            - DOCK_INNER_PAD_Y * 2.0;
        let default_h =
            count as f32 * TILE_HEIGHT + count as f32 * TILE_GAP_V + ADD_CATEGORY_V_HEIGHT;
        let gap = if default_h > avail_logical_h {
            let needed = (avail_logical_h - count as f32 * TILE_HEIGHT - ADD_CATEGORY_V_HEIGHT)
                / count as f32;
            needed.clamp(2.0, TILE_GAP_V)
        } else {
            TILE_GAP_V
        };
        let w = DOCK_INNER_PAD_X * 2.0 + TILE_WIDTH;
        let h = DOCK_INNER_PAD_Y * 2.0
            + count as f32 * TILE_HEIGHT
            + count as f32 * gap
            + ADD_CATEGORY_V_HEIGHT;
        (w, h, gap)
    };

    let width = container_w + DOCK_SHADOW_X * 2.0;
    let height = container_h + DOCK_SHADOW_TOP + DOCK_SHADOW_BOTTOM;
    let container_rect = Rect::new(DOCK_SHADOW_X, DOCK_SHADOW_TOP, container_w, container_h);

    let win_w = (width * scale).round().max(1.0) as i32;
    let win_h = (height * scale).round().max(1.0) as i32;
    let wa = monitor.work_area;

    let (desired_x, desired_y) = match config.dock_edge {
        DockEdge::Top => {
            // Centered horizontally along the top edge (`DOCK_SHADOW_TOP == 14px` margin).
            let x = wa.left + (wa.width() - win_w) / 2;
            let y = wa.top;
            (x, y)
        }
        DockEdge::Bottom => {
            // Centered horizontally along the bottom edge just above the taskbar.
            let x = wa.left + (wa.width() - win_w) / 2;
            let y = wa.bottom - win_h;
            (x, y)
        }
        DockEdge::Left => {
            // Centered vertically along the left edge of the primary monitor work area.
            let x = wa.left;
            let y = wa.top + (wa.height() - win_h) / 2;
            (x, y)
        }
        DockEdge::Right => {
            // Centered vertically along the right edge of the primary monitor work area.
            let x = wa.right - win_w;
            let y = wa.top + (wa.height() - win_h) / 2;
            (x, y)
        }
    };

    let screen_rect = clamp_window_to_work_area(desired_x, desired_y, win_w, win_h, wa);

    let mut tile_rects = Vec::with_capacity(count);
    let mut tile_screen_rects = Vec::with_capacity(count);
    let mut preview_rects = Vec::with_capacity(count);

    for i in 0..count {
        let (tx, ty) = if horizontal {
            (
                container_rect.x + DOCK_INNER_PAD_X + i as f32 * (TILE_WIDTH + gap),
                container_rect.y + DOCK_INNER_PAD_Y,
            )
        } else {
            (
                container_rect.x + DOCK_INNER_PAD_X,
                container_rect.y + DOCK_INNER_PAD_Y + i as f32 * (TILE_HEIGHT + gap),
            )
        };
        let tile = Rect::new(tx, ty, TILE_WIDTH, TILE_HEIGHT);
        let preview = Rect::new(
            tx + (TILE_WIDTH - TILE_PREVIEW_SIZE) * 0.5,
            ty + 4.0,
            TILE_PREVIEW_SIZE,
            TILE_PREVIEW_SIZE,
        );
        let tile_screen = Rect::new(
            screen_rect.left as f32 + tile.x * scale,
            screen_rect.top as f32 + tile.y * scale,
            tile.w * scale,
            tile.h * scale,
        );
        tile_rects.push(tile);
        preview_rects.push(preview);
        tile_screen_rects.push(tile_screen);
    }

    let add_category_rect = if count == 0 {
        if horizontal {
            let btn_w = 46.0;
            let btn_h = 44.0;
            Rect::new(
                container_rect.right() - DOCK_INNER_PAD_X - btn_w,
                container_rect.y + (container_rect.h - btn_h) * 0.5,
                btn_w,
                btn_h,
            )
        } else {
            Rect::new(
                container_rect.x + 18.0,
                container_rect.y + 38.0,
                84.0,
                44.0,
            )
        }
    } else if horizontal {
        Rect::new(
            container_rect.x + DOCK_INNER_PAD_X + count as f32 * (TILE_WIDTH + gap),
            container_rect.y + DOCK_INNER_PAD_Y,
            ADD_CATEGORY_H_WIDTH,
            TILE_HEIGHT,
        )
    } else {
        Rect::new(
            container_rect.x + DOCK_INNER_PAD_X,
            container_rect.y + DOCK_INNER_PAD_Y + count as f32 * (TILE_HEIGHT + gap),
            TILE_WIDTH,
            ADD_CATEGORY_V_HEIGHT,
        )
    };

    DockLayout {
        screen_rect,
        width,
        height,
        container_rect,
        tile_rects,
        tile_screen_rects,
        preview_rects,
        add_category_rect,
    }
}

/// Computes flyout panel layout for the active `UiState` — automatically switching between
/// the 4-column category grid and the spacious 5-column in-app File Explorer when `ui.explorer` is `Some`.
pub fn compute_panel_layout_for_state(
    category: &Category,
    dock: &DockLayout,
    category_idx: usize,
    dock_edge: DockEdge,
    monitor: &MonitorInfo,
    ui: &UiState,
) -> PanelLayout {
    if let Some(explorer) = ui.explorer.as_ref() {
        compute_explorer_panel_layout(category, explorer, dock, category_idx, dock_edge, monitor)
    } else {
        compute_panel_layout(
            category,
            dock,
            category_idx,
            dock_edge,
            monitor,
            ui.scroll_offset,
        )
    }
}

/// Computes flyout panel placement opening into available space on `monitor.work_area` (never clipped).
pub fn compute_panel_layout(
    category: &Category,
    dock: &DockLayout,
    category_idx: usize,
    dock_edge: DockEdge,
    monitor: &MonitorInfo,
    scroll_offset: f32,
) -> PanelLayout {
    let scale = monitor.dpi_scale();
    let wa = monitor.work_area;
    let item_count = category.items.len();
    let cols = PANEL_COLS;
    let total_rows = if item_count == 0 {
        1
    } else {
        item_count.div_ceil(cols)
    };

    let grid_w = cols as f32 * PANEL_ITEM_W + (cols - 1) as f32 * PANEL_ITEM_GAP_X;
    let container_w = PANEL_PAD_X * 2.0 + grid_w;

    // Limit visible rows if the monitor work area is unusually short so the panel never clips.
    let wa_logical_h = (wa.height() as f32 / scale).max(200.0);
    let chrome_h = PANEL_SHADOW_TOP
        + PANEL_SHADOW_BOTTOM
        + PANEL_PAD_TOP
        + PANEL_HEADER_H
        + PANEL_HEADER_GAP
        + PANEL_VIEWPORT_PAD_Y * 2.0
        + PANEL_PAD_BOTTOM;
    let max_fit_rows = (((wa_logical_h - chrome_h + PANEL_ITEM_GAP_Y)
        / (PANEL_ITEM_H + PANEL_ITEM_GAP_Y))
        .floor() as usize)
        .clamp(1, PANEL_MAX_VISIBLE_ROWS);
    let visible_rows = total_rows.clamp(1, max_fit_rows);

    let viewport_h = PANEL_VIEWPORT_PAD_Y * 2.0
        + visible_rows as f32 * PANEL_ITEM_H
        + visible_rows.saturating_sub(1) as f32 * PANEL_ITEM_GAP_Y;
    let content_h = PANEL_VIEWPORT_PAD_Y * 2.0
        + total_rows as f32 * PANEL_ITEM_H
        + total_rows.saturating_sub(1) as f32 * PANEL_ITEM_GAP_Y;
    let max_scroll = (content_h - viewport_h).max(0.0);
    let clamped_scroll = scroll_offset.clamp(0.0, max_scroll);

    let container_h =
        PANEL_PAD_TOP + PANEL_HEADER_H + PANEL_HEADER_GAP + viewport_h + PANEL_PAD_BOTTOM;
    let width = container_w + PANEL_SHADOW_X * 2.0;
    let height = container_h + PANEL_SHADOW_TOP + PANEL_SHADOW_BOTTOM;

    let container_rect = Rect::new(PANEL_SHADOW_X, PANEL_SHADOW_TOP, container_w, container_h);
    let header_rect = Rect::new(
        container_rect.x + PANEL_PAD_X,
        container_rect.y + PANEL_PAD_TOP,
        grid_w,
        PANEL_HEADER_H,
    );
    let edit_w = 52.0;
    let edit_h = 24.0;
    let edit_toggle_rect = Rect::new(
        header_rect.right() - edit_w,
        header_rect.y + (header_rect.h - edit_h) * 0.5,
        edit_w,
        edit_h,
    );
    let add_w = 56.0;
    let add_h = 24.0;
    let add_items_button_rect = Some(Rect::new(
        edit_toggle_rect.x - 6.0 - add_w,
        header_rect.y + (header_rect.h - add_h) * 0.5,
        add_w,
        add_h,
    ));
    let viewport_rect = Rect::new(
        container_rect.x + PANEL_PAD_X,
        header_rect.bottom() + PANEL_HEADER_GAP,
        grid_w,
        viewport_h,
    );

    let mut item_rects = Vec::with_capacity(item_count);
    for i in 0..item_count {
        let row = i / cols;
        let col = i % cols;
        let ix = viewport_rect.x + col as f32 * (PANEL_ITEM_W + PANEL_ITEM_GAP_X);
        let iy = viewport_rect.y
            + PANEL_VIEWPORT_PAD_Y
            + row as f32 * (PANEL_ITEM_H + PANEL_ITEM_GAP_Y)
            - clamped_scroll;
        item_rects.push(Rect::new(ix, iy, PANEL_ITEM_W, PANEL_ITEM_H));
    }

    // Position the panel card relative to the active tile and visible dock pill, then clamp strictly.
    let anchor_tile = dock
        .tile_screen_rects
        .get(category_idx)
        .copied()
        .unwrap_or_else(|| dock.container_screen_rect(scale));
    let dock_pill = dock.container_screen_rect(scale);
    let gap_px = PANEL_GAP * scale;

    let (desired_pill_x, desired_pill_y) = match dock_edge {
        DockEdge::Top => (
            anchor_tile.center().x - container_w * 0.5 * scale,
            dock_pill.bottom() + gap_px,
        ),
        DockEdge::Bottom => (
            anchor_tile.center().x - container_w * 0.5 * scale,
            dock_pill.y - gap_px - container_h * scale,
        ),
        DockEdge::Left => (
            dock_pill.right() + gap_px,
            anchor_tile.center().y - container_h * 0.5 * scale,
        ),
        DockEdge::Right => (
            dock_pill.x - gap_px - container_w * scale,
            anchor_tile.center().y - container_h * 0.5 * scale,
        ),
    };

    let desired_win_x = (desired_pill_x - PANEL_SHADOW_X * scale).round() as i32;
    let desired_win_y = (desired_pill_y - PANEL_SHADOW_TOP * scale).round() as i32;
    let win_w = (width * scale).round().max(1.0) as i32;
    let win_h = (height * scale).round().max(1.0) as i32;

    let screen_rect = clamp_window_to_work_area(desired_win_x, desired_win_y, win_w, win_h, wa);

    let panel_pill_screen = Rect::new(
        screen_rect.left as f32 + container_rect.x * scale,
        screen_rect.top as f32 + container_rect.y * scale,
        container_rect.w * scale,
        container_rect.h * scale,
    );
    let hover_bridge_screen = hover_bridge_rect(anchor_tile, panel_pill_screen);

    PanelLayout {
        screen_rect,
        width,
        height,
        container_rect,
        header_rect,
        edit_toggle_rect,
        add_items_button_rect,
        back_button_rect: None,
        open_explorer_button_rect: None,
        breadcrumb_rects: Vec::new(),
        viewport_rect,
        item_rects,
        is_explorer: false,
        cols,
        rows: total_rows,
        max_scroll,
        hover_bridge_screen,
    }
}

/// Computes the spacious expanded in-app File Explorer panel layout (5 columns, ~676 logical px wide,
/// 2-row header with `← Back`, folder title + item count, `Explorer ↗`, and clickable breadcrumbs).
/// Strictly clamped inside `monitor.work_area` so it never clips off-screen.
pub fn compute_explorer_panel_layout(
    category: &Category,
    explorer: &ExplorerState,
    dock: &DockLayout,
    category_idx: usize,
    dock_edge: DockEdge,
    monitor: &MonitorInfo,
) -> PanelLayout {
    let scale = monitor.dpi_scale();
    let wa = monitor.work_area;
    let entry_count = explorer.entries.len();
    let cols = EXPLORER_COLS;
    let total_rows = if entry_count == 0 {
        1
    } else {
        entry_count.div_ceil(cols)
    };

    let wa_logical_w = (wa.width() as f32 / scale).max(320.0);
    let wa_logical_h = (wa.height() as f32 / scale).max(240.0);

    // Target ~676 logical px container width; gracefully narrow cell width on very small/high-DPI screens.
    let ideal_grid_w = cols as f32 * EXPLORER_ITEM_W + (cols - 1) as f32 * EXPLORER_ITEM_GAP_X;
    let max_container_w = (wa_logical_w - PANEL_SHADOW_X * 2.0 - 8.0).max(320.0);
    let container_w = (EXPLORER_PAD_X * 2.0 + ideal_grid_w).min(max_container_w);
    let grid_w = (container_w - EXPLORER_PAD_X * 2.0).max(240.0);
    let item_w = ((grid_w - (cols - 1) as f32 * EXPLORER_ITEM_GAP_X) / cols as f32).max(64.0);

    let dock_pill = dock.container_screen_rect(scale);
    let dock_clearance_h = match dock_edge {
        DockEdge::Top => {
            let below = (wa.bottom as f32 - dock_pill.bottom()) / scale - PANEL_GAP;
            below.max(240.0)
        }
        DockEdge::Bottom => {
            let above = (dock_pill.y - wa.top as f32) / scale - PANEL_GAP;
            above.max(240.0)
        }
        DockEdge::Left | DockEdge::Right => wa_logical_h,
    };

    let chrome_h = PANEL_SHADOW_TOP
        + PANEL_SHADOW_BOTTOM
        + PANEL_PAD_TOP
        + EXPLORER_HEADER_H
        + PANEL_HEADER_GAP
        + PANEL_VIEWPORT_PAD_Y * 2.0
        + PANEL_PAD_BOTTOM;
    let max_fit_rows = (((dock_clearance_h.min(wa_logical_h) - chrome_h + EXPLORER_ITEM_GAP_Y)
        / (EXPLORER_ITEM_H + EXPLORER_ITEM_GAP_Y))
        .floor() as usize)
        .clamp(1, EXPLORER_MAX_VISIBLE_ROWS);
    let min_rows = 2.min(max_fit_rows);
    let visible_rows = total_rows.clamp(min_rows, max_fit_rows);

    let viewport_h = PANEL_VIEWPORT_PAD_Y * 2.0
        + visible_rows as f32 * EXPLORER_ITEM_H
        + visible_rows.saturating_sub(1) as f32 * EXPLORER_ITEM_GAP_Y;
    let content_h = PANEL_VIEWPORT_PAD_Y * 2.0
        + total_rows as f32 * EXPLORER_ITEM_H
        + total_rows.saturating_sub(1) as f32 * EXPLORER_ITEM_GAP_Y;
    let max_scroll = (content_h - viewport_h).max(0.0);
    let clamped_scroll = explorer.scroll_offset.clamp(0.0, max_scroll);

    let container_h =
        PANEL_PAD_TOP + EXPLORER_HEADER_H + PANEL_HEADER_GAP + viewport_h + PANEL_PAD_BOTTOM;
    let width = container_w + PANEL_SHADOW_X * 2.0;
    let height = container_h + PANEL_SHADOW_TOP + PANEL_SHADOW_BOTTOM;

    let container_rect = Rect::new(PANEL_SHADOW_X, PANEL_SHADOW_TOP, container_w, container_h);
    let header_rect = Rect::new(
        container_rect.x + EXPLORER_PAD_X,
        container_rect.y + PANEL_PAD_TOP,
        grid_w,
        EXPLORER_HEADER_H,
    );

    // Header Row 1: `← Back` (left), folder title + count (middle), `Explorer ↗` (right)
    let row1_y = header_rect.y;
    let back_w = 68.0;
    let back_h = 26.0;
    let back_button_rect = Some(Rect::new(header_rect.x, row1_y + 4.0, back_w, back_h));

    let open_exp_w = 94.0;
    let open_exp_h = 26.0;
    let open_explorer_button_rect = Some(Rect::new(
        header_rect.right() - open_exp_w,
        row1_y + 4.0,
        open_exp_w,
        open_exp_h,
    ));

    // Header Row 2: clickable breadcrumb segments (0 = category root, k >= 1 = stack[k - 1])
    let row2_y = header_rect.y + 40.0;
    let row2_h = 24.0;
    let breadcrumb_rects = compute_breadcrumb_rects(
        &category.name,
        &explorer.breadcrumbs(),
        header_rect.x,
        row2_y,
        header_rect.w,
        row2_h,
    );

    let viewport_rect = Rect::new(
        container_rect.x + EXPLORER_PAD_X,
        header_rect.bottom() + PANEL_HEADER_GAP,
        grid_w,
        viewport_h,
    );

    let mut item_rects = Vec::with_capacity(entry_count);
    for i in 0..entry_count {
        let row = i / cols;
        let col = i % cols;
        let ix = viewport_rect.x + col as f32 * (item_w + EXPLORER_ITEM_GAP_X);
        let iy = viewport_rect.y
            + PANEL_VIEWPORT_PAD_Y
            + row as f32 * (EXPLORER_ITEM_H + EXPLORER_ITEM_GAP_Y)
            - clamped_scroll;
        item_rects.push(Rect::new(ix, iy, item_w, EXPLORER_ITEM_H));
    }

    let anchor_tile = dock
        .tile_screen_rects
        .get(category_idx)
        .copied()
        .unwrap_or_else(|| dock.container_screen_rect(scale));
    let gap_px = PANEL_GAP * scale;

    let (desired_pill_x, desired_pill_y) = match dock_edge {
        DockEdge::Top => (
            anchor_tile.center().x - container_w * 0.5 * scale,
            dock_pill.bottom() + gap_px,
        ),
        DockEdge::Bottom => (
            anchor_tile.center().x - container_w * 0.5 * scale,
            dock_pill.y - gap_px - container_h * scale,
        ),
        DockEdge::Left => (
            dock_pill.right() + gap_px,
            anchor_tile.center().y - container_h * 0.5 * scale,
        ),
        DockEdge::Right => (
            dock_pill.x - gap_px - container_w * scale,
            anchor_tile.center().y - container_h * 0.5 * scale,
        ),
    };

    let desired_win_x = (desired_pill_x - PANEL_SHADOW_X * scale).round() as i32;
    let desired_win_y = (desired_pill_y - PANEL_SHADOW_TOP * scale).round() as i32;
    let win_w = (width * scale).round().max(1.0) as i32;
    let win_h = (height * scale).round().max(1.0) as i32;

    let screen_rect = clamp_window_to_work_area(desired_win_x, desired_win_y, win_w, win_h, wa);

    let panel_pill_screen = Rect::new(
        screen_rect.left as f32 + container_rect.x * scale,
        screen_rect.top as f32 + container_rect.y * scale,
        container_rect.w * scale,
        container_rect.h * scale,
    );
    let hover_bridge_screen = hover_bridge_rect(anchor_tile, panel_pill_screen);

    PanelLayout {
        screen_rect,
        width,
        height,
        container_rect,
        header_rect,
        edit_toggle_rect: Rect::default(),
        add_items_button_rect: None,
        back_button_rect,
        open_explorer_button_rect,
        breadcrumb_rects,
        viewport_rect,
        item_rects,
        is_explorer: true,
        cols,
        rows: total_rows,
        max_scroll,
        hover_bridge_screen,
    }
}

fn estimate_breadcrumb_pill_w(label: &str) -> f32 {
    let char_count = label.chars().count().min(22) as f32;
    (char_count * 6.8 + 18.0).clamp(42.0, 162.0)
}

/// Builds clickable breadcrumb pill rects preserving exact indices:
/// `0` = category root, `k >= 1` = `folder_segments[k - 1]`.
/// When deep chains exceed `max_w`, keeps the category root and trailing segments with exact indices.
fn compute_breadcrumb_rects(
    category_name: &str,
    folder_segments: &[String],
    start_x: f32,
    y: f32,
    max_w: f32,
    h: f32,
) -> Vec<(Rect, usize, String)> {
    let mut segments: Vec<(usize, String, f32)> = Vec::with_capacity(1 + folder_segments.len());
    segments.push((
        0,
        category_name.to_string(),
        estimate_breadcrumb_pill_w(category_name),
    ));
    for (i, seg) in folder_segments.iter().enumerate() {
        segments.push((i + 1, seg.clone(), estimate_breadcrumb_pill_w(seg)));
    }

    let sep_w = 14.0;
    let ellipsis_sep_w = 28.0;
    let total_w: f32 = segments.iter().map(|s| s.2).sum::<f32>()
        + segments.len().saturating_sub(1) as f32 * sep_w;

    if total_w <= max_w || segments.len() <= 2 {
        let mut cursor = start_x;
        let mut out = Vec::with_capacity(segments.len());
        let avail_end = start_x + max_w;
        for (i, (idx, label, est_w)) in segments.into_iter().enumerate() {
            let remaining = (avail_end - cursor).max(28.0);
            let w = est_w.min(remaining);
            out.push((Rect::new(cursor, y, w, h), idx, label));
            cursor += w + sep_w;
            if i + 1 < folder_segments.len() + 1 && cursor >= avail_end {
                break;
            }
        }
        return out;
    }

    // Overflow: always keep root (index 0) and as many trailing segments as fit.
    let root = segments[0].clone();
    let mut kept_tail: Vec<(usize, String, f32)> = Vec::new();
    let mut used = root.2 + ellipsis_sep_w;

    for seg in segments[1..].iter().rev() {
        let needed = seg.2 + if kept_tail.is_empty() { 0.0 } else { sep_w };
        if kept_tail.is_empty() || used + needed <= max_w {
            used += needed;
            kept_tail.push(seg.clone());
        } else {
            break;
        }
    }
    kept_tail.reverse();

    let mut out = Vec::with_capacity(1 + kept_tail.len());
    let mut cursor = start_x;
    let root_w = root.2.min((max_w * 0.35).max(48.0));
    out.push((Rect::new(cursor, y, root_w, h), root.0, root.1));
    cursor += root_w + ellipsis_sep_w;

    let avail_end = start_x + max_w;
    for (idx, label, est_w) in kept_tail {
        let remaining = (avail_end - cursor).max(32.0);
        let w = est_w.min(remaining);
        out.push((Rect::new(cursor, y, w, h), idx, label));
        cursor += w + sep_w;
    }

    out
}

/// Computes a forgiving corridor connecting `tile_screen_rect` to `panel_screen_rect` so moving
/// diagonally from the active tile into any part of the open panel stays inside the hover zone,
/// without swallowing adjacent dock tiles on the tile row/column.
pub fn hover_bridge_rect(tile_screen_rect: Rect, panel_screen_rect: Rect) -> Rect {
    let tc = tile_screen_rect.center();
    let pc = panel_screen_rect.center();
    let dx = pc.x - tc.x;
    let dy = pc.y - tc.y;
    let margin = 12.0;
    let overlap = 8.0;

    // Determine primary separation axis between tile and panel.
    let gap_below = panel_screen_rect.y - tile_screen_rect.bottom();
    let gap_above = tile_screen_rect.y - panel_screen_rect.bottom();
    let gap_right = panel_screen_rect.x - tile_screen_rect.right();
    let gap_left = tile_screen_rect.x - panel_screen_rect.right();

    let vertical_sep = gap_below.max(gap_above);
    let horizontal_sep = gap_right.max(gap_left);

    if vertical_sep >= horizontal_sep && vertical_sep > -24.0 {
        let left = tile_screen_rect.x.min(panel_screen_rect.x) - margin;
        let right = tile_screen_rect.right().max(panel_screen_rect.right()) + margin;
        if dy >= 0.0 {
            // Panel below tile
            let top = tile_screen_rect.bottom() - overlap;
            let bottom = (panel_screen_rect.y + overlap * 2.0).max(top + overlap * 2.0);
            Rect::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
        } else {
            // Panel above tile
            let bottom = tile_screen_rect.y + overlap;
            let top = (panel_screen_rect.bottom() - overlap * 2.0).min(bottom - overlap * 2.0);
            Rect::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
        }
    } else if horizontal_sep > -24.0 {
        let top = tile_screen_rect.y.min(panel_screen_rect.y) - margin;
        let bottom = tile_screen_rect.bottom().max(panel_screen_rect.bottom()) + margin;
        if dx >= 0.0 {
            // Panel to the right of tile
            let left = tile_screen_rect.right() - overlap;
            let right = (panel_screen_rect.x + overlap * 2.0).max(left + overlap * 2.0);
            Rect::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
        } else {
            // Panel to the left of tile
            let right = tile_screen_rect.x + overlap;
            let left = (panel_screen_rect.right() - overlap * 2.0).min(right - overlap * 2.0);
            Rect::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
        }
    } else {
        tile_screen_rect.union(panel_screen_rect).inflate(margin)
    }
}

/// Hit-tests a logical point (relative to dock window top-left) against dock tiles and the `+` button.
pub fn hit_test_dock(layout: &DockLayout, logical_pt: Point) -> DockHit {
    for (idx, tile) in layout.tile_rects.iter().enumerate() {
        if tile.contains(logical_pt) {
            return DockHit::Tile(idx);
        }
    }
    if layout.add_category_rect.contains(logical_pt) {
        return DockHit::AddCategory;
    }
    if layout.container_rect.contains(logical_pt) {
        DockHit::Background
    } else {
        DockHit::None
    }
}

/// Hit-tests a logical point (relative to panel window top-left) against panel elements
/// in both category mode and expanded in-app File Explorer mode.
pub fn hit_test_panel(layout: &PanelLayout, logical_pt: Point) -> PanelHit {
    if layout.is_explorer {
        if let Some(back) = layout.back_button_rect {
            if back.contains(logical_pt) {
                return PanelHit::BackButton;
            }
        }
        if let Some(open_exp) = layout.open_explorer_button_rect {
            if open_exp.contains(logical_pt) {
                return PanelHit::OpenInExplorerButton;
            }
        }
        for (rect, idx, _) in &layout.breadcrumb_rects {
            if rect.contains(logical_pt) {
                return PanelHit::Breadcrumb(*idx);
            }
        }
        if layout.header_rect.contains(logical_pt) {
            return PanelHit::Header;
        }
        if let Some(track) = layout.scrollbar_track_rect() {
            if track.inflate(6.0).contains(logical_pt) {
                return PanelHit::ScrollTrack;
            }
        }
        if layout.viewport_rect.contains(logical_pt) {
            for (idx, item) in layout.item_rects.iter().enumerate() {
                if item.contains(logical_pt) {
                    return PanelHit::ExplorerEntry(idx);
                }
            }
        }
        if layout.container_rect.contains(logical_pt) {
            PanelHit::Background
        } else {
            PanelHit::None
        }
    } else {
        if layout.edit_toggle_rect.contains(logical_pt) {
            return PanelHit::EditToggle;
        }
        if let Some(add_btn) = layout.add_items_button_rect {
            if add_btn.contains(logical_pt) {
                return PanelHit::AddItemsButton;
            }
        }
        if layout.header_rect.contains(logical_pt) {
            return PanelHit::Header;
        }
        if let Some(track) = layout.scrollbar_track_rect() {
            if track.inflate(6.0).contains(logical_pt) {
                return PanelHit::ScrollTrack;
            }
        }
        if layout.viewport_rect.contains(logical_pt) {
            for (idx, item) in layout.item_rects.iter().enumerate() {
                if item.contains(logical_pt) {
                    return PanelHit::Item(idx);
                }
            }
        }
        if layout.container_rect.contains(logical_pt) {
            PanelHit::Background
        } else {
            PanelHit::None
        }
    }
}

/// Returns `true` if `screen_pt` (physical screen coords) lies inside the active tile,
/// the open panel, or the forgiving hover bridge connecting them.
pub fn is_cursor_in_hover_zone(
    screen_pt: Point,
    dock: &DockLayout,
    panel: &PanelLayout,
    active_cat: usize,
) -> bool {
    let in_tile = dock
        .tile_screen_rects
        .get(active_cat)
        .is_some_and(|r| r.inflate(6.0).contains(screen_pt));
    let in_panel = panel.screen_rect.to_rect().inflate(4.0).contains(screen_pt);
    let in_bridge = panel.hover_bridge_screen.contains(screen_pt);
    in_tile || in_panel || in_bridge
}

/// Computes next focused item index for 2D arrow-key navigation (`dx`, `dy` in `-1..=1`).
pub fn navigate_grid(
    current: Option<usize>,
    item_count: usize,
    cols: usize,
    dx: i32,
    dy: i32,
) -> Option<usize> {
    if item_count == 0 {
        return None;
    }
    let cols = cols.max(1);

    let Some(curr) = current else {
        return if dx < 0 || dy < 0 {
            Some(item_count - 1)
        } else {
            Some(0)
        };
    };

    let idx = curr.min(item_count - 1);

    // Pure horizontal movement flows naturally across rows and clamps at ends.
    if dx != 0 && dy == 0 {
        let next = (idx as i32 + dx).clamp(0, (item_count - 1) as i32) as usize;
        return Some(next);
    }

    let row = idx / cols;
    let col = idx % cols;
    let total_rows = item_count.div_ceil(cols);

    let new_row = (row as i32 + dy).clamp(0, (total_rows - 1) as i32) as usize;
    let new_col = (col as i32 + dx).clamp(0, (cols - 1) as i32) as usize;
    let candidate = new_row * cols + new_col;
    Some(candidate.min(item_count - 1))
}

/// Convenience alias for `navigate_grid` for 2D keyboard focus navigation.
pub fn move_focus(
    current: Option<usize>,
    item_count: usize,
    cols: usize,
    dx: i32,
    dy: i32,
) -> Option<usize> {
    navigate_grid(current, item_count, cols, dx, dy)
}

/// Cycles focus linearly with wrap-around (for `Tab` / `Shift+Tab`).
pub fn cycle_focus(current: Option<usize>, item_count: usize, forward: bool) -> Option<usize> {
    if item_count == 0 {
        return None;
    }
    match current {
        None => Some(if forward { 0 } else { item_count - 1 }),
        Some(idx) => {
            let idx = idx.min(item_count - 1);
            if forward {
                Some((idx + 1) % item_count)
            } else if idx == 0 {
                Some(item_count - 1)
            } else {
                Some(idx - 1)
            }
        }
    }
}

/// Computes the minimal updated vertical scroll offset so `item_idx` is fully visible
/// inside `layout.viewport_rect`.
pub fn scroll_to_item(layout: &PanelLayout, item_idx: usize, current_scroll: f32) -> f32 {
    if layout.max_scroll <= 0.0 || layout.item_rects.is_empty() {
        return 0.0;
    }
    let idx = item_idx.min(layout.item_rects.len() - 1);
    let cols = layout.cols.max(1);
    let row = idx / cols;

    let item_h = layout.item_height();
    let gap_y = layout.item_gap_y();
    let item_top = PANEL_VIEWPORT_PAD_Y + row as f32 * (item_h + gap_y);
    let item_bottom = item_top + item_h;
    let view_h = layout.viewport_rect.h;
    let pad = PANEL_VIEWPORT_PAD_Y;

    let mut scroll = current_scroll.clamp(0.0, layout.max_scroll);
    if item_top - pad < scroll {
        scroll = (item_top - pad).max(0.0);
    } else if item_bottom + pad > scroll + view_h {
        scroll = (item_bottom + pad - view_h).min(layout.max_scroll);
    }
    scroll.clamp(0.0, layout.max_scroll)
}

/// Finds which dock tile a physical screen point falls over (with a forgiving 6px halo)
/// for external drag-and-drop or internal item-to-category moves.
pub fn dock_drop_tile_at_screen(layout: &DockLayout, screen_pt: Point) -> Option<usize> {
    for (idx, tile) in layout.tile_screen_rects.iter().enumerate() {
        if tile.contains(screen_pt) {
            return Some(idx);
        }
    }
    for (idx, tile) in layout.tile_screen_rects.iter().enumerate() {
        if tile.inflate(6.0).contains(screen_pt) {
            return Some(idx);
        }
    }
    None
}

/// Computes the target item index for drag-to-reorder inside the open panel viewport.
pub fn panel_drop_index(layout: &PanelLayout, logical_pt: Point) -> Option<usize> {
    if layout.item_rects.is_empty() || !layout.viewport_rect.inflate(8.0).contains(logical_pt) {
        return None;
    }
    // Direct hit first.
    for (idx, rect) in layout.item_rects.iter().enumerate() {
        if rect.contains(logical_pt) {
            return Some(idx);
        }
    }
    // Otherwise snap to nearest visible item center.
    let mut best: Option<(usize, f32)> = None;
    for (idx, rect) in layout.item_rects.iter().enumerate() {
        if rect.bottom() < layout.viewport_rect.y || rect.y > layout.viewport_rect.bottom() {
            continue;
        }
        let c = rect.center();
        let dist_sq = (c.x - logical_pt.x).powi(2) + (c.y - logical_pt.y).powi(2);
        if best.is_none_or(|(_, d)| dist_sq < d) {
            best = Some((idx, dist_sq));
        }
    }
    best.map(|(idx, _)| idx)
}

/// Computes the target category index for drag-to-reorder tiles inside the dock.
pub fn dock_reorder_index(layout: &DockLayout, logical_pt: Point, edge: DockEdge) -> Option<usize> {
    if layout.tile_rects.is_empty() || !layout.container_rect.inflate(10.0).contains(logical_pt) {
        return None;
    }
    let horizontal = edge.is_horizontal();
    let mut best: Option<(usize, f32)> = None;
    for (idx, rect) in layout.tile_rects.iter().enumerate() {
        let c = rect.center();
        let dist = if horizontal {
            (c.x - logical_pt.x).abs()
        } else {
            (c.y - logical_pt.y).abs()
        };
        if best.is_none_or(|(_, d)| dist < d) {
            best = Some((idx, dist));
        }
    }
    best.map(|(idx, _)| idx)
}

fn clamp_window_to_work_area(
    desired_x: i32,
    desired_y: i32,
    win_w: i32,
    win_h: i32,
    wa: ScreenRect,
) -> ScreenRect {
    let max_w = wa.width().max(1);
    let max_h = wa.height().max(1);
    let clamped_w = win_w.min(max_w).max(1);
    let clamped_h = win_h.min(max_h).max(1);

    let max_x = (wa.right - clamped_w).max(wa.left);
    let max_y = (wa.bottom - clamped_h).max(wa.top);
    let x = desired_x.clamp(wa.left, max_x);
    let y = desired_y.clamp(wa.top, max_y);

    ScreenRect::new(x, y, x + clamped_w, y + clamped_h)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ExplorerEntry, ItemKind, TileItem};
    use std::path::PathBuf;

    fn sample_config(edge: DockEdge, num_categories: usize, items_per_cat: usize) -> AppConfig {
        let names = ["Games", "Work", "Creative", "Media", "Photos", "Files"];
        let categories = (0..num_categories)
            .map(|c| {
                let name = names.get(c).copied().unwrap_or("Extra").to_string();
                let items = (0..items_per_cat)
                    .map(|i| TileItem {
                        id: format!("cat{c}-item{i}"),
                        label: format!("Item {i}"),
                        path: PathBuf::from(format!("C:\\Fake\\item_{c}_{i}.lnk")),
                        kind: if c == 4 { ItemKind::Image } else { ItemKind::App },
                    })
                    .collect();
                Category {
                    id: format!("cat-{c}"),
                    name,
                    items,
                }
            })
            .collect();

        AppConfig {
            version: 1,
            dock_edge: edge,
            hide_main_icons: true,
            categories,
        }
    }

    fn assert_strictly_inside(inner: ScreenRect, outer: ScreenRect) {
        assert!(
            inner.left >= outer.left
                && inner.top >= outer.top
                && inner.right <= outer.right
                && inner.bottom <= outer.bottom,
            "rect {inner:?} escaped work_area {outer:?}"
        );
    }

    #[test]
    fn dock_top_centered_and_keeps_center_wallpaper_clear() {
        let mon = MonitorInfo::fallback_primary(); // 1920x1032 work_area
        let cfg = sample_config(DockEdge::Top, 6, 4);
        let dock = compute_dock_layout(&cfg, &mon);

        assert_strictly_inside(dock.screen_rect, mon.work_area);
        assert_eq!(dock.tile_rects.len(), 6);
        assert_eq!(dock.preview_rects.len(), 6);

        // Centered horizontally within 1px
        let dock_center_x = (dock.screen_rect.left + dock.screen_rect.right) as f32 * 0.5;
        let mon_center_x = (mon.work_area.left + mon.work_area.right) as f32 * 0.5;
        assert!((dock_center_x - mon_center_x).abs() <= 1.0);

        // Visible container sits 14px from top edge
        let pill = dock.container_screen_rect(mon.dpi_scale());
        assert!((pill.y - 14.0).abs() < 0.01);

        // Monitor center (960, 516) is completely unobstructed!
        let mon_center = Point::new(960.0, 516.0);
        assert!(!dock.screen_rect.to_rect().contains(mon_center));

        // Consistent 84x84 preview squircles
        for p in &dock.preview_rects {
            assert_eq!(p.w, 84.0);
            assert_eq!(p.h, 84.0);
        }
    }

    #[test]
    fn dock_all_four_edges_and_panel_clamping_on_1920x1032() {
        let mon = MonitorInfo::fallback_primary();
        let mon_center = Point::new(960.0, 516.0);

        for edge in [
            DockEdge::Top,
            DockEdge::Bottom,
            DockEdge::Left,
            DockEdge::Right,
        ] {
            let cfg = sample_config(edge, 6, 18); // 18 items -> 5 rows -> scrollable!
            let dock = compute_dock_layout(&cfg, &mon);
            assert_strictly_inside(dock.screen_rect, mon.work_area);
            assert!(
                !dock.screen_rect.to_rect().contains(mon_center),
                "dock on edge {edge:?} overlapped monitor center"
            );

            // Check every category tile produces a strictly clamped panel inside 1920x1032.
            for cat_idx in 0..cfg.categories.len() {
                let panel = compute_panel_layout(
                    &cfg.categories[cat_idx],
                    &dock,
                    cat_idx,
                    edge,
                    &mon,
                    0.0,
                );
                assert_strictly_inside(panel.screen_rect, mon.work_area);
                assert_eq!(panel.cols, 4);
                assert_eq!(panel.rows, 5);
                assert!(panel.max_scroll > 0.0);
                assert!(panel.scrollbar_track_rect().is_some());
                assert!(panel.scrollbar_thumb_rect(0.0).is_some());

                // Panel opens into the expected side of the dock
                let dock_pill = dock.container_screen_rect(mon.dpi_scale());
                let panel_pill = panel.container_screen_rect(mon.dpi_scale());
                match edge {
                    DockEdge::Top => assert!(panel_pill.y >= dock_pill.bottom()),
                    DockEdge::Bottom => assert!(panel_pill.bottom() <= dock_pill.y),
                    DockEdge::Left => assert!(panel_pill.x >= dock_pill.right()),
                    DockEdge::Right => assert!(panel_pill.right() <= dock_pill.x),
                }
            }
        }
    }

    #[test]
    fn dpi_scaling_150_percent_stays_clamped() {
        let mut mon = MonitorInfo::fallback_primary();
        mon.dpi = 144; // 1.5x scaling
        let cfg = sample_config(DockEdge::Top, 6, 20);
        let dock = compute_dock_layout(&cfg, &mon);
        assert_strictly_inside(dock.screen_rect, mon.work_area);

        let panel = compute_panel_layout(&cfg.categories[0], &dock, 0, DockEdge::Top, &mon, 0.0);
        assert_strictly_inside(panel.screen_rect, mon.work_area);
    }

    #[test]
    fn hover_bridge_keeps_diagonal_path_open_without_covering_other_tiles() {
        let mon = MonitorInfo::fallback_primary();
        let cfg = sample_config(DockEdge::Top, 6, 8);
        let dock = compute_dock_layout(&cfg, &mon);
        let panel = compute_panel_layout(&cfg.categories[0], &dock, 0, DockEdge::Top, &mon, 0.0);

        let tile0 = dock.tile_screen_rects[0];
        let panel_pill = panel.container_screen_rect(mon.dpi_scale());

        // Midpoint along diagonal from bottom of tile 0 to top-right quarter of panel
        let start = Point::new(tile0.center().x, tile0.bottom() - 2.0);
        let end = Point::new(panel_pill.x + panel_pill.w * 0.75, panel_pill.y + 4.0);
        let mid = Point::new((start.x + end.x) * 0.5, (start.y + end.y) * 0.5);

        assert!(is_cursor_in_hover_zone(start, &dock, &panel, 0));
        assert!(is_cursor_in_hover_zone(mid, &dock, &panel, 0));
        assert!(is_cursor_in_hover_zone(end, &dock, &panel, 0));

        // Far outside point must NOT be in hover zone
        assert!(!is_cursor_in_hover_zone(
            Point::new(1800.0, 900.0),
            &dock,
            &panel,
            0
        ));

        // Tile 3 center is on the dock row, NOT inside tile0's bridge
        let tile3_center = dock.tile_screen_rects[3].center();
        assert!(!panel.hover_bridge_screen.contains(tile3_center));
    }

    #[test]
    fn hit_testing_dock_and_panel() {
        let mon = MonitorInfo::fallback_primary();
        let cfg = sample_config(DockEdge::Top, 6, 20);
        let dock = compute_dock_layout(&cfg, &mon);

        assert_eq!(
            hit_test_dock(&dock, dock.tile_rects[2].center()),
            DockHit::Tile(2)
        );
        assert_eq!(
            hit_test_dock(&dock, dock.add_category_rect.center()),
            DockHit::AddCategory
        );
        assert_eq!(
            hit_test_dock(&dock, Point::new(dock.container_rect.x + 2.0, dock.container_rect.y + 2.0)),
            DockHit::Background
        );
        assert_eq!(hit_test_dock(&dock, Point::new(0.0, 0.0)), DockHit::None);

        let panel = compute_panel_layout(&cfg.categories[0], &dock, 0, DockEdge::Top, &mon, 0.0);
        assert!(!panel.is_explorer);
        assert_eq!(
            hit_test_panel(&panel, panel.edit_toggle_rect.center()),
            PanelHit::EditToggle
        );
        let add_btn = panel.add_items_button_rect.expect("category panel should have + Add button");
        assert_eq!(
            hit_test_panel(&panel, add_btn.center()),
            PanelHit::AddItemsButton
        );
        assert!(
            add_btn.right() <= panel.edit_toggle_rect.x,
            "+ Add button should sit neatly to the left of Sort"
        );
        assert_eq!(
            hit_test_panel(&panel, Point::new(panel.header_rect.x + 10.0, panel.header_rect.center().y)),
            PanelHit::Header
        );
        assert_eq!(
            hit_test_panel(&panel, panel.item_rects[5].center()),
            PanelHit::Item(5)
        );
        let track = panel.scrollbar_track_rect().unwrap();
        assert_eq!(
            hit_test_panel(&panel, track.center()),
            PanelHit::ScrollTrack
        );
        assert_eq!(hit_test_panel(&panel, Point::new(0.0, 0.0)), PanelHit::None);

        // When scrolled to bottom, item 0 is scrolled above viewport and must NOT be hit
        let scrolled = compute_panel_layout(
            &cfg.categories[0],
            &dock,
            0,
            DockEdge::Top,
            &mon,
            panel.max_scroll,
        );
        assert_ne!(
            hit_test_panel(&scrolled, scrolled.item_rects[0].center()),
            PanelHit::Item(0)
        );
        assert_eq!(
            hit_test_panel(&scrolled, scrolled.item_rects[19].center()),
            PanelHit::Item(19)
        );
    }

    #[test]
    fn keyboard_2d_navigation_and_scroll_to_item() {
        assert_eq!(navigate_grid(None, 0, 4, 1, 0), None);
        assert_eq!(navigate_grid(None, 6, 4, 1, 0), Some(0));
        assert_eq!(navigate_grid(None, 6, 4, -1, 0), Some(5));

        // 6 items in 4 columns:
        // [0, 1, 2, 3]
        // [4, 5]
        assert_eq!(move_focus(Some(0), 6, 4, 1, 0), Some(1));
        assert_eq!(move_focus(Some(3), 6, 4, 1, 0), Some(4));
        assert_eq!(move_focus(Some(0), 6, 4, -1, 0), Some(0));
        assert_eq!(move_focus(Some(0), 6, 4, 0, 1), Some(4));
        assert_eq!(move_focus(Some(2), 6, 4, 0, 1), Some(5)); // clamps to last item on short row
        assert_eq!(move_focus(Some(5), 6, 4, 0, -1), Some(1));
        assert_eq!(move_focus(Some(1), 6, 4, 0, -1), Some(1));

        // Cycle wrap-around
        assert_eq!(cycle_focus(Some(5), 6, true), Some(0));
        assert_eq!(cycle_focus(Some(0), 6, false), Some(5));

        // Scrolling down to last row of a 20-item folder
        let mon = MonitorInfo::fallback_primary();
        let cfg = sample_config(DockEdge::Top, 1, 20);
        let dock = compute_dock_layout(&cfg, &mon);
        let panel = compute_panel_layout(&cfg.categories[0], &dock, 0, DockEdge::Top, &mon, 0.0);
        let new_scroll = scroll_to_item(&panel, 19, 0.0);
        assert!(new_scroll > 0.0);
        assert!((new_scroll - panel.max_scroll).abs() < 1.0);
        let back_top = scroll_to_item(&panel, 0, new_scroll);
        assert_eq!(back_top, 0.0);
    }

    #[test]
    fn drop_target_hit_testing_works() {
        let mon = MonitorInfo::fallback_primary();
        let cfg = sample_config(DockEdge::Top, 6, 8);
        let dock = compute_dock_layout(&cfg, &mon);
        let panel = compute_panel_layout(&cfg.categories[0], &dock, 0, DockEdge::Top, &mon, 0.0);

        assert_eq!(
            dock_drop_tile_at_screen(&dock, dock.tile_screen_rects[4].center()),
            Some(4)
        );
        assert_eq!(
            panel_drop_index(&panel, panel.item_rects[3].center()),
            Some(3)
        );
        assert_eq!(
            dock_reorder_index(&dock, dock.tile_rects[1].center(), DockEdge::Top),
            Some(1)
        );
    }

    #[test]
    fn dock_add_category_button_aligns_at_trailing_end_on_all_edges() {
        let mon = MonitorInfo::fallback_primary();
        for edge in [
            DockEdge::Top,
            DockEdge::Bottom,
            DockEdge::Left,
            DockEdge::Right,
        ] {
            let cfg = sample_config(edge, 4, 2);
            let dock = compute_dock_layout(&cfg, &mon);
            let last_tile = dock.tile_rects.last().unwrap();
            assert_eq!(
                hit_test_dock(&dock, dock.add_category_rect.center()),
                DockHit::AddCategory
            );
            if edge.is_horizontal() {
                assert!(dock.add_category_rect.x > last_tile.right());
                assert!(dock.add_category_rect.right() <= dock.container_rect.right());
            } else {
                assert!(dock.add_category_rect.y > last_tile.bottom());
                assert!(dock.add_category_rect.bottom() <= dock.container_rect.bottom());
            }
        }

        // Empty dock still exposes a clickable `+` button inside container
        let empty_cfg = AppConfig::default();
        let empty_dock = compute_dock_layout(&empty_cfg, &mon);
        assert_eq!(
            hit_test_dock(&empty_dock, empty_dock.add_category_rect.center()),
            DockHit::AddCategory
        );
    }

    #[test]
    fn explorer_panel_layout_hit_testing_breadcrumbs_and_clamping() {
        let mon = MonitorInfo::fallback_primary();
        let cfg = sample_config(DockEdge::Top, 6, 4);
        let dock = compute_dock_layout(&cfg, &mon);

        let entries: Vec<ExplorerEntry> = (0..26)
            .map(|i| ExplorerEntry {
                name: if i < 4 {
                    format!("Folder {i}")
                } else {
                    format!("Asset_{i:02}.png")
                },
                path: PathBuf::from(format!("C:\\Demo\\Projects\\Asset_{i:02}")),
                kind: if i < 4 {
                    ItemKind::Folder
                } else {
                    ItemKind::Image
                },
                is_dir: i < 4,
                size_bytes: if i < 4 { None } else { Some((i as u64 + 1) * 4096) },
            })
            .collect();

        let mut explorer = ExplorerState::new(5, PathBuf::from("C:\\Demo\\Projects"), entries);
        explorer.stack.push(PathBuf::from("C:\\Demo\\Projects\\Design Assets"));

        let ui = UiState {
            explorer: Some(explorer.clone()),
            ..UiState::default()
        };

        let panel = compute_panel_layout_for_state(
            &cfg.categories[5],
            &dock,
            5,
            DockEdge::Top,
            &mon,
            &ui,
        );
        assert_strictly_inside(panel.screen_rect, mon.work_area);
        assert!(panel.is_explorer);
        assert_eq!(panel.cols, EXPLORER_COLS);
        assert_eq!(panel.cols, 5);
        assert_eq!(panel.rows, 6); // 26 entries / 5 cols = 6 rows
        assert!(panel.max_scroll > 0.0);
        assert!(panel.container_rect.w >= 640.0 && panel.container_rect.w <= 700.0);
        assert!(panel.add_items_button_rect.is_none());

        // Hit test header buttons
        let back = panel.back_button_rect.expect("explorer should have Back button");
        let open_exp = panel
            .open_explorer_button_rect
            .expect("explorer should have Explorer button");
        assert_eq!(hit_test_panel(&panel, back.center()), PanelHit::BackButton);
        assert_eq!(
            hit_test_panel(&panel, open_exp.center()),
            PanelHit::OpenInExplorerButton
        );

        // Breadcrumb indexing contract: 0 = category root, 1 = stack[0], 2 = stack[1]
        assert_eq!(panel.breadcrumb_rects.len(), 3);
        assert_eq!(panel.breadcrumb_rects[0].1, 0);
        assert_eq!(panel.breadcrumb_rects[0].2, "Files");
        assert_eq!(panel.breadcrumb_rects[1].1, 1);
        assert_eq!(panel.breadcrumb_rects[1].2, "Projects");
        assert_eq!(panel.breadcrumb_rects[2].1, 2);
        assert_eq!(panel.breadcrumb_rects[2].2, "Design Assets");
        for (rect, idx, _) in &panel.breadcrumb_rects {
            assert_eq!(hit_test_panel(&panel, rect.center()), PanelHit::Breadcrumb(*idx));
        }

        // Hit test explorer entry
        assert_eq!(
            hit_test_panel(&panel, panel.item_rects[7].center()),
            PanelHit::ExplorerEntry(7)
        );

        // 5-column keyboard navigation & scroll_to_item
        assert_eq!(navigate_grid(Some(0), 26, EXPLORER_COLS, 0, 1), Some(5));
        assert_eq!(navigate_grid(Some(24), 26, EXPLORER_COLS, 0, 1), Some(25));
        let scrolled = scroll_to_item(&panel, 25, 0.0);
        assert!((scrolled - panel.max_scroll).abs() < 1.0);

        // Deep breadcrumb trail preserves exact original indices even when ellipsized
        let mut deep_exp = explorer;
        for depth in 0..8 {
            deep_exp.stack.push(PathBuf::from(format!(
                "C:\\Demo\\VeryLongFolderSegmentName_{depth}"
            )));
        }
        let deep_panel = compute_explorer_panel_layout(
            &cfg.categories[5],
            &deep_exp,
            &dock,
            5,
            DockEdge::Top,
            &mon,
        );
        assert_strictly_inside(deep_panel.screen_rect, mon.work_area);
        assert_eq!(deep_panel.breadcrumb_rects.first().unwrap().1, 0);
        assert_eq!(
            deep_panel.breadcrumb_rects.last().unwrap().1,
            deep_exp.stack.len()
        );
        for (rect, idx, _) in &deep_panel.breadcrumb_rects {
            assert_eq!(
                hit_test_panel(&deep_panel, rect.center()),
                PanelHit::Breadcrumb(*idx)
            );
        }

        // Verify clamping at 150% DPI on all 4 dock edges
        let mut hidpi_mon = mon;
        hidpi_mon.dpi = 144;
        for edge in [
            DockEdge::Top,
            DockEdge::Bottom,
            DockEdge::Left,
            DockEdge::Right,
        ] {
            let e_cfg = sample_config(edge, 6, 4);
            let e_dock = compute_dock_layout(&e_cfg, &hidpi_mon);
            let e_panel = compute_explorer_panel_layout(
                &e_cfg.categories[0],
                &deep_exp,
                &e_dock,
                0,
                edge,
                &hidpi_mon,
            );
            assert_strictly_inside(e_panel.screen_rect, hidpi_mon.work_area);
        }
    }
}
