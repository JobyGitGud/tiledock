# TileDock Blood 0.0.25 Windows Platform Build & Codegen Notes

## Host & Toolchain Verification

- **Compiler:** `blood 0.0.25 (store vintage #e480e909)`
- **C/LLVM backend:** `Ubuntu clang version 21.1.8`
- **Host OS used for cross-target verification:** Linux `x86_64-pc-linux-gnu`
- **Package:** `blood/platform/package.blood` (`tiledock.platform` v0.3.0)

## Target Codegen Check Results

### 1. `x86_64-pc-windows-msvc` (LLVM IR emission)

Command:

```sh
cd blood/platform
blood build tiledock.platform.main --target x86_64-pc-windows-msvc --emit ir -o /tmp/tiledock-win-msvc.ll
```

Result: **PASS (exit 0)**

- Emitted `33` LLVM IR shards (`schema: b2.seed.ir.v1`), `MANIFEST.txt`, `blood0.res` (Windows PE `VERSIONINFO` resource), `bootstrap.ps1`, and `bootstrap.sh`.
- Verified LLVM IR header in `0022-shard_0.ll`:
  - `target datalayout = "e-m:w-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128"`
  - `target triple = "x86_64-pc-windows-msvc"`
- Verified Win32 FFI `declare` symbols emitted directly in the IR shards:
  - `declare i32 @SetProcessDpiAwarenessContext(i64) nounwind`
  - `declare i64 @FindWindowW(ptr, ptr) nounwind`
  - `declare i64 @FindWindowExW(i64, i64, ptr, ptr) nounwind`
  - `declare i32 @SetWindowRgn(i64, i64, i32) nounwind`
  - `declare i32 @InvalidateRect(i64, i64, i32) nounwind`
  - `declare i32 @RedrawWindow(i64, i64, i64, i32) nounwind`
- Verified COFF `.obj` lowering on Linux using `clang-21`:

```sh
clang -c -O3 -march=x86-64-v3 -ffp-contract=off -Wno-override-module \
  --target=x86_64-pc-windows-msvc /tmp/tiledock-win-msvc.ll/0022-shard_0.ll \
  -o /tmp/shard_0.obj
```

Output: `x86-64 COFF object file, not stripped, 7 sections, 45 symbols`.

### 2. `windows-x64` (Blood target alias)

Command:

```sh
cd blood/platform
blood build tiledock.platform.main --target windows-x64 --emit ir -o /tmp/tiledock-win-x64.ll
```

Result: **PASS (exit 0)** — resolves identically to `x86_64-pc-windows-msvc` (`33` IR shards).

### 3. `windows-arm64`

Command:

```sh
cd blood/platform
blood build tiledock.platform.main --target windows-arm64 --emit ir -o /tmp/tiledock-win-arm64.ll
```

Result: **PASS (exit 0)** — emits `33` IR shards for `aarch64-pc-windows-msvc`.

### 4. `x86_64-pc-windows-gnu`

Command:

```sh
cd blood/platform
blood build tiledock.platform.main --target x86_64-pc-windows-gnu --emit ir -o /tmp/tiledock-win-gnu.ll
```

Result: **UNSUPPORTED IN BLOOD 0.0.25 (exit 1)**

Exact compiler output:

```text
error: unrecognized target 'x86_64-pc-windows-gnu'
supported: macos-arm64, macos-x64, linux-x64, linux-arm64, windows-x64, windows-arm64, wasm32-unknown, wasm32-wasi, ios-arm64, ios-sim-arm64, maccatalyst-arm64, tvos-arm64, tvos-sim-arm64, visionos-arm64, visionos-sim-arm64, watchos-arm64, watchos-sim-arm64, android-arm64 (or an LLVM triple such as x86_64-unknown-linux-musl)
```

### 5. `--emit staticlib` on Windows

Command:

```sh
cd blood/platform
blood build tiledock.platform --target x86_64-pc-windows-msvc --emit staticlib -o /tmp/tiledock-win-msvc.lib
```

Result: **UNSUPPORTED IN BLOOD 0.0.25 (exit 1)**

Exact compiler output:

```text
error: --staticlib is supported for arm64 Apple and Linux ELF targets only; 'x86_64-pc-windows-msvc' is not supported
```

## Exact Windows `.exe` Linking Requirements (Phase 2 Windows CI / Native PC Build)

### Prerequisites on Windows (`x86_64-pc-windows-msvc`)

1. **Blood 0.0.25** (`blood.exe` on `PATH`).
2. **LLVM / Clang 16+** (`clang.exe` and `lld-link.exe` on `PATH`; Blood compiles IR shards with `-fms-runtime-lib=dll` and links with `-fuse-ld=lld`).
3. **Windows 10/11 SDK + Visual Studio Build Tools (MSVC CRT / UCRT)** providing the import libraries in `LIB`:
   - Blood runtime system libraries (automatically added by Blood):
     - `kernel32.lib`
     - `synchronization.lib`
     - `bcrypt.lib`
     - `ws2_32.lib`
     - `legacy_stdio_definitions.lib`
     - `msvcrt.lib`
     - `ucrt.lib`
     - `vcruntime.lib`
   - TileDock Win32 platform libraries (declared in `blood/platform/package.blood` under `ffi.windows.libs`):
     - `user32.lib` — layered windows (`UpdateLayeredWindow`, `CreateWindowExW`, `RegisterClassExW`, `SendMessageTimeoutW`, `SetProcessDpiAwarenessContext`, `EnumWindows`, `EnumDisplayMonitors`, `GetMonitorInfoW`, `CreateIconIndirect`, `DrawIconEx`, `GetIconInfo`, `TrackMouseEvent`, `GetKeyState`)
     - `gdi32.lib` — DIB sections & `SysListView32` regions (`CreateCompatibleDC`, `CreateDIBSection`, `CreateBitmap`, `GetDIBits`, `GetObjectW`, `CreateRectRgn`, `CombineRgn`, `GetWindowRgn`, `SetWindowRgn`, `InvalidateRect`, `RedrawWindow`)
     - `dwmapi.lib` — instant hover/click popups (`DwmSetWindowAttribute` with `DWMWA_TRANSITIONS_FORCEDISABLED = 3`)
     - `shcore.lib` — per-monitor effective DPI (`GetDpiForMonitor`)
     - `shell32.lib` — system tray, drag-and-drop, Shell launcher & icons (`Shell_NotifyIconW`, `ShellExecuteW`, `SHGetFileInfoW`, `SHCreateItemFromParsingName`, `DragAcceptFiles`, `DragQueryFileW`, `DragQueryPoint`, `DragFinish`)
     - `ole32.lib` — STA COM lifecycle & Shell dialogs (`CoInitializeEx`, `CoUninitialize`, `CoCreateInstance`, `CoTaskMemFree`)
     - `kernel32.lib` — cross-process `SysListView32` memory access & zero-leak Job Objects (`GetModuleHandleW`, `GetLastError`, `OpenProcess`, `CloseHandle`, `VirtualAllocEx`, `VirtualFreeEx`, `ReadProcessMemory`, `WriteProcessMemory`, `CreateJobObjectW`, `SetInformationJobObject`, `AssignProcessToJobObject`, `TerminateJobObject`, `CreateEventW`, `WaitForSingleObject`)
     - `wtsapi32.lib` — session lock/unlock recovery (`WTSRegisterSessionNotification`, `WTSUnRegisterSessionNotification`)
     - `winmm.lib` — low-latency video PCM audio playback (`waveOutOpen`, `waveOutPrepareHeader`, `waveOutWrite`, `waveOutUnprepareHeader`, `waveOutReset`, `waveOutClose`)

### Native Windows Build Command (Phase 2 Unified Executable)

