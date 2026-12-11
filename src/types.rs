//! Frozen shared v3 contract across all TileDock modules
//! (`core-data-v3`, `ui-render-v3`, `media-and-menu`, `win-host-v3`).
//!
//! Keep this file stable so parallel builders integrate without type mismatches.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Unified error type for TileDock.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Win32 API error: {0}")]
    Win32(String),
    #[error("Launch error: {0}")]
    Launch(String),
    #[error("Configuration error: {0}")]
    Config(String),
    #[error("Media error: {0}")]
    Media(String),
}

pub type AppResult<T> = Result<T, AppError>;

/// Edge of a monitor work area where a tile dock prefers to anchor / open flyouts from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DockEdge {
    #[default]
    Top,
    Bottom,
    Left,
    Right,
}

impl DockEdge {
    pub fn is_horizontal(self) -> bool {
        matches!(self, DockEdge::Top | DockEdge::Bottom)
    }
}

/// Explicit layout orientation of a dock bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BarOrientation {
    #[default]
    Horizontal,
    Vertical,
}

impl BarOrientation {
    pub fn from_edge(edge: DockEdge) -> Self {
        if edge.is_horizontal() {
            BarOrientation::Horizontal
        } else {
            BarOrientation::Vertical
        }
    }

    pub fn is_horizontal(self) -> bool {
        matches!(self, BarOrientation::Horizontal)
    }
}

/// Semantic kind of a tile item, used for icon/thumbnail strategy, hover previews, and launch behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// Executable, `.lnk`, `.cmd`, `.bat`, `.ps1`
    App,
    /// Directory on disk
    Folder,
    /// Image or animated GIF (`.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`, `.bmp`, `.ico`, `.tif`, `.avif`)
    Image,
    /// Video file (`.mp4`, `.webm`, `.mkv`, `.mov`, `.avi`, `.m4v`, `.wmv`, `.flv`, `.ogv`)
    Video,
    /// Internet/Steam shortcut (`.url`)
    Url,
    /// Generic document/file
    #[default]
    File,
    /// Shell namespace object such as Recycle Bin (`shell:RecycleBinFolder`)
    ShellSpecial,
}

impl ItemKind {
    pub fn is_image(self) -> bool {
        matches!(self, ItemKind::Image)
    }

    pub fn is_video(self) -> bool {
        matches!(self, ItemKind::Video)
    }

    pub fn is_media(self) -> bool {
        matches!(self, ItemKind::Image | ItemKind::Video)
    }
}

/// Returns `true` if `path` has a `.gif` extension (case-insensitive).
pub fn is_gif_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gif"))
}

/// A single shortcut/file/folder pointer inside a category tile.
/// Reordering or removing items only updates config JSON; underlying files are never moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TileItem {
    pub id: String,
    pub label: String,
    pub path: PathBuf,
    #[serde(default)]
    pub kind: ItemKind,
}

/// One Android-style folder tile on a dock bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub items: Vec<TileItem>,
}

/// Configuration for a single dock bar on a specific monitor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockBarConfig {
    pub id: String,
    pub name: String,
    /// Win32 display device name (e.g. `\\.\DISPLAY1`, `\\.\DISPLAY2`) or `None` for primary monitor.
    #[serde(default)]
    pub monitor_name: Option<String>,
    /// Preferred anchor edge (used when `position` is `None` and as default flyout direction).
    #[serde(default)]
    pub dock_edge: DockEdge,
    /// Explicit bar orientation (`Horizontal` | `Vertical`).
    #[serde(default)]
    pub orientation: BarOrientation,
    /// Optional grid-snapped position `(x, y)` in logical pixels relative to the target monitor's
    /// `work_area` top-left. `None` centers automatically along `dock_edge`.
    #[serde(default)]
    pub position: Option<(i32, i32)>,
    /// When `true` (default), accidental dragging is prevented; unlock via bar menu to move.
    #[serde(default = "default_bar_locked")]
    pub locked: bool,
    /// When `true`, hides categorized Windows Desktop `SysListView32` icons on this bar's monitor
    /// via reversible off-screen parking (zero `SetWindowRgn` cutouts, zero ghost marquee boxes).
    #[serde(default)]
    pub hide_monitor_icons: bool,
    /// Category folder tiles displayed on this bar.
    #[serde(default)]
    pub categories: Vec<Category>,
}

