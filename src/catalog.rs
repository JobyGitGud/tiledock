//! Pure in-memory config sorting, CRUD operations, and read-only directory/Desktop scanning
//! (never moves or deletes underlying files on disk).
//!
//! Owned by Builder 1 (`core-data`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::types::{AppConfig, AppResult, Category, ExplorerEntry, ItemKind, TileItem};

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

fn unique_item_id(config: &AppConfig, cat_id: &str, label: &str) -> String {
    let base = format!("{}-{}", slugify(cat_id), slugify(label));
    let exists = |candidate: &str| {
        config
            .categories
            .iter()
            .any(|c| c.items.iter().any(|i| i.id == candidate))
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
    let exists = |candidate: &str| config.categories.iter().any(|c| c.id == candidate);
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
            _ => {}
        }
    }

    ItemKind::File
}

fn strip_known_suffix<'a>(name: &'a str, suffixes: &[&str]) -> &'a str {
    let lower = name.to_ascii_lowercase();
    for suffix in suffixes {
        if lower.ends_with(suffix) && name.len() > suffix.len() {
            return &name[..name.len() - suffix.len()];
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
    if let Some(rest) = raw.strip_prefix("shell:").or_else(|| raw.strip_prefix("SHELL:")) {
        if !rest.is_empty() {
            return rest.to_string();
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

    // For images and generic files, strip the final extension if a non-empty stem exists.
    path.file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .unwrap_or_else(|| file_name.to_string())
}

/// Adds `path` into `categories[category_idx]` (deduplicating case-insensitively by path).
/// Returns `Some(item_idx)` of the inserted or existing item, or `None` if `category_idx` is invalid.
pub fn add_path(config: &mut AppConfig, category_idx: usize, path: PathBuf) -> Option<usize> {
    if category_idx >= config.categories.len() {
        return None;
    }

    let key = normalize_path_key(&path);
    if let Some(existing) = config.categories[category_idx]
        .items
        .iter()
        .position(|i| normalize_path_key(&i.path) == key)
    {
        return Some(existing);
    }

    let label = infer_label(&path);
    let kind = infer_item_kind(&path);
    let cat_id = config.categories[category_idx].id.clone();
    let id = unique_item_id(config, &cat_id, &label);

    let items = &mut config.categories[category_idx].items;
    items.push(TileItem {
        id,
        label,
        path,
        kind,
    });
    Some(items.len() - 1)
}

/// Removes an item from a category in config JSON only (never deletes disk files).
pub fn remove_item(
    config: &mut AppConfig,
    category_idx: usize,
    item_idx: usize,
) -> Option<TileItem> {
    let cat = config.categories.get_mut(category_idx)?;
    if item_idx >= cat.items.len() {
        return None;
    }
    Some(cat.items.remove(item_idx))
}

/// Moves an item from one category to another in config JSON only.
/// Deduplicates case-insensitively against the destination category.
pub fn move_item_to_category(
    config: &mut AppConfig,
    from_cat: usize,
    item_idx: usize,
    to_cat: usize,
) -> bool {
    if from_cat == to_cat
        || from_cat >= config.categories.len()
        || to_cat >= config.categories.len()
    {
        return false;
    }
    if item_idx >= config.categories[from_cat].items.len() {
        return false;
    }

    let item = config.categories[from_cat].items.remove(item_idx);
    let key = normalize_path_key(&item.path);
    let already_in_dest = config.categories[to_cat]
        .items
        .iter()
        .any(|existing| normalize_path_key(&existing.path) == key);
    if !already_in_dest {
        config.categories[to_cat].items.push(item);
    }
    true
}

/// Reorders an item within a single category (items 0..4 populate the 2×2 tile preview).
pub fn reorder_item(
    config: &mut AppConfig,
    category_idx: usize,
    from_idx: usize,
    to_idx: usize,
) -> bool {
    let Some(cat) = config.categories.get_mut(category_idx) else {
        return false;
    };
    if from_idx >= cat.items.len() || to_idx >= cat.items.len() || from_idx == to_idx {
        return false;
    }
    let item = cat.items.remove(from_idx);
    cat.items.insert(to_idx, item);
    true
}

/// Moves an item earlier (`delta < 0`) or later (`delta > 0`) within its category.
/// Returns the new index on success, or `None` if out of bounds or `delta == 0`.
pub fn move_item_step(
    config: &mut AppConfig,
    category_idx: usize,
    item_idx: usize,
    delta: isize,
) -> Option<usize> {
    if delta == 0 {
        return None;
    }
    let len = config.categories.get(category_idx)?.items.len();
    if item_idx >= len {
        return None;
    }
    let target = item_idx as isize + delta;
    if target < 0 || target >= len as isize {
        return None;
    }
    let to_idx = target as usize;
    if reorder_item(config, category_idx, item_idx, to_idx) {
        Some(to_idx)
    } else {
        None
    }
}

/// Reorders a category tile along the dock.
pub fn reorder_category(config: &mut AppConfig, from_idx: usize, to_idx: usize) -> bool {
    if from_idx >= config.categories.len()
        || to_idx >= config.categories.len()
        || from_idx == to_idx
    {
        return false;
    }
    let cat = config.categories.remove(from_idx);
    config.categories.insert(to_idx, cat);
    true
}

/// Moves a category tile earlier (`delta < 0`) or later (`delta > 0`) along the dock.
/// Returns the new index on success, or `None` if out of bounds or `delta == 0`.
pub fn move_category_step(
    config: &mut AppConfig,
    category_idx: usize,
    delta: isize,
) -> Option<usize> {
    if delta == 0 || category_idx >= config.categories.len() {
        return None;
    }
    let target = category_idx as isize + delta;
    if target < 0 || target >= config.categories.len() as isize {
        return None;
    }
    let to_idx = target as usize;
    if reorder_category(config, category_idx, to_idx) {
        Some(to_idx)
    } else {
        None
    }
}

/// Renames a category tile (ignores empty/whitespace-only names).
pub fn rename_category(config: &mut AppConfig, category_idx: usize, new_name: String) -> bool {
    let trimmed = new_name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Some(cat) = config.categories.get_mut(category_idx) else {
        return false;
    };
    cat.name = trimmed.to_string();
    true
}

/// Appends a new empty category and returns its index.
pub fn add_category(config: &mut AppConfig, name: String) -> usize {
    let trimmed = name.trim();
    let final_name = if trimmed.is_empty() {
        "New Folder".to_string()
    } else {
        trimmed.to_string()
    };
    let id = unique_category_id(config, &final_name);
    config.categories.push(Category {
        id,
        name: final_name,
        items: Vec::new(),
    });
    config.categories.len() - 1
}

/// Removes a category from `cfg.categories` in config JSON only (NEVER deletes files on disk).
pub fn delete_category(cfg: &mut AppConfig, cat_idx: usize) -> Option<Category> {
    if cat_idx >= cfg.categories.len() {
        return None;
    }
    Some(cfg.categories.remove(cat_idx))
}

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
/// that are not already present in any category of `cfg`.
fn find_uncategorized_in_dirs(cfg: &AppConfig, dirs: &[PathBuf]) -> Vec<PathBuf> {
    let existing: HashSet<String> = cfg
        .categories
        .iter()
        .flat_map(|cat| cat.items.iter())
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
/// and duplicate filenames already seen) and excludes any path already present in `cfg`.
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
            "desktop-folders-catalog-{label}-{}-{seq}",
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

        AppConfig {
            categories: vec![games, work, files],
            ..AppConfig::default()
        }
    }

    #[test]
    fn infer_kind_and_label_handles_shortcuts_scripts_images_and_shell() {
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
        assert_eq!(infer_label(&tmp.join("Aurora.webp")), "Aurora");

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
    fn add_path_deduplicates_case_insensitively() {
        let tmp = make_temp_dir("dedup");
        let mut cfg = sample_config(&tmp);
        let initial_len = cfg.categories[0].items.len();

        // Duplicate with different casing and forward slashes
        let dup_path = PathBuf::from(
            tmp.join("ALPHA QUEST.LNK")
                .to_string_lossy()
                .replace('\\', "/")
                .to_uppercase(),
        );
        let dup_idx = add_path(&mut cfg, 0, dup_path);
        assert_eq!(dup_idx, Some(0));
        assert_eq!(cfg.categories[0].items.len(), initial_len);

        // New item gets added
        let new_idx = add_path(&mut cfg, 0, tmp.join("CoolGame.exe"));
        assert_eq!(new_idx, Some(initial_len));
        assert_eq!(cfg.categories[0].items[initial_len].label, "CoolGame");
        assert_eq!(cfg.categories[0].items[initial_len].kind, ItemKind::App);

        // Invalid category returns None
        assert_eq!(add_path(&mut cfg, 99, tmp.join("Extra.exe")), None);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reorder_and_step_items_and_categories() {
        let tmp = make_temp_dir("reorder");
        let mut cfg = sample_config(&tmp);

        // Promote Gamma Arena (index 2) into slot 0 for the 2×2 tile preview
        assert!(reorder_item(&mut cfg, 0, 2, 0));
        assert_eq!(cfg.categories[0].items[0].label, "Gamma Arena");
        assert_eq!(cfg.categories[0].items[1].label, "Alpha Quest");

        // Step earlier at index 0 returns None
        assert_eq!(move_item_step(&mut cfg, 0, 0, -1), None);
        // Step later moves Gamma Arena from 0 -> 1
        assert_eq!(move_item_step(&mut cfg, 0, 0, 1), Some(1));
        assert_eq!(cfg.categories[0].items[1].label, "Gamma Arena");
        assert_eq!(cfg.categories[0].items[0].label, "Alpha Quest");

        // Reorder categories: move Files (2) to index 0
        assert!(reorder_category(&mut cfg, 2, 0));
        assert_eq!(cfg.categories[0].name, "Files");
        assert_eq!(move_category_step(&mut cfg, 0, 1), Some(1));
        assert_eq!(cfg.categories[1].name, "Files");
        assert_eq!(move_category_step(&mut cfg, 0, -1), None);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn move_remove_rename_add_and_delete_category() {
        let tmp = make_temp_dir("crud");
        let real_file = tmp.join("Password Vault.lnk");
        fs::write(&real_file, b"shortcut placeholder").unwrap();

        let mut cfg = sample_config(&tmp);
        let vault_path = cfg.categories[1].items[1].path.clone();

        // Move Password Vault from Work (1) to Files (2)
        assert!(move_item_to_category(&mut cfg, 1, 1, 2));
        assert_eq!(cfg.categories[1].items.len(), 1);
        assert_eq!(cfg.categories[2].items.last().unwrap().path, vault_path);

        // Remove last item from Files
        let last_idx = cfg.categories[2].items.len() - 1;
        let removed = remove_item(&mut cfg, 2, last_idx).unwrap();
        assert_eq!(removed.path, vault_path);
        assert!(real_file.exists(), "remove_item must never delete disk files");

        // Rename rejects whitespace-only, accepts trimmed name
        assert!(!rename_category(&mut cfg, 0, "   ".to_string()));
        assert!(rename_category(&mut cfg, 0, "  Favorites  ".to_string()));
        assert_eq!(cfg.categories[0].name, "Favorites");

        // Add new category
        let idx = add_category(&mut cfg, "Utilities".to_string());
        assert_eq!(idx, 3);
        assert_eq!(cfg.categories[idx].id, "utilities");
        assert_eq!(cfg.categories[idx].name, "Utilities");

        // Delete category removes only from config, never from disk
        assert!(delete_category(&mut cfg, 99).is_none());
        let deleted = delete_category(&mut cfg, 1).unwrap();
        assert_eq!(deleted.name, "Work");
        assert_eq!(cfg.categories.len(), 3);
        assert!(real_file.exists(), "delete_category must never delete disk files");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn list_directory_entries_sorts_dirs_first_and_skips_desktop_metadata() {
        let tmp = make_temp_dir("listdir");
        fs::create_dir_all(tmp.join("zeta_folder")).unwrap();
        fs::create_dir_all(tmp.join("Alpha Folder")).unwrap();
        fs::write(tmp.join("desktop.ini"), b"[.ShellClassInfo]").unwrap();
        fs::write(tmp.join("Thumbs.db"), b"cache").unwrap();
        fs::write(tmp.join("notes.txt"), b"hello world").unwrap();
        fs::write(tmp.join("Banner.png"), b"pngbytes").unwrap();
        fs::write(tmp.join("app.lnk"), b"lnk").unwrap();

        let entries = list_directory_entries(&tmp).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Alpha Folder", "zeta_folder", "app.lnk", "Banner.png", "notes.txt"]
        );

        assert!(entries[0].is_dir);
        assert_eq!(entries[0].kind, ItemKind::Folder);
        assert_eq!(entries[0].size_bytes, None);

        assert!(entries[1].is_dir);
        assert_eq!(entries[1].kind, ItemKind::Folder);
        assert_eq!(entries[1].size_bytes, None);

        assert!(!entries[2].is_dir);
        assert_eq!(entries[2].kind, ItemKind::App);
        assert_eq!(entries[2].size_bytes, Some(3));

        assert!(!entries[3].is_dir);
        assert_eq!(entries[3].kind, ItemKind::Image);
        assert_eq!(entries[3].size_bytes, Some(8));

        assert!(!entries[4].is_dir);
        assert_eq!(entries[4].kind, ItemKind::File);
        assert_eq!(entries[4].size_bytes, Some(11));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn find_uncategorized_deduplicates_and_excludes_existing_items() {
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

        // Mark Code Editor.lnk (with different case/slashes) as already categorized
        let mut cfg = AppConfig::default();
        let cat_idx = add_category(&mut cfg, "Work".to_string());
        let existing_variant = PathBuf::from(
            user_desktop
                .join("CODE EDITOR.LNK")
                .to_string_lossy()
                .replace('\\', "/"),
        );
        add_path(&mut cfg, cat_idx, existing_variant);

        let found = find_uncategorized_in_dirs(&cfg, &[user_desktop.clone(), pub_desktop.clone()]);
        assert_eq!(
            found,
            vec![
                pub_desktop.join("Audio Studio.lnk"),
                user_desktop.join("Projects"),
                user_desktop.join("Shared Tool.lnk"),
            ]
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
