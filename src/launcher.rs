//! Explicit-only item launcher (`ShellExecuteW`) and Explorer reveal helper.
//! Hover previews MUST NEVER call functions in this module.
//!
//! Owned by Builder A (`core-data-v3`).

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::types::{AppError, AppResult, ItemKind, TileItem};

fn str_to_wide_null(s: &str, field: &str) -> AppResult<Vec<u16>> {
    if s.contains('\0') {
        return Err(AppError::Launch(format!(
            "Invalid NUL byte in launch {field}"
        )));
    }
    Ok(s.encode_utf16().chain(std::iter::once(0)).collect())
}

fn os_str_to_wide_null(s: &OsStr, field: &str) -> AppResult<Vec<u16>> {
    let mut wide: Vec<u16> = Vec::with_capacity(s.len().saturating_add(1));
    for unit in s.encode_wide() {
        if unit == 0 {
            return Err(AppError::Launch(format!(
                "Invalid NUL code unit in launch {field}"
            )));
        }
        wide.push(unit);
    }
    wide.push(0);
    Ok(wide)
}

fn is_shell_special_path(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    lower.starts_with("shell:") || lower.starts_with("::{")
}

fn describe_shell_execute_error(code: isize) -> &'static str {
    match code {
        0 => "out of memory or resources",
        2 => "file not found",
        3 => "path not found",
        5 => "access denied",
        8 => "out of memory",
        11 => "invalid executable format",
        26 => "sharing violation",
        27 => "incomplete or invalid file association",
        28 => "DDE request timed out",
        29 => "DDE transaction failed",
        30 => "DDE busy",
        31 => "no application associated with file extension",
        32 => "DLL not found",
        _ => "unknown ShellExecuteW error",
    }
}

fn shell_execute_wide(
    verb: PCWSTR,
    file_display: &str,
    wide_file: &[u16],
    wide_params: Option<&[u16]>,
    wide_dir: Option<&[u16]>,
) -> AppResult<()> {
    if wide_file.len() <= 1 {
        return Err(AppError::Launch("Cannot launch an empty path".into()));
    }

    let params_ptr = wide_params
        .map(|v| PCWSTR(v.as_ptr()))
        .unwrap_or(PCWSTR::null());
    let dir_ptr = wide_dir
        .map(|v| PCWSTR(v.as_ptr()))
        .unwrap_or(PCWSTR::null());

    let res = unsafe {
        ShellExecuteW(
            HWND(std::ptr::null_mut()),
            verb,
            PCWSTR(wide_file.as_ptr()),
            params_ptr,
            dir_ptr,
            SW_SHOWNORMAL,
        )
    };

    let code = res.0 as usize;
    if code <= 32 {
        return Err(AppError::Launch(format!(
            "ShellExecuteW failed for '{}' (code {}: {})",
            file_display,
            code,
            describe_shell_execute_error(code as isize)
        )));
    }

    Ok(())
}

fn shell_execute(
    verb: PCWSTR,
    file: &str,
    params: Option<&str>,
    directory: Option<&str>,
) -> AppResult<()> {
    if file.trim().is_empty() {
        return Err(AppError::Launch("Cannot launch an empty target".into()));
    }
    let wide_file = str_to_wide_null(file, "target")?;
    let wide_params = match params {
        Some(p) => Some(str_to_wide_null(p, "parameters")?),
        None => None,
    };
    let wide_dir = match directory {
        Some(d) => Some(str_to_wide_null(d, "working directory")?),
        None => None,
    };
    shell_execute_wide(
        verb,
        file,
        &wide_file,
        wide_params.as_deref(),
        wide_dir.as_deref(),
    )
}

/// Internal helper used by `config.rs` (`open_config_in_editor`, `open_config_folder`).
pub(crate) fn shell_open_path(path: &Path) -> AppResult<()> {
    if path.as_os_str().is_empty() {
        return Err(AppError::Launch("Cannot open an empty path".into()));
    }
    let wide_file = os_str_to_wide_null(path.as_os_str(), "path")?;
    let display = path.to_string_lossy();
    shell_execute_wide(w!("open"), &display, &wide_file, None, None)
}

