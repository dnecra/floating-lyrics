# Floating Lyrics Desktop

A minimal Tauri 2 desktop overlay wrapper for the Floating Lyrics server: an
immersive, windowless overlay that stays always-on-top, can be made
click-through, and manages the core server executable from GitHub Releases.

## Features

- Immersive, borderless, transparent, always-on-top overlay fitted to the
  monitor's usable work area (automatically respects taskbars, docks, and
  panels on any edge, or uses the full monitor when none are present).
- Click-through toggle (tray or `Ctrl+Alt+L`), temporary hold (`Alt+Shift+F`),
  and latched **Lyric Control** mode.
- Hide-on-hover over the rendered lyric region and song-info card.
- Monitor selection, always-on-top, and hover-hide toggles persisted atomically.
- Tray actions for **Change lyrics**, **Fancy Animations**, **Blur Effect**,
  **Pause Lyrics**, **Show Debug**, **Restart server**, and **Restart App**.
- Managed server download, instant launch, ETag-cached background update,
  and crash watchdog from `dnecra/floating-lyrics` releases
  ([`src/server.rs`](src/server.rs)).

## Server release contract

Configured at the top of [`src/server.rs`](src/server.rs):

- `RELEASE_OWNER` / `RELEASE_REPO`: `dnecra/floating-lyrics`.
- The latest release carries self-contained server binaries with the Svelte client embedded:
  - Windows: `floating-lyrics-server.exe`
  - macOS: `floating-lyrics-server-macos-arm64` / `floating-lyrics-server-macos-x64`
  - Linux: `floating-lyrics-server-linux-x64` / `floating-lyrics-server-linux-arm64`
- Downloads are verified: size, the asset's `sha256` digest when GitHub provides
  one, and a native executable header (PE on Windows, Mach-O on macOS, ELF on
  Linux), plus `chmod +x` on Unix. A failed download never replaces the
  installed server.
- The server binary lives in `<app data>/server-bin/`; install state (including cached
  release ETag) is in `<app data>/server-update.json`; the server's output is in
  `<app data>/logs/server.log` (rotated at 1 MB).
- `GITHUB_TOKEN` is used when set (private repo / rate limit).

The server is started on all interfaces (`HOST=0.0.0.0`, the server's own
default) so the LAN address shown in the tray is reachable from other devices;
the wrapper itself talks to it over loopback. Windows Firewall may ask to allow
it on first run.

## How startup and updates work

1. Another instance already running? The second launch exits (single instance).
2. Something already answers on `127.0.0.1:1312/lyrics/`? It is reused.
3. First run: the exe is downloaded and verified, then started.
4. Subsequent runs: any already-staged update is applied and the installed exe
   starts immediately without blocking on GitHub. A single async background
   check (using `If-None-Match` ETag caching) stages any newer release,
   restarts the server once, and reloads the overlay UI.
5. The server is placed in a Windows job object, so it is killed with the app
   even if the app crashes or is ended in Task Manager.
6. A watchdog restarts the server if it dies (backoff, gives up after 5 quick
   failures and shows the error). Startup fails fast if the process exits.

## Serverless mode

Build or run with the `serverless` feature to skip downloading and starting the
server entirely:

```bat
cargo run --features serverless
build.cmd dev serverless
build.cmd build serverless
```

`tauri.serverless.conf.json` renames the bundle to **Floating Lyrics
Serverless**, so its NSIS installer is produced next to (and never overwrites)
the main one. Both variants keep the same app identifier and settings.

It probes these endpoints in order and loads the first one answering HTTP 200
(configured in [`src/server.rs`](src/server.rs)):

- `http://localhost:1312/lyrics/`
- `http://192.168.1.101:1312/lyrics/`
- `http://192.168.99.42:1312/lyrics/`

Everything else - overlay window, click-through and the hold shortcut, monitor
selection, tray, status page - is shared with the main runtime. The tray shows
`Serverless: <url>` and the server entry becomes **Reconnect**; if nothing
answers, the status page lists the endpoints that were tried.

## Settings and upgrading from v1