fn default_bar_locked() -> bool {
    true
}

impl Default for DockBarConfig {
    fn default() -> Self {
        Self {
            id: "main".to_string(),
            name: "Main Bar".to_string(),
            monitor_name: None,
            dock_edge: DockEdge::Top,
            orientation: BarOrientation::Horizontal,
            position: None,
            locked: true,
            hide_monitor_icons: true,
            categories: Vec::new(),
        }
    }
}

/// Root persisted configuration (`%APPDATA%\DesktopFolders\config.json` — backwards-compatible with v1/v2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_config_version")]
    pub version: u32,
    /// v3 multi-bar array (source of truth after `normalize_bars()`).
    #[serde(default)]
    pub bars: Vec<DockBarConfig>,
    /// Legacy v1/v2 fields accepted on deserialization and migrated into `bars[0]` via `normalize_bars()`.
    #[serde(default, skip_serializing)]
    pub dock_edge: DockEdge,
    #[serde(default = "default_hide_main_icons", skip_serializing)]
    pub hide_main_icons: bool,
    #[serde(default, skip_serializing)]
    pub categories: Vec<Category>,
}

fn default_config_version() -> u32 {
    3
}

fn default_hide_main_icons() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: 3,
            bars: vec![DockBarConfig::default()],
            dock_edge: DockEdge::Top,
            hide_main_icons: true,
            categories: Vec::new(),
        }
    }
}

impl AppConfig {
    /// Migrates legacy v1/v2 flat configs (`categories`, `dock_edge`, `hide_main_icons`) into `bars[0]`
    /// and guarantees at least one bar exists with valid orientation & unique IDs.
    pub fn normalize_bars(&mut self) {
        if self.bars.is_empty() {
            let edge = self.dock_edge;
            let bar = DockBarConfig {
                id: "main".to_string(),
                name: "Main Bar".to_string(),
                monitor_name: None,
                dock_edge: edge,
                orientation: BarOrientation::from_edge(edge),
                position: None,
                locked: true,
                hide_monitor_icons: self.hide_main_icons,
                categories: std::mem::take(&mut self.categories),
            };
            self.bars.push(bar);
        } else if !self.categories.is_empty() {
            // If a hybrid file somehow has both, append legacy categories only when bar 0 is empty.
            if self.bars[0].categories.is_empty() {
                self.bars[0].categories = std::mem::take(&mut self.categories);
            } else {
                self.categories.clear();
            }
        }
        self.version = 3;
    }

    pub fn bar(&self, bar_idx: usize) -> Option<&DockBarConfig> {
        self.bars.get(bar_idx)
    }

    pub fn bar_mut(&mut self, bar_idx: usize) -> Option<&mut DockBarConfig> {
        self.bars.get_mut(bar_idx)
    }

    pub fn primary_bar(&self) -> Option<&DockBarConfig> {
        self.bars.first()
    }

    pub fn primary_bar_mut(&mut self) -> Option<&mut DockBarConfig> {
        self.bars.first_mut()
    }

    /// Iterates over every category across all bars yielding `(bar_idx, cat_idx, &Category)`.
    pub fn all_categories(&self) -> impl Iterator<Item = (usize, usize, &Category)> {
        self.bars.iter().enumerate().flat_map(|(b_idx, bar)| {
            bar.categories
                .iter()
                .enumerate()
                .map(move |(c_idx, cat)| (b_idx, c_idx, cat))
        })
    }
}

/// 2D point in logical or physical coordinates (documented at call sites).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// Axis-aligned floating-point rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn center(self) -> Point {
        Point::new(self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    pub fn contains(self, pt: Point) -> bool {
        pt.x >= self.x && pt.x <= self.right() && pt.y >= self.y && pt.y <= self.bottom()
    }

    pub fn inflate(self, pad: f32) -> Self {
        Self::new(
            self.x - pad,
            self.y - pad,
            (self.w + pad * 2.0).max(0.0),
            (self.h + pad * 2.0).max(0.0),
        )
    }

    pub fn union(self, other: Self) -> Self {
        let left = self.x.min(other.x);
        let top = self.y.min(other.y);
        let right = self.right().max(other.right());
        let bottom = self.bottom().max(other.bottom());
        Self::new(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
    }
}

/// Integer screen-coordinate rectangle (Win32 `RECT` equivalent, physical pixels).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ScreenRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub fn width(self) -> i32 {
        (self.right - self.left).max(0)
    }

    pub fn height(self) -> i32 {
        (self.bottom - self.top).max(0)
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub fn to_rect(self) -> Rect {
        Rect::new(
            self.left as f32,
            self.top as f32,
            self.width() as f32,
            self.height() as f32,
        )
    }
}

