//! Pure geometry layout engine for multi-bar zero-spillover docks, grid snapping,
//! flyout panels (Category, In-App File Explorer, Built-in Media Viewer),
//! hover-enlarge media previews, hover bridge, hit-testing, and 2D keyboard navigation.
//! Zero Win32 dependencies.
//!
//! Owned by Builder 2 (`ui-render-v3`).

use crate::types::{
    BarDragState, Category, DockBarConfig, DockEdge, DockHit, ExplorerState, MediaViewerState,
    MonitorInfo, PanelHit, Point, Rect, ScreenRect, SnapGuide, UiState,
};

// ── Multi-bar grid snapping constants (logical px) ──────────────────────────

/// Logical pixel grid spacing used when positioning unlocked dock bars away from magnetic edges.
pub const BAR_GRID_PX: i32 = 24;
/// Magnetic attraction distance (logical px) to monitor work-area edges and center lines.
pub const BAR_SNAP_THRESHOLD_PX: i32 = 16;
/// Safety margin (logical px) enforced inside `monitor.work_area` to guarantee zero spillover.
pub const BAR_EDGE_MARGIN_PX: i32 = 12;

// ── Dock geometry constants (logical px) ────────────────────────────────────

/// Rounded squircle preview box dimensions (Android folder style).
pub const TILE_PREVIEW_SIZE: f32 = 84.0;
/// Outer tile hit/label cell width.
pub const TILE_WIDTH: f32 = 92.0;
/// Outer tile hit/label cell height (4px top + 84px squircle + 6px gap + 20px label).
pub const TILE_HEIGHT: f32 = 114.0;
/// Trailing `+` New Category button width in horizontal docks.
pub const ADD_CATEGORY_H_WIDTH: f32 = 58.0;
/// Trailing `+` New Category button height in vertical docks.
pub const ADD_CATEGORY_V_HEIGHT: f32 = 54.0;
/// Leading bar menu/drag handle width (locked horizontal bar).
pub const DOCK_HANDLE_LOCKED_W: f32 = 24.0;
/// Leading drag grip + stacked `Lock` pill column width (unlocked horizontal bar).
pub const DOCK_HANDLE_UNLOCKED_W: f32 = 48.0;
/// Leading bar menu/drag handle height in vertical docks.
pub const DOCK_HANDLE_V_HEIGHT: f32 = 26.0;
/// Pagination chevron button size along the scroll axis when categories overflow.
pub const DOCK_SCROLL_BTN_SIZE: f32 = 26.0;
/// Gap between neighboring tiles along the dock axis.
pub const TILE_GAP_H: f32 = 10.0;
pub const TILE_GAP_V: f32 = 8.0;
/// Inner padding inside the frosted glass dock pill.
pub const DOCK_INNER_PAD_X: f32 = 12.0;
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
/// Combined height of explorer header row 1 (`←` `→`, title, `Explorer ↗`) + row 2 (breadcrumbs).
pub const EXPLORER_HEADER_H: f32 = 70.0;

// ── Built-in Media Viewer geometry constants (logical px) ───────────────────

/// Target logical container width of the dark-glass Media Viewer panel.
pub const MEDIA_VIEWER_MAX_W: f32 = 720.0;
/// Target logical container height of the dark-glass Media Viewer panel.
pub const MEDIA_VIEWER_MAX_H: f32 = 540.0;
pub const MEDIA_VIEWER_HEADER_H: f32 = 40.0;
pub const MEDIA_VIEWER_FOOTER_H: f32 = 38.0;
pub const MEDIA_VIEWER_PAD_X: f32 = 16.0;

// ── Hover-Enlarge Media Preview geometry constants (logical px) ─────────────

/// Maximum logical dimension (width or height) of the media viewport inside the hover preview card.
pub const PREVIEW_MAX_MEDIA_PX: f32 = 380.0;
pub const PREVIEW_MIN_CARD_W: f32 = 210.0;
pub const PREVIEW_PAD: f32 = 10.0;
pub const PREVIEW_CAPTION_H: f32 = 32.0;
pub const PREVIEW_SHADOW_X: f32 = 16.0;
pub const PREVIEW_SHADOW_TOP: f32 = 12.0;
pub const PREVIEW_SHADOW_BOTTOM: f32 = 20.0;

fn sanitize_dpi_scale(dpi_scale: f32) -> f32 {
    if dpi_scale.is_finite() {
        dpi_scale.clamp(0.5, 8.0)
    } else {
        1.0
    }
}

fn sanitize_scroll(offset: f32, max_scroll: f32) -> f32 {
    let max_s = if max_scroll.is_finite() {
        max_scroll.max(0.0)
    } else {
        0.0
    };
    if offset.is_finite() {
        offset.clamp(0.0, max_s)
    } else {
        0.0
    }
}

fn rect_is_finite(r: Rect) -> bool {
    r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite()
}

/// Normalizes a bar's flyout edge so vertical bars ALWAYS open panels to the Left/Right
/// and horizontal bars ALWAYS open panels Top/Bottom, even for legacy mismatched configs.
fn effective_flyout_edge(dock: &DockLayout, dock_edge: DockEdge, monitor: &MonitorInfo) -> DockEdge {
    let scale = sanitize_dpi_scale(monitor.dpi_scale());
    let wa = monitor.work_area;
    let dock_pill = dock.container_screen_rect(scale);
    if !dock.is_horizontal {
        if !dock_edge.is_horizontal() {
            dock_edge
        } else {
            let mid_x = wa.left as f32 + wa.width() as f32 * 0.5;
            if dock_pill.center().x <= mid_x {
                DockEdge::Left
            } else {
                DockEdge::Right
            }
        }
    } else if dock_edge.is_horizontal() {
        dock_edge
    } else {
        let mid_y = wa.top as f32 + wa.height() as f32 * 0.5;
        if dock_pill.center().y <= mid_y {
            DockEdge::Top
        } else {
            DockEdge::Bottom
        }
    }
}

/// Canonical physical pixel size to request for 2×2 folder preview icons/thumbnails.
pub fn preview_icon_px(dpi_scale: f32) -> u32 {
    ((32.0 * sanitize_dpi_scale(dpi_scale)).round() as u32).max(16)
}

/// Canonical physical pixel size to request for panel item icons/thumbnails.
pub fn item_icon_px(dpi_scale: f32) -> u32 {
    ((48.0 * sanitize_dpi_scale(dpi_scale)).round() as u32).max(24)
}

/// Snapped monitor assignment, relative logical position, inferred flyout edge, and hint text
/// computed while dragging an unlocked dock bar across connected monitors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapResult {
    pub monitor_name: String,
    pub monitor_idx: usize,
    pub rel_pos: (i32, i32),
    pub inferred_edge: DockEdge,
    pub snapped_x: Option<SnapGuide>,
    pub snapped_y: Option<SnapGuide>,
    pub hint_label: String,
}

/// Computes strict zero-spillover, monitor-aware magnetic + 24px grid snapping for a dragged dock bar.
///
/// Convention:
/// - `desired_screen_xy` is the desired top-left screen coordinate of the dock window (physical px).
/// - `bar_size_logical` is `(dock.width, dock.height)` in logical px.
/// - Returned `rel_pos` is logical `(x, y)` relative to the target monitor's `work_area` top-left,
///   clamped with a `12px` margin inside `work_area` so the bar never spills onto another display.
pub fn snap_bar_position(
    desired_screen_xy: (i32, i32),
    bar_size_logical: (f32, f32),
    monitors: &[MonitorInfo],
) -> SnapResult {
    let raw_bar_w = if bar_size_logical.0.is_finite() {
        bar_size_logical.0.max(1.0)
    } else {
        1.0
    };
    let raw_bar_h = if bar_size_logical.1.is_finite() {
        bar_size_logical.1.max(1.0)
    } else {
        1.0
    };
    let is_vertical = raw_bar_h > raw_bar_w * 1.1;

    let fallback = MonitorInfo::fallback_primary();
    let (monitor_idx, monitor): (usize, &MonitorInfo) = if monitors.is_empty() {
        (0, &fallback)
    } else {
        select_target_monitor(desired_screen_xy, (raw_bar_w, raw_bar_h), monitors)
    };

    let scale = sanitize_dpi_scale(monitor.dpi_scale());
    let wa = monitor.work_area;
    let wa_w = (wa.width() as f32 / scale).max(1.0);
    let wa_h = (wa.height() as f32 / scale).max(1.0);

    let bar_w = raw_bar_w.min(wa_w);
    let bar_h = raw_bar_h.min(wa_h);

    let margin_x = (BAR_EDGE_MARGIN_PX as f32).min(((wa_w - bar_w) * 0.5).max(0.0));
    let margin_y = (BAR_EDGE_MARGIN_PX as f32).min(((wa_h - bar_h) * 0.5).max(0.0));

    let min_x = margin_x.round() as i32;
    let max_x = ((wa_w - bar_w - margin_x).round() as i32).max(min_x);
    let min_y = margin_y.round() as i32;
    let max_y = ((wa_h - bar_h - margin_y).round() as i32).max(min_y);

    let center_x = (((wa_w - bar_w) * 0.5).round() as i32).clamp(min_x, max_x);
    let center_y = (((wa_h - bar_h) * 0.5).round() as i32).clamp(min_y, max_y);

    let raw_x = (desired_screen_xy.0.saturating_sub(wa.left) as f32 / scale).round() as i32;
    let raw_y = (desired_screen_xy.1.saturating_sub(wa.top) as f32 / scale).round() as i32;

    let clamped_x = raw_x.clamp(min_x, max_x);
    let clamped_y = raw_y.clamp(min_y, max_y);

    let (snapped_x_val, snapped_x) = snap_axis(clamped_x, min_x, center_x, max_x);
    let (snapped_y_val, snapped_y) = snap_axis(clamped_y, min_y, center_y, max_y);

    // Infer DockEdge strictly from bar orientation so flyout panels always open beside
    // vertical bars (Left/Right) or above/below horizontal bars (Top/Bottom) with zero
    // overlap and an intact hover bridge.
    let bar_center_x = snapped_x_val as f32 + bar_w * 0.5;
    let bar_center_y = snapped_y_val as f32 + bar_h * 0.5;
    let inferred_edge = if is_vertical {
        if bar_center_x <= wa_w * 0.5 {
            DockEdge::Left
        } else {
            DockEdge::Right
        }
    } else if bar_center_y <= wa_h * 0.5 {
        DockEdge::Top
    } else {
        DockEdge::Bottom
    };

    let hint_label = format_snap_hint(
        monitor.short_name(),
        (snapped_x_val, snapped_y_val),
        snapped_x,
        snapped_y,
    );

    SnapResult {
        monitor_name: monitor.name.clone(),
        monitor_idx,
        rel_pos: (snapped_x_val, snapped_y_val),
        inferred_edge,
        snapped_x,
        snapped_y,
        hint_label,
    }
}

fn select_target_monitor<'a>(
    desired_screen_xy: (i32, i32),
    bar_size_logical: (f32, f32),
    monitors: &'a [MonitorInfo],
) -> (usize, &'a MonitorInfo) {
    let bw = if bar_size_logical.0.is_finite() {
        bar_size_logical.0.max(1.0)
    } else {
        1.0
    };
    let bh = if bar_size_logical.1.is_finite() {
        bar_size_logical.1.max(1.0)
    } else {
        1.0
    };

    // First prefer a monitor whose bounds contain the bar's estimated physical center.
    for (idx, mon) in monitors.iter().enumerate() {
        let scale = sanitize_dpi_scale(mon.dpi_scale());
        let cx = desired_screen_xy
            .0
            .saturating_add((bw * 0.5 * scale).round() as i32);
        let cy = desired_screen_xy
            .1
            .saturating_add((bh * 0.5 * scale).round() as i32);
        if mon.bounds.contains(cx, cy) {
            return (idx, mon);
        }
    }
    // Second check if desired top-left itself falls inside any monitor bounds.
    for (idx, mon) in monitors.iter().enumerate() {
        if mon.bounds.contains(desired_screen_xy.0, desired_screen_xy.1) {
            return (idx, mon);
        }
    }
    // Fallback: monitor with minimum squared distance from bar center to its work_area.
    let mut best_idx = 0usize;
    let mut best_dist = f64::INFINITY;
    for (idx, mon) in monitors.iter().enumerate() {
        let scale = sanitize_dpi_scale(mon.dpi_scale());
        let cx = desired_screen_xy.0 as f64 + (bw * 0.5 * scale) as f64;
        let cy = desired_screen_xy.1 as f64 + (bh * 0.5 * scale) as f64;
        let min_x = mon.work_area.left as f64;
        let max_x = (mon.work_area.right as f64).max(min_x);
        let min_y = mon.work_area.top as f64;
        let max_y = (mon.work_area.bottom as f64).max(min_y);
        let near_x = cx.clamp(min_x, max_x);
        let near_y = cy.clamp(min_y, max_y);
        let dx = cx - near_x;
        let dy = cy - near_y;
        let dist = dx * dx + dy * dy;
        if dist < best_dist {
            best_dist = dist;
            best_idx = idx;
        }
    }
    (best_idx, &monitors[best_idx])
}

