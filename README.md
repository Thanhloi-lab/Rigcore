# RigCore

**RigCore** is a lightweight, unified Windows desktop application written in Rust that consolidates LCD screen rendering, AIO cooler monitoring, motherboard SuperIO fan control, Coolmoon USB hub PWM/ARGB sync, and PC LED/RGB lighting into a single background tray daemon (`RigCore.exe`).

When minimized to the System Tray, the `eframe`/`egui` OpenGL window is completely destroyed and the main thread sleeps on `GetMessageW` (~0% UI CPU usage) while hardware workers keep running in the background.

---

## Features

- **Jonsbo LCD & AIO Screens**
  - **USB Serial CDC (`VID_33C3`)**: Streams hardware-oriented Baseline JPEG frames (`turbojpeg.dll` SIMD zero-copy `TJPF_BGRX` / `TJSAMP_420` with pure-Rust fallback), brightness control, and power-state handling.
  - **MacroSilicon MS9132 (`VID_345F:9132`)**: Native display transport via `MSDISPLAYSDKWRRAPER.dll` with XDATA chip verification.
  - **AIO Cooler Block HID (`VID_5131:2007`)**: 64-byte HID telemetry output reports (CPU/GPU temp, load, power, clocks, fans, clock/date, RAM usage, display mode).
  - **Theme Engine & Media Foundation Renderer**: Imports/exports `.vmax` archives and JSON themes (`SchemeConfig`), NV12-to-BGRA fast-path video playback via Windows Media Foundation, 1:1 zero-copy composition, cached glyph masks, and `32×32` tiled frame rotation.
