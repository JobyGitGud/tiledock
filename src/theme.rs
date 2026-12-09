//! Visual theme tokens (dark frosted glass, typography, radii, shadows) and font loading.
//! Pure Rust, zero Win32 dependencies.
//!
//! Owned by Builder 2 (`ui-render`).

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use fontdue::{Font, FontSettings};

/// RGBA color tuple `[R, G, B, A]` (0..=255).
pub type Color = [u8; 4];

/// Positioned rasterized glyph relative to the line origin `(0, 0)` where `y = 0` is the line top.
#[derive(Debug, Clone)]
pub struct PositionedGlyph {
    pub x: i32,
    pub y: i32,
    pub width: usize,
    pub height: usize,
    pub bitmap: Vec<u8>,
}

/// Complete visual palette, metrics, and loaded fonts for dock & flyout rendering.
#[derive(Clone)]
pub struct Theme {
    pub font_regular: Option<Arc<Font>>,
    pub font_semibold: Option<Arc<Font>>,
    pub dock_bg: Color,
    pub dock_border: Color,
    pub tile_bg: Color,
    pub tile_hover_bg: Color,
    pub tile_active_bg: Color,
    pub tile_border: Color,
    pub panel_bg: Color,
    pub panel_border: Color,
    pub item_hover_bg: Color,
    pub accent: Color,
    pub text_primary: Color,
    pub text_muted: Color,
}

impl Theme {
    // Secondary surface & accent tokens kept as consts so the public struct layout stays frozen.
    pub const DOCK_TOP_SHEEN: Color = [255, 255, 255, 20];
    pub const PANEL_TOP_SHEEN: Color = [255, 255, 255, 16];
    pub const PANEL_DIVIDER: Color = [255, 255, 255, 24];
    pub const TILE_HOVER_BORDER: Color = [255, 255, 255, 72];
    pub const ACCENT_SOFT: Color = [99, 179, 255, 44];
    pub const ACCENT_RING: Color = [99, 179, 255, 224];
    pub const DROP_BG: Color = [99, 179, 255, 58];
    pub const DROP_BORDER: Color = [125, 194, 255, 245];
    pub const PILL_BG: Color = [255, 255, 255, 20];
    pub const PILL_BORDER: Color = [255, 255, 255, 32];
    pub const EDIT_BG: Color = [245, 176, 65, 44];
    pub const EDIT_BORDER: Color = [245, 176, 65, 185];
    pub const EDIT_TEXT: Color = [255, 218, 148, 255];
    pub const SCROLLBAR_TRACK: Color = [255, 255, 255, 16];
    pub const SCROLLBAR_THUMB: Color = [255, 255, 255, 88];
    pub const SHADOW_COLOR: Color = [4, 6, 12, 255];
    pub const TEXT_SHADOW: Color = [0, 0, 0, 175];
    pub const COUNT_BADGE_BG: Color = [14, 16, 22, 214];
    pub const MISSING_DOT_BG: Color = [235, 102, 102, 220];
    pub const ADD_CAT_BG: Color = [255, 255, 255, 15];
    pub const ADD_CAT_BORDER: Color = [255, 255, 255, 32];
    pub const ADD_CAT_HOVER_BG: Color = [99, 179, 255, 42];
    pub const ADD_CAT_HOVER_BORDER: Color = [99, 179, 255, 215];
    pub const PILL_HOVER_BG: Color = [255, 255, 255, 38];
    pub const PILL_HOVER_BORDER: Color = [255, 255, 255, 76];
    pub const ACCENT_PILL_BG: Color = [99, 179, 255, 30];
    pub const ACCENT_PILL_HOVER_BG: Color = [99, 179, 255, 58];
    pub const ACCENT_PILL_BORDER: Color = [99, 179, 255, 118];
    pub const BREADCRUMB_BG: Color = [255, 255, 255, 14];
    pub const BREADCRUMB_HOVER_BG: Color = [99, 179, 255, 42];
    pub const BREADCRUMB_ACTIVE_BG: Color = [99, 179, 255, 28];
    pub const ERROR_BANNER_BG: Color = [190, 58, 66, 48];
    pub const ERROR_BANNER_BORDER: Color = [235, 102, 102, 180];
    pub const ERROR_TEXT: Color = [255, 202, 202, 255];
    pub const FOLDER_CUE_BG: Color = [14, 18, 28, 215];

