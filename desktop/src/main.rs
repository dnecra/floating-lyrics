//! Minimal floating lyrics overlay.
//!
//! - An immersive, borderless, transparent, always-on-top overlay covering the
//!   selected monitor's work area.
//! - Click-through toggle (tray or `Ctrl+Alt+L`), temporary hold (`Alt+Shift+F`),
//!   and latched Lyric Control mode.
//! - Hide-on-hover over the rendered lyric region and song-info card.
//! - Managed server lifecycle (download, instant launch, ETag-cached background
//!   update, watchdog, Windows Job Object) in [`server`], plus a `serverless`
//!   build feature for connecting to a remote server.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod candidate;
mod hover;
mod server;
mod settings;
mod topmost;
mod tray;
mod updater;
mod window;

use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Manager, Url, WebviewWindow, webview::PageLoadEvent};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

const MAIN_WINDOW: &str = "main";

/// Runs before every page load in the overlay webview so the document is
/// transparent from the very first painted frame.
const TRANSPARENT_BG_SCRIPT: &str = include_str!("../scripts/transparent-bg.js");

/// Runs before every page load in the overlay webview to inject Tauri's
/// authoritative "Disable Tips Intro" setting without waiting for the server.
const DISABLE_INTRO_SCRIPT: &str = include_str!("../scripts/disable-intro.js");

/// Dev-only: Vite dev server URL loaded in debug builds when listening.
const DEFAULT_DEV_URL: &str = "http://localhost:5173/lyrics/";

/// v1's identifier and WebView profile folder: reused so localStorage lives at
/// the same path as in Floating Lyrics v1.
#[cfg(target_os = "windows")]
const V1_IDENTIFIER: &str = "com.necra.floatinglyrics.standalone";
#[cfg(target_os = "windows")]
const V1_WEBVIEW_FOLDER: &str = "main-webview";
/// Written after the one-time v1 -> v2 settings reset.
#[cfg(any(target_os = "windows", test))]
const SETTINGS_RESET_MARKER: &str = "v2-settings-reset.done";

/// Consolidated runtime state for the overlay window.
struct OverlayState {
    click_through: AtomicBool,
    always_on_top: AtomicBool,
    disable_tips_intro: AtomicBool,
    lyric_control_latched: AtomicBool,
    hold_combo_down: AtomicBool,
    selected_monitor_index: AtomicUsize,
    nav_generation: AtomicU64,
    revealed_generation: AtomicU64,
    serverless_target: Mutex<Option<String>>,
}

static STATE: OverlayState = OverlayState {
    click_through: AtomicBool::new(true),
    always_on_top: AtomicBool::new(true),
    disable_tips_intro: AtomicBool::new(false),
    lyric_control_latched: AtomicBool::new(false),
    hold_combo_down: AtomicBool::new(false),
    selected_monitor_index: AtomicUsize::new(0),
    nav_generation: AtomicU64::new(0),
    revealed_generation: AtomicU64::new(0),
    serverless_target: Mutex::new(None),
};

pub(crate) fn serverless_mode() -> bool {
    cfg!(feature = "serverless")
}

pub(crate) fn click_through_enabled() -> bool {
    STATE.click_through.load(Ordering::SeqCst)
}

pub(crate) fn always_on_top_enabled() -> bool {
    STATE.always_on_top.load(Ordering::SeqCst)
}

pub(crate) fn disable_tips_intro_enabled() -> bool {
    STATE.disable_tips_intro.load(Ordering::SeqCst)
}

pub(crate) fn lyric_control_latched() -> bool {
    STATE.lyric_control_latched.load(Ordering::SeqCst)
}

pub(crate) fn selected_monitor_index() -> usize {
    STATE.selected_monitor_index.load(Ordering::SeqCst)
}

pub(crate) fn serverless_target() -> Option<String> {
    STATE
        .serverless_target
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
}

fn interaction_override_active() -> bool {
    STATE.hold_combo_down.load(Ordering::SeqCst)
        || STATE.lyric_control_latched.load(Ordering::SeqCst)
}

fn toggle_shortcut() -> Shortcut {
    Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyL)
}

/// Hold `Alt+Shift+F` to temporarily give the mouse back without consuming the
/// keys from the page.
#[cfg(target_os = "windows")]
fn start_hold_guard(app: AppHandle) {
    std::thread::spawn(move || {
        let mut held = false;
        loop {
            std::thread::sleep(Duration::from_millis(16));
            let down = hold_combo_down();
            if down != held {
                held = down;
                STATE.hold_combo_down.store(held, Ordering::SeqCst);
                set_hold_override(&app, interaction_override_active());
            }
        }
    });
}

