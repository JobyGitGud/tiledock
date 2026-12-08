//! Crisp HiDPI 2D CPU renderer (`tiny-skia` + `fontdue`) producing premultiplied `BgraSurface`
//! buffers for Win32 `UpdateLayeredWindow` and PNG snapshots. Zero Win32 dependencies.
//!
//! Owned by Builder 2 (`ui-render`).

use std::path::Path;

use tiny_skia::{
    BlendMode, Color as SkiaColor, FillRule, FilterQuality, GradientStop, LinearGradient, Mask,
    Paint, Path as SkiaPath, PathBuilder, Pixmap, PixmapPaint, Point as SkiaPoint,
    Rect as SkiaRect, SpreadMode, Stroke, StrokeDash, Transform,
};

use crate::layout::{
    compute_dock_layout, compute_panel_layout_for_state, item_icon_px, preview_icon_px,
    DockLayout, PanelLayout, TILE_PREVIEW_SIZE,
};
use crate::theme::{Color, Theme};
use crate::types::{
    AppConfig, AppResult, BgraSurface, Category, ExplorerState, IconProvider, ItemKind,
    MonitorInfo, PanelHit, Rect, RgbaImage, TileItem, UiState,
};

/// Stateless-per-frame 2D renderer holding theme colors and loaded fonts.
pub struct Renderer {
    pub theme: Theme,
}

impl Renderer {
    pub fn new(theme: Theme) -> Self {
        Self { theme }
    }

    /// Renders the horizontal/vertical tile dock with 2×2 icon/thumbnail previews at `dpi_scale`.
    pub fn render_dock(
        &self,
        config: &AppConfig,
        layout: &DockLayout,
        state: &UiState,
        icons: &dyn IconProvider,
        dpi_scale: f32,
    ) -> BgraSurface {
        let scale = dpi_scale.max(0.5);
        let w = (layout.width * scale).round().max(1.0) as u32;
        let h = (layout.height * scale).round().max(1.0) as u32;
        let Some(mut pixmap) = Pixmap::new(w, h) else {
            return BgraSurface::empty(w, h);
        };

        let container_px = scale_rect(layout.container_rect, scale);
        let dock_radius = Theme::DOCK_RADIUS * scale;

        // Multi-layer soft elevation shadow + frosted glass dock pill
        draw_soft_shadow(&mut pixmap, container_px, dock_radius, scale);
        draw_frosted_glass_card(
            &mut pixmap,
            container_px,
            dock_radius,
            self.theme.dock_bg,
            Theme::DOCK_TOP_SHEEN,
            self.theme.dock_border,
            scale,
        );

        if config.categories.is_empty() {
            let msg = "Drop shortcuts here";
            let font_sz = 12.5 * scale;
            let add_px = scale_rect(layout.add_category_rect, scale);
            let avail_w = if add_px.x > container_px.x + 60.0 * scale {
                (add_px.x - container_px.x - 16.0 * scale).max(40.0 * scale)
            } else {
                (container_px.w - 20.0 * scale).max(40.0 * scale)
            };
            let text = self.theme.truncate_single_line(msg, avail_w, font_sz, false);
            let text_w = self.theme.measure_text(&text, font_sz, false);
            let line_h = self.theme.line_height(font_sz, false);
            let tx = if add_px.x > container_px.x + 60.0 * scale {
                container_px.x + (add_px.x - container_px.x - text_w) * 0.5
            } else {
                container_px.x + (container_px.w - text_w) * 0.5
            };
            let ty = if add_px.x > container_px.x + 60.0 * scale {
                container_px.y + (container_px.h - line_h) * 0.5
            } else {
                container_px.y + 12.0 * scale
            };
            self.draw_text_line(
                &mut pixmap,
                &text,
                tx,
                ty,
                font_sz,
                false,
                self.theme.text_muted,
                None,
            );
            self.draw_add_category_button(
                &mut pixmap,
                layout.add_category_rect,
                true,
                state.hovered_add_category,
                scale,
            );
            return pixmap_to_bgra(&pixmap);
        }

        let icon_req_px = preview_icon_px(scale);

        for (idx, cat) in config.categories.iter().enumerate() {
            let Some(&tile_logical) = layout.tile_rects.get(idx) else {
                continue;
            };
            let Some(&preview_logical) = layout.preview_rects.get(idx) else {
                continue;
            };

            let is_active = state.mode.active_category() == Some(idx);
            let is_hovered = state.hovered_tile == Some(idx);
            let is_drop = state.drop_target_tile == Some(idx);
            let is_dragging = state.dragging_tile == Some(idx);

            let lift_y = if is_hovered || is_active || is_drop {
                -1.5 * scale
            } else {
                0.0
            };

            let tile_px = scale_rect(tile_logical, scale);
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
                    None,
                );
            } else if is_active {
                let halo = preview_px.inflate(3.0 * scale);
                fill_rounded_rect(
                    &mut pixmap,
                    halo,
                    tile_radius + 2.0 * scale,
                    [99, 179, 255, 24],
                    None,
                );
            }