    // v3 Multi-bar unlocked, alignment hint, media viewer & hover preview tokens
    pub const UNLOCKED_BORDER: Color = [245, 176, 65, 228];
    pub const UNLOCKED_GLOW: Color = [245, 176, 65, 36];
    pub const UNLOCKED_BG: Color = [245, 176, 65, 34];
    pub const UNLOCKED_HOVER_BG: Color = [245, 176, 65, 62];
    pub const HINT_PILL_BG: Color = [15, 19, 30, 244];
    pub const HINT_PILL_BORDER: Color = [99, 179, 255, 185];
    pub const PREVIEW_BG: Color = [18, 21, 30, 245];
    pub const PREVIEW_BORDER: Color = [255, 255, 255, 44];
    pub const MEDIA_STAGE_BG: Color = [11, 13, 19, 242];
    pub const MEDIA_STAGE_BORDER: Color = [255, 255, 255, 26];
    pub const MEDIA_FLOAT_BTN_BG: Color = [14, 17, 26, 216];
    pub const MEDIA_FLOAT_BTN_HOVER_BG: Color = [34, 46, 72, 242];
    pub const VIDEO_BADGE_BG: Color = [10, 12, 18, 208];
    pub const VIDEO_BADGE_BORDER: Color = [255, 255, 255, 84];
    pub const DISABLED_PILL_BG: Color = [255, 255, 255, 10];
    pub const DISABLED_PILL_BORDER: Color = [255, 255, 255, 18];
    pub const DISABLED_TEXT: Color = [120, 128, 146, 150];

    // Radii (logical px)
    pub const DOCK_RADIUS: f32 = 24.0;
    pub const TILE_RADIUS: f32 = 20.0;
    pub const PANEL_RADIUS: f32 = 20.0;
    pub const ITEM_RADIUS: f32 = 12.0;
    pub const THUMB_MINI_RADIUS: f32 = 6.0;
    pub const THUMB_ITEM_RADIUS: f32 = 10.0;
    pub const PREVIEW_RADIUS: f32 = 16.0;
    pub const MEDIA_STAGE_RADIUS: f32 = 14.0;

    /// Loads Windows Segoe UI fonts (cached once per process, gracefully tolerating missing fonts)
    /// and dark frosted-glass tokens.
    pub fn default_dark() -> Self {
        let (regular, semibold) = default_system_fonts();

        Self {
            font_regular: regular,
            font_semibold: semibold,
            // Translucent slate-charcoal dock rgba(20, 22, 29, 0.80)
            dock_bg: [20, 22, 29, 204],
            // Crisp 1px specular highlight border rgba(255, 255, 255, 0.14)
            dock_border: [255, 255, 255, 36],
            // Rounded squircle inner tray rgba(255, 255, 255, 0.08)
            tile_bg: [255, 255, 255, 20],
            tile_hover_bg: [255, 255, 255, 38],
            tile_active_bg: [99, 179, 255, 44],
            tile_border: [255, 255, 255, 36],
            // Deeper frosted panel rgba(22, 25, 34, 0.93)
            panel_bg: [22, 25, 34, 237],
            panel_border: [255, 255, 255, 38],
            item_hover_bg: [255, 255, 255, 28],
            // Warm cool-blue accent rgba(99, 179, 255, 1.0)
            accent: [99, 179, 255, 255],
            text_primary: [246, 248, 252, 255],
            text_muted: [168, 176, 194, 255],
        }
    }