fn snap_axis(clamped: i32, min_v: i32, center_v: i32, max_v: i32) -> (i32, Option<SnapGuide>) {
    let max_v = max_v.max(min_v);
    let clamped = clamped.clamp(min_v, max_v);
    let candidates = [
        (min_v, SnapGuide::EdgeStart),
        (center_v.clamp(min_v, max_v), SnapGuide::Center),
        (max_v, SnapGuide::EdgeEnd),
    ];

    let mut best_magnetic: Option<(i32, i32, SnapGuide)> = None;
    for (target, guide) in candidates {
        let d = clamped.saturating_sub(target).saturating_abs();
        if d <= BAR_SNAP_THRESHOLD_PX
            && best_magnetic.is_none_or(|(best_d, _, _)| d < best_d)
        {
            best_magnetic = Some((d, target, guide));
        }
    }

    if let Some((_, target, guide)) = best_magnetic {
        return (target.clamp(min_v, max_v), Some(guide));
    }

    let grid = BAR_GRID_PX.max(1);
    let snapped = ((clamped as f32 / grid as f32).round() as i32)
        .saturating_mul(grid)
        .clamp(min_v, max_v);
    (snapped, Some(SnapGuide::Grid))
}

fn format_snap_hint(
    display_short: &str,
    rel_pos: (i32, i32),
    snapped_x: Option<SnapGuide>,
    snapped_y: Option<SnapGuide>,
) -> String {
    let label = match (snapped_y, snapped_x) {
        (Some(SnapGuide::EdgeStart), Some(SnapGuide::Center)) => "Top Center".to_string(),
        (Some(SnapGuide::EdgeStart), Some(SnapGuide::EdgeStart)) => "Top Left".to_string(),
        (Some(SnapGuide::EdgeStart), Some(SnapGuide::EdgeEnd)) => "Top Right".to_string(),
        (Some(SnapGuide::EdgeEnd), Some(SnapGuide::Center)) => "Bottom Center".to_string(),
        (Some(SnapGuide::EdgeEnd), Some(SnapGuide::EdgeStart)) => "Bottom Left".to_string(),
        (Some(SnapGuide::EdgeEnd), Some(SnapGuide::EdgeEnd)) => "Bottom Right".to_string(),
        (Some(SnapGuide::Center), Some(SnapGuide::EdgeStart)) => "Left Center".to_string(),
        (Some(SnapGuide::Center), Some(SnapGuide::EdgeEnd)) => "Right Center".to_string(),
        (Some(SnapGuide::Center), Some(SnapGuide::Center)) => "Center".to_string(),
        (Some(SnapGuide::EdgeStart), _) => format!("Top · Grid {}, {}", rel_pos.0, rel_pos.1),
        (Some(SnapGuide::EdgeEnd), _) => format!("Bottom · Grid {}, {}", rel_pos.0, rel_pos.1),
        (_, Some(SnapGuide::EdgeStart)) => format!("Left · Grid {}, {}", rel_pos.0, rel_pos.1),
        (_, Some(SnapGuide::EdgeEnd)) => format!("Right · Grid {}, {}", rel_pos.0, rel_pos.1),
        _ => format!("Grid {}, {}", rel_pos.0, rel_pos.1),
    };
    format!("{display_short} · {label}")
}

/// Computed geometry for a single tile dock bar window.
#[derive(Debug, Clone)]
pub struct DockLayout {
    /// Physical screen coordinates of the dock window (strictly inside `monitor.work_area`).
    pub screen_rect: ScreenRect,
    /// Logical width/height of the dock window.
    pub width: f32,
    pub height: f32,
    /// Logical pill container rect inside the dock window.
    pub container_rect: Rect,
    /// True if this bar is laid out horizontally (`BarOrientation::Horizontal`).
    pub is_horizontal: bool,
    /// Leading handle rect (`⋮` menu trigger when locked; amber `⠿` drag grip when unlocked).
    pub drag_handle_rect: Rect,
    /// Clickable `"Lock"` pill rect shown when the bar is unlocked (`None` when locked).
    pub lock_toggle_rect: Option<Rect>,
    /// Clipping viewport for category tiles inside the dock pill (logical coords).
    pub tile_viewport_rect: Rect,
    /// Physical screen rect of `tile_viewport_rect` (used for cross-window drop hit-testing).
    pub tile_viewport_screen: Rect,
    /// Leading pagination chevron (`‹` horizontal / `˄` vertical) when tiles overflow.
    pub scroll_prev_rect: Option<Rect>,
    /// Trailing pagination chevron (`›` horizontal / `˅` vertical) when tiles overflow.
    pub scroll_next_rect: Option<Rect>,
    /// True when category tiles exceed the monitor's zero-spillover budget and scroll pagination is active.
    pub is_scrollable: bool,
    /// Effective clamped tile scroll offset in logical px along the bar's main axis.
    pub tile_scroll_offset: f32,
    /// Maximum tile scroll offset in logical px (`0.0` when all tiles fit).
    pub max_tile_scroll: f32,
    /// Logical rect for each category tile inside the dock window (offset by `tile_scroll_offset`).
    pub tile_rects: Vec<Rect>,
    /// Physical screen rect for each category tile (for cross-window hover/drag hit-testing).
    pub tile_screen_rects: Vec<Rect>,
    /// Logical squircle preview box inside each tile (`tile_rects[i]` subset).
    pub preview_rects: Vec<Rect>,
    /// Logical rect for the trailing `+` New Category pill button inside the dock window.
    pub add_category_rect: Rect,
    /// Optional floating alignment hint pill rect shown while dragging an unlocked bar.
    pub hint_pill_rect: Option<Rect>,
}

impl DockLayout {
    /// Physical screen rectangle of the visible frosted glass dock pill (excluding outer shadow).
    pub fn container_screen_rect(&self, dpi_scale: f32) -> Rect {
        let scale = sanitize_dpi_scale(dpi_scale);
        Rect::new(
            self.screen_rect.left as f32 + self.container_rect.x * scale,
            self.screen_rect.top as f32 + self.container_rect.y * scale,
            self.container_rect.w * scale,
            self.container_rect.h * scale,
        )
    }

    /// Physical screen rectangle of the `+` New Category button.
    pub fn add_category_screen_rect(&self, dpi_scale: f32) -> Rect {
        let scale = sanitize_dpi_scale(dpi_scale);
        Rect::new(
            self.screen_rect.left as f32 + self.add_category_rect.x * scale,
            self.screen_rect.top as f32 + self.add_category_rect.y * scale,
            self.add_category_rect.w * scale,
            self.add_category_rect.h * scale,
        )
    }
}

/// Computed geometry for the flyout panel window (supports Category, In-App File Explorer,
/// and Built-in Dark-Glass Media Viewer modes).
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
    /// Logical `+ Add` pill rect beside `Sort` in category mode (`None` in explorer/viewer modes).
    pub add_items_button_rect: Option<Rect>,
    /// Logical `←` Back pill rect in explorer mode (`None` in category/viewer modes).
    pub back_button_rect: Option<Rect>,
    /// Logical `→` Forward pill rect right next to `←` in explorer mode (`None` in category/viewer modes).
    pub forward_button_rect: Option<Rect>,
    /// Logical `Explorer ↗` pill rect in explorer mode (`None` in category/viewer modes).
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
    /// True when the panel is displaying the built-in dark-glass Media Viewer.
    pub is_media_viewer: bool,
    /// Media Viewer recessed stage rect (`Some` when `is_media_viewer`).
    pub media_stage_rect: Option<Rect>,
    /// Media Viewer `← Back` button rect (`Some` when `is_media_viewer`).
    pub media_back_rect: Option<Rect>,
    /// Media Viewer `Open ↗` button rect (`Some` when `is_media_viewer`).
    pub media_open_external_rect: Option<Rect>,
    /// Media Viewer floating stage `◀` button rect (when `playlist.len() > 1`).
    pub media_prev_rect: Option<Rect>,
    /// Media Viewer floating stage `▶` button rect (when `playlist.len() > 1`).
    pub media_next_rect: Option<Rect>,
    /// Media Viewer footer bar rect (`Some` when `is_media_viewer`).
    pub media_footer_rect: Option<Rect>,
    /// Media Viewer footer `◀ Prev` button rect (when `playlist.len() > 1`).
    pub media_footer_prev_rect: Option<Rect>,
    /// Media Viewer footer `Play / Pause` button rect (when viewing a video).
    pub media_play_pause_rect: Option<Rect>,
    /// Media Viewer footer `Unmute / Mute` button rect (when viewing a video).
    pub media_toggle_mute_rect: Option<Rect>,
    /// Media Viewer footer `Next ▶` button rect (when `playlist.len() > 1`).
    pub media_footer_next_rect: Option<Rect>,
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
        if self.is_media_viewer || !self.max_scroll.is_finite() || self.max_scroll <= 0.5 {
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
        let vp_h = if self.viewport_rect.h.is_finite() {
            self.viewport_rect.h.max(0.0)
        } else {
            0.0
        };
        let content_h = self.content_height().max(vp_h.max(1.0));
        let ratio = if content_h > 0.0 && content_h.is_finite() {
            (vp_h / content_h).clamp(0.15, 1.0)
        } else {
            1.0
        };
        let thumb_h = (track.h * ratio).max(24.0).min(track.h);
        let progress = if self.max_scroll > 0.0 && self.max_scroll.is_finite() {
            let safe_scroll = sanitize_scroll(scroll_offset, self.max_scroll);
            (safe_scroll / self.max_scroll).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let thumb_y = track.y + (track.h - thumb_h) * progress;
        Some(Rect::new(track.x, thumb_y, track.w, thumb_h))
    }

    /// Physical screen rectangle of the visible glass panel card (excluding outer shadow).
    pub fn container_screen_rect(&self, dpi_scale: f32) -> Rect {
        let scale = sanitize_dpi_scale(dpi_scale);
        Rect::new(
            self.screen_rect.left as f32 + self.container_rect.x * scale,
            self.screen_rect.top as f32 + self.container_rect.y * scale,
            self.container_rect.w * scale,
            self.container_rect.h * scale,
        )
    }

    /// Physical screen rectangle of item `idx` inside the panel window.
    pub fn item_screen_rect(&self, idx: usize, dpi_scale: f32) -> Option<Rect> {
        let r = *self.item_rects.get(idx)?;
        let scale = sanitize_dpi_scale(dpi_scale);
        Some(Rect::new(
            self.screen_rect.left as f32 + r.x * scale,
            self.screen_rect.top as f32 + r.y * scale,
            r.w * scale,
            r.h * scale,
        ))
    }
}

/// Computed geometry for the floating dark-glass hover-enlarge media preview window.
#[derive(Debug, Clone)]
pub struct PreviewLayout {
    pub window_width: u32,
    pub window_height: u32,
    pub screen_rect: ScreenRect,
    pub card_rect: Rect,
    pub media_rect: Rect,
    pub dpi_scale: f32,
}