/// Physical monitor geometry and DPI metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    pub name: String,
    pub bounds: ScreenRect,
    pub work_area: ScreenRect,
    pub dpi: u32,
    pub is_primary: bool,
}

impl MonitorInfo {
    pub fn dpi_scale(&self) -> f32 {
        (self.dpi.max(96) as f32) / 96.0
    }

    /// Standard 1080p primary monitor fallback.
    pub fn fallback_primary() -> Self {
        Self {
            name: "\\\\.\\DISPLAY1".to_string(),
            bounds: ScreenRect::new(0, 0, 1920, 1080),
            work_area: ScreenRect::new(0, 0, 1920, 1032),
            dpi: 96,
            is_primary: true,
        }
    }

    /// Short human-friendly display label (e.g. `DISPLAY1` from `\\.\DISPLAY1`).
    pub fn short_name(&self) -> &str {
        self.name.trim_start_matches("\\\\.\\")
    }
}

/// Straight (unpremultiplied) RGBA image buffer (4 bytes/pixel: `[R, G, B, A]`).
/// Returned by `icons.rs` and `media.rs`, consumed by `render.rs`.
#[derive(Debug, Clone)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Premultiplied BGRA surface buffer (4 bytes/pixel: `[B, G, R, A]`), top-down.
/// Returned by `render.rs` and `menu.rs`, passed directly to Win32 `UpdateLayeredWindow`.
#[derive(Debug, Clone)]
pub struct BgraSurface {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl BgraSurface {
    pub fn empty(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0u8; (width as usize) * (height as usize) * 4],
        }
    }

    /// Convert premultiplied BGRA back to straight RGBA (for PNG export / visual snapshots).
    pub fn to_straight_rgba(&self) -> Vec<u8> {
        let mut out = vec![0u8; self.pixels.len()];
        for (src, dst) in self.pixels.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
            let b = src[0];
            let g = src[1];
            let r = src[2];
            let a = src[3];
            if a == 0 {
                dst.copy_from_slice(&[0, 0, 0, 0]);
            } else if a == 255 {
                dst[0] = r;
                dst[1] = g;
                dst[2] = b;
                dst[3] = 255;
            } else {
                let af = a as f32 / 255.0;
                dst[0] = ((r as f32 / af).round().clamp(0.0, 255.0)) as u8;
                dst[1] = ((g as f32 / af).round().clamp(0.0, 255.0)) as u8;
                dst[2] = ((b as f32 / af).round().clamp(0.0, 255.0)) as u8;
                dst[3] = a;
            }
        }
        out
    }
}

/// Read-only icon & thumbnail lookup interface used by the renderer.
pub trait IconProvider {
    /// Returns a cached straight-RGBA icon/thumbnail of approximately `size_px × size_px`,
    /// or `None` if still loading asynchronously (renderer draws a clean placeholder).
    fn get(&self, path: &Path, kind: ItemKind, size_px: u32) -> Option<Arc<RgbaImage>>;
}

/// Dummy provider for unit tests that only exercise layout & rendering geometry.
pub struct NoopIconProvider;

impl IconProvider for NoopIconProvider {
    fn get(&self, _path: &Path, _kind: ItemKind, _size_px: u32) -> Option<Arc<RgbaImage>> {
        None
    }
}

/// Magnetic/grid alignment snap guide active while dragging an unlocked dock bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapGuide {
    EdgeStart,
    Center,
    EdgeEnd,
    Grid,
}

/// Live drag state when repositioning an unlocked dock bar across connected monitors.
#[derive(Debug, Clone, PartialEq)]
pub struct BarDragState {
    pub bar_idx: usize,
    pub grab_offset_px: Point,
    pub target_monitor_name: String,
    pub snapped_rel_pos: (i32, i32),
    pub inferred_edge: DockEdge,
    pub snapped_x: Option<SnapGuide>,
    pub snapped_y: Option<SnapGuide>,
    pub hint_label: String,
}