    /// Creates a dark theme without touching disk fonts (useful for fast deterministic tests).
    pub fn without_fonts() -> Self {
        Self {
            font_regular: None,
            font_semibold: None,
            dock_bg: [20, 22, 29, 204],
            dock_border: [255, 255, 255, 36],
            tile_bg: [255, 255, 255, 20],
            tile_hover_bg: [255, 255, 255, 38],
            tile_active_bg: [99, 179, 255, 44],
            tile_border: [255, 255, 255, 36],
            panel_bg: [22, 25, 34, 237],
            panel_border: [255, 255, 255, 38],
            item_hover_bg: [255, 255, 255, 28],
            accent: [99, 179, 255, 255],
            text_primary: [246, 248, 252, 255],
            text_muted: [168, 176, 194, 255],
        }
    }

    /// Selects the preferred loaded font for regular or semibold weight with cross-fallback.
    pub fn font(&self, semibold: bool) -> Option<&Font> {
        if semibold {
            self.font_semibold
                .as_deref()
                .or(self.font_regular.as_deref())
        } else {
            self.font_regular
                .as_deref()
                .or(self.font_semibold.as_deref())
        }
    }

    /// Returns the line height (in pixels) for the given font pixel size.
    pub fn line_height(&self, size_px: f32, semibold: bool) -> f32 {
        let size_px = sanitize_font_size(size_px);
        if let Some(font) = self.font(semibold) {
            if let Some(lm) = font.horizontal_line_metrics(size_px) {
                if lm.new_line_size.is_finite() {
                    return lm.new_line_size.max(size_px * 1.15);
                }
            }
        }
        size_px * 1.28
    }

    /// Returns the baseline ascent offset from the top of the line box.
    pub fn ascent(&self, size_px: f32, semibold: bool) -> f32 {
        let size_px = sanitize_font_size(size_px);
        if let Some(font) = self.font(semibold) {
            if let Some(lm) = font.horizontal_line_metrics(size_px) {
                if lm.ascent.is_finite() {
                    return lm.ascent.max(size_px * 0.72);
                }
            }
        }
        size_px * 0.82
    }

    /// Measures single-line text width in pixels, incorporating horizontal kerning when available.
    pub fn measure_text(&self, text: &str, size_px: f32, semibold: bool) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let size_px = sanitize_font_size(size_px);
        let Some(font) = self.font(semibold) else {
            // Reasonable proportional fallback when no system font is available.
            return text.chars().count() as f32 * size_px * 0.56;
        };

