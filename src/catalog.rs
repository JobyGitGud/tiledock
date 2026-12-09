//! Pure in-memory config sorting, multi-bar CRUD operations, and read-only directory/Desktop
//! scanning (never moves or deletes underlying files on disk).
//!
//! Owned by Builder A (`core-data-v3`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::types::{
    AppConfig, AppResult, BarOrientation, Category, DockBarConfig, DockEdge, ExplorerEntry,
    ItemKind, TileItem,
};

/// Normalizes a path into a case-insensitive deduplication key without touching disk.
pub(crate) fn normalize_path_key(path: &Path) -> String {
    let mut s = path.to_string_lossy().replace('/', "\\").to_lowercase();
    while s.len() > 3 && s.ends_with('\\') {
        s.pop();
    }
    s
}

/// Returns true for hidden Windows Desktop metadata files that should be ignored.
pub(crate) fn is_ignored_desktop_file(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "desktop.ini" | "thumbs.db"
    )
}

/// Scans one or more directories (in priority order), skipping `desktop.ini` / `thumbs.db`
/// and deduplicating entries that share the same filename (case-insensitive, first dir wins).
pub(crate) fn scan_deduplicated_desktop_dirs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut out = Vec::new();

    for dir in dirs {
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            continue;
        };

        // Collect and sort entries within each directory for deterministic order.
        let mut dir_entries: Vec<(String, PathBuf)> = read_dir
            .filter_map(|res| res.ok())
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.is_empty() || is_ignored_desktop_file(&name) {
                    return None;
                }
                Some((name, entry.path()))
            })
            .collect();

        dir_entries.sort_by(|a, b| {
            a.0.to_ascii_lowercase()
                .cmp(&b.0.to_ascii_lowercase())
                .then_with(|| a.0.cmp(&b.0))
        });

        for (name, path) in dir_entries {
            let name_key = name.to_ascii_lowercase();
            let path_key = normalize_path_key(&path);
            if seen_names.insert(name_key) && seen_paths.insert(path_key) {
                out.push(path);
            }
        }
    }

    out
}

/// Returns the current user's Desktop and Public Desktop directories (User Desktop first).
pub(crate) fn desktop_scan_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(2);
    if let Some(user_profile) = std::env::var_os("USERPROFILE") {
        dirs.push(PathBuf::from(user_profile).join("Desktop"));
    }
    if let Some(public_dir) = std::env::var_os("PUBLIC") {
        let pub_desktop = PathBuf::from(public_dir).join("Desktop");
        let already = dirs
            .iter()
            .any(|d| normalize_path_key(d) == normalize_path_key(&pub_desktop));
        if !already {
            dirs.push(pub_desktop);
        }
    }
    dirs
}

/// Converts a display name into a clean lowercase slug suitable for config IDs.
fn slugify(input: &str) -> String {
    let mut slug = String::with_capacity(input.len());
    let mut prev_dash = false;
    for ch in input.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "item".to_string()
    } else {
        slug
    }
}

