//! Crisp HiDPI 2D CPU renderer (`tiny-skia` + `fontdue`) producing premultiplied `BgraSurface`
//! buffers for Win32 `UpdateLayeredWindow` and PNG snapshots. Zero Win32 dependencies.
//!
//! Owned by Builder 2 (`ui-render-v3`).

use std::path::Path;

use tiny_skia::{
    BlendMode, Color as SkiaColor, FillRule, FilterQuality, GradientStop, LinearGradient, Mask,
    Paint, Path as SkiaPath, PathBuilder, Pixmap, PixmapPaint, Point as SkiaPoint,
    Rect as SkiaRect, SpreadMode, Stroke, StrokeDash, Transform,
};

use crate::layout::{
    compute_dock_layout, compute_panel_layout_for_state, compute_preview_layout, item_icon_px,
    preview_icon_px, DockLayout, PanelLayout, PreviewLayout, TILE_PREVIEW_SIZE,
};
use crate::theme::{Color, Theme};
use crate::types::{
    is_gif_path, AppConfig, AppResult, BgraSurface, Category, DockBarConfig, DockHit,
    ExplorerState, HoverPreviewState, IconProvider, ItemKind, MediaFrame, MediaViewerState,
    MonitorInfo, PanelHit, Rect, RgbaImage, TileItem, UiState,
};

/// Maximum physical surface dimension (width or height) allocated in a single CPU pixmap.
const MAX_SURFACE_DIM: u32 = 8192;

fn sanitize_dpi_scale(dpi_scale: f32) -> f32 {
    if dpi_scale.is_finite() {
        dpi_scale.clamp(0.5, 8.0)
    } else {
        1.0
    }
}

fn safe_surface_dim(logical: f32, scale: f32) -> u32 {
    if !logical.is_finite() || !scale.is_finite() || logical <= 0.0 || scale <= 0.0 {
        return 1;
    }
    let px = (logical * scale).round();
    if !px.is_finite() || px < 1.0 {
        1
    } else {
        (px as u32).clamp(1, MAX_SURFACE_DIM)
    }
}