        let mut width = 0.0f32;
        let mut prev: Option<char> = None;
        for ch in text.chars() {
            if let Some(p) = prev {
                if let Some(kern) = font.horizontal_kern(p, ch, size_px) {
                    if kern.is_finite() {
                        width += kern;
                    }
                }
            }
            let metrics = font.metrics(ch, size_px);
            if metrics.advance_width.is_finite() {
                width += metrics.advance_width;
            }
            prev = Some(ch);
        }
        if width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        }
    }

    /// Truncates `text` to a single line that fits within `max_width` px, appending `…` if clipped.
    pub fn truncate_single_line(
        &self,
        text: &str,
        max_width: f32,
        size_px: f32,
        semibold: bool,
    ) -> String {
        let trimmed = text.trim();
        if trimmed.is_empty() || !max_width.is_finite() || max_width <= 0.0 {
            return String::new();
        }
        let size_px = sanitize_font_size(size_px);
        if self.measure_text(trimmed, size_px, semibold) <= max_width {
            return trimmed.to_string();
        }

        let ellipsis = "…";
        let ellipsis_w = self.measure_text(ellipsis, size_px, semibold);
        if ellipsis_w >= max_width {
            return ellipsis.to_string();
        }

        let mut out = String::new();
        for ch in trimmed.chars() {
            let mut candidate = out.clone();
            candidate.push(ch);
            if self.measure_text(&candidate, size_px, semibold) + ellipsis_w > max_width {
                break;
            }
            out = candidate;
        }

        while out.ends_with(char::is_whitespace) {
            out.pop();
        }
        out.push_str(ellipsis);
        out
    }

    /// Wraps `text` into at most 2 lines fitting within `max_width` px, applying ellipsis on line 2
    /// if the full text does not fit.
    pub fn wrap_two_lines(
        &self,
        text: &str,
        max_width: f32,
        size_px: f32,
        semibold: bool,
    ) -> Vec<String> {
        let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if normalized.is_empty() || !max_width.is_finite() || max_width <= 0.0 {
            return Vec::new();
        }
        let size_px = sanitize_font_size(size_px);

        if self.measure_text(&normalized, size_px, semibold) <= max_width {
            return vec![normalized];
        }

        let words: Vec<&str> = normalized.split(' ').collect();
        let mut line1 = String::new();
        let mut idx = 0usize;

        while idx < words.len() {
            let word = words[idx];
            let candidate = if line1.is_empty() {
                word.to_string()
            } else {
                format!("{line1} {word}")
            };

            if self.measure_text(&candidate, size_px, semibold) <= max_width {
                line1 = candidate;
                idx += 1;
            } else if line1.is_empty() {
                // Single token exceeds max_width: split by characters across line 1 and line 2.
                let (head, tail) = self.split_token_to_width(word, max_width, size_px, semibold);
                line1 = head;
                let mut remainder = tail.to_string();
                if idx + 1 < words.len() {
                    if !remainder.is_empty() {
                        remainder.push(' ');
                    }
                    remainder.push_str(&words[idx + 1..].join(" "));
                }
                let line2 = self.truncate_single_line(&remainder, max_width, size_px, semibold);
                return if line2.is_empty() {
                    vec![line1]
                } else {
                    vec![line1, line2]
                };
            } else {
                break;
            }
        }

        if idx >= words.len() {
            return vec![line1];
        }

        let rest = words[idx..].join(" ");
        let line2 = self.truncate_single_line(&rest, max_width, size_px, semibold);
        if line2.is_empty() {
            vec![line1]
        } else {
            vec![line1, line2]
        }
    }

    /// Rasterizes a single line of text into positioned coverage bitmaps.
    /// Returns `(line_width, line_height, glyphs)`.
    pub fn rasterize_line(
        &self,
        text: &str,
        size_px: f32,
        semibold: bool,
    ) -> (f32, f32, Vec<PositionedGlyph>) {
        let size_px = sanitize_font_size(size_px);
        let line_h = self.line_height(size_px, semibold);
        if text.is_empty() {
            return (0.0, line_h, Vec::new());
        }
        let Some(font) = self.font(semibold) else {
            let w = self.measure_text(text, size_px, semibold);
            return (w, line_h, Vec::new());
        };

        let baseline = self.ascent(size_px, semibold);
        let mut cursor_x = 0.0f32;
        let mut prev: Option<char> = None;
        let mut glyphs = Vec::with_capacity(text.len());

        for ch in text.chars() {
            if let Some(p) = prev {
                if let Some(kern) = font.horizontal_kern(p, ch, size_px) {
                    if kern.is_finite() {
                        cursor_x += kern;
                    }
                }
            }

            let (metrics, bitmap) = font.rasterize(ch, size_px);
            if metrics.width > 0 && metrics.height > 0 {
                let gx = (cursor_x + metrics.xmin as f32).round() as i32;
                let gy = (baseline - metrics.height as f32 - metrics.ymin as f32).round() as i32;
                glyphs.push(PositionedGlyph {
                    x: gx,
                    y: gy,
                    width: metrics.width,
                    height: metrics.height,
                    bitmap,
                });
            }
            if metrics.advance_width.is_finite() {
                cursor_x += metrics.advance_width;
            }
            prev = Some(ch);
        }

        let final_w = if cursor_x.is_finite() {
            cursor_x.max(0.0)
        } else {
            0.0
        };
        (final_w, line_h, glyphs)
    }

    fn split_token_to_width<'a>(
        &self,
        token: &'a str,
        max_width: f32,
        size_px: f32,
        semibold: bool,
    ) -> (String, &'a str) {
        let mut split_byte = 0usize;
        for (byte_idx, ch) in token.char_indices() {
            let next_end = byte_idx + ch.len_utf8();
            let prefix = &token[..next_end];
            if self.measure_text(prefix, size_px, semibold) > max_width && split_byte > 0 {
                break;
            }
            split_byte = next_end;
        }
        if split_byte == 0 {
            if let Some(ch) = token.chars().next() {
                split_byte = ch.len_utf8();
            }
        }
        (token[..split_byte].to_string(), &token[split_byte..])
    }
}

