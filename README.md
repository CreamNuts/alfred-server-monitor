# Alfred Server Monitor (`srvmon`)

[![CI](https://github.com/CreamNuts/alfred-server-monitor/actions/workflows/ci.yml/badge.svg)](https://github.com/CreamNuts/alfred-server-monitor/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/CreamNuts/alfred-server-monitor)](https://github.com/CreamNuts/alfred-server-monitor/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

English | [한국어](README.ko.md)

Fast Rust on-demand daemon + **Alfred 6 Native UI (`Alfred UI Toolkit`)** for monitoring multi-server **GPUs**, **System resources (CPU / RAM / Disk / Load / Uptime)**, and launching **SSH** sessions — all inside one unified Alfred window.

![GPU Monitor Tab](docs/screenshots/gpu-tab.png)

## Screenshots

| System Monitor (`sys` / `⌘2`) | SSH Launcher (`ssh` / `⌘3`) |
| :---: | :---: |
| ![System Monitor Tab](docs/screenshots/sys-tab.png) | ![SSH Launcher Tab](docs/screenshots/ssh-tab.png) |

## Usage

Open any tab directly in Alfred (no extra Enter needed) or switch in place with `⌘1` / `⌘2` / `⌘3`:

- **GPU Monitor** (`⌘1`) via the `gpu` keyword — 8-column binary-half GPU VRAM rack (`Optimal` packing by default, or user-ordered `Priority` mode), per-GPU VRAM bars, active users & processes, plus automatic 2-column `[CPU][RAM]` cards for CPU-only Linux nodes.
- **System Monitor** (`⌘2`) via the `sys` keyword — uniform 2-per-row 4-tile cards showing `[CPU]` · `[RAM]` · `[DSK]` · `[GPU / SWP / UP]` with live `/proc/stat` delta CPU%, Load 1/5/15m, Swap, Disk `/`, and Uptime.
- **SSH Launcher** (`⌘3`) via the `ssh` keyword — reads `~/.ssh/config` + `Include` cleanly in `<10ms` (ignoring `known_hosts` noise), displays live GPU / CPU / RAM / Disk badges whenever the daemon is warm (never auto-spawns the daemon on cold open), and supports inline host editing (`Manage ⌘E` → `Edit ⌘I`) with atomic `0600` writes and `ssh -G` rollback validation.

All three keywords (`gpu`, `sys`, `ssh`) and optional global hotkeys can be customized in Alfred Preferences → Workflows → **Alfred Server Monitor** → **Configure Workflow…**.

## Key Features

- **Single-window 3-tab native UI (`⌘1` GPU · `⌘2` System · `⌘3` SSH)**: Instant in-place switching with zero flicker and dynamic `window.resize` per server row count & detail length.
- **Single read-only SSH round-trip**: Collects Linux `/proc/stat`, `/proc/meminfo`, `/proc/loadavg`, `df -P -k /`, `/proc/uptime`, and optional `nvidia-smi`/`ps` in one command — supports both NVIDIA GPU nodes and CPU-only Linux servers.
- **On-demand auto-spawn + idle auto-exit daemon**: No `launchd` startup agent. Starts only when querying `gpu` / `sys`, keeps OpenSSH `ControlMaster` sockets warm for sub-second polling, and tears down cleanly after 60 minutes idle.
- **Keyboard-first 2D navigation**:
  - Starts in the search box (`←`/`→` edit query; `↩` opens SSH to first match when filtered)
  - `↓` moves focus to server cards; `↑`/`↓`/`←`/`→` selects individual cards; `↑` from the top row (or `⌘F`) returns to search
  - `↩` or double-click opens SSH in iTerm2 / Terminal (`⌘↩` new window, `⌘C` copy `ssh <host>`)
  - `⌘R` refresh · `⌘E` Servers / Manage · `⌘N` Add SSH Host · `Esc` close
- **Security by default**:
  - `0700` runtime dir (`~/.cache/srvmon`) and `0600` Unix socket + `getpeereid` same-UID verification
  - `BatchMode=yes`, `StrictHostKeyChecking=yes`, `--` option separator, fixed read-only remote commands
  - Zero plaintext credentials stored (delegates to `ssh-agent` / macOS Keychain); memory-only telemetry cache

## Requirements

- **macOS** (Apple Silicon or Intel — universal binary)
- **Alfred 6** with **Powerpack** (uses Alfred 6 Native UI Toolkit)
- Remote Linux servers accessible via OpenSSH (`~/.ssh/config`, key-based auth / `ssh-agent`)
- Optional: `nvidia-smi` on GPU nodes (CPU-only Linux nodes work without it)

## Installation

### Option 1: Download Prebuilt `.alfredworkflow` (Recommended)

1. Download **`Alfred-Server-Monitor.alfredworkflow`** from the [Releases](https://github.com/CreamNuts/alfred-server-monitor/releases) page.
2. Double-click the downloaded file to import it into **Alfred 6**.
3. **macOS Gatekeeper note** (until binaries are Apple Developer ID notarized): if macOS blocks the unsigned binary on first run, clear quarantine on the workflow folder once:
   ```bash
   xattr -dr com.apple.quarantine "$HOME/Library/Application Support/Alfred/Alfred.alfredpreferences/workflows"/*alfred-server-monitor*
   ```
   Alternatively, build from source below to run a locally compiled binary with zero Gatekeeper prompt.

### Option 2: Build & Install from Source

Requires Rust (`rustup` / `cargo`):

```bash
git clone https://github.com/CreamNuts/alfred-server-monitor.git
cd alfred-server-monitor
./scripts/install.sh
```

This builds the release binary, installs the `srvmon` CLI to `~/.local/bin/srvmon`, and installs the workflow into Alfred 6.

To package a distributable `.alfredworkflow` file locally:

```bash
./scripts/package.sh            # native architecture
./scripts/package.sh --universal # arm64 + x86_64 (requires both rustup targets)
```

## CLI Usage

`srvmon` also works standalone in your terminal (no Alfred required):

```bash
srvmon ls          # Print GPU + CPU/RAM/Disk summary for selected servers
srvmon ls -r       # Force immediate refresh
srvmon hosts       # List discovered ~/.ssh/config hosts and selection state
srvmon status      # Show daemon status (PID, uptime, warm host count)
srvmon stop        # Shut down daemon and close all ControlMaster sockets
srvmon audit       # Audit ~/.ssh and runtime socket permissions
```

## Configuration Paths

- App config (`0600`): `~/.config/alfred-server-monitor/config.json`
- Runtime socket & OpenSSH `ControlMaster` dir (`0700`): `~/.cache/srvmon/`
- Hosts added via `⌘N` (`0600`): `~/.ssh/config.d/srvmon.conf` (auto-included from `~/.ssh/config`)

## License

[MIT](LICENSE)
