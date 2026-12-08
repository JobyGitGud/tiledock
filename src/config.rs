//! Configuration persistence (`%APPDATA%\DesktopFolders\config.json`), portable Desktop
//! auto-categorization, synthetic showcase demo workspace builder, and Windows startup
//! (`HKCU\...\Run`) registry management.
//!
//! Owned by Builder 1 (`core-data`).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use image::{ImageBuffer, ImageFormat, Rgba};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ, REG_VALUE_TYPE,
};

use crate::catalog;
use crate::launcher;
use crate::types::{AppConfig, AppError, AppResult, Category, DockEdge, ItemKind, TileItem};

const APP_DIR_NAME: &str = "DesktopFolders";
const CONFIG_FILE_NAME: &str = "config.json";
const ICON_BACKUP_FILE_NAME: &str = "icon_positions_backup.json";
const RUN_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE_NAME: PCWSTR = w!("DesktopFolders");

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns `%APPDATA%\DesktopFolders`, creating it if necessary.
pub fn app_data_dir() -> AppResult<PathBuf> {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(|p| PathBuf::from(p).join("AppData").join("Roaming"))
        })
        .ok_or_else(|| {
            AppError::Config("Neither APPDATA nor USERPROFILE environment variable is set".into())
        })?;

    let dir = base.join(APP_DIR_NAME);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Returns `%APPDATA%\DesktopFolders\config.json`.
pub fn config_path() -> AppResult<PathBuf> {
    Ok(app_data_dir()?.join(CONFIG_FILE_NAME))
}

/// Returns `%APPDATA%\DesktopFolders\icon_positions_backup.json`.
pub fn icon_backup_path() -> AppResult<PathBuf> {
    Ok(app_data_dir()?.join(ICON_BACKUP_FILE_NAME))
}

fn item(id: &str, label: &str, path: PathBuf, kind: ItemKind) -> TileItem {
    TileItem {
        id: id.to_string(),
        label: label.to_string(),
        path,
        kind,
    }
}

const CAT_GAMES: usize = 0;
const CAT_WORK: usize = 1;
const CAT_TOOLS: usize = 2;
const CAT_MEDIA: usize = 3;
const CAT_IMAGES: usize = 4;
const CAT_FILES: usize = 5;

fn contains_any_keyword(haystack: &str, keywords: &[&str]) -> bool {
    keywords.iter().any(|kw| haystack.contains(kw))
}

/// Smart extension & keyword heuristic assigning a discovered Desktop path into one of the
/// 6 starter categories (`Games`, `Work`, `Tools`, `Media`, `Images`, `Files`).
fn classify_desktop_path(path: &Path) -> usize {
    let kind = catalog::infer_item_kind(path);
    let label_lower = catalog::infer_label(path).to_ascii_lowercase();
    let ext_lower = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match kind {
        ItemKind::ShellSpecial => CAT_FILES,
        ItemKind::Image => CAT_IMAGES,
        ItemKind::Url => {
            if contains_any_keyword(&label_lower, &["docs", "github", "jira", "notion", "mail"]) {
                CAT_WORK
            } else {
                CAT_GAMES
            }
        }
        ItemKind::Folder => {
            if contains_any_keyword(
                &label_lower,
                &["image", "photo", "picture", "wallpaper", "screenshot", "art", "meme", "gif"],
            ) {
                CAT_IMAGES
            } else if contains_any_keyword(
                &label_lower,
                &["video", "audio", "music", "record", "stream", "clip", "media", "podcast"],
            ) {
                CAT_MEDIA
            } else if contains_any_keyword(&label_lower, &["game", "steam", "rom", "mod"]) {
                CAT_GAMES
            } else if contains_any_keyword(
                &label_lower,
                &["work", "project", "dev", "code", "repo", "git", "client"],
            ) {
                CAT_WORK
            } else {
                CAT_FILES
            }
        }
        ItemKind::App => {
            const GAME_KEYWORDS: &[&str] = &[
                "steam",
                "epic games",
                "gog",
                "xbox",
                "riot",
                "valorant",
                "league of legends",
                "minecraft",
                "roblox",
                "battle.net",
                "blizzard",
                "ubisoft",
                "playnite",
                "retroarch",
                "emulator",
                "counter-strike",
                "dota",
                "fortnite",
                "genshin",
                "cyberpunk",
                "elden",
                "game",
                "launcher",
            ];
            const MEDIA_KEYWORDS: &[&str] = &[
                "obs",
                "streamlabs",
                "spotify",
                "vlc",
                "audacity",
                "premiere",
                "davinci",
                "resolve",
                "blender",
                "photoshop",
                "gimp",
                "krita",
                "inkscape",
                "handbrake",
                "broadcast",
                "discord",
                "twitch",
                "music",
                "video",
                "media",
                "camera",
                "paint",
                "mpv",
                "kodi",
                "capcut",
                "after effects",
                "lightroom",
                "foobar",
            ];
            const WORK_KEYWORDS: &[&str] = &[
                "visual studio",
                "vscode",
                "vs code",
                "code",
                "intellij",
                "pycharm",
                "webstorm",
                "rider",
                "clion",
                "goland",
                "rustrover",
                "cursor",
                "zed",
                "sublime",
                "notepad",
                "docker",
                "git",
                "terminal",
                "powershell",
                "wsl",
                "slack",
                "teams",
                "zoom",
                "notion",
                "obsidian",
                "office",
                "word",
                "excel",
                "outlook",
                "onenote",
                "chrome",
                "firefox",
                "edge",
                "brave",
                "arc",
                "opera",
                "postman",
                "insomnia",
                "dbeaver",
                "figma",
                "bitwarden",
                "1password",
                "keepass",
            ];
            const TOOL_KEYWORDS: &[&str] = &[
                "7-zip",
                "7zip",
                "winrar",
                "everything",
                "powertoys",
                "cpu-z",
                "gpu-z",
                "hwinfo",
                "afterburner",
                "nvidia",
                "geforce",
                "amd",
                "razer",
                "logitech",
                "corsair",
                "icue",
                "synapse",
                "sysinternals",
                "wireshark",
                "fiddler",
                "rufus",
                "balena",
                "putty",
                "winscp",
                "filezilla",
                "virtualbox",
                "vmware",
                "tailscale",
                "wireguard",
                "vpn",
                "wiztree",
                "treesize",
                "sharex",
                "greenshot",
                "autohotkey",
                "slicer",
                "cura",
                "prusa",
                "calc",
                "util",
                "tool",
                "script",
                "backup",
                "sync",
            ];

            if contains_any_keyword(&label_lower, WORK_KEYWORDS) {
                CAT_WORK
            } else if contains_any_keyword(&label_lower, MEDIA_KEYWORDS) {
                CAT_MEDIA
            } else if contains_any_keyword(&label_lower, GAME_KEYWORDS) {
                CAT_GAMES
            } else if contains_any_keyword(&label_lower, TOOL_KEYWORDS)
                || matches!(ext_lower.as_str(), "cmd" | "bat" | "ps1")
            {
                CAT_TOOLS
            } else {
                CAT_TOOLS
            }
        }
        ItemKind::File => {
            if matches!(
                ext_lower.as_str(),
                "mp4" | "mkv" | "avi" | "mov" | "webm" | "mp3" | "wav" | "flac" | "ogg" | "m4a"
            ) {
                CAT_MEDIA
            } else {
                CAT_FILES
            }
        }
    }
}