fn unique_bar_id(config: &AppConfig, name: &str) -> String {
    let base = slugify(name);
    let exists = |candidate: &str| config.bars.iter().any(|b| b.id == candidate);
    if !exists(&base) {
        return base;
    }
    for n in 2u32.. {
        let candidate = format!("{base}-{n}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    base
}

fn unique_item_id(config: &AppConfig, cat_id: &str, label: &str) -> String {
    let base = format!("{}-{}", slugify(cat_id), slugify(label));
    let exists = |candidate: &str| {
        config
            .all_categories()
            .any(|(_, _, c)| c.items.iter().any(|i| i.id == candidate))
    };
    if !exists(&base) {
        return base;
    }
    for n in 2u32.. {
        let candidate = format!("{base}-{n}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    base
}

fn unique_category_id(config: &AppConfig, name: &str) -> String {
    let base = slugify(name);
    let exists = |candidate: &str| config.all_categories().any(|(_, _, c)| c.id == candidate);
    if !exists(&base) {
        return base;
    }
    for n in 2u32.. {
        let candidate = format!("{base}-{n}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    base
}

/// Infers `ItemKind` from a filesystem path / extension / shell prefix.
pub fn infer_item_kind(path: &Path) -> ItemKind {
    let raw = path.to_string_lossy();
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("shell:") || lower.starts_with("::{") {
        return ItemKind::ShellSpecial;
    }

    if path.is_dir() {
        return ItemKind::Folder;
    }

    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        match ext.to_ascii_lowercase().as_str() {
            "lnk" | "exe" | "cmd" | "bat" | "ps1" | "com" | "msi" | "appref-ms" => {
                return ItemKind::App;
            }
            "url" => return ItemKind::Url,
            "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff" | "avif" => {
                return ItemKind::Image;
            }
            "mp4" | "webm" | "mkv" | "mov" | "avi" | "m4v" | "wmv" | "flv" | "ogv" => {
                return ItemKind::Video;
            }
            _ => {}
        }
    }

    ItemKind::File
}

fn strip_known_suffix<'a>(name: &'a str, suffixes: &[&str]) -> &'a str {
    let lower = name.to_ascii_lowercase();
    for suffix in suffixes {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            let split = name.len() - suffix.len();
            if let Some(prefix) = name.get(..split) {
                return prefix;
            }
        }
    }
    name
}

/// Produces a clean display label from a path (strips `.lnk`/`.url`/`.cmd`/`.bat`/`.exe` suffixes cleanly).
pub fn infer_label(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let lower = raw.to_ascii_lowercase();
    if lower == "shell:recyclebinfolder"
        || lower == "::{645ff040-5081-101b-9f08-00aa002f954e}"
    {
        return "Recycle Bin".to_string();
    }
    if lower.starts_with("shell:") {
        if let Some(rest) = raw.get("shell:".len()..) {
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }

    let file_name = match path.file_name().and_then(|s| s.to_str()) {
        Some(name) if !name.is_empty() => name,
        _ => return raw.into_owned(),
    };

    // Directories keep their exact full name (even if it contains dots).
    if path.is_dir() {
        return file_name.to_string();
    }

    // Strip shortcut wrapper first (e.g. `.lnk` or `.url`), then script/executable suffix
    // so `Deploy.bat.lnk` -> `Deploy` and `Code Editor.lnk` -> `Code Editor`.
    let after_shortcut = strip_known_suffix(file_name, &[".lnk", ".url", ".appref-ms"]);
    let after_exec =
        strip_known_suffix(after_shortcut, &[".cmd", ".bat", ".exe", ".ps1", ".com", ".msi"]);
    if after_exec != file_name {
        return after_exec.to_string();
    }

    // For images, videos, and generic files, strip the final extension if a non-empty stem exists.
    path.file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| file_name.to_string())
}

// ---------------------------------------------------------------------------
// Multi-bar CRUD (v3) — purely in-memory config JSON mutations, NEVER touches disk
// ---------------------------------------------------------------------------

/// Appends a new dock bar to `cfg.bars` and returns its index.
pub fn add_bar(
    cfg: &mut AppConfig,
    name: impl Into<String>,
    monitor_name: Option<String>,
    edge: DockEdge,
) -> usize {
    let raw_name = name.into();
    let trimmed = raw_name.trim();
    let final_name = if trimmed.is_empty() {
        format!("Bar {}", cfg.bars.len().saturating_add(1))
    } else {
        trimmed.to_string()
    };
    let id = unique_bar_id(cfg, &final_name);
    cfg.bars.push(DockBarConfig {
        id,
        name: final_name,
        monitor_name,
        dock_edge: edge,
        orientation: BarOrientation::from_edge(edge),
        position: None,
        locked: true,
        hide_monitor_icons: false,
        categories: Vec::new(),
    });
    cfg.bars.len() - 1
}

/// Removes a dock bar from `cfg.bars` in config JSON only.
/// Keeps at least 1 bar (`cfg.bars.len() <= 1` returns `None`).
pub fn delete_bar(cfg: &mut AppConfig, bar_idx: usize) -> Option<DockBarConfig> {
    if cfg.bars.len() <= 1 || bar_idx >= cfg.bars.len() {
        return None;
    }
    Some(cfg.bars.remove(bar_idx))
}

/// Appends a new empty category inside `cfg.bars[bar_idx]` and returns its category index.
pub fn add_category_in_bar(
    cfg: &mut AppConfig,
    bar_idx: usize,
    name: impl Into<String>,
) -> Option<usize> {
    if bar_idx >= cfg.bars.len() {
        return None;
    }
    let raw_name = name.into();
    let trimmed = raw_name.trim();
    let final_name = if trimmed.is_empty() {
        "New Folder".to_string()
    } else {
        trimmed.to_string()
    };
    let id = unique_category_id(cfg, &final_name);
    let cats = &mut cfg.bars[bar_idx].categories;
    cats.push(Category {
        id,
        name: final_name,
        items: Vec::new(),
    });
    Some(cats.len() - 1)
}

/// Removes a category from `cfg.bars[bar_idx].categories` in config JSON only (never touches disk).
pub fn delete_category_in_bar(
    cfg: &mut AppConfig,
    bar_idx: usize,
    cat_idx: usize,
) -> Option<Category> {
    let bar = cfg.bars.get_mut(bar_idx)?;
    if cat_idx >= bar.categories.len() {
        return None;
    }
    Some(bar.categories.remove(cat_idx))
}

/// Renames a category tile inside `cfg.bars[bar_idx]` (rejects empty/whitespace-only names).
pub fn rename_category_in_bar(
    cfg: &mut AppConfig,
    bar_idx: usize,
    cat_idx: usize,
    new_name: impl Into<String>,
) -> bool {
    let raw_name = new_name.into();
    let trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(cat) = cfg
        .bars
        .get_mut(bar_idx)
        .and_then(|bar| bar.categories.get_mut(cat_idx))
    else {
        return false;
    };
    cat.name = trimmed.to_string();
    true
}

/// Reorders a category tile along `cfg.bars[bar_idx]`.
pub fn reorder_category_in_bar(
    cfg: &mut AppConfig,
    bar_idx: usize,
    from_idx: usize,
    to_idx: usize,
) -> bool {
    let Some(bar) = cfg.bars.get_mut(bar_idx) else {
        return false;
    };
    if from_idx >= bar.categories.len() || to_idx >= bar.categories.len() || from_idx == to_idx {
        return false;
    }
    let cat = bar.categories.remove(from_idx);
    bar.categories.insert(to_idx, cat);
    true
}

/// Moves a category tile earlier (`delta < 0`) or later (`delta > 0`) inside `cfg.bars[bar_idx]`.
/// Returns the new index on success, or `None` if out of bounds or `delta == 0`.
pub fn move_category_step_in_bar(
    cfg: &mut AppConfig,
    bar_idx: usize,
    cat_idx: usize,
    delta: isize,
) -> Option<usize> {
    if delta == 0 {
        return None;
    }
    let len = cfg.bars.get(bar_idx)?.categories.len();
    if cat_idx >= len {
        return None;
    }
    let to_idx = cat_idx.checked_add_signed(delta)?;
    if to_idx >= len {
        return None;
    }
    if reorder_category_in_bar(cfg, bar_idx, cat_idx, to_idx) {
        Some(to_idx)
    } else {
        None
    }
}

/// Adds `path` into `cfg.bars[bar_idx].categories[cat_idx]` (deduplicating case-insensitively by path).
/// Returns `Some(item_idx)` of the inserted or existing item, or `None` if `bar_idx`/`cat_idx` is invalid.
pub fn add_path_in_bar(
    cfg: &mut AppConfig,
    bar_idx: usize,
    cat_idx: usize,
    path: PathBuf,
) -> Option<usize> {
    let cat = cfg.bars.get(bar_idx)?.categories.get(cat_idx)?;

    let key = normalize_path_key(&path);
    if let Some(existing) = cat
        .items
        .iter()
        .position(|i| normalize_path_key(&i.path) == key)
    {
        return Some(existing);
    }

    let label = infer_label(&path);
    let kind = infer_item_kind(&path);
    let cat_id = cat.id.clone();
    let id = unique_item_id(cfg, &cat_id, &label);

    let items = &mut cfg.bars[bar_idx].categories[cat_idx].items;
    items.push(TileItem {
        id,
        label,
        path,
        kind,
    });
    Some(items.len() - 1)
}

/// Removes an item from `cfg.bars[bar_idx].categories[cat_idx]` in config JSON only (never touches disk).
pub fn remove_item_in_bar(
    cfg: &mut AppConfig,
    bar_idx: usize,
    cat_idx: usize,
    item_idx: usize,
) -> Option<TileItem> {
    let cat = cfg.bars.get_mut(bar_idx)?.categories.get_mut(cat_idx)?;
    if item_idx >= cat.items.len() {
        return None;
    }
    Some(cat.items.remove(item_idx))
}

/// Moves an item from `(from_bar, from_cat, item_idx)` to `(to_bar, to_cat)` in config JSON only.
/// Deduplicates case-insensitively against the destination category and returns the destination index.
pub fn move_item_across_bars(
    cfg: &mut AppConfig,
    from_bar: usize,
    from_cat: usize,
    item_idx: usize,
    to_bar: usize,
    to_cat: usize,
) -> Option<usize> {
    if (from_bar, from_cat) == (to_bar, to_cat) {
        return None;
    }
    let src_len = cfg.bars.get(from_bar)?.categories.get(from_cat)?.items.len();
    if item_idx >= src_len {
        return None;
    }
    // Verify destination exists before mutating source.
    let _ = cfg.bars.get(to_bar)?.categories.get(to_cat)?;

    let item = cfg.bars[from_bar].categories[from_cat]
        .items
        .remove(item_idx);
    let key = normalize_path_key(&item.path);
    let dest_items = &mut cfg.bars[to_bar].categories[to_cat].items;
    if let Some(existing_idx) = dest_items
        .iter()
        .position(|existing| normalize_path_key(&existing.path) == key)
    {
        return Some(existing_idx);
    }
    dest_items.push(item);
    Some(dest_items.len() - 1)
}

/// Reorders an item within a single category inside `cfg.bars[bar_idx]`
/// (items 0..4 populate the 2×2 tile preview).
pub fn reorder_item_in_bar(
    cfg: &mut AppConfig,
    bar_idx: usize,
    cat_idx: usize,
    from_idx: usize,
    to_idx: usize,
) -> bool {
    let Some(cat) = cfg
        .bars
        .get_mut(bar_idx)
        .and_then(|bar| bar.categories.get_mut(cat_idx))
    else {
        return false;
    };
    if from_idx >= cat.items.len() || to_idx >= cat.items.len() || from_idx == to_idx {
        return false;
    }
    let item = cat.items.remove(from_idx);
    cat.items.insert(to_idx, item);
    true
}

/// Moves an item earlier (`delta < 0`) or later (`delta > 0`) within its category in `cfg.bars[bar_idx]`.
/// Returns the new index on success, or `None` if out of bounds or `delta == 0`.
pub fn move_item_step_in_bar(
    cfg: &mut AppConfig,
    bar_idx: usize,
    cat_idx: usize,
    item_idx: usize,
    delta: isize,
) -> Option<usize> {
    if delta == 0 {
        return None;
    }
    let len = cfg.bars.get(bar_idx)?.categories.get(cat_idx)?.items.len();
    if item_idx >= len {
        return None;
    }
    let to_idx = item_idx.checked_add_signed(delta)?;
    if to_idx >= len {
        return None;
    }
    if reorder_item_in_bar(cfg, bar_idx, cat_idx, item_idx, to_idx) {
        Some(to_idx)
    } else {
        None
    }
}

/// Collects normalized lowercase desktop icon display names across ALL bars & categories:
/// - exact lowercase filenames (e.g. `"wallpaper.png"`, `"code editor.lnk"`, `"projects"`)
/// - shortcut stems without `.lnk` / `.url` / `.appref-ms` (e.g. `"code editor"`)
/// - file stems without extension for non-folder files (so Explorer's "Hide extensions for known
///   file types" matches `"wallpaper"` as well as `"wallpaper.png"`)
/// - `"recycle bin"` when `shell:RecycleBinFolder` (or its CLSID) is categorized
///
/// Used by `DesktopIconManager` for per-icon masking so uncategorized desktop icons stay 100% visible.
pub fn categorized_desktop_names(cfg: &AppConfig) -> HashSet<String> {
    let mut names = HashSet::new();

    for (_, _, cat) in cfg.all_categories() {
        for item in &cat.items {
            let raw = item.path.to_string_lossy();
            let raw_lower = raw.to_ascii_lowercase();

            if item.kind == ItemKind::ShellSpecial
                || raw_lower.starts_with("shell:")
                || raw_lower.starts_with("::{")
            {
                if raw_lower == "shell:recyclebinfolder"
                    || raw_lower == "::{645ff040-5081-101b-9f08-00aa002f954e}"
                    || raw_lower == "shell:::{645ff040-5081-101b-9f08-00aa002f954e}"
                {
                    names.insert("recycle bin".to_string());
                }
                let label_lower = item.label.trim().to_ascii_lowercase();
                if !label_lower.is_empty() {
                    names.insert(label_lower);
                }
                continue;
            }

            if let Some(file_name) = item.path.file_name().and_then(|s| s.to_str()) {
                let file_name_trimmed = file_name.trim();
                if !file_name_trimmed.is_empty() {
                    let lower_name = file_name_trimmed.to_ascii_lowercase();
                    names.insert(lower_name.clone());

                    // Strip Windows shortcut suffixes (`.lnk`, `.url`, `.appref-ms`).
                    let without_shortcut =
                        strip_known_suffix(file_name_trimmed, &[".lnk", ".url", ".appref-ms"]);
                    if !without_shortcut.is_empty() {
                        names.insert(without_shortcut.to_ascii_lowercase());
                    }

                    // For non-folder items, also include the stem so Explorer's default
                    // "Hide extensions for known file types" still matches cleanly.
                    if item.kind != ItemKind::Folder {
                        if let Some(stem) = item.path.file_stem().and_then(|s| s.to_str()) {
                            let stem_trimmed = stem.trim();
                            if !stem_trimmed.is_empty() {
                                names.insert(stem_trimmed.to_ascii_lowercase());
                            }
                        }
                    }
                }
            }
        }
    }

    names
}

// ---------------------------------------------------------------------------
// Primary-bar convenience wrappers (delegating to bar 0)
// ---------------------------------------------------------------------------

/// Adds `path` into `cfg.bars[0].categories[category_idx]`.
pub fn add_path(config: &mut AppConfig, category_idx: usize, path: PathBuf) -> Option<usize> {
    add_path_in_bar(config, 0, category_idx, path)
}

/// Removes an item from `cfg.bars[0].categories[category_idx]` (never deletes disk files).
pub fn remove_item(
    config: &mut AppConfig,
    category_idx: usize,
    item_idx: usize,
) -> Option<TileItem> {
    remove_item_in_bar(config, 0, category_idx, item_idx)
}

/// Moves an item between categories inside `cfg.bars[0]`.
pub fn move_item_to_category(
    config: &mut AppConfig,
    from_cat: usize,
    item_idx: usize,
    to_cat: usize,
) -> bool {
    move_item_across_bars(config, 0, from_cat, item_idx, 0, to_cat).is_some()
}

/// Reorders an item within `cfg.bars[0].categories[category_idx]`.
pub fn reorder_item(
    config: &mut AppConfig,
    category_idx: usize,
    from_idx: usize,
    to_idx: usize,
) -> bool {
    reorder_item_in_bar(config, 0, category_idx, from_idx, to_idx)
}

/// Moves an item by `delta` within `cfg.bars[0].categories[category_idx]`.
pub fn move_item_step(
    config: &mut AppConfig,
    category_idx: usize,
    item_idx: usize,
    delta: isize,
) -> Option<usize> {
    move_item_step_in_bar(config, 0, category_idx, item_idx, delta)
}

/// Reorders a category tile along `cfg.bars[0]`.
pub fn reorder_category(config: &mut AppConfig, from_idx: usize, to_idx: usize) -> bool {
    reorder_category_in_bar(config, 0, from_idx, to_idx)
}

/// Moves a category tile by `delta` along `cfg.bars[0]`.
pub fn move_category_step(
    config: &mut AppConfig,
    category_idx: usize,
    delta: isize,
) -> Option<usize> {
    move_category_step_in_bar(config, 0, category_idx, delta)
}

/// Renames a category tile inside `cfg.bars[0]`.
pub fn rename_category(config: &mut AppConfig, category_idx: usize, new_name: String) -> bool {
    rename_category_in_bar(config, 0, category_idx, new_name)
}

/// Appends a new empty category to `cfg.bars[0]` and returns its index.
pub fn add_category(config: &mut AppConfig, name: String) -> usize {
    if config.bars.is_empty() {
        config.bars.push(DockBarConfig::default());
    }
    add_category_in_bar(config, 0, name).unwrap_or(0)
}

/// Removes a category from `cfg.bars[0].categories` in config JSON only (never touches disk).
pub fn delete_category(cfg: &mut AppConfig, cat_idx: usize) -> Option<Category> {
    delete_category_in_bar(cfg, 0, cat_idx)
}

// ---------------------------------------------------------------------------
// Read-only Directory & Desktop Scanning
// ---------------------------------------------------------------------------

/// Reads immediate entries of `dir` for the in-app File Explorer.
///
/// Skips `desktop.ini` and `thumbs.db` (case-insensitive) and sorts directories first
/// (case-insensitive alphabetical), then files (case-insensitive alphabetical).
pub fn list_directory_entries(dir: &Path) -> AppResult<Vec<ExplorerEntry>> {
    let read_dir = std::fs::read_dir(dir)?;
    let mut entries = Vec::new();

    for res in read_dir {
        let Ok(entry) = res else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.is_empty() || is_ignored_desktop_file(&name) {
            continue;
        }
        let path = entry.path();
        let meta = std::fs::metadata(&path).or_else(|_| entry.metadata());
        let is_dir = meta
            .as_ref()
            .map(|m| m.is_dir())
            .unwrap_or_else(|_| path.is_dir());
        let kind = if is_dir {
            ItemKind::Folder
        } else {
            infer_item_kind(&path)
        };
        let size_bytes = (!is_dir)
            .then(|| meta.as_ref().ok().map(|m| m.len()))
            .flatten();

        entries.push(ExplorerEntry {
            name,
            path,
            kind,
            is_dir,
            size_bytes,
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });

    Ok(entries)
}

/// Helper that finds paths inside `dirs` (deduplicated by filename, first dir wins)
/// that are not already present in any bar/category of `cfg`.
fn find_uncategorized_in_dirs(cfg: &AppConfig, dirs: &[PathBuf]) -> Vec<PathBuf> {
    let existing: HashSet<String> = cfg
        .all_categories()
        .flat_map(|(_, _, cat)| cat.items.iter())
        .map(|item| normalize_path_key(&item.path))
        .collect();

    let mut uncategorized: Vec<PathBuf> = scan_deduplicated_desktop_dirs(dirs)
        .into_iter()
        .filter(|path| !existing.contains(&normalize_path_key(path)))
        .collect();

    uncategorized.sort_by(|a, b| {
        let a_name = a
            .file_name()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let b_name = b
            .file_name()
            .map(|s| s.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        a_name
            .cmp(&b_name)
            .then_with(|| normalize_path_key(a).cmp(&normalize_path_key(b)))
    });

    uncategorized
}

/// Scans `%USERPROFILE%\Desktop` and `%PUBLIC%\Desktop` (skipping `desktop.ini`, `thumbs.db`,
/// and duplicate filenames already seen) and excludes any path already present in any bar of `cfg`.
pub fn find_uncategorized_desktop_items(cfg: &AppConfig) -> Vec<PathBuf> {
    let dirs = desktop_scan_dirs();
    find_uncategorized_in_dirs(cfg, &dirs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    fn make_temp_dir(label: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tiledock-catalog-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_config(root: &Path) -> AppConfig {
        let games = Category {
            id: "games".to_string(),
            name: "Games".to_string(),
            items: vec![
                TileItem {
                    id: "games-alpha".to_string(),
                    label: "Alpha Quest".to_string(),
                    path: root.join("Alpha Quest.lnk"),
                    kind: ItemKind::App,
                },
                TileItem {
                    id: "games-beta".to_string(),
                    label: "Beta Racer".to_string(),
                    path: root.join("Beta Racer.url"),
                    kind: ItemKind::Url,
                },
                TileItem {
                    id: "games-gamma".to_string(),
                    label: "Gamma Arena".to_string(),
                    path: root.join("Gamma Arena.lnk"),
                    kind: ItemKind::App,
                },
            ],
        };
        let work = Category {
            id: "work".to_string(),
            name: "Work".to_string(),
            items: vec![
                TileItem {
                    id: "work-editor".to_string(),
                    label: "Code Editor".to_string(),
                    path: root.join("Code Editor.lnk"),
                    kind: ItemKind::App,
                },
                TileItem {
                    id: "work-vault".to_string(),
                    label: "Password Vault".to_string(),
                    path: root.join("Password Vault.lnk"),
                    kind: ItemKind::App,
                },
            ],
        };
        let files = Category {
            id: "files".to_string(),
            name: "Files".to_string(),
            items: vec![TileItem {
                id: "files-recycle-bin".to_string(),
                label: "Recycle Bin".to_string(),
                path: PathBuf::from("shell:RecycleBinFolder"),
                kind: ItemKind::ShellSpecial,
            }],
        };

        let mut cfg = AppConfig::default();
        cfg.bars[0].categories = vec![games, work, files];
        cfg
    }

    #[test]
    fn infer_kind_and_label_handles_shortcuts_scripts_images_videos_and_shell() {
        let tmp = make_temp_dir("infer");
        let folder = tmp.join("Project.Workspace");
        fs::create_dir_all(&folder).unwrap();

        assert_eq!(
            infer_item_kind(&tmp.join("Screen Recorder.lnk")),
            ItemKind::App
        );
        assert_eq!(
            infer_label(&tmp.join("Screen Recorder.lnk")),
            "Screen Recorder"
        );

        assert_eq!(infer_item_kind(&tmp.join("Space Sim.url")), ItemKind::Url);
        assert_eq!(infer_label(&tmp.join("Space Sim.url")), "Space Sim");

        assert_eq!(infer_label(&tmp.join("Deploy.bat.lnk")), "Deploy");
        assert_eq!(
            infer_label(&tmp.join("Refresh Build Cache.cmd")),
            "Refresh Build Cache"
        );

        assert_eq!(infer_item_kind(&tmp.join("Aurora.webp")), ItemKind::Image);
        assert_eq!(infer_item_kind(&tmp.join("Pulse.GIF")), ItemKind::Image);
        assert_eq!(infer_label(&tmp.join("Aurora.webp")), "Aurora");

        for ext in ["mp4", "WEBM", "mkv", "mov", "avi", "m4v", "wmv", "flv", "ogv"] {
            let p = tmp.join(format!("Highlight.{ext}"));
            assert_eq!(
                infer_item_kind(&p),
                ItemKind::Video,
                "extension .{ext} should classify as Video"
            );
            assert_eq!(infer_label(&p), "Highlight");
        }

        assert_eq!(
            infer_item_kind(Path::new("shell:RecycleBinFolder")),
            ItemKind::ShellSpecial
        );
        assert_eq!(
            infer_label(Path::new("shell:RecycleBinFolder")),
            "Recycle Bin"
        );

        // Existing folder on disk preserves full name (including dots)
        assert_eq!(infer_item_kind(&folder), ItemKind::Folder);
        assert_eq!(infer_label(&folder), "Project.Workspace");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn multi_bar_add_delete_and_guard() {
        let tmp = make_temp_dir("bars");
        let mut cfg = sample_config(&tmp);
        assert_eq!(cfg.bars.len(), 1);

        // Cannot delete the only remaining bar
        assert!(delete_bar(&mut cfg, 0).is_none());
        assert_eq!(cfg.bars.len(), 1);

        // Add secondary bar on DISPLAY2
        let b2 = add_bar(
            &mut cfg,
            "Side Bar",
            Some(r"\\.\DISPLAY2".to_string()),
            DockEdge::Right,
        );
        assert_eq!(b2, 1);
        assert_eq!(cfg.bars[b2].id, "side-bar");
        assert_eq!(cfg.bars[b2].name, "Side Bar");
        assert_eq!(cfg.bars[b2].orientation, BarOrientation::Vertical);
        assert!(cfg.bars[b2].locked);
        assert!(!cfg.bars[b2].hide_monitor_icons);

        // Duplicate name gets unique slug
        let b3 = add_bar(&mut cfg, "Side Bar", None, DockEdge::Bottom);
        assert_eq!(b3, 2);
        assert_eq!(cfg.bars[b3].id, "side-bar-2");
        assert_eq!(cfg.bars[b3].orientation, BarOrientation::Horizontal);

        // Out-of-bounds delete returns None
        assert!(delete_bar(&mut cfg, 99).is_none());

        // Delete middle bar cleanly
        let removed = delete_bar(&mut cfg, 1).unwrap();
        assert_eq!(removed.id, "side-bar");
        assert_eq!(cfg.bars.len(), 2);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn add_path_in_bar_deduplicates_case_insensitively() {
        let tmp = make_temp_dir("dedup");
        let mut cfg = sample_config(&tmp);
        let initial_len = cfg.bars[0].categories[0].items.len();

        // Duplicate with different casing and forward slashes
        let dup_path = PathBuf::from(
            tmp.join("ALPHA QUEST.LNK")
                .to_string_lossy()
                .replace('\\', "/")
                .to_uppercase(),
        );
        let dup_idx = add_path_in_bar(&mut cfg, 0, 0, dup_path);
        assert_eq!(dup_idx, Some(0));
        assert_eq!(cfg.bars[0].categories[0].items.len(), initial_len);

        // New video item gets added with ItemKind::Video
        let new_idx = add_path_in_bar(&mut cfg, 0, 0, tmp.join("Gameplay.mp4"));
        assert_eq!(new_idx, Some(initial_len));
        assert_eq!(cfg.bars[0].categories[0].items[initial_len].label, "Gameplay");
        assert_eq!(
            cfg.bars[0].categories[0].items[initial_len].kind,
            ItemKind::Video
        );

        // Invalid bar or category returns None
        assert_eq!(add_path_in_bar(&mut cfg, 99, 0, tmp.join("Extra.exe")), None);
        assert_eq!(add_path_in_bar(&mut cfg, 0, 99, tmp.join("Extra.exe")), None);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reorder_and_step_items_and_categories_in_bar() {
        let tmp = make_temp_dir("reorder");
        let mut cfg = sample_config(&tmp);

        // Promote Gamma Arena (index 2) into slot 0 for the 2×2 tile preview
        assert!(reorder_item_in_bar(&mut cfg, 0, 0, 2, 0));
        assert_eq!(cfg.bars[0].categories[0].items[0].label, "Gamma Arena");
        assert_eq!(cfg.bars[0].categories[0].items[1].label, "Alpha Quest");

        // Step earlier at index 0 returns None
        assert_eq!(move_item_step_in_bar(&mut cfg, 0, 0, 0, -1), None);
        // Step later moves Gamma Arena from 0 -> 1
        assert_eq!(move_item_step_in_bar(&mut cfg, 0, 0, 0, 1), Some(1));
        assert_eq!(cfg.bars[0].categories[0].items[1].label, "Gamma Arena");
        assert_eq!(cfg.bars[0].categories[0].items[0].label, "Alpha Quest");

        // Reorder categories: move Files (2) to index 0
        assert!(reorder_category_in_bar(&mut cfg, 0, 2, 0));
        assert_eq!(cfg.bars[0].categories[0].name, "Files");
        assert_eq!(move_category_step_in_bar(&mut cfg, 0, 0, 1), Some(1));
        assert_eq!(cfg.bars[0].categories[1].name, "Files");
        assert_eq!(move_category_step_in_bar(&mut cfg, 0, 0, -1), None);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn move_across_bars_remove_rename_add_and_delete_category() {
        let tmp = make_temp_dir("crud");
        let real_file = tmp.join("Password Vault.lnk");
        fs::write(&real_file, b"shortcut placeholder").unwrap();

        let mut cfg = sample_config(&tmp);
        let b2 = add_bar(&mut cfg, "Monitor 2", Some(r"\\.\DISPLAY2".into()), DockEdge::Left);
        let b2_cat = add_category_in_bar(&mut cfg, b2, "Quick Tools").unwrap();
        let vault_path = cfg.bars[0].categories[1].items[1].path.clone();

        // Same source & destination returns None
        assert_eq!(move_item_across_bars(&mut cfg, 0, 1, 1, 0, 1), None);

        // Move Password Vault from Bar 0 Work (1) to Bar 1 Quick Tools (0)
        let moved_idx = move_item_across_bars(&mut cfg, 0, 1, 1, b2, b2_cat);
        assert_eq!(moved_idx, Some(0));
        assert_eq!(cfg.bars[0].categories[1].items.len(), 1);
        assert_eq!(cfg.bars[b2].categories[b2_cat].items[0].path, vault_path);

        // Remove item from Bar 1 never touches disk
        let removed = remove_item_in_bar(&mut cfg, b2, b2_cat, 0).unwrap();
        assert_eq!(removed.path, vault_path);
        assert!(real_file.exists(), "remove_item_in_bar must never delete disk files");

        // Rename rejects whitespace-only, accepts trimmed name
        assert!(!rename_category_in_bar(&mut cfg, 0, 0, "   "));
        assert!(rename_category_in_bar(&mut cfg, 0, 0, "  Favorites  "));
        assert_eq!(cfg.bars[0].categories[0].name, "Favorites");

        // Add new category in bar 0
        let idx = add_category_in_bar(&mut cfg, 0, "Utilities").unwrap();
        assert_eq!(idx, 3);
        assert_eq!(cfg.bars[0].categories[idx].id, "utilities");
        assert_eq!(cfg.bars[0].categories[idx].name, "Utilities");

        // Delete category removes only from config, never from disk
        assert!(delete_category_in_bar(&mut cfg, 0, 99).is_none());
        let deleted = delete_category_in_bar(&mut cfg, 0, 1).unwrap();
        assert_eq!(deleted.name, "Work");
        assert_eq!(cfg.bars[0].categories.len(), 3);
        assert!(real_file.exists(), "delete_category_in_bar must never delete disk files");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn categorized_desktop_names_collects_across_all_bars() {
        let tmp = make_temp_dir("catnames");
        let project_dir = tmp.join("Project.Workspace");
        fs::create_dir_all(&project_dir).unwrap();

        let mut cfg = sample_config(&tmp);
        let b2 = add_bar(&mut cfg, "Second", None, DockEdge::Bottom);
        let c2 = add_category_in_bar(&mut cfg, b2, "Media").unwrap();
        add_path_in_bar(&mut cfg, b2, c2, tmp.join("DemoClip.mp4"));
        add_path_in_bar(&mut cfg, b2, c2, project_dir);

        let names = categorized_desktop_names(&cfg);

        // Shortcut stems & filenames from bar 0
        assert!(names.contains("alpha quest.lnk"));
        assert!(names.contains("alpha quest"));
        assert!(names.contains("beta racer.url"));
        assert!(names.contains("beta racer"));
        assert!(names.contains("recycle bin"));

        // Video & folder from bar 1
        assert!(names.contains("democlip.mp4"));
        assert!(names.contains("democlip"));
        assert!(names.contains("project.workspace"));
        // Folder should not strip extension-like dots
        assert!(!names.contains("project"));

        // Uncategorized item is NOT present
        assert!(!names.contains("powershell"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn list_directory_entries_sorts_dirs_first_and_classifies_videos() {
        let tmp = make_temp_dir("listdir");
        fs::create_dir_all(tmp.join("zeta_folder")).unwrap();
        fs::create_dir_all(tmp.join("Alpha Folder")).unwrap();
        fs::write(tmp.join("desktop.ini"), b"[.ShellClassInfo]").unwrap();
        fs::write(tmp.join("Thumbs.db"), b"cache").unwrap();
        fs::write(tmp.join("notes.txt"), b"hello world").unwrap();
        fs::write(tmp.join("Banner.png"), b"pngbytes").unwrap();
        fs::write(tmp.join("Clip.webm"), b"webmbytes").unwrap();
        fs::write(tmp.join("app.lnk"), b"lnk").unwrap();

        let entries = list_directory_entries(&tmp).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Alpha Folder",
                "zeta_folder",
                "app.lnk",
                "Banner.png",
                "Clip.webm",
                "notes.txt",
            ]
        );

        assert!(entries[0].is_dir);
        assert_eq!(entries[0].kind, ItemKind::Folder);
        assert_eq!(entries[0].size_bytes, None);

        assert_eq!(entries[2].kind, ItemKind::App);
        assert_eq!(entries[3].kind, ItemKind::Image);
        assert_eq!(entries[4].kind, ItemKind::Video);
        assert_eq!(entries[4].size_bytes, Some(9));
        assert_eq!(entries[5].kind, ItemKind::File);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn find_uncategorized_deduplicates_and_excludes_existing_items_across_bars() {
        let tmp = make_temp_dir("uncat");
        let user_desktop = tmp.join("UserDesktop");
        let pub_desktop = tmp.join("PublicDesktop");
        fs::create_dir_all(&user_desktop).unwrap();
        fs::create_dir_all(&pub_desktop).unwrap();

        fs::write(user_desktop.join("desktop.ini"), b"ignored").unwrap();
        fs::write(user_desktop.join("THUMBS.DB"), b"ignored").unwrap();
        fs::write(user_desktop.join("Code Editor.lnk"), b"user").unwrap();
        fs::write(user_desktop.join("Shared Tool.lnk"), b"user").unwrap();
        fs::create_dir_all(user_desktop.join("Projects")).unwrap();

        // Public desktop has a duplicate of Shared Tool.lnk plus a unique app
        fs::write(pub_desktop.join("shared tool.lnk"), b"public").unwrap();
        fs::write(pub_desktop.join("Audio Studio.lnk"), b"public").unwrap();

        // Mark Code Editor.lnk in bar 0, and Projects in bar 1
        let mut cfg = AppConfig::default();
        let cat0 = add_category_in_bar(&mut cfg, 0, "Work").unwrap();
        let existing_variant = PathBuf::from(
            user_desktop
                .join("CODE EDITOR.LNK")
                .to_string_lossy()
                .replace('\\', "/"),
        );
        add_path_in_bar(&mut cfg, 0, cat0, existing_variant);

        let b2 = add_bar(&mut cfg, "Side", None, DockEdge::Right);
        let cat1 = add_category_in_bar(&mut cfg, b2, "Folders").unwrap();
        add_path_in_bar(&mut cfg, b2, cat1, user_desktop.join("Projects"));

        let found = find_uncategorized_in_dirs(&cfg, &[user_desktop.clone(), pub_desktop.clone()]);
        assert_eq!(
            found,
            vec![
                pub_desktop.join("Audio Studio.lnk"),
                user_desktop.join("Shared Tool.lnk"),
            ]
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn step_moves_and_label_inference_handle_extreme_deltas_and_unicode_safely() {
        let tmp = make_temp_dir("edge");
        let mut cfg = sample_config(&tmp);

        // Extreme isize deltas must never overflow or panic.
        assert_eq!(move_category_step_in_bar(&mut cfg, 0, 1, isize::MAX), None);
        assert_eq!(move_category_step_in_bar(&mut cfg, 0, 1, isize::MIN), None);
        assert_eq!(move_item_step_in_bar(&mut cfg, 0, 0, 1, isize::MAX), None);
        assert_eq!(move_item_step_in_bar(&mut cfg, 0, 0, 1, isize::MIN), None);

        // Mixed-case shell prefix and multibyte UTF-8 filenames never panic.
        assert_eq!(infer_label(Path::new("Shell:AppsFolder")), "AppsFolder");
        assert_eq!(infer_label(Path::new("日本語_テスト.lnk")), "日本語_テスト");
        assert_eq!(infer_label(Path::new("Café 🚀.bat.lnk")), "Café 🚀");
        assert_eq!(infer_label(Path::new(".lnk")), ".lnk");

        let _ = fs::remove_dir_all(&tmp);
    }
}