#[cfg(not(target_os = "windows"))]
fn start_hold_guard(_app: AppHandle) {}

#[cfg(target_os = "windows")]
fn hold_combo_down() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_F, VK_MENU, VK_SHIFT,
    };
    let down = |key: u16| unsafe { GetAsyncKeyState(key as i32) } < 0;
    down(VK_MENU) && down(VK_SHIFT) && down(VK_F)
}

/// `Alt+Shift+F` held, or tray Lyric Control latched: disable (or restore)
/// click-through, suspend hover hiding, and notify the page.
fn set_hold_override(app: &AppHandle, held: bool) {
    hover::set_interaction_override(held);
    let click_through = !held && click_through_enabled();
    apply_click_through(app, click_through);
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let latched = lyric_control_latched();
        let _ = window.eval(format!(
            "window.__floatingLyricsHold && window.__floatingLyricsHold({held}, {latched});"
        ));
    }
}

pub(crate) fn set_lyric_control_latched(app: &AppHandle, enabled: bool) {
    STATE.lyric_control_latched.store(enabled, Ordering::SeqCst);
    if let Some(handles) = app.try_state::<tray::TrayHandles>() {
        let _ = handles.lyric_control.set_checked(enabled);
    }
    set_hold_override(app, interaction_override_active());
}

fn main() {
    let app = tauri::Builder::default()
        // Must be registered first: a second launch exits immediately.
        .plugin(tauri_plugin_single_instance::init(|_app, _args, _cwd| {}))
        .plugin(tauri_plugin_opener::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    if *shortcut == toggle_shortcut() && event.state() == ShortcutState::Pressed {
                        toggle_click_through(app);
                    }
                })
                .build(),
        )
        .on_page_load(|webview, payload| {
            if webview.label() != MAIN_WINDOW
                || !matches!(payload.event(), PageLoadEvent::Finished)
            {
                return;
            }
            if is_server_url(payload.url()) {
                let window = webview.window();
                let current_gen = STATE.nav_generation.load(Ordering::SeqCst);
                STATE
                    .revealed_generation
                    .store(current_gen, Ordering::SeqCst);
                show_overlay(&window);
                // Report the hover zones (lyric lines + song info), for hide-on-hover.
                let _ = webview.eval(hover::LAYOUT_SCRIPT);
                // Re-assert latched/key-held override after load.
                set_hold_override(window.app_handle(), interaction_override_active());
                // Re-assert Tauri-owned disable tips intro preference after load.
                inject_disable_tips_intro(window.app_handle(), disable_tips_intro_enabled());
                // Sync tray checkmarks to the page's actual state.
                tray::sync_page_toggles(window.app_handle());
            } else {
                hover::reset_layout();
                push_download_loader(webview.app_handle(), &server::status());
            }
        })
        .setup(|app| {
            reset_v1_settings_once(app.handle());

            let saved = settings::load(app.handle());
            STATE
                .selected_monitor_index
                .store(saved.monitor_index, Ordering::SeqCst);
            STATE
                .always_on_top
                .store(saved.always_on_top, Ordering::SeqCst);
            STATE
                .disable_tips_intro
                .store(saved.disable_tips_intro, Ordering::SeqCst);
            hover::set_disabled(saved.disable_hover_hide);

            // Seed versions before building the tray so the initial label is accurate immediately.
            updater::init_current_version(app.package_info().version.to_string());
            if !serverless_mode()
                && let Ok(data_dir) = app.path().app_data_dir()
            {
                server::init_installed_version(&data_dir);
            }

            let window = ensure_main_window(app.handle())?;
            window::apply_visual_tweaks(&window);
            window::set_click_through(&window, true);
            fit_to_monitor(&window);
            window::prepare(&window);
            topmost::apply(&window, always_on_top_enabled());

            // Single merged background guard for topmost z-order & monitor geometry.
            topmost::start_overlay_guard(
                window.clone(),
                always_on_top_enabled,
                |win| {
                    if !is_fitted(win) {
                        fit_to_monitor(win);
                    }
                },
            );

            // Re-assert topmost and refresh cached hover geometry on passive OS events.
            let event_window = window.clone();
            window.on_window_event(move |event| match event {
                tauri::WindowEvent::Focused(_) => {
                    topmost::apply(&event_window, always_on_top_enabled());
                }
                tauri::WindowEvent::Moved(_)
                | tauri::WindowEvent::Resized(_)
                | tauri::WindowEvent::ScaleFactorChanged { .. } => {
                    hover::refresh_window_geometry(&event_window);
                    topmost::apply(&event_window, always_on_top_enabled());
                }
                _ => {}
            });

            let _ = app.global_shortcut().register(toggle_shortcut());
            start_hold_guard(app.handle().clone());
            tray::build(app)?;
            hover::start(window);

            // Push server status changes directly into the tray and native download loader.
            let status_handle = app.handle().clone();
            server::set_status_hook(move |status| {
                tray::update_version_status(&status_handle);
                push_download_loader(&status_handle, status);
            });

            // Push client update status changes directly into the tray.
            let client_status_handle = app.handle().clone();
            updater::set_status_hook(move |_status| {
                tray::update_version_status(&client_status_handle);
            });

            // Reload the page whenever a background update restarts the server.
            let reload_handle = app.handle().clone();
            server::set_restart_hook(move || go_live(&reload_handle));

            // Offload server boot / download / probing from the UI thread.
            let handle = app.handle().clone();
            std::thread::spawn(move || boot(&handle));

            // Check GitHub Releases for a newer desktop client in the background.
            updater::spawn_background_check(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            hover::update_layout_container_bounds,
            tray::set_lyrics_window_hidden,
            tray::close_lyric_control,
            tray::set_disable_hover_hide,
            tray::set_disable_tips_intro,
            tray::quit_app
        ])
        .build(tauri::generate_context!())
        .expect("error while building the application");

    app.run(|_app_handle, event| {
        if let tauri::RunEvent::Exit = event {
            server::shutdown();
        }
    });
}