/// Computes dock bar placement strictly inside `monitor.work_area` with zero monitor spillover,
/// leading bar menu/drag handle, optional unlocked `Lock` toggle, pagination chevrons when
/// categories overflow, and optional live alignment hint pill during drag.
pub fn compute_dock_layout(
    bar: &DockBarConfig,
    monitor: &MonitorInfo,
    tile_scroll_offset: f32,
    drag_state: Option<&BarDragState>,
) -> DockLayout {
    let scale = sanitize_dpi_scale(monitor.dpi_scale());
    let wa = monitor.work_area;
    let wa_w = (wa.width() as f32 / scale).max(240.0);
    let wa_h = (wa.height() as f32 / scale).max(240.0);

    // Strict zero-spillover logical window caps (leaves >= 12px safety margin on each side).
    let max_logical_w = (wa_w - 24.0).max(240.0);
    let max_logical_h = (wa_h - 24.0).max(240.0);
    let max_container_w = (max_logical_w - DOCK_SHADOW_X * 2.0).max(200.0);
    let max_container_h = (max_logical_h - DOCK_SHADOW_TOP - DOCK_SHADOW_BOTTOM).max(120.0);

    let count = bar.categories.len();
    let horizontal = bar.orientation.is_horizontal();
    let unlocked = !bar.locked;

    let (
        container_w,
        container_h,
        drag_handle_rect,
        lock_toggle_rect,
        tile_viewport_rect,
        scroll_prev_rect,
        scroll_next_rect,
        is_scrollable,
        clamped_scroll,
        max_tile_scroll,
        tile_rects,
        preview_rects,
        add_category_rect,
    ) = if horizontal {
        let gap = TILE_GAP_H;
        let pad_x = DOCK_INNER_PAD_X;
        let pad_y = DOCK_INNER_PAD_Y;

        if count == 0 {
            let ch = 68.0f32.min(max_container_h);
            let leading_w = if unlocked { 26.0 + 6.0 + 46.0 } else { DOCK_HANDLE_LOCKED_W };
            let cw = (if unlocked { 316.0f32 } else { 268.0f32 }).min(max_container_w);
            let cx = DOCK_SHADOW_X;
            let cy = DOCK_SHADOW_TOP;

            let drag_handle = Rect::new(
                cx + pad_x,
                cy + (ch - 40.0) * 0.5,
                if unlocked { 26.0 } else { DOCK_HANDLE_LOCKED_W },
                40.0,
            );
            let lock_toggle = if unlocked {
                Some(Rect::new(
                    drag_handle.right() + 6.0,
                    cy + (ch - 26.0) * 0.5,
                    46.0,
                    26.0,
                ))
            } else {
                None
            };
            let add_w = 46.0;
            let add_h = 44.0f32.min(ch - 12.0);
            let add_rect = Rect::new(
                cx + cw - pad_x - add_w,
                cy + (ch - add_h) * 0.5,
                add_w,
                add_h,
            );
            let vp_x = cx + pad_x + leading_w + 8.0;
            let vp_w = (add_rect.x - 8.0 - vp_x).max(0.0);
            let vp = Rect::new(vp_x, cy + 6.0, vp_w, (ch - 12.0).max(1.0));

            (
                cw,
                ch,
                drag_handle,
                lock_toggle,
                vp,
                None,
                None,
                false,
                0.0,
                0.0,
                Vec::new(),
                Vec::new(),
                add_rect,
            )
        } else {
            let ch = (pad_y * 2.0 + TILE_HEIGHT).min(max_container_h);
            let leading_w = if unlocked {
                DOCK_HANDLE_UNLOCKED_W
            } else {
                DOCK_HANDLE_LOCKED_W
            };
            let leading_gap = 8.0;
            let trailing_gap = 8.0;
            let add_w = ADD_CATEGORY_H_WIDTH;

            let tiles_content_w =
                count as f32 * TILE_WIDTH + count.saturating_sub(1) as f32 * gap;
            let fixed_chrome_w = pad_x * 2.0 + leading_w + leading_gap + trailing_gap + add_w;
            let needed_cw = fixed_chrome_w + tiles_content_w;

            let (cw, scrollable, scroll_btn_reserve) = if needed_cw <= max_container_w {
                (needed_cw, false, 0.0)
            } else {
                (max_container_w, true, (DOCK_SCROLL_BTN_SIZE + 6.0) * 2.0)
            };

            let cx = DOCK_SHADOW_X;
            let cy = DOCK_SHADOW_TOP;

            let (drag_handle, lock_toggle) = if unlocked {
                let grip = Rect::new(
                    cx + pad_x,
                    cy + pad_y + 4.0,
                    DOCK_HANDLE_UNLOCKED_W,
                    58.0,
                );
                let lock_pill = Rect::new(
                    cx + pad_x,
                    grip.bottom() + 8.0,
                    DOCK_HANDLE_UNLOCKED_W,
                    24.0,
                );
                (grip, Some(lock_pill))
            } else {
                let grip = Rect::new(
                    cx + pad_x,
                    cy + pad_y + 4.0,
                    DOCK_HANDLE_LOCKED_W,
                    TILE_PREVIEW_SIZE,
                );
                (grip, None)
            };

            let after_leading_x = cx + pad_x + leading_w + leading_gap;
            let (scroll_prev, vp_x, vp_w, scroll_next) = if scrollable {
                let prev_r = Rect::new(
                    after_leading_x,
                    cy + pad_y + 4.0,
                    DOCK_SCROLL_BTN_SIZE,
                    TILE_PREVIEW_SIZE,
                );
                let vx = prev_r.right() + 6.0;
                let vw = (cw - fixed_chrome_w - scroll_btn_reserve).max(TILE_WIDTH.min(cw * 0.45));
                let next_r = Rect::new(
                    vx + vw + 6.0,
                    cy + pad_y + 4.0,
                    DOCK_SCROLL_BTN_SIZE,
                    TILE_PREVIEW_SIZE,
                );
                (Some(prev_r), vx, vw, Some(next_r))
            } else {
                (None, after_leading_x, tiles_content_w, None)
            };

            let max_scroll = if scrollable {
                (tiles_content_w - vp_w).max(0.0)
            } else {
                0.0
            };
            let eff_scroll = if tile_scroll_offset.is_finite() {
                tile_scroll_offset.clamp(0.0, max_scroll)
            } else {
                0.0
            };

            // Slightly taller vertically so hovered tile lift & active indicator bar are never clipped.
            let vp = Rect::new(vp_x, cy + pad_y - 4.0, vp_w, TILE_HEIGHT + 8.0);

            let mut t_rects = Vec::with_capacity(count);
            let mut p_rects = Vec::with_capacity(count);
            for i in 0..count {
                let tx = vp_x + i as f32 * (TILE_WIDTH + gap) - eff_scroll;
                let ty = cy + pad_y;
                t_rects.push(Rect::new(tx, ty, TILE_WIDTH, TILE_HEIGHT));
                p_rects.push(Rect::new(
                    tx + (TILE_WIDTH - TILE_PREVIEW_SIZE) * 0.5,
                    ty + 4.0,
                    TILE_PREVIEW_SIZE,
                    TILE_PREVIEW_SIZE,
                ));
            }

            let add_x = match scroll_next {
                Some(nr) => nr.right() + trailing_gap,
                None => vp_x + vp_w + trailing_gap,
            };
            let add_rect = Rect::new(add_x, cy + pad_y, add_w, TILE_HEIGHT);

            (
                cw,
                ch,
                drag_handle,
                lock_toggle,
                vp,
                scroll_prev,
                scroll_next,
                scrollable,
                eff_scroll,
                max_scroll,
                t_rects,
                p_rects,
                add_rect,
            )
        }
    } else {
        // Vertical bar orientation
        let gap = TILE_GAP_V;
        let pad_x = DOCK_INNER_PAD_X;
        let pad_y = 10.0;
        let cw = (pad_x * 2.0 + TILE_WIDTH).min(max_container_w);
        let cx = DOCK_SHADOW_X;
        let cy = DOCK_SHADOW_TOP;

        let (drag_handle, lock_toggle, leading_h) = if unlocked {
            let grip = Rect::new(cx + pad_x, cy + pad_y, 40.0, DOCK_HANDLE_V_HEIGHT);
            let lock_pill = Rect::new(
                grip.right() + 6.0,
                cy + pad_y,
                (TILE_WIDTH - 46.0).max(40.0),
                DOCK_HANDLE_V_HEIGHT,
            );
            (grip, Some(lock_pill), DOCK_HANDLE_V_HEIGHT + 8.0)
        } else {
            let grip = Rect::new(cx + pad_x, cy + pad_y, TILE_WIDTH, 22.0);
            (grip, None, 22.0 + 8.0)
        };

        if count == 0 {
            let add_h = 44.0;
            let ch = (pad_y + leading_h + 26.0 + add_h + pad_y).min(max_container_h);
            let add_rect = Rect::new(cx + pad_x, cy + ch - pad_y - add_h, TILE_WIDTH, add_h);
            let vp = Rect::new(
                cx + pad_x,
                cy + pad_y + leading_h,
                TILE_WIDTH,
                (add_rect.y - (cy + pad_y + leading_h)).max(1.0),
            );
            (
                cw,
                ch,
                drag_handle,
                lock_toggle,
                vp,
                None,
                None,
                false,
                0.0,
                0.0,
                Vec::new(),
                Vec::new(),
                add_rect,
            )
        } else {
            let add_h = ADD_CATEGORY_V_HEIGHT;
            let trailing_gap = 8.0;
            let tiles_content_h =
                count as f32 * TILE_HEIGHT + count.saturating_sub(1) as f32 * gap;
            let fixed_chrome_h = pad_y + leading_h + trailing_gap + add_h + pad_y;
            let needed_ch = fixed_chrome_h + tiles_content_h;

            let (ch, scrollable, scroll_btn_reserve) = if needed_ch <= max_container_h {
                (needed_ch, false, 0.0)
            } else {
                (max_container_h, true, (DOCK_SCROLL_BTN_SIZE + 6.0) * 2.0)
            };

            let after_leading_y = cy + pad_y + leading_h;
            let (scroll_prev, vp_y, vp_h, scroll_next) = if scrollable {
                let prev_r = Rect::new(cx + pad_x, after_leading_y, TILE_WIDTH, DOCK_SCROLL_BTN_SIZE);
                let vy = prev_r.bottom() + 6.0;
                let vh =
                    (ch - fixed_chrome_h - scroll_btn_reserve).max(TILE_HEIGHT.min(ch * 0.45));
                let next_r = Rect::new(cx + pad_x, vy + vh + 6.0, TILE_WIDTH, DOCK_SCROLL_BTN_SIZE);
                (Some(prev_r), vy, vh, Some(next_r))
            } else {
                (None, after_leading_y, tiles_content_h, None)
            };

            let max_scroll = if scrollable {
                (tiles_content_h - vp_h).max(0.0)
            } else {
                0.0
            };
            let eff_scroll = if tile_scroll_offset.is_finite() {
                tile_scroll_offset.clamp(0.0, max_scroll)
            } else {
                0.0
            };

            let vp = Rect::new(cx + pad_x - 4.0, vp_y, TILE_WIDTH + 8.0, vp_h);

            let mut t_rects = Vec::with_capacity(count);
            let mut p_rects = Vec::with_capacity(count);
            for i in 0..count {
                let tx = cx + pad_x;
                let ty = vp_y + i as f32 * (TILE_HEIGHT + gap) - eff_scroll;
                t_rects.push(Rect::new(tx, ty, TILE_WIDTH, TILE_HEIGHT));
                p_rects.push(Rect::new(
                    tx + (TILE_WIDTH - TILE_PREVIEW_SIZE) * 0.5,
                    ty + 4.0,
                    TILE_PREVIEW_SIZE,
                    TILE_PREVIEW_SIZE,
                ));
            }

            let add_y = match scroll_next {
                Some(nr) => nr.bottom() + trailing_gap,
                None => vp_y + vp_h + trailing_gap,
            };
            let add_rect = Rect::new(cx + pad_x, add_y, TILE_WIDTH, add_h);

            (
                cw,
                ch,
                drag_handle,
                lock_toggle,
                vp,
                scroll_prev,
                scroll_next,
                scrollable,
                eff_scroll,
                max_scroll,
                t_rects,
                p_rects,
                add_rect,
            )
        }
    };

    let width = container_w + DOCK_SHADOW_X * 2.0;
    let height = container_h + DOCK_SHADOW_TOP + DOCK_SHADOW_BOTTOM;
    let container_rect = Rect::new(DOCK_SHADOW_X, DOCK_SHADOW_TOP, container_w, container_h);

    let win_w = (width * scale).round().max(1.0) as i32;
    let win_h = (height * scale).round().max(1.0) as i32;

    let (desired_x, desired_y) = if let Some(drag) = drag_state {
        (
            wa.left
                .saturating_add((drag.snapped_rel_pos.0 as f32 * scale).round() as i32),
            wa.top
                .saturating_add((drag.snapped_rel_pos.1 as f32 * scale).round() as i32),
        )
    } else if let Some((rx, ry)) = bar.position {
        (
            wa.left.saturating_add((rx as f32 * scale).round() as i32),
            wa.top.saturating_add((ry as f32 * scale).round() as i32),
        )
    } else {
        match bar.dock_edge {
            DockEdge::Top => (wa.left.saturating_add(wa.width().saturating_sub(win_w) / 2), wa.top),
            DockEdge::Bottom => (
                wa.left.saturating_add(wa.width().saturating_sub(win_w) / 2),
                wa.bottom.saturating_sub(win_h),
            ),
            DockEdge::Left => (wa.left, wa.top.saturating_add(wa.height().saturating_sub(win_h) / 2)),
            DockEdge::Right => (
                wa.right.saturating_sub(win_w),
                wa.top.saturating_add(wa.height().saturating_sub(win_h) / 2),
            ),
        }
    };

    let screen_rect = clamp_window_to_work_area(desired_x, desired_y, win_w, win_h, wa);

    let tile_viewport_screen = Rect::new(
        screen_rect.left as f32 + tile_viewport_rect.x * scale,
        screen_rect.top as f32 + tile_viewport_rect.y * scale,
        tile_viewport_rect.w * scale,
        tile_viewport_rect.h * scale,
    );

    let tile_screen_rects = tile_rects
        .iter()
        .map(|tile| {
            Rect::new(
                screen_rect.left as f32 + tile.x * scale,
                screen_rect.top as f32 + tile.y * scale,
                tile.w * scale,
                tile.h * scale,
            )
        })
        .collect();

    // Live alignment hint pill straddles the bottom edge of container_rect cleanly inside DOCK_SHADOW_BOTTOM
    let hint_pill_rect = drag_state.map(|_| {
        let pill_w = (container_w - 24.0).clamp(112.0, 236.0);
        let pill_h = 22.0;
        Rect::new(
            container_rect.center().x - pill_w * 0.5,
            (container_rect.bottom() - 10.0).min(height - pill_h - 2.0),
            pill_w,
            pill_h,
        )
    });

    DockLayout {
        screen_rect,
        width,
        height,
        container_rect,
        is_horizontal: horizontal,
        drag_handle_rect,
        lock_toggle_rect,
        tile_viewport_rect,
        tile_viewport_screen,
        scroll_prev_rect,
        scroll_next_rect,
        is_scrollable,
        tile_scroll_offset: clamped_scroll,
        max_tile_scroll,
        tile_rects,
        tile_screen_rects,
        preview_rects,
        add_category_rect,
        hint_pill_rect,
    }
}