- **Motherboard SuperIO Fan Control (via PawnIO)**
  - Supports **Nuvoton** (`NCT6779D`, `NCT6791D`–`NCT6799D`) and **ITE** (`IT86xxE`, `IT87xxF`) SuperIO chips through the signed **PawnIO** kernel driver (`PawnIOLib.dll` + `LpcIO.bin`), synchronized via `Global\Access_ISABUS.HTP.Method`.
  - Non-blocking **Auto Calibrate** state machine (Quick Scan & Pair 100%↔20%, Deep Curve 100%→0% stop/start thresholds, ≥85°C thermal abort).
  - Graph & Mix fan curves with hysteresis and slew-rate limiting, plus multi-profile management (`%LOCALAPPDATA%\RigCore\fan_profiles\`) and FanControl `userConfig.json` import.
  - **4-layer BIOS Auto failsafe**: save-before-write registers, conflict detection (`FanControl.exe`), sensor-loss timeout (>5 s), and `Drop` restoration with `panic = "unwind"`.
- **Coolmoon USB Hub PWM/ARGB Sync (`VID_1A86:FE04..FE0A`)**
  - Dedicated HID hub worker with power-state resume handling and automatic retry/reconnect.
- **LED / RGB Lighting Control**
  - **Colorful 5V ARGB Controller (`VID_2F4C:1018`)**: HID 65-byte windowed RGB streaming (up to 200 addressable LEDs).
  - **ENE DDR5 RAM RGB**: SMBus access via PawnIO (`SmbusPIIX4.bin`) restricted strictly to allowed ENE RGB addresses (explicitly excluding SPD/EEPROM/PMIC `0x50..=0x57`).
- **Unified Telemetry & System Integration**
  - Single-thread sequential polling via `cpuidsdk.dll` (temperature-first selective polling) + Win32 system metrics (network throughput, audio volume, disk usage).
  - Power monitoring (`WM_POWERBROADCAST` display off/sleep/resume), lock-free thread watchdog, single-instance mutex, rotating logs (`%LOCALAPPDATA%\RigCore\logs\rigcore.log`), `--diag` JSON diagnostics, and Task Scheduler autostart (`--minimized`).

---

## Requirements

- **OS**: Windows 10 / 11 (x64)
- **Privileges**: Administrator (`requireAdministrator` manifest embedded in `RigCore.exe`)
- **Optional Driver**: [PawnIO](https://pawnio.eu) (`C:\Program Files\PawnIO\PawnIOLib.dll` + signed driver) — required **only** for SuperIO Fan Control and ENE DDR5 RAM SMBus RGB. LCD screens, AIO HID, Coolmoon Hub, and Colorful 5V ARGB work without PawnIO.
- **Build Toolchain** (to compile from source):
  - Rust stable (`x86_64-pc-windows-msvc`)
  - [Inno Setup 6](https://jrsoftware.org/isinfo.php) (`ISCC.exe`) — required only to build the Windows installer.

### Runtime Binaries (Local Staging)

Native runtime modules are excluded from Git and staged locally under `rigcore-rs/dist/dll/` (copied into `dist\RigCore\dll\` during packaging, or placed in `<exe_dir>\dll\` / `%LOCALAPPDATA%\RigCore\dll\`):

- `cpuidsdk.dll` — CPUID SDK telemetry library
- `turbojpeg.dll` — libjpeg-turbo SIMD encoder (optional; pure-Rust fallback built in)
- `MSDISPLAYSDKWRRAPER.dll` — MacroSilicon MS9132 wrapper
- `LpcIO.bin` — Signed PawnIO module for SuperIO LPC access
- `SmbusPIIX4.bin` — Signed PawnIO module for SMBus access

---

## Project Layout

```text
RigCore/
├── .gitignore
├── README.md
└── rigcore-rs/
    ├── Cargo.toml                  # Workspace root (version 1.0.0, lto="thin", panic="unwind")
    ├── ARCHITECTURE.md             # Detailed architecture, threading model & invariants (Vietnamese)
    ├── crates/
    │   ├── rigcore-core/           # Core library: device, fan, led, render, system, telemetry, theme
    │   └── rigcore-gui/            # Win32 tray daemon + egui/eframe desktop UI + app icons/manifest
    └── installer/
        ├── RigCore.iss             # Inno Setup 6 installer script
        ├── build_installer.ps1     # Release build, payload staging & ISCC packaging script
        └── assets/rigcore.ico
```

---

## Build & Test

> **Note:** Because `RigCore.exe` embeds `requireAdministrator`, running `cargo test --workspace` from a non-elevated shell triggers Win32 error `740` when executing the `rigcore-gui` test binary. Use the targeted commands below.

```powershell
Set-Location rigcore-rs

# Type-check the full workspace (rigcore-core + rigcore-gui)
cargo check --workspace

# Run unit tests in rigcore-core
cargo test -p rigcore-core -- --nocapture

# Build optimized release binaries
cargo build --release --workspace
```

Optional environment variables for local media/theme smoke tests:
- `RIGCORE_SAMPLE_MP4` — path to an `.mp4` sample video for `mf_decodes_real_sample_back_mp4` and `benchmark_1920x462_frame_pipeline_budget`.
- `RIGCORE_SAMPLE_THEME_DIR` — directory containing `NyanCat.json` / `916H01.json` for `parse_real_workspace_themes`.

---

## Building the Windows Installer

With the 5 runtime modules placed in `rigcore-rs/dist/dll/` and Inno Setup 6 installed:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File rigcore-rs\installer\build_installer.ps1
```

Outputs:
- Staged portable directory: `rigcore-rs\dist\RigCore\`
- Installer executable: `rigcore-rs\dist\RigCore-Setup-1.0.0-x64.exe`

You can pass `-SkipCargo` if `rigcore-rs\target\release\RigCore.exe` is already built.

---

## Diagnostics & Runtime Data

- Print non-invasive JSON diagnostics without opening the GUI:
  ```powershell
  .\rigcore-rs\dist\RigCore\RigCore.exe --diag
  ```
- User data location: `%LOCALAPPDATA%\RigCore\` (`config.json`, `fan_profiles\`, `themes\`, `logs\rigcore.log`).