/// Flyout panel lifecycle state (multi-bar aware).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PanelMode {
    #[default]
    Closed,
    /// Opened temporarily via pointer hover; closes when pointer leaves tile + bridge + panel.
    HoverPeek {
        bar_idx: usize,
        category_idx: usize,
    },
    /// Opened explicitly via click; accepts keyboard focus until Esc, outside click, or launch.
    Locked {
        bar_idx: usize,
        category_idx: usize,
        focus_idx: Option<usize>,
    },
}

impl PanelMode {
    pub fn active_bar(self) -> Option<usize> {
        match self {
            PanelMode::Closed => None,
            PanelMode::HoverPeek { bar_idx, .. } | PanelMode::Locked { bar_idx, .. } => {
                Some(bar_idx)
            }
        }
    }

    pub fn active_category(self) -> Option<usize> {
        match self {
            PanelMode::Closed => None,
            PanelMode::HoverPeek { category_idx, .. }
            | PanelMode::Locked { category_idx, .. } => Some(category_idx),
        }
    }

    pub fn active_target(self) -> Option<(usize, usize)> {
        match self {
            PanelMode::Closed => None,
            PanelMode::HoverPeek {
                bar_idx,
                category_idx,
            }
            | PanelMode::Locked {
                bar_idx,
                category_idx,
                ..
            } => Some((bar_idx, category_idx)),
        }
    }

    pub fn is_open(self) -> bool {
        !matches!(self, PanelMode::Closed)
    }

    pub fn is_locked(self) -> bool {
        matches!(self, PanelMode::Locked { .. })
    }

    pub fn focus_idx(self) -> Option<usize> {
        match self {
            PanelMode::Locked { focus_idx, .. } => focus_idx,
            _ => None,
        }
    }
}

/// Active in-app item drag state (reordering within a panel or moving to another tile/bar).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragItem {
    pub from_bar: usize,
    pub from_category: usize,
    pub item_idx: usize,
    pub pointer_screen: Point,
}

/// A single directory entry (subfolder or file) inside the in-app File Explorer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplorerEntry {
    pub name: String,
    pub path: PathBuf,
    pub kind: ItemKind,
    pub is_dir: bool,
    pub size_bytes: Option<u64>,
}

/// Active in-app expanding File Explorer state with browser-style Back/Forward history.
#[derive(Debug, Clone, PartialEq)]
pub struct ExplorerState {
    /// Originating bar index in `AppConfig::bars`.
    pub bar_idx: usize,
    /// Originating category index in `AppConfig::bars[bar_idx].categories`.
    pub category_idx: usize,
    /// Initial folder opened from the category (breadcrumb root).
    pub root_dir: PathBuf,
    /// Breadcrumb chain from `root_dir` down to current directory.
    pub stack: Vec<PathBuf>,
    /// Browser-style visited directory history (`history[history_idx]` is current).
    pub history: Vec<PathBuf>,
    /// Current cursor inside `history`.
    pub history_idx: usize,
    /// Sorted directory entries currently displayed (folders first, then files).
    pub entries: Vec<ExplorerEntry>,
    /// Vertical scroll offset in logical pixels inside the explorer grid.
    pub scroll_offset: f32,
    /// Currently hovered entry index in `entries`.
    pub hovered_idx: Option<usize>,
    /// Currently keyboard-focused entry index in `entries`.
    pub focus_idx: Option<usize>,
    /// Optional non-fatal directory read error (e.g., access denied).
    pub error: Option<String>,
}

impl ExplorerState {
    /// Creates a new explorer state rooted at `root_dir` with preloaded `entries`.
    pub fn new(
        bar_idx: usize,
        category_idx: usize,
        root_dir: PathBuf,
        entries: Vec<ExplorerEntry>,
    ) -> Self {
        let focus_idx = (!entries.is_empty()).then_some(0);
        Self {
            bar_idx,
            category_idx,
            root_dir: root_dir.clone(),
            stack: vec![root_dir.clone()],
            history: vec![root_dir],
            history_idx: 0,
            entries,
            scroll_offset: 0.0,
            hovered_idx: None,
            focus_idx,
            error: None,
        }
    }

    /// Returns the currently displayed directory (`history[history_idx]`).
    pub fn current_dir(&self) -> Option<&Path> {
        self.history
            .get(self.history_idx)
            .or_else(|| self.stack.last())
            .map(PathBuf::as_path)
    }