// ---------------------------------------------------------------------------
// Server lifecycle
// ---------------------------------------------------------------------------

fn boot(app: &AppHandle) {
    if serverless_mode() {
        boot_serverless(app);
        return;
    }

    let data_dir = match app.path().app_data_dir() {
        Ok(dir) => dir,
        Err(error) => {
            tray::set_tooltip(app, &format!("Lyrics server unavailable: {error}"));
            return;
        }
    };
    let report = |message: &str, _visible: bool| tray::set_tooltip(app, message);
    match server::launch(&data_dir, &report) {
        Ok(()) => {
            go_live(app);
            start_supervisor(app, data_dir);
        }
        Err(error) => {
            eprintln!("failed to start the lyrics server: {error}");
            tray::set_tooltip(app, &unavailable_message(&error));
        }
    }
}

fn boot_serverless(app: &AppHandle) {
    let target = server::find_serverless_url();
    if let Ok(mut slot) = STATE.serverless_target.lock() {
        *slot = target.clone();
    }
    tray::update_version_status(app);

    match target {
        Some(url) => go_live_at(app, url.parse().expect("valid serverless url")),
        None => {
            let tried = server::SERVERLESS_ENDPOINTS
                .iter()
                .map(|(host, port, path)| format!("http://{host}:{port}{path}"))
                .collect::<Vec<_>>()
                .join("\n");
            tray::set_tooltip(
                app,
                &format!(
                    "No lyrics server found. Tried:\n{tried}\nUse the tray icon -> Reconnect to try again."
                ),
            );
        }
    }
}

pub(crate) fn restart_server(app: &AppHandle) {
    if serverless_mode() {
        boot_serverless(app);
        return;
    }

    let Ok(data_dir) = app.path().app_data_dir() else {
        return;
    };
    tray::set_tooltip(app, "Restarting the lyrics server…");
    let report = |message: &str, _visible: bool| tray::set_tooltip(app, message);
    match server::restart(&data_dir, &report) {
        Ok(()) => {
            go_live(app);
            start_supervisor(app, data_dir);
        }
        Err(error) => tray::set_tooltip(app, &unavailable_message(&error)),
    }
}

/// Refreshes both client and server release info whenever the tray menu is
/// opened, using ETag conditional requests so unchanged checks are fast and
/// do not burn GitHub API rate limits.
pub(crate) fn refresh_updates_on_tray_open(app: AppHandle) {
    if serverless_mode() {
        return;
    }
    static LAST_REFRESH: Mutex<Option<Instant>> = Mutex::new(None);
    const MIN_INTERVAL: Duration = Duration::from_secs(3);

    if let Ok(mut last) = LAST_REFRESH.lock() {
        if last.is_some_and(|prev| prev.elapsed() < MIN_INTERVAL) {
            return;
        }
        *last = Some(Instant::now());
    }

    if updater::is_busy() && server::is_busy() {
        return;
    }

    std::thread::spawn(move || {
        let data_dir = app.path().app_data_dir().ok();
        std::thread::scope(|scope| {
            scope.spawn(|| updater::refresh_on_tray_open(&app));
            if let Some(dir) = data_dir.as_deref() {
                scope.spawn(move || server::refresh_on_tray_open(dir));
            }
        });
        tray::update_version_status(&app);
    });
}