            // Android-style frosted folder squircle tray
            let tray_bg = if is_drop {
                Theme::DROP_BG
            } else if is_active {
                self.theme.tile_active_bg
            } else if is_hovered {
                self.theme.tile_hover_bg
            } else {
                self.theme.tile_bg
            };

            fill_rounded_rect(&mut pixmap, preview_px, tile_radius, tray_bg, None);

            // Subtle inner glass sheen inside each folder squircle
            draw_vertical_sheen(
                &mut pixmap,
                preview_px,
                tile_radius,
                [255, 255, 255, if is_hovered || is_active { 26 } else { 15 }],
                None,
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
            );

            // Squircle border / highlight ring
            if is_drop {
                stroke_rounded_rect(
                    &mut pixmap,
                    preview_px,
                    tile_radius,
                    2.0 * scale,
                    Theme::DROP_BORDER,
                    None,
                );
                // Crisp `+` drop indicator pill at top-right corner
                self.draw_drop_plus_badge(&mut pixmap, preview_px, scale);
            } else if is_active {
                stroke_rounded_rect(
                    &mut pixmap,
                    preview_px,
                    tile_radius,
                    1.75 * scale,
                    Theme::ACCENT_RING,
                    None,
                );
            } else if is_dragging {
                stroke_dashed_rounded_rect(
                    &mut pixmap,
                    preview_px,
                    tile_radius,
                    1.5 * scale,
                    Theme::EDIT_BORDER,
                    scale,
                );
            } else if is_hovered {
                stroke_rounded_rect(
                    &mut pixmap,
                    preview_px,
                    tile_radius,
                    1.25 * scale,
                    Theme::TILE_HOVER_BORDER,
                    None,
                );
            } else {
                stroke_rounded_rect(
                    &mut pixmap,
                    preview_px,
                    tile_radius,
                    1.0 * scale,
                    self.theme.tile_border,
                    None,
                );
            }

            // Subtle overflow count badge (+N) when category holds more than 4 items
            if cat.items.len() > 4 {
                let extra = format!("+{}", cat.items.len() - 4);
                self.draw_squircle_overflow_badge(&mut pixmap, preview_px, &extra, scale);
            }

            // Subtle edit-mode drag handle dots along top center of squircle
            if state.edit_mode {
                draw_grip_dots(
                    &mut pixmap,
                    preview_px.center().x,
                    preview_px.y + 5.0 * scale,
                    3,
                    scale,
                    Theme::EDIT_TEXT,
                );
            }