    /// Human-readable title for the current directory (folder name or root path).
    pub fn title(&self) -> String {
        self.current_dir()
            .map(path_display_name)
            .unwrap_or_else(|| "Explorer".to_string())
    }

    /// Breadcrumb segment labels aligned 1-to-1 with `self.stack` indices.
    pub fn breadcrumbs(&self) -> Vec<String> {
        self.stack
            .iter()
            .map(|p| path_display_name(p.as_path()))
            .collect()
    }

    /// Number of directories on the breadcrumb stack (`1` at the root folder).
    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    /// True if stepping Back moves to a previous directory in history (false means Back exits to category).
    pub fn can_go_back_in_history(&self) -> bool {
        self.history_idx > 0
    }

    /// Always true in explorer: either steps back in history or returns to parent category view.
    pub fn can_go_back(&self) -> bool {
        true
    }

    /// True if Forward history (`XBUTTON2` / `Alt+Right` / `→`) is available.
    pub fn can_go_forward(&self) -> bool {
        self.history_idx + 1 < self.history.len()
    }

    /// Navigates to `dir`, truncating any forward branch and rebuilding `stack` from `root_dir`.
    pub fn navigate_to(&mut self, dir: PathBuf) {
        if self.current_dir() == Some(dir.as_path()) {
            return;
        }
        self.history.truncate(self.history_idx + 1);
        self.history.push(dir.clone());
        self.history_idx = self.history.len() - 1;
        self.rebuild_stack_for(&dir);
    }

    /// Steps backward in browser history, returning the target directory or `None` if at history start
    /// (caller should exit explorer back to category view).
    pub fn go_back(&mut self) -> Option<PathBuf> {
        if self.history_idx == 0 {
            return None;
        }
        self.history_idx -= 1;
        let dir = self.history[self.history_idx].clone();
        self.rebuild_stack_for(&dir);
        Some(dir)
    }

    /// Steps forward in browser history, returning the target directory if available.
    pub fn go_forward(&mut self) -> Option<PathBuf> {
        if self.history_idx + 1 >= self.history.len() {
            return None;
        }
        self.history_idx += 1;
        let dir = self.history[self.history_idx].clone();
        self.rebuild_stack_for(&dir);
        Some(dir)
    }

    /// Navigates to breadcrumb segment `seg_idx` (`1..=stack.len()`), pushing to history cleanly.
    /// Returns `None` if `seg_idx == 0` (caller exits to category) or out of range.
    pub fn go_breadcrumb(&mut self, seg_idx: usize) -> Option<PathBuf> {
        if seg_idx == 0 || seg_idx > self.stack.len() {
            return None;
        }
        let target = self.stack[seg_idx - 1].clone();
        if self.current_dir() == Some(target.as_path()) {
            return None;
        }
        self.navigate_to(target.clone());
        Some(target)
    }

    fn rebuild_stack_for(&mut self, target: &Path) {
        let mut chain = vec![self.root_dir.clone()];
        if let Ok(rel) = target.strip_prefix(&self.root_dir) {
            let mut acc = self.root_dir.clone();
            for comp in rel.components() {
                if let Component::Normal(part) = comp {
                    acc = acc.join(part);
                    chain.push(acc.clone());
                }
            }
        } else if target != self.root_dir {
            chain.push(target.to_path_buf());
        }
        self.stack = chain;
    }
}

fn path_display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let s = path.to_string_lossy();
            let trimmed = s.trim_end_matches(['\\', '/']);
            if trimmed.is_empty() {
                s.into_owned()
            } else {
                trimmed.to_string()
            }
        })
}

/// Where the in-app Media Viewer was launched from (so Back returns cleanly).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaViewerOrigin {
    Category { bar_idx: usize, category_idx: usize },
    Explorer { bar_idx: usize, category_idx: usize },
}

/// Lightweight media reference inside a Media Viewer sibling playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaItemRef {
    pub label: String,
    pub path: PathBuf,
    pub kind: ItemKind,
}

/// Active built-in Image / GIF / Video Viewer state inside the expanded `panel_hwnd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaViewerState {
    pub origin: MediaViewerOrigin,
    /// Ordered sibling media items (Images + Videos) from the originating category or folder.
    pub playlist: Vec<MediaItemRef>,
    /// Active item index in `playlist`.
    pub current_idx: usize,
    pub muted: bool,
    pub paused: bool,
}