/// Checks GitHub Releases for both a newer desktop client and a newer server
/// release in parallel, applying any server update automatically and surfacing
/// any newer client release in the tray.
pub(crate) fn spawn_manual_update_check(app: AppHandle) {
    std::thread::spawn(move || {
        tray::set_tooltip(&app, "Checking for updates...");
        let data_dir = app.path().app_data_dir().ok();

        let (client_result, server_result) = std::thread::scope(|scope| {
            let client_handle = scope.spawn(|| updater::check_now(&app));
            let server_handle = scope.spawn(|| match data_dir.as_deref() {
                Some(dir) => server::check_for_updates_now(dir),
                None => Err("app data dir unavailable".to_string()),
            });
            let client_res = client_handle
                .join()
                .unwrap_or_else(|_| Err("client update check failed".to_string()));
            let server_res = server_handle
                .join()
                .unwrap_or_else(|_| Err("server update check failed".to_string()));
            (client_res, server_res)
        });

        tray::update_version_status(&app);
        let summary = format_manual_update_summary(&client_result, &server_result);
        tray::set_tooltip(&app, &summary);
    });
}

fn format_manual_update_summary(
    client_result: &Result<updater::ManualCheckOutcome, String>,
    server_result: &Result<server::ManualCheckOutcome, String>,
) -> String {
    let mut notes = Vec::new();
    let mut errors = Vec::new();

    match client_result {
        Ok(updater::ManualCheckOutcome::UpdateAvailable(ver)) => {
            notes.push(format!("Client update {ver} available"));
        }
        Ok(updater::ManualCheckOutcome::UpToDate | updater::ManualCheckOutcome::Skipped) => {}
        Err(err) => errors.push(format!("client: {err}")),
    }

    match server_result {
        Ok(server::ManualCheckOutcome::Updated(ver)) => {
            notes.push(format!("Server updated to {ver}"));
        }
        Ok(server::ManualCheckOutcome::UpToDate(_)) => {}
        Err(err) => errors.push(format!("server: {err}")),
    }

    if !notes.is_empty() {
        notes.join(" · ")
    } else if !errors.is_empty() {
        format!("Update check failed ({})", errors.join("; "))
    } else {
        "Up to date".to_string()
    }
}

fn start_supervisor(app: &AppHandle, data_dir: PathBuf) {
    let app = app.clone();
    server::supervise(data_dir, move |event| match event {
        Ok(()) => go_live(&app),
        Err(error) => tray::set_tooltip(&app, &unavailable_message(&error)),
    });
}

fn unavailable_message(error: &str) -> String {
    format!("Lyrics server unavailable: {error}\nUse the tray icon -> Restart server to try again.")
}

fn lyrics_url() -> Url {
    format!(
        "http://{}:{}{}",
        server::HOST,
        server::PORT,
        server::LYRICS_PATH
    )
    .parse()
    .expect("valid lyrics url")
}

/// Origin (`http://host:port`) used for REST API calls like `Change lyrics`.
pub(crate) fn active_api_base() -> String {
    if serverless_mode()
        && let Some(target) = serverless_target()
        && let Ok(url) = target.parse::<Url>()
    {
        return origin_of(&url);
    }
    format!("http://{}:{}", server::HOST, server::PORT)
}

/// URL opened in the user's normal browser when clicking the tray IP/URL entry.
pub(crate) fn active_browser_url() -> String {
    if serverless_mode()
        && let Some(target) = serverless_target()
    {
        return target;
    }
    format!(
        "http://{}:{}{}",
        tray::detect_local_ipv4(),
        server::PORT,
        server::LYRICS_PATH
    )
}

fn origin_of(url: &Url) -> String {
    match url.port() {
        Some(port) => format!(
            "{}://{}:{port}",
            url.scheme(),
            url.host_str().unwrap_or(server::HOST)
        ),
        None => format!(
            "{}://{}",
            url.scheme(),
            url.host_str().unwrap_or(server::HOST)
        ),
    }
}

/// The Vite dev server in debug builds, when one is listening.
fn dev_url() -> Option<Url> {
    if !cfg!(debug_assertions) {
        return None;
    }
    let raw =
        std::env::var("FLOATING_LYRICS_DEV_URL").unwrap_or_else(|_| DEFAULT_DEV_URL.to_string());
    if raw.trim().is_empty() {
        return None;
    }
    let url: Url = raw.parse().ok()?;
    address_reachable(&url).then_some(url)
}

fn address_reachable(url: &Url) -> bool {
    let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
        return false;
    };
    let Ok(addresses) = (host, port).to_socket_addrs() else {
        return false;
    };
    addresses
        .into_iter()
        .any(|address| TcpStream::connect_timeout(&address, Duration::from_millis(300)).is_ok())
}

