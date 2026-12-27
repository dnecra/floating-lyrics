# Floating Lyrics

[![Latest Release](https://img.shields.io/github/v/release/dnecra/floating-lyrics?style=flat-square)](https://github.com/dnecra/floating-lyrics/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-1.80%2B-orange?style=flat-square&logo=rust)](https://www.rust-lang.org/)
[![SvelteKit](https://img.shields.io/badge/Frontend-SvelteKit%20%2B%20Svelte%205-ff3e00?style=flat-square&logo=svelte)](https://svelte.dev/)
[![Tauri](https://img.shields.io/badge/Desktop-Tauri%202-24C8DB?style=flat-square&logo=tauri)](desktop/)
[![Platform](https://img.shields.io/badge/Platform-Windows-0078D4?style=flat-square&logo=windows)](https://github.com/dnecra/floating-lyrics/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue?style=flat-square)](Cargo.toml)

Word-synced floating lyrics for Windows. This repository contains both:

- **Core Server (`crates/` + `client/`)** — A fast, self-contained Rust lyrics server that reads your active media session directly through Windows **System Media Transport Controls (SMTC)**, fetches **word-synced lyrics**, provides **romanization and translation** for CJK/Korean tracks, and serves an embedded **SvelteKit** lyrics UI over HTTP and WebSocket.
- **Desktop Overlay (`desktop/`)** — A minimal **Tauri 2** wrapper that renders the lyrics UI as a transparent, borderless, always-on-top, click-through overlay and automatically manages the server executable from GitHub Releases.

No Node.js runtime or C# helper process is required to run the released server executable — everything is compiled into a single `floating-lyrics-server.exe`.

---

## Features

- **Always-On-Top Desktop Overlay** — Borderless, transparent, click-through Tauri 2 overlay (`desktop/`) with `Ctrl+Alt+L` toggle, `Alt+Shift+F` temporary hold, hide-on-hover, monitor selection, and system tray controls.
- **In-Process Windows Media Detection** — Reads track metadata, artwork, and playback state directly via Windows SMTC (`lyrics-smtc`). No external helper processes or temp-file extraction.
- **Word-Synced Lyrics First** — Uses [lrc.red](https://lrc.red) as the primary provider with [LRCLIB](https://lrclib.net) as a fallback. Always prefers word-synced lyrics over line-synced lyrics, and never caches or serves untimed plain lyrics.
- **Candidate Switching** — Switch between alternative lyric matches on demand without waiting for stale background fetches to overwrite your choice.
- **Romanization & Smart Translation** — Built-in romanization for **Japanese**, **Chinese**, and **Korean** tracks, paired with language detection (`lingua`) so only non-English lines are sent for translation.
- **Single-Binary Web UI** — Embeds the SvelteKit lyrics frontend directly inside the executable and serves it at `/lyrics/`.
- **Real-Time WebSocket Sync** — Streams live song state, playback position, and lyric updates to any connected browser or overlay client on your machine or LAN.
- **Persistent Caching & Image Proxy** — Caches lyrics, translations, romanizations, and proxied album art on disk and in memory for snappy repeat playback.

---

## Quick Start

### Using the Prebuilt Server Executable

1. Download **`floating-lyrics-server.exe`** (or `.7z`) from the [latest GitHub Release](https://github.com/dnecra/floating-lyrics/releases/latest).
2. Run `floating-lyrics-server.exe`.
3. Play a song in any SMTC-compatible media player (Spotify, YouTube Music, Chrome, Edge, foobar2000, etc.).
4. Open **[http://localhost:1312/lyrics/](http://localhost:1312/lyrics/)** in your browser.

By default, the server listens on `0.0.0.0:1312` so you can also open the UI from other devices on your local network using `http://<your-pc-ip>:1312/lyrics/`.

> **Tip:** The server automatically embeds its matching web UI. Any leftover `lyric-client/` folder next to the executable will not shadow the embedded UI at `/lyrics/`.

---

## How It Works

```text
Media Player (Spotify, Browser, foobar2000, etc.)
   │
   ▼  Windows SMTC (in-process)
floating-lyrics-server (axum, port 1312)
   ├── lyrics-smtc         ──► Active track metadata, playback state & artwork
   ├── lyrics-core         ──► lrc.red / LRCLIB fetch, matching, caching & pipeline
   ├── lyrics-romanization ──► Language detection + ja / zh / ko romanization
   ├── lyrics-api          ──► REST routes & album art image proxy
   └── embedded client     ──► SvelteKit UI served at /lyrics/
   │
   ▼  HTTP + WebSocket (/ws)
Browser or Floating Lyrics Overlay Client
```

---

## API & Endpoints

| Method | Path | Description |
| --- | --- | --- |
| `GET` | `/lyrics/` | Embedded SvelteKit lyrics web UI (`/lyrics` redirects here) |
| `GET` | `/ws` | WebSocket stream for live song state and `lyrics_updated` events |
| `GET` | `/api/v1/song` | Current active media session metadata (`404` if none active) |
| `GET` | `/api/v1/health` | Server identity (`name`, `version`, `pid`) |
| `GET` | `/api/v1/lyrics` | Fetch cached or remote synced lyrics for a track |
| `GET` | `/api/v1/lyrics/candidate` | Re-fetch and cycle to an alternative lyrics candidate |
| `GET` / `POST` | `/api/v1/preferences/translation-exclusions` | Read or update excluded language codes for translation |
| `GET` | `/api/v1/image-proxy` | Cached proxy for remote album artwork |

CORS is enabled with a wildcard origin (`*`) for easy local and LAN integration.

---

## Configuration

All configuration is optional and controlled through environment variables:

| Variable | Default | Description |
| --- | --- | --- |
| `PORT` | `1312` | Port the HTTP/WebSocket server listens on |
| `HOST` | `0.0.0.0` | Network interface to bind to |
| `LYRICS_DIR` | `C:/tmp/lyrics` *(Windows)*<br>`<temp>/lyrics` *(other)* | Disk cache directory for lyrics, translations, and romanizations |
| `PUBLIC_DIR` | `<exe_dir>/lyric-client` *(or `client/build` in dev)* | Optional directory for serving legacy static assets |
| `TRANSLATION_INMEMORY_MAX_ENTRIES` | `300` | Max entries kept in the in-memory translation cache |
| `ROMANIZATION_INMEMORY_MAX_ENTRIES` | `300` | Max entries kept in the in-memory romanization cache |
| `LYRICS_INMEMORY_MAX_ENTRIES` | `300` | Max entries kept in the in-memory lyrics cache |
| `IMAGE_PROXY_BLOCK_PRIVATE` | unset (open) | Set to `1` to block private IP literals in `/api/v1/image-proxy` |

<details>
<summary><strong>Development, testing, and legacy compatibility variables</strong></summary>

- **Test/override URLs:** `LRC_RED_BASE_URL` (default `https://lrc.red`), `LRCLIB_BASE_URL` (default `https://lrclib.net`), `TRANSLATE_BASE_URL` (default `https://translate.googleapis.com/translate_a`).
- **Media source override:** `SMTC_SOURCE` (`replay:<file.ndjson>`, `mock`, or `stub`).
- **Accepted and ignored (legacy Node/C# variables):** `SMTC_HELPER_PATH`, `SMTC_MIN_ARTWORK_PX`, `ROMANIZATION_IDLE_UNLOAD_MS`, `ROMANIZATION_UNLOAD_IMMEDIATELY`, `ROMANIZATION_FORCE_GC_AFTER_UNLOAD`, `LYRICS_CACHE_HIT_TTL`, `MAX_RECENT_LYRICS_CACHE_HITS`.

</details>

---

## Project Structure

```text
.
├── Cargo.toml                     # Rust workspace manifest
├── crates/
│   ├── lyric-server/              # Binary: axum HTTP/WS server, config, song state, static assets
│   ├── lyrics-api/                # Shared axum lyrics routes and image proxy
│   ├── lyrics-core/               # LRC parsing, track matching, providers, caches, and pipeline
│   ├── lyrics-romanization/       # Language detection and ja/zh/ko romanization
│   └── lyrics-smtc/               # Media session source (Windows SMTC, replay, mock, stub)
├── client/                        # SvelteKit + Svelte 5 + TypeScript lyric UI (served at /lyrics/)
│   └── src/lib/lyrics-frontend/   # Shared lyric components, settings/theme helpers, and sync store
├── desktop/                       # Tauri 2 always-on-top desktop overlay wrapper (standalone Cargo package)
├── .github/workflows/release.yml  # Automated Windows release build, smoke test, and publishing
└── THIRD_PARTY_NOTICES.md         # Third-party dictionary and library attributions
```

---

## Development & Building from Source

### Prerequisites

- **Rust** `1.80+`
- **Node.js** (required during build: `crates/lyric-server/build.rs` compiles the SvelteKit frontend via `npm` and embeds it into the binary)
- **Windows** for live SMTC media detection (other platforms can use `SMTC_SOURCE=mock`, `stub`, or `replay:<file.ndjson>`)

### Common Commands

```powershell
# Build the entire workspace
cargo build --workspace

# Run all workspace unit tests
cargo test --workspace

# Run the server (compiles and embeds the Svelte client automatically)
cargo run -p lyric-server

# Build an optimized release binary
cargo build --release -p lyric-server
```

### Testing Romanization Features Individually

`lyrics-romanization` enables `ja`, `zh`, and `detect` by default (Korean romanization is built-in and always enabled). You can test individual feature sets without pulling in every heavy dependency:

```powershell
# Language detection (lingua)
cargo test -p lyrics-romanization --no-default-features --features detect

# Japanese & Chinese romanization
cargo test -p lyrics-romanization --no-default-features --features ja,zh
```

### Live Windows SMTC Smoke Test

```powershell
cargo test -p lyrics-smtc -- --ignored
```

---

## Desktop Overlay (`desktop/`)

The always-on-top, click-through **Tauri 2** desktop overlay lives in [`desktop/`](desktop/) as a **standalone Cargo package** (separate `Cargo.toml`, `Cargo.lock`, and `panic = "abort"` release profile so it doesn't conflict with the server workspace's `panic = "unwind"` SMTC supervisor).

- Supports transparent, borderless, always-on-top overlay with click-through (`Ctrl+Alt+L`), temporary interaction hold (`Alt+Shift+F`), hide-on-hover, monitor selection, and system tray controls.
- Automatically downloads, verifies, launches, and updates `floating-lyrics-server.exe` from this repository's GitHub Releases (or connects to a remote server in `serverless` mode).

```powershell
# Run or build from desktop/
cd desktop
cargo tauri dev
cargo tauri build
```

See [`desktop/README.md`](desktop/README.md) for full details on shortcuts, hot-reload dev workflow, serverless mode, and NSIS packaging.

---

## Lyrics & Compatibility Notes

- **Provider priority:** `lrc.red` is queried first (`/s/{isrc}.lrc`), with enhanced LRC split into `wordSyncedLyrics` and a line-level `syncedLyrics` fallback. LRCLIB is used when `lrc.red` has no match or only line-synced lyrics.
- **Caching behavior:** Cached songs are served directly without re-querying providers. Only candidate-switch requests re-fetch, and the chosen candidate replaces the cached entry.
- **Legacy parity:** API routes, JSON shapes, WebSocket events, cache formats, SHA-1 `videoId` hashing, and UTF-16 Jaro-Winkler track matching remain compatible with the earlier Node.js implementation.
- **Security & reliability fixes:** Path traversal via `videoId` is rejected, in-flight waiter failures return consistent `404` responses, and romanization/translation cache entries record source hashes.

---

## Releases

Releases are triggered by pushing a version tag (`v*`, e.g. `git tag v2.2.0 && git push origin v2.2.0`) or manually via **Actions → Release → Run workflow** ([`.github/workflows/release.yml`](.github/workflows/release.yml)).

The workflow runs two parallel Windows builds and publishes everything into a single GitHub Release:

1. **Server (`build-server`)** — Builds `floating-lyrics-server.exe` with the SvelteKit client embedded, packages `.exe` and `.7z`, and smoke-tests `/lyrics/`.
2. **Desktop (`build-desktop`)** — Builds the Tauri 2 NSIS installer (`desktop/`) stamped with the release version.
3. **Release (`release`)** — Publishes all assets together so the desktop updater continues to find `floating-lyrics-server.exe` under `/releases/latest`.

---

## Third-Party Notices & License

This project is licensed under the **MIT License**. See [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) for dictionary and library attributions (including IPADIC, CC-CEDICT, `lingua`, `es-hangul`, `kuroshiro`, `pinyin-pro`, and `tinyld`).