/// Computes flyout panel layout for the active `UiState` — automatically switching between:
/// 1. Built-in Dark-Glass Media Viewer when `ui.media_viewer` is `Some`,
/// 2. Expanded 5-column In-App File Explorer when `ui.explorer` is `Some`,
/// 3. Standard 4-column Category panel otherwise.
pub fn compute_panel_layout_for_state(
    category: &Category,
    dock: &DockLayout,
    category_idx: usize,
    dock_edge: DockEdge,
    monitor: &MonitorInfo,
    ui: &UiState,
) -> PanelLayout {
    if let Some(viewer) = ui.media_viewer.as_ref() {
        compute_media_viewer_layout(viewer, dock, category_idx, dock_edge, monitor)
    } else if let Some(explorer) = ui.explorer.as_ref() {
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
    let scale = sanitize_dpi_scale(monitor.dpi_scale());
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
        .floor()
        .max(1.0) as usize)
        .clamp(1, PANEL_MAX_VISIBLE_ROWS);
    let visible_rows = total_rows.clamp(1, max_fit_rows);

    let viewport_h = PANEL_VIEWPORT_PAD_Y * 2.0
        + visible_rows as f32 * PANEL_ITEM_H
        + visible_rows.saturating_sub(1) as f32 * PANEL_ITEM_GAP_Y;
    let content_h = PANEL_VIEWPORT_PAD_Y * 2.0
        + total_rows as f32 * PANEL_ITEM_H
        + total_rows.saturating_sub(1) as f32 * PANEL_ITEM_GAP_Y;
    let max_scroll = (content_h - viewport_h).max(0.0);
    let clamped_scroll = sanitize_scroll(scroll_offset, max_scroll);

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

    let (screen_rect, hover_bridge_screen) = position_panel_window(
        dock,
        category_idx,
        dock_edge,
        container_rect,
        width,
        height,
        monitor,
    );

    PanelLayout {
        screen_rect,
        width,
        height,
        container_rect,
        header_rect,
        edit_toggle_rect,
        add_items_button_rect,
        back_button_rect: None,
        forward_button_rect: None,
        open_explorer_button_rect: None,
        breadcrumb_rects: Vec::new(),
        viewport_rect,
        item_rects,
        is_explorer: false,
        is_media_viewer: false,
        media_stage_rect: None,
        media_back_rect: None,
        media_open_external_rect: None,
        media_prev_rect: None,
        media_next_rect: None,
        media_footer_rect: None,
        media_footer_prev_rect: None,
        media_play_pause_rect: None,
        media_toggle_mute_rect: None,
        media_footer_next_rect: None,
        cols,
        rows: total_rows,
        max_scroll,
        hover_bridge_screen,
    }
}

/// Computes the spacious expanded in-app File Explorer panel layout (5 columns, ~676 logical px wide,
/// 2-row header with `←` `→` Back/Forward nav buttons, folder title + item count, `Explorer ↗`,
/// and clickable breadcrumbs). Strictly clamped inside `monitor.work_area`.
pub fn compute_explorer_panel_layout(
    category: &Category,
    explorer: &ExplorerState,
    dock: &DockLayout,
    category_idx: usize,
    dock_edge: DockEdge,
    monitor: &MonitorInfo,
) -> PanelLayout {
    let scale = sanitize_dpi_scale(monitor.dpi_scale());
    let wa = monitor.work_area;
    let effective_edge = effective_flyout_edge(dock, dock_edge, monitor);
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
    let dock_clearance_h = match effective_edge {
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
        .floor()
        .max(1.0) as usize)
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
    let clamped_scroll = sanitize_scroll(explorer.scroll_offset, max_scroll);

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

    // Header Row 1: `←` `→` (left), folder title + count (middle), `Explorer ↗` (right)
    let row1_y = header_rect.y;
    let nav_w = 34.0;
    let nav_h = 26.0;
    let back_rect = Rect::new(header_rect.x, row1_y + 4.0, nav_w, nav_h);
    let forward_rect = Rect::new(back_rect.right() + 5.0, row1_y + 4.0, nav_w, nav_h);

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

    let (screen_rect, hover_bridge_screen) = position_panel_window(
        dock,
        category_idx,
        dock_edge,
        container_rect,
        width,
        height,
        monitor,
    );

    PanelLayout {
        screen_rect,
        width,
        height,
        container_rect,
        header_rect,
        edit_toggle_rect: Rect::default(),
        add_items_button_rect: None,
        back_button_rect: Some(back_rect),
        forward_button_rect: Some(forward_rect),
        open_explorer_button_rect,
        breadcrumb_rects,
        viewport_rect,
        item_rects,
        is_explorer: true,
        is_media_viewer: false,
        media_stage_rect: None,
        media_back_rect: None,
        media_open_external_rect: None,
        media_prev_rect: None,
        media_next_rect: None,
        media_footer_rect: None,
        media_footer_prev_rect: None,
        media_play_pause_rect: None,
        media_toggle_mute_rect: None,
        media_footer_next_rect: None,
        cols,
        rows: total_rows,
        max_scroll,
        hover_bridge_screen,
    }
}

/// Computes the spacious dark-glass Built-in Media Viewer panel (~`720×540` logical px,
/// clamped strictly inside `monitor.work_area`) with header (`← Back`, title/dims, `Open ↗`),
/// recessed stage + floating `◀`/`▶` buttons, and playback/navigation footer bar.
pub fn compute_media_viewer_layout(
    viewer: &MediaViewerState,
    dock: &DockLayout,
    category_idx: usize,
    dock_edge: DockEdge,
    monitor: &MonitorInfo,
) -> PanelLayout {
    let scale = sanitize_dpi_scale(monitor.dpi_scale());
    let wa = monitor.work_area;
    let effective_edge = effective_flyout_edge(dock, dock_edge, monitor);
    let wa_logical_w = (wa.width() as f32 / scale).max(320.0);
    let wa_logical_h = (wa.height() as f32 / scale).max(260.0);

    let max_container_w = (wa_logical_w - PANEL_SHADOW_X * 2.0 - 16.0).max(320.0);
    let max_container_h = (wa_logical_h - PANEL_SHADOW_TOP - PANEL_SHADOW_BOTTOM - 16.0).max(240.0);

    let dock_pill = dock.container_screen_rect(scale);
    let preferred_h = match effective_edge {
        DockEdge::Top => {
            let below = (wa.bottom as f32 - dock_pill.bottom()) / scale
                - PANEL_GAP
                - PANEL_SHADOW_TOP
                - PANEL_SHADOW_BOTTOM
                - 8.0;
            if below >= 360.0 {
                below
            } else {
                max_container_h
            }
        }
        DockEdge::Bottom => {
            let above = (dock_pill.y - wa.top as f32) / scale
                - PANEL_GAP
                - PANEL_SHADOW_TOP
                - PANEL_SHADOW_BOTTOM
                - 8.0;
            if above >= 360.0 {
                above
            } else {
                max_container_h
            }
        }
        DockEdge::Left | DockEdge::Right => max_container_h,
    };

    let container_w = MEDIA_VIEWER_MAX_W.min(max_container_w);
    let container_h = MEDIA_VIEWER_MAX_H.min(max_container_h).min(preferred_h.max(240.0));
    let width = container_w + PANEL_SHADOW_X * 2.0;
    let height = container_h + PANEL_SHADOW_TOP + PANEL_SHADOW_BOTTOM;

    let container_rect = Rect::new(PANEL_SHADOW_X, PANEL_SHADOW_TOP, container_w, container_h);
    let inner_x = container_rect.x + MEDIA_VIEWER_PAD_X;
    let inner_w = (container_w - MEDIA_VIEWER_PAD_X * 2.0).max(240.0);

    let header_rect = Rect::new(
        inner_x,
        container_rect.y + PANEL_PAD_TOP,
        inner_w,
        MEDIA_VIEWER_HEADER_H,
    );

    let back_w = 72.0;
    let btn_h = 28.0;
    let btn_y = header_rect.y + (header_rect.h - btn_h) * 0.5;
    let media_back_rect = Rect::new(header_rect.x, btn_y, back_w, btn_h);

    let open_w = 84.0;
    let media_open_external_rect = Rect::new(header_rect.right() - open_w, btn_y, open_w, btn_h);

    let footer_rect = Rect::new(
        inner_x,
        container_rect.bottom() - 12.0 - MEDIA_VIEWER_FOOTER_H,
        inner_w,
        MEDIA_VIEWER_FOOTER_H,
    );

    let stage_y = header_rect.bottom() + 10.0;
    let stage_h = (footer_rect.y - 10.0 - stage_y).max(120.0);
    let stage_rect = Rect::new(inner_x, stage_y, inner_w, stage_h);

    let has_playlist = viewer.playlist.len() > 1;
    let is_video = viewer.current().is_some_and(|m| m.kind.is_video());

    let (media_prev_rect, media_next_rect) = if has_playlist {
        let sz = 38.0;
        let cy = stage_rect.center().y - sz * 0.5;
        (
            Some(Rect::new(stage_rect.x + 12.0, cy, sz, sz)),
            Some(Rect::new(stage_rect.right() - 12.0 - sz, cy, sz, sz)),
        )
    } else {
        (None, None)
    };

    // Centered footer control pills
    let fbtn_h = 30.0;
    let fbtn_y = footer_rect.y + (footer_rect.h - fbtn_h) * 0.5;
    let gap = 8.0;

    let mut media_footer_prev_rect = None;
    let mut media_play_pause_rect = None;
    let mut media_toggle_mute_rect = None;
    let mut media_footer_next_rect = None;

    let mut slots: Vec<(&str, f32)> = Vec::new();
    if has_playlist {
        slots.push(("prev", 76.0));
    }
    if is_video {
        slots.push(("play", 86.0));
        slots.push(("mute", 96.0));
    }
    if has_playlist {
        slots.push(("next", 76.0));
    }

    if !slots.is_empty() {
        let total_w: f32 =
            slots.iter().map(|(_, w)| *w).sum::<f32>() + (slots.len() - 1) as f32 * gap;
        let mut cx = footer_rect.center().x - total_w * 0.5;
        for (kind, w) in slots {
            let r = Rect::new(cx, fbtn_y, w, fbtn_h);
            match kind {
                "prev" => media_footer_prev_rect = Some(r),
                "play" => media_play_pause_rect = Some(r),
                "mute" => media_toggle_mute_rect = Some(r),
                "next" => media_footer_next_rect = Some(r),
                _ => {}
            }
            cx += w + gap;
        }
    }

    let (screen_rect, hover_bridge_screen) = position_panel_window(
        dock,
        category_idx,
        dock_edge,
        container_rect,
        width,
        height,
        monitor,
    );

    PanelLayout {
        screen_rect,
        width,
        height,
        container_rect,
        header_rect,
        edit_toggle_rect: Rect::default(),
        add_items_button_rect: None,
        back_button_rect: None,
        forward_button_rect: None,
        open_explorer_button_rect: None,
        breadcrumb_rects: Vec::new(),
        viewport_rect: stage_rect,
        item_rects: Vec::new(),
        is_explorer: false,
        is_media_viewer: true,
        media_stage_rect: Some(stage_rect),
        media_back_rect: Some(media_back_rect),
        media_open_external_rect: Some(media_open_external_rect),
        media_prev_rect,
        media_next_rect,
        media_footer_rect: Some(footer_rect),
        media_footer_prev_rect,
        media_play_pause_rect,
        media_toggle_mute_rect,
        media_footer_next_rect,
        cols: 1,
        rows: 1,
        max_scroll: 0.0,
        hover_bridge_screen,
    }
}