fn is_server_url(url: &Url) -> bool {
    if let Some(dev) = dev_url()
        && url.scheme() == dev.scheme()
        && url.host_str() == dev.host_str()
        && url.port_or_known_default() == dev.port_or_known_default()
    {
        return true;
    }
    if serverless_mode() {
        let host = url.host_str().unwrap_or_default();
        return (host == server::HOST && url.port() == Some(server::PORT))
            || server::SERVERLESS_ENDPOINTS
                .iter()
                .any(|(candidate, _, _)| *candidate == host);
    }
    url.host_str() == Some(server::HOST) && url.port() == Some(server::PORT)
}

fn go_live(app: &AppHandle) {
    match dev_url() {
        Some(url) => go_live_at(app, url),
        None => go_live_at(app, lyrics_url()),
    }
}

fn go_live_at(app: &AppHandle, url: Url) {
    tray::set_tooltip(app, "");
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    if !is_fitted(&window) {
        fit_to_monitor(&window);
    }

    let generation = STATE.nav_generation.fetch_add(1, Ordering::SeqCst) + 1;
    let target = fresh_url(url);
    if window.navigate(target).is_err() {
        let _ = window.reload();
    }

    // Fallback reveal only if `on_page_load` never arrives for this navigation;
    // never overrides hover-hide alpha after a normal reveal.
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(10));
        if STATE.revealed_generation.load(Ordering::SeqCst) < generation {
            STATE
                .revealed_generation
                .store(generation, Ordering::SeqCst);
            reveal(&window);
        }
    });
}

/// Appends a unique query parameter so WebView2's HTTP cache always fetches
/// the latest `index.html` after a server update, plus Tauri's live
/// `disable_intro` preference so the initialization script reads it before any
/// page script executes.
fn fresh_url(mut url: Url) -> Url {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    let nonce = format!("{millis}-{}", COUNTER.fetch_add(1, Ordering::SeqCst));
    let disable_intro = if disable_tips_intro_enabled() {
        "1"
    } else {
        "0"
    };
    url.query_pairs_mut()
        .append_pair("v", &nonce)
        .append_pair("disable_intro", disable_intro);
    url
}

fn disable_intro_init_script(initial: bool) -> String {
    format!(
        "window.__FLOATING_LYRICS_INITIAL_DISABLE_INTRO__ = {initial};\n{DISABLE_INTRO_SCRIPT}"
    )
}

fn show_overlay(window: &tauri::Window<tauri::Wry>) {
    if let Some(window) = window.get_webview_window(MAIN_WINDOW) {
        reveal(&window);
    }
}

fn reveal(window: &WebviewWindow) {
    hover::on_reveal();
    window::reveal(window);
    window::set_click_through(
        window,
        click_through_enabled() && !interaction_override_active(),
    );
    topmost::apply(window, always_on_top_enabled());
}

// ---------------------------------------------------------------------------
// WebView profile / v1 -> v2 migration
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
fn shared_webview_dir(app: &AppHandle) -> Option<PathBuf> {
    let app_data = app.path().app_data_dir().ok()?;
    let roaming = app_data.parent()?;
    Some(roaming.join(V1_IDENTIFIER).join(V1_WEBVIEW_FOLDER))
}

#[cfg(not(target_os = "windows"))]
fn shared_webview_dir(_app: &AppHandle) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "windows")]
fn reset_v1_settings_once(app: &AppHandle) {
    let Ok(app_data) = app.path().app_data_dir() else {
        return;
    };
    let Some(webview_dir) = shared_webview_dir(app) else {
        return;
    };
    if let Err(error) = reset_local_storage(&app_data, &webview_dir) {
        eprintln!("could not reset v1 local storage: {error}");
    }
}

#[cfg(not(target_os = "windows"))]
fn reset_v1_settings_once(_app: &AppHandle) {}

#[cfg(any(target_os = "windows", test))]
fn reset_local_storage(
    app_data: &std::path::Path,
    webview_dir: &std::path::Path,
) -> Result<(), String> {
    let marker = app_data.join(SETTINGS_RESET_MARKER);
    if marker.exists() {
        return Ok(());
    }
    let local_storage = webview_dir
        .join("EBWebView")
        .join("Default")
        .join("Local Storage");
    if local_storage.exists() {
        std::fs::remove_dir_all(&local_storage).map_err(|error| error.to_string())?;
    }
    std::fs::create_dir_all(app_data).map_err(|error| error.to_string())?;
    std::fs::write(&marker, "2.0.0\n").map_err(|error| error.to_string())
}