/// Builds a starter 6-category config (`Games`, `Work`, `Tools`, `Media`, `Images`, `Files`)
/// by scanning `dirs` in priority order (User Desktop first, then Public Desktop) and
/// auto-categorizing discovered items without moving any underlying files.
fn default_config_from_dirs(dirs: &[PathBuf]) -> AppConfig {
    let mut cfg = AppConfig {
        version: 1,
        dock_edge: DockEdge::Top,
        hide_main_icons: true,
        categories: vec![
            Category {
                id: "games".to_string(),
                name: "Games".to_string(),
                items: Vec::new(),
            },
            Category {
                id: "work".to_string(),
                name: "Work".to_string(),
                items: Vec::new(),
            },
            Category {
                id: "tools".to_string(),
                name: "Tools".to_string(),
                items: Vec::new(),
            },
            Category {
                id: "media".to_string(),
                name: "Media".to_string(),
                items: Vec::new(),
            },
            Category {
                id: "images".to_string(),
                name: "Images".to_string(),
                items: Vec::new(),
            },
            Category {
                id: "files".to_string(),
                name: "Files".to_string(),
                items: Vec::new(),
            },
        ],
    };

    for path in catalog::scan_deduplicated_desktop_dirs(dirs) {
        let cat_idx = classify_desktop_path(&path);
        let _ = catalog::add_path(&mut cfg, cat_idx, path);
    }

    // Always provide Recycle Bin in Files so the starter config works cleanly even on an empty desktop.
    cfg.categories[CAT_FILES].items.push(item(
        "files-recycle-bin",
        "Recycle Bin",
        PathBuf::from("shell:RecycleBinFolder"),
        ItemKind::ShellSpecial,
    ));

    cfg
}

/// Builds a 100% portable starter 6-category config (`Games`, `Work`, `Tools`, `Media`,
/// `Images`, `Files`) by dynamically scanning `%USERPROFILE%\Desktop` and `%PUBLIC%\Desktop`
/// without moving any underlying files.
pub fn default_config() -> AppConfig {
    let dirs = catalog::desktop_scan_dirs();
    default_config_from_dirs(&dirs)
}

fn lerp_u8(a: f32, b: f32, t: f32) -> u8 {
    let t = t.clamp(0.0, 1.0);
    (a + (b - a) * t).round().clamp(0.0, 255.0) as u8
}

fn blend_rgb(bg: [u8; 3], fg: [u8; 3], alpha: f32) -> [u8; 3] {
    let a = alpha.clamp(0.0, 1.0);
    [
        lerp_u8(bg[0] as f32, fg[0] as f32, a),
        lerp_u8(bg[1] as f32, fg[1] as f32, a),
        lerp_u8(bg[2] as f32, fg[2] as f32, a),
    ]
}

