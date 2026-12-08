//! Frozen shared contract across all modules (`core-data`, `ui-render`, `win-host`).
//!
//! Keep this file stable so parallel builders integrate without type mismatches.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Unified error type for desktop-folders.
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
}

pub type AppResult<T> = Result<T, AppError>;

/// Edge of the primary monitor work area where the tile dock anchors.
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

/// Semantic kind of a tile item, used for icon/thumbnail strategy and launch behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// Executable, `.lnk`, `.cmd`, `.bat`, `.ps1`
    App,
    /// Directory on disk
    Folder,
    /// Image file (`.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`, `.bmp`, `.ico`) — renders as real thumbnail
    Image,
    /// Internet/Steam shortcut (`.url`)
    Url,
    /// Generic document/file
    #[default]
    File,
    /// Shell namespace object such as Recycle Bin (`shell:RecycleBinFolder`)
    ShellSpecial,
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

/// One Android-style folder tile on the dock.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub items: Vec<TileItem>,
}

/// Root persisted configuration (`%APPDATA%\DesktopFolders\config.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_config_version")]
    pub version: u32,
    #[serde(default)]
    pub dock_edge: DockEdge,
    #[serde(default = "default_hide_main_icons")]
    pub hide_main_icons: bool,
    #[serde(default)]
    pub categories: Vec<Category>,
}

fn default_config_version() -> u32 {
    1
}

fn default_hide_main_icons() -> bool {
    true
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: 1,
            dock_edge: DockEdge::Top,
            hide_main_icons: true,
            categories: Vec::new(),
        }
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

    /// Standard 1080p primary monitor fallback (matches audited main monitor `DISPLAY1`).
    pub fn fallback_primary() -> Self {
        Self {
            name: "\\\\.\\DISPLAY1".to_string(),
            bounds: ScreenRect::new(0, 0, 1920, 1080),
            work_area: ScreenRect::new(0, 0, 1920, 1032),
            dpi: 96,
            is_primary: true,
        }
    }
}

/// Straight (unpremultiplied) RGBA image buffer (4 bytes/pixel: `[R, G, B, A]`).
/// Returned by `icons.rs` and consumed by `render.rs`.
#[derive(Debug, Clone)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Premultiplied BGRA surface buffer (4 bytes/pixel: `[B, G, R, A]`), top-down.
/// Returned by `render.rs` and passed directly to Win32 `UpdateLayeredWindow`.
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

/// Flyout panel lifecycle state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PanelMode {
    #[default]
    Closed,
    /// Opened temporarily via pointer hover; closes when pointer leaves tile + bridge + panel.
    HoverPeek { category_idx: usize },
    /// Opened explicitly via click; accepts keyboard focus until Esc, outside click, or launch.
    Locked {
        category_idx: usize,
        focus_idx: Option<usize>,
    },
}

