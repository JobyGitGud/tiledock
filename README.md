# TileDock

**Android-style 2×2 desktop folder tiles, an instant in-app file explorer, and a dark-glass media viewer for Windows — written in pure Rust.**

TileDock (`v0.3.0`) transforms a cluttered Windows desktop into a sleek, frosted dark-glass dock (or multiple independently placed bars across monitors) of 2×2 folder tiles. Hover any tile for an instant 0 ms peek into its apps, shortcuts, files, images, videos, and folders—or click any folder to expand into a fast, keyboard- and mouse-navigable in-app file explorer and media viewer without ever moving a single file on disk.

![TileDock overview](docs/images/01_dock_overview.png)

## Highlights

- **Instant 0 ms hover-to-peek** — Floating category panels appear immediately on hover with DWM transitions disabled (`DWMWA_TRANSITIONS_FORCEDISABLED`) and stay open while you browse, preview, or launch items.
- **2×2 Android-style folder tiles** — Each category tile renders a crisp 2×2 preview grid using real Windows Shell icons (`.lnk`, `.exe`, `.url`, folders, and documents), rounded image thumbnails (PNG, JPEG, WebP, GIF, BMP, ICO), and video thumbnails.
- **Expanding in-app File Explorer** — Click any folder inside a tile to seamlessly expand the panel into a full browser featuring mouse Back/Forward (`XBUTTON1` / `XBUTTON2`), `Alt+Left` / `Alt+Right`, `←` / `→` buttons, clickable breadcrumbs, `Explorer ↗` handoff, subfolder drill-down, and right-click **Add to Category**.
- **Hover previews & built-in Media Viewer** — Hover over images or animated GIFs for an enlarged dark-glass preview, or hover over videos (`.mp4`, `.webm`, `.mkv`, `.mov`) for instant muted hover-playback with click-to-unmute. Open any image or video in the built-in dark-glass Media Viewer with `◀ Prev` / `Next ▶`, Play/Pause, Mute/Unmute, and keyboard shortcuts (`Space`, `M`, `Esc`).
- **100% uniform custom dark-glass UI** — Every surface—docks, category panels, context menus, cascading submenus, the system tray menu, and input dialogs—is rendered in matching frosted dark-glass chrome with zero default Windows gray dialogs or menus.
- **Multi-bar & multi-monitor support with grid snapping** — Create multiple independent docks across monitors with zero monitor spillover (strict work-area clamping plus chevron/wheel bar scrolling). Drag-to-lock placement snaps cleanly to a 24 px grid with 16 px magnetic screen-edge and center snapping.
- **Per-icon desktop masking (zero files moved)** — Uses `LVM_GETITEMRECT` on `SysListView32` to mask only categorized icons on the primary monitor, keeping the native Windows desktop selection marquee and newly dropped desktop shortcuts working normally, leaving secondary monitors untouched, and never moving files on disk. Icons restore cleanly on exit, via the tray toggle, or with `--restore-icons`.
- **Pure native Rust (~2 MB)** — Lightweight single-binary executable (`tiledock.exe`, 66/66 passing tests) powered by Win32 layered windows (`UpdateLayeredWindow`), `tiny-skia`, and `fontdue`. No Electron, no WebView2, and 0% idle CPU.

## Showcase

### Instant Hover-to-Peek Panel
Hover over any 2×2 category tile for an immediate 0 ms peek into its items with real Windows Shell icons, rounded image thumbnails, and video thumbnails.

![Instant hover-to-peek panel](docs/images/02_instant_hover_panel.png)

### Expanding In-App File Explorer
Click any folder inside a category panel to expand into the built-in File Explorer with clickable breadcrumbs, `←` / `→` history buttons, mouse Back/Forward (`XBUTTON1` / `XBUTTON2`), `Alt+Left` / `Alt+Right`, `Explorer ↗`, and right-click **Add to Category**.

![Expanding in-app File Explorer](docs/images/03_in_app_explorer.png)

### Hover Preview & Dark-Glass Media Viewer
Hover images and GIFs for an enlarged dark-glass preview, hover `.mp4` / `.webm` / `.mkv` / `.mov` files for muted inline playback (click to unmute), or open items in the built-in dark-glass Media Viewer with `◀ Prev` / `Next ▶`, Play/Pause, Mute/Unmute, and `Space` / `M` / `Esc` controls.