From the repository root on Windows (`x86_64-pc-windows-msvc`):

```powershell
.\blood\scripts\build-windows.ps1 -RunSnapshotDemo
```

Or run the workspace commands directly:

```powershell
cd blood
blood check
blood test
blood lint
blood build tiledock.main --release -o dist\tiledock.exe
.\dist\tiledock.exe --version
.\dist\tiledock.exe --snapshot-demo dist\snapshots-demo
.\dist\tiledock.exe --restore-icons
```

For linking a cross-emitted Linux IR bundle on Windows (including `-GuiSubsystem` for `/SUBSYSTEM:WINDOWS`):

```powershell
.\blood\scripts\build-windows.ps1 -IrDir .\tiledock-win-msvc-ir -OutPath .\blood\dist\tiledock.exe -GuiSubsystem
```

To build only the portable CLI snapshot binary on Linux/macOS/Windows without Win32 GUI libraries:

```sh
cd blood
blood build tiledock.cli.main --release -o ./tiledock-cli
./tiledock-cli --snapshot-demo ./snapshots-demo
```

### Cross-Compiling IR on Linux and Linking on Windows

When emitting an IR bundle on Linux (`blood build ... --target x86_64-pc-windows-msvc --emit ir -o out-ir`), `bootstrap.ps1` only appends Blood's default runtime `sysLibs`. To link the Win32 platform package from an emitted IR bundle on Windows, append the TileDock Win32 import libraries to the `clang` link invocation:

```powershell
clang -fms-runtime-lib=dll -fuse-ld=lld --target=x86_64-pc-windows-msvc `
  -Wl,/Brepro -Wl,/NODEFAULTLIB:libcmt -Wl,/STACK:8388608 -Wl,/OPT:REF -Wl,/OPT:SAFEICF `
  -o tiledock-platform.exe @.obj/objects.rsp blood0.res `
  -lkernel32 -lsynchronization -lbcrypt -lws2_32 -llegacy_stdio_definitions `
  -lmsvcrt -lucrt -lvcruntime `
  -luser32 -lgdi32 -ldwmapi -lshcore -lshell32 -lole32 -lwtsapi32 -lwinmm
```

### ABI & COM Integration Notes for Phase 2 Windows Bring-up

- All Win32 x64 `@repr(C)` struct sizes and alignments are verified by `blood test` (`src/win32_ffi_tests.blood`): `POINT` (8), `SIZE` (8), `RECT` (16), `BLENDFUNCTION` (4), `BITMAPINFOHEADER` (40), `BITMAPINFO` (44), `BITMAP` (32), `ICONINFO` (32), `WINDOWPOS` (40), `WNDCLASSEXW` (80), `MSG` (48), `TRACKMOUSEEVENT` (24), `MONITORINFO` (40), `MONITORINFOEXW` (104), `LVITEMW` (88), `GUID` (16), `NOTIFYICONDATAW` (976), `SHFILEINFOW` (696), `WAVEHDR` (48), `JOBOBJECT_BASIC_LIMIT_INFORMATION` (64), `IO_COUNTERS` (48), `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` (144).
- `WAVEFORMATEX` is 18 bytes packed (`pshpack1.h`) in Windows headers and 20 bytes naturally aligned under `@repr(C)`; all 7 fields sit at identical offsets (`0, 2, 4, 8, 12, 14, 16`), so `waveOutOpen` reads the exact 18-byte PCM header cleanly when `cb_size == 0`.
- COM interface vtable calls (`IShellItemImageFactory::GetImage` and `IFileOpenDialog`) and Win32 callback trampolines (`WndProc`, `EnumDisplayMonitors`, `EnumWindows`) can be wired via `@c_fn` exports in the root executable or a tiny C shim in `ffi.windows.c_sources` during Phase 2 integration when `blood/core`, `blood/render`, and `blood/platform` are linked together.