- The main window uses v1's WebView profile
  (`%APPDATA%\com.necra.floatinglyrics.standalone\main-webview`), so the page's
  localStorage is stored at the same path as in Floating Lyrics v1.
- On the first v2.0.0 run the `Local Storage` folder is cleared once (marker:
  `<app data>/v2-settings-reset.done`), because the v1 settings schema is
  incompatible. Later runs leave it alone; if v1 is still running and holds the
  profile, the reset is retried on the next launch.
- The wrapper's own settings (selected monitor) live in
  `<app data>/overlay-settings.json`.

## Tray / shortcuts

- **Click-through** (also `Ctrl+Alt+L` globally): off means the overlay captures
  the mouse on the whole monitor, so the shortcut is the quick way back.
- **Hold `Alt+Shift+F`**: temporarily disables click-through and hover hiding
  while held (the overlay stays always-on-top) and forces the lyric controls
  open, then restores the previous state. The combo is polled, not registered
  as a global shortcut, so the page sees the keys too.
- **Change lyrics**: asks the lyrics server for the next lyrics candidate
  (`GET /api/v1/lyrics/candidate`); the server pushes the new lyrics to the
  overlay, wrapping around after the last candidate. The server console logs
  which candidate is shown and how many there are.
- **Always On Top** (check item, on by default): toggles whether the overlay
  stays above other windows.
- **Disable hide on hover** (check item): turns off hiding the overlay while
  the cursor is over the lyric column.
- **Monitor N**: moves the overlay to that monitor's work area.
- **Fancy Animations** / **Blur Effect** / **Pause Lyrics** (check items):
  toggle the page's `toggleFancy()`, `toggleBlur()` and `toggleLyrics()` and
  follow the state the page reports back.
- **IP:port**: the machine's LAN address, opening the server in your normal
  browser when clicked.
- **Restart server**: stops the server, applies a staged update, starts it again.
- **Restart App**: restarts the whole Tauri app, not just the server.
- **Quit**: exits the app.
- Tooltip mirrors the current status (downloading, restarting, errors).

The window choices (monitor, always-on-top, hover hiding) are saved in
`<app data>/overlay-settings.json`.

The overlay re-covers its monitor every few seconds after resolution, DPI or
monitor changes.

While click-through is on, the overlay also hides (fades out) while the cursor
is over the lyric column and comes back half a second after it leaves. The page
reports the column's rectangle through the `update_layout_container_bounds`
command ([`scripts/layout-hover-bounds.js`](scripts/layout-hover-bounds.js)),
which needs the lyrics origin in the capability's `remote` URLs
([`capabilities/default.json`](capabilities/default.json)).

## Run

```bat
cargo tauri dev
```

or build with `cargo tauri build`. Server logic has unit tests that need no
Tauri/GUI: `cargo test` (Linux tests also spawn fake server processes).

### Hot reload while developing the overlay UI

Debug builds load the Svelte dev server instead of the server's built client
when one is listening (release builds always use the built client). With the
lyrics server running on 1312:

```bat
rem terminal 1, from repo root: the lyrics server (API + WebSocket)
cargo run -p lyric-server

rem terminal 2, from client\: the Svelte dev server
npm run dev

rem terminal 3, from desktop\: the wrapper, which loads the dev server
cargo tauri dev
```

The Vite config proxies `/api` and `/ws` to `localhost:1312`, so the overlay
works exactly as usual while the UI hot-reloads. `FLOATING_LYRICS_DEV_URL`
overrides the dev address (e.g. another port); set it to an empty value to
always use the built client. Click-through is still on by default: toggle it
with `Ctrl+Alt+L` while working on the UI.

## Packaging

`cargo tauri build` produces the NSIS installer under
`target/release/bundle/nsis`. The installer hooks in
[`windows/hooks.nsi`](windows/hooks.nsi) ask about autostart on install and
remove the autostart entry on uninstall. The app version starts at 2.0.0.

`build.cmd build serverless` (or
`cargo tauri build --features serverless --config tauri.serverless.conf.json`)
produces a second installer named **Floating Lyrics Serverless**, so the two
runtime flavors can be built and kept side by side.