            // Centered category label beneath the squircle with soft contrast shadow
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
                None,
            );

            // Crisp active indicator bar under the active tile
            if is_active {
                let bar_w = 20.0 * scale;
                let bar_h = 3.0 * scale;
                let bar = Rect::new(
                    tile_px.center().x - bar_w * 0.5,
                    (tile_px.bottom() + 2.0 * scale).min(container_px.bottom() - bar_h - 3.0 * scale),
                    bar_w,
                    bar_h,
                );
                fill_rounded_rect(&mut pixmap, bar, bar_h * 0.5, self.theme.accent, None);
            }
        }

        // Trailing `+` New Category pill button aligned cleanly with dock tiles
        self.draw_add_category_button(
            &mut pixmap,
            layout.add_category_rect,
            false,
            state.hovered_add_category,
            scale,
        );

        pixmap_to_bgra(&pixmap)
    }

    /// Renders the open flyout panel for `category` at `dpi_scale` (auto-renders expanded
    /// in-app File Explorer when `state.explorer` is active).
    pub fn render_panel(
        &self,
        category: &Category,
        layout: &PanelLayout,
        state: &UiState,
        icons: &dyn IconProvider,
        dpi_scale: f32,
    ) -> BgraSurface {
        if let Some(explorer) = state.explorer.as_ref() {
            if layout.is_explorer {
                return self
                    .render_explorer_panel(category, explorer, layout, state, icons, dpi_scale);
            }
        }
        let scale = dpi_scale.max(0.5);
        let w = (layout.width * scale).round().max(1.0) as u32;
        let h = (layout.height * scale).round().max(1.0) as u32;
        let Some(mut pixmap) = Pixmap::new(w, h) else {
            return BgraSurface::empty(w, h);
        };

        let container_px = scale_rect(layout.container_rect, scale);
        let panel_radius = Theme::PANEL_RADIUS * scale;

        // Multi-layer soft drop shadow + deeper frosted glass card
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

        // Sort / Done interactive pill on the right of the header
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

        // `+ Add` pill neatly beside `Sort`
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

        // Subtle status/mode pill immediately left of `+ Add` when space permits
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

        // Category title + count badge on the left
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

        // Crisp 1px divider beneath header
        let divider = Rect::new(
            container_px.x + 14.0 * scale,
            header_px.bottom() + 4.0 * scale,
            container_px.w - 28.0 * scale,
            (1.0 * scale).max(1.0),
        );
        fill_rounded_rect(&mut pixmap, divider, 0.0, Theme::PANEL_DIVIDER, None);

        // ── Item Grid (strictly clipped to viewport) ────────────────────────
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

                // Cull items fully outside viewport
                if item_px.bottom() < viewport_px.y || item_px.y > viewport_px.bottom() {
                    continue;
                }

                let is_hovered = state.hovered_item == Some(idx);
                let is_focused = state.mode.focus_idx() == Some(idx);
                let is_dragged = state.dragging_item.is_some_and(|d| d.item_idx == idx);
                let item_r = Theme::ITEM_RADIUS * scale;

                // Background highlight for focus / hover / edit mode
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
                    stroke_dashed_rounded_rect(
                        &mut pixmap,
                        item_px.inflate(-1.0 * scale),
                        item_r,
                        1.5 * scale,
                        Theme::ACCENT_RING,
                        scale,
                    );
                }

                // Edit mode reorder indicator dots at top-right of each item card
                if state.edit_mode {
                    draw_grip_dots(
                        &mut pixmap,
                        item_px.right() - 12.0 * scale,
                        item_px.y + 8.0 * scale,
                        2,
                        scale,
                        Theme::EDIT_TEXT,
                    );
                }

                // Centered 48×48 icon or rounded image thumbnail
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

                // Subtle folder-expand cue badge so users know clicking a folder opens it in-app
                if matches!(item.kind, ItemKind::Folder) {
                    draw_folder_expand_cue(
                        &mut pixmap,
                        icon_rect,
                        is_hovered || is_focused,
                        scale,
                        clip_mask.as_ref(),
                    );
                }

                // Centered 2-line wrapped label below icon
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

        // ── Translucent Scrollbar ───────────────────────────────────────────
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

        // ── Optional Status Banner ──────────────────────────────────────────
        self.draw_status_banner(&mut pixmap, container_px, state.status_banner.as_deref(), scale);

        pixmap_to_bgra(&pixmap)
    }

    /// Renders the expanded in-app File Explorer panel (5-column scrollable grid, `← Back`,
    /// folder title + count, `Explorer ↗`, clickable breadcrumbs, icons/thumbnails, file sizes).
    fn render_explorer_panel(
        &self,
        _category: &Category,
        explorer: &ExplorerState,
        layout: &PanelLayout,
        state: &UiState,
        icons: &dyn IconProvider,
        dpi_scale: f32,
    ) -> BgraSurface {
        let scale = dpi_scale.max(0.5);
        let w = (layout.width * scale).round().max(1.0) as u32;
        let h = (layout.height * scale).round().max(1.0) as u32;
        let Some(mut pixmap) = Pixmap::new(w, h) else {
            return BgraSurface::empty(w, h);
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

        // ── Header Row 1: `← Back` | Folder Title + Count | `Explorer ↗` ────
        let mut title_left_x = header_px.x;
        let mut title_right_x = header_px.right();
        let row1_center_y = header_px.y + 17.0 * scale;

        if let Some(back_logical) = layout.back_button_rect {
            let back_px = scale_rect(back_logical, scale);
            let hovered = state.hovered_panel_hit == Some(PanelHit::BackButton);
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

            // Vector left arrow + "Back"
            let arrow_cx = back_px.x + 15.0 * scale;
            let arrow_cy = back_px.center().y;
            draw_left_arrow(&mut pixmap, arrow_cx, arrow_cy, 4.5 * scale, scale, fg);

            let lbl = "Back";
            let fsz = 11.5 * scale;
            let th = self.theme.line_height(fsz, true);
            self.draw_text_line(
                &mut pixmap,
                lbl,
                back_px.x + 25.0 * scale,
                back_px.y + (back_px.h - th) * 0.5,
                fsz,
                true,
                fg,
                None,
            );
            title_left_x = back_px.right() + 12.0 * scale;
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

        // Current folder title + item count badge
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

            // Separator chevron(s) between consecutive breadcrumb segments
            if let Some((prev_px, prev_idx)) = prev_seg {
                let gap_mid_x = (prev_px.right() + pill_px.x) * 0.5;
                let cy = pill_px.center().y;
                if *seg_idx > prev_idx + 1 {
                    // Deep path ellipsized: draw `› … ›`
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

        // Crisp 1px divider beneath explorer header
        let divider = Rect::new(
            container_px.x + 16.0 * scale,
            header_px.bottom() + 4.0 * scale,
            container_px.w - 32.0 * scale,
            (1.0 * scale).max(1.0),
        );
        fill_rounded_rect(&mut pixmap, divider, 0.0, Theme::PANEL_DIVIDER, None);

        // ── Explorer Viewport & Error Banner ────────────────────────────────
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

                // Cull entries fully outside viewport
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
                }

                // Centered 2-line wrapped filename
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

                // Subtle folder / file-size metadata hint along bottom of tile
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

        // ── Translucent Scrollbar ───────────────────────────────────────────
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

        // ── Optional Status Banner ──────────────────────────────────────────
        self.draw_status_banner(&mut pixmap, container_px, state.status_banner.as_deref(), scale);

        pixmap_to_bgra(&pixmap)
    }

    /// Renders a full-monitor composite preview (dark wallpaper backdrop + dock + optional open panel)
    /// used by `--snapshot <dir>` for deterministic visual verification.
    pub fn render_composite_preview(
        &self,
        config: &AppConfig,
        monitor: &MonitorInfo,
        state: &UiState,
        icons: &dyn IconProvider,
    ) -> BgraSurface {
        let width = monitor.bounds.width().max(1) as u32;
        let height = monitor.bounds.height().max(1) as u32;
        let scale = monitor.dpi_scale();

        let mut backdrop = render_desktop_backdrop(monitor);

        // Render and composite the dock
        let dock_layout = compute_dock_layout(config, monitor);
        let dock_surf = self.render_dock(config, &dock_layout, state, icons, scale);
        composite_bgra_over(
            &mut backdrop,
            &dock_surf,
            dock_layout.screen_rect.left - monitor.bounds.left,
            dock_layout.screen_rect.top - monitor.bounds.top,
        );

        // Render and composite the open flyout panel (category or expanded explorer) if active
        let active_cat = state
            .mode
            .active_category()
            .or_else(|| state.explorer.as_ref().map(|e| e.category_idx));
        if let Some(cat_idx) = active_cat {
            if let Some(category) = config.categories.get(cat_idx) {
                let panel_layout = compute_panel_layout_for_state(
                    category,
                    &dock_layout,
                    cat_idx,
                    config.dock_edge,
                    monitor,
                    state,
                );
                let panel_surf = self.render_panel(category, &panel_layout, state, icons, scale);
                composite_bgra_over(
                    &mut backdrop,
                    &panel_surf,
                    panel_layout.screen_rect.left - monitor.bounds.left,
                    panel_layout.screen_rect.top - monitor.bounds.top,
                );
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
    ) {
        let pad = 10.0 * scale;
        let gap = 6.0 * scale;
        let cell = ((preview_px.w - pad * 2.0 - gap) * 0.5).max(8.0);

        if category.items.is_empty() {
            // Subtle 2×2 placeholder dots for an empty folder tile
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
                    None,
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
                None,
                None,
            );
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
            // Crisp anti-aliased `+` centered inside the pill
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
            // Vertical dock horizontal pill: crisp `+` icon + `"New"` side-by-side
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
                if matches!(kind, ItemKind::Image) {
                    draw_rounded_image(
                        pixmap,
                        &src_pm,
                        dst,
                        thumb_radius,
                        opacity,
                        clip_mask,
                    );
                    // Crisp subtle glass border around photo thumbnails
                    stroke_rounded_rect(
                        pixmap,
                        dst,
                        thumb_radius,
                        (1.0 * scale).max(1.0),
                        [255, 255, 255, (56.0 * opacity).round() as u8],
                        clip_mask,
                    );
                } else {
                    draw_aspect_fit_pixmap(pixmap, &src_pm, dst, opacity, clip_mask);
                }
                return;
            }
        }

        // Graceful fallback badge when icon hasn't loaded yet or file is missing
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
        let a = |v: u8| -> u8 { ((v as f32) * opacity).round().clamp(0.0, 255.0) as u8 };

        match kind {
            ItemKind::Folder => {
                // Stylized Windows 11 warm amber folder icon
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
                // Stylized rounded gallery card with mountain + sun silhouette
                fill_rounded_rect(pixmap, dst, radius, [62, 74, 114, a(235)], clip_mask);
                draw_vertical_sheen(pixmap, dst, radius, [130, 168, 255, a(55)], clip_mask);
                // Sun circle
                let sun_r = dst.w * 0.12;
                let sun = Rect::new(
                    dst.x + dst.w * 0.62,
                    dst.y + dst.h * 0.20,
                    sun_r * 2.0,
                    sun_r * 2.0,
                );
                fill_rounded_rect(pixmap, sun, sun_r, [255, 224, 140, a(230)], clip_mask);
                // Mountain triangle silhouette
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

                // Clean monogram initial centered inside badge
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

        // Subtle muted missing-file dot at top-right if path doesn't exist on disk
        if is_missing {
            let dot_sz = (dst.w * 0.24).clamp(6.0, 10.0 * scale);
            let dot = Rect::new(
                dst.right() - dot_sz * 0.85,
                dst.y - dot_sz * 0.15,
                dot_sz,
                dot_sz,
            );
            fill_rounded_rect(pixmap, dot, dot_sz * 0.5, Theme::MISSING_DOT_BG, clip_mask);
        }
    }

    fn draw_squircle_overflow_badge(
        &self,
        pixmap: &mut Pixmap,
        preview_px: Rect,
        text: &str,
        scale: f32,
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
        fill_rounded_rect(pixmap, badge, bh * 0.5, Theme::COUNT_BADGE_BG, None);
        stroke_rounded_rect(
            pixmap,
            badge,
            bh * 0.5,
            0.8 * scale,
            [255, 255, 255, 42],
            None,
        );
        self.draw_text_line(
            pixmap,
            text,
            badge.x + (badge.w - tw) * 0.5,
            badge.y + (badge.h - th) * 0.5,
            font_sz,
            true,
            self.theme.text_primary,
            None,
        );
    }

    fn draw_drop_plus_badge(&self, pixmap: &mut Pixmap, preview_px: Rect, scale: f32) {
        let sz = 18.0 * scale;
        let badge = Rect::new(
            preview_px.right() - sz * 0.72,
            preview_px.y - sz * 0.28,
            sz,
            sz,
        );
        fill_rounded_rect(pixmap, badge, sz * 0.5, self.theme.accent, None);
        let cx = badge.center().x;
        let cy = badge.center().y;
        let arm = 4.5 * scale;
        let thick = (2.0 * scale).max(1.5);
        fill_rounded_rect(
            pixmap,
            Rect::new(cx - arm, cy - thick * 0.5, arm * 2.0, thick),
            thick * 0.5,
            [14, 18, 26, 255],
            None,
        );
        fill_rounded_rect(
            pixmap,
            Rect::new(cx - thick * 0.5, cy - arm, thick, arm * 2.0),
            thick * 0.5,
            [14, 18, 26, 255],
            None,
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
        let (_, _, glyphs) = self.theme.rasterize_line(text, size_px, semibold);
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

        let origin_x = x.round() as i32;
        let origin_y = y.round() as i32;
        let data = pixmap.data_mut();

        let cr = color[0] as u32;
        let cg = color[1] as u32;
        let cb = color[2] as u32;
        let ca = color[3] as u32;

        for g in glyphs {
            let base_x = origin_x + g.x;
            let base_y = origin_y + g.y;
            for gy in 0..g.height {
                let py = base_y + gy as i32;
                if py < clip_min_y || py >= clip_max_y {
                    continue;
                }
                let row_off = gy * g.width;
                for gx in 0..g.width {
                    let px = base_x + gx as i32;
                    if px < clip_min_x || px >= clip_max_x {
                        continue;
                    }
                    let cov = g.bitmap[row_off + gx] as u32;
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
        d[0] = s[2]; // B
        d[1] = s[1]; // G
        d[2] = s[0]; // R
        d[3] = s[3]; // A
    }
    BgraSurface {
        width: w,
        height: h,
        pixels,
    }
}

/// Alpha-composites premultiplied BGRA `src` over premultiplied BGRA `dst` at `(dst_x, dst_y)`.
pub fn composite_bgra_over(dst: &mut BgraSurface, src: &BgraSurface, dst_x: i32, dst_y: i32) {
    let dw = dst.width as i32;
    let dh = dst.height as i32;
    let sw = src.width as i32;
    let sh = src.height as i32;

    for sy in 0..sh {
        let dy = dst_y + sy;
        if dy < 0 || dy >= dh {
            continue;
        }
        for sx in 0..sw {
            let dx = dst_x + sx;
            if dx < 0 || dx >= dw {
                continue;
            }
            let s_idx = ((sy as usize) * (sw as usize) + (sx as usize)) * 4;
            let sa = src.pixels[s_idx + 3] as u32;
            if sa == 0 {
                continue;
            }
            let d_idx = ((dy as usize) * (dw as usize) + (dx as usize)) * 4;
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
    let expected = (img.width as usize) * (img.height as usize) * 4;
    if img.pixels.len() < expected {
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
    if sw <= 0.0 || sh <= 0.0 || dst.w <= 0.0 || dst.h <= 0.0 {
        return;
    }
    let s = (dst.w / sw).min(dst.h / sh);
    let draw_w = sw * s;
    let draw_h = sh * s;
    let ox = dst.x + (dst.w - draw_w) * 0.5;
    let oy = dst.y + (dst.h - draw_h) * 0.5;

    let paint = PixmapPaint {
        opacity: opacity.clamp(0.0, 1.0),
        blend_mode: BlendMode::SourceOver,
        quality: FilterQuality::Bilinear,
    };
    let ts = Transform::from_scale(s, s).post_translate(ox, oy);
    dst_pm.draw_pixmap(0, 0, src_pm.as_ref(), &paint, ts, clip_mask);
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
    let tw = dst.w.round().max(1.0) as u32;
    let th = dst.h.round().max(1.0) as u32;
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

    // Center-cropped aspect-fill scale
    let s = (fw / sw).max(fh / sh);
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

    // Clip temp pixmap cleanly to an anti-aliased rounded rectangle via DestinationIn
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
        opacity: opacity.clamp(0.0, 1.0),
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
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return None;
    }
    let r = radius.max(0.0).min(rect.w * 0.5).min(rect.h * 0.5);
    if r <= 0.01 {
        let sr = SkiaRect::from_xywh(rect.x, rect.y, rect.w, rect.h)?;
        return Some(PathBuilder::from_rect(sr));
    }

    // Cubic bezier circle approximation: k = 1 - 0.55228475 = 0.44771525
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
        dash: StrokeDash::new(vec![5.0 * scale, 4.0 * scale], 0.0),
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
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
            GradientStop::new(1.0, SkiaColor::from_rgba8(top_color[0], top_color[1], top_color[2], 0)),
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
    // 6 concentric soft elevation layers simulating a smooth Windows 11 ambient + key drop shadow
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

    // Subtle specular top rim highlight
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
) {
    let dot_d = (2.6 * scale).max(2.0);
    let gap = 4.6 * scale;
    let total_w = count.saturating_sub(1) as f32 * gap;
    let start_x = center_x - total_w * 0.5;
    for i in 0..count {
        let cx = start_x + i as f32 * gap;
        let r = Rect::new(cx - dot_d * 0.5, center_y - dot_d * 0.5, dot_d, dot_d);
        fill_rounded_rect(pixmap, r, dot_d * 0.5, color, None);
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
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color_to_skia(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: (1.5 * scale).max(1.2),
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), mask);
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
    // Horizontal shaft
    pb.move_to(cx + size, cy);
    pb.line_to(cx - size * 0.85, cy);
    // Arrowhead
    pb.move_to(cx - size * 0.05, cy - size * 0.78);
    pb.line_to(cx - size * 0.9, cy);
    pb.line_to(cx - size * 0.05, cy + size * 0.78);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color_to_skia(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: (1.5 * scale).max(1.2),
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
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
    // Diagonal shaft (SW -> NE)
    pb.move_to(cx - size * 0.8, cy + size * 0.8);
    pb.line_to(cx + size * 0.8, cy - size * 0.8);
    // NE arrowhead corner
    pb.move_to(cx - size * 0.1, cy - size * 0.8);
    pb.line_to(cx + size * 0.8, cy - size * 0.8);
    pb.line_to(cx + size * 0.8, cy + size * 0.1);
    let Some(path) = pb.finish() else {
        return;
    };
    let mut paint = Paint::default();
    paint.set_color(color_to_skia(color));
    paint.anti_alias = true;
    let stroke = Stroke {
        width: (1.4 * scale).max(1.15),
        ..Stroke::default()
    };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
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
    let mut mask = Mask::new(width, height)?;
    let sr = SkiaRect::from_xywh(rect.x, rect.y, rect.w.max(1.0), rect.h.max(1.0))?;
    let path = PathBuilder::from_rect(sr);
    mask.fill_path(&path, FillRule::Winding, false, Transform::identity());
    Some(mask)
}

/// Renders a sleek Windows-11-style dark midnight wallpaper gradient + subtle taskbar strip
/// for deterministic `--snapshot` composite previews.
fn render_desktop_backdrop(monitor: &MonitorInfo) -> BgraSurface {
    let w = monitor.bounds.width().max(1) as u32;
    let h = monitor.bounds.height().max(1) as u32;
    let Some(mut pm) = Pixmap::new(w, h) else {
        return BgraSurface::empty(w, h);
    };

    let fw = w as f32;
    let fh = h as f32;

    // Deep slate-indigo diagonal desktop gradient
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

    // Soft ambient bloom wave near center-bottom (gives frosted glass visible depth while keeping center serene)
    let bloom1 = Rect::new(fw * 0.18, fh * 0.25, fw * 0.64, fh * 0.52);
    fill_rounded_rect(&mut pm, bloom1, fh * 0.26, [52, 108, 198, 24], None);
    let bloom2 = Rect::new(fw * 0.28, fh * 0.34, fw * 0.44, fh * 0.36);
    fill_rounded_rect(&mut pm, bloom2, fh * 0.18, [110, 92, 214, 20], None);

    // Subtle Windows 11 taskbar strip below `work_area.bottom`
    let taskbar_y = (monitor.work_area.bottom - monitor.bounds.top).clamp(0, h as i32) as f32;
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
    use crate::layout::{compute_explorer_panel_layout, compute_panel_layout};
    use crate::types::{DockEdge, ExplorerEntry, NoopIconProvider, PanelMode};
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
                        ItemKind::Image => {
                            pixels[i] = ((x * 255) / sz) as u8;
                            pixels[i + 1] = ((y * 255) / sz) as u8;
                            pixels[i + 2] = 200;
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

    fn test_config() -> AppConfig {
        let make_item = |id: &str, label: &str, kind: ItemKind| TileItem {
            id: id.into(),
            label: label.into(),
            path: PathBuf::from(format!("C:\\NonExistent\\{id}.lnk")),
            kind,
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
                        make_item("g1", "Game Launcher", ItemKind::App),
                        make_item("g2", "Space Arena", ItemKind::Url),
                        make_item("g3", "Code Editor", ItemKind::App),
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
                                &format!("Sample Photo {i}"),
                                if i % 4 == 3 {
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
    fn render_dock_produces_valid_premultiplied_bgra_with_and_without_icons() {
        let renderer = Renderer::new(Theme::default_dark());
        let cfg = test_config();
        let mon = MonitorInfo::fallback_primary();
        let dock = compute_dock_layout(&cfg, &mon);

        let state = UiState {
            mode: PanelMode::HoverPeek { category_idx: 0 },
            hovered_tile: Some(0),
            hovered_add_category: true,
            drop_target_tile: Some(1),
            edit_mode: true,
            ..UiState::default()
        };

        let s_noop = renderer.render_dock(&cfg, &dock, &state, &NoopIconProvider, 1.0);
        assert_valid_premultiplied_bgra(&s_noop);

        let s_real = renderer.render_dock(&cfg, &dock, &state, &SyntheticIconProvider, 1.5);
        assert_valid_premultiplied_bgra(&s_real);
        assert!(s_real.width > s_noop.width);

        // Vertical dock with `+` button also renders cleanly
        let mut v_cfg = cfg;
        v_cfg.dock_edge = DockEdge::Left;
        let v_dock = compute_dock_layout(&v_cfg, &mon);
        let s_vert = renderer.render_dock(&v_cfg, &v_dock, &state, &SyntheticIconProvider, 1.0);
        assert_valid_premultiplied_bgra(&s_vert);
    }

    #[test]
    fn render_panel_locked_scrollable_with_thumbnails_and_banner() {
        let renderer = Renderer::new(Theme::default_dark());
        let cfg = test_config();
        let mon = MonitorInfo::fallback_primary();
        let dock = compute_dock_layout(&cfg, &mon);
        let photos = &cfg.categories[1];
        let panel = compute_panel_layout(photos, &dock, 1, DockEdge::Top, &mon, 40.0);

        let state = UiState {
            mode: PanelMode::Locked {
                category_idx: 1,
                focus_idx: Some(2),
            },
            hovered_item: Some(1),
            hovered_panel_hit: Some(PanelHit::AddItemsButton),
            scroll_offset: 40.0,
            edit_mode: false,
            drop_target_panel: true,
            status_banner: Some("Added 1 item to Photos".into()),
            ..UiState::default()
        };

        let surface = renderer.render_panel(photos, &panel, &state, &SyntheticIconProvider, 1.0);
        assert_valid_premultiplied_bgra(&surface);
    }

    #[test]
    fn render_explorer_panel_and_composite_preview_support_explorer_mode() {
        let renderer = Renderer::new(Theme::default_dark());
        let cfg = test_config();
        let mon = MonitorInfo::fallback_primary();
        let dock = compute_dock_layout(&cfg, &mon);
        let files = &cfg.categories[2];

        let entries = vec![
            ExplorerEntry {
                name: "Design Assets".into(),
                path: PathBuf::from("C:\\Demo\\Projects\\Design Assets"),
                kind: ItemKind::Folder,
                is_dir: true,
                size_bytes: None,
            },
            ExplorerEntry {
                name: "Aurora.png".into(),
                path: PathBuf::from("C:\\Demo\\Projects\\Aurora.png"),
                kind: ItemKind::Image,
                is_dir: false,
                size_bytes: Some(248_512),
            },
            ExplorerEntry {
                name: "Notes_Long_Filename_Summary.md".into(),
                path: PathBuf::from("C:\\Demo\\Projects\\Notes_Long_Filename_Summary.md"),
                kind: ItemKind::File,
                is_dir: false,
                size_bytes: Some(18_432),
            },
        ];

        let mut explorer = ExplorerState::new(2, PathBuf::from("C:\\Demo\\Projects"), entries);
        explorer.stack.push(PathBuf::from("C:\\Demo\\Projects\\Wallpapers"));
        explorer.hovered_idx = Some(1);
        explorer.focus_idx = Some(0);

        let state = UiState {
            mode: PanelMode::Locked {
                category_idx: 2,
                focus_idx: Some(0),
            },
            hovered_panel_hit: Some(PanelHit::Breadcrumb(1)),
            explorer: Some(explorer.clone()),
            ..UiState::default()
        };

        let exp_layout =
            compute_explorer_panel_layout(files, &explorer, &dock, 2, DockEdge::Top, &mon);
        let surf = renderer.render_panel(files, &exp_layout, &state, &SyntheticIconProvider, 1.0);
        assert_valid_premultiplied_bgra(&surf);

        // Composite preview renders expanded File Explorer directly
        let preview = renderer.render_composite_preview(&cfg, &mon, &state, &SyntheticIconProvider);
        assert_eq!(preview.width, 1920);
        assert_eq!(preview.height, 1080);
        assert_valid_premultiplied_bgra(&preview);

        // Empty explorer and error banner states render cleanly
        let empty_exp = ExplorerState::new(2, PathBuf::from("C:\\Demo\\Empty"), Vec::new());
        let empty_layout =
            compute_explorer_panel_layout(files, &empty_exp, &dock, 2, DockEdge::Top, &mon);
        let empty_state = UiState {
            explorer: Some(empty_exp),
            ..UiState::default()
        };
        let empty_surf =
            renderer.render_panel(files, &empty_layout, &empty_state, &NoopIconProvider, 1.0);
        assert_valid_premultiplied_bgra(&empty_surf);

        let mut err_exp = ExplorerState::new(2, PathBuf::from("C:\\Demo\\Locked"), Vec::new());
        err_exp.error = Some("Access denied reading folder".into());
        let err_layout =
            compute_explorer_panel_layout(files, &err_exp, &dock, 2, DockEdge::Top, &mon);
        let err_state = UiState {
            explorer: Some(err_exp),
            ..UiState::default()
        };
        let err_surf =
            renderer.render_panel(files, &err_layout, &err_state, &NoopIconProvider, 1.0);
        assert_valid_premultiplied_bgra(&err_surf);
    }

    #[test]
    fn render_composite_preview_matches_monitor_bounds() {
        let renderer = Renderer::new(Theme::default_dark());
        let cfg = test_config();
        let mon = MonitorInfo::fallback_primary();
        let state = UiState {
            mode: PanelMode::Locked {
                category_idx: 0,
                focus_idx: Some(0),
            },
            ..UiState::default()
        };

        let preview = renderer.render_composite_preview(&cfg, &mon, &state, &SyntheticIconProvider);
        assert_eq!(preview.width, 1920);
        assert_eq!(preview.height, 1080);
        assert_valid_premultiplied_bgra(&preview);
    }

    #[test]
    fn render_empty_dock_and_empty_panel_gracefully() {
        let renderer = Renderer::new(Theme::default_dark());
        let mon = MonitorInfo::fallback_primary();
        let empty_cfg = AppConfig::default();
        let dock = compute_dock_layout(&empty_cfg, &mon);
        let dock_surf =
            renderer.render_dock(&empty_cfg, &dock, &UiState::default(), &NoopIconProvider, 1.0);
        assert_valid_premultiplied_bgra(&dock_surf);

        let empty_cat = Category {
            id: "empty".into(),
            name: "Empty".into(),
            items: Vec::new(),
        };
        let panel = compute_panel_layout(&empty_cat, &dock, 0, DockEdge::Top, &mon, 0.0);
        let panel_surf = renderer.render_panel(
            &empty_cat,
            &panel,
            &UiState {
                edit_mode: true,
                ..UiState::default()
            },
            &NoopIconProvider,
            1.0,
        );
        assert_valid_premultiplied_bgra(&panel_surf);
    }
}