/// Opens any existing file, folder, video, image, or `shell:` special path externally via
/// `ShellExecuteW("open", ..., SW_SHOWNORMAL)`.
/// Must ONLY be called on explicit user action (click / Enter / "Open Externally").
pub fn open_path_external(path: &Path) -> AppResult<()> {
    if path.as_os_str().is_empty() {
        return Err(AppError::Launch("Cannot open an empty path".into()));
    }
    let is_special = is_shell_special_path(path);
    if !is_special && !path.exists() {
        return Err(AppError::Launch(format!(
            "Target does not exist: {}",
            path.display()
        )));
    }
    shell_open_path(path)
}

/// Checks whether the target path exists on disk (always true for `ItemKind::ShellSpecial`).
pub fn item_exists(item: &TileItem) -> bool {
    if item.kind == ItemKind::ShellSpecial || is_shell_special_path(&item.path) {
        return true;
    }
    item.path.exists()
}

/// Launches `item` via `ShellExecuteW("open", ..., SW_SHOWNORMAL)`.
/// Must ONLY be called on explicit click or keyboard Enter/Space.
pub fn launch_item(item: &TileItem) -> AppResult<()> {
    if item.path.as_os_str().is_empty() {
        return Err(AppError::Launch("Cannot launch an item with an empty path".into()));
    }
    let is_special = item.kind == ItemKind::ShellSpecial || is_shell_special_path(&item.path);
    if !is_special && !item.path.exists() {
        return Err(AppError::Launch(format!(
            "Target does not exist: {}",
            item.path.display()
        )));
    }

    // For scripts (.cmd/.bat/.ps1), pass parent directory so relative paths work as expected.
    // For .lnk/.url/Folder/Image/Video/ShellSpecial, pass None so Windows honors shortcut
    // Working Directory and default file associations cleanly.
    let wide_dir: Option<Vec<u16>> = if !is_special {
        let is_script = item
            .path
            .extension()
            .and_then(|e| e.to_str())
            .map(|ext| matches!(ext.to_ascii_lowercase().as_str(), "cmd" | "bat" | "ps1"))
            .unwrap_or(false);
        if is_script {
            match item.path.parent().filter(|p| !p.as_os_str().is_empty()) {
                Some(parent) => Some(os_str_to_wide_null(parent.as_os_str(), "working directory")?),
                None => None,
            }
        } else {
            None
        }
    } else {
        None
    };

    let wide_file = os_str_to_wide_null(item.path.as_os_str(), "path")?;
    let display = item.path.to_string_lossy();
    shell_execute_wide(w!("open"), &display, &wide_file, None, wide_dir.as_deref())
}

/// Formats the `explorer.exe` `/select,"..."` argument for a file or subdirectory,
/// or returns `None` for root paths that have no parent directory to select inside.
fn format_explorer_select_arg(path: &Path) -> Option<String> {
    path.parent()?;
    let raw = path.to_string_lossy();
    let trimmed = raw.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() || trimmed.contains('\0') || trimmed.contains('"') {
        return None;
    }
    Some(format!("/select,\"{trimmed}\""))
}