fn write_procedural_png(
    path: &Path,
    size: u32,
    shader: impl Fn(f32, f32) -> [u8; 3],
) -> AppResult<()> {
    let mut img = ImageBuffer::<Rgba<u8>, Vec<u8>>::new(size, size);
    let denom = (size.saturating_sub(1)).max(1) as f32;
    for y in 0..size {
        let v = y as f32 / denom;
        for x in 0..size {
            let u = x as f32 / denom;
            let [r, g, b] = shader(u, v);
            img.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    img.save_with_format(path, ImageFormat::Png)
        .map_err(|e| AppError::Config(format!("failed to write demo PNG {}: {e}", path.display())))?;
    Ok(())
}

fn generate_demo_artworks(dir: &Path) -> AppResult<()> {
    const SIZE: u32 = 192;

    // 1. Aurora.png: Deep arctic sky with undulating emerald/cyan/violet ribbons + mountain ridge
    write_procedural_png(&dir.join("Aurora.png"), SIZE, |u, v| {
        let mut c = [
            lerp_u8(8.0, 18.0, v),
            lerp_u8(16.0, 34.0, v),
            lerp_u8(42.0, 68.0, v),
        ];
        let wave1 = 0.34 + 0.11 * (u * 5.2 + 0.4).sin() + 0.04 * (u * 11.0).cos();
        let band1 = (1.0 - ((v - wave1).abs() / 0.16)).clamp(0.0, 1.0).powf(1.6);
        c = blend_rgb(c, [46, 232, 178], band1 * 0.85);

        let wave2 = 0.46 + 0.09 * (u * 4.4 - 1.2).cos();
        let band2 = (1.0 - ((v - wave2).abs() / 0.14)).clamp(0.0, 1.0).powf(1.8);
        c = blend_rgb(c, [132, 92, 246], band2 * 0.72);

        // Glowing crescent moon
        let d1 = ((u - 0.78).powi(2) + (v - 0.22).powi(2)).sqrt();
        let d2 = ((u - 0.82).powi(2) + (v - 0.20).powi(2)).sqrt();
        if d1 < 0.095 && d2 > 0.082 {
            c = blend_rgb(c, [242, 248, 255], 0.92);
        }

        // Foreground alpine silhouette
        let ridge = 0.78 - 0.10 * (u * 6.0 - 0.5).sin().abs() - 0.05 * (u * 13.0).cos().abs();
        if v > ridge {
            c = [10, 16, 28];
        }
        c
    })?;

    // 2. Neon_Grid.png: Cyberpunk horizon with glowing sun & cyan perspective grid
    write_procedural_png(&dir.join("Neon_Grid.png"), SIZE, |u, v| {
        if v < 0.56 {
            let t = v / 0.56;
            let mut c = [
                lerp_u8(18.0, 118.0, t),
                lerp_u8(12.0, 34.0, t),
                lerp_u8(54.0, 138.0, t),
            ];
            let d = ((u - 0.5).powi(2) + (v - 0.44).powi(2)).sqrt();
            if d < 0.22 {
                let st = ((v - 0.22) / 0.44).clamp(0.0, 1.0);
                let sun = [
                    255,
                    lerp_u8(214.0, 74.0, st),
                    lerp_u8(94.0, 136.0, st),
                ];
                c = blend_rgb(c, sun, ((0.22 - d) * 28.0).clamp(0.0, 1.0));
            }
            c
        } else {
            let depth = ((v - 0.56) / 0.44).max(0.02);
            let mut c = [
                lerp_u8(34.0, 10.0, depth),
                lerp_u8(14.0, 16.0, depth),
                lerp_u8(66.0, 42.0, depth),
            ];
            let gx = ((u - 0.5) / depth * 2.2).fract().abs();
            let gy = (1.6 / depth).fract().abs();
            let line = gx < 0.055 || gx > 0.945 || gy < 0.08 || gy > 0.92;
            if line {
                c = blend_rgb(c, [56, 232, 255], 0.85);
            }
            c
        }
    })?;

    // 3. Sunset_Peaks.png: Warm golden/coral/violet sunset over layered mountain peaks
    write_procedural_png(&dir.join("Sunset_Peaks.png"), SIZE, |u, v| {
        let mut c = if v < 0.5 {
            let t = v / 0.5;
            [
                lerp_u8(74.0, 246.0, t),
                lerp_u8(46.0, 122.0, t),
                lerp_u8(134.0, 102.0, t),
            ]
        } else {
            let t = (v - 0.5) / 0.5;
            [
                lerp_u8(246.0, 255.0, t),
                lerp_u8(122.0, 198.0, t),
                lerp_u8(102.0, 112.0, t),
            ]
        };

        let sun_d = ((u - 0.62).powi(2) + (v - 0.42).powi(2)).sqrt();
        if sun_d < 0.16 {
            let glow = ((0.16 - sun_d) * 18.0).clamp(0.0, 1.0);
            c = blend_rgb(c, [255, 240, 178], glow);
        }

        let peak_back = 0.64 - 0.19 * (1.0 - (u * 2.2 - 0.7).abs()).max(0.0)
            - 0.14 * (1.0 - (u * 2.5 - 1.8).abs()).max(0.0);
        if v > peak_back {
            c = [66, 38, 86];
        }

        let peak_front = 0.79 - 0.18 * (1.0 - (u * 2.4 - 0.45).abs()).max(0.0)
            - 0.21 * (1.0 - (u * 2.1 - 1.55).abs()).max(0.0);
        if v > peak_front {
            c = [28, 22, 48];
        }
        c
    })?;

    // 4. Studio_Badge.png: Sapphire cobalt radial glow with sleek geometric diamond emblem
    write_procedural_png(&dir.join("Studio_Badge.png"), SIZE, |u, v| {
        let dx = u - 0.5;
        let dy = v - 0.5;
        let r = (dx * dx + dy * dy).sqrt();
        let mut c = [
            lerp_u8(36.0, 14.0, r * 1.4),
            lerp_u8(118.0, 28.0, r * 1.4),
            lerp_u8(246.0, 82.0, r * 1.4),
        ];

        let manhattan = dx.abs() + dy.abs();
        if (manhattan - 0.30).abs() < 0.032 {
            c = blend_rgb(c, [235, 248, 255], 0.95);
        } else if manhattan < 0.16 {
            c = blend_rgb(c, [96, 224, 255], 0.85);
        }
        if (r - 0.36).abs() < 0.015 {
            c = blend_rgb(c, [140, 214, 255], 0.55);
        }
        c
    })?;

    // 5. Synthwave.png: Retro striped sunset orb over violet/teal horizon
    write_procedural_png(&dir.join("Synthwave.png"), SIZE, |u, v| {
        let mut c = [
            lerp_u8(38.0, 178.0, v),
            lerp_u8(14.0, 48.0, v),
            lerp_u8(94.0, 142.0, v),
        ];
        let d = ((u - 0.5).powi(2) + (v - 0.48).powi(2)).sqrt();
        if d < 0.30 {
            let stripe = v > 0.46 && ((v * 26.0).fract() < 0.32);
            if !stripe {
                let t = ((v - 0.18) / 0.60).clamp(0.0, 1.0);
                c = [255, lerp_u8(226.0, 62.0, t), lerp_u8(92.0, 152.0, t)];
            }
        }
        if v > 0.74 {
            let t = (v - 0.74) / 0.26;
            c = [
                lerp_u8(30.0, 12.0, t),
                lerp_u8(34.0, 64.0, t),
                lerp_u8(88.0, 108.0, t),
            ];
            if ((v * 34.0).fract() < 0.14) && (u - 0.5).abs() < 0.26 {
                c = blend_rgb(c, [255, 136, 178], 0.65);
            }
        }
        c
    })?;

    // 6. Blueprint_01.png: Architectural technical blueprint with crisp white grid & rings
    write_procedural_png(&dir.join("Blueprint_01.png"), SIZE, |u, v| {
        let mut c = [
            lerp_u8(14.0, 24.0, (u + v) * 0.5),
            lerp_u8(64.0, 98.0, (u + v) * 0.5),
            lerp_u8(136.0, 184.0, (u + v) * 0.5),
        ];
        let gx = (u * 12.0).fract();
        let gy = (v * 12.0).fract();
        if gx < 0.045 || gy < 0.045 {
            c = blend_rgb(c, [145, 206, 255], 0.28);
        }

        let dx = u - 0.5;
        let dy = v - 0.5;
        let r = (dx * dx + dy * dy).sqrt();
        if (r - 0.30).abs() < 0.012 || (r - 0.18).abs() < 0.010 {
            c = blend_rgb(c, [240, 248, 255], 0.92);
        }
        if (dx.abs() < 0.008 && dy.abs() < 0.38) || (dy.abs() < 0.008 && dx.abs() < 0.38) {
            c = blend_rgb(c, [215, 238, 255], 0.72);
        }
        c
    })?;

    Ok(())
}

fn generate_demo_game_covers(dir: &Path) -> AppResult<()> {
    const SIZE: u32 = 192;

    // Starlight_Odyssey.png
    write_procedural_png(&dir.join("Starlight_Odyssey.png"), SIZE, |u, v| {
        let dx = u - 0.5;
        let dy = v - 0.5;
        let r = (dx * dx + dy * dy).sqrt();
        let mut c = [
            lerp_u8(48.0, 14.0, r * 1.4),
            lerp_u8(24.0, 16.0, r * 1.4),
            lerp_u8(122.0, 48.0, r * 1.4),
        ];
        let star = (dx.abs().powf(0.55) + dy.abs().powf(0.55)) < 0.42;
        if star {
            c = blend_rgb(c, [255, 224, 128], 0.92);
        }
        let ring = ((dx * 0.85 + dy * 0.52).powi(2) + (dy * 1.9 - dx * 0.6).powi(2)).sqrt();
        if (ring - 0.32).abs() < 0.025 {
            c = blend_rgb(c, [104, 224, 255], 0.85);
        }
        c
    })?;

    // Neon_Drift.png
    write_procedural_png(&dir.join("Neon_Drift.png"), SIZE, |u, v| {
        let mut c = [
            lerp_u8(16.0, 44.0, v),
            lerp_u8(22.0, 16.0, v),
            lerp_u8(52.0, 82.0, v),
        ];
        let streak = ((u * 1.4 - v * 0.9 + 0.5) * 6.0).fract();
        if streak < 0.08 {
            c = blend_rgb(c, [255, 86, 142], 0.75);
        }
        let dx = (u - 0.5).abs();
        let chevron = (v - (0.34 + dx * 0.85)).abs() < 0.045 && dx < 0.28;
        let chevron2 = (v - (0.50 + dx * 0.85)).abs() < 0.045 && dx < 0.28;
        if chevron || chevron2 {
            c = blend_rgb(c, [64, 240, 255], 0.95);
        }
        c
    })?;

    // Pixel_Forge.png
    write_procedural_png(&dir.join("Pixel_Forge.png"), SIZE, |u, v| {
        let mut c = [
            lerp_u8(12.0, 24.0, v),
            lerp_u8(78.0, 48.0, v),
            lerp_u8(62.0, 44.0, v),
        ];
        let dx = (u - 0.5).abs();
        let dy = (v - 0.5).abs();
        let hex = dx.max(dx * 0.5 + dy * 0.866);
        if hex < 0.30 && hex > 0.22 {
            c = blend_rgb(c, [255, 206, 82], 0.95);
        } else if hex <= 0.14 {
            c = blend_rgb(c, [84, 242, 168], 0.9);
        }
        c
    })?;

    // Cyber_Arena.png
    write_procedural_png(&dir.join("Cyber_Arena.png"), SIZE, |u, v| {
        let dx = u - 0.5;
        let dy = v - 0.5;
        let r = (dx * dx + dy * dy).sqrt();
        let mut c = [
            lerp_u8(146.0, 22.0, r * 1.5),
            lerp_u8(28.0, 18.0, r * 1.5),
            lerp_u8(84.0, 46.0, r * 1.5),
        ];
        if (r - 0.28).abs() < 0.032 {
            c = blend_rgb(c, [255, 118, 178], 0.92);
        }
        if (dx.abs() - dy.abs()).abs() < 0.035 && r < 0.24 {
            c = blend_rgb(c, [250, 245, 255], 0.92);
        }
        c
    })?;

    Ok(())
}

/// Creates a clean, privacy-safe synthetic workspace under `temp_root` for public GitHub README
/// showcase screenshots (`--snapshot-demo`) and returns a ready-to-render 6-category `AppConfig`
/// (`Games`, `Work`, `Creative`, `Media`, `Photos`, `Files`).
///
/// Uses generated colorful synthetic PNG artwork, real subfolders, clean demo documents, and
/// built-in Windows executables present on every Windows 11 installation.
pub fn build_demo_workspace(temp_root: &Path) -> AppResult<AppConfig> {
    fs::create_dir_all(temp_root)?;

    let games_dir = temp_root.join("Games");
    let projects_dir = temp_root.join("Projects");
    let photos_dir = temp_root.join("Photos");
    let design_assets_dir = temp_root.join("Design Assets");
    let models_3d_dir = temp_root.join("3D Models");
    let wallpapers_dir = temp_root.join("Wallpapers");
    let scripts_dir = temp_root.join("Scripts");
    let exports_dir = temp_root.join("Exports");
    let archive_dir = temp_root.join("Archive");

    for dir in [
        &games_dir,
        &projects_dir,
        &photos_dir,
        &design_assets_dir,
        &models_3d_dir,
        &wallpapers_dir,
        &scripts_dir,
        &exports_dir,
        &archive_dir,
    ] {
        fs::create_dir_all(dir)?;
    }

    // Create rich nested subfolders inside Projects and Photos for in-app File Explorer screenshots.
    for sub in [
        "Design Assets",
        "3D Models",
        "Wallpapers",
        "Scripts",
        "Exports",
        "Archive",
    ] {
        fs::create_dir_all(projects_dir.join(sub))?;
    }
    for sub in ["Wallpapers", "Exports", "Archive"] {
        fs::create_dir_all(photos_dir.join(sub))?;
    }

    // Generate crisp procedural PNG artwork in Photos and copy into Projects / Wallpapers / Design Assets.
    generate_demo_artworks(&photos_dir)?;
    generate_demo_game_covers(&games_dir)?;

    for art in [
        "Aurora.png",
        "Neon_Grid.png",
        "Sunset_Peaks.png",
        "Studio_Badge.png",
        "Synthwave.png",
        "Blueprint_01.png",
    ] {
        let src = photos_dir.join(art);
        fs::copy(&src, projects_dir.join(art))?;
    }
    fs::copy(photos_dir.join("Aurora.png"), wallpapers_dir.join("Aurora.png"))?;
    fs::copy(
        photos_dir.join("Sunset_Peaks.png"),
        wallpapers_dir.join("Sunset_Peaks.png"),
    )?;
    fs::copy(
        photos_dir.join("Synthwave.png"),
        wallpapers_dir.join("Synthwave.png"),
    )?;
    fs::copy(
        photos_dir.join("Aurora.png"),
        photos_dir.join("Wallpapers").join("Aurora.png"),
    )?;
    fs::copy(
        photos_dir.join("Studio_Badge.png"),
        design_assets_dir.join("Studio_Badge.png"),
    )?;
    fs::copy(
        photos_dir.join("Blueprint_01.png"),
        models_3d_dir.join("Blueprint_01.png"),
    )?;
    fs::copy(
        photos_dir.join("Synthwave.png"),
        exports_dir.join("Synthwave.png"),
    )?;

    // Write clean demo text, markdown, and JSON documents.
    fs::write(
        projects_dir.join("README.md"),
        "# Desktop Folders Demo Workspace\n\nClean synthetic files for showcase previews.\n",
    )?;
    fs::write(
        projects_dir.join("roadmap.txt"),
        "1. Instant hover open\n2. In-app expanding File Explorer\n3. Portable open-source defaults\n",
    )?;
    fs::write(
        projects_dir.join("workspace.json"),
        "{\n  \"theme\": \"dark-glass\",\n  \"dock_edge\": \"top\"\n}\n",
    )?;
    fs::write(
        photos_dir.join("README.md"),
        "# Demo Artwork Gallery\n\nGenerated procedural PNG previews.\n",
    )?;
    fs::write(
        photos_dir.join("palette.json"),
        "{\n  \"accent\": \"#60A5FA\",\n  \"surface\": \"#121620\"\n}\n",
    )?;
    fs::write(
        scripts_dir.join("build_notes.txt"),
        "cargo build --release\n",
    )?;
    fs::write(
        archive_dir.join("changelog.md"),
        "# Changelog\n\n- Initial release\n",
    )?;

    let notepad = PathBuf::from(r"C:\Windows\notepad.exe");
    let calc = PathBuf::from(r"C:\Windows\System32\calc.exe");
    let cmd = PathBuf::from(r"C:\Windows\System32\cmd.exe");
    let powershell = PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
    let explorer = PathBuf::from(r"C:\Windows\explorer.exe");

    let pick_system_exe = |candidates: &[(&str, &str)], fallback: (&str, &str)| -> (String, PathBuf) {
        for &(label, path) in candidates {
            let p = PathBuf::from(path);
            if p.exists() {
                return (label.to_string(), p);
            }
        }
        (fallback.0.to_string(), PathBuf::from(fallback.1))
    };

    let (creative_app_label, creative_app_path) = pick_system_exe(
        &[
            ("Paint", r"C:\Windows\System32\mspaint.exe"),
            ("Character Map", r"C:\Windows\System32\charmap.exe"),
        ],
        ("Notepad", r"C:\Windows\notepad.exe"),
    );
    let (media_app_label, media_app_path) = pick_system_exe(
        &[
            ("Volume Mixer", r"C:\Windows\System32\SndVol.exe"),
            ("Task Manager", r"C:\Windows\System32\Taskmgr.exe"),
        ],
        ("Notepad", r"C:\Windows\notepad.exe"),
    );

    let games = Category {
        id: "games".to_string(),
        name: "Games".to_string(),
        items: vec![
            item(
                "games-starlight-odyssey",
                "Starlight Odyssey",
                games_dir.join("Starlight_Odyssey.png"),
                ItemKind::Image,
            ),
            item(
                "games-neon-drift",
                "Neon Drift",
                games_dir.join("Neon_Drift.png"),
                ItemKind::Image,
            ),
            item(
                "games-pixel-forge",
                "Pixel Forge",
                games_dir.join("Pixel_Forge.png"),
                ItemKind::Image,
            ),
            item(
                "games-cyber-arena",
                "Cyber Arena",
                games_dir.join("Cyber_Arena.png"),
                ItemKind::Image,
            ),
            item(
                "games-library",
                "Games Library",
                games_dir.clone(),
                ItemKind::Folder,
            ),
            item(
                "games-scripts",
                "Scripts",
                scripts_dir.clone(),
                ItemKind::Folder,
            ),
        ],
    };

    let work = Category {
        id: "work".to_string(),
        name: "Work".to_string(),
        items: vec![
            item(
                "work-powershell",
                "PowerShell",
                powershell,
                ItemKind::App,
            ),
            item(
                "work-command-prompt",
                "Command Prompt",
                cmd,
                ItemKind::App,
            ),
            item("work-notepad", "Notepad", notepad, ItemKind::App),
            item("work-calculator", "Calculator", calc, ItemKind::App),
            item(
                "work-projects",
                "Projects",
                projects_dir.clone(),
                ItemKind::Folder,
            ),
            item(
                "work-scripts",
                "Scripts",
                scripts_dir.clone(),
                ItemKind::Folder,
            ),
            item(
                "work-readme",
                "README",
                projects_dir.join("README.md"),
                ItemKind::File,
            ),
            item(
                "work-config",
                "Workspace",
                projects_dir.join("workspace.json"),
                ItemKind::File,
            ),
        ],
    };

    let creative = Category {
        id: "creative".to_string(),
        name: "Creative".to_string(),
        items: vec![
            item(
                "creative-studio-tool",
                &creative_app_label,
                creative_app_path,
                ItemKind::App,
            ),
            item(
                "creative-studio-badge",
                "Studio Badge",
                photos_dir.join("Studio_Badge.png"),
                ItemKind::Image,
            ),
            item(
                "creative-blueprint",
                "Blueprint 01",
                photos_dir.join("Blueprint_01.png"),
                ItemKind::Image,
            ),
            item(
                "creative-design-assets",
                "Design Assets",
                design_assets_dir.clone(),
                ItemKind::Folder,
            ),
            item(
                "creative-3d-models",
                "3D Models",
                models_3d_dir.clone(),
                ItemKind::Folder,
            ),
            item(
                "creative-exports",
                "Exports",
                exports_dir.clone(),
                ItemKind::Folder,
            ),
        ],
    };

    let media = Category {
        id: "media".to_string(),
        name: "Media".to_string(),
        items: vec![
            item(
                "media-synthwave",
                "Synthwave",
                photos_dir.join("Synthwave.png"),
                ItemKind::Image,
            ),
            item(
                "media-sunset-peaks",
                "Sunset Peaks",
                photos_dir.join("Sunset_Peaks.png"),
                ItemKind::Image,
            ),
            item(
                "media-audio-mixer",
                &media_app_label,
                media_app_path,
                ItemKind::App,
            ),
            item(
                "media-wallpapers",
                "Wallpapers",
                wallpapers_dir.clone(),
                ItemKind::Folder,
            ),
            item(
                "media-exports",
                "Exports",
                exports_dir.clone(),
                ItemKind::Folder,
            ),
        ],
    };

    let photos = Category {
        id: "photos".to_string(),
        name: "Photos".to_string(),
        items: vec![
            item(
                "photos-aurora",
                "Aurora",
                photos_dir.join("Aurora.png"),
                ItemKind::Image,
            ),
            item(
                "photos-neon-grid",
                "Neon Grid",
                photos_dir.join("Neon_Grid.png"),
                ItemKind::Image,
            ),
            item(
                "photos-sunset-peaks",
                "Sunset Peaks",
                photos_dir.join("Sunset_Peaks.png"),
                ItemKind::Image,
            ),
            item(
                "photos-folder",
                "Photos",
                photos_dir.clone(),
                ItemKind::Folder,
            ),
            item(
                "photos-studio-badge",
                "Studio Badge",
                photos_dir.join("Studio_Badge.png"),
                ItemKind::Image,
            ),
            item(
                "photos-synthwave",
                "Synthwave",
                photos_dir.join("Synthwave.png"),
                ItemKind::Image,
            ),
            item(
                "photos-blueprint",
                "Blueprint 01",
                photos_dir.join("Blueprint_01.png"),
                ItemKind::Image,
            ),
            item(
                "photos-wallpapers",
                "Wallpapers",
                wallpapers_dir,
                ItemKind::Folder,
            ),
        ],
    };

    let files = Category {
        id: "files".to_string(),
        name: "Files".to_string(),
        items: vec![
            item("files-explorer", "File Explorer", explorer, ItemKind::App),
            item("files-projects", "Projects", projects_dir, ItemKind::Folder),
            item("files-archive", "Archive", archive_dir, ItemKind::Folder),
            item(
                "files-recycle-bin",
                "Recycle Bin",
                PathBuf::from("shell:RecycleBinFolder"),
                ItemKind::ShellSpecial,
            ),
            item(
                "files-design-assets",
                "Design Assets",
                design_assets_dir,
                ItemKind::Folder,
            ),
            item("files-3d-models", "3D Models", models_3d_dir, ItemKind::Folder),
            item("files-scripts", "Scripts", scripts_dir, ItemKind::Folder),
            item("files-exports", "Exports", exports_dir, ItemKind::Folder),
        ],
    };

    Ok(AppConfig {
        version: 1,
        dock_edge: DockEdge::Top,
        hide_main_icons: true,
        categories: vec![games, work, creative, media, photos, files],
    })
}

/// Loads config from `%APPDATA%\DesktopFolders\config.json`, or creates & saves `default_config()`.
pub fn load_or_create_config() -> AppResult<AppConfig> {
    let path = config_path()?;
    if path.exists() {
        load_config_from(&path)
    } else {
        let cfg = default_config();
        save_config_to(&cfg, &path)?;
        Ok(cfg)
    }
}

/// Loads config from an explicit JSON file path.
pub fn load_config_from(path: &Path) -> AppResult<AppConfig> {
    let raw = fs::read_to_string(path)?;
    let trimmed = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
    let config: AppConfig = serde_json::from_str(trimmed)?;
    Ok(config)
}

/// Atomically saves config to `%APPDATA%\DesktopFolders\config.json`.
pub fn save_config(config: &AppConfig) -> AppResult<()> {
    let path = config_path()?;
    save_config_to(config, &path)
}

/// Atomically writes config JSON (write temp file + sync + rename, with safe Windows replace fallback).
pub fn save_config_to(config: &AppConfig, path: &Path) -> AppResult<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let json = serde_json::to_string_pretty(config)?;

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| CONFIG_FILE_NAME.to_string());
    let tmp_name = format!("{file_name}.{pid}.{seq}.tmp");
    let tmp_path = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
        _ => PathBuf::from(tmp_name),
    };

    {
        let mut f = File::create(&tmp_path)?;
        f.write_all(json.as_bytes())?;
        f.write_all(b"\n")?;
        f.sync_all()?;
    }

    // `std::fs::rename` on Windows uses MoveFileExW(MOVEFILE_REPLACE_EXISTING).
    // If a transient lock/permissions edge case prevents direct replace, safely copy over target
    // without removing the existing file first, then remove the temp file.
    if let Err(rename_err) = fs::rename(&tmp_path, path) {
        if let Err(copy_err) = fs::copy(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(AppError::Io(std::io::Error::new(
                copy_err.kind(),
                format!(
                    "atomic replace failed (rename: {rename_err}; fallback copy: {copy_err})"
                ),
            )));
        }
        let _ = fs::remove_file(&tmp_path);
    }

    Ok(())
}