fn sanitize_font_size(size_px: f32) -> f32 {
    if size_px.is_finite() {
        size_px.clamp(1.0, 256.0)
    } else {
        12.0
    }
}

fn default_system_fonts() -> (Option<Arc<Font>>, Option<Arc<Font>>) {
    static CACHED: OnceLock<(Option<Arc<Font>>, Option<Arc<Font>>)> = OnceLock::new();
    let (reg, semi) = CACHED.get_or_init(|| {
        let regular = load_first_available_font(&[
            "segoeui.ttf",
            "SegoeUI.ttf",
            "calibri.ttf",
            "arial.ttf",
            "tahoma.ttf",
        ])
        .map(Arc::new);
        let semibold = load_first_available_font(&[
            "seguisb.ttf",
            "segoeuib.ttf",
            "SegoeUIBold.ttf",
            "calibrib.ttf",
            "arialbd.ttf",
            "tahomabd.ttf",
        ])
        .map(Arc::new);
        (regular, semibold)
    });
    (reg.clone(), semi.clone())
}

fn candidate_font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(windir) = std::env::var("WINDIR") {
        dirs.push(PathBuf::from(windir).join("Fonts"));
    }
    dirs.push(PathBuf::from(r"C:\Windows\Fonts"));
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        dirs.push(
            PathBuf::from(local)
                .join("Microsoft")
                .join("Windows")
                .join("Fonts"),
        );
    }
    dirs
}