fn ensure_main_window(app: &AppHandle) -> tauri::Result<WebviewWindow> {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        return Ok(window);
    }

    let window_config = app
        .config()
        .app
        .windows
        .first()
        .expect("main window config must exist");
    let mut builder = tauri::WebviewWindowBuilder::from_config(app, window_config)?
        .initialization_script(TRANSPARENT_BG_SCRIPT)
        .initialization_script(disable_intro_init_script(disable_tips_intro_enabled()));
    if let Some(data_dir) = shared_webview_dir(app) {
        builder = builder.data_directory(data_dir);
    }
    builder.build()
}

// ---------------------------------------------------------------------------
// Overlay controls & JS eval helpers
// ---------------------------------------------------------------------------

fn apply_click_through(app: &AppHandle, enabled: bool) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        window::set_click_through(&window, enabled);
        topmost::apply(&window, always_on_top_enabled());
    }
}

fn set_click_through(app: &AppHandle, enabled: bool) {
    STATE.click_through.store(enabled, Ordering::SeqCst);
    apply_click_through(app, enabled && !interaction_override_active());
}

pub(crate) fn toggle_click_through(app: &AppHandle) {
    set_click_through(app, !click_through_enabled());
}

pub(crate) fn set_always_on_top(app: &AppHandle, enabled: bool) {
    STATE.always_on_top.store(enabled, Ordering::SeqCst);
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        topmost::apply(&window, enabled);
    }
    if let Some(handles) = app.try_state::<tray::TrayHandles>() {
        let _ = handles.always_on_top.set_checked(enabled);
    }
    save_overlay_settings(app);
}

pub(crate) fn set_disable_tips_intro(app: &AppHandle, disabled: bool) {
    STATE.disable_tips_intro.store(disabled, Ordering::SeqCst);
    if let Some(handles) = app.try_state::<tray::TrayHandles>() {
        let _ = handles.disable_intro.set_checked(disabled);
    }
    save_overlay_settings(app);
    inject_disable_tips_intro(app, disabled);
}

fn inject_disable_tips_intro(app: &AppHandle, disabled: bool) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.eval(format!(
            "if (window.__floatingLyricsApplyDisableIntro) {{ \
                 window.__floatingLyricsApplyDisableIntro({disabled}); \
             }} else {{ \
                 window.__FLOATING_LYRICS_DISABLE_INTRO__ = {disabled}; \
                 if (window.toggleDisableIntro) window.toggleDisableIntro({disabled}); \
             }}"
        ));
    }
}

pub(crate) fn save_overlay_settings(app: &AppHandle) {
    settings::save(
        app,
        &settings::OverlaySettings {
            monitor_index: selected_monitor_index(),
            always_on_top: always_on_top_enabled(),
            disable_hover_hide: hover::disabled(),
            disable_tips_intro: disable_tips_intro_enabled(),
        },
    );
}

pub(crate) fn eval_json(
    app: &AppHandle,
    script: &str,
    then: impl Fn(&AppHandle, Option<serde_json::Value>) + Send + 'static,
) {
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let app = app.clone();
    let _ = window.eval_with_callback(script, move |result| {
        let value = serde_json::from_str::<serde_json::Value>(&result).ok();
        then(&app, value);
    });
}

pub(crate) fn eval_bool(
    app: &AppHandle,
    script: &str,
    then: impl Fn(&AppHandle, Option<bool>) + Send + 'static,
) {
    eval_json(app, script, move |app, value| {
        then(app, value.and_then(|v| v.as_bool()));
    });
}

pub(crate) fn set_candidate_pending(app: &AppHandle, pending: bool) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.eval(format!(
            "window.__floatingLyricsCandidatePending && window.__floatingLyricsCandidatePending({pending});"
        ));
    }
}

/// Shows or updates the native download loader inside `desktop/html/index.html`
/// only while the overlay is still waiting for the initial server page.
fn push_download_loader(app: &AppHandle, status: &server::Status) {
    if STATE.revealed_generation.load(Ordering::SeqCst) > 0 {
        return;
    }
    let Some(window) = app.get_webview_window(MAIN_WINDOW) else {
        return;
    };
    let (show, percent) = match status.phase {
        server::Phase::Downloading => (true, status.download_percent),
        server::Phase::Installing => (true, Some(100)),
        _ => (false, None),
    };
    if show {
        window::reveal(&window);
    }
    let version = status.latest_version.as_deref().unwrap_or("");
    let version_json = serde_json::to_string(version).unwrap_or_else(|_| "\"\"".to_string());
    let percent_js = percent
        .map(|p| p.to_string())
        .unwrap_or_else(|| "null".to_string());
    let _ = window.eval(format!(
        "window.__floatingLyricsDownloadProgress && window.__floatingLyricsDownloadProgress({show}, {version_json}, {percent_js});"
    ));
}