/// Checks whether the current user startup registry value (`HKCU\...\Run\DesktopFolders`) exists.
pub fn is_autostart_enabled() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        ) != ERROR_SUCCESS
        {
            return false;
        }

        let mut value_type = REG_VALUE_TYPE(0);
        let mut size: u32 = 0;
        let status = RegQueryValueExW(
            hkey,
            RUN_VALUE_NAME,
            None,
            Some(&mut value_type),
            None,
            Some(&mut size),
        );
        let _ = RegCloseKey(hkey);

        status == ERROR_SUCCESS && value_type == REG_SZ && size > 2
    }
}

/// Enables or disables launch-on-sign-in via `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
pub fn set_autostart_enabled(enabled: bool) -> AppResult<()> {
    let exe_cmd = if enabled {
        let exe = std::env::current_exe()?;
        Some(format!("\"{}\"", exe.display()))
    } else {
        None
    };

    unsafe {
        let mut hkey = HKEY::default();
        let mut open_res =
            RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, 0, KEY_SET_VALUE, &mut hkey);
        if open_res != ERROR_SUCCESS {
            open_res = RegCreateKeyW(HKEY_CURRENT_USER, RUN_SUBKEY, &mut hkey);
        }
        if open_res != ERROR_SUCCESS {
            return Err(AppError::Win32(format!(
                "Failed to open/create Run registry key (code {})",
                open_res.0
            )));
        }

        let op_res = if let Some(cmd) = exe_cmd {
            let wide: Vec<u16> = cmd.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes =
                std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            let st = RegSetValueExW(hkey, RUN_VALUE_NAME, 0, REG_SZ, Some(bytes));
            if st == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(AppError::Win32(format!(
                    "RegSetValueExW failed with code {}",
                    st.0
                )))
            }
        } else {
            let st = RegDeleteValueW(hkey, RUN_VALUE_NAME);
            if st == ERROR_SUCCESS || st == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(AppError::Win32(format!(
                    "RegDeleteValueW failed with code {}",
                    st.0
                )))
            }
        };

        let _ = RegCloseKey(hkey);
        op_res
    }
}

