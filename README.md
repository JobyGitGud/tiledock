# Desktop Folders

**Android-style 2×2 folder tiles and an instant in-app file explorer for the Windows desktop — written in pure Rust.**

Desktop Folders replaces a cluttered primary monitor desktop with a sleek, frosted-glass dock of 2×2 folder tiles. Hover any tile for an instant 0 ms peek into its apps, shortcuts, files, and folders—or click any folder inside a tile to expand the popup into a fast, keyboard-navigable in-app file browser without ever moving a single file on disk.

![Desktop Folders dock overview](docs/images/01_dock_overview.png)

## Highlights

- **Instant 0 ms hover-to-peek** — Floating category panels appear immediately on hover with zero DWM animation delay and stay open while you browse or click through items.
- **2×2 Android-style folder tiles** — Each category renders a clean 2×2 preview grid using real Windows Shell icons (`.lnk`, `.exe`, `.url`, folders, and documents) plus rounded image thumbnails (PNG, JPEG, WebP, GIF, BMP, ICO).
- **Expanding in-app File Explorer** — Click any folder inside a tile to seamlessly expand the panel into a 5-column browser featuring `← Back`, clickable breadcrumb navigation, `Explorer ↗` handoff, subfolder drill-down, image thumbnails, full keyboard navigation (`Backspace`, arrow keys, `Enter`, `Esc`), and right-click **Add to Category**.
- **Create categories & neatly sort without moving files** — Organize your Desktop visually while keeping every file at its original path. Use the dock `+` button to add new categories, the panel `+ Add` header menu (multi-file/shortcut picker, folder picker, or uncategorized Desktop scanner), drag & drop directly onto tiles or panels, reorder items, and rename or delete categories anytime.
- **Per-monitor main-desktop icon hiding** — Uses Win32 `SetWindowRgn(..., RGN_DIFF)` on `SysListView32` to clip only the primary monitor's icon region while leaving secondary monitors completely untouched and moving zero files. Icons are restored automatically on exit, via the system tray toggle, or with `--restore-icons`.
- **Pure native Rust (~2.3 MB)** — Single lightweight binary powered by Win32 layered windows (`UpdateLayeredWindow`), `tiny-skia`, and `fontdue`. No Electron, no WebView2, and 0% idle CPU.

## Showcase

### Instant Hover-to-Peek Panel
Hover over any 2×2 category tile to immediately inspect and launch its items with crisp Windows Shell icons and thumbnails.

![Instant hover-to-peek panel](docs/images/02_instant_hover_panel.png)

### Expanding In-App File Explorer
Click a folder inside a category panel to expand into a 5-column in-app browser with breadcrumbs, back navigation, subfolder drill-down, and one-click promotion of nested files/folders into any category.

![Expanding in-app File Explorer](docs/images/03_in_app_explorer.png)

### Sort & Categorize Without Moving Files
Add new categories from the dock `+` button, pull in files/folders or uncategorized Desktop shortcuts from `+ Add`, drag & drop items directly onto tiles, or manage categories and items via right-click menus.

![Sort and categorize workflow](docs/images/04_sort_and_categorize.png)

## Controls & Keyboard Shortcuts

| Action | Control |
| --- | --- |
| Peek inside a category | Hover over a 2×2 tile (instant 0 ms) |
| Pin / keep a category panel open | Left-click a tile |
| Create a new category | Click the `+` tile on the dock (or right-click tray → **New Category**) |
| Add items to a category | Click `+ Add` in the panel header, or drag & drop files/folders onto any tile or open panel |
| Launch file / app / shortcut | Left-click an item inside the panel |
| Open folder in the in-app Explorer | Left-click a folder inside the panel |
| Open current folder in Windows Explorer | Click `Explorer ↗` in the in-app Explorer header |
| Category & item actions (rename, reorder, move, remove, delete, Add to Category) | Right-click a tile, panel item, or in-app Explorer entry |
| Scroll overflowing items | Mouse wheel over an open panel or in-app Explorer |
| Navigate items via keyboard | `Arrow Keys` / `Tab` |
| Open selected item or drill into folder | `Enter` / `Space` |
| Navigate up / back in in-app Explorer | `Backspace` (or click `← Back` / breadcrumb segment) |
| Close open panel / dismiss Explorer | `Esc` |
| Dock edge, hide/show main icons, Edit Mode, Autostart, Reload/Open config, Exit | Right-click the **Desktop Folders** system tray icon |

## Building & Running

### Prerequisites
- Windows 10 or Windows 11 (x64)
- Rust toolchain (`rustup` / `cargo`, Edition 2021)

### Build Release Binary

```powershell
cargo build --release
```

The standalone executable is written to `target\release\desktop-folders.exe`.

### Run

```powershell
.\target\release\desktop-folders.exe
```

### CLI Flags

| Flag | Description |
| --- | --- |
| *(no flags)* | Start the Desktop Folders dock and system tray host |
| `--restore-icons` | Immediately clear any `SysListView32` clipping region and restore primary-monitor desktop icons |
| `--snapshot <dir>` | Render offscreen PNG verification snapshots using your live config into `<dir>` (default: `snapshots`) |
| `--snapshot-demo <dir>` | Render offscreen showcase PNGs using built-in synthetic demo data into `<dir>` (default: `snapshots-demo`) |

### Configuration

Your categories, dock edge, appearance, and item lists are stored as human-readable JSON at:

```text
%APPDATA%\DesktopFolders\config.json
```

You can edit it directly or open it anytime from the system tray menu (**Open Config** / **Reload Config**).

## Tech Stack

- **Rust (2021)** — native Windows binary with LTO & stripped symbols
- **`windows` (0.58)** — Win32 layered windows, `SysListView32` region clipping, Shell icon extraction, DPI awareness, drag & drop, and system tray integration
- **`tiny-skia`** — anti-aliased 2D vector & rounded-card software rendering
- **`fontdue`** — fast native TrueType/OpenType text rasterization
- **`image`** — thumbnail decoding for PNG, JPEG, WebP, GIF, BMP, and ICO
- **`serde` & `serde_json`** — persistent configuration serialization

## License

This project is licensed under the [MIT License](LICENSE).