fn target_monitor(window: &WebviewWindow) -> Option<tauri::Monitor> {
    let selected = selected_monitor_index();
    if let Ok(monitors) = window.app_handle().available_monitors()
        && let Some(monitor) = monitors.get(selected)
    {
        return Some(monitor.clone());
    }
    window
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| window.primary_monitor().ok().flatten())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MonitorRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

/// Computes the overlay's target rectangle on a monitor without assuming where
/// (or whether) a taskbar, dock, or panel exists.
///
/// - Intersects the OS-reported `work_area` with the monitor's full bounds so
///   panels/docks/taskbars on *any* edge (top, bottom, left, right) are
///   respected automatically.
/// - Falls back to the full monitor bounds if the OS reports an empty,
///   degenerate, or off-monitor `work_area`.
/// - On Windows, when `work_area` equals the entire monitor (no taskbar or
///   auto-hidden taskbar), trims 1 px off the height so DWM does not classify
///   the borderless topmost overlay as a fullscreen app (which would otherwise
///   block auto-hide taskbars and trigger Focus Assist).
fn resolve_monitor_rect(
    full: MonitorRect,
    work: MonitorRect,
    avoid_windows_fullscreen_promotion: bool,
) -> MonitorRect {
    let full_left = full.x as i64;
    let full_top = full.y as i64;
    let full_right = full_left + full.width as i64;
    let full_bottom = full_top + full.height as i64;

    let work_left = work.x as i64;
    let work_top = work.y as i64;
    let work_right = work_left + work.width as i64;
    let work_bottom = work_top + work.height as i64;

    let inter_left = full_left.max(work_left);
    let inter_top = full_top.max(work_top);
    let inter_right = full_right.min(work_right);
    let inter_bottom = full_bottom.min(work_bottom);

    let inter_w = (inter_right - inter_left).max(0) as u64;
    let inter_h = (inter_bottom - inter_top).max(0) as u64;
    let full_area = (full.width as u64).saturating_mul(full.height as u64);
    let inter_area = inter_w.saturating_mul(inter_h);

    let work_is_sane =
        inter_w >= 200 && inter_h >= 200 && full_area > 0 && inter_area.saturating_mul(2) >= full_area;

    let mut rect = if work_is_sane {
        MonitorRect {
            x: inter_left as i32,
            y: inter_top as i32,
            width: inter_w as u32,
            height: inter_h as u32,
        }
    } else {
        full
    };

    if avoid_windows_fullscreen_promotion
        && rect.x == full.x
        && rect.y == full.y
        && rect.width == full.width
        && rect.height == full.height
        && rect.height > 1
    {
        rect.height -= 1;
    }

    rect
}

fn target_monitor_rect(monitor: &tauri::Monitor) -> MonitorRect {
    let full_pos = monitor.position();
    let full_size = monitor.size();
    let work = monitor.work_area();
    resolve_monitor_rect(
        MonitorRect {
            x: full_pos.x,
            y: full_pos.y,
            width: full_size.width,
            height: full_size.height,
        },
        MonitorRect {
            x: work.position.x,
            y: work.position.y,
            width: work.size.width,
            height: work.size.height,
        },
        cfg!(target_os = "windows"),
    )
}

fn fit_to_monitor(window: &WebviewWindow) -> bool {
    let Some(monitor) = target_monitor(window) else {
        return false;
    };
    let rect = target_monitor_rect(&monitor);
    let pos = tauri::PhysicalPosition::new(rect.x, rect.y);
    let size = tauri::PhysicalSize::new(rect.width, rect.height);
    let _ = window.set_position(pos);
    let _ = window.set_size(size);
    // Moving across monitors with different DPI scale factors can rescale the
    // window after `set_position`; re-apply once if the resulting rect drifted.
    if !is_fitted(window) {
        let _ = window.set_position(pos);
        let _ = window.set_size(size);
    }
    hover::refresh_window_geometry(window);
    true
}

fn is_fitted(window: &WebviewWindow) -> bool {
    let (Some(monitor), Ok(size), Ok(position)) = (
        target_monitor(window),
        window.outer_size(),
        window.outer_position(),
    ) else {
        return true;
    };
    let rect = target_monitor_rect(&monitor);
    let close = |a: i64, b: i64| (a - b).abs() <= 2;
    close(size.width as i64, rect.width as i64)
        && close(size.height as i64, rect.height as i64)
        && close(position.x as i64, rect.x as i64)
        && close(position.y as i64, rect.y as i64)
}