impl MediaViewerState {
    pub fn current(&self) -> Option<&MediaItemRef> {
        self.playlist.get(self.current_idx)
    }

    pub fn can_prev(&self) -> bool {
        self.playlist.len() > 1
    }

    pub fn can_next(&self) -> bool {
        self.playlist.len() > 1
    }

    pub fn step_prev(&mut self) -> bool {
        if self.playlist.len() <= 1 {
            return false;
        }
        self.current_idx = if self.current_idx == 0 {
            self.playlist.len() - 1
        } else {
            self.current_idx - 1
        };
        true
    }

    pub fn step_next(&mut self) -> bool {
        if self.playlist.len() <= 1 {
            return false;
        }
        self.current_idx = (self.current_idx + 1) % self.playlist.len();
        true
    }
}

/// Current decoded frame + playback metadata produced by `media::MediaEngine`.
#[derive(Debug, Clone)]
pub struct MediaFrame {
    pub image: Arc<RgbaImage>,
    /// Original media dimensions `(width, height)` in pixels.
    pub source_dims: (u32, u32),
    pub is_video: bool,
    pub is_animated: bool,
    pub muted: bool,
    pub paused: bool,
    pub ffmpeg_available: bool,
}

/// Active hover enlarge / muted video preview state for `preview_hwnd`.
#[derive(Debug, Clone, PartialEq)]
pub struct HoverPreviewState {
    pub path: PathBuf,
    pub label: String,
    pub kind: ItemKind,
    /// Physical screen rect of the hovered item cell inside `panel_hwnd`.
    pub item_screen_rect: Rect,
    pub muted: bool,
}

/// Declarative entry for the custom dark-glass `PopupMenuWindow` (`src/menu.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuEntry {
    Action {
        id: u32,
        label: String,
        checked: bool,
        enabled: bool,
        danger: bool,
        shortcut: Option<String>,
    },
    Submenu {
        label: String,
        enabled: bool,
        items: Vec<MenuEntry>,
    },
    Separator,
}

impl MenuEntry {
    pub fn action(id: u32, label: impl Into<String>) -> Self {
        Self::Action {
            id,
            label: label.into(),
            checked: false,
            enabled: true,
            danger: false,
            shortcut: None,
        }
    }

    pub fn action_enabled(id: u32, label: impl Into<String>, enabled: bool) -> Self {
        Self::Action {
            id,
            label: label.into(),
            checked: false,
            enabled,
            danger: false,
            shortcut: None,
        }
    }

    pub fn checked(id: u32, label: impl Into<String>, checked: bool) -> Self {
        Self::Action {
            id,
            label: label.into(),
            checked,
            enabled: true,
            danger: false,
            shortcut: None,
        }
    }

    pub fn danger(id: u32, label: impl Into<String>, enabled: bool) -> Self {
        Self::Action {
            id,
            label: label.into(),
            checked: false,
            enabled,
            danger: true,
            shortcut: None,
        }
    }

    pub fn submenu(label: impl Into<String>, items: Vec<MenuEntry>, enabled: bool) -> Self {
        Self::Submenu {
            label: label.into(),
            enabled,
            items,
        }
    }

    pub fn separator() -> Self {
        Self::Separator
    }
}

/// Hit-test result inside a dock bar window (logical coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockHit {
    Tile(usize),
    /// The `+` tile/button on the dock to create a new category.
    AddCategory,
    /// Leading pagination chevron (`‹` horizontal / `˄` vertical) when tiles overflow.
    ScrollPrev,
    /// Trailing pagination chevron (`›` horizontal / `˅` vertical) when tiles overflow.
    ScrollNext,
    /// Bar menu / drag grip handle on the leading edge of the bar.
    DragHandle,
    /// Clickable `Lock` pill shown when a bar is unlocked.
    LockToggle,
    Background,
    None,
}