/// Opens `config.json` in the user's default editor via ShellExecuteW.
pub fn open_config_in_editor() -> AppResult<()> {
    let path = config_path()?;
    if !path.exists() {
        let cfg = default_config();
        save_config_to(&cfg, &path)?;
    }
    launcher::shell_open_path(&path)
}

/// Alias for `open_config_in_editor()`.
pub fn open_config_file() -> AppResult<()> {
    open_config_in_editor()
}

/// Opens `%APPDATA%\DesktopFolders` in Windows Explorer.
pub fn open_config_folder() -> AppResult<()> {
    let dir = app_data_dir()?;
    launcher::shell_open_path(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    static CFG_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn make_temp_dir(label: &str) -> PathBuf {
        let seq = CFG_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "desktop-folders-cfg-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn default_config_scans_and_auto_categorizes_portable_desktop() {
        let tmp = make_temp_dir("autocat");
        let user_desk = tmp.join("UserDesktop");
        let pub_desk = tmp.join("PublicDesktop");
        fs::create_dir_all(&user_desk).unwrap();
        fs::create_dir_all(&pub_desk).unwrap();

        fs::write(user_desk.join("desktop.ini"), b"ignored").unwrap();
        fs::write(user_desk.join("Thumbs.db"), b"ignored").unwrap();
        fs::write(user_desk.join("Space Quest.url"), b"[InternetShortcut]").unwrap();
        fs::write(user_desk.join("Visual Studio Code.lnk"), b"lnk").unwrap();
        fs::write(user_desk.join("OBS Studio.lnk"), b"lnk").unwrap();
        fs::write(user_desk.join("PowerToys.lnk"), b"lnk").unwrap();
        fs::write(user_desk.join("Wallpaper.png"), b"img").unwrap();
        fs::create_dir_all(user_desk.join("Documents")).unwrap();

        // Duplicate on Public Desktop should be skipped in favor of User Desktop
        fs::write(pub_desk.join("PowerToys.lnk"), b"public-dup").unwrap();
        fs::write(pub_desk.join("Steam.lnk"), b"public-game").unwrap();

        let cfg = default_config_from_dirs(&[user_desk.clone(), pub_desk.clone()]);
        assert_eq!(cfg.version, 1);
        assert_eq!(cfg.dock_edge, DockEdge::Top);
        assert!(cfg.hide_main_icons);

        let names: Vec<&str> = cfg.categories.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Games", "Work", "Tools", "Media", "Images", "Files"]
        );

        // Games: Space Quest.url + Steam.lnk
        assert_eq!(cfg.categories[CAT_GAMES].items.len(), 2);
        // Work: Visual Studio Code.lnk
        assert_eq!(cfg.categories[CAT_WORK].items.len(), 1);
        assert_eq!(cfg.categories[CAT_WORK].items[0].label, "Visual Studio Code");
        // Tools: deduplicated PowerToys.lnk from User Desktop only
        assert_eq!(cfg.categories[CAT_TOOLS].items.len(), 1);
        assert_eq!(
            cfg.categories[CAT_TOOLS].items[0].path,
            user_desk.join("PowerToys.lnk")
        );
        // Media: OBS Studio.lnk
        assert_eq!(cfg.categories[CAT_MEDIA].items.len(), 1);
        // Images: Wallpaper.png
        assert_eq!(cfg.categories[CAT_IMAGES].items.len(), 1);
        // Files: Documents folder + Recycle Bin
        assert_eq!(cfg.categories[CAT_FILES].items.len(), 2);
        let recycle = cfg.categories[CAT_FILES]
            .items
            .iter()
            .find(|i| i.kind == ItemKind::ShellSpecial)
            .expect("Recycle Bin item");
        assert_eq!(recycle.path, PathBuf::from("shell:RecycleBinFolder"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn default_config_returns_clean_non_empty_categories_on_empty_desktop() {
        let tmp = make_temp_dir("empty");
        let cfg = default_config_from_dirs(&[tmp.clone()]);
        assert_eq!(cfg.categories.len(), 6);
        assert!(cfg.categories[CAT_FILES]
            .items
            .iter()
            .any(|i| i.kind == ItemKind::ShellSpecial));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn build_demo_workspace_creates_valid_showcase_assets_and_six_categories() {
        let tmp = make_temp_dir("demo");
        let cfg = build_demo_workspace(&tmp).unwrap();

        let names: Vec<&str> = cfg.categories.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Games", "Work", "Creative", "Media", "Photos", "Files"]
        );

        for cat in &cfg.categories {
            assert!(
                cat.items.len() >= 4,
                "demo category {} should have at least 4 items for 2x2 preview",
                cat.name
            );
            for item in &cat.items {
                if item.kind != ItemKind::ShellSpecial {
                    assert!(
                        item.path.exists(),
                        "demo path missing in {}: {}",
                        cat.name,
                        item.path.display()
                    );
                }
            }
        }

        // Verify Projects & Photos contain real entries for the in-app File Explorer
        let proj_entries = catalog::list_directory_entries(&tmp.join("Projects")).unwrap();
        assert!(proj_entries.iter().any(|e| e.is_dir && e.name == "Design Assets"));
        assert!(proj_entries.iter().any(|e| !e.is_dir && e.name == "Aurora.png"));
        assert!(proj_entries.iter().any(|e| !e.is_dir && e.name == "README.md"));

        let photo_entries = catalog::list_directory_entries(&tmp.join("Photos")).unwrap();
        assert!(photo_entries.iter().any(|e| e.is_dir && e.name == "Wallpapers"));
        assert!(photo_entries.iter().any(|e| !e.is_dir && e.name == "Synthwave.png"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn config_round_trip_atomic_save_and_reload() {
        let tmp_dir = make_temp_dir("roundtrip");
        let cfg_file = tmp_dir.join("config.json");

        let mut cfg = default_config_from_dirs(&[]);
        save_config_to(&cfg, &cfg_file).unwrap();
        let loaded = load_config_from(&cfg_file).unwrap();
        assert_eq!(cfg, loaded);

        // Mutate and overwrite atomically
        cfg.dock_edge = DockEdge::Right;
        cfg.hide_main_icons = false;
        cfg.categories[0].name = "Gaming".to_string();
        save_config_to(&cfg, &cfg_file).unwrap();
        let reloaded = load_config_from(&cfg_file).unwrap();
        assert_eq!(cfg, reloaded);

        // Verify no stray .tmp files left behind
        let leftover_tmp: Vec<_> = fs::read_dir(&tmp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover_tmp.is_empty());

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn config_loads_with_utf8_bom() {
        let tmp_dir = make_temp_dir("bom");
        let cfg_file = tmp_dir.join("bom.json");

        let cfg = default_config_from_dirs(&[]);
        let content = format!("\u{feff}{}", serde_json::to_string_pretty(&cfg).unwrap());
        fs::write(&cfg_file, content).unwrap();

        let loaded = load_config_from(&cfg_file).unwrap();
        assert_eq!(cfg, loaded);

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn app_data_paths_point_to_desktop_folders() {
        let cfg_p = config_path().unwrap();
        assert!(cfg_p.ends_with(Path::new("DesktopFolders").join("config.json")));

        let bak_p = icon_backup_path().unwrap();
        assert!(bak_p.ends_with(
            Path::new("DesktopFolders").join("icon_positions_backup.json")
        ));
    }
}