/// Opens Windows Explorer with `path` selected (`explorer.exe /select,"<path>"`),
/// or opens `shell:` special folders and drive roots directly.
pub fn open_file_location(path: &Path) -> AppResult<()> {
    if path.as_os_str().is_empty() {
        return Err(AppError::Launch("Cannot reveal an empty path".into()));
    }
    if is_shell_special_path(path) {
        return shell_open_path(path);
    }

    if !path.exists() {
        return Err(AppError::Launch(format!(
            "Cannot reveal missing path: {}",
            path.display()
        )));
    }

    match format_explorer_select_arg(path) {
        Some(params) => shell_execute(w!("open"), "explorer.exe", Some(&params), None),
        None => shell_open_path(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    #[test]
    fn item_exists_handles_shell_special_files_dirs_and_missing_paths() {
        let special = TileItem {
            id: "recycle".into(),
            label: "Recycle Bin".into(),
            path: PathBuf::from("shell:RecycleBinFolder"),
            kind: ItemKind::ShellSpecial,
        };
        assert!(item_exists(&special));

        let tmp = std::env::temp_dir().join(format!(
            "tiledock-launcher-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let file_path = tmp.join("sample.txt");
        fs::write(&file_path, b"demo").unwrap();
        let video_path = tmp.join("clip.mp4");
        fs::write(&video_path, b"video-placeholder").unwrap();

        let dir_item = TileItem {
            id: "dir".into(),
            label: "Temp Dir".into(),
            path: tmp.clone(),
            kind: ItemKind::Folder,
        };
        assert!(item_exists(&dir_item));

        let file_item = TileItem {
            id: "file".into(),
            label: "Sample".into(),
            path: file_path.clone(),
            kind: ItemKind::File,
        };
        assert!(item_exists(&file_item));

        let video_item = TileItem {
            id: "video".into(),
            label: "Clip".into(),
            path: video_path.clone(),
            kind: ItemKind::Video,
        };
        assert!(item_exists(&video_item));

        let missing = TileItem {
            id: "missing".into(),
            label: "Missing".into(),
            path: tmp.join("does-not-exist.exe"),
            kind: ItemKind::App,
        };
        assert!(!item_exists(&missing));

        let missing_video = TileItem {
            id: "missing-video".into(),
            label: "Missing Video".into(),
            path: tmp.join("does-not-exist.webm"),
            kind: ItemKind::Video,
        };
        assert!(!item_exists(&missing_video));

        let err = launch_item(&missing).unwrap_err();
        assert!(matches!(err, AppError::Launch(_)));

        let video_err = launch_item(&missing_video).unwrap_err();
        assert!(matches!(video_err, AppError::Launch(_)));

        let external_err = open_path_external(&missing_video.path).unwrap_err();
        assert!(matches!(external_err, AppError::Launch(_)));

        let reveal_err = open_file_location(&missing.path).unwrap_err();
        assert!(matches!(reveal_err, AppError::Launch(_)));

        let reveal_video_err = open_file_location(&missing_video.path).unwrap_err();
        assert!(matches!(reveal_video_err, AppError::Launch(_)));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn explorer_select_arg_handles_files_folders_videos_trailing_slash_and_roots() {
        assert_eq!(
            format_explorer_select_arg(Path::new(r"C:\Projects\README.md")).as_deref(),
            Some(r#"/select,"C:\Projects\README.md""#)
        );
        assert_eq!(
            format_explorer_select_arg(Path::new(r"C:\Videos\Highlight.mp4")).as_deref(),
            Some(r#"/select,"C:\Videos\Highlight.mp4""#)
        );
        assert_eq!(
            format_explorer_select_arg(Path::new(r"C:\Projects\Assets\")).as_deref(),
            Some(r#"/select,"C:\Projects\Assets""#)
        );
        assert_eq!(format_explorer_select_arg(Path::new(r"C:\")), None);
        assert_eq!(format_explorer_select_arg(Path::new("")), None);
        assert_eq!(
            format_explorer_select_arg(Path::new("C:\\Bad\0Path\\file.txt")),
            None
        );
        assert_eq!(
            format_explorer_select_arg(Path::new(r#"C:\Bad"Quote\file.txt"#)),
            None
        );
    }

    #[test]
    fn wide_encoding_and_launch_reject_empty_and_nul_without_panicking() {
        assert!(str_to_wide_null("safe.exe", "target").is_ok());
        assert!(matches!(
            str_to_wide_null("bad\0.exe", "target"),
            Err(AppError::Launch(_))
        ));
        assert!(matches!(
            os_str_to_wide_null(OsStr::new("bad\0path"), "path"),
            Err(AppError::Launch(_))
        ));

        let empty_item = TileItem {
            id: "empty".into(),
            label: "Empty".into(),
            path: PathBuf::new(),
            kind: ItemKind::File,
        };
        assert!(matches!(launch_item(&empty_item), Err(AppError::Launch(_))));
        assert!(matches!(
            open_path_external(Path::new("")),
            Err(AppError::Launch(_))
        ));
        assert!(matches!(
            open_file_location(Path::new("")),
            Err(AppError::Launch(_))
        ));
        // Special path with embedded NUL must return Launch error cleanly, never truncate.
        assert!(matches!(
            open_path_external(Path::new("shell:RecycleBinFolder\0extra")),
            Err(AppError::Launch(_))
        ));
    }
}