/// Hit-test result inside the flyout panel window (logical coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelHit {
    Item(usize),
    Header,
    EditToggle,
    /// `+ Add` button in the category panel header.
    AddItemsButton,
    /// `←` Back button in the in-app File Explorer header.
    BackButton,
    /// `→` Forward button in the in-app File Explorer header.
    ForwardButton,
    /// Clickable breadcrumb segment in the in-app File Explorer header (0 = category, k >= 1 = stack[k - 1]).
    Breadcrumb(usize),
    /// `Explorer ↗` button in the in-app File Explorer header.
    OpenInExplorerButton,
    /// An entry tile inside the in-app File Explorer grid (index into `ExplorerState::entries`).
    ExplorerEntry(usize),
    /// `← Back` button inside the built-in Media Viewer header.
    MediaBack,
    /// `◀ Prev` button inside the built-in Media Viewer.
    MediaPrev,
    /// `Next ▶` button inside the built-in Media Viewer.
    MediaNext,
    /// `Play / Pause` toggle inside the built-in Media Viewer.
    MediaPlayPause,
    /// `Mute / Unmute` toggle inside the built-in Media Viewer.
    MediaToggleMute,
    /// `Open Externally ↗` button inside the built-in Media Viewer header.
    MediaOpenExternal,
    /// Main image/GIF/video stage area inside the built-in Media Viewer.
    MediaStage,
    ScrollTrack,
    Background,
    None,
}

/// Complete visual interaction state rendered by `render.rs` and mutated by `app.rs`.
#[derive(Debug, Clone, Default)]
pub struct UiState {
    pub mode: PanelMode,
    /// Which dock bar currently has pointer hover (`Some(bar_idx)`).
    pub hovered_bar_idx: Option<usize>,
    /// Most recent hovered hit target on `hovered_bar_idx`.
    pub hovered_dock_hit: Option<DockHit>,
    pub hovered_tile: Option<usize>,
    /// True when the pointer is hovering over the dock's `+` add-category button.
    pub hovered_add_category: bool,
    pub hovered_item: Option<usize>,
    /// Most recent hovered hit target inside the open panel (for button/breadcrumb/viewer hover states).
    pub hovered_panel_hit: Option<PanelHit>,
    /// Highlighted dock tile `(bar_idx, category_idx)` during external drop or internal drag-move.
    pub drop_target_tile: Option<(usize, usize)>,
    /// Highlighted open panel during external drop.
    pub drop_target_panel: bool,
    /// When true, displays subtle sort/reorder affordances on tiles and panel items.
    pub edit_mode: bool,
    /// Vertical scroll offset in logical px inside the open category panel.
    pub scroll_offset: f32,
    /// Per-bar tile pagination scroll offsets in logical px (aligned by `bar_idx`).
    pub bar_scroll_offsets: Vec<f32>,
    /// Internal drag-to-reorder or drag-to-move-category state.
    pub dragging_item: Option<DragItem>,
    /// Internal drag-to-reorder dock tile state `(bar_idx, category_idx)` when `edit_mode` is active.
    pub dragging_tile: Option<(usize, usize)>,
    /// Active unlocked dock bar drag-to-move state.
    pub dragging_bar: Option<BarDragState>,
    /// Optional subtle footer notice (e.g., error or status feedback).
    pub status_banner: Option<String>,
    /// Active in-app expanding File Explorer state when drilling into a folder from a panel.
    pub explorer: Option<ExplorerState>,
    /// Active built-in Media Viewer state inside `panel_hwnd` (layered over category or explorer).
    pub media_viewer: Option<MediaViewerState>,
    /// Active hover-enlarge / muted video preview state shown in `preview_hwnd`.
    pub hover_preview: Option<HoverPreviewState>,
}

impl UiState {
    pub fn is_explorer_open(&self) -> bool {
        self.explorer.is_some()
    }

    pub fn is_media_viewer_open(&self) -> bool {
        self.media_viewer.is_some()
    }

    pub fn bar_scroll_offset(&self, bar_idx: usize) -> f32 {
        self.bar_scroll_offsets.get(bar_idx).copied().unwrap_or(0.0)
    }

    pub fn set_bar_scroll_offset(&mut self, bar_idx: usize, offset: f32) {
        if self.bar_scroll_offsets.len() <= bar_idx {
            self.bar_scroll_offsets.resize(bar_idx + 1, 0.0);
        }
        self.bar_scroll_offsets[bar_idx] = offset.max(0.0);
    }
}

/// Single saved Windows Desktop `SysListView32` icon position for reversible stash/restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopIconPos {
    pub name: String,
    pub lv_x: i32,
    pub lv_y: i32,
}