pub(crate) fn select_monitor(app: &AppHandle, index: usize) {
    STATE.selected_monitor_index.store(index, Ordering::SeqCst);
    save_overlay_settings(app);

    if let Some(handles) = app.try_state::<tray::TrayHandles>() {
        for (item_index, item) in handles.monitors.iter().enumerate() {
            let _ = item.set_checked(item_index == index);
        }
    }

    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        fit_to_monitor(&window);
        topmost::apply(&window, always_on_top_enabled());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fl-new-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn origin_extraction_keeps_scheme_host_and_port() {
        let url: Url = "http://192.168.1.101:1312/lyrics/".parse().unwrap();
        assert_eq!(origin_of(&url), "http://192.168.1.101:1312");
        let default_port: Url = "http://example.com/lyrics/".parse().unwrap();
        assert_eq!(origin_of(&default_port), "http://example.com");
    }

    #[test]
    fn fresh_url_keeps_the_path_and_is_never_repeated() {
        let url: Url = "http://127.0.0.1:1312/lyrics/".parse().unwrap();
        STATE.disable_tips_intro.store(false, Ordering::SeqCst);
        let first = fresh_url(url.clone());
        STATE.disable_tips_intro.store(true, Ordering::SeqCst);
        let second = fresh_url(url);
        STATE.disable_tips_intro.store(false, Ordering::SeqCst);
        assert_eq!(first.path(), "/lyrics/");
        assert_eq!(first.host_str(), Some("127.0.0.1"));
        assert!(first.query().unwrap_or_default().starts_with("v="));
        assert!(first.query().unwrap_or_default().contains("disable_intro=0"));
        assert!(second.query().unwrap_or_default().contains("disable_intro=1"));
        assert_ne!(first, second);
    }

    #[test]
    fn v1_local_storage_is_reset_once() {
        let app_data = temp_dir("appdata");
        let webview = temp_dir("webview");
        let storage = webview
            .join("EBWebView")
            .join("Default")
            .join("Local Storage")
            .join("leveldb");
        std::fs::create_dir_all(&storage).unwrap();
        std::fs::write(storage.join("000003.log"), b"v1 settings").unwrap();

        reset_local_storage(&app_data, &webview).unwrap();
        assert!(
            !webview
                .join("EBWebView")
                .join("Default")
                .join("Local Storage")
                .exists()
        );
        assert!(app_data.join(SETTINGS_RESET_MARKER).exists());

        // A second run must leave storage written by v2 untouched.
        std::fs::create_dir_all(&storage).unwrap();
        std::fs::write(storage.join("000004.log"), b"v2 settings").unwrap();
        reset_local_storage(&app_data, &webview).unwrap();
        assert!(storage.join("000004.log").exists());

        let _ = std::fs::remove_dir_all(&app_data);
        let _ = std::fs::remove_dir_all(&webview);
    }

    #[test]
    fn monitor_rect_respects_panels_on_any_edge() {
        let full = MonitorRect { x: 0, y: 0, width: 1920, height: 1080 };
        // Bottom taskbar
        let bottom = MonitorRect { x: 0, y: 0, width: 1920, height: 1040 };
        assert_eq!(resolve_monitor_rect(full, bottom, true), bottom);
        // Top menu bar + left dock
        let top_left = MonitorRect { x: 70, y: 32, width: 1850, height: 1048 };
        assert_eq!(resolve_monitor_rect(full, top_left, false), top_left);
        // Right taskbar
        let right = MonitorRect { x: 0, y: 0, width: 1860, height: 1080 };
        assert_eq!(resolve_monitor_rect(full, right, true), right);
    }

    #[test]
    fn monitor_rect_handles_no_taskbar_and_windows_fullscreen_promotion() {
        let full = MonitorRect { x: 1920, y: 0, width: 1920, height: 1080 };
        // Non-Windows with no dock/panel on this monitor: exact full monitor.
        assert_eq!(resolve_monitor_rect(full, full, false), full);
        // Windows with auto-hidden or absent taskbar: 1px shorter to avoid DWM fullscreen promotion.
        assert_eq!(
            resolve_monitor_rect(full, full, true),
            MonitorRect { x: 1920, y: 0, width: 1920, height: 1079 }
        );
    }

    #[test]
    fn monitor_rect_falls_back_when_work_area_is_empty_or_off_monitor() {
        let monitor2 = MonitorRect { x: 1920, y: 0, width: 1920, height: 1080 };
        // Empty work_area (0x0)
        let empty = MonitorRect { x: 0, y: 0, width: 0, height: 0 };
        assert_eq!(resolve_monitor_rect(monitor2, empty, false), monitor2);
        // Bogus _NET_WORKAREA pointing only to monitor 1
        let monitor1_work = MonitorRect { x: 0, y: 0, width: 1920, height: 1040 };
        assert_eq!(resolve_monitor_rect(monitor2, monitor1_work, false), monitor2);
    }
}
