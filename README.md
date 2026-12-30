# ThermCheck

[![Build](https://github.com/Levan-Demetrashvili/thermcheck/actions/workflows/build.yml/badge.svg)](https://github.com/Levan-Demetrashvili/thermcheck/actions/workflows/build.yml)
[![Latest release](https://img.shields.io/github/v/release/Levan-Demetrashvili/thermcheck)](https://github.com/Levan-Demetrashvili/thermcheck/releases/latest)

**Why is my laptop or PC slow, hot or loud?** ThermCheck answers that in plain words and offers one-click fixes.

It's a small, native Windows app written in Rust, for laptops and desktop PCs running Windows 10 or 11. On
gaming laptops it also watches what matters most there: which GPU is awake, the power mode and battery drain. It can
also [undervolt or overvolt an NVIDIA graphics card](#gpu-tuning), with automatic safety limits.

## Download and install

1. Open the [**Releases**](../../releases/latest) page and download `ThermCheck-1.2.0-setup.exe`.
2. Run it. No administrator rights are needed: it installs for your user only, in
   `%LOCALAPPDATA%\Programs\ThermCheck`, and adds a Start menu shortcut (a desktop shortcut is optional).
3. To remove it, go to *Settings → Apps → ThermCheck → Uninstall*. You'll be asked whether to keep your
   settings and history.

Running a newer setup.exe upgrades in place and keeps your settings.

> **SmartScreen warning:** the app isn't code-signed yet (signing through SignPath Foundation is being set up;
> see the [code signing policy](CODE_SIGNING_POLICY.md)), so Windows may say it "protected your PC" on the first
> run. Click *More info → Run anyway*. Each download has a `.sha256` file you can use to check that it wasn't
> changed:
> ```powershell
> (Get-FileHash .\ThermCheck-1.2.0-setup.exe -Algorithm SHA256).Hash
> ```

**Portable version:** `ThermCheck-1.2.0-win64.zip` holds the same exe. Unzip it and run `ThermCheck.exe`
directly, or run `install.cmd` for a script-based install.

**Requirements:** 64-bit Windows 10 or 11.

## What it checks

| Area | Detects | Fix offered |
|---|---|---|
| Processor | One app hogging the CPU. Windows Update, antivirus and indexing are explained, never closed | Close the app (asks first) |
| Memory | RAM almost full; browsers using several GB | Close the app |
| Gaming GPU | NVIDIA GPU busy, or kept awake on battery; screen running in dGPU/Ultimate mode | Make that app use the power-saving GPU |
| Heat | Processor slowing itself down (heat vs. power saving), GPU or chassis too hot | Switch power mode |
| Disk | Disk busy (and by which app), drive C: almost full | Open Storage settings |
| Battery | Fast drain in watts, battery-saver or performance-mode mismatches, low battery | Switch power mode |
| Housekeeping | No restart in 7+ days, too many startup apps, lots of memory swapped to disk | Restart in 1 min / open Startup apps |

Closing apps, changing the GPU preference and restarting always ask first. Windows' own processes are protected
and can't be closed from the app.

## Pages

- **Check-up:** a one-line verdict, status chips and one card per problem, each with its fix buttons.
- **Live view:**
  - CPU, memory, GPU and power tiles, plus a 5-minute chart.
  - *What's using your computer*: one row per app with a load dot (light / moderate / heavy), a bar, plain details
    (memory, processes, ⚡ gaming GPU, busy disk) and a Close button. Sort by processor, memory, graphics or disk.
- **GPU Tuning:** make an NVIDIA card cooler and quieter, or steadier in games (see below).
- **History:** charts for 3 hours, 24 hours or 7 days; the apps that kept the computer busiest; and every problem
  the background monitor recorded.
- **Settings:** background checks (every 15 minutes by default, from 1 minute to 1 hour), notifications,
  sensitivity, tray, start with Windows, theme and how long history is kept.

Closing the window keeps the app running in the tray when that option is on. Left-click the tray icon to reopen
it; right-click it for *Check now* and *Quit*.

## GPU Tuning

Makes an NVIDIA graphics card cooler and quieter, or steadier in games:

- **Undervolt** (light, medium, strong): less voltage at every speed, plus a lower top speed. Usually cooler and
  quieter.
- **Overvolt** (light, medium): more voltage at every speed, for cards that are unstable in games. The maximum
  voltage set by the card's maker is never raised.

It works by shifting the card's voltage curve through NVIDIA's own driver library (NVML). Hover over a *Try it*
button to see the exact numbers.

How it stays safe:

- Only these fixed levels exist, and the driver's own limits apply on top.
- Each change is a 60-second trial that undoes itself unless you click *Keep it*.
- A separate guard process restores factory settings if the card reaches 88°C, the charger is unplugged, the
  computer slept, the driver restarts or gives an unexpected answer, or ThermCheck closes or crashes.
- Nothing is applied at startup. A restart always clears the tuning.
- A level that fails, or that was on trial when the computer crashed, is blocked, along with any stronger one of the
  same kind.

No software can promise that every card is stable at every level: a game or the computer may still freeze, so save
your work before a trial.

It needs an NVIDIA card (GTX 16 series or newer is likely to work), a recent driver, the charger plugged in (on
laptops) and administrator permission, which Windows asks for each time. The rest of ThermCheck still runs without
administrator rights. Processor voltage isn't supported: on Windows it needs a kernel driver, which would be a
security risk.

## Command line

| Option | What it does |
|---|---|
| *(none)* | Opens the window and runs a check-up |
| `--tray` | Starts hidden in the system tray (used by "Start with Windows") |
| `--page <name>` | Opens on a page: `checkup`, `live`, `tuning`, `history`, `settings` |
| `--probe` | Prints one snapshot and its findings to the console, without a window |
| `--version`, `--help` | Prints the version, or all options |

## Privacy

Everything stays on your computer. ThermCheck makes no network connections, apart from listening on
`127.0.0.1` so that launching it a second time brings the running window forward. Its data lives in
`%APPDATA%\ThermCheck`:

- `settings.json`: your settings
- `samples.jsonl`: history samples
- `events.jsonl`: recorded problems
- `thermcheck.log`: errors and crashes

## How it works

- **sysinfo:** per-app CPU, memory and disk use.
- **PDH performance counters:** per-process GPU use, processor speed, disk busy %, thermal zone.
- **DXGI:** works out which GPU is integrated and which is the gaming GPU. GPU use is read without waking a
  sleeping NVIDIA card, and its temperature is read through NVML only while it's already awake.
- **powrprof, GetSystemPowerStatus and WMI:** power mode, battery state and drain in watts.

Reliability:

- Errors are written to a rotating log file.
- The background engine restarts itself if it crashes.
- Only one copy can run at a time (a named mutex decides this).
- Settings are saved atomically.
- Corrupt history lines are skipped.

## Building from source

You need:

- [Rust](https://rustup.rs) 1.85 or newer. The GNU toolchain (`stable-x86_64-pc-windows-gnu`) works without
  Visual Studio.
- Optional: `windres` from [MSYS2](https://www.msys2.org) (`pacman -S mingw-w64-ucrt-x86_64-gcc`, which
  includes windres and the preprocessor it needs). It embeds the icon and version info in the exe. Without it the build still works, but the exe has the default
  icon.
- Optional: [Inno Setup 6](https://jrsoftware.org/isinfo.php) (`winget install JRSoftware.InnoSetup`) to
  build `setup.exe`.

Quick build and run:

```powershell
cargo run --release
```

Full release (format check, clippy with warnings as errors, all unit tests, optimized build, zip and setup.exe,
each with a SHA-256 checksum, then a Microsoft Defender scan of the finished files). It stops at the first failure:

```powershell
powershell -ExecutionPolicy Bypass -File build-release.ps1
```

Everything ends up in `dist\`. The tests cover:

- the rules: every finding, the sensitivity levels, and "risky fixes always ask first"
- settings and history files: round trips, upgrades, corruption and pruning
- the fix buttons' safety checks: they refuse to close Windows processes, the app itself, or a reused process ID
- the icon file, the crash log and command-line parsing
- GPU tuning, on a simulated graphics card: limits, the trial, and restoring factory settings after heat, sleep,
  crashes and driver errors
- the real ThermCheck.exe on virtual NVIDIA cards ([`tests/virtual-gpu`](tests/virtual-gpu)): 56 cards from the
  GTX 600 to the RTX 50 series, old drivers, and cards that overheat, crash or freeze. Runs on GitHub only, because
  it installs a pretend NVIDIA driver
- a headless render of every page and dialog in both themes

The tests never close apps or change settings.

GitHub Actions runs the same script on every pull request and every push to `master`
([`build.yml`](.github/workflows/build.yml)). The built files can be downloaded from each run's *Artifacts*
section. Pushing a version tag (for example `v1.2.0`) also creates a **draft** release with the files attached; check
it on the Releases page, then publish it.

Tip: if the source folder is synced (OneDrive, Dropbox), put the build output elsewhere with a local
`.cargo/config.toml` (it's git-ignored), containing `[build]` and `target-dir = "C:/path/outside/sync"`.

## Code map

| Path | Role |
|---|---|
| `src/main.rs` | Command line, startup |
| `src/win.rs` | Windows APIs: PDH, DXGI, NVML, power mode, battery, window show/hide |
| `src/sampler.rs` | One snapshot of everything, per app |
| `src/rules.rs` | Plain-language findings and fixes |
| `src/fixes.rs` | What the fix buttons do |
| `src/engine.rs` | Background thread: sampling, check-ups, monitor, notifications |
| `src/tune.rs` | GPU tuning: levels, limits and the safety guard |
| `src/tune_win.rs` | GPU tuning: NVML, the administrator process, events |
| `src/storage.rs` | Settings, history, start with Windows |
| `src/ui.rs` | egui window, tray icon, dialogs |
| `src/names.rs` | Friendly app names, protected processes |
| `src/icon.rs` | App icon drawn in code (and the .ico file built from it) |
| `src/log.rs` | Log file and crash handler |
| `build.rs` | Embeds the icon and version info in the exe |
| `packaging/ThermCheck.iss` | Inno Setup installer script |
| `packaging/install.ps1`, `uninstall.ps1` | Script-based install for the portable zip |
| `packaging/scan.ps1` | Microsoft Defender scan of the finished files |
| `build-release.ps1` | Checks, tests, builds, packages and scans |
| `tests/virtual-gpu/` | Virtual NVIDIA cards and the tests that use them |
| `.github/workflows/virtual-gpus.yml` | Runs those tests on GitHub Actions |
| `.github/workflows/build.yml` | The same build on GitHub Actions, plus draft releases from tags |

## License

[MIT](LICENSE). See also the [code signing policy](CODE_SIGNING_POLICY.md).