![Dark-glass Media Viewer](docs/images/04_media_viewer.png)

### Sort, Categorize & Multi-Bar Grid Snap
Organize shortcuts and files without moving them on disk, create multiple docks across monitors with strict work-area clamping and scroll chevrons, and position bars effortlessly with 24 px grid + 16 px magnetic edge/center snapping and matching custom dark-glass menus.

![Sort, categorize, and multi-bar layout](docs/images/05_sort_and_multi_bar.png)

## Controls & Keyboard Shortcuts

| Action | Control |
| --- | --- |
| Peek inside a category | Hover over a 2×2 tile (instant 0 ms) |
| Pin / keep a category panel open | Left-click a tile |
| Create a new category | Click the `+` tile on a dock (or right-click tray → **New Category**) |
| Add items to a category | Click `+ Add` in the panel header, drag & drop onto any tile/panel, or right-click → **Add to Category** in the in-app Explorer |
| Launch file / app / shortcut | Left-click an item inside the panel |
| Open folder in the in-app Explorer | Left-click a folder inside the panel |
| Navigate Explorer history | Mouse `XBUTTON1` / `XBUTTON2`, `Alt+Left` / `Alt+Right`, `←` / `→` buttons, `Backspace`, or clickable breadcrumbs |
| Open current folder in Windows Explorer | Click `Explorer ↗` in the in-app Explorer header |
| Hover-enlarge image/GIF or hover-play video | Hover an image, GIF, or video (`.mp4`, `.webm`, `.mkv`, `.mov`); click video preview to unmute |
| Media Viewer controls | `◀ Prev` / `Next ▶` (or `Left` / `Right`), `Space` (Play/Pause), `M` (Mute/Unmute), `Esc` (Close) |
| Custom dark-glass context & cascading submenus | Right-click any tile, dock bar, panel item, Explorer entry, or the system tray icon |
| Move & snap a dock bar | Drag bar to lock into place (24 px grid + 16 px magnetic edge/center snap) |
| Scroll overflowing bars, panels, or Explorer | Mouse wheel (or bar chevron buttons) |
| Navigate items via keyboard | `Arrow Keys` / `Tab`, `Enter` to open, `Esc` to dismiss |

## Building & Running

### Prerequisites
- Windows 10 or Windows 11 (x64)
- Rust toolchain (`rustup` / `cargo`, Edition 2021)

### Build & Test

```powershell
cargo test
cargo build --release
```

The standalone executable is written to `target\release\tiledock.exe` (~2 MB).

### Run

```powershell
.\target\release\tiledock.exe
```

### CLI Flags

| Flag | Description |
| --- | --- |
| *(no flags)* | Start TileDock and the custom dark-glass system tray host |
| `--restore-icons` | Immediately clear any `SysListView32` icon mask and restore desktop icons |
| `--snapshot <dir>` | Render offscreen PNG verification snapshots using your live config into `<dir>` (default: `snapshots`) |
| `--snapshot-demo <dir>` | Render offscreen showcase PNGs using built-in synthetic demo data into `<dir>` (default: `snapshots-demo`) |

### Configuration

Your categories, multi-bar placements, appearance, and item lists are stored as human-readable JSON at:

```text
%APPDATA%\TileDock\config.json
```

You can edit it directly or open/reload it anytime from the TileDock system tray menu.

## Tech Stack

- **Rust (2021)** — native Windows binary (`tiledock.exe`) with thin LTO & stripped symbols (`66/66` tests)
- **`windows` (0.58)** — Win32 layered windows, DWM transition control, per-icon `LVM_GETITEMRECT` `SysListView32` masking, Shell icon extraction, DPI awareness, drag & drop, audio/media, and system tray integration
- **`tiny-skia`** — anti-aliased 2D vector & frosted dark-glass software rendering
- **`fontdue`** — fast native TrueType/OpenType text rasterization
- **`image`** — thumbnail & preview decoding for PNG, JPEG, WebP, GIF, BMP, and ICO
- **`serde` & `serde_json`** — persistent configuration serialization

## License

This project is licensed under the [MIT License](LICENSE).