/// Backup manifest persisted at `%APPDATA%\TileDock\icon_positions_backup.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopIconBackup {
    pub virtual_origin_x: i32,
    pub virtual_origin_y: i32,
    pub main_monitor: ScreenRect,
    pub stashed: bool,
    #[serde(default)]
    pub had_snap_to_grid: bool,
    pub icons: Vec<DesktopIconPos>,
}

/// Command-line mode parsed by `main.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    /// Default interactive launch: runs the zero-overhead Guardian supervisor which spawns `--worker`.
    Run,
    /// Runs the interactive desktop worker process (spawned by the Guardian supervisor).
    RunWorker,
    /// Runs the interactive desktop worker directly without the Guardian supervisor (`--no-watchdog`).
    RunDirect,
    /// Render deterministic PNG previews (dock, hover panel, locked panel, media viewer, etc.) to `out_dir`.
    Snapshot { out_dir: PathBuf },
    /// Render clean, privacy-safe showcase PNGs to `dir` for the public GitHub README.
    SnapshotDemo(PathBuf),
    /// Immediately restore any backed-up main-monitor desktop icon positions and exit.
    RestoreIcons,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_v1_config_migrates_into_v3_bars() {
        let json = r#"{
            "version": 1,
            "dock_edge": "left",
            "hide_main_icons": false,
            "categories": [
                { "id": "games", "name": "Games", "items": [] }
            ]
        }"#;
        let mut cfg: AppConfig = serde_json::from_str(json).unwrap();
        cfg.normalize_bars();
        assert_eq!(cfg.version, 3);
        assert_eq!(cfg.bars.len(), 1);
        assert_eq!(cfg.bars[0].dock_edge, DockEdge::Left);
        assert_eq!(cfg.bars[0].orientation, BarOrientation::Vertical);
        assert!(!cfg.bars[0].hide_monitor_icons);
        assert!(cfg.bars[0].locked);
        assert_eq!(cfg.bars[0].categories.len(), 1);
        assert_eq!(cfg.bars[0].categories[0].name, "Games");

        // Serializing v3 omits legacy flat fields
        let out = serde_json::to_string(&cfg).unwrap();
        assert!(out.contains("\"bars\""));
        assert!(!out.contains("\"hide_main_icons\""));
    }

    #[test]
    fn explorer_browser_back_forward_history_works() {
        let root = PathBuf::from(r"C:\Demo");
        let sub_a = root.join("SubA");
        let sub_b = sub_a.join("SubB");
        let sub_c = root.join("SubC");

        let mut exp = ExplorerState::new(0, 1, root.clone(), Vec::new());
        assert!(!exp.can_go_forward());
        assert_eq!(exp.current_dir(), Some(root.as_path()));

        exp.navigate_to(sub_a.clone());
        exp.navigate_to(sub_b.clone());
        assert_eq!(exp.stack, vec![root.clone(), sub_a.clone(), sub_b.clone()]);
        assert_eq!(exp.go_back(), Some(sub_a.clone()));
        assert!(exp.can_go_forward());
        assert_eq!(exp.stack, vec![root.clone(), sub_a.clone()]);
        assert_eq!(exp.go_forward(), Some(sub_b.clone()));
        assert!(!exp.can_go_forward());

        // Navigating to a new branch truncates forward history
        assert_eq!(exp.go_back(), Some(sub_a.clone()));
        exp.navigate_to(sub_c.clone());
        assert!(!exp.can_go_forward());
        assert_eq!(exp.stack, vec![root.clone(), sub_c.clone()]);
        assert_eq!(exp.go_back(), Some(sub_a));
        assert_eq!(exp.go_back(), Some(root));
        assert_eq!(exp.go_back(), None);
    }

    #[test]
    fn media_viewer_playlist_cycles_cleanly() {
        let mut mv = MediaViewerState {
            origin: MediaViewerOrigin::Category {
                bar_idx: 0,
                category_idx: 2,
            },
            playlist: vec![
                MediaItemRef {
                    label: "A".into(),
                    path: PathBuf::from("a.png"),
                    kind: ItemKind::Image,
                },
                MediaItemRef {
                    label: "B".into(),
                    path: PathBuf::from("b.webm"),
                    kind: ItemKind::Video,
                },
            ],
            current_idx: 0,
            muted: false,
            paused: false,
        };
        assert!(mv.step_prev());
        assert_eq!(mv.current_idx, 1);
        assert!(mv.step_next());
        assert_eq!(mv.current_idx, 0);
    }
}