impl PanelMode {
    pub fn active_category(self) -> Option<usize> {
        match self {
            PanelMode::Closed => None,
            PanelMode::HoverPeek { category_idx } | PanelMode::Locked { category_idx, .. } => {
                Some(category_idx)
            }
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

/// Active in-app item drag state (reordering within a panel or moving to another tile).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragItem {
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

/// Active in-app expanding File Explorer state when drilling into a folder from a category panel.
#[derive(Debug, Clone, PartialEq)]
pub struct ExplorerState {
    /// Originating category index in `AppConfig::categories`.
    pub category_idx: usize,
    /// Directory navigation stack (`stack[0]` is the root folder opened from the category,
    /// and `stack.last()` is the currently viewed directory).
    pub stack: Vec<PathBuf>,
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
    pub fn new(category_idx: usize, root_dir: PathBuf, entries: Vec<ExplorerEntry>) -> Self {
        let focus_idx = (!entries.is_empty()).then_some(0);
        Self {
            category_idx,
            stack: vec![root_dir],
            entries,
            scroll_offset: 0.0,
            hovered_idx: None,
            focus_idx,
            error: None,
        }
    }

    /// Returns the currently displayed directory (top of `stack`).
    pub fn current_dir(&self) -> Option<&Path> {
        self.stack.last().map(PathBuf::as_path)
    }

    /// Human-readable title for the current directory (folder name or root path).
    pub fn title(&self) -> String {
        self.current_dir()
            .map(path_display_name)
            .unwrap_or_else(|| "Explorer".to_string())
    }

    /// Breadcrumb segment labels aligned 1-to-1 with `self.stack` indices
    /// (so `PanelHit::Breadcrumb(i)` maps directly to `self.stack[i]`).
    pub fn breadcrumbs(&self) -> Vec<String> {
        self.stack
            .iter()
            .map(|p| path_display_name(p.as_path()))
            .collect()
    }

    /// Number of directories on the navigation stack (`1` at the root folder).
    pub fn depth(&self) -> usize {
        self.stack.len()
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

/// Complete visual interaction state rendered by `render.rs` and mutated by `app.rs`.
#[derive(Debug, Clone, Default)]
pub struct UiState {
    pub mode: PanelMode,
    pub hovered_tile: Option<usize>,
    /// True when the pointer is hovering over the dock's `+` add-category button.
    pub hovered_add_category: bool,
    pub hovered_item: Option<usize>,
    /// Most recent hovered hit target inside the open panel (for button/breadcrumb hover states).
    pub hovered_panel_hit: Option<PanelHit>,
    /// Highlighted dock tile during external `WM_DROPFILES` or internal drag-move.
    pub drop_target_tile: Option<usize>,
    /// Highlighted open panel during external drop.
    pub drop_target_panel: bool,
    /// When true, displays subtle sort/reorder affordances on tiles and panel items.
    pub edit_mode: bool,
    /// Vertical scroll offset in logical px inside the open panel.
    pub scroll_offset: f32,
    /// Internal drag-to-reorder or drag-to-move-category state.
    pub dragging_item: Option<DragItem>,
    /// Internal drag-to-reorder dock tile state (when `edit_mode` is active).
    pub dragging_tile: Option<usize>,
    /// Optional subtle footer notice (e.g., error or status feedback).
    pub status_banner: Option<String>,
    /// Active in-app expanding File Explorer state when drilling into a folder from a panel.
    pub explorer: Option<ExplorerState>,
}

impl UiState {
    pub fn is_explorer_open(&self) -> bool {
        self.explorer.is_some()
    }
}

/// Hit-test result inside the dock window (logical coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockHit {
    Tile(usize),
    /// The `+` tile/button on the dock to create a new category.
    AddCategory,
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
    /// Back button in the in-app File Explorer header (steps up or returns to category view).
    BackButton,
    /// Clickable breadcrumb segment in the in-app File Explorer header (index into `ExplorerState::stack`).
    Breadcrumb(usize),
    /// `Open in Explorer` button in the in-app File Explorer header.
    OpenInExplorerButton,
    /// An entry tile inside the in-app File Explorer grid (index into `ExplorerState::entries`).
    ExplorerEntry(usize),
    ScrollTrack,
    Background,
    None,
}

/// Single saved Windows Desktop `SysListView32` icon position for reversible stash/restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopIconPos {
    pub name: String,
    pub lv_x: i32,
    pub lv_y: i32,
}

/// Backup manifest persisted at `%APPDATA%\DesktopFolders\icon_positions_backup.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopIconBackup {
    pub virtual_origin_x: i32,
    pub virtual_origin_y: i32,
    pub main_monitor: ScreenRect,
    pub stashed: bool,
    pub icons: Vec<DesktopIconPos>,
}

/// Command-line mode parsed by `main.rs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    /// Normal interactive desktop app mode.
    Run,
    /// Render deterministic PNG previews (dock, hover panel, locked panel, reactions) to `out_dir`.
    Snapshot { out_dir: PathBuf },
    /// Render clean, privacy-safe showcase PNGs to `dir` for the public GitHub README.
    SnapshotDemo(PathBuf),
    /// Immediately restore any backed-up main-monitor desktop icon positions and exit.
    RestoreIcons,
}
