# Floating Lyrics

[![Latest Release](https://img.shields.io/github/v/release/dnecra/floating-lyrics?style=flat-square)](https://github.com/dnecra/floating-lyrics/releases/latest)
[![Platforms](https://img.shields.io/badge/Platforms-Windows%20%7C%20macOS%20%7C%20Linux-2ea44f?style=flat-square)](https://github.com/dnecra/floating-lyrics/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/dnecra/floating-lyrics/ci.yml?label=CI&style=flat-square)](https://github.com/dnecra/floating-lyrics/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue?style=flat-square)](Cargo.toml)

A lightweight, transparent, always-on-top **word-synced floating lyrics overlay** for **Windows, macOS, and Linux**.

Play music in **Spotify, YouTube Music, Apple Music, your browser, VLC, or almost any media player** — Floating Lyrics automatically detects your song, fetches word-by-word synced lyrics, and floats them cleanly over your desktop without getting in your way.

---

## Download & Install

Grab the installer for your OS from the **[Latest Release](https://github.com/dnecra/floating-lyrics/releases/latest)**.  
You don't need to download the server separately — the desktop app automatically downloads, starts, and updates the matching lyrics server in the background.

### Windows
1. Download the **`Floating Lyrics_*_x64-setup.exe`** installer.
2. Run it and launch **Floating Lyrics** — it appears in your system tray and works with any Windows media player (Spotify, YouTube Music, Chrome, Edge, Apple Music, foobar2000, VLC, etc.).

### macOS (Apple Silicon & Intel)
1. Download the **`.dmg`** installer and drag **Floating Lyrics** into **Applications**.
2. Open it from Applications — it runs quietly in your menu bar (no Dock clutter).
   - *First launch note:* Since the app is not notarized by Apple, macOS may warn about an unidentified developer. Go to **System Settings → Privacy & Security → Open Anyway** (or run `xattr -cr "/Applications/Floating Lyrics.app"`).
3. **Supported players:** Works out of the box with **Spotify**, **Apple Music**, and **Swinsian**.  
   - Want lyrics for **browsers** (YouTube Music in Chrome/Safari/Arc/Firefox), **Tidal**, **Cider**, or **every macOS player**? Install [`media-control`](https://github.com/ungive/media-control) once via Homebrew (`brew install media-control`) — Floating Lyrics will automatically use it.

### Linux
1. Download the **`.AppImage`** (universal) or **`.deb`** (Ubuntu/Debian) package.
2. Launch **Floating Lyrics** — it works automatically with any MPRIS-compatible player (**Spotify, Firefox, Chrome/Chromium, Brave, VLC, mpv, Rhythmbox, Cider, Tidal, Elisa**, etc.).
   - *Wayland note:* Click-through, global shortcuts, and hide-on-hover work best on **X11 / XWayland**. On pure Wayland, you can still control everything from the system tray (**Lyric Control**).

---

## Features

- **Word-Synced Lyrics** — Highlights lyrics word by word as the song plays (using [lrc.red](https://lrc.red) with [LRCLIB](https://lrclib.net) fallback).
- **Stays Out of Your Way** — Transparent, borderless, click-through overlay that automatically fades out when your mouse hovers over the lyrics and hides behind fullscreen games/videos.
- **Romanization & Smart Translation** — Built-in romanization for **Japanese**, **Chinese**, and **Korean** songs, plus automatic translation for non-English lines.
- **One-Click Lyric Switching** — Got the wrong version of a song? Click **Change lyrics** in the tray to cycle to another match instantly.
- **Auto-Updating Server** — The desktop app automatically fetches and applies server updates for your OS in the background.
- **View on Any Device** — Open the address shown in the tray (`http://<your-ip>:1312/lyrics/`) from your phone, tablet, or second screen on the same Wi-Fi.

---

## Controls & Shortcuts

Everything is accessible from the **system tray / menu bar icon**:

| Action | How |
|---|---|
| **Toggle click-through** | `Ctrl + Alt + L` or tray → **Click-through** |
| **Quickly interact with lyrics** | Hold `Alt + Shift + F` *(Windows, macOS, Linux X11)* or toggle tray → **Lyric Control** |
| **Switch lyric match** | Tray → **Change lyrics** |
| **Move to another screen** | Tray → **Monitor 1 / 2 / ...** |
| **Visuals & playback** | Tray → **Fancy Animations**, **Blur Effect**, **Pause Lyrics**, **Disable hide on hover**, **Always On Top** |
| **Open in browser / phone** | Click the IP address at the top of the tray menu |

---

## Browser-Only Mode (No Desktop Overlay)

Prefer to view lyrics in a browser tab or on a second device without installing the desktop overlay?

1. Download the standalone server binary for your OS from the **[Latest Release](https://github.com/dnecra/floating-lyrics/releases/latest)**:
   - Windows: `floating-lyrics-server.exe`
   - macOS: `floating-lyrics-server-macos-arm64` (Apple Silicon) or `floating-lyrics-server-macos-x64` (Intel)
   - Linux: `floating-lyrics-server-linux-x64`
2. Run it (`chmod +x` first on macOS/Linux).
3. Open **[http://localhost:1312/lyrics/](http://localhost:1312/lyrics/)** in any browser.

---

## For Developers

<details>
<summary><strong>Architecture, building from source, configuration, and API reference</strong></summary>

### Architecture

```text
Media Player (Spotify, Browser, Apple Music, VLC, etc.)
   │
   ▼  Windows SMTC  │  Linux MPRIS (D-Bus)  │  macOS Now Playing (media-control / JXA)
floating-lyrics-server (Rust + axum, port 1312)
   ├── lyrics-smtc         ──► Cross-platform media session detection & artwork
   ├── lyrics-core         ──► lrc.red / LRCLIB fetch, matching, caching & pipeline
   ├── lyrics-romanization ──► Language detection + ja / zh / ko romanization
   ├── lyrics-api          ──► REST routes & album art image proxy
   └── embedded client     ──► SvelteKit UI served at /lyrics/
   │
   ▼  HTTP + WebSocket (/ws)
Floating Lyrics Desktop (Tauri 2 overlay) or any Web Browser
```

### Repository Layout

- `crates/lyric-server` — Single-binary Rust HTTP/WebSocket server (embeds `client/` at build time)
- `crates/lyrics-smtc` — Cross-platform media sources (`windows.rs`, `linux.rs`, `macos.rs`, plus `replay`/`mock`/`stub`)
- `crates/lyrics-core` — LRC parsing, track matching, providers, caches, and pipeline
- `crates/lyrics-romanization` — Language detection (`lingua`) and Japanese/Chinese/Korean romanization
- `crates/lyrics-api` — Shared axum routes and image proxy
- `client/` — SvelteKit + Svelte 5 + TypeScript lyrics frontend
- `desktop/` — Standalone Tauri 2 desktop overlay wrapper (see [`desktop/README.md`](desktop/README.md))

### Building from Source

Prerequisites: **Rust 1.85+**, **Node.js 22+**, and on Linux `libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev`.

```bash
# Run the server (compiles and embeds the Svelte client automatically)
cargo run -p lyric-server

# Run server workspace tests
cargo test --workspace

# Run desktop wrapper in dev mode or build installer
cd desktop
cargo tauri dev
cargo tauri build
```

### Server Environment Variables

| Variable | Default | Description |
|---|---|---|
| `PORT` | `1312` | HTTP/WebSocket server port |
| `HOST` | `0.0.0.0` | Network interface to bind to |
| `LYRICS_DIR` | `C:/tmp/lyrics` *(Windows)* / `<temp>/lyrics` *(Unix)* | Disk cache directory |
| `SMTC_SOURCE` | *(platform default)* | Override with `replay:<file.ndjson>`, `mock`, or `stub` |
| `IMAGE_PROXY_BLOCK_PRIVATE` | unset | Set to `1` to block private IPs in `/api/v1/image-proxy` |

### HTTP / WebSocket Endpoints

| Method | Path | Description |
|---|---|---|
| `GET` | `/lyrics/` | Embedded SvelteKit lyrics UI |
| `GET` | `/ws` | WebSocket stream for live song & lyric updates |
| `GET` | `/api/v1/song` | Current active media session metadata |
| `GET` | `/api/v1/health` | Server identity (`name`, `version`, `pid`) |
| `GET` | `/api/v1/lyrics` | Fetch cached or remote synced lyrics |
| `GET` | `/api/v1/lyrics/candidate` | Cycle to an alternative lyric match |
| `GET` / `POST` | `/api/v1/preferences/translation-exclusions` | Read or update excluded translation languages |
| `GET` | `/api/v1/image-proxy` | Cached album artwork proxy |

### Releases

Pushing a version tag (`v*`, e.g. `git tag v2.2.0 && git push origin v2.2.0`) or running **Actions → Release** triggers [`.github/workflows/release.yml`](.github/workflows/release.yml), which builds and publishes all platform server binaries and desktop installers together in a single GitHub Release so every OS's auto-updater finds its matching server binary automatically.

</details>

---

## License & Credits

Licensed under the **MIT License**. See [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) for dictionary and library attributions.