fn sanitize_opacity(opacity: f32) -> f32 {
    if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

fn rect_is_drawable(r: Rect) -> bool {
    r.x.is_finite() && r.y.is_finite() && r.w.is_finite() && r.h.is_finite() && r.w > 0.0 && r.h > 0.0
}

/// Stateless-per-frame 2D renderer holding theme colors and loaded fonts.
pub struct Renderer {
    pub theme: Theme,
}

impl Renderer {
    pub fn new(theme: Theme) -> Self {
        Self { theme }
    }

    pub fn theme(&self) -> &Theme {
        &self.theme
    }

    /// Renders one horizontal or vertical dock bar with zero-spillover pagination chevrons,
    /// leading bar menu/drag handle, unlocked amber chrome + `Lock` toggle, and live drag hint pill.
    pub fn render_dock(
        &self,
        bar: &DockBarConfig,
        layout: &DockLayout,
        state: &UiState,
        bar_idx: usize,
        icons: &dyn IconProvider,
        dpi_scale: f32,
    ) -> BgraSurface {
        let scale = sanitize_dpi_scale(dpi_scale);
        let w = safe_surface_dim(layout.width, scale);
        let h = safe_surface_dim(layout.height, scale);
        let Some(mut pixmap) = Pixmap::new(w, h) else {
            return BgraSurface::empty(1, 1);
        };

        let container_px = scale_rect(layout.container_rect, scale);
        let dock_radius = Theme::DOCK_RADIUS * scale;
        let unlocked = !bar.locked;

        let is_hovered_bar = state.hovered_bar_idx == Some(bar_idx);
        let hovered_handle = is_hovered_bar && state.hovered_dock_hit == Some(DockHit::DragHandle);
        let hovered_lock = is_hovered_bar && state.hovered_dock_hit == Some(DockHit::LockToggle);
        let hovered_prev = is_hovered_bar && state.hovered_dock_hit == Some(DockHit::ScrollPrev);
        let hovered_next = is_hovered_bar && state.hovered_dock_hit == Some(DockHit::ScrollNext);
        let hovered_add = is_hovered_bar
            && (state.hovered_dock_hit == Some(DockHit::AddCategory) || state.hovered_add_category);

        // Multi-layer soft elevation shadow + optional amber unlocked glow + frosted glass pill
        draw_soft_shadow(&mut pixmap, container_px, dock_radius, scale);
        if unlocked {
            let glow = container_px.inflate(3.5 * scale);
            fill_rounded_rect(
                &mut pixmap,
                glow,
                dock_radius + 3.0 * scale,
                Theme::UNLOCKED_GLOW,
                None,
            );
        }
        draw_frosted_glass_card(
            &mut pixmap,
            container_px,
            dock_radius,
            self.theme.dock_bg,
            Theme::DOCK_TOP_SHEEN,
            if unlocked {
                [245, 176, 65, 110]
            } else {
                self.theme.dock_border
            },
            scale,
        );
        if unlocked {
            stroke_dashed_rounded_rect(
                &mut pixmap,
                container_px.inflate(-0.5 * scale),
                dock_radius,
                1.6 * scale,
                Theme::UNLOCKED_BORDER,
                scale,
            );
        }

        // Leading drag/menu handle (`⋮` when locked, amber `⠿` grip + `Lock` pill when unlocked)
        self.draw_dock_leading_controls(
            &mut pixmap,
            layout,
            unlocked,
            hovered_handle,
            hovered_lock,
            scale,
        );

        if bar.categories.is_empty() {
            let msg = if unlocked {
                "Drag bar · Click Lock"
            } else {
                "Drop shortcuts here"
            };
            let font_sz = 12.0 * scale;
            let vp_px = scale_rect(layout.tile_viewport_rect, scale);
            let text = self
                .theme
                .truncate_single_line(msg, (vp_px.w - 8.0 * scale).max(32.0 * scale), font_sz, false);
            let text_w = self.theme.measure_text(&text, font_sz, false);
            let line_h = self.theme.line_height(font_sz, false);
            self.draw_text_line(
                &mut pixmap,
                &text,
                vp_px.x + (vp_px.w - text_w) * 0.5,
                vp_px.y + (vp_px.h - line_h) * 0.5,
                font_sz,
                false,
                if unlocked {
                    Theme::EDIT_TEXT
                } else {
                    self.theme.text_muted
                },
                Some(vp_px),
            );
            self.draw_add_category_button(
                &mut pixmap,
                layout.add_category_rect,
                true,
                hovered_add,
                scale,
            );
            if let Some(drag) = state.dragging_bar.as_ref().filter(|d| d.bar_idx == bar_idx) {
                if let Some(hint_logical) = layout.hint_pill_rect {
                    self.draw_drag_hint_pill(&mut pixmap, hint_logical, &drag.hint_label, scale);
                }
            }
            return pixmap_to_bgra(&pixmap);
        }

        // Pagination chevrons when tiles overflow monitor bounds
        if layout.is_scrollable {
            if let Some(prev_r) = layout.scroll_prev_rect {
                let enabled = layout.tile_scroll_offset > 0.5;
                self.draw_dock_scroll_button(
                    &mut pixmap,
                    prev_r,
                    layout.is_horizontal,
                    true,
                    enabled,
                    hovered_prev && enabled,
                    scale,
                );
            }
            if let Some(next_r) = layout.scroll_next_rect {
                let enabled = layout.tile_scroll_offset + 0.5 < layout.max_tile_scroll;
                self.draw_dock_scroll_button(
                    &mut pixmap,
                    next_r,
                    layout.is_horizontal,
                    false,
                    enabled,
                    hovered_next && enabled,
                    scale,
                );
            }
        }

        // Strictly clipped category tile viewport
        let tile_vp_px = scale_rect(layout.tile_viewport_rect, scale);
        let tile_clip_mask = build_rect_mask(w, h, tile_vp_px);
        let tile_clip_rect = Some(tile_vp_px);
        let icon_req_px = preview_icon_px(scale);

        for (idx, cat) in bar.categories.iter().enumerate() {
            let Some(&tile_logical) = layout.tile_rects.get(idx) else {
                continue;
            };
            let Some(&preview_logical) = layout.preview_rects.get(idx) else {
                continue;
            };

            let tile_px = scale_rect(tile_logical, scale);
            // Fast viewport cull along both axes
            if tile_px.right() < tile_vp_px.x
                || tile_px.x > tile_vp_px.right()
                || tile_px.bottom() < tile_vp_px.y
                || tile_px.y > tile_vp_px.bottom()
            {
                continue;
            }

            let is_active = state.mode.active_target() == Some((bar_idx, idx));
            let is_hovered = is_hovered_bar
                && (state.hovered_dock_hit == Some(DockHit::Tile(idx))
                    || state.hovered_tile == Some(idx));
            let is_drop = state.drop_target_tile == Some((bar_idx, idx));
            let is_dragging = state.dragging_tile == Some((bar_idx, idx));

            let lift_y = if is_hovered || is_active || is_drop {
                -1.5 * scale
            } else {
                0.0
            };

            let mut preview_px = scale_rect(preview_logical, scale);
            preview_px.y += lift_y;
            let tile_radius = Theme::TILE_RADIUS * scale;

            // Subtle ambient glow behind active or drop-target tile
            if is_drop {
                let halo = preview_px.inflate(4.0 * scale);
                fill_rounded_rect(
                    &mut pixmap,
                    halo,
                    tile_radius + 3.0 * scale,
                    [99, 179, 255, 34],
                    tile_clip_mask.as_ref(),
                );
            } else if is_active {
                let halo = preview_px.inflate(3.0 * scale);
                fill_rounded_rect(
                    &mut pixmap,
                    halo,
                    tile_radius + 2.0 * scale,
                    [99, 179, 255, 24],
                    tile_clip_mask.as_ref(),
                );
            }

            let tray_bg = if is_drop {
                Theme::DROP_BG
            } else if is_active {
                self.theme.tile_active_bg
            } else if is_hovered {
                self.theme.tile_hover_bg
            } else {
                self.theme.tile_bg
            };

            fill_rounded_rect(
                &mut pixmap,
                preview_px,
                tile_radius,
                tray_bg,
                tile_clip_mask.as_ref(),
            );

            draw_vertical_sheen(
                &mut pixmap,
                preview_px,
                tile_radius,
                [255, 255, 255, if is_hovered || is_active { 26 } else { 15 }],
                tile_clip_mask.as_ref(),
            );

            // 2×2 preview icon/thumbnail grid inside the 84×84 squircle
            self.draw_tile_preview_grid(
                &mut pixmap,
                cat,
                preview_px,
                icons,
                icon_req_px,
                scale,
                if is_dragging { 0.55 } else { 1.0 },
                tile_clip_mask.as_ref(),
                tile_clip_rect,
            );

            if is_drop {
                stroke_rounded_rect(
                    &mut pixmap,
                    preview_px,
                    tile_radius,
                    2.0 * scale,
                    Theme::DROP_BORDER,
                    tile_clip_mask.as_ref(),
                );
                self.draw_drop_plus_badge(&mut pixmap, preview_px, scale, tile_clip_mask.as_ref());
            } else if is_active {
                stroke_rounded_rect(
                    &mut pixmap,
                    preview_px,
                    tile_radius,
                    1.75 * scale,
                    Theme::ACCENT_RING,
                    tile_clip_mask.as_ref(),
                );
            } else if is_dragging {
                stroke_dashed_rounded_rect_masked(
                    &mut pixmap,
                    preview_px,
                    tile_radius,
                    1.5 * scale,
                    Theme::EDIT_BORDER,
                    scale,
                    tile_clip_mask.as_ref(),
                );
            } else if is_hovered {
                stroke_rounded_rect(
                    &mut pixmap,
                    preview_px,
                    tile_radius,
                    1.25 * scale,
                    Theme::TILE_HOVER_BORDER,
                    tile_clip_mask.as_ref(),
                );
            } else {
                stroke_rounded_rect(
                    &mut pixmap,
                    preview_px,
                    tile_radius,
                    1.0 * scale,
                    self.theme.tile_border,
                    tile_clip_mask.as_ref(),
                );
            }

            if cat.items.len() > 4 {
                let extra = format!("+{}", cat.items.len() - 4);
                self.draw_squircle_overflow_badge(
                    &mut pixmap,
                    preview_px,
                    &extra,
                    scale,
                    tile_clip_mask.as_ref(),
                    tile_clip_rect,
                );
            }

            if state.edit_mode {
                draw_grip_dots(
                    &mut pixmap,
                    preview_px.center().x,
                    preview_px.y + 5.0 * scale,
                    3,
                    scale,
                    Theme::EDIT_TEXT,
                    tile_clip_mask.as_ref(),
                );
            }

            let label_font_sz = 12.0 * scale;
            let label_semibold = is_active || is_hovered;
            let label_text = self.theme.truncate_single_line(
                &cat.name,
                tile_px.w - 4.0 * scale,
                label_font_sz,
                label_semibold,
            );
            let label_w = self.theme.measure_text(&label_text, label_font_sz, label_semibold);
            let label_x = tile_px.x + (tile_px.w - label_w) * 0.5;
            let label_y = preview_px.bottom() + 5.0 * scale - lift_y * 0.35;
            let label_color = if is_active || is_hovered || is_drop {
                self.theme.text_primary
            } else {
                [230, 234, 244, 245]
            };
            self.draw_text_line_shadowed(
                &mut pixmap,
                &label_text,
                label_x,
                label_y,
                label_font_sz,
                label_semibold,
                label_color,
                scale,
                tile_clip_rect,
            );

            if is_active {
                let bar_w = 20.0 * scale;
                let bar_h = 3.0 * scale;
                let ind = Rect::new(
                    tile_px.center().x - bar_w * 0.5,
                    (tile_px.bottom() + 1.0 * scale)
                        .min(container_px.bottom() - bar_h - 3.0 * scale),
                    bar_w,
                    bar_h,
                );
                fill_rounded_rect(
                    &mut pixmap,
                    ind,
                    bar_h * 0.5,
                    self.theme.accent,
                    tile_clip_mask.as_ref(),
                );
            }
        }

        // Trailing `+` New Category pill button
        self.draw_add_category_button(
            &mut pixmap,
            layout.add_category_rect,
            false,
            hovered_add,
            scale,
        );

        // Live alignment hint pill while dragging this bar
        if let Some(drag) = state.dragging_bar.as_ref().filter(|d| d.bar_idx == bar_idx) {
            if let Some(hint_logical) = layout.hint_pill_rect {
                self.draw_drag_hint_pill(&mut pixmap, hint_logical, &drag.hint_label, scale);
            }
        }

        pixmap_to_bgra(&pixmap)
    }

    /// Renders the open flyout panel for `category` at `dpi_scale` — seamlessly handling
    /// Category Grid, Expanded In-App File Explorer, and Built-in Dark-Glass Media Viewer.
    pub fn render_panel(
        &self,
        category: &Category,
        layout: &PanelLayout,
        state: &UiState,
        icons: &dyn IconProvider,
        media_frame: Option<&MediaFrame>,
        dpi_scale: f32,
    ) -> BgraSurface {
        if let Some(viewer) = state.media_viewer.as_ref() {
            if layout.is_media_viewer {
                return self.render_media_viewer(
                    viewer,
                    layout,
                    state,
                    icons,
                    media_frame,
                    dpi_scale,
                );
            }
        }
        if let Some(explorer) = state.explorer.as_ref() {
            if layout.is_explorer {
                return self
                    .render_explorer_panel(category, explorer, layout, state, icons, dpi_scale);
            }
        }

        let scale = sanitize_dpi_scale(dpi_scale);
        let w = safe_surface_dim(layout.width, scale);
        let h = safe_surface_dim(layout.height, scale);
        let Some(mut pixmap) = Pixmap::new(w, h) else {
            return BgraSurface::empty(1, 1);
        };

        let container_px = scale_rect(layout.container_rect, scale);
        let panel_radius = Theme::PANEL_RADIUS * scale;

        draw_soft_shadow(&mut pixmap, container_px, panel_radius, scale);
        draw_frosted_glass_card(
            &mut pixmap,
            container_px,
            panel_radius,
            self.theme.panel_bg,
            Theme::PANEL_TOP_SHEEN,
            if state.drop_target_panel {
                Theme::DROP_BORDER
            } else {
                self.theme.panel_border
            },
            scale,
        );

        if state.drop_target_panel {
            stroke_rounded_rect(
                &mut pixmap,
                container_px,
                panel_radius,
                2.0 * scale,
                Theme::DROP_BORDER,
                None,
            );
        }

        // ── Header ──────────────────────────────────────────────────────────
        let header_px = scale_rect(layout.header_rect, scale);
        let edit_px = scale_rect(layout.edit_toggle_rect, scale);
        let edit_hovered = state.hovered_panel_hit == Some(PanelHit::EditToggle);

        let (edit_bg, edit_border, edit_fg, edit_label) = if state.edit_mode {
            (Theme::EDIT_BG, Theme::EDIT_BORDER, Theme::EDIT_TEXT, "Done")
        } else if edit_hovered {
            (
                Theme::PILL_HOVER_BG,
                Theme::PILL_HOVER_BORDER,
                self.theme.text_primary,
                "Sort",
            )
        } else {
            (
                Theme::PILL_BG,
                Theme::PILL_BORDER,
                self.theme.text_muted,
                "Sort",
            )
        };
        let pill_r = edit_px.h * 0.5;
        fill_rounded_rect(&mut pixmap, edit_px, pill_r, edit_bg, None);
        stroke_rounded_rect(&mut pixmap, edit_px, pill_r, 1.0 * scale, edit_border, None);
        let edit_font_sz = 11.0 * scale;
        let edit_tw = self.theme.measure_text(edit_label, edit_font_sz, true);
        let edit_th = self.theme.line_height(edit_font_sz, true);
        self.draw_text_line(
            &mut pixmap,
            edit_label,
            edit_px.x + (edit_px.w - edit_tw) * 0.5,
            edit_px.y + (edit_px.h - edit_th) * 0.5,
            edit_font_sz,
            true,
            edit_fg,
            None,
        );

        let mut right_controls_x = edit_px.x;
        if let Some(add_logical) = layout.add_items_button_rect {
            let add_px = scale_rect(add_logical, scale);
            let add_hovered = state.hovered_panel_hit == Some(PanelHit::AddItemsButton);
            let (add_bg, add_border, add_fg) = if add_hovered {
                (
                    Theme::ACCENT_PILL_HOVER_BG,
                    Theme::ACCENT_RING,
                    self.theme.text_primary,
                )
            } else {
                (
                    Theme::ACCENT_PILL_BG,
                    Theme::ACCENT_PILL_BORDER,
                    [194, 226, 255, 255],
                )
            };
            let add_r = add_px.h * 0.5;
            fill_rounded_rect(&mut pixmap, add_px, add_r, add_bg, None);
            stroke_rounded_rect(&mut pixmap, add_px, add_r, 1.0 * scale, add_border, None);
            let add_label = "+ Add";
            let add_font_sz = 11.0 * scale;
            let add_tw = self.theme.measure_text(add_label, add_font_sz, true);
            let add_th = self.theme.line_height(add_font_sz, true);
            self.draw_text_line(
                &mut pixmap,
                add_label,
                add_px.x + (add_px.w - add_tw) * 0.5,
                add_px.y + (add_px.h - add_th) * 0.5,
                add_font_sz,
                true,
                add_fg,
                None,
            );
            right_controls_x = add_px.x;
        }

        let (hint_text, hint_bg, hint_border, hint_fg) = if state.edit_mode {
            (
                "Sort Mode",
                Theme::EDIT_BG,
                Theme::EDIT_BORDER,
                Theme::EDIT_TEXT,
            )
        } else if state.mode.is_locked() {
            (
                "Pinned · Esc",
                Theme::ACCENT_SOFT,
                [99, 179, 255, 110],
                [178, 218, 255, 255],
            )
        } else {
            (
                "Click to lock",
                [255, 255, 255, 12],
                [255, 255, 255, 22],
                self.theme.text_muted,
            )
        };
        let hint_font_sz = 10.0 * scale;
        let hint_tw = self.theme.measure_text(hint_text, hint_font_sz, false);
        let hint_th = self.theme.line_height(hint_font_sz, false);
        let hint_w = hint_tw + 14.0 * scale;
        let hint_h = 22.0 * scale;
        let hint_x = right_controls_x - 6.0 * scale - hint_w;
        if hint_x >= header_px.x + 115.0 * scale {
            let hint_rect = Rect::new(
                hint_x,
                header_px.y + (header_px.h - hint_h) * 0.5,
                hint_w,
                hint_h,
            );
            fill_rounded_rect(&mut pixmap, hint_rect, hint_h * 0.5, hint_bg, None);
            stroke_rounded_rect(
                &mut pixmap,
                hint_rect,
                hint_h * 0.5,
                1.0 * scale,
                hint_border,
                None,
            );
            self.draw_text_line(
                &mut pixmap,
                hint_text,
                hint_rect.x + 7.0 * scale,
                hint_rect.y + (hint_rect.h - hint_th) * 0.5,
                hint_font_sz,
                false,
                hint_fg,
                None,
            );
            right_controls_x = hint_rect.x;
        }

        let count_str = category.items.len().to_string();
        let count_font_sz = 11.0 * scale;
        let count_tw = self.theme.measure_text(&count_str, count_font_sz, true);
        let count_th = self.theme.line_height(count_font_sz, true);
        let count_w = (count_tw + 14.0 * scale).max(22.0 * scale);
        let count_h = 20.0 * scale;

        let title_font_sz = 15.5 * scale;
        let max_title_w = (right_controls_x - header_px.x - count_w - 14.0 * scale).max(40.0 * scale);
        let title_text =
            self.theme
                .truncate_single_line(&category.name, max_title_w, title_font_sz, true);
        let title_tw = self.theme.measure_text(&title_text, title_font_sz, true);
        let title_th = self.theme.line_height(title_font_sz, true);
        let title_y = header_px.y + (header_px.h - title_th) * 0.5;
        self.draw_text_line(
            &mut pixmap,
            &title_text,
            header_px.x,
            title_y,
            title_font_sz,
            true,
            self.theme.text_primary,
            None,
        );

        let count_rect = Rect::new(
            header_px.x + title_tw + 8.0 * scale,
            header_px.y + (header_px.h - count_h) * 0.5,
            count_w,
            count_h,
        );
        fill_rounded_rect(&mut pixmap, count_rect, count_h * 0.5, Theme::PILL_BG, None);
        self.draw_text_line(
            &mut pixmap,
            &count_str,
            count_rect.x + (count_rect.w - count_tw) * 0.5,
            count_rect.y + (count_rect.h - count_th) * 0.5,
            count_font_sz,
            true,
            self.theme.text_muted,
            None,
        );

        let divider = Rect::new(
            container_px.x + 14.0 * scale,
            header_px.bottom() + 4.0 * scale,
            container_px.w - 28.0 * scale,
            (1.0 * scale).max(1.0),
        );
        fill_rounded_rect(&mut pixmap, divider, 0.0, Theme::PANEL_DIVIDER, None);

        // ── Item Grid ───────────────────────────────────────────────────────
        let viewport_px = scale_rect(layout.viewport_rect, scale);
        let clip_mask = build_rect_mask(w, h, viewport_px);
        let clip_rect = Some(viewport_px);

        if category.items.is_empty() {
            let empty_msg = "Empty folder — drop files here";
            let font_sz = 12.5 * scale;
            let tw = self.theme.measure_text(empty_msg, font_sz, false);
            let th = self.theme.line_height(font_sz, false);
            self.draw_text_line(
                &mut pixmap,
                empty_msg,
                viewport_px.x + (viewport_px.w - tw) * 0.5,
                viewport_px.y + (viewport_px.h - th) * 0.5,
                font_sz,
                false,
                self.theme.text_muted,
                clip_rect,
            );
        } else {
            let item_req_px = item_icon_px(scale);
            let icon_draw_size = 48.0 * scale;
            let label_font_sz = 11.5 * scale;
            let label_line_h = self.theme.line_height(label_font_sz, false);

            for (idx, item) in category.items.iter().enumerate() {
                let Some(&item_logical) = layout.item_rects.get(idx) else {
                    continue;
                };
                let item_px = scale_rect(item_logical, scale);
                if item_px.bottom() < viewport_px.y || item_px.y > viewport_px.bottom() {
                    continue;
                }

                let is_hovered = state.hovered_item == Some(idx);
                let is_focused = state.mode.focus_idx() == Some(idx);
                let is_dragged = state.dragging_item.is_some_and(|d| d.item_idx == idx);
                let item_r = Theme::ITEM_RADIUS * scale;

                if is_focused {
                    fill_rounded_rect(
                        &mut pixmap,
                        item_px,
                        item_r,
                        Theme::ACCENT_SOFT,
                        clip_mask.as_ref(),
                    );
                    stroke_rounded_rect(
                        &mut pixmap,
                        item_px.inflate(-1.0 * scale),
                        item_r - 1.0 * scale,
                        2.0 * scale,
                        Theme::ACCENT_RING,
                        clip_mask.as_ref(),
                    );
                } else if is_hovered {
                    fill_rounded_rect(
                        &mut pixmap,
                        item_px,
                        item_r,
                        self.theme.item_hover_bg,
                        clip_mask.as_ref(),
                    );
                    stroke_rounded_rect(
                        &mut pixmap,
                        item_px,
                        item_r,
                        1.0 * scale,
                        [255, 255, 255, 34],
                        clip_mask.as_ref(),
                    );
                } else if state.edit_mode {
                    fill_rounded_rect(
                        &mut pixmap,
                        item_px,
                        item_r,
                        [255, 255, 255, 10],
                        clip_mask.as_ref(),
                    );
                    stroke_rounded_rect(
                        &mut pixmap,
                        item_px,
                        item_r,
                        1.0 * scale,
                        [245, 176, 65, 58],
                        clip_mask.as_ref(),
                    );
                }

                if is_dragged {
                    stroke_dashed_rounded_rect_masked(
                        &mut pixmap,
                        item_px.inflate(-1.0 * scale),
                        item_r,
                        1.5 * scale,
                        Theme::ACCENT_RING,
                        scale,
                        clip_mask.as_ref(),
                    );
                }

                if state.edit_mode {
                    draw_grip_dots(
                        &mut pixmap,
                        item_px.right() - 12.0 * scale,
                        item_px.y + 8.0 * scale,
                        2,
                        scale,
                        Theme::EDIT_TEXT,
                        clip_mask.as_ref(),
                    );
                }

                let icon_rect = Rect::new(
                    item_px.x + (item_px.w - icon_draw_size) * 0.5,
                    item_px.y + 8.0 * scale,
                    icon_draw_size,
                    icon_draw_size,
                );
                self.draw_item_visual(
                    &mut pixmap,
                    item,
                    icon_rect,
                    icons,
                    item_req_px,
                    Theme::THUMB_ITEM_RADIUS * scale,
                    scale,
                    if is_dragged { 0.45 } else { 1.0 },
                    clip_mask.as_ref(),
                    clip_rect,
                );

                if matches!(item.kind, ItemKind::Folder) {
                    draw_folder_expand_cue(
                        &mut pixmap,
                        icon_rect,
                        is_hovered || is_focused,
                        scale,
                        clip_mask.as_ref(),
                    );
                } else if matches!(item.kind, ItemKind::Video) {
                    draw_video_play_badge(
                        &mut pixmap,
                        icon_rect,
                        is_hovered || is_focused,
                        scale,
                        clip_mask.as_ref(),
                    );
                }

                let lines = self.theme.wrap_two_lines(
                    &item.label,
                    item_px.w - 8.0 * scale,
                    label_font_sz,
                    false,
                );
                let text_top = icon_rect.bottom() + 6.0 * scale;
                let text_color = if is_dragged {
                    self.theme.text_muted
                } else {
                    self.theme.text_primary
                };
                for (line_i, line) in lines.iter().take(2).enumerate() {
                    let lw = self.theme.measure_text(line, label_font_sz, false);
                    let lx = item_px.x + (item_px.w - lw) * 0.5;
                    let ly = text_top + line_i as f32 * (label_line_h * 0.94);
                    self.draw_text_line(
                        &mut pixmap,
                        line,
                        lx,
                        ly,
                        label_font_sz,
                        false,
                        text_color,
                        clip_rect,
                    );
                }
            }
        }

        if let Some(track) = layout.scrollbar_track_rect() {
            let track_px = scale_rect(track, scale);
            fill_rounded_rect(
                &mut pixmap,
                track_px,
                track_px.w * 0.5,
                Theme::SCROLLBAR_TRACK,
                None,
            );
            if let Some(thumb) = layout.scrollbar_thumb_rect(state.scroll_offset) {
                let thumb_px = scale_rect(thumb, scale);
                fill_rounded_rect(
                    &mut pixmap,
                    thumb_px,
                    thumb_px.w * 0.5,
                    Theme::SCROLLBAR_THUMB,
                    None,
                );
            }
        }

        self.draw_status_banner(&mut pixmap, container_px, state.status_banner.as_deref(), scale);

        pixmap_to_bgra(&pixmap)
    }

    /// Renders the built-in dark-glass Image / GIF / Video Viewer inside `panel_hwnd`.
    pub fn render_media_viewer(
        &self,
        viewer: &MediaViewerState,
        layout: &PanelLayout,
        state: &UiState,
        icons: &dyn IconProvider,
        media_frame: Option<&MediaFrame>,
        dpi_scale: f32,
    ) -> BgraSurface {
        let scale = sanitize_dpi_scale(dpi_scale);
        let w = safe_surface_dim(layout.width, scale);
        let h = safe_surface_dim(layout.height, scale);
        let Some(mut pixmap) = Pixmap::new(w, h) else {
            return BgraSurface::empty(1, 1);
        };

        let container_px = scale_rect(layout.container_rect, scale);
        let panel_radius = Theme::PANEL_RADIUS * scale;

        draw_soft_shadow(&mut pixmap, container_px, panel_radius, scale);
        draw_frosted_glass_card(
            &mut pixmap,
            container_px,
            panel_radius,
            self.theme.panel_bg,
            Theme::PANEL_TOP_SHEEN,
            self.theme.panel_border,
            scale,
        );

        let header_px = scale_rect(layout.header_rect, scale);
        let mut title_left_x = header_px.x;
        let mut title_right_x = header_px.right();

        // ── Header Left: `← Back` pill ──────────────────────────────────────
        if let Some(back_logical) = layout.media_back_rect {
            let back_px = scale_rect(back_logical, scale);
            let hovered = state.hovered_panel_hit == Some(PanelHit::MediaBack);
            let (bg, border, fg) = if hovered {
                (
                    Theme::ACCENT_PILL_HOVER_BG,
                    Theme::ACCENT_RING,
                    self.theme.text_primary,
                )
            } else {
                (Theme::PILL_BG, Theme::PILL_BORDER, self.theme.text_primary)
            };
            let r = back_px.h * 0.5;
            fill_rounded_rect(&mut pixmap, back_px, r, bg, None);
            stroke_rounded_rect(&mut pixmap, back_px, r, 1.0 * scale, border, None);
            draw_left_arrow(
                &mut pixmap,
                back_px.x + 15.0 * scale,
                back_px.center().y,
                4.3 * scale,
                scale,
                fg,
            );
            let fsz = 11.5 * scale;
            let th = self.theme.line_height(fsz, true);
            self.draw_text_line(
                &mut pixmap,
                "Back",
                back_px.x + 26.0 * scale,
                back_px.y + (back_px.h - th) * 0.5,
                fsz,
                true,
                fg,
                None,
            );
            title_left_x = back_px.right() + 12.0 * scale;
        }

        // ── Header Right: `Open ↗` pill ─────────────────────────────────────
        if let Some(open_logical) = layout.media_open_external_rect {
            let open_px = scale_rect(open_logical, scale);
            let hovered = state.hovered_panel_hit == Some(PanelHit::MediaOpenExternal);
            let (bg, border, fg) = if hovered {
                (
                    Theme::PILL_HOVER_BG,
                    Theme::PILL_HOVER_BORDER,
                    self.theme.text_primary,
                )
            } else {
                (Theme::PILL_BG, Theme::PILL_BORDER, self.theme.text_muted)
            };
            let r = open_px.h * 0.5;
            fill_rounded_rect(&mut pixmap, open_px, r, bg, None);
            stroke_rounded_rect(&mut pixmap, open_px, r, 1.0 * scale, border, None);
            let lbl = "Open";
            let fsz = 11.5 * scale;
            let tw = self.theme.measure_text(lbl, fsz, true);
            let th = self.theme.line_height(fsz, true);
            let tx = open_px.x + 14.0 * scale;
            self.draw_text_line(
                &mut pixmap,
                lbl,
                tx,
                open_px.y + (open_px.h - th) * 0.5,
                fsz,
                true,
                fg,
                None,
            );
            draw_external_arrow(
                &mut pixmap,
                (tx + tw + 11.0 * scale).min(open_px.right() - 13.0 * scale),
                open_px.center().y,
                4.2 * scale,
                scale,
                fg,
            );
            title_right_x = open_px.x - 10.0 * scale;
        }

        // ── Header Center: Filename + `current/total` + source dimensions pill ──
        let current = viewer.current();
        let mut badge_right = title_right_x;

        // Dimensions or media type pill on right side of title band
        let dims_badge = media_frame
            .filter(|f| f.source_dims.0 > 0 && f.source_dims.1 > 0)
            .map(|f| format!("{}×{}", f.source_dims.0, f.source_dims.1))
            .or_else(|| {
                current.map(|c| {
                    if c.kind.is_video() {
                        "VIDEO".to_string()
                    } else if is_gif_path(&c.path) {
                        "GIF".to_string()
                    } else {
                        "IMAGE".to_string()
                    }
                })
            });
        if let Some(badge) = dims_badge {
            let fsz = 10.0 * scale;
            let tw = self.theme.measure_text(&badge, fsz, true);
            let th = self.theme.line_height(fsz, true);
            let bw = tw + 14.0 * scale;
            let bh = 21.0 * scale;
            if badge_right - bw > title_left_x + 80.0 * scale {
                let rect = Rect::new(
                    badge_right - bw,
                    header_px.center().y - bh * 0.5,
                    bw,
                    bh,
                );
                fill_rounded_rect(&mut pixmap, rect, bh * 0.5, Theme::PILL_BG, None);
                self.draw_text_line(
                    &mut pixmap,
                    &badge,
                    rect.x + (rect.w - tw) * 0.5,
                    rect.y + (rect.h - th) * 0.5,
                    fsz,
                    true,
                    self.theme.text_muted,
                    None,
                );
                badge_right = rect.x - 6.0 * scale;
            }
        }

        if viewer.playlist.len() > 1 {
            let pos_str = format!("{} / {}", viewer.current_idx + 1, viewer.playlist.len());
            let fsz = 10.5 * scale;
            let tw = self.theme.measure_text(&pos_str, fsz, true);
            let th = self.theme.line_height(fsz, true);
            let bw = tw + 14.0 * scale;
            let bh = 21.0 * scale;
            if badge_right - bw > title_left_x + 60.0 * scale {
                let rect = Rect::new(
                    badge_right - bw,
                    header_px.center().y - bh * 0.5,
                    bw,
                    bh,
                );
                fill_rounded_rect(&mut pixmap, rect, bh * 0.5, Theme::ACCENT_SOFT, None);
                stroke_rounded_rect(
                    &mut pixmap,
                    rect,
                    bh * 0.5,
                    0.9 * scale,
                    [99, 179, 255, 90],
                    None,
                );
                self.draw_text_line(
                    &mut pixmap,
                    &pos_str,
                    rect.x + (rect.w - tw) * 0.5,
                    rect.y + (rect.h - th) * 0.5,
                    fsz,
                    true,
                    [198, 228, 255, 255],
                    None,
                );
                badge_right = rect.x - 8.0 * scale;
            }
        }

        let title_raw = current
            .map(|c| c.label.as_str())
            .unwrap_or("Media Viewer");
        let title_fsz = 14.5 * scale;
        let max_title_w = (badge_right - title_left_x).max(40.0 * scale);
        let title_text = self
            .theme
            .truncate_single_line(title_raw, max_title_w, title_fsz, true);
        let title_th = self.theme.line_height(title_fsz, true);
        self.draw_text_line(
            &mut pixmap,
            &title_text,
            title_left_x,
            header_px.center().y - title_th * 0.5,
            title_fsz,
            true,
            self.theme.text_primary,
            None,
        );

        // ── Recessed Dark Media Stage ───────────────────────────────────────
        if let Some(stage_logical) = layout.media_stage_rect {
            let stage_px = scale_rect(stage_logical, scale);
            let stage_r = Theme::MEDIA_STAGE_RADIUS * scale;
            fill_rounded_rect(&mut pixmap, stage_px, stage_r, Theme::MEDIA_STAGE_BG, None);
            stroke_rounded_rect(
                &mut pixmap,
                stage_px,
                stage_r,
                1.0 * scale,
                Theme::MEDIA_STAGE_BORDER,
                None,
            );

            let stage_mask = build_rect_mask(w, h, stage_px);
            let inset_stage = stage_px.inflate(-8.0 * scale);

            if let Some(frame) = media_frame {
                if let Some(src_pm) = rgba_image_to_pixmap(&frame.image) {
                    draw_aspect_fit_rounded_pixmap(
                        &mut pixmap,
                        &src_pm,
                        inset_stage,
                        8.0 * scale,
                        1.0,
                        stage_mask.as_ref(),
                    );
                }

                if frame.is_video && !frame.ffmpeg_available {
                    self.draw_stage_overlay_pill(
                        &mut pixmap,
                        stage_px,
                        "Video preview · Click Open ↗ to play",
                        false,
                        scale,
                    );
                } else if frame.is_video && (viewer.paused || frame.paused) {
                    self.draw_stage_overlay_pill(&mut pixmap, stage_px, "Paused", true, scale);
                }
            } else {
                // Fallback icon/thumbnail while async decode starts
                let mut drew_thumb = false;
                if let Some(cur) = current {
                    if let Some(img) = icons.get(&cur.path, cur.kind, 128) {
                        if let Some(src_pm) = rgba_image_to_pixmap(&img) {
                            let preview_box = Rect::new(
                                stage_px.center().x - 64.0 * scale,
                                stage_px.center().y - 76.0 * scale,
                                128.0 * scale,
                                128.0 * scale,
                            );
                            draw_aspect_fit_rounded_pixmap(
                                &mut pixmap,
                                &src_pm,
                                preview_box,
                                12.0 * scale,
                                0.85,
                                stage_mask.as_ref(),
                            );
                            drew_thumb = true;
                        }
                    }
                }
                let msg = "Loading media…";
                let fsz = 12.5 * scale;
                let tw = self.theme.measure_text(msg, fsz, false);
                let th = self.theme.line_height(fsz, false);
                let ly = if drew_thumb {
                    stage_px.center().y + 66.0 * scale
                } else {
                    stage_px.center().y - th * 0.5
                };
                self.draw_text_line(
                    &mut pixmap,
                    msg,
                    stage_px.center().x - tw * 0.5,
                    ly,
                    fsz,
                    false,
                    self.theme.text_muted,
                    Some(stage_px),
                );
            }

            // Floating `◀` / `▶` stage buttons for playlists
            if let Some(prev_logical) = layout.media_prev_rect {
                let prev_px = scale_rect(prev_logical, scale);
                let hovered = state.hovered_panel_hit == Some(PanelHit::MediaPrev);
                draw_floating_stage_nav_button(&mut pixmap, prev_px, true, hovered, scale);
            }
            if let Some(next_logical) = layout.media_next_rect {
                let next_px = scale_rect(next_logical, scale);
                let hovered = state.hovered_panel_hit == Some(PanelHit::MediaNext);
                draw_floating_stage_nav_button(&mut pixmap, next_px, false, hovered, scale);
            }
        }

        // ── Footer Controls Bar ─────────────────────────────────────────────
        if let Some(footer_logical) = layout.media_footer_rect {
            let footer_px = scale_rect(footer_logical, scale);
            let has_buttons = layout.media_footer_prev_rect.is_some()
                || layout.media_play_pause_rect.is_some()
                || layout.media_toggle_mute_rect.is_some()
                || layout.media_footer_next_rect.is_some();

            if !has_buttons {
                let hint = "Arrow keys · Space · M · Esc";
                let fsz = 11.0 * scale;
                let tw = self.theme.measure_text(hint, fsz, false);
                let th = self.theme.line_height(fsz, false);
                self.draw_text_line(
                    &mut pixmap,
                    hint,
                    footer_px.center().x - tw * 0.5,
                    footer_px.center().y - th * 0.5,
                    fsz,
                    false,
                    self.theme.text_muted,
                    None,
                );
            } else {
                if let Some(r) = layout.media_footer_prev_rect {
                    let hovered = state.hovered_panel_hit == Some(PanelHit::MediaPrev);
                    self.draw_footer_pill(
                        &mut pixmap,
                        scale_rect(r, scale),
                        "Prev",
                        FooterGlyph::Prev,
                        false,
                        hovered,
                        scale,
                    );
                }
                if let Some(r) = layout.media_play_pause_rect {
                    let hovered = state.hovered_panel_hit == Some(PanelHit::MediaPlayPause);
                    let paused = viewer.paused || media_frame.is_some_and(|f| f.paused);
                    self.draw_footer_pill(
                        &mut pixmap,
                        scale_rect(r, scale),
                        if paused { "Play" } else { "Pause" },
                        if paused {
                            FooterGlyph::Play
                        } else {
                            FooterGlyph::Pause
                        },
                        !paused,
                        hovered,
                        scale,
                    );
                }
                if let Some(r) = layout.media_toggle_mute_rect {
                    let hovered = state.hovered_panel_hit == Some(PanelHit::MediaToggleMute);
                    let muted = viewer.muted || media_frame.is_some_and(|f| f.muted);
                    self.draw_footer_pill(
                        &mut pixmap,
                        scale_rect(r, scale),
                        if muted { "Unmute" } else { "Mute" },
                        if muted {
                            FooterGlyph::Muted
                        } else {
                            FooterGlyph::AudioOn
                        },
                        !muted,
                        hovered,
                        scale,
                    );
                }
                if let Some(r) = layout.media_footer_next_rect {
                    let hovered = state.hovered_panel_hit == Some(PanelHit::MediaNext);
                    self.draw_footer_pill(
                        &mut pixmap,
                        scale_rect(r, scale),
                        "Next",
                        FooterGlyph::Next,
                        false,
                        hovered,
                        scale,
                    );
                }
            }
        }

        self.draw_status_banner(&mut pixmap, container_px, state.status_banner.as_deref(), scale);

        pixmap_to_bgra(&pixmap)
    }

    /// Renders the frosted dark-glass hover-enlarge media preview card (for Images, animated GIFs,
    /// and live muted/unmuted Videos) beside the hovered panel item.
    pub fn render_hover_preview(
        &self,
        preview: &HoverPreviewState,
        frame: Option<&MediaFrame>,
        layout: &PreviewLayout,
    ) -> BgraSurface {
        let scale = sanitize_dpi_scale(layout.dpi_scale);
        let w = layout.window_width.clamp(1, MAX_SURFACE_DIM);
        let h = layout.window_height.clamp(1, MAX_SURFACE_DIM);
        let Some(mut pixmap) = Pixmap::new(w, h) else {
            return BgraSurface::empty(1, 1);
        };

        let card_px = scale_rect(layout.card_rect, scale);
        let media_px = scale_rect(layout.media_rect, scale);
        let card_r = Theme::PREVIEW_RADIUS * scale;

        draw_soft_shadow(&mut pixmap, card_px, card_r, scale);
        draw_frosted_glass_card(
            &mut pixmap,
            card_px,
            card_r,
            Theme::PREVIEW_BG,
            Theme::PANEL_TOP_SHEEN,
            Theme::PREVIEW_BORDER,
            scale,
        );

        // Recessed rounded media frame
        let media_r = 10.0 * scale;
        fill_rounded_rect(&mut pixmap, media_px, media_r, Theme::MEDIA_STAGE_BG, None);

        if let Some(f) = frame {
            if let Some(src_pm) = rgba_image_to_pixmap(&f.image) {
                draw_aspect_fit_rounded_pixmap(&mut pixmap, &src_pm, media_px, media_r, 1.0, None);
            }
        } else {
            // Clean loading placeholder
            let msg = if preview.kind.is_video() {
                "Loading video…"
            } else {
                "Loading preview…"
            };
            let fsz = 11.5 * scale;
            let tw = self.theme.measure_text(msg, fsz, false);
            let th = self.theme.line_height(fsz, false);
            self.draw_text_line(
                &mut pixmap,
                msg,
                media_px.center().x - tw * 0.5,
                media_px.center().y - th * 0.5,
                fsz,
                false,
                self.theme.text_muted,
                Some(media_px),
            );
        }

        stroke_rounded_rect(
            &mut pixmap,
            media_px,
            media_r,
            (1.0 * scale).max(1.0),
            [255, 255, 255, 34],
            None,
        );

        // Video status pill badge overlaid cleanly at bottom-right of media_rect
        let is_video = preview.kind.is_video() || frame.is_some_and(|f| f.is_video);
        if is_video {
            let ffmpeg_ok = frame.map(|f| f.ffmpeg_available).unwrap_or(true);
            let muted = preview.muted && frame.map(|f| f.muted).unwrap_or(true);
            let (badge_text, glyph, accent_active) = if !ffmpeg_ok {
                ("Video · Click to open", None, false)
            } else if muted {
                ("Click to unmute", Some(FooterGlyph::Muted), false)
            } else {
                ("Audio on", Some(FooterGlyph::AudioOn), true)
            };

            let fsz = 10.5 * scale;
            let tw = self.theme.measure_text(badge_text, fsz, true);
            let th = self.theme.line_height(fsz, true);
            let icon_space = if glyph.is_some() { 15.0 * scale } else { 0.0 };
            let bw = (tw + icon_space + 16.0 * scale).min((media_px.w - 12.0 * scale).max(0.0));
            let bh = 22.0 * scale;
            if bw > 4.0 * scale {
            let badge_r = Rect::new(
                media_px.right() - bw - 8.0 * scale,
                media_px.bottom() - bh - 8.0 * scale,
                bw,
                bh,
            );
            let (bg, border, fg) = if accent_active {
                ([20, 38, 62, 232], Theme::ACCENT_RING, [206, 234, 255, 255])
            } else {
                ([12, 15, 22, 226], [255, 255, 255, 68], self.theme.text_primary)
            };
            fill_rounded_rect(&mut pixmap, badge_r, bh * 0.5, bg, None);
            stroke_rounded_rect(&mut pixmap, badge_r, bh * 0.5, 1.0 * scale, border, None);

            let mut text_x = badge_r.x + 8.0 * scale;
            if let Some(g) = glyph {
                draw_footer_glyph(
                    &mut pixmap,
                    g,
                    badge_r.x + 13.0 * scale,
                    badge_r.center().y,
                    4.4 * scale,
                    scale,
                    fg,
                );
                text_x = badge_r.x + 22.0 * scale;
            }
            let clipped = self.theme.truncate_single_line(
                badge_text,
                (badge_r.right() - text_x - 6.0 * scale).max(16.0 * scale),
                fsz,
                true,
            );
            self.draw_text_line(
                &mut pixmap,
                &clipped,
                text_x,
                badge_r.y + (badge_r.h - th) * 0.5,
                fsz,
                true,
                fg,
                Some(badge_r),
            );
            }
        }

        // Bottom caption bar: filename on left, source dimensions/type pill on right
        let caption_top = media_px.bottom() + 6.0 * scale;
        let caption_h = (card_px.bottom() - caption_top - 4.0 * scale).max(18.0 * scale);
        let caption_cy = caption_top + caption_h * 0.5;
        let mut name_right = card_px.right() - 10.0 * scale;

        let dim_label = frame
            .filter(|f| f.source_dims.0 > 0 && f.source_dims.1 > 0)
            .map(|f| {
                if f.is_animated && !f.is_video {
                    format!("GIF · {}×{}", f.source_dims.0, f.source_dims.1)
                } else {
                    format!("{}×{}", f.source_dims.0, f.source_dims.1)
                }
            })
            .or_else(|| {
                if is_video {
                    Some("VIDEO".to_string())
                } else if is_gif_path(&preview.path) {
                    Some("GIF".to_string())
                } else {
                    None
                }
            });

        if let Some(dim_str) = dim_label {
            let fsz = 9.8 * scale;
            let tw = self.theme.measure_text(&dim_str, fsz, true);
            let th = self.theme.line_height(fsz, true);
            let bw = tw + 12.0 * scale;
            let bh = 19.0 * scale;
            if name_right - bw > card_px.x + 70.0 * scale {
                let drect = Rect::new(name_right - bw, caption_cy - bh * 0.5, bw, bh);
                fill_rounded_rect(&mut pixmap, drect, bh * 0.5, Theme::PILL_BG, None);
                self.draw_text_line(
                    &mut pixmap,
                    &dim_str,
                    drect.x + (drect.w - tw) * 0.5,
                    drect.y + (drect.h - th) * 0.5,
                    fsz,
                    true,
                    self.theme.text_muted,
                    None,
                );
                name_right = drect.x - 8.0 * scale;
            }
        }

        let name_fsz = 11.5 * scale;
        let name_left = card_px.x + 12.0 * scale;
        let name_text = self.theme.truncate_single_line(
            &preview.label,
            (name_right - name_left).max(32.0 * scale),
            name_fsz,
            true,
        );
        let name_th = self.theme.line_height(name_fsz, true);
        self.draw_text_line(
            &mut pixmap,
            &name_text,
            name_left,
            caption_cy - name_th * 0.5,
            name_fsz,
            true,
            self.theme.text_primary,
            None,
        );

        pixmap_to_bgra(&pixmap)
    }

    /// Renders the expanded in-app File Explorer panel (5-column scrollable grid, `←` `→`
    /// Back/Forward buttons, folder title + count, `Explorer ↗`, clickable breadcrumbs,
    /// icons/thumbnails + video play badges, file sizes).
    fn render_explorer_panel(
        &self,
        _category: &Category,
        explorer: &ExplorerState,
        layout: &PanelLayout,
        state: &UiState,
        icons: &dyn IconProvider,
        dpi_scale: f32,
    ) -> BgraSurface {
        let scale = sanitize_dpi_scale(dpi_scale);
        let w = safe_surface_dim(layout.width, scale);
        let h = safe_surface_dim(layout.height, scale);
        let Some(mut pixmap) = Pixmap::new(w, h) else {
            return BgraSurface::empty(1, 1);
        };

        let container_px = scale_rect(layout.container_rect, scale);
        let panel_radius = Theme::PANEL_RADIUS * scale;

        draw_soft_shadow(&mut pixmap, container_px, panel_radius, scale);
        draw_frosted_glass_card(
            &mut pixmap,
            container_px,
            panel_radius,
            self.theme.panel_bg,
            Theme::PANEL_TOP_SHEEN,
            self.theme.panel_border,
            scale,
        );

        let header_px = scale_rect(layout.header_rect, scale);

        // ── Header Row 1: `←` `→` | Folder Title + Count | `Explorer ↗` ────
        let mut title_left_x = header_px.x;
        let mut title_right_x = header_px.right();
        let row1_center_y = header_px.y + 17.0 * scale;

        if let Some(back_logical) = layout.back_button_rect {
            let back_px = scale_rect(back_logical, scale);
            let enabled = explorer.can_go_back();
            let hovered = enabled && state.hovered_panel_hit == Some(PanelHit::BackButton);
            let (bg, border, fg) = if !enabled {
                (
                    Theme::DISABLED_PILL_BG,
                    Theme::DISABLED_PILL_BORDER,
                    Theme::DISABLED_TEXT,
                )
            } else if hovered {
                (
                    Theme::ACCENT_PILL_HOVER_BG,
                    Theme::ACCENT_RING,
                    self.theme.text_primary,
                )
            } else {
                (Theme::PILL_BG, Theme::PILL_BORDER, self.theme.text_primary)
            };
            let r = back_px.h * 0.5;
            fill_rounded_rect(&mut pixmap, back_px, r, bg, None);
            stroke_rounded_rect(&mut pixmap, back_px, r, 1.0 * scale, border, None);
            draw_left_arrow(
                &mut pixmap,
                back_px.center().x,
                back_px.center().y,
                4.8 * scale,
                scale,
                fg,
            );
            title_left_x = back_px.right() + 10.0 * scale;
        }

        if let Some(fwd_logical) = layout.forward_button_rect {
            let fwd_px = scale_rect(fwd_logical, scale);
            let enabled = explorer.can_go_forward();
            let hovered = enabled && state.hovered_panel_hit == Some(PanelHit::ForwardButton);
            let (bg, border, fg) = if !enabled {
                (
                    Theme::DISABLED_PILL_BG,
                    Theme::DISABLED_PILL_BORDER,
                    Theme::DISABLED_TEXT,
                )
            } else if hovered {
                (
                    Theme::ACCENT_PILL_HOVER_BG,
                    Theme::ACCENT_RING,
                    self.theme.text_primary,
                )
            } else {
                (Theme::PILL_BG, Theme::PILL_BORDER, self.theme.text_primary)
            };
            let r = fwd_px.h * 0.5;
            fill_rounded_rect(&mut pixmap, fwd_px, r, bg, None);
            stroke_rounded_rect(&mut pixmap, fwd_px, r, 1.0 * scale, border, None);
            draw_right_arrow(
                &mut pixmap,
                fwd_px.center().x,
                fwd_px.center().y,
                4.8 * scale,
                scale,
                fg,
            );
            title_left_x = fwd_px.right() + 12.0 * scale;
        }

        if let Some(open_logical) = layout.open_explorer_button_rect {
            let open_px = scale_rect(open_logical, scale);
            let hovered = state.hovered_panel_hit == Some(PanelHit::OpenInExplorerButton);
            let (bg, border, fg) = if hovered {
                (
                    Theme::PILL_HOVER_BG,
                    Theme::PILL_HOVER_BORDER,
                    self.theme.text_primary,
                )
            } else {
                (Theme::PILL_BG, Theme::PILL_BORDER, self.theme.text_muted)
            };
            let r = open_px.h * 0.5;
            fill_rounded_rect(&mut pixmap, open_px, r, bg, None);
            stroke_rounded_rect(&mut pixmap, open_px, r, 1.0 * scale, border, None);

            let lbl = "Explorer";
            let fsz = 11.0 * scale;
            let tw = self.theme.measure_text(lbl, fsz, true);
            let th = self.theme.line_height(fsz, true);
            let text_x = open_px.x + 11.0 * scale;
            self.draw_text_line(
                &mut pixmap,
                lbl,
                text_x,
                open_px.y + (open_px.h - th) * 0.5,
                fsz,
                true,
                fg,
                None,
            );
            draw_external_arrow(
                &mut pixmap,
                (text_x + tw + 10.0 * scale).min(open_px.right() - 12.0 * scale),
                open_px.center().y,
                4.2 * scale,
                scale,
                fg,
            );
            title_right_x = open_px.x - 10.0 * scale;
        }

        let count_str = if explorer.entries.len() == 1 {
            "1 item".to_string()
        } else {
            format!("{} items", explorer.entries.len())
        };
        let count_fsz = 10.5 * scale;
        let count_tw = self.theme.measure_text(&count_str, count_fsz, true);
        let count_th = self.theme.line_height(count_fsz, true);
        let count_w = count_tw + 14.0 * scale;
        let count_h = 20.0 * scale;

        let title_raw = explorer.title();
        let title_fsz = 15.5 * scale;
        let max_title_w = (title_right_x - title_left_x - count_w - 10.0 * scale).max(40.0 * scale);
        let title_text = self
            .theme
            .truncate_single_line(&title_raw, max_title_w, title_fsz, true);
        let title_tw = self.theme.measure_text(&title_text, title_fsz, true);
        let title_th = self.theme.line_height(title_fsz, true);
        self.draw_text_line(
            &mut pixmap,
            &title_text,
            title_left_x,
            row1_center_y - title_th * 0.5,
            title_fsz,
            true,
            self.theme.text_primary,
            None,
        );

        let count_rect = Rect::new(
            title_left_x + title_tw + 8.0 * scale,
            row1_center_y - count_h * 0.5,
            count_w,
            count_h,
        );
        if count_rect.right() <= title_right_x + 2.0 * scale {
            fill_rounded_rect(&mut pixmap, count_rect, count_h * 0.5, Theme::PILL_BG, None);
            self.draw_text_line(
                &mut pixmap,
                &count_str,
                count_rect.x + (count_rect.w - count_tw) * 0.5,
                count_rect.y + (count_rect.h - count_th) * 0.5,
                count_fsz,
                true,
                self.theme.text_muted,
                None,
            );
        }

        // ── Header Row 2: Clickable Breadcrumb Trail ────────────────────────
        let crumb_fsz = 11.0 * scale;
        let crumb_count = layout.breadcrumb_rects.len();
        let mut prev_seg: Option<(Rect, usize)> = None;

        for (pos, (rect_logical, seg_idx, label)) in layout.breadcrumb_rects.iter().enumerate() {
            let pill_px = scale_rect(*rect_logical, scale);

            if let Some((prev_px, prev_idx)) = prev_seg {
                let gap_mid_x = (prev_px.right() + pill_px.x) * 0.5;
                let cy = pill_px.center().y;
                if *seg_idx > prev_idx + 1 {
                    let dots = "…";
                    let dw = self.theme.measure_text(dots, crumb_fsz, false);
                    let dh = self.theme.line_height(crumb_fsz, false);
                    self.draw_text_line(
                        &mut pixmap,
                        dots,
                        gap_mid_x - dw * 0.5,
                        cy - dh * 0.5,
                        crumb_fsz,
                        false,
                        self.theme.text_muted,
                        None,
                    );
                    draw_right_chevron(
                        &mut pixmap,
                        prev_px.right() + 5.0 * scale,
                        cy,
                        3.0 * scale,
                        scale,
                        [168, 176, 194, 170],
                        None,
                    );
                    draw_right_chevron(
                        &mut pixmap,
                        pill_px.x - 5.0 * scale,
                        cy,
                        3.0 * scale,
                        scale,
                        [168, 176, 194, 170],
                        None,
                    );
                } else {
                    draw_right_chevron(
                        &mut pixmap,
                        gap_mid_x,
                        cy,
                        3.2 * scale,
                        scale,
                        [168, 176, 194, 185],
                        None,
                    );
                }
            }

            let is_current = pos + 1 == crumb_count;
            let is_hovered = state.hovered_panel_hit == Some(PanelHit::Breadcrumb(*seg_idx));
            let (bg, border, fg) = if is_hovered {
                (
                    Theme::BREADCRUMB_HOVER_BG,
                    Theme::ACCENT_PILL_BORDER,
                    self.theme.text_primary,
                )
            } else if is_current {
                (
                    Theme::BREADCRUMB_ACTIVE_BG,
                    [99, 179, 255, 76],
                    [224, 238, 255, 255],
                )
            } else {
                (
                    Theme::BREADCRUMB_BG,
                    [255, 255, 255, 22],
                    self.theme.text_muted,
                )
            };

            let r = pill_px.h * 0.5;
            fill_rounded_rect(&mut pixmap, pill_px, r, bg, None);
            stroke_rounded_rect(&mut pixmap, pill_px, r, 1.0 * scale, border, None);

            let semibold = is_current || is_hovered;
            let clipped = self.theme.truncate_single_line(
                label,
                (pill_px.w - 14.0 * scale).max(12.0 * scale),
                crumb_fsz,
                semibold,
            );
            let tw = self.theme.measure_text(&clipped, crumb_fsz, semibold);
            let th = self.theme.line_height(crumb_fsz, semibold);
            self.draw_text_line(
                &mut pixmap,
                &clipped,
                pill_px.x + (pill_px.w - tw) * 0.5,
                pill_px.y + (pill_px.h - th) * 0.5,
                crumb_fsz,
                semibold,
                fg,
                None,
            );

            prev_seg = Some((pill_px, *seg_idx));
        }

        let divider = Rect::new(
            container_px.x + 16.0 * scale,
            header_px.bottom() + 4.0 * scale,
            container_px.w - 32.0 * scale,
            (1.0 * scale).max(1.0),
        );
        fill_rounded_rect(&mut pixmap, divider, 0.0, Theme::PANEL_DIVIDER, None);

        // ── Explorer Viewport ───────────────────────────────────────────────
        let viewport_px = scale_rect(layout.viewport_rect, scale);
        let clip_mask = build_rect_mask(w, h, viewport_px);
        let clip_rect = Some(viewport_px);

        if let Some(err) = explorer.error.as_deref().filter(|s| !s.is_empty()) {
            let err_h = 34.0 * scale;
            let err_rect = Rect::new(
                viewport_px.x + 4.0 * scale,
                viewport_px.y + 8.0 * scale,
                (viewport_px.w - 8.0 * scale).max(40.0 * scale),
                err_h,
            );
            fill_rounded_rect(
                &mut pixmap,
                err_rect,
                10.0 * scale,
                Theme::ERROR_BANNER_BG,
                clip_mask.as_ref(),
            );
            stroke_rounded_rect(
                &mut pixmap,
                err_rect,
                10.0 * scale,
                1.0 * scale,
                Theme::ERROR_BANNER_BORDER,
                clip_mask.as_ref(),
            );
            let fsz = 11.5 * scale;
            let text = self.theme.truncate_single_line(
                err,
                (err_rect.w - 22.0 * scale).max(20.0 * scale),
                fsz,
                false,
            );
            let th = self.theme.line_height(fsz, false);
            self.draw_text_line(
                &mut pixmap,
                &text,
                err_rect.x + 11.0 * scale,
                err_rect.y + (err_rect.h - th) * 0.5,
                fsz,
                false,
                Theme::ERROR_TEXT,
                clip_rect,
            );
        } else if explorer.entries.is_empty() {
            let empty_msg = "This folder is empty";
            let font_sz = 13.0 * scale;
            let tw = self.theme.measure_text(empty_msg, font_sz, false);
            let th = self.theme.line_height(font_sz, false);
            self.draw_text_line(
                &mut pixmap,
                empty_msg,
                viewport_px.x + (viewport_px.w - tw) * 0.5,
                viewport_px.y + (viewport_px.h - th) * 0.5,
                font_sz,
                false,
                self.theme.text_muted,
                clip_rect,
            );
        } else {
            let item_req_px = item_icon_px(scale);
            let icon_draw_size = 46.0 * scale;
            let label_font_sz = 11.0 * scale;
            let label_line_h = self.theme.line_height(label_font_sz, false);
            let meta_font_sz = 9.5 * scale;

            for (idx, entry) in explorer.entries.iter().enumerate() {
                let Some(&item_logical) = layout.item_rects.get(idx) else {
                    continue;
                };
                let item_px = scale_rect(item_logical, scale);
                if item_px.bottom() < viewport_px.y || item_px.y > viewport_px.bottom() {
                    continue;
                }

                let is_hovered = explorer.hovered_idx == Some(idx)
                    || state.hovered_panel_hit == Some(PanelHit::ExplorerEntry(idx));
                let is_focused = explorer.focus_idx == Some(idx);
                let item_r = Theme::ITEM_RADIUS * scale;

                if is_focused {
                    fill_rounded_rect(
                        &mut pixmap,
                        item_px,
                        item_r,
                        Theme::ACCENT_SOFT,
                        clip_mask.as_ref(),
                    );
                    stroke_rounded_rect(
                        &mut pixmap,
                        item_px.inflate(-1.0 * scale),
                        item_r - 1.0 * scale,
                        2.0 * scale,
                        Theme::ACCENT_RING,
                        clip_mask.as_ref(),
                    );
                } else if is_hovered {
                    fill_rounded_rect(
                        &mut pixmap,
                        item_px,
                        item_r,
                        self.theme.item_hover_bg,
                        clip_mask.as_ref(),
                    );
                    stroke_rounded_rect(
                        &mut pixmap,
                        item_px,
                        item_r,
                        1.0 * scale,
                        [255, 255, 255, 36],
                        clip_mask.as_ref(),
                    );
                }

                let icon_rect = Rect::new(
                    item_px.x + (item_px.w - icon_draw_size) * 0.5,
                    item_px.y + 6.0 * scale,
                    icon_draw_size,
                    icon_draw_size,
                );
                let entry_kind = if entry.is_dir {
                    ItemKind::Folder
                } else {
                    entry.kind
                };
                self.draw_visual_for_path(
                    &mut pixmap,
                    &entry.path,
                    entry_kind,
                    &entry.name,
                    icon_rect,
                    icons,
                    item_req_px,
                    Theme::THUMB_ITEM_RADIUS * scale,
                    scale,
                    1.0,
                    clip_mask.as_ref(),
                    clip_rect,
                );

                if entry.is_dir {
                    draw_folder_expand_cue(
                        &mut pixmap,
                        icon_rect,
                        is_hovered || is_focused,
                        scale,
                        clip_mask.as_ref(),
                    );
                } else if matches!(entry_kind, ItemKind::Video) {
                    draw_video_play_badge(
                        &mut pixmap,
                        icon_rect,
                        is_hovered || is_focused,
                        scale,
                        clip_mask.as_ref(),
                    );
                }

                let lines = self.theme.wrap_two_lines(
                    &entry.name,
                    (item_px.w - 10.0 * scale).max(20.0 * scale),
                    label_font_sz,
                    false,
                );
                let text_top = icon_rect.bottom() + 4.0 * scale;
                for (line_i, line) in lines.iter().take(2).enumerate() {
                    let lw = self.theme.measure_text(line, label_font_sz, false);
                    let lx = item_px.x + (item_px.w - lw) * 0.5;
                    let ly = text_top + line_i as f32 * (label_line_h * 0.92);
                    self.draw_text_line(
                        &mut pixmap,
                        line,
                        lx,
                        ly,
                        label_font_sz,
                        false,
                        self.theme.text_primary,
                        clip_rect,
                    );
                }

                let meta = if entry.is_dir {
                    Some("Folder".to_string())
                } else {
                    entry.size_bytes.map(format_file_size)
                };
                if let Some(meta_text) = meta {
                    let mw = self.theme.measure_text(&meta_text, meta_font_sz, false);
                    let mx = item_px.x + (item_px.w - mw) * 0.5;
                    let my = item_px.bottom() - 15.0 * scale;
                    self.draw_text_line(
                        &mut pixmap,
                        &meta_text,
                        mx,
                        my,
                        meta_font_sz,
                        false,
                        [152, 162, 182, 210],
                        clip_rect,
                    );
                }
            }
        }

        if let Some(track) = layout.scrollbar_track_rect() {
            let track_px = scale_rect(track, scale);
            fill_rounded_rect(
                &mut pixmap,
                track_px,
                track_px.w * 0.5,
                Theme::SCROLLBAR_TRACK,
                None,
            );
            if let Some(thumb) = layout.scrollbar_thumb_rect(explorer.scroll_offset) {
                let thumb_px = scale_rect(thumb, scale);
                fill_rounded_rect(
                    &mut pixmap,
                    thumb_px,
                    thumb_px.w * 0.5,
                    Theme::SCROLLBAR_THUMB,
                    None,
                );
            }
        }

        self.draw_status_banner(&mut pixmap, container_px, state.status_banner.as_deref(), scale);

        pixmap_to_bgra(&pixmap)
    }

    /// Renders a full-monitor composite preview (midnight wallpaper backdrop + all bars on
    /// `monitor` + optional open Category/Explorer/Media Viewer panel + optional Hover Preview)
    /// used by `--snapshot` and `--snapshot-demo`.
    pub fn render_composite_preview(
        &self,
        config: &AppConfig,
        monitor: &MonitorInfo,
        state: &UiState,
        icons: &dyn IconProvider,
        media_frame: Option<&MediaFrame>,
        hover_frame: Option<&MediaFrame>,
    ) -> BgraSurface {
        let width = monitor.bounds.width().clamp(1, MAX_SURFACE_DIM as i32) as u32;
        let height = monitor.bounds.height().clamp(1, MAX_SURFACE_DIM as i32) as u32;
        let scale = sanitize_dpi_scale(monitor.dpi_scale());

        let mut backdrop = render_desktop_backdrop(monitor);

        // Select bars belonging to this monitor (fallback to bar 0 if none explicitly match).
        let mut target_bars: Vec<usize> = config
            .bars
            .iter()
            .enumerate()
            .filter(|(_, bar)| match bar.monitor_name.as_deref() {
                None => monitor.is_primary,
                Some(name) => name.eq_ignore_ascii_case(&monitor.name),
            })
            .map(|(i, _)| i)
            .collect();
        if target_bars.is_empty() && !config.bars.is_empty() {
            target_bars.push(0);
        }

        let mut layouts: Vec<(usize, DockLayout)> = Vec::with_capacity(target_bars.len());
        for bar_idx in target_bars {
            let Some(bar) = config.bars.get(bar_idx) else {
                continue;
            };
            let drag = state.dragging_bar.as_ref().filter(|d| d.bar_idx == bar_idx);
            let dock_layout =
                compute_dock_layout(bar, monitor, state.bar_scroll_offset(bar_idx), drag);
            let dock_surf = self.render_dock(bar, &dock_layout, state, bar_idx, icons, scale);
            composite_bgra_over(
                &mut backdrop,
                &dock_surf,
                dock_layout.screen_rect.left.saturating_sub(monitor.bounds.left),
                dock_layout.screen_rect.top.saturating_sub(monitor.bounds.top),
            );
            layouts.push((bar_idx, dock_layout));
        }

        // Determine active `(bar_idx, cat_idx)` for open panel / explorer / media viewer
        let active_target = state
            .mode
            .active_target()
            .or_else(|| {
                state.media_viewer.as_ref().map(|mv| match mv.origin {
                    crate::types::MediaViewerOrigin::Category {
                        bar_idx,
                        category_idx,
                    }
                    | crate::types::MediaViewerOrigin::Explorer {
                        bar_idx,
                        category_idx,
                    } => (bar_idx, category_idx),
                })
            })
            .or_else(|| {
                state
                    .explorer
                    .as_ref()
                    .map(|e| (e.bar_idx, e.category_idx))
            });

        if let Some((active_bar_idx, cat_idx)) = active_target {
            if let Some((_, dock_layout)) = layouts.iter().find(|(i, _)| *i == active_bar_idx) {
                if let Some(bar) = config.bars.get(active_bar_idx) {
                    if let Some(category) = bar.categories.get(cat_idx) {
                        let panel_layout = compute_panel_layout_for_state(
                            category,
                            dock_layout,
                            cat_idx,
                            bar.dock_edge,
                            monitor,
                            state,
                        );
                        let panel_surf = self.render_panel(
                            category,
                            &panel_layout,
                            state,
                            icons,
                            media_frame,
                            scale,
                        );
                        composite_bgra_over(
                            &mut backdrop,
                            &panel_surf,
                            panel_layout.screen_rect.left.saturating_sub(monitor.bounds.left),
                            panel_layout.screen_rect.top.saturating_sub(monitor.bounds.top),
                        );

                        // Optional floating dark-glass hover preview beside the panel
                        if let Some(hp) = state.hover_preview.as_ref() {
                            let media_dims = hover_frame
                                .map(|f| f.source_dims)
                                .filter(|&(mw, mh)| mw > 0 && mh > 0)
                                .unwrap_or((360, 240));
                            let item_rect = if hp.item_screen_rect.w > 1.0
                                && hp.item_screen_rect.h > 1.0
                            {
                                hp.item_screen_rect
                            } else {
                                state
                                    .hovered_item
                                    .and_then(|i| panel_layout.item_screen_rect(i, scale))
                                    .unwrap_or_else(|| panel_layout.container_screen_rect(scale))
                            };
                            let preview_layout = compute_preview_layout(
                                item_rect,
                                panel_layout.screen_rect,
                                media_dims,
                                monitor,
                            );
                            let prev_surf =
                                self.render_hover_preview(hp, hover_frame, &preview_layout);
                            composite_bgra_over(
                                &mut backdrop,
                                &prev_surf,
                                preview_layout
                                    .screen_rect
                                    .left
                                    .saturating_sub(monitor.bounds.left),
                                preview_layout
                                    .screen_rect
                                    .top
                                    .saturating_sub(monitor.bounds.top),
                            );
                        }
                    }
                }
            }
        }

        debug_assert_eq!(backdrop.width, width);
        debug_assert_eq!(backdrop.height, height);
        backdrop
    }

    /// Writes a `BgraSurface` out as a standard straight-RGBA PNG file.
    pub fn save_surface_png(surface: &BgraSurface, path: &Path) -> AppResult<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let rgba = surface.to_straight_rgba();
        let img = image::RgbaImage::from_raw(surface.width, surface.height, rgba)
            .ok_or_else(|| crate::types::AppError::Config("invalid surface dimensions".into()))?;
        img.save(path)
            .map_err(|e| crate::types::AppError::Config(format!("failed to save PNG: {e}")))
    }

    // ── Private drawing helpers ─────────────────────────────────────────────

    fn draw_dock_leading_controls(
        &self,
        pixmap: &mut Pixmap,
        layout: &DockLayout,
        unlocked: bool,
        hovered_handle: bool,
        hovered_lock: bool,
        scale: f32,
    ) {
        let handle_px = scale_rect(layout.drag_handle_rect, scale);
        let handle_r = (handle_px.w.min(handle_px.h) * 0.42).min(12.0 * scale);

        if unlocked {
            let (bg, border, dot_color) = if hovered_handle {
                (Theme::UNLOCKED_HOVER_BG, Theme::UNLOCKED_BORDER, [255, 236, 188, 255])
            } else {
                (Theme::UNLOCKED_BG, Theme::EDIT_BORDER, Theme::EDIT_TEXT)
            };
            fill_rounded_rect(pixmap, handle_px, handle_r, bg, None);
            stroke_rounded_rect(pixmap, handle_px, handle_r, 1.1 * scale, border, None);
            // Crisp 2×3 (`⠿`) tactile drag grip matrix
            draw_six_dot_grip(
                pixmap,
                handle_px.center().x,
                handle_px.center().y,
                layout.is_horizontal,
                scale,
                dot_color,
            );
        } else {
            if hovered_handle {
                fill_rounded_rect(pixmap, handle_px, handle_r, Theme::PILL_HOVER_BG, None);
                stroke_rounded_rect(
                    pixmap,
                    handle_px,
                    handle_r,
                    1.0 * scale,
                    Theme::PILL_HOVER_BORDER,
                    None,
                );
            } else {
                fill_rounded_rect(pixmap, handle_px, handle_r, [255, 255, 255, 10], None);
            }
            let dot_color = if hovered_handle {
                self.theme.text_primary
            } else {
                [198, 206, 224, 185]
            };
            if layout.is_horizontal {
                // Vertical `⋮` 3-dot bar menu handle
                let dot_d = (3.0 * scale).max(2.2);
                let gap = 6.0 * scale;
                let cx = handle_px.center().x;
                let cy = handle_px.center().y;
                for offset in [-1.0f32, 0.0, 1.0] {
                    let r = Rect::new(
                        cx - dot_d * 0.5,
                        cy + offset * gap - dot_d * 0.5,
                        dot_d,
                        dot_d,
                    );
                    fill_rounded_rect(pixmap, r, dot_d * 0.5, dot_color, None);
                }
            } else {
                // Horizontal `⋯` 3-dot bar menu handle
                draw_grip_dots(
                    pixmap,
                    handle_px.center().x,
                    handle_px.center().y,
                    3,
                    scale * 1.15,
                    dot_color,
                    None,
                );
            }
        }

        if let Some(lock_logical) = layout.lock_toggle_rect {
            let lock_px = scale_rect(lock_logical, scale);
            let r = lock_px.h * 0.5;
            let (bg, border, fg) = if hovered_lock {
                (Theme::UNLOCKED_HOVER_BG, Theme::UNLOCKED_BORDER, [255, 245, 218, 255])
            } else {
                (Theme::EDIT_BG, Theme::EDIT_BORDER, Theme::EDIT_TEXT)
            };
            fill_rounded_rect(pixmap, lock_px, r, bg, None);
            stroke_rounded_rect(pixmap, lock_px, r, 1.0 * scale, border, None);

            let lbl = "Lock";
            let fsz = 10.5 * scale;
            let tw = self.theme.measure_text(lbl, fsz, true);
            let th = self.theme.line_height(fsz, true);
            self.draw_text_line(
                pixmap,
                lbl,
                lock_px.x + (lock_px.w - tw) * 0.5,
                lock_px.y + (lock_px.h - th) * 0.5,
                fsz,
                true,
                fg,
                None,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_dock_scroll_button(
        &self,
        pixmap: &mut Pixmap,
        rect_logical: Rect,
        horizontal: bool,
        is_prev: bool,
        enabled: bool,
        hovered: bool,
        scale: f32,
    ) {
        let px = scale_rect(rect_logical, scale);
        let r = (px.w.min(px.h) * 0.44).min(12.0 * scale);
        let (bg, border, fg) = if !enabled {
            (
                Theme::DISABLED_PILL_BG,
                Theme::DISABLED_PILL_BORDER,
                Theme::DISABLED_TEXT,
            )
        } else if hovered {
            (
                Theme::ACCENT_PILL_HOVER_BG,
                Theme::ACCENT_RING,
                self.theme.text_primary,
            )
        } else {
            (Theme::PILL_BG, Theme::PILL_BORDER, self.theme.text_primary)
        };
        fill_rounded_rect(pixmap, px, r, bg, None);
        stroke_rounded_rect(pixmap, px, r, 1.0 * scale, border, None);

        let cx = px.center().x;
        let cy = px.center().y;
        let sz = 4.6 * scale;
        if horizontal {
            if is_prev {
                draw_left_chevron(pixmap, cx, cy, sz, scale, fg, None);
            } else {
                draw_right_chevron(pixmap, cx, cy, sz, scale, fg, None);
            }
        } else if is_prev {
            draw_up_chevron(pixmap, cx, cy, sz, scale, fg, None);
        } else {
            draw_down_chevron(pixmap, cx, cy, sz, scale, fg, None);
        }
    }

    fn draw_drag_hint_pill(
        &self,
        pixmap: &mut Pixmap,
        hint_logical: Rect,
        label: &str,
        scale: f32,
    ) {
        if label.is_empty() {
            return;
        }
        let max_px = scale_rect(hint_logical, scale);
        let fsz = 10.5 * scale;
        let clipped = self.theme.truncate_single_line(
            label,
            (max_px.w - 18.0 * scale).max(40.0 * scale),
            fsz,
            true,
        );
        let tw = self.theme.measure_text(&clipped, fsz, true);
        let th = self.theme.line_height(fsz, true);
        let pill_w = (tw + 20.0 * scale).min(max_px.w);
        let pill_rect = Rect::new(
            max_px.center().x - pill_w * 0.5,
            max_px.y,
            pill_w,
            max_px.h,
        );
        let r = pill_rect.h * 0.5;
        fill_rounded_rect(pixmap, pill_rect, r, Theme::HINT_PILL_BG, None);
        stroke_rounded_rect(
            pixmap,
            pill_rect,
            r,
            1.1 * scale,
            Theme::HINT_PILL_BORDER,
            None,
        );
        self.draw_text_line(
            pixmap,
            &clipped,
            pill_rect.x + (pill_rect.w - tw) * 0.5,
            pill_rect.y + (pill_rect.h - th) * 0.5,
            fsz,
            true,
            [216, 236, 255, 255],
            None,
        );
    }

    fn draw_stage_overlay_pill(
        &self,
        pixmap: &mut Pixmap,
        stage_px: Rect,
        text: &str,
        accent: bool,
        scale: f32,
    ) {
        let fsz = 11.0 * scale;
        let tw = self.theme.measure_text(text, fsz, true);
        let th = self.theme.line_height(fsz, true);
        let bw = (tw + 22.0 * scale).min((stage_px.w - 24.0 * scale).max(0.0));
        if bw <= 4.0 * scale {
            return;
        }
        let bh = 26.0 * scale;
        let rect = Rect::new(
            stage_px.center().x - bw * 0.5,
            stage_px.bottom() - bh - 12.0 * scale,
            bw,
            bh,
        );
        fill_rounded_rect(
            pixmap,
            rect,
            bh * 0.5,
            [12, 15, 22, 224],
            None,
        );
        stroke_rounded_rect(
            pixmap,
            rect,
            bh * 0.5,
            1.0 * scale,
            if accent {
                Theme::ACCENT_RING
            } else {
                [255, 255, 255, 58]
            },
            None,
        );
        self.draw_text_line(
            pixmap,
            text,
            rect.x + (rect.w - tw) * 0.5,
            rect.y + (rect.h - th) * 0.5,
            fsz,
            true,
            self.theme.text_primary,
            Some(rect),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_footer_pill(
        &self,
        pixmap: &mut Pixmap,
        px: Rect,
        label: &str,
        glyph: FooterGlyph,
        active: bool,
        hovered: bool,
        scale: f32,
    ) {
        let (bg, border, fg) = if hovered {
            (
                Theme::ACCENT_PILL_HOVER_BG,
                Theme::ACCENT_RING,
                self.theme.text_primary,
            )
        } else if active {
            (
                Theme::ACCENT_PILL_BG,
                Theme::ACCENT_PILL_BORDER,
                [206, 232, 255, 255],
            )
        } else {
            (Theme::PILL_BG, Theme::PILL_BORDER, self.theme.text_primary)
        };
        let r = px.h * 0.5;
        fill_rounded_rect(pixmap, px, r, bg, None);
        stroke_rounded_rect(pixmap, px, r, 1.0 * scale, border, None);

        let fsz = 11.2 * scale;
        let tw = self.theme.measure_text(label, fsz, true);
        let th = self.theme.line_height(fsz, true);
        let icon_w = 12.0 * scale;
        let gap = 5.0 * scale;
        let group_w = icon_w + gap + tw;
        let start_x = px.x + (px.w - group_w) * 0.5;

        if matches!(glyph, FooterGlyph::Next) {
            self.draw_text_line(
                pixmap,
                label,
                start_x,
                px.y + (px.h - th) * 0.5,
                fsz,
                true,
                fg,
                None,
            );
            draw_footer_glyph(
                pixmap,
                glyph,
                start_x + tw + gap + icon_w * 0.5,
                px.center().y,
                4.2 * scale,
                scale,
                fg,
            );
        } else {
            draw_footer_glyph(
                pixmap,
                glyph,
                start_x + icon_w * 0.5,
                px.center().y,
                4.4 * scale,
                scale,
                fg,
            );
            self.draw_text_line(
                pixmap,
                label,
                start_x + icon_w + gap,
                px.y + (px.h - th) * 0.5,
                fsz,
                true,
                fg,
                None,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_tile_preview_grid(
        &self,
        pixmap: &mut Pixmap,
        category: &Category,
        preview_px: Rect,
        icons: &dyn IconProvider,
        icon_req_px: u32,
        scale: f32,
        opacity: f32,
        clip_mask: Option<&Mask>,
        clip_rect: Option<Rect>,
    ) {
        let pad = 10.0 * scale;
        let gap = 6.0 * scale;
        let cell = ((preview_px.w - pad * 2.0 - gap) * 0.5).max(8.0);

        if category.items.is_empty() {
            for i in 0..4 {
                let r = i / 2;
                let c = i % 2;
                let slot = Rect::new(
                    preview_px.x + pad + c as f32 * (cell + gap),
                    preview_px.y + pad + r as f32 * (cell + gap),
                    cell,
                    cell,
                );
                fill_rounded_rect(
                    pixmap,
                    slot,
                    Theme::THUMB_MINI_RADIUS * scale,
                    [255, 255, 255, 14],
                    clip_mask,
                );
            }
            return;
        }

        for (i, item) in category.items.iter().take(4).enumerate() {
            let row = i / 2;
            let col = i % 2;
            let slot = Rect::new(
                preview_px.x + pad + col as f32 * (cell + gap),
                preview_px.y + pad + row as f32 * (cell + gap),
                cell,
                cell,
            );
            self.draw_item_visual(
                pixmap,
                item,
                slot,
                icons,
                icon_req_px,
                Theme::THUMB_MINI_RADIUS * scale,
                scale,
                opacity,
                clip_mask,
                clip_rect,
            );
            if matches!(item.kind, ItemKind::Video) {
                draw_mini_video_cue(pixmap, slot, scale, clip_mask);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_add_category_button(
        &self,
        pixmap: &mut Pixmap,
        add_logical: Rect,
        compact_only: bool,
        hovered: bool,
        scale: f32,
    ) {
        let add_px = scale_rect(add_logical, scale);
        let lift_y = if hovered && !compact_only {
            -1.5 * scale
        } else {
            0.0
        };

        let is_tall = !compact_only && add_logical.h > add_logical.w * 1.25;

        let pill = if compact_only {
            add_px
        } else if is_tall {
            Rect::new(
                add_px.x + 3.0 * scale,
                add_px.y + 4.0 * scale + lift_y,
                (add_px.w - 6.0 * scale).max(16.0 * scale),
                TILE_PREVIEW_SIZE * scale,
            )
        } else {
            Rect::new(
                add_px.x + 4.0 * scale,
                add_px.y + 4.0 * scale,
                (add_px.w - 8.0 * scale).max(24.0 * scale),
                (add_px.h - 8.0 * scale).max(24.0 * scale),
            )
        };

        let radius = if compact_only {
            14.0 * scale
        } else if is_tall {
            18.0 * scale
        } else {
            16.0 * scale
        };

        if hovered {
            let halo = pill.inflate(3.0 * scale);
            fill_rounded_rect(
                pixmap,
                halo,
                radius + 2.0 * scale,
                [99, 179, 255, 28],
                None,
            );
        }

        let (bg, border, border_w, glyph_fg) = if hovered {
            (
                Theme::ADD_CAT_HOVER_BG,
                Theme::ADD_CAT_HOVER_BORDER,
                1.5 * scale,
                self.theme.text_primary,
            )
        } else {
            (
                Theme::ADD_CAT_BG,
                Theme::ADD_CAT_BORDER,
                1.0 * scale,
                [214, 224, 240, 220],
            )
        };

        fill_rounded_rect(pixmap, pill, radius, bg, None);
        draw_vertical_sheen(
            pixmap,
            pill,
            radius,
            [255, 255, 255, if hovered { 24 } else { 12 }],
            None,
        );
        stroke_rounded_rect(pixmap, pill, radius, border_w, border, None);

        if is_tall || compact_only {
            let cx = pill.center().x;
            let cy = pill.center().y;
            let arm = (if compact_only { 7.0 } else { 8.5 }) * scale;
            let thick = (2.1 * scale).max(1.5);
            fill_rounded_rect(
                pixmap,
                Rect::new(cx - arm, cy - thick * 0.5, arm * 2.0, thick),
                thick * 0.5,
                glyph_fg,
                None,
            );
            fill_rounded_rect(
                pixmap,
                Rect::new(cx - thick * 0.5, cy - arm, thick, arm * 2.0),
                thick * 0.5,
                glyph_fg,
                None,
            );

            if is_tall {
                let label = "New";
                let label_fsz = 11.5 * scale;
                let label_semibold = hovered;
                let lw = self.theme.measure_text(label, label_fsz, label_semibold);
                let lx = add_px.x + (add_px.w - lw) * 0.5;
                let ly = pill.bottom() + 5.0 * scale - lift_y * 0.35;
                let lcolor = if hovered {
                    self.theme.text_primary
                } else {
                    self.theme.text_muted
                };
                self.draw_text_line_shadowed(
                    pixmap,
                    label,
                    lx,
                    ly,
                    label_fsz,
                    label_semibold,
                    lcolor,
                    scale,
                    None,
                );
            }
        } else {
            let label = "New";
            let label_fsz = 11.5 * scale;
            let lw = self.theme.measure_text(label, label_fsz, hovered);
            let lh = self.theme.line_height(label_fsz, hovered);
            let arm = 5.5 * scale;
            let thick = (1.9 * scale).max(1.4);
            let gap = 6.0 * scale;
            let group_w = arm * 2.0 + gap + lw;
            let start_x = pill.x + (pill.w - group_w) * 0.5;
            let cx = start_x + arm;
            let cy = pill.center().y;
            fill_rounded_rect(
                pixmap,
                Rect::new(cx - arm, cy - thick * 0.5, arm * 2.0, thick),
                thick * 0.5,
                glyph_fg,
                None,
            );
            fill_rounded_rect(
                pixmap,
                Rect::new(cx - thick * 0.5, cy - arm, thick, arm * 2.0),
                thick * 0.5,
                glyph_fg,
                None,
            );
            self.draw_text_line(
                pixmap,
                label,
                start_x + arm * 2.0 + gap,
                pill.y + (pill.h - lh) * 0.5,
                label_fsz,
                hovered,
                glyph_fg,
                None,
            );
        }
    }

    fn draw_status_banner(
        &self,
        pixmap: &mut Pixmap,
        container_px: Rect,
        status_banner: Option<&str>,
        scale: f32,
    ) {
        if let Some(banner) = status_banner.filter(|s| !s.is_empty()) {
            let font_sz = 11.5 * scale;
            let max_w = container_px.w - 40.0 * scale;
            let text = self.theme.truncate_single_line(banner, max_w, font_sz, false);
            let tw = self.theme.measure_text(&text, font_sz, false);
            let th = self.theme.line_height(font_sz, false);
            let bw = tw + 22.0 * scale;
            let bh = 24.0 * scale;
            let brect = Rect::new(
                container_px.center().x - bw * 0.5,
                container_px.bottom() - bh - 6.0 * scale,
                bw,
                bh,
            );
            fill_rounded_rect(pixmap, brect, bh * 0.5, [15, 18, 26, 240], None);
            stroke_rounded_rect(
                pixmap,
                brect,
                bh * 0.5,
                1.0 * scale,
                Theme::ACCENT_RING,
                None,
            );
            self.draw_text_line(
                pixmap,
                &text,
                brect.x + 11.0 * scale,
                brect.y + (brect.h - th) * 0.5,
                font_sz,
                false,
                self.theme.text_primary,
                None,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_item_visual(
        &self,
        pixmap: &mut Pixmap,
        item: &TileItem,
        dst: Rect,
        icons: &dyn IconProvider,
        req_px: u32,
        thumb_radius: f32,
        scale: f32,
        opacity: f32,
        clip_mask: Option<&Mask>,
        clip_rect: Option<Rect>,
    ) {
        self.draw_visual_for_path(
            pixmap,
            &item.path,
            item.kind,
            &item.label,
            dst,
            icons,
            req_px,
            thumb_radius,
            scale,
            opacity,
            clip_mask,
            clip_rect,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_visual_for_path(
        &self,
        pixmap: &mut Pixmap,
        path: &Path,
        kind: ItemKind,
        label: &str,
        dst: Rect,
        icons: &dyn IconProvider,
        req_px: u32,
        thumb_radius: f32,
        scale: f32,
        opacity: f32,
        clip_mask: Option<&Mask>,
        clip_rect: Option<Rect>,
    ) {
        if let Some(img) = icons.get(path, kind, req_px) {
            if let Some(src_pm) = rgba_image_to_pixmap(&img) {
                if matches!(kind, ItemKind::Image | ItemKind::Video) {
                    draw_rounded_image(
                        pixmap,
                        &src_pm,
                        dst,
                        thumb_radius,
                        opacity,
                        clip_mask,
                    );
                    stroke_rounded_rect(
                        pixmap,
                        dst,
                        thumb_radius,
                        (1.0 * scale).max(1.0),
                        [
                            255,
                            255,
                            255,
                            (56.0 * sanitize_opacity(opacity)).round().clamp(0.0, 255.0) as u8,
                        ],
                        clip_mask,
                    );
                } else {
                    draw_aspect_fit_pixmap(pixmap, &src_pm, dst, opacity, clip_mask);
                }
                return;
            }
        }

        let is_missing = !matches!(kind, ItemKind::ShellSpecial)
            && !path.as_os_str().is_empty()
            && path.try_exists().ok() == Some(false);
        self.draw_fallback_badge(
            pixmap,
            kind,
            label,
            dst,
            thumb_radius,
            scale,
            opacity * if is_missing { 0.72 } else { 1.0 },
            is_missing,
            clip_mask,
            clip_rect,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_fallback_badge(
        &self,
        pixmap: &mut Pixmap,
        kind: ItemKind,
        label: &str,
        dst: Rect,
        radius: f32,
        scale: f32,
        opacity: f32,
        is_missing: bool,
        clip_mask: Option<&Mask>,
        clip_rect: Option<Rect>,
    ) {
        if !rect_is_drawable(dst) {
            return;
        }
        let scale = sanitize_dpi_scale(scale);
        let opacity = sanitize_opacity(opacity);
        let a = |v: u8| -> u8 { ((v as f32) * opacity).round().clamp(0.0, 255.0) as u8 };

        match kind {
            ItemKind::Folder => {
                let tab = Rect::new(
                    dst.x + dst.w * 0.08,
                    dst.y + dst.h * 0.16,
                    dst.w * 0.42,
                    dst.h * 0.24,
                );
                let body = Rect::new(
                    dst.x + dst.w * 0.06,
                    dst.y + dst.h * 0.26,
                    dst.w * 0.88,
                    dst.h * 0.62,
                );
                fill_rounded_rect(pixmap, tab, dst.w * 0.12, [224, 164, 52, a(240)], clip_mask);
                fill_rounded_rect(
                    pixmap,
                    body,
                    dst.w * 0.14,
                    [247, 198, 84, a(248)],
                    clip_mask,
                );
                draw_vertical_sheen(
                    pixmap,
                    body,
                    dst.w * 0.14,
                    [255, 255, 255, a(70)],
                    clip_mask,
                );
            }
            ItemKind::Image => {
                fill_rounded_rect(pixmap, dst, radius, [62, 74, 114, a(235)], clip_mask);
                draw_vertical_sheen(pixmap, dst, radius, [130, 168, 255, a(55)], clip_mask);
                let sun_r = dst.w * 0.12;
                let sun = Rect::new(
                    dst.x + dst.w * 0.62,
                    dst.y + dst.h * 0.20,
                    sun_r * 2.0,
                    sun_r * 2.0,
                );
                fill_rounded_rect(pixmap, sun, sun_r, [255, 224, 140, a(230)], clip_mask);
                let mut pb = PathBuilder::new();
                pb.move_to(dst.x + dst.w * 0.14, dst.bottom() - dst.h * 0.16);
                pb.line_to(dst.x + dst.w * 0.42, dst.y + dst.h * 0.46);
                pb.line_to(dst.x + dst.w * 0.62, dst.y + dst.h * 0.68);
                pb.line_to(dst.x + dst.w * 0.76, dst.y + dst.h * 0.54);
                pb.line_to(dst.x + dst.w * 0.88, dst.bottom() - dst.h * 0.16);
                pb.close();
                if let Some(path) = pb.finish() {
                    let mut paint = Paint::default();
                    paint.set_color(color_to_skia([168, 206, 255, a(215)]));
                    paint.anti_alias = true;
                    pixmap.fill_path(
                        &path,
                        &paint,
                        FillRule::Winding,
                        Transform::identity(),
                        clip_mask,
                    );
                }
                stroke_rounded_rect(
                    pixmap,
                    dst,
                    radius,
                    (1.0 * scale).max(1.0),
                    [255, 255, 255, a(52)],
                    clip_mask,
                );
            }
            ItemKind::Video => {
                // Sleek midnight-violet video card with crisp centered play triangle
                fill_rounded_rect(pixmap, dst, radius, [48, 54, 88, a(238)], clip_mask);
                draw_vertical_sheen(pixmap, dst, radius, [132, 168, 255, a(54)], clip_mask);
                let circle_d = dst.w * 0.48;
                let circle = Rect::new(
                    dst.center().x - circle_d * 0.5,
                    dst.center().y - circle_d * 0.5,
                    circle_d,
                    circle_d,
                );
                fill_rounded_rect(
                    pixmap,
                    circle,
                    circle_d * 0.5,
                    [16, 20, 32, a(196)],
                    clip_mask,
                );
                draw_play_triangle(
                    pixmap,
                    circle.center().x + circle_d * 0.05,
                    circle.center().y,
                    circle_d * 0.24,
                    [242, 246, 255, a(242)],
                    clip_mask,
                );
                stroke_rounded_rect(
                    pixmap,
                    dst,
                    radius,
                    (1.0 * scale).max(1.0),
                    [255, 255, 255, a(60)],
                    clip_mask,
                );
            }
            ItemKind::Url => {
                fill_rounded_rect(pixmap, dst, radius, [42, 118, 178, a(235)], clip_mask);
                draw_vertical_sheen(pixmap, dst, radius, [255, 255, 255, a(52)], clip_mask);
                let ring = dst.inflate(-dst.w * 0.24);
                stroke_rounded_rect(
                    pixmap,
                    ring,
                    ring.w * 0.5,
                    (1.6 * scale).max(1.2),
                    [236, 248, 255, a(235)],
                    clip_mask,
                );
                let eq = Rect::new(
                    ring.x,
                    ring.center().y - 0.8 * scale,
                    ring.w,
                    (1.6 * scale).max(1.2),
                );
                fill_rounded_rect(pixmap, eq, 0.0, [236, 248, 255, a(220)], clip_mask);
            }
            ItemKind::ShellSpecial => {
                fill_rounded_rect(pixmap, dst, radius, [74, 88, 108, a(230)], clip_mask);
                draw_vertical_sheen(pixmap, dst, radius, [255, 255, 255, a(48)], clip_mask);
                let bin = Rect::new(
                    dst.x + dst.w * 0.26,
                    dst.y + dst.h * 0.28,
                    dst.w * 0.48,
                    dst.h * 0.50,
                );
                stroke_rounded_rect(
                    pixmap,
                    bin,
                    dst.w * 0.08,
                    (1.5 * scale).max(1.2),
                    [228, 236, 248, a(225)],
                    clip_mask,
                );
            }
            ItemKind::App | ItemKind::File => {
                let (bg, border) = if matches!(kind, ItemKind::App) {
                    ([64, 104, 176, a(235)], [140, 192, 255, a(95)])
                } else {
                    ([78, 86, 104, a(232)], [255, 255, 255, a(58)])
                };
                fill_rounded_rect(pixmap, dst, radius, bg, clip_mask);
                draw_vertical_sheen(pixmap, dst, radius, [255, 255, 255, a(54)], clip_mask);
                stroke_rounded_rect(
                    pixmap,
                    dst,
                    radius,
                    (1.0 * scale).max(1.0),
                    border,
                    clip_mask,
                );

                if let Some(ch) = label.chars().find(|c| c.is_alphanumeric()) {
                    let s = ch.to_uppercase().to_string();
                    let fsz = (dst.h * 0.44).clamp(11.0, 26.0);
                    let tw = self.theme.measure_text(&s, fsz, true);
                    let th = self.theme.line_height(fsz, true);
                    self.draw_text_line(
                        pixmap,
                        &s,
                        dst.x + (dst.w - tw) * 0.5,
                        dst.y + (dst.h - th) * 0.5,
                        fsz,
                        true,
                        [246, 249, 255, a(240)],
                        clip_rect,
                    );
                }
            }
        }

        if is_missing {
            let max_dot = (10.0 * scale).max(6.0);
            let dot_sz = (dst.w * 0.24).clamp(6.0, max_dot);
            let dot = Rect::new(
                dst.right() - dot_sz * 0.85,
                dst.y - dot_sz * 0.15,
                dot_sz,
                dot_sz,
            );
            fill_rounded_rect(pixmap, dot, dot_sz * 0.5, Theme::MISSING_DOT_BG, clip_mask);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_squircle_overflow_badge(
        &self,
        pixmap: &mut Pixmap,
        preview_px: Rect,
        text: &str,
        scale: f32,
        clip_mask: Option<&Mask>,
        clip_rect: Option<Rect>,
    ) {
        let font_sz = 9.5 * scale;
        let tw = self.theme.measure_text(text, font_sz, true);
        let th = self.theme.line_height(font_sz, true);
        let bw = (tw + 8.0 * scale).max(18.0 * scale);
        let bh = 14.5 * scale;
        let badge = Rect::new(
            preview_px.right() - bw - 4.0 * scale,
            preview_px.bottom() - bh - 4.0 * scale,
            bw,
            bh,
        );
        fill_rounded_rect(pixmap, badge, bh * 0.5, Theme::COUNT_BADGE_BG, clip_mask);
        stroke_rounded_rect(
            pixmap,
            badge,
            bh * 0.5,
            0.8 * scale,
            [255, 255, 255, 42],
            clip_mask,
        );
        self.draw_text_line(
            pixmap,
            text,
            badge.x + (badge.w - tw) * 0.5,
            badge.y + (badge.h - th) * 0.5,
            font_sz,
            true,
            self.theme.text_primary,
            clip_rect,
        );
    }

    fn draw_drop_plus_badge(
        &self,
        pixmap: &mut Pixmap,
        preview_px: Rect,
        scale: f32,
        clip_mask: Option<&Mask>,
    ) {
        let sz = 18.0 * scale;
        let badge = Rect::new(
            preview_px.right() - sz * 0.72,
            preview_px.y - sz * 0.28,
            sz,
            sz,
        );
        fill_rounded_rect(pixmap, badge, sz * 0.5, self.theme.accent, clip_mask);
        let cx = badge.center().x;
        let cy = badge.center().y;
        let arm = 4.5 * scale;
        let thick = (2.0 * scale).max(1.5);
        fill_rounded_rect(
            pixmap,
            Rect::new(cx - arm, cy - thick * 0.5, arm * 2.0, thick),
            thick * 0.5,
            [14, 18, 26, 255],
            clip_mask,
        );
        fill_rounded_rect(
            pixmap,
            Rect::new(cx - thick * 0.5, cy - arm, thick, arm * 2.0),
            thick * 0.5,
            [14, 18, 26, 255],
            clip_mask,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_line_shadowed(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        y: f32,
        size_px: f32,
        semibold: bool,
        color: Color,
        scale: f32,
        clip_rect: Option<Rect>,
    ) {
        self.draw_text_line(
            pixmap,
            text,
            x,
            y + 1.0 * scale,
            size_px,
            semibold,
            Theme::TEXT_SHADOW,
            clip_rect,
        );
        self.draw_text_line(pixmap, text, x, y, size_px, semibold, color, clip_rect);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_line(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        x: f32,
        y: f32,
        size_px: f32,
        semibold: bool,
        color: Color,
        clip_rect: Option<Rect>,
    ) {
        if !x.is_finite() || !y.is_finite() || !size_px.is_finite() || size_px <= 0.0 {
            return;
        }
        let (_, _, glyphs) = self.theme.rasterize_line(text, size_px, semibold);
        if glyphs.is_empty() {
            return;
        }

        let Ok(pm_w) = i32::try_from(pixmap.width()) else {
            return;
        };
        let Ok(pm_h) = i32::try_from(pixmap.height()) else {
            return;
        };
        if pm_w <= 0 || pm_h <= 0 {
            return;
        }
        let (clip_min_x, clip_min_y, clip_max_x, clip_max_y) = match clip_rect {
            Some(c) => {
                if !c.x.is_finite() || !c.y.is_finite() || !c.w.is_finite() || !c.h.is_finite() {
                    return;
                }
                (
                    (c.x.floor() as i32).max(0),
                    (c.y.floor() as i32).max(0),
                    (c.right().ceil() as i32).min(pm_w),
                    (c.bottom().ceil() as i32).min(pm_h),
                )
            }
            None => (0, 0, pm_w, pm_h),
        };
        if clip_min_x >= clip_max_x || clip_min_y >= clip_max_y {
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
                let Ok(gy_i32) = i32::try_from(gy) else {
                    break;
                };
                let py = base_y.saturating_add(gy_i32);
                if py < clip_min_y || py >= clip_max_y {
                    continue;
                }
                let Some(row_off) = gy.checked_mul(g.width) else {
                    continue;
                };
                for gx in 0..g.width {
                    let Ok(gx_i32) = i32::try_from(gx) else {
                        break;
                    };
                    let px = base_x.saturating_add(gx_i32);
                    if px < clip_min_x || px >= clip_max_x {
                        continue;
                    }
                    let Some(bit_idx) = row_off.checked_add(gx) else {
                        continue;
                    };
                    let Some(&cov_u8) = g.bitmap.get(bit_idx) else {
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
                    if idx + 4 > data.len() {
                        continue;
                    }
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
}

#[derive(Clone, Copy)]
enum FooterGlyph {
    Prev,
    Next,
    Play,
    Pause,
    Muted,
    AudioOn,
}

// ── Geometry, Surface & Compositing Utilities ───────────────────────────────

fn scale_rect(r: Rect, scale: f32) -> Rect {
    Rect::new(r.x * scale, r.y * scale, r.w * scale, r.h * scale)
}

fn color_to_skia(c: Color) -> SkiaColor {
    SkiaColor::from_rgba8(c[0], c[1], c[2], c[3])
}

/// Converts a `tiny_skia::Pixmap` (premultiplied RGBA) into a Win32-ready premultiplied `BgraSurface`.
pub fn pixmap_to_bgra(pixmap: &Pixmap) -> BgraSurface {
    let w = pixmap.width();
    let h = pixmap.height();
    let src = pixmap.data();
    let mut pixels = vec![0u8; src.len()];
    for (s, d) in src.chunks_exact(4).zip(pixels.chunks_exact_mut(4)) {
        d[0] = s[2];
        d[1] = s[1];
        d[2] = s[0];
        d[3] = s[3];
    }
    BgraSurface {
        width: w,
        height: h,
        pixels,
    }
}

/// Alpha-composites premultiplied BGRA `src` over premultiplied BGRA `dst` at `(dst_x, dst_y)`.
pub fn composite_bgra_over(dst: &mut BgraSurface, src: &BgraSurface, dst_x: i32, dst_y: i32) {
    let (Ok(dw), Ok(dh), Ok(sw), Ok(sh)) = (
        i32::try_from(dst.width),
        i32::try_from(dst.height),
        i32::try_from(src.width),
        i32::try_from(src.height),
    ) else {
        return;
    };
    if dw <= 0 || dh <= 0 || sw <= 0 || sh <= 0 {
        return;
    }

    for sy in 0..sh {
        let Some(dy) = dst_y.checked_add(sy) else {
            continue;
        };
        if dy < 0 || dy >= dh {
            continue;
        }
        let Some(s_row) = (sy as usize).checked_mul(sw as usize) else {
            continue;
        };
        let Some(d_row) = (dy as usize).checked_mul(dw as usize) else {
            continue;
        };
        for sx in 0..sw {
            let Some(dx) = dst_x.checked_add(sx) else {
                continue;
            };
            if dx < 0 || dx >= dw {
                continue;
            }
            let Some(s_idx) = s_row.checked_add(sx as usize).and_then(|n| n.checked_mul(4)) else {
                continue;
            };
            if s_idx.checked_add(4).is_none_or(|end| end > src.pixels.len()) {
                continue;
            }
            let sa = src.pixels[s_idx + 3] as u32;
            if sa == 0 {
                continue;
            }
            let Some(d_idx) = d_row.checked_add(dx as usize).and_then(|n| n.checked_mul(4)) else {
                continue;
            };
            if d_idx.checked_add(4).is_none_or(|end| end > dst.pixels.len()) {
                continue;
            }
            if sa == 255 {
                dst.pixels[d_idx..d_idx + 4].copy_from_slice(&src.pixels[s_idx..s_idx + 4]);
                continue;
            }
            let inv_a = 255 - sa;
            for ch in 0..4 {
                let sv = src.pixels[s_idx + ch] as u32;
                let dv = dst.pixels[d_idx + ch] as u32;
                dst.pixels[d_idx + ch] = (sv + (dv * inv_a + 127) / 255).min(255) as u8;
            }
        }
    }
}

fn rgba_image_to_pixmap(img: &RgbaImage) -> Option<Pixmap> {
    if img.width == 0 || img.height == 0 {
        return None;
    }
    let expected = (img.width as usize)
        .checked_mul(img.height as usize)
        .and_then(|n| n.checked_mul(4))?;
    if expected == 0 || img.pixels.len() < expected {
        return None;
    }
    let mut pm = Pixmap::new(img.width, img.height)?;
    let dst = pm.data_mut();
    for (s, d) in img.pixels[..expected]
        .chunks_exact(4)
        .zip(dst.chunks_exact_mut(4))
    {
        let a = s[3] as u32;
        if a == 255 {
            d.copy_from_slice(s);
        } else if a == 0 {
            d.copy_from_slice(&[0, 0, 0, 0]);
        } else {
            d[0] = ((s[0] as u32 * a + 127) / 255) as u8;
            d[1] = ((s[1] as u32 * a + 127) / 255) as u8;
            d[2] = ((s[2] as u32 * a + 127) / 255) as u8;
            d[3] = a as u8;
        }
    }
    Some(pm)
}

fn draw_aspect_fit_pixmap(
    dst_pm: &mut Pixmap,
    src_pm: &Pixmap,
    dst: Rect,
    opacity: f32,
    clip_mask: Option<&Mask>,
) {
    let sw = src_pm.width() as f32;
    let sh = src_pm.height() as f32;
    if sw <= 0.0 || sh <= 0.0 || !rect_is_drawable(dst) {
        return;
    }
    let s = (dst.w / sw).min(dst.h / sh);
    if !s.is_finite() || s <= 0.0 {
        return;
    }
    let draw_w = sw * s;
    let draw_h = sh * s;
    let ox = dst.x + (dst.w - draw_w) * 0.5;
    let oy = dst.y + (dst.h - draw_h) * 0.5;

    let paint = PixmapPaint {
        opacity: sanitize_opacity(opacity),
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Bilinear,
    };
    let ts = Transform::from_scale(s, s).post_translate(ox, oy);
    dst_pm.draw_pixmap(0, 0, src_pm.as_ref(), &paint, ts, clip_mask);
}

/// Aspect-fit draws `src_pm` centered inside `dst` with anti-aliased rounded corners.
fn draw_aspect_fit_rounded_pixmap(
    dst_pm: &mut Pixmap,
    src_pm: &Pixmap,
    dst: Rect,
    radius: f32,
    opacity: f32,
    clip_mask: Option<&Mask>,
) {
    let sw = src_pm.width() as f32;
    let sh = src_pm.height() as f32;
    if sw <= 0.0 || sh <= 0.0 || !rect_is_drawable(dst) {
        return;
    }
    let s = (dst.w / sw).min(dst.h / sh);
    if !s.is_finite() || s <= 0.0 {
        return;
    }
    let draw_w = (sw * s).max(1.0);
    let draw_h = (sh * s).max(1.0);
    let fitted = Rect::new(
        dst.x + (dst.w - draw_w) * 0.5,
        dst.y + (dst.h - draw_h) * 0.5,
        draw_w,
        draw_h,
    );
    draw_rounded_image(dst_pm, src_pm, fitted, radius, opacity, clip_mask);
}

/// Aspect-fill draws `src_pm` into `dst` with anti-aliased rounded-rect corner clipping.
fn draw_rounded_image(
    dst_pm: &mut Pixmap,
    src_pm: &Pixmap,
    dst: Rect,
    radius: f32,
    opacity: f32,
    clip_mask: Option<&Mask>,
) {
    if !rect_is_drawable(dst) {
        return;
    }
    let tw = (dst.w.round().max(1.0) as u32).clamp(1, MAX_SURFACE_DIM);
    let th = (dst.h.round().max(1.0) as u32).clamp(1, MAX_SURFACE_DIM);
    let Some(mut temp) = Pixmap::new(tw, th) else {
        return;
    };

    let sw = src_pm.width() as f32;
    let sh = src_pm.height() as f32;
    let fw = tw as f32;
    let fh = th as f32;
    if sw <= 0.0 || sh <= 0.0 {
        return;
    }

    let s = (fw / sw).max(fh / sh);
    if !s.is_finite() || s <= 0.0 {
        return;
    }
    let ox = (fw - sw * s) * 0.5;
    let oy = (fh - sh * s) * 0.5;

    let img_paint = PixmapPaint {
        opacity: 1.0,
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Bilinear,
    };
    temp.draw_pixmap(
        0,
        0,
        src_pm.as_ref(),
        &img_paint,
        Transform::from_scale(s, s).post_translate(ox, oy),
        None,
    );

    if let Some(rr_path) = rounded_rect_path(Rect::new(0.0, 0.0, fw, fh), radius) {
        let mut mask_paint = Paint::default();
        mask_paint.set_color(SkiaColor::WHITE);
        mask_paint.anti_alias = true;
        mask_paint.blend_mode = BlendMode::DestinationIn;
        temp.fill_path(
            &rr_path,
            &mask_paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }

    let final_paint = PixmapPaint {
        opacity: sanitize_opacity(opacity),
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Bilinear,
    };
    dst_pm.draw_pixmap(
        0,
        0,
        temp.as_ref(),
        &final_paint,
        Transform::from_translate(dst.x, dst.y),
        clip_mask,
    );
}

fn rounded_rect_path(rect: Rect, radius: f32) -> Option<SkiaPath> {
    if !rect_is_drawable(rect) {
        return None;
    }
    let radius = if radius.is_finite() { radius } else { 0.0 };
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

fn fill_rounded_rect(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    color: Color,
    mask: Option<&Mask>,
) {
    let Some(path) = rounded_rect_path(rect, radius) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color_to_skia(color));
    paint.anti_alias = true;
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), mask);
}

fn stroke_rounded_rect(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    width: f32,
    color: Color,
    mask: Option<&Mask>,
) {
    if !width.is_finite() || width <= 0.0 {
        return;
    }
    let inset = width * 0.5;
    let inner = Rect::new(
        rect.x + inset,
        rect.y + inset,
        (rect.w - width).max(0.0),
        (rect.h - width).max(0.0),
    );
    let Some(path) = rounded_rect_path(inner, (radius - inset).max(0.0)) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color_to_skia(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: width.max(0.5),
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), mask);
}

fn stroke_dashed_rounded_rect(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    width: f32,
    color: Color,
    scale: f32,
) {
    stroke_dashed_rounded_rect_masked(pixmap, rect, radius, width, color, scale, None);
}

fn stroke_dashed_rounded_rect_masked(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    width: f32,
    color: Color,
    scale: f32,
    mask: Option<&Mask>,
) {
    if !width.is_finite() || width <= 0.0 {
        return;
    }
    let scale = sanitize_dpi_scale(scale);
    let inset = width * 0.5;
    let inner = Rect::new(
        rect.x + inset,
        rect.y + inset,
        (rect.w - width).max(0.0),
        (rect.h - width).max(0.0),
    );
    let Some(path) = rounded_rect_path(inner, (radius - inset).max(0.0)) else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color_to_skia(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: width.max(0.75),
        dash: StrokeDash::new(vec![6.0 * scale, 4.0 * scale], 0.0),
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), mask);
}

fn draw_vertical_sheen(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    top_color: Color,
    mask: Option<&Mask>,
) {
    let Some(path) = rounded_rect_path(rect, radius) else {
        return;
    };
    let Some(shader) = LinearGradient::new(
        SkiaPoint::from_xy(rect.x, rect.y),
        SkiaPoint::from_xy(rect.x, rect.y + rect.h * 0.55),
        vec![
            GradientStop::new(0.0, color_to_skia(top_color)),
            GradientStop::new(
                1.0,
                SkiaColor::from_rgba8(top_color[0], top_color[1], top_color[2], 0),
            ),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) else {
        return;
    };
    let mut paint = Paint {
        shader,
        anti_alias: true,
        ..Paint::default()
    };
    paint.blend_mode = BlendMode::SourceOver;
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), mask);
}

fn draw_soft_shadow(pixmap: &mut Pixmap, rect: Rect, radius: f32, scale: f32) {
    let layers: [(f32, f32, u8); 6] = [
        (13.0, 6.5, 6),
        (10.0, 5.0, 10),
        (7.5, 3.8, 15),
        (5.0, 2.5, 22),
        (2.8, 1.4, 30),
        (1.0, 0.7, 36),
    ];
    for (spread, y_off, alpha) in layers {
        let mut srect = rect.inflate(spread * scale);
        srect.y += y_off * scale;
        fill_rounded_rect(
            pixmap,
            srect,
            radius + spread * 0.6 * scale,
            [
                Theme::SHADOW_COLOR[0],
                Theme::SHADOW_COLOR[1],
                Theme::SHADOW_COLOR[2],
                alpha,
            ],
            None,
        );
    }
}

fn draw_frosted_glass_card(
    pixmap: &mut Pixmap,
    rect: Rect,
    radius: f32,
    bg: Color,
    top_sheen: Color,
    border: Color,
    scale: f32,
) {
    fill_rounded_rect(pixmap, rect, radius, bg, None);
    draw_vertical_sheen(pixmap, rect, radius, top_sheen, None);
    stroke_rounded_rect(pixmap, rect, radius, (1.0 * scale).max(1.0), border, None);

    let rim = Rect::new(
        rect.x + radius * 0.75,
        rect.y + (1.0 * scale).max(1.0),
        (rect.w - radius * 1.5).max(0.0),
        (1.0 * scale).max(1.0),
    );
    if rim.w > 4.0 {
        fill_rounded_rect(pixmap, rim, 0.5, [255, 255, 255, 34], None);
    }
}

fn draw_grip_dots(
    pixmap: &mut Pixmap,
    center_x: f32,
    center_y: f32,
    count: usize,
    scale: f32,
    color: Color,
    mask: Option<&Mask>,
) {
    let dot_d = (2.6 * scale).max(2.0);
    let gap = 4.6 * scale;
    let total_w = count.saturating_sub(1) as f32 * gap;
    let start_x = center_x - total_w * 0.5;
    for i in 0..count {
        let cx = start_x + i as f32 * gap;
        let r = Rect::new(cx - dot_d * 0.5, center_y - dot_d * 0.5, dot_d, dot_d);
        fill_rounded_rect(pixmap, r, dot_d * 0.5, color, mask);
    }
}

fn draw_six_dot_grip(
    pixmap: &mut Pixmap,
    center_x: f32,
    center_y: f32,
    horizontal_bar: bool,
    scale: f32,
    color: Color,
) {
    let dot_d = (3.1 * scale).max(2.2);
    let gap = 6.0 * scale;
    let (cols, rows) = if horizontal_bar { (2, 3) } else { (3, 2) };
    let total_w = (cols - 1) as f32 * gap;
    let total_h = (rows - 1) as f32 * gap;
    let sx = center_x - total_w * 0.5;
    let sy = center_y - total_h * 0.5;
    for r in 0..rows {
        for c in 0..cols {
            let x = sx + c as f32 * gap;
            let y = sy + r as f32 * gap;
            fill_rounded_rect(
                pixmap,
                Rect::new(x - dot_d * 0.5, y - dot_d * 0.5, dot_d, dot_d),
                dot_d * 0.5,
                color,
                None,
            );
        }
    }
}

fn draw_folder_expand_cue(
    pixmap: &mut Pixmap,
    icon_rect: Rect,
    highlighted: bool,
    scale: f32,
    clip_mask: Option<&Mask>,
) {
    let sz = 14.5 * scale;
    let badge = Rect::new(
        icon_rect.right() - sz * 0.85,
        icon_rect.bottom() - sz * 0.85,
        sz,
        sz,
    );
    fill_rounded_rect(pixmap, badge, sz * 0.5, Theme::FOLDER_CUE_BG, clip_mask);
    stroke_rounded_rect(
        pixmap,
        badge,
        sz * 0.5,
        (1.0 * scale).max(0.9),
        if highlighted {
            Theme::ACCENT_RING
        } else {
            [255, 255, 255, 58]
        },
        clip_mask,
    );
    draw_right_chevron(
        pixmap,
        badge.center().x + 0.5 * scale,
        badge.center().y,
        2.6 * scale,
        scale,
        if highlighted {
            [185, 224, 255, 255]
        } else {
            [225, 232, 245, 230]
        },
        clip_mask,
    );
}

fn draw_video_play_badge(
    pixmap: &mut Pixmap,
    icon_rect: Rect,
    highlighted: bool,
    scale: f32,
    clip_mask: Option<&Mask>,
) {
    let sz = 17.5 * scale;
    let badge = Rect::new(
        icon_rect.right() - sz * 0.88,
        icon_rect.bottom() - sz * 0.88,
        sz,
        sz,
    );
    fill_rounded_rect(pixmap, badge, sz * 0.5, Theme::VIDEO_BADGE_BG, clip_mask);
    stroke_rounded_rect(
        pixmap,
        badge,
        sz * 0.5,
        (1.1 * scale).max(1.0),
        if highlighted {
            Theme::ACCENT_RING
        } else {
            Theme::VIDEO_BADGE_BORDER
        },
        clip_mask,
    );
    draw_play_triangle(
        pixmap,
        badge.center().x + 0.8 * scale,
        badge.center().y,
        3.9 * scale,
        if highlighted {
            [196, 232, 255, 255]
        } else {
            [246, 248, 255, 248]
        },
        clip_mask,
    );
}

fn draw_mini_video_cue(
    pixmap: &mut Pixmap,
    slot: Rect,
    scale: f32,
    clip_mask: Option<&Mask>,
) {
    if !rect_is_drawable(slot) {
        return;
    }
    let scale = sanitize_dpi_scale(scale);
    let lo = 10.0 * scale;
    let hi = (13.0 * scale).max(lo);
    let sz = (slot.w * 0.42).clamp(lo, hi);
    let badge = Rect::new(
        slot.right() - sz - 1.5 * scale,
        slot.bottom() - sz - 1.5 * scale,
        sz,
        sz,
    );
    fill_rounded_rect(pixmap, badge, sz * 0.5, Theme::VIDEO_BADGE_BG, clip_mask);
    draw_play_triangle(
        pixmap,
        badge.center().x + 0.5 * scale,
        badge.center().y,
        sz * 0.24,
        [246, 248, 255, 240],
        clip_mask,
    );
}

fn draw_floating_stage_nav_button(
    pixmap: &mut Pixmap,
    rect: Rect,
    is_prev: bool,
    hovered: bool,
    scale: f32,
) {
    let r = rect.h * 0.5;
    fill_rounded_rect(
        pixmap,
        rect,
        r,
        if hovered {
            Theme::MEDIA_FLOAT_BTN_HOVER_BG
        } else {
            Theme::MEDIA_FLOAT_BTN_BG
        },
        None,
    );
    stroke_rounded_rect(
        pixmap,
        rect,
        r,
        1.1 * scale,
        if hovered {
            Theme::ACCENT_RING
        } else {
            [255, 255, 255, 58]
        },
        None,
    );
    let fg = if hovered {
        [255, 255, 255, 255]
    } else {
        [226, 234, 248, 235]
    };
    if is_prev {
        draw_left_chevron(pixmap, rect.center().x - 1.0 * scale, rect.center().y, 6.2 * scale, scale, fg, None);
    } else {
        draw_right_chevron(pixmap, rect.center().x + 1.0 * scale, rect.center().y, 6.2 * scale, scale, fg, None);
    }
}

fn draw_footer_glyph(
    pixmap: &mut Pixmap,
    glyph: FooterGlyph,
    cx: f32,
    cy: f32,
    size: f32,
    scale: f32,
    color: Color,
) {
    match glyph {
        FooterGlyph::Prev => draw_left_chevron(pixmap, cx, cy, size * 0.9, scale, color, None),
        FooterGlyph::Next => draw_right_chevron(pixmap, cx, cy, size * 0.9, scale, color, None),
        FooterGlyph::Play => draw_play_triangle(pixmap, cx + 0.6 * scale, cy, size, color, None),
        FooterGlyph::Pause => {
            let bar_w = (2.2 * scale).max(1.6);
            let bar_h = size * 1.9;
            let gap = 2.4 * scale;
            fill_rounded_rect(
                pixmap,
                Rect::new(cx - gap * 0.5 - bar_w, cy - bar_h * 0.5, bar_w, bar_h),
                bar_w * 0.4,
                color,
                None,
            );
            fill_rounded_rect(
                pixmap,
                Rect::new(cx + gap * 0.5, cy - bar_h * 0.5, bar_w, bar_h),
                bar_w * 0.4,
                color,
                None,
            );
        }
        FooterGlyph::Muted | FooterGlyph::AudioOn => {
            // Crisp vector speaker cone
            let mut pb = PathBuilder::new();
            pb.move_to(cx - size, cy - size * 0.42);
            pb.line_to(cx - size * 0.35, cy - size * 0.42);
            pb.line_to(cx + size * 0.25, cy - size * 0.95);
            pb.line_to(cx + size * 0.25, cy + size * 0.95);
            pb.line_to(cx - size * 0.35, cy + size * 0.42);
            pb.line_to(cx - size, cy + size * 0.42);
            pb.close();
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color(color_to_skia(color));
                paint.anti_alias = true;
                pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
            }

            let mut wp = PathBuilder::new();
            if matches!(glyph, FooterGlyph::AudioOn) {
                wp.move_to(cx + size * 0.55, cy - size * 0.52);
                wp.quad_to(
                    cx + size * 1.0,
                    cy,
                    cx + size * 0.55,
                    cy + size * 0.52,
                );
            } else {
                // Mute slash `×`
                wp.move_to(cx + size * 0.52, cy - size * 0.48);
                wp.line_to(cx + size * 1.15, cy + size * 0.48);
                wp.move_to(cx + size * 1.15, cy - size * 0.48);
                wp.line_to(cx + size * 0.52, cy + size * 0.48);
            }
            if let Some(path) = wp.finish() {
                let mut paint = Paint::default();
                paint.set_color(color_to_skia(color));
                paint.anti_alias = true;
                let stroke = Stroke {
                    width: (1.4 * scale).max(1.1),
                    ..Stroke::default()
                };
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
    }
}

fn draw_play_triangle(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    color: Color,
    mask: Option<&Mask>,
) {
    if !cx.is_finite() || !cy.is_finite() || !size.is_finite() || size <= 0.0 {
        return;
    }
    let mut pb = PathBuilder::new();
    pb.move_to(cx - size * 0.65, cy - size * 0.9);
    pb.line_to(cx + size * 0.95, cy);
    pb.line_to(cx - size * 0.65, cy + size * 0.9);
    pb.close();
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(color_to_skia(color));
        paint.anti_alias = true;
        pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), mask);
    }
}

fn draw_left_chevron(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    scale: f32,
    color: Color,
    mask: Option<&Mask>,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx + size * 0.45, cy - size);
    pb.line_to(cx - size * 0.55, cy);
    pb.line_to(cx + size * 0.45, cy + size);
    stroke_simple_path(pixmap, pb, (1.6 * scale).max(1.2), color, mask);
}

fn draw_right_chevron(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    scale: f32,
    color: Color,
    mask: Option<&Mask>,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - size * 0.45, cy - size);
    pb.line_to(cx + size * 0.55, cy);
    pb.line_to(cx - size * 0.45, cy + size);
    stroke_simple_path(pixmap, pb, (1.6 * scale).max(1.2), color, mask);
}

fn draw_up_chevron(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    scale: f32,
    color: Color,
    mask: Option<&Mask>,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - size, cy + size * 0.45);
    pb.line_to(cx, cy - size * 0.55);
    pb.line_to(cx + size, cy + size * 0.45);
    stroke_simple_path(pixmap, pb, (1.6 * scale).max(1.2), color, mask);
}

fn draw_down_chevron(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    scale: f32,
    color: Color,
    mask: Option<&Mask>,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - size, cy - size * 0.45);
    pb.line_to(cx, cy + size * 0.55);
    pb.line_to(cx + size, cy - size * 0.45);
    stroke_simple_path(pixmap, pb, (1.6 * scale).max(1.2), color, mask);
}

fn draw_left_arrow(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    scale: f32,
    color: Color,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx + size, cy);
    pb.line_to(cx - size * 0.85, cy);
    pb.move_to(cx - size * 0.05, cy - size * 0.78);
    pb.line_to(cx - size * 0.9, cy);
    pb.line_to(cx - size * 0.05, cy + size * 0.78);
    stroke_simple_path(pixmap, pb, (1.5 * scale).max(1.2), color, None);
}

fn draw_right_arrow(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    scale: f32,
    color: Color,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - size, cy);
    pb.line_to(cx + size * 0.85, cy);
    pb.move_to(cx + size * 0.05, cy - size * 0.78);
    pb.line_to(cx + size * 0.9, cy);
    pb.line_to(cx + size * 0.05, cy + size * 0.78);
    stroke_simple_path(pixmap, pb, (1.5 * scale).max(1.2), color, None);
}

fn draw_external_arrow(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    size: f32,
    scale: f32,
    color: Color,
) {
    let mut pb = PathBuilder::new();
    pb.move_to(cx - size * 0.8, cy + size * 0.8);
    pb.line_to(cx + size * 0.8, cy - size * 0.8);
    pb.move_to(cx - size * 0.1, cy - size * 0.8);
    pb.line_to(cx + size * 0.8, cy - size * 0.8);
    pb.line_to(cx + size * 0.8, cy + size * 0.1);
    stroke_simple_path(pixmap, pb, (1.4 * scale).max(1.15), color, None);
}

fn stroke_simple_path(
    pixmap: &mut Pixmap,
    pb: PathBuilder,
    width: f32,
    color: Color,
    mask: Option<&Mask>,
) {
    if !width.is_finite() || width <= 0.0 {
        return;
    }
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color_to_skia(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width,
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), mask);
}

fn format_file_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < MB {
        let kb = b / KB;
        if kb < 10.0 {
            format!("{kb:.1} KB")
        } else {
            format!("{kb:.0} KB")
        }
    } else if b < GB {
        let mb = b / MB;
        if mb < 10.0 {
            format!("{mb:.1} MB")
        } else {
            format!("{mb:.0} MB")
        }
    } else {
        format!("{:.1} GB", b / GB)
    }
}

fn build_rect_mask(width: u32, height: u32, rect: Rect) -> Option<Mask> {
    if width == 0
        || height == 0
        || !rect.x.is_finite()
        || !rect.y.is_finite()
        || !rect.w.is_finite()
        || !rect.h.is_finite()
    {
        return None;
    }
    let mut mask = Mask::new(width, height)?;
    let sr = SkiaRect::from_xywh(rect.x, rect.y, rect.w.max(1.0), rect.h.max(1.0))?;
    let path = PathBuilder::from_rect(sr);
    mask.fill_path(&path, FillRule::Winding, false, Transform::identity());
    Some(mask)
}

/// Renders a sleek Windows-11-style dark midnight wallpaper gradient + subtle taskbar strip
/// for deterministic `--snapshot` composite previews.
fn render_desktop_backdrop(monitor: &MonitorInfo) -> BgraSurface {
    let w = monitor.bounds.width().clamp(1, MAX_SURFACE_DIM as i32) as u32;
    let h = monitor.bounds.height().clamp(1, MAX_SURFACE_DIM as i32) as u32;
    let Some(mut pm) = Pixmap::new(w, h) else {
        return BgraSurface::empty(1, 1);
    };

    let fw = w as f32;
    let fh = h as f32;

    if let Some(bg_grad) = LinearGradient::new(
        SkiaPoint::from_xy(0.0, 0.0),
        SkiaPoint::from_xy(fw, fh),
        vec![
            GradientStop::new(0.0, SkiaColor::from_rgba8(14, 20, 36, 255)),
            GradientStop::new(0.48, SkiaColor::from_rgba8(18, 28, 52, 255)),
            GradientStop::new(1.0, SkiaColor::from_rgba8(10, 15, 28, 255)),
        ],
        SpreadMode::Pad,
        Transform::identity(),
    ) {
        let paint = Paint {
            shader: bg_grad,
            ..Paint::default()
        };
        if let Some(sr) = SkiaRect::from_xywh(0.0, 0.0, fw, fh) {
            pm.fill_rect(sr, &paint, Transform::identity(), None);
        }
    }

    let bloom1 = Rect::new(fw * 0.18, fh * 0.25, fw * 0.64, fh * 0.52);
    fill_rounded_rect(&mut pm, bloom1, fh * 0.26, [52, 108, 198, 24], None);
    let bloom2 = Rect::new(fw * 0.28, fh * 0.34, fw * 0.44, fh * 0.36);
    fill_rounded_rect(&mut pm, bloom2, fh * 0.18, [110, 92, 214, 20], None);

    let taskbar_y = monitor
        .work_area
        .bottom
        .saturating_sub(monitor.bounds.top)
        .clamp(0, (h as i32).max(0)) as f32;
    let taskbar_h = (fh - taskbar_y).max(0.0);
    if taskbar_h >= 2.0 {
        let tb = Rect::new(0.0, taskbar_y, fw, taskbar_h);
        fill_rounded_rect(&mut pm, tb, 0.0, [16, 18, 26, 232], None);
        fill_rounded_rect(
            &mut pm,
            Rect::new(0.0, taskbar_y, fw, 1.0),
            0.0,
            [255, 255, 255, 24],
            None,
        );
    }

    pixmap_to_bgra(&pm)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{
        compute_explorer_panel_layout, compute_media_viewer_layout, compute_panel_layout,
    };
    use crate::types::{
        BarDragState, BarOrientation, DockEdge, ExplorerEntry, MediaItemRef, MediaViewerOrigin,
        NoopIconProvider, PanelMode, Point, ScreenRect, SnapGuide,
    };
    use std::path::PathBuf;
    use std::sync::Arc;

    struct SyntheticIconProvider;

    impl IconProvider for SyntheticIconProvider {
        fn get(&self, _path: &Path, kind: ItemKind, size_px: u32) -> Option<Arc<RgbaImage>> {
            let sz = size_px.clamp(16, 96);
            let mut pixels = vec![0u8; (sz * sz * 4) as usize];
            for y in 0..sz {
                for x in 0..sz {
                    let i = ((y * sz + x) * 4) as usize;
                    match kind {
                        ItemKind::Image | ItemKind::Video => {
                            pixels[i] = ((x * 255) / sz) as u8;
                            pixels[i + 1] = ((y * 255) / sz) as u8;
                            pixels[i + 2] = if kind.is_video() { 150 } else { 210 };
                            pixels[i + 3] = 255;
                        }
                        _ => {
                            pixels[i] = 90;
                            pixels[i + 1] = 170;
                            pixels[i + 2] = 250;
                            pixels[i + 3] = 220;
                        }
                    }
                }
            }
            Some(Arc::new(RgbaImage {
                width: sz,
                height: sz,
                pixels,
            }))
        }
    }

    fn synthetic_media_frame(w: u32, h: u32, is_video: bool, muted: bool) -> MediaFrame {
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                pixels[i] = (30 + (x * 180 / w.max(1))) as u8;
                pixels[i + 1] = (45 + (y * 160 / h.max(1))) as u8;
                pixels[i + 2] = if is_video { 195 } else { 230 };
                pixels[i + 3] = 255;
            }
        }
        MediaFrame {
            image: Arc::new(RgbaImage {
                width: w,
                height: h,
                pixels,
            }),
            source_dims: (1920, 1080),
            is_video,
            is_animated: is_video,
            muted,
            paused: false,
            ffmpeg_available: true,
        }
    }

    fn test_config() -> AppConfig {
        let make_item = |id: &str, label: &str, kind: ItemKind| TileItem {
            id: id.into(),
            label: label.into(),
            path: PathBuf::from(format!("C:\\Demo\\{id}.lnk")),
            kind,
        };
        AppConfig {
            version: 3,
            bars: vec![DockBarConfig {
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
                            make_item("g1", "Game Launcher", ItemKind::App),
                            make_item("g2", "Space Arena", ItemKind::Url),
                            make_item("g3", "Gameplay Clip.mp4", ItemKind::Video),
                            make_item("g4", "Photo Viewer", ItemKind::App),
                            make_item("g5", "Very Long Application Name", ItemKind::App),
                            make_item("g6", "Notes App", ItemKind::App),
                        ],
                    },
                    Category {
                        id: "photos".into(),
                        name: "Photos".into(),
                        items: (0..18)
                            .map(|i| {
                                make_item(
                                    &format!("p{i}"),
                                    &format!("Sample Media {i}"),
                                    if i % 5 == 0 {
                                        ItemKind::Video
                                    } else if i % 4 == 3 {
                                        ItemKind::Folder
                                    } else {
                                        ItemKind::Image
                                    },
                                )
                            })
                            .collect(),
                    },
                    Category {
                        id: "files".into(),
                        name: "Files".into(),
                        items: vec![
                            make_item("f1", "Projects Archive", ItemKind::Folder),
                            make_item("f2", "Recycle Bin", ItemKind::ShellSpecial),
                        ],
                    },
                ],
            }],
            dock_edge: DockEdge::Top,
            hide_main_icons: true,
            categories: Vec::new(),
        }
    }

    fn assert_valid_premultiplied_bgra(surface: &BgraSurface) {
        assert!(surface.width > 0 && surface.height > 0);
        assert_eq!(
            surface.pixels.len(),
            (surface.width as usize) * (surface.height as usize) * 4
        );
        let mut non_transparent = 0usize;
        for px in surface.pixels.chunks_exact(4) {
            let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
            assert!(
                b <= a && g <= a && r <= a,
                "invalid premultiplied BGRA pixel: [{b}, {g}, {r}, {a}]"
            );
            if a > 0 {
                non_transparent += 1;
            }
        }
        assert!(
            non_transparent > 100,
            "expected non-empty rendered surface, found only {non_transparent} visible pixels"
        );
    }

    #[test]
    fn render_dock_paginated_and_unlocked_with_drag_hint() {
        let renderer = Renderer::new(Theme::default_dark());
        let mut cfg = test_config();
        let mon = MonitorInfo::fallback_primary();

        // Add 22 categories to trigger zero-spillover scroll chevrons
        for i in 0..22 {
            cfg.bars[0].categories.push(Category {
                id: format!("extra-{i}"),
                name: format!("Group {i}"),
                items: Vec::new(),
            });
        }
        cfg.bars[0].locked = false;

        let drag = BarDragState {
            bar_idx: 0,
            grab_offset_px: Point::new(16.0, 16.0),
            target_monitor_name: mon.name.clone(),
            snapped_rel_pos: (12, 12),
            inferred_edge: DockEdge::Top,
            snapped_x: Some(SnapGuide::EdgeStart),
            snapped_y: Some(SnapGuide::EdgeStart),
            hint_label: "DISPLAY1 · Top Left".into(),
        };

        let dock = compute_dock_layout(&cfg.bars[0], &mon, 80.0, Some(&drag));
        assert!(dock.is_scrollable);
        let state = UiState {
            mode: PanelMode::HoverPeek {
                bar_idx: 0,
                category_idx: 0,
            },
            hovered_bar_idx: Some(0),
            hovered_dock_hit: Some(DockHit::LockToggle),
            dragging_bar: Some(drag),
            edit_mode: true,
            ..UiState::default()
        };

        let surf = renderer.render_dock(&cfg.bars[0], &dock, &state, 0, &SyntheticIconProvider, 1.0);
        assert_valid_premultiplied_bgra(&surf);

        // Vertical dock also renders cleanly
        let mut vbar = cfg.bars[0].clone();
        vbar.orientation = BarOrientation::Vertical;
        vbar.dock_edge = DockEdge::Left;
        let vdock = compute_dock_layout(&vbar, &mon, 40.0, None);
        let vsurf = renderer.render_dock(&vbar, &vdock, &state, 0, &NoopIconProvider, 1.0);
        assert_valid_premultiplied_bgra(&vsurf);
    }

    #[test]
    fn render_panel_explorer_and_video_badges() {
        let renderer = Renderer::new(Theme::default_dark());
        let cfg = test_config();
        let mon = MonitorInfo::fallback_primary();
        let dock = compute_dock_layout(&cfg.bars[0], &mon, 0.0, None);
        let photos = &cfg.bars[0].categories[1];
        let panel = compute_panel_layout(photos, &dock, 1, DockEdge::Top, &mon, 0.0);

        let state = UiState {
            mode: PanelMode::Locked {
                bar_idx: 0,
                category_idx: 1,
                focus_idx: Some(0),
            },
            hovered_item: Some(0),
            ..UiState::default()
        };
        let cat_surf =
            renderer.render_panel(photos, &panel, &state, &SyntheticIconProvider, None, 1.0);
        assert_valid_premultiplied_bgra(&cat_surf);

        // Explorer with Back + Forward history
        let entries = vec![
            ExplorerEntry {
                name: "DemoReel.mp4".into(),
                path: PathBuf::from("C:\\Demo\\Media\\DemoReel.mp4"),
                kind: ItemKind::Video,
                is_dir: false,
                size_bytes: Some(8_420_000),
            },
            ExplorerEntry {
                name: "Aurora.png".into(),
                path: PathBuf::from("C:\\Demo\\Media\\Aurora.png"),
                kind: ItemKind::Image,
                is_dir: false,
                size_bytes: Some(512_000),
            },
        ];
        let mut exp = ExplorerState::new(0, 2, PathBuf::from("C:\\Demo\\Media"), entries);
        exp.navigate_to(PathBuf::from("C:\\Demo\\Media\\Clips"));
        exp.go_back();
        assert!(exp.can_go_forward());

        let exp_state = UiState {
            mode: PanelMode::Locked {
                bar_idx: 0,
                category_idx: 2,
                focus_idx: Some(0),
            },
            hovered_panel_hit: Some(PanelHit::ForwardButton),
            explorer: Some(exp.clone()),
            ..UiState::default()
        };
        let exp_layout = compute_explorer_panel_layout(
            &cfg.bars[0].categories[2],
            &exp,
            &dock,
            2,
            DockEdge::Top,
            &mon,
        );
        let exp_surf = renderer.render_panel(
            &cfg.bars[0].categories[2],
            &exp_layout,
            &exp_state,
            &SyntheticIconProvider,
            None,
            1.0,
        );
        assert_valid_premultiplied_bgra(&exp_surf);
    }

    #[test]
    fn render_media_viewer_and_hover_preview_and_composite() {
        let renderer = Renderer::new(Theme::default_dark());
        let cfg = test_config();
        let mon = MonitorInfo::fallback_primary();
        let dock = compute_dock_layout(&cfg.bars[0], &mon, 0.0, None);

        let viewer = MediaViewerState {
            origin: MediaViewerOrigin::Category {
                bar_idx: 0,
                category_idx: 1,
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
        let mv_layout = compute_media_viewer_layout(&viewer, &dock, 1, DockEdge::Top, &mon);
        let mv_frame = synthetic_media_frame(320, 180, true, false);
        let mv_state = UiState {
            mode: PanelMode::Locked {
                bar_idx: 0,
                category_idx: 1,
                focus_idx: None,
            },
            hovered_panel_hit: Some(PanelHit::MediaToggleMute),
            media_viewer: Some(viewer),
            ..UiState::default()
        };

        let mv_surf = renderer.render_panel(
            &cfg.bars[0].categories[1],
            &mv_layout,
            &mv_state,
            &SyntheticIconProvider,
            Some(&mv_frame),
            1.0,
        );
        assert_valid_premultiplied_bgra(&mv_surf);

        // Hover preview card for muted & unmuted video
        let hp = HoverPreviewState {
            path: PathBuf::from("C:\\Demo\\DemoClip.mp4"),
            label: "DemoClip.mp4".into(),
            kind: ItemKind::Video,
            item_screen_rect: Rect::new(820.0, 260.0, 92.0, 102.0),
            muted: true,
        };
        let pl = compute_preview_layout(
            hp.item_screen_rect,
            ScreenRect::new(720, 170, 1180, 620),
            (1920, 1080),
            &mon,
        );
        let muted_frame = synthetic_media_frame(320, 180, true, true);
        let prev_surf = renderer.render_hover_preview(&hp, Some(&muted_frame), &pl);
        assert_valid_premultiplied_bgra(&prev_surf);

        // Composite preview with open category panel + hover preview
        let comp_state = UiState {
            mode: PanelMode::HoverPeek {
                bar_idx: 0,
                category_idx: 1,
            },
            hovered_item: Some(0),
            hover_preview: Some(hp),
            ..UiState::default()
        };
        let comp = renderer.render_composite_preview(
            &cfg,
            &mon,
            &comp_state,
            &SyntheticIconProvider,
            None,
            Some(&muted_frame),
        );
        assert_eq!(comp.width, 1920);
        assert_eq!(comp.height, 1080);
        assert_valid_premultiplied_bgra(&comp);
    }

    #[test]
    fn render_handles_truncated_composite_buffers_and_empty_vertical_bar_without_panic() {
        // Truncated pixel buffers in composite_bgra_over must not panic on OOB indexing.
        let mut dst = BgraSurface {
            width: 16,
            height: 16,
            pixels: vec![0u8; 8],
        };
        let src = BgraSurface {
            width: 16,
            height: 16,
            pixels: vec![255u8; 16],
        };
        composite_bgra_over(&mut dst, &src, 0, 0);

        // Rendering an empty vertical dock bar produces a valid non-empty BGRA surface.
        let renderer = Renderer::new(Theme::without_fonts());
        let mon = MonitorInfo::fallback_primary();
        let mut bar = DockBarConfig::default();
        bar.orientation = crate::types::BarOrientation::Vertical;
        bar.dock_edge = DockEdge::Left;
        bar.categories.clear();
        let dock = compute_dock_layout(&bar, &mon, 0.0, None);
        let surf = renderer.render_dock(&bar, &dock, &UiState::default(), 0, &SyntheticIconProvider, 1.0);
        assert_valid_premultiplied_bgra(&surf);
    }

    #[test]
    fn render_handles_zero_and_one_by_one_and_nan_inputs_without_panic() {
        let renderer = Renderer::new(Theme::without_fonts());
        let cfg = test_config();
        let zero_mon = MonitorInfo {
            name: "\\\\.\\DISPLAY_ZERO".into(),
            bounds: ScreenRect::new(0, 0, 0, 0),
            work_area: ScreenRect::new(0, 0, 0, 0),
            dpi: 0,
            is_primary: true,
        };

        // 0x0 and 1x1 degenerate layouts with NaN/Inf DPI scales & missing items at scale=0.5
        let bar = &cfg.bars[0];
        let mut dock_zero = compute_dock_layout(bar, &zero_mon, f32::NAN, None);
        dock_zero.width = 0.0;
        dock_zero.height = 0.0;
        for bad_scale in [0.0, 0.5, f32::NAN, f32::INFINITY, -3.0] {
            let s = renderer.render_dock(bar, &dock_zero, &UiState::default(), 0, &NoopIconProvider, bad_scale);
            assert!(s.width >= 1 && s.height >= 1);
        }

        let mut dock_one = compute_dock_layout(bar, &zero_mon, 0.0, None);
        dock_one.width = 1.0;
        dock_one.height = 1.0;
        let s1 = renderer.render_dock(bar, &dock_one, &UiState::default(), 0, &NoopIconProvider, 0.5);
        assert!(s1.width >= 1 && s1.height >= 1);

        // Panel with missing items rendered at scale=0.5 (regression test for draw_fallback_badge clamp)
        let mut panel = compute_panel_layout(
            &bar.categories[0],
            &dock_one,
            0,
            DockEdge::Top,
            &zero_mon,
            f32::NAN,
        );
        let s_panel_half = renderer.render_panel(
            &bar.categories[0],
            &panel,
            &UiState {
                scroll_offset: f32::NAN,
                ..UiState::default()
            },
            &NoopIconProvider,
            None,
            0.5,
        );
        assert!(s_panel_half.width >= 1 && s_panel_half.height >= 1);

        panel.width = 0.0;
        panel.height = f32::NAN;
        let s_panel_zero = renderer.render_panel(
            &bar.categories[0],
            &panel,
            &UiState::default(),
            &NoopIconProvider,
            None,
            f32::NAN,
        );
        assert!(s_panel_zero.width >= 1 && s_panel_zero.height >= 1);

        // Hover preview on 0x0 and 1x1 dimensions + overflow-sized RgbaImage
        let hp = HoverPreviewState {
            path: PathBuf::from("C:\\Demo\\clip.mp4"),
            label: "clip.mp4".into(),
            kind: ItemKind::Video,
            item_screen_rect: Rect::new(f32::NAN, 0.0, 0.0, 0.0),
            muted: true,
        };
        let huge_bad_frame = MediaFrame {
            image: Arc::new(RgbaImage {
                width: u32::MAX,
                height: u32::MAX,
                pixels: Vec::new(),
            }),
            source_dims: (0, 0),
            is_video: true,
            is_animated: true,
            muted: true,
            paused: false,
            ffmpeg_available: true,
        };
        let mut pl_zero = PreviewLayout {
            window_width: 0,
            window_height: 0,
            screen_rect: ScreenRect::new(0, 0, 0, 0),
            card_rect: Rect::new(f32::NAN, 0.0, 0.0, 0.0),
            media_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            dpi_scale: f32::NAN,
        };
        let sp0 = renderer.render_hover_preview(&hp, Some(&huge_bad_frame), &pl_zero);
        assert!(sp0.width >= 1 && sp0.height >= 1);

        pl_zero.window_width = 1;
        pl_zero.window_height = 1;
        pl_zero.dpi_scale = 0.5;
        let sp1 = renderer.render_hover_preview(&hp, Some(&huge_bad_frame), &pl_zero);
        assert!(sp1.width >= 1 && sp1.height >= 1);

        // Composite on 0x0 monitor and extreme offsets
        let comp = renderer.render_composite_preview(
            &cfg,
            &zero_mon,
            &UiState::default(),
            &NoopIconProvider,
            None,
            None,
        );
        assert!(comp.width >= 1 && comp.height >= 1);

        let mut dst = BgraSurface::empty(4, 4);
        let src = BgraSurface::empty(4, 4);
        composite_bgra_over(&mut dst, &src, i32::MAX, i32::MIN);
        composite_bgra_over(&mut dst, &src, i32::MIN, i32::MAX);
    }
}