fn load_first_available_font(filenames: &[&str]) -> Option<Font> {
    let dirs = candidate_font_dirs();
    for dir in &dirs {
        for name in filenames {
            let path = dir.join(name);
            if let Ok(bytes) = std::fs::read(&path) {
                if let Ok(font) = Font::from_bytes(bytes, FontSettings::default()) {
                    return Some(font);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_dark_loads_palette_and_fonts_on_windows() {
        let theme = Theme::default_dark();
        assert_eq!(theme.dock_bg, [20, 22, 29, 204]);
        assert_eq!(theme.panel_bg, [22, 25, 34, 237]);
        assert_eq!(theme.accent, [99, 179, 255, 255]);
        assert_eq!(theme.dock_border, [255, 255, 255, 36]);
        #[cfg(target_os = "windows")]
        {
            assert!(
                theme.font_regular.is_some(),
                "expected Segoe UI regular or fallback system font on Windows"
            );
            assert!(
                theme.font_semibold.is_some(),
                "expected Segoe UI semibold/bold or fallback system font on Windows"
            );
        }
    }

    #[test]
    fn text_measurement_and_truncation_fit_budget() {
        let theme = Theme::default_dark();
        let w_short = theme.measure_text("Games", 13.0, true);
        let w_long = theme.measure_text("Very Long Application Name Studio Suite", 13.0, true);
        assert!(w_short > 0.0);
        assert!(w_long > w_short);

        let budget = 80.0;
        let truncated = theme.truncate_single_line(
            "Very Long Application Name Studio Suite",
            budget,
            13.0,
            false,
        );
        assert!(truncated.ends_with('…'));
        assert!(
            theme.measure_text(&truncated, 13.0, false) <= budget + 0.5,
            "truncated text `{truncated}` exceeded budget {budget}"
        );
    }

    #[test]
    fn wrap_two_lines_wraps_words_and_long_tokens_cleanly() {
        let theme = Theme::default_dark();
        let lines = theme.wrap_two_lines("Photo Viewer Studio Pro Edition Extra", 84.0, 12.0, false);
        assert_eq!(lines.len(), 2);
        for line in &lines {
            assert!(theme.measure_text(line, 12.0, false) <= 85.0);
        }

        let long_token =
            theme.wrap_two_lines("Screenshot_2026_SuperLongFilename.jpg", 82.0, 11.5, false);
        assert_eq!(long_token.len(), 2);
        assert!(long_token[1].ends_with('…'));
    }

    #[test]
    fn rasterize_line_produces_glyphs_when_font_loaded() {
        let theme = Theme::default_dark();
        let (w, h, glyphs) = theme.rasterize_line("Projects", 15.0, true);
        assert!(w > 0.0);
        assert!(h >= 15.0);
        if theme.font(true).is_some() {
            assert_eq!(glyphs.len(), "Projects".len());
            assert!(glyphs.iter().any(|g| g.bitmap.iter().any(|&a| a > 0)));
        }
    }

    #[test]
    fn without_fonts_degrades_gracefully() {
        let theme = Theme::without_fonts();
        assert!(theme.measure_text("Work", 12.0, false) > 0.0);
        let lines = theme.wrap_two_lines("Desktop Archive Organized Folder", 70.0, 12.0, false);
        assert!(!lines.is_empty() && lines.len() <= 2);
        let (w, h, glyphs) = theme.rasterize_line("Work", 12.0, false);
        assert!(w > 0.0 && h > 0.0 && glyphs.is_empty());
    }

    #[test]
    fn theme_clone_shares_font_arcs_and_default_dark_reuses_cache() {
        let t1 = Theme::default_dark();
        let t2 = t1.clone();
        let t3 = Theme::default_dark();

        match (&t1.font_regular, &t2.font_regular, &t3.font_regular) {
            (Some(a), Some(b), Some(c)) => {
                assert!(Arc::ptr_eq(a, b), "Theme::clone must share font_regular Arc");
                assert!(
                    Arc::ptr_eq(a, c),
                    "Theme::default_dark must reuse cached font_regular Arc"
                );
            }
            (None, None, None) => {}
            _ => panic!("font_regular presence mismatch across clone/default_dark"),
        }

        match (&t1.font_semibold, &t2.font_semibold, &t3.font_semibold) {
            (Some(a), Some(b), Some(c)) => {
                assert!(
                    Arc::ptr_eq(a, b),
                    "Theme::clone must share font_semibold Arc"
                );
                assert!(
                    Arc::ptr_eq(a, c),
                    "Theme::default_dark must reuse cached font_semibold Arc"
                );
            }
            (None, None, None) => {}
            _ => panic!("font_semibold presence mismatch across clone/default_dark"),
        }
    }

    #[test]
    fn theme_text_helpers_handle_nan_and_infinite_inputs_safely() {
        let theme = Theme::default_dark();
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -50.0, 0.0] {
            assert!(theme.line_height(bad, false).is_finite());
            assert!(theme.ascent(bad, true).is_finite());
            assert!(theme.measure_text("Hello", bad, false).is_finite());
            let _ = theme.truncate_single_line("Hello World", bad, bad, false);
            let _ = theme.wrap_two_lines("Hello World Example", bad, bad, true);
            let (w, h, _) = theme.rasterize_line("Hi", bad, false);
            assert!(w.is_finite() && h.is_finite());
        }
    }
}