/// Computes the floating dark-glass hover-enlarge media preview layout (up to `380×380` logical px
/// preserving `media_dims` aspect ratio), placed beside the panel/item without ever overlapping
/// `item_screen_rect` and strictly clamped inside `monitor.work_area`.
pub fn compute_preview_layout(
    item_screen_rect: Rect,
    panel_screen_rect: ScreenRect,
    media_dims: (u32, u32),
    monitor: &MonitorInfo,
) -> PreviewLayout {
    let scale = sanitize_dpi_scale(monitor.dpi_scale());
    let wa = monitor.work_area;
    let item_screen_rect = if rect_is_finite(item_screen_rect) {
        Rect::new(
            item_screen_rect.x,
            item_screen_rect.y,
            item_screen_rect.w.max(0.0),
            item_screen_rect.h.max(0.0),
        )
    } else {
        Rect::new(wa.left as f32, wa.top as f32, 1.0, 1.0)
    };
    let wa_w = (wa.width() as f32 / scale).max(200.0);
    let wa_h = (wa.height() as f32 / scale).max(200.0);

    let max_media_w = PREVIEW_MAX_MEDIA_PX
        .min((wa_w - PREVIEW_SHADOW_X * 2.0 - PREVIEW_PAD * 2.0 - 24.0).max(120.0));
    let max_media_h = PREVIEW_MAX_MEDIA_PX.min(
        (wa_h
            - PREVIEW_SHADOW_TOP
            - PREVIEW_SHADOW_BOTTOM
            - PREVIEW_PAD * 2.0
            - PREVIEW_CAPTION_H
            - 24.0)
            .max(100.0),
    );

    let (media_w, media_h) = if media_dims.0 == 0 || media_dims.1 == 0 {
        (300.0f32.min(max_media_w), 220.0f32.min(max_media_h))
    } else {
        let sw = media_dims.0 as f32;
        let sh = media_dims.1 as f32;
        let fit = (max_media_w / sw).min(max_media_h / sh);
        // Scale to fit nicely (enlarging small icons/thumbnails up to 240px max while preserving ratio).
        let eff_scale = if sw < max_media_w && sh < max_media_h {
            let up_cap = (260.0 / sw).min(260.0 / sh);
            fit.min(up_cap.max(1.0))
        } else {
            fit
        };
        let eff_scale = if !eff_scale.is_finite() || eff_scale <= 0.0 {
            1.0
        } else {
            eff_scale
        };
        let raw_mw = sw * eff_scale;
        let raw_mh = sh * eff_scale;
        let mw = if raw_mw.is_finite() {
            raw_mw.clamp(64.0, max_media_w.max(64.0))
        } else {
            max_media_w.max(64.0)
        };
        let mh = if raw_mh.is_finite() {
            raw_mh.clamp(64.0, max_media_h.max(64.0))
        } else {
            max_media_h.max(64.0)
        };
        (mw, mh)
    };

    let card_w = (media_w + PREVIEW_PAD * 2.0)
        .max(PREVIEW_MIN_CARD_W)
        .min(max_media_w + PREVIEW_PAD * 2.0);
    let card_h = PREVIEW_PAD + media_h + 6.0 + PREVIEW_CAPTION_H + PREVIEW_PAD * 0.6;

    let win_logical_w = card_w + PREVIEW_SHADOW_X * 2.0;
    let win_logical_h = card_h + PREVIEW_SHADOW_TOP + PREVIEW_SHADOW_BOTTOM;

    let card_rect = Rect::new(PREVIEW_SHADOW_X, PREVIEW_SHADOW_TOP, card_w, card_h);
    let media_rect = Rect::new(
        card_rect.x + (card_w - media_w) * 0.5,
        card_rect.y + PREVIEW_PAD,
        media_w,
        media_h,
    );

    let win_w = (win_logical_w * scale).round().max(1.0) as i32;
    let win_h = (win_logical_h * scale).round().max(1.0) as i32;
    let gap_px = (10.0 * scale).round() as i32;
    let shadow_x_px = (PREVIEW_SHADOW_X * scale).round() as i32;
    let shadow_top_px = (PREVIEW_SHADOW_TOP * scale).round() as i32;
    let card_w_px = (card_w * scale).round() as i32;
    let card_h_px = (card_h * scale).round() as i32;

    let panel_vis_left = panel_screen_rect
        .left
        .saturating_add((PANEL_SHADOW_X * scale).round() as i32);
    let panel_vis_right = panel_screen_rect
        .right
        .saturating_sub((PANEL_SHADOW_X * scale).round() as i32);
    let panel_vis_top = panel_screen_rect
        .top
        .saturating_add((PANEL_SHADOW_TOP * scale).round() as i32);
    let panel_vis_bottom = panel_screen_rect
        .bottom
        .saturating_sub((PANEL_SHADOW_BOTTOM * scale).round() as i32);

    let ideal_y = (item_screen_rect.center().y - (card_rect.y + card_rect.h * 0.5) * scale).round()
        as i32;
    let ideal_x = (item_screen_rect.center().x - (card_rect.x + card_rect.w * 0.5) * scale).round()
        as i32;

    // Candidate placements in priority order:
    // 1) Right of panel, 2) Left of panel, 3) Right of item, 4) Left of item,
    // 5) Below panel, 6) Above panel, 7) Below item, 8) Above item.
    let candidates: [(i32, i32); 8] = [
        (panel_vis_right.saturating_add(gap_px).saturating_sub(shadow_x_px), ideal_y),
        (
            panel_vis_left
                .saturating_sub(gap_px)
                .saturating_sub(shadow_x_px)
                .saturating_sub(card_w_px),
            ideal_y,
        ),
        (
            (item_screen_rect.right().round() as i32)
                .saturating_add(gap_px)
                .saturating_sub(shadow_x_px),
            ideal_y,
        ),
        (
            (item_screen_rect.x.round() as i32)
                .saturating_sub(gap_px)
                .saturating_sub(shadow_x_px)
                .saturating_sub(card_w_px),
            ideal_y,
        ),
        (ideal_x, panel_vis_bottom.saturating_add(gap_px).saturating_sub(shadow_top_px)),
        (
            ideal_x,
            panel_vis_top
                .saturating_sub(gap_px)
                .saturating_sub(shadow_top_px)
                .saturating_sub(card_h_px),
        ),
        (
            ideal_x,
            (item_screen_rect.bottom().round() as i32)
                .saturating_add(gap_px)
                .saturating_sub(shadow_top_px),
        ),
        (
            ideal_x,
            (item_screen_rect.y.round() as i32)
                .saturating_sub(gap_px)
                .saturating_sub(shadow_top_px)
                .saturating_sub(card_h_px),
        ),
    ];

    let card_overlaps_item = |sr: ScreenRect| -> bool {
        let card_screen = Rect::new(
            sr.left as f32 + card_rect.x * scale,
            sr.top as f32 + card_rect.y * scale,
            card_rect.w * scale,
            card_rect.h * scale,
        );
        rects_overlap(card_screen, item_screen_rect)
    };

    let mut chosen: Option<ScreenRect> = None;
    // Pass 1: Fits within work_area without needing clamping shift AND does not overlap hovered item.
    for (cx, cy) in candidates {
        let fits_x = cx >= wa.left && cx + win_w <= wa.right;
        let fits_y = cy >= wa.top && cy + win_h <= wa.bottom;
        let clamped = clamp_window_to_work_area(cx, cy, win_w, win_h, wa);
        if (fits_x || fits_y) && !card_overlaps_item(clamped) {
            chosen = Some(clamped);
            break;
        }
    }

    // Pass 2: Any clamped candidate that does not overlap the hovered item.
    if chosen.is_none() {
        for (cx, cy) in candidates {
            let clamped = clamp_window_to_work_area(cx, cy, win_w, win_h, wa);
            if !card_overlaps_item(clamped) {
                chosen = Some(clamped);
                break;
            }
        }
    }

    // Pass 3: Fallback strictly clamped inside work_area.
    let screen_rect = chosen.unwrap_or_else(|| {
        clamp_window_to_work_area(candidates[0].0, candidates[0].1, win_w, win_h, wa)
    });

    PreviewLayout {
        window_width: screen_rect.width().max(1) as u32,
        window_height: screen_rect.height().max(1) as u32,
        screen_rect,
        card_rect,
        media_rect,
        dpi_scale: scale,
    }
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

fn position_panel_window(
    dock: &DockLayout,
    category_idx: usize,
    dock_edge: DockEdge,
    container_rect: Rect,
    width: f32,
    height: f32,
    monitor: &MonitorInfo,
) -> (ScreenRect, Rect) {
    let scale = sanitize_dpi_scale(monitor.dpi_scale());
    let wa = monitor.work_area;
    let dock_pill = dock.container_screen_rect(scale);
    let raw_anchor = dock
        .tile_screen_rects
        .get(category_idx)
        .copied()
        .filter(|r| rect_is_finite(*r))
        .unwrap_or(dock_pill);

    // Keep anchor tile center clamped within visible tile viewport if the bar is scrolled.
    let anchor_tile = if dock.is_scrollable
        && rect_is_finite(dock.tile_viewport_screen)
        && dock.tile_viewport_screen.w > 0.0
        && dock.tile_viewport_screen.h > 0.0
    {
        let max_x = (dock.tile_viewport_screen.right() - raw_anchor.w)
            .max(dock.tile_viewport_screen.x);
        let max_y = (dock.tile_viewport_screen.bottom() - raw_anchor.h)
            .max(dock.tile_viewport_screen.y);
        let clamped_x = raw_anchor.x.clamp(dock.tile_viewport_screen.x, max_x);
        let clamped_y = raw_anchor.y.clamp(dock.tile_viewport_screen.y, max_y);
        Rect::new(clamped_x, clamped_y, raw_anchor.w, raw_anchor.h)
    } else {
        raw_anchor
    };

    let gap_px = PANEL_GAP * scale;
    let container_w = container_rect.w.max(1.0);
    let container_h = container_rect.h.max(1.0);
    let panel_w_px = container_w * scale;
    let panel_h_px = container_h * scale;

    // Normalize edge so vertical bars ALWAYS open Left/Right and horizontal bars Top/Bottom.
    // If the preferred side overflows work_area and the opposite side has more clearance, flip
    // to the opposite side so clamping never pushes the panel back on top of the bar.
    let mut effective_edge = effective_flyout_edge(dock, dock_edge, monitor);
    match effective_edge {
        DockEdge::Left => {
            let space_right = wa.right as f32 - (dock_pill.right() + gap_px);
            let space_left = (dock_pill.x - gap_px) - wa.left as f32;
            if space_right < panel_w_px && space_left > space_right {
                effective_edge = DockEdge::Right;
            }
        }
        DockEdge::Right => {
            let space_left = (dock_pill.x - gap_px) - wa.left as f32;
            let space_right = wa.right as f32 - (dock_pill.right() + gap_px);
            if space_left < panel_w_px && space_right > space_left {
                effective_edge = DockEdge::Left;
            }
        }
        DockEdge::Top => {
            let space_below = wa.bottom as f32 - (dock_pill.bottom() + gap_px);
            let space_above = (dock_pill.y - gap_px) - wa.top as f32;
            if space_below < panel_h_px && space_above > space_below {
                effective_edge = DockEdge::Bottom;
            }
        }
        DockEdge::Bottom => {
            let space_above = (dock_pill.y - gap_px) - wa.top as f32;
            let space_below = wa.bottom as f32 - (dock_pill.bottom() + gap_px);
            if space_above < panel_h_px && space_below > space_above {
                effective_edge = DockEdge::Top;
            }
        }
    }

    let (desired_pill_x, desired_pill_y) = match effective_edge {
        DockEdge::Top => (
            anchor_tile.center().x - panel_w_px * 0.5,
            dock_pill.bottom() + gap_px,
        ),
        DockEdge::Bottom => (
            anchor_tile.center().x - panel_w_px * 0.5,
            dock_pill.y - gap_px - panel_h_px,
        ),
        DockEdge::Left => (
            dock_pill.right() + gap_px,
            anchor_tile.center().y - panel_h_px * 0.5,
        ),
        DockEdge::Right => (
            dock_pill.x - gap_px - panel_w_px,
            anchor_tile.center().y - panel_h_px * 0.5,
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
    (screen_rect, hover_bridge_screen)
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
    let max_w = if max_w.is_finite() {
        max_w.max(32.0)
    } else {
        32.0
    };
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
    if !rect_is_finite(tile_screen_rect) || !rect_is_finite(panel_screen_rect) {
        return Rect::default();
    }
    let tc = tile_screen_rect.center();
    let pc = panel_screen_rect.center();
    let dx = pc.x - tc.x;
    let dy = pc.y - tc.y;
    let margin = 12.0;
    let overlap = 8.0;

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
            let top = tile_screen_rect.bottom() - overlap;
            let bottom = (panel_screen_rect.y + overlap * 2.0).max(top + overlap * 2.0);
            Rect::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
        } else {
            let bottom = tile_screen_rect.y + overlap;
            let top = (panel_screen_rect.bottom() - overlap * 2.0).min(bottom - overlap * 2.0);
            Rect::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
        }
    } else if horizontal_sep > -24.0 {
        let top = tile_screen_rect.y.min(panel_screen_rect.y) - margin;
        let bottom = tile_screen_rect.bottom().max(panel_screen_rect.bottom()) + margin;
        if dx >= 0.0 {
            let left = tile_screen_rect.right() - overlap;
            let right = (panel_screen_rect.x + overlap * 2.0).max(left + overlap * 2.0);
            Rect::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
        } else {
            let right = tile_screen_rect.x + overlap;
            let left = (panel_screen_rect.right() - overlap * 2.0).min(right - overlap * 2.0);
            Rect::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
        }
    } else {
        tile_screen_rect.union(panel_screen_rect).inflate(margin)
    }
}

/// Hit-tests a logical point (relative to dock window top-left) against handle, lock toggle,
/// scroll chevrons, viewport-clipped tiles, and `+` button.
pub fn hit_test_dock(layout: &DockLayout, logical_pt: Point) -> DockHit {
    if layout.drag_handle_rect.contains(logical_pt) {
        return DockHit::DragHandle;
    }
    if let Some(lock_r) = layout.lock_toggle_rect {
        if lock_r.contains(logical_pt) {
            return DockHit::LockToggle;
        }
    }
    if let Some(prev_r) = layout.scroll_prev_rect {
        if prev_r.contains(logical_pt) {
            return DockHit::ScrollPrev;
        }
    }
    if let Some(next_r) = layout.scroll_next_rect {
        if next_r.contains(logical_pt) {
            return DockHit::ScrollNext;
        }
    }
    if layout.add_category_rect.contains(logical_pt) {
        return DockHit::AddCategory;
    }
    if layout.tile_viewport_rect.contains(logical_pt) {
        for (idx, tile) in layout.tile_rects.iter().enumerate() {
            if tile.contains(logical_pt) {
                return DockHit::Tile(idx);
            }
        }
    }
    if layout.container_rect.contains(logical_pt) {
        DockHit::Background
    } else {
        DockHit::None
    }
}

/// Hit-tests a logical point (relative to panel window top-left) across all 3 panel modes:
/// Category Grid, In-App File Explorer, and Built-in Media Viewer.
pub fn hit_test_panel(layout: &PanelLayout, logical_pt: Point) -> PanelHit {
    if layout.is_media_viewer {
        if let Some(r) = layout.media_back_rect {
            if r.contains(logical_pt) {
                return PanelHit::MediaBack;
            }
        }
        if let Some(r) = layout.media_open_external_rect {
            if r.contains(logical_pt) {
                return PanelHit::MediaOpenExternal;
            }
        }
        if let Some(r) = layout.media_prev_rect {
            if r.contains(logical_pt) {
                return PanelHit::MediaPrev;
            }
        }
        if let Some(r) = layout.media_next_rect {
            if r.contains(logical_pt) {
                return PanelHit::MediaNext;
            }
        }
        if let Some(r) = layout.media_footer_prev_rect {
            if r.contains(logical_pt) {
                return PanelHit::MediaPrev;
            }
        }
        if let Some(r) = layout.media_footer_next_rect {
            if r.contains(logical_pt) {
                return PanelHit::MediaNext;
            }
        }
        if let Some(r) = layout.media_play_pause_rect {
            if r.contains(logical_pt) {
                return PanelHit::MediaPlayPause;
            }
        }
        if let Some(r) = layout.media_toggle_mute_rect {
            if r.contains(logical_pt) {
                return PanelHit::MediaToggleMute;
            }
        }
        if let Some(r) = layout.media_stage_rect {
            if r.contains(logical_pt) {
                return PanelHit::MediaStage;
            }
        }
        if layout.header_rect.contains(logical_pt) {
            return PanelHit::Header;
        }
        if layout.container_rect.contains(logical_pt) {
            PanelHit::Background
        } else {
            PanelHit::None
        }
    } else if layout.is_explorer {
        if let Some(back) = layout.back_button_rect {
            if back.contains(logical_pt) {
                return PanelHit::BackButton;
            }
        }
        if let Some(fwd) = layout.forward_button_rect {
            if fwd.contains(logical_pt) {
                return PanelHit::ForwardButton;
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

    if dx != 0 && dy == 0 {
        let next = idx.saturating_add_signed(dx as isize).min(item_count - 1);
        return Some(next);
    }

    let row = idx / cols;
    let col = idx % cols;
    let total_rows = item_count.div_ceil(cols);

    let new_row = row.saturating_add_signed(dy as isize).min(total_rows - 1);
    let new_col = col.saturating_add_signed(dx as isize).min(cols - 1);
    let candidate = new_row.saturating_mul(cols).saturating_add(new_col);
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
    if !layout.max_scroll.is_finite() || layout.max_scroll <= 0.0 || layout.item_rects.is_empty() {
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

    let mut scroll = sanitize_scroll(current_scroll, layout.max_scroll);
    if item_top - pad < scroll {
        scroll = (item_top - pad).max(0.0);
    } else if item_bottom + pad > scroll + view_h {
        scroll = (item_bottom + pad - view_h).min(layout.max_scroll);
    }
    sanitize_scroll(scroll, layout.max_scroll)
}

/// Finds which visible dock tile a physical screen point falls over (with a forgiving 6px halo)
/// for external drag-and-drop or internal item-to-category moves.
pub fn dock_drop_tile_at_screen(layout: &DockLayout, screen_pt: Point) -> Option<usize> {
    if !layout.tile_viewport_screen.inflate(6.0).contains(screen_pt) {
        return None;
    }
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
    for (idx, rect) in layout.item_rects.iter().enumerate() {
        if rect.contains(logical_pt) {
            return Some(idx);
        }
    }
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
pub fn dock_reorder_index(layout: &DockLayout, logical_pt: Point, _edge: DockEdge) -> Option<usize> {
    if layout.tile_rects.is_empty() || !layout.container_rect.inflate(10.0).contains(logical_pt) {
        return None;
    }
    let horizontal = layout.is_horizontal;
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

    let max_x = wa.right.saturating_sub(clamped_w).max(wa.left);
    let max_y = wa.bottom.saturating_sub(clamped_h).max(wa.top);
    let x = desired_x.clamp(wa.left, max_x);
    let y = desired_y.clamp(wa.top, max_y);

    ScreenRect::new(x, y, x.saturating_add(clamped_w), y.saturating_add(clamped_h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        BarOrientation, ExplorerEntry, ItemKind, MediaItemRef, MediaViewerOrigin, TileItem,
    };
    use std::path::PathBuf;

    fn sample_bar(edge: DockEdge, num_categories: usize, items_per_cat: usize) -> DockBarConfig {
        let names = [
            "Games", "Work", "Creative", "Media", "Photos", "Files", "Tools", "Audio", "Video",
            "Notes", "Code", "Archive", "Docs", "Design", "Music", "Cloud", "Utils", "Misc",
            "Extras", "Library",
        ];
        let categories = (0..num_categories)
            .map(|c| {
                let name = names
                    .get(c)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("Group {c}"));
                let items = (0..items_per_cat)
                    .map(|i| TileItem {
                        id: format!("cat{c}-item{i}"),
                        label: format!("Item {i}"),
                        path: PathBuf::from(format!("C:\\Demo\\item_{c}_{i}.lnk")),
                        kind: if c == 4 {
                            ItemKind::Image
                        } else if c == 3 {
                            ItemKind::Video
                        } else {
                            ItemKind::App
                        },
                    })
                    .collect();
                Category {
                    id: format!("cat-{c}"),
                    name,
                    items,
                }
            })
            .collect();

        DockBarConfig {
            id: "main".into(),
            name: "Main Bar".into(),
            monitor_name: None,
            dock_edge: edge,
            orientation: BarOrientation::from_edge(edge),
            position: None,
            locked: true,
            hide_monitor_icons: true,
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
        let bar = sample_bar(DockEdge::Top, 6, 4);
        let dock = compute_dock_layout(&bar, &mon, 0.0, None);

        assert_strictly_inside(dock.screen_rect, mon.work_area);
        assert_eq!(dock.tile_rects.len(), 6);
        assert_eq!(dock.preview_rects.len(), 6);
        assert!(!dock.is_scrollable);
        assert!(dock.lock_toggle_rect.is_none());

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
    fn zero_spillover_pagination_triggers_when_categories_overflow_monitor() {
        let mon = MonitorInfo::fallback_primary();
        // 24 categories would easily exceed 1920px without clamping!
        let bar = sample_bar(DockEdge::Top, 24, 3);
        let dock = compute_dock_layout(&bar, &mon, 0.0, None);

        assert_strictly_inside(dock.screen_rect, mon.work_area);
        assert!(dock.width <= 1920.0 - 24.0 + 0.5);
        assert!(dock.is_scrollable);
        assert!(dock.max_tile_scroll > 0.0);
        let prev = dock.scroll_prev_rect.expect("overflow dock needs prev chevron");
        let next = dock.scroll_next_rect.expect("overflow dock needs next chevron");
        assert_eq!(hit_test_dock(&dock, prev.center()), DockHit::ScrollPrev);
        assert_eq!(hit_test_dock(&dock, next.center()), DockHit::ScrollNext);

        // Tile 0 is inside viewport at scroll=0; tile 23 is scrolled past right edge and must NOT hit
        assert_eq!(
            hit_test_dock(&dock, dock.tile_rects[0].center()),
            DockHit::Tile(0)
        );
        assert_ne!(
            hit_test_dock(&dock, dock.tile_rects[23].center()),
            DockHit::Tile(23)
        );

        // Scrolling to max_tile_scroll brings tile 23 into viewport and hides tile 0
        let scrolled = compute_dock_layout(&bar, &mon, dock.max_tile_scroll, None);
        assert_strictly_inside(scrolled.screen_rect, mon.work_area);
        assert_eq!(
            hit_test_dock(&scrolled, scrolled.tile_rects[23].center()),
            DockHit::Tile(23)
        );
        assert_ne!(
            hit_test_dock(&scrolled, scrolled.tile_rects[0].center()),
            DockHit::Tile(0)
        );

        // Vertical overflow also clamps strictly inside work_area
        let vbar = sample_bar(DockEdge::Left, 15, 2);
        let vdock = compute_dock_layout(&vbar, &mon, 0.0, None);
        assert_strictly_inside(vdock.screen_rect, mon.work_area);
        assert!(vdock.is_scrollable);
        assert!(vdock.scroll_prev_rect.is_some());
        assert!(vdock.scroll_next_rect.is_some());
    }

    #[test]
    fn unlocked_bar_exposes_drag_handle_and_lock_toggle_and_hint_pill() {
        let mon = MonitorInfo::fallback_primary();
        let mut bar = sample_bar(DockEdge::Top, 4, 2);
        bar.locked = false;
        let drag = BarDragState {
            bar_idx: 0,
            grab_offset_px: Point::new(20.0, 20.0),
            target_monitor_name: mon.name.clone(),
            snapped_rel_pos: (240, 12),
            inferred_edge: DockEdge::Top,
            snapped_x: Some(SnapGuide::Grid),
            snapped_y: Some(SnapGuide::EdgeStart),
            hint_label: "DISPLAY1 · Top · Grid 240, 12".into(),
        };

        let dock = compute_dock_layout(&bar, &mon, 0.0, Some(&drag));
        assert_strictly_inside(dock.screen_rect, mon.work_area);
        assert_eq!(
            hit_test_dock(&dock, dock.drag_handle_rect.center()),
            DockHit::DragHandle
        );
        let lock = dock.lock_toggle_rect.expect("unlocked bar should expose Lock pill");
        assert_eq!(hit_test_dock(&dock, lock.center()), DockHit::LockToggle);
        assert!(dock.hint_pill_rect.is_some());
        assert_eq!(dock.screen_rect.left, 240);
        assert_eq!(dock.screen_rect.top, 12);
    }

    #[test]
    fn snap_bar_position_handles_multi_monitor_magnetic_and_grid_snapping() {
        let mon_left = MonitorInfo {
            name: "\\\\.\\DISPLAY3".into(),
            bounds: ScreenRect::new(-1920, 0, 0, 1080),
            work_area: ScreenRect::new(-1920, 0, 0, 1040),
            dpi: 96,
            is_primary: false,
        };
        let mon_main = MonitorInfo::fallback_primary(); // 0..1920, 0..1032
        let mon_right = MonitorInfo {
            name: "\\\\.\\DISPLAY2".into(),
            bounds: ScreenRect::new(1920, 0, 3840, 1080),
            work_area: ScreenRect::new(1920, 0, 3840, 1040),
            dpi: 96,
            is_primary: false,
        };
        let monitors = [mon_left, mon_main, mon_right];
        let bar_sz = (600.0, 160.0);

        // Near top-center on primary monitor (magnetic snap within 16px)
        let snap_top_center = snap_bar_position((665, 18), bar_sz, &monitors);
        assert_eq!(snap_top_center.monitor_idx, 1);
        assert_eq!(snap_top_center.snapped_x, Some(SnapGuide::Center));
        assert_eq!(snap_top_center.snapped_y, Some(SnapGuide::EdgeStart));
        assert_eq!(snap_top_center.rel_pos, (660, 12));
        assert_eq!(snap_top_center.inferred_edge, DockEdge::Top);
        assert!(snap_top_center.hint_label.contains("Top Center"));

        // Dragged onto negative-coord left monitor -> stays strictly inside DISPLAY3
        let snap_neg = snap_bar_position((-1930, 868), bar_sz, &monitors);
        assert_eq!(snap_neg.monitor_idx, 0);
        assert_eq!(snap_neg.monitor_name, "\\\\.\\DISPLAY3");
        assert_eq!(snap_neg.rel_pos.0, 12);
        assert_eq!(snap_neg.snapped_x, Some(SnapGuide::EdgeStart));
        assert_eq!(snap_neg.snapped_y, Some(SnapGuide::EdgeEnd));
        assert_eq!(snap_neg.inferred_edge, DockEdge::Bottom);

        // Mid-monitor free position snaps to 24px grid
        let snap_grid = snap_bar_position((1920 + 250, 200), bar_sz, &monitors);
        assert_eq!(snap_grid.monitor_idx, 2);
        assert_eq!(snap_grid.snapped_x, Some(SnapGuide::Grid));
        assert_eq!(snap_grid.snapped_y, Some(SnapGuide::Grid));
        assert_eq!(snap_grid.rel_pos.0 % BAR_GRID_PX, 0);
        assert_eq!(snap_grid.rel_pos.1 % BAR_GRID_PX, 0);

        // Vertical bar near right edge of DISPLAY2 infers DockEdge::Right
        let snap_right_vert = snap_bar_position((3840 - 140, 300), (140.0, 480.0), &monitors);
        assert_eq!(snap_right_vert.monitor_idx, 2);
        assert_eq!(snap_right_vert.inferred_edge, DockEdge::Right);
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
            let bar = sample_bar(edge, 6, 18);
            let dock = compute_dock_layout(&bar, &mon, 0.0, None);
            assert_strictly_inside(dock.screen_rect, mon.work_area);
            assert!(
                !dock.screen_rect.to_rect().contains(mon_center),
                "dock on edge {edge:?} overlapped monitor center"
            );

            for cat_idx in 0..bar.categories.len() {
                let panel = compute_panel_layout(
                    &bar.categories[cat_idx],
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
    fn explorer_panel_has_back_and_forward_buttons_and_breadcrumbs() {
        let mon = MonitorInfo::fallback_primary();
        let bar = sample_bar(DockEdge::Top, 6, 4);
        let dock = compute_dock_layout(&bar, &mon, 0.0, None);

        let entries: Vec<ExplorerEntry> = (0..12)
            .map(|i| ExplorerEntry {
                name: format!("Clip_{i:02}.mp4"),
                path: PathBuf::from(format!("C:\\Demo\\Media\\Clip_{i:02}.mp4")),
                kind: ItemKind::Video,
                is_dir: false,
                size_bytes: Some(1_500_000),
            })
            .collect();

        let mut explorer = ExplorerState::new(0, 5, PathBuf::from("C:\\Demo\\Projects"), entries);
        explorer.navigate_to(PathBuf::from("C:\\Demo\\Projects\\Design Assets"));

        let ui = UiState {
            explorer: Some(explorer),
            ..UiState::default()
        };

        let panel = compute_panel_layout_for_state(
            &bar.categories[5],
            &dock,
            5,
            DockEdge::Top,
            &mon,
            &ui,
        );
        assert_strictly_inside(panel.screen_rect, mon.work_area);
        assert!(panel.is_explorer);
        assert!(!panel.is_media_viewer);

        let back = panel.back_button_rect.expect("explorer should have Back button");
        let fwd = panel
            .forward_button_rect
            .expect("explorer should have Forward button");
        assert!(fwd.x > back.right(), "Forward button should sit right of Back");
        assert_eq!(hit_test_panel(&panel, back.center()), PanelHit::BackButton);
        assert_eq!(hit_test_panel(&panel, fwd.center()), PanelHit::ForwardButton);
    }

    #[test]
    fn media_viewer_layout_clamps_and_hit_tests_all_controls() {
        let mon = MonitorInfo::fallback_primary();
        let bar = sample_bar(DockEdge::Top, 4, 4);
        let dock = compute_dock_layout(&bar, &mon, 0.0, None);

        let viewer = MediaViewerState {
            origin: MediaViewerOrigin::Category {
                bar_idx: 0,
                category_idx: 2,
            },
            playlist: vec![
                MediaItemRef {
                    label: "DemoClip.mp4".into(),
                    path: PathBuf::from("C:\\Demo\\DemoClip.mp4"),
                    kind: ItemKind::Video,
                },
                MediaItemRef {
                    label: "Wallpaper.png".into(),
                    path: PathBuf::from("C:\\Demo\\Wallpaper.png"),
                    kind: ItemKind::Image,
                },
            ],
            current_idx: 0,
            muted: false,
            paused: false,
        };

        let ui = UiState {
            media_viewer: Some(viewer),
            ..UiState::default()
        };
        let panel = compute_panel_layout_for_state(
            &bar.categories[2],
            &dock,
            2,
            DockEdge::Top,
            &mon,
            &ui,
        );

        assert_strictly_inside(panel.screen_rect, mon.work_area);
        assert!(panel.is_media_viewer);
        assert!(!panel.is_explorer);
        assert!(panel.container_rect.w <= MEDIA_VIEWER_MAX_W + 0.5);
        assert!(panel.container_rect.h <= MEDIA_VIEWER_MAX_H + 0.5);

        assert_eq!(
            hit_test_panel(&panel, panel.media_back_rect.unwrap().center()),
            PanelHit::MediaBack
        );
        assert_eq!(
            hit_test_panel(&panel, panel.media_open_external_rect.unwrap().center()),
            PanelHit::MediaOpenExternal
        );
        assert_eq!(
            hit_test_panel(&panel, panel.media_prev_rect.unwrap().center()),
            PanelHit::MediaPrev
        );
        assert_eq!(
            hit_test_panel(&panel, panel.media_next_rect.unwrap().center()),
            PanelHit::MediaNext
        );
        assert_eq!(
            hit_test_panel(&panel, panel.media_play_pause_rect.unwrap().center()),
            PanelHit::MediaPlayPause
        );
        assert_eq!(
            hit_test_panel(&panel, panel.media_toggle_mute_rect.unwrap().center()),
            PanelHit::MediaToggleMute
        );
        assert_eq!(
            hit_test_panel(&panel, panel.media_stage_rect.unwrap().center()),
            PanelHit::MediaStage
        );
    }

    #[test]
    fn preview_layout_preserves_aspect_avoids_hovered_item_and_clamps_to_monitor() {
        let mon = MonitorInfo::fallback_primary();
        let panel_sr = ScreenRect::new(720, 170, 1180, 620);
        let item_sr = Rect::new(840.0, 260.0, 92.0, 102.0);

        // Landscape 16:9 image
        let pl = compute_preview_layout(item_sr, panel_sr, (1920, 1080), &mon);
        assert_strictly_inside(pl.screen_rect, mon.work_area);
        assert!(pl.media_rect.w <= PREVIEW_MAX_MEDIA_PX + 0.5);
        assert!(pl.media_rect.h <= PREVIEW_MAX_MEDIA_PX + 0.5);
        let aspect = pl.media_rect.w / pl.media_rect.h;
        assert!((aspect - (16.0 / 9.0)).abs() < 0.05);

        let card_screen = Rect::new(
            pl.screen_rect.left as f32 + pl.card_rect.x * pl.dpi_scale,
            pl.screen_rect.top as f32 + pl.card_rect.y * pl.dpi_scale,
            pl.card_rect.w * pl.dpi_scale,
            pl.card_rect.h * pl.dpi_scale,
        );
        assert!(
            !rects_overlap(card_screen, item_sr),
            "preview card overlapped hovered item"
        );

        // Panel pinned near right edge -> preview flips cleanly to left side without overlapping!
        let right_panel_sr = ScreenRect::new(1460, 170, 1916, 620);
        let right_item_sr = Rect::new(1600.0, 260.0, 92.0, 102.0);
        let pl_left = compute_preview_layout(right_item_sr, right_panel_sr, (1080, 1920), &mon);
        assert_strictly_inside(pl_left.screen_rect, mon.work_area);
        assert!(pl_left.screen_rect.right <= right_panel_sr.left + 28);
        let left_card = Rect::new(
            pl_left.screen_rect.left as f32 + pl_left.card_rect.x * pl_left.dpi_scale,
            pl_left.screen_rect.top as f32 + pl_left.card_rect.y * pl_left.dpi_scale,
            pl_left.card_rect.w * pl_left.dpi_scale,
            pl_left.card_rect.h * pl_left.dpi_scale,
        );
        assert!(!rects_overlap(left_card, right_item_sr));
    }

    #[test]
    fn keyboard_2d_navigation_and_scroll_to_item() {
        assert_eq!(navigate_grid(None, 0, 4, 1, 0), None);
        assert_eq!(navigate_grid(None, 6, 4, 1, 0), Some(0));
        assert_eq!(navigate_grid(None, 6, 4, -1, 0), Some(5));
        assert_eq!(move_focus(Some(0), 6, 4, 1, 0), Some(1));
        assert_eq!(move_focus(Some(2), 6, 4, 0, 1), Some(5));
        assert_eq!(cycle_focus(Some(5), 6, true), Some(0));
        assert_eq!(cycle_focus(Some(0), 6, false), Some(5));

        let mon = MonitorInfo::fallback_primary();
        let bar = sample_bar(DockEdge::Top, 1, 20);
        let dock = compute_dock_layout(&bar, &mon, 0.0, None);
        let panel = compute_panel_layout(&bar.categories[0], &dock, 0, DockEdge::Top, &mon, 0.0);
        let new_scroll = scroll_to_item(&panel, 19, 0.0);
        assert!((new_scroll - panel.max_scroll).abs() < 1.0);
        assert_eq!(scroll_to_item(&panel, 0, new_scroll), 0.0);
    }

    #[test]
    fn layout_handles_inverted_monitor_work_area_and_nan_scroll_without_panic() {
        let inverted_mon = MonitorInfo {
            name: "\\\\.\\DISPLAY_INV".into(),
            bounds: ScreenRect::new(100, 100, 50, 50),
            work_area: ScreenRect::new(100, 100, 50, 50),
            dpi: 96,
            is_primary: true,
        };
        let snap = snap_bar_position((-500, -500), (400.0, 120.0), &[inverted_mon.clone()]);
        assert_eq!(snap.monitor_name, "\\\\.\\DISPLAY_INV");

        let bar = sample_bar(DockEdge::Left, 6, 4);
        let dock = compute_dock_layout(&bar, &MonitorInfo::fallback_primary(), f32::NAN, None);
        assert!(dock.tile_scroll_offset.is_finite());

        let preview = compute_preview_layout(
            Rect::new(10.0, 10.0, 80.0, 80.0),
            ScreenRect::new(0, 0, 200, 200),
            (u32::MAX, 1),
            &inverted_mon,
        );
        assert!(preview.window_width >= 1 && preview.window_height >= 1);
    }

    #[test]
    fn vertical_bar_snap_infers_left_or_right_and_panel_opens_beside_without_overlap() {
        let mon = MonitorInfo::fallback_primary(); // 1920x1032 work_area
        let monitors = [mon.clone()];

        // Regression test for Bug #11: vertical 146x866 bar positioned near top at [570, 12]
        // must infer DockEdge::Left (NEVER Top/Bottom) so its flyout panel opens cleanly to
        // the right of the vertical bar with zero overlap and an intact horizontal hover bridge.
        let snap_left = snap_bar_position((570, 12), (146.0, 866.0), &monitors);
        assert_eq!(snap_left.inferred_edge, DockEdge::Left);

        let mut vbar = sample_bar(DockEdge::Left, 6, 8);
        vbar.orientation = BarOrientation::Vertical;
        vbar.dock_edge = snap_left.inferred_edge;
        vbar.position = Some((570, 12));

        let dock = compute_dock_layout(&vbar, &mon, 0.0, None);
        assert!(!dock.is_horizontal);
        assert_strictly_inside(dock.screen_rect, mon.work_area);

        let dock_pill = dock.container_screen_rect(mon.dpi_scale());
        for cat_idx in 0..vbar.categories.len() {
            let panel = compute_panel_layout(
                &vbar.categories[cat_idx],
                &dock,
                cat_idx,
                vbar.dock_edge,
                &mon,
                0.0,
            );
            assert_strictly_inside(panel.screen_rect, mon.work_area);
            let panel_pill = panel.container_screen_rect(mon.dpi_scale());
            assert!(
                !rects_overlap(dock_pill, panel_pill),
                "vertical bar flyout panel overlapped bar for cat {cat_idx}: dock={dock_pill:?} panel={panel_pill:?}"
            );
            assert!(
                panel_pill.x >= dock_pill.right(),
                "DockEdge::Left vertical bar panel should open to the right of bar"
            );

            // Hover bridge connects the active tile horizontally to the panel across the gap
            let mid_gap = Point::new(
                (dock_pill.right() + panel_pill.x) * 0.5,
                dock.tile_screen_rects[cat_idx].center().y,
            );
            assert!(
                panel.hover_bridge_screen.contains(mid_gap),
                "hover bridge missed gap midpoint {mid_gap:?}: bridge={:?}",
                panel.hover_bridge_screen
            );
        }

        // Vertical bar in the right half near the top must infer DockEdge::Right and open left.
        let snap_right = snap_bar_position((1200, 12), (146.0, 866.0), &monitors);
        assert_eq!(snap_right.inferred_edge, DockEdge::Right);

        let mut vbar_r = sample_bar(DockEdge::Right, 6, 8);
        vbar_r.orientation = BarOrientation::Vertical;
        vbar_r.dock_edge = snap_right.inferred_edge;
        vbar_r.position = Some((1200, 12));
        let dock_r = compute_dock_layout(&vbar_r, &mon, 0.0, None);
        let dock_pill_r = dock_r.container_screen_rect(mon.dpi_scale());
        let panel_r = compute_panel_layout(&vbar_r.categories[0], &dock_r, 0, vbar_r.dock_edge, &mon, 0.0);
        let panel_pill_r = panel_r.container_screen_rect(mon.dpi_scale());
        assert!(!rects_overlap(dock_pill_r, panel_pill_r));
        assert!(panel_pill_r.right() <= dock_pill_r.x);

        // Horizontal bar near left/right edge must NEVER infer Left/Right.
        let snap_h_top_left = snap_bar_position((12, 12), (600.0, 160.0), &monitors);
        assert_eq!(snap_h_top_left.inferred_edge, DockEdge::Top);
        let snap_h_bot_left = snap_bar_position((12, 860), (600.0, 160.0), &monitors);
        assert_eq!(snap_h_bot_left.inferred_edge, DockEdge::Bottom);

        // Even if a legacy config has a vertical bar tagged with DockEdge::Top, panel still opens
        // beside it with zero overlap.
        let legacy_panel = compute_panel_layout(&vbar.categories[0], &dock, 0, DockEdge::Top, &mon, 0.0);
        let legacy_pill = legacy_panel.container_screen_rect(mon.dpi_scale());
        assert!(!rects_overlap(dock_pill, legacy_pill));
    }

    #[test]
    fn degenerate_zero_by_zero_monitor_and_nan_scroll_never_panic() {
        let zero_mon = MonitorInfo {
            name: "\\\\.\\DISPLAY_ZERO".into(),
            bounds: ScreenRect::new(0, 0, 0, 0),
            work_area: ScreenRect::new(0, 0, 0, 0),
            dpi: 0,
            is_primary: true,
        };
        let one_by_one_mon = MonitorInfo {
            name: "\\\\.\\DISPLAY_1X1".into(),
            bounds: ScreenRect::new(0, 0, 1, 1),
            work_area: ScreenRect::new(0, 0, 1, 1),
            dpi: 96,
            is_primary: false,
        };

        for mon in [&zero_mon, &one_by_one_mon] {
            let snap_v = snap_bar_position((i32::MIN, i32::MAX), (146.0, 866.0), &[mon.clone()]);
            assert!(matches!(snap_v.inferred_edge, DockEdge::Left | DockEdge::Right));

            let snap_nan = snap_bar_position((0, 0), (f32::NAN, f32::INFINITY), &[mon.clone()]);
            assert!(matches!(snap_nan.inferred_edge, DockEdge::Top | DockEdge::Bottom));

            let bar = sample_bar(DockEdge::Top, 6, 12);
            let dock = compute_dock_layout(&bar, mon, f32::NAN, None);
            assert!(dock.tile_scroll_offset.is_finite());
            assert!(dock.screen_rect.width() >= 1 && dock.screen_rect.height() >= 1);

            let mut ui = UiState {
                scroll_offset: f32::NAN,
                ..UiState::default()
            };
            let cat_panel = compute_panel_layout_for_state(
                &bar.categories[0],
                &dock,
                0,
                DockEdge::Top,
                mon,
                &ui,
            );
            assert!(cat_panel.item_rects.iter().all(|r| r.y.is_finite()));
            let _ = cat_panel.scrollbar_thumb_rect(f32::NAN);
            assert!(scroll_to_item(&cat_panel, 10, f32::NAN).is_finite());

            let mut exp = ExplorerState::new(0, 0, PathBuf::from("C:\\Demo"), Vec::new());
            exp.scroll_offset = f32::INFINITY;
            ui.explorer = Some(exp);
            let exp_panel = compute_panel_layout_for_state(
                &bar.categories[0],
                &dock,
                0,
                DockEdge::Top,
                mon,
                &ui,
            );
            assert!(exp_panel.screen_rect.width() >= 1 && exp_panel.screen_rect.height() >= 1);

            let viewer = MediaViewerState {
                origin: MediaViewerOrigin::Category {
                    bar_idx: 0,
                    category_idx: 0,
                },
                playlist: Vec::new(),
                current_idx: 0,
                muted: true,
                paused: false,
            };
            ui.media_viewer = Some(viewer);
            let mv_panel = compute_panel_layout_for_state(
                &bar.categories[0],
                &dock,
                0,
                DockEdge::Top,
                mon,
                &ui,
            );
            assert!(mv_panel.screen_rect.width() >= 1 && mv_panel.screen_rect.height() >= 1);

            let preview = compute_preview_layout(
                Rect::new(f32::NAN, f32::INFINITY, -5.0, f32::NEG_INFINITY),
                ScreenRect::new(0, 0, 0, 0),
                (0, 0),
                mon,
            );
            assert!(preview.window_width >= 1 && preview.window_height >= 1);
        }

        let bad_bridge = hover_bridge_rect(
            Rect::new(f32::NAN, 0.0, 10.0, 10.0),
            Rect::new(0.0, f32::INFINITY, 10.0, 10.0),
        );
        assert!(bad_bridge.x.is_finite() && bad_bridge.w.is_finite());
    }
}
