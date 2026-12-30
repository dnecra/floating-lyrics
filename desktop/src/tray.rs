//! System tray menu construction, state mirroring, and menu actions.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

use tauri::{
    menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Manager,
};
use tauri_plugin_opener::OpenerExt;

use crate::{candidate, hover, server, updater};

pub const TRAY_ID: &str = "main";

/// All tray menu handles in one managed state struct so updates never touch
/// unrelated items or spawn polling threads.
pub struct TrayHandles {
    pub version_status: MenuItem<tauri::Wry>,
    pub local_ipv4: MenuItem<tauri::Wry>,
    pub monitors: Vec<CheckMenuItem<tauri::Wry>>,
    pub always_on_top: CheckMenuItem<tauri::Wry>,
    pub hover_hide: CheckMenuItem<tauri::Wry>,
    pub fancy: CheckMenuItem<tauri::Wry>,
    pub blur: CheckMenuItem<tauri::Wry>,
    pub word_sync: CheckMenuItem<tauri::Wry>,
    pub album_name: CheckMenuItem<tauri::Wry>,
    pub disable_intro: CheckMenuItem<tauri::Wry>,
    pub pause: CheckMenuItem<tauri::Wry>,
    pub lyric_control: CheckMenuItem<tauri::Wry>,
}

pub fn build(app: &tauri::App) -> tauri::Result<()> {
    let (version_text, version_enabled) =
        version_status_descriptor(&server::status(), &updater::status());
    let version_status = MenuItem::with_id(
        app,
        "version_status",
        version_text,
        version_enabled,
        None::<&str>,
    )?;
    let status_separator = PredefinedMenuItem::separator(app)?;
    let local_ipv4 = MenuItem::with_id(
        app,
        "local_ipv4",
        format!("{}:{}", detect_local_ipv4(), server::PORT),
        true,
        None::<&str>,
    )?;
    let local_ipv4_separator = PredefinedMenuItem::separator(app)?;
    let change_lyrics =
        MenuItem::with_id(app, "change_lyrics", "Change lyrics", true, None::<&str>)?;
    let change_lyrics_separator = PredefinedMenuItem::separator(app)?;

    let selected_monitor = crate::selected_monitor_index();
    let mut monitors = Vec::new();
    for (index, _monitor) in app
        .available_monitors()
        .unwrap_or_default()
        .iter()
        .enumerate()
    {
        monitors.push(CheckMenuItem::with_id(
            app,
            format!("monitor_{index}"),
            format!("Monitor {}", index + 1),
            true,
            index == selected_monitor,
            None::<&str>,
        )?);
    }

    let window_separator = PredefinedMenuItem::separator(app)?;
    let always_on_top = CheckMenuItem::with_id(
        app,
        "always_on_top",
        "Always On Top",
        true,
        crate::always_on_top_enabled(),
        None::<&str>,
    )?;
    let hover_hide = CheckMenuItem::with_id(
        app,
        "disable_hover_hide",
        "Disable hide on hover",
        true,
        hover::disabled(),
        None::<&str>,
    )?;
    let visuals_separator = PredefinedMenuItem::separator(app)?;
    let fancy = CheckMenuItem::with_id(
        app,
        "fancy_animations",
        "Glow Effect",
        true,
        true,
        None::<&str>,
    )?;
    let blur = CheckMenuItem::with_id(
        app,
        "blur_effect",
        "Blur Effect",
        true,
        true,
        None::<&str>,
    )?;
    let word_sync = CheckMenuItem::with_id(
        app,
        "word_sync",
        "Karaoke Sync",
        true,
        true,
        None::<&str>,
    )?;
    let album_name = CheckMenuItem::with_id(
        app,
        "album_name",
        "Show Album Name",
        true,
        true,
        None::<&str>,
    )?;
    let disable_intro = CheckMenuItem::with_id(
        app,
        "disable_intro",
        "Disable Tips Intro",
        true,
        crate::disable_tips_intro_enabled(),
        None::<&str>,
    )?;
    let playback_separator = PredefinedMenuItem::separator(app)?;
    let pause = CheckMenuItem::with_id(
        app,
        "pause_lyrics",
        "Pause Lyrics",
        true,
        false,
        None::<&str>,
    )?;
    let restart_label = if crate::serverless_mode() {
        "Reconnect"
    } else {
        "Restart server"
    };
    let restart = MenuItem::with_id(app, "restart_server", restart_label, true, None::<&str>)?;
    let end_separator = PredefinedMenuItem::separator(app)?;
    let lyric_control = CheckMenuItem::with_id(
        app,
        "lyric_control",
        "Lyric Control (Alt+Shift+F)",
        true,
        crate::lyric_control_latched(),
        None::<&str>,
    )?;
    let open_guide_intro = MenuItem::with_id(
        app,
        "open_guide_intro",
        "Open Guide Intro",
        true,
        None::<&str>,
    )?;
    let lyric_control_separator = PredefinedMenuItem::separator(app)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let quit_separator = PredefinedMenuItem::separator(app)?;
    let credit = MenuItem::with_id(
        app,
        "footer_credit",
        "Made with ♥ by Necra",
        false,
        None::<&str>,
    )?;

    let menu = {
        let mut items: Vec<&dyn IsMenuItem<_>> = vec![
            &version_status,
            &status_separator,
            &local_ipv4,
            &local_ipv4_separator,
            &change_lyrics,
            &change_lyrics_separator,
        ];
        if !monitors.is_empty() {
            for item in &monitors {
                items.push(item as &dyn IsMenuItem<_>);
            }
            items.push(&window_separator);
        }
        items.push(&always_on_top);
        items.push(&hover_hide);
        items.push(&visuals_separator);
        items.push(&fancy);
        items.push(&blur);
        items.push(&word_sync);
        items.push(&album_name);
        items.push(&disable_intro);
        items.push(&playback_separator);
        items.push(&pause);
        items.push(&restart);
        items.push(&end_separator);
        items.push(&lyric_control);
        items.push(&open_guide_intro);
        items.push(&lyric_control_separator);
        items.push(&quit);
        items.push(&quit_separator);
        items.push(&credit);
        Menu::with_items(app, items.as_slice())?
    };

    app.manage(TrayHandles {
        version_status,
        local_ipv4,
        monitors,
        always_on_top,
        hover_hide,
        fancy,
        blur,
        word_sync,
        album_name,
        disable_intro,
        pause,
        lyric_control,
    });

    let mut tray = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Floating Lyrics")
        .menu(&menu)
        .on_menu_event(|app, event| handle_menu_event(app, event.id.as_ref()))
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button_state: MouseButtonState::Down,
                ..
            } = event
            {
                crate::refresh_updates_on_tray_open(tray.app_handle().clone());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

fn handle_menu_event(app: &AppHandle, id: &str) {
    if let Some(index) = id
        .strip_prefix("monitor_")
        .and_then(|raw| raw.parse::<usize>().ok())
    {
        crate::select_monitor(app, index);
        return;
    }

    match id {
        "local_ipv4" => {
            let _ = app
                .opener()
                .open_url(crate::active_browser_url(), None::<&str>);
        }
        "lyric_control" => {
            crate::set_lyric_control_latched(app, !crate::lyric_control_latched());
        }
        "open_guide_intro" => {
            let _ = app
                .opener()
                .open_url(format!("{}/guide", crate::active_api_base()), None::<&str>);
        }
        "change_lyrics" => {
            let app = app.clone();
            let base = crate::active_api_base();
            std::thread::spawn(move || {
                crate::set_candidate_pending(&app, true);
                let result = candidate::swap_lyrics_candidate(&base);
                crate::set_candidate_pending(&app, false);
                match result {
                    Ok(message) => set_tooltip(&app, &message),
                    Err(error) => set_tooltip(&app, &format!("Change lyrics: {error}")),
                }
            });
        }
        "always_on_top" => crate::set_always_on_top(app, !crate::always_on_top_enabled()),
        "disable_hover_hide" => {
            hover::set_disabled(!hover::disabled());
            if let Some(handles) = app.try_state::<TrayHandles>() {
                let _ = handles.hover_hide.set_checked(hover::disabled());
            }
            crate::save_overlay_settings(app);
        }
        "fancy_animations" => crate::eval_bool(
            app,
            "window.toggleFancy ? window.toggleFancy() : null",
            |app, disabled| {
                if let Some(handles) = app.try_state::<TrayHandles>() {
                    let _ = handles.fancy.set_checked(disabled != Some(true));
                }
            },
        ),
        "blur_effect" => crate::eval_bool(
            app,
            "window.toggleBlur ? window.toggleBlur() : null",
            |app, disabled| {
                if let Some(handles) = app.try_state::<TrayHandles>() {
                    let _ = handles.blur.set_checked(disabled != Some(true));
                }
            },
        ),
        "word_sync" => crate::eval_bool(
            app,
            "window.toggleWordSync ? !!window.toggleWordSync() : null",
            |app, enabled| {
                if let Some(handles) = app.try_state::<TrayHandles>() {
                    if let Some(enabled) = enabled {
                        let _ = handles.word_sync.set_checked(enabled);
                    }
                }
            },
        ),
        "album_name" => crate::eval_bool(
            app,
            "window.toggleAlbumName ? !!window.toggleAlbumName() : null",
            |app, enabled| {
                if let Some(handles) = app.try_state::<TrayHandles>() {
                    if let Some(enabled) = enabled {
                        let _ = handles.album_name.set_checked(enabled);
                    }
                }
            },
        ),
        "disable_intro" => {
            crate::set_disable_tips_intro(app, !crate::disable_tips_intro_enabled());
        }
        "pause_lyrics" => crate::eval_bool(
            app,
            "window.toggleLyrics ? !!window.toggleLyrics() : null",
            |app, hidden| {
                if let Some(handles) = app.try_state::<TrayHandles>() {
                    if let Some(hidden) = hidden {
                        let _ = handles.pause.set_checked(hidden);
                    }
                }
            },
        ),
        "version_status" => {
            if updater::is_busy() || (!crate::serverless_mode() && server::is_busy()) {
                return;
            }
            if updater::has_update() {
                updater::spawn_interactive_update(app.clone());
            } else if crate::serverless_mode() {
                let app = app.clone();
                std::thread::spawn(move || crate::restart_server(&app));
            } else {
                crate::spawn_manual_update_check(app.clone());
            }
        }
        "restart_server" => {
            let app = app.clone();
            std::thread::spawn(move || crate::restart_server(&app));
        }
        "quit" => app.exit(0),
        _ => {}
    }
}

/// Pushes the merged server + client version/update status straight into the
/// tray's top item (zero polling).
pub fn update_version_status(app: &AppHandle) {
    let Some(handles) = app.try_state::<TrayHandles>() else {
        return;
    };
    let server_status = server::status();
    let client_status = updater::status();
    let (text, enabled) = version_status_descriptor(&server_status, &client_status);
    let text_changed = handles
        .version_status
        .text()
        .map(|current| current != text)
        .unwrap_or(true);
    let enabled_changed = handles
        .version_status
        .is_enabled()
        .map(|current| current != enabled)
        .unwrap_or(true);
    if text_changed {
        let _ = handles.version_status.set_text(text);
    }
    if enabled_changed {
        let _ = handles.version_status.set_enabled(enabled);
    }
    if crate::serverless_mode() {
        let label = crate::serverless_target()
            .map(|url| url.trim_start_matches("http://").to_string())
            .unwrap_or_else(|| format!("{}:{}", detect_local_ipv4(), server::PORT));
        let _ = handles.local_ipv4.set_text(label);
    }
}

/// Syncs page-owned toggle checkmarks (fancy, blur, word sync, album name,
/// pause) after a page load so the tray always reflects actual persisted page
/// state. `disable_intro` is owned and injected by Tauri, so it is never read
/// back from the page here.
pub fn sync_page_toggles(app: &AppHandle) {
    let script = r#"(() => {
        const root = document.documentElement;
        const body = document.body;
        return {
            fancy: !(root && root.classList.contains('dev-no-fancy')),
            blur: !(root && root.classList.contains('dev-no-blur')),
            wordSync: window.__isWordSyncEnabled ? !!window.__isWordSyncEnabled() : true,
            albumName: window.__isAlbumNameEnabled ? !!window.__isAlbumNameEnabled() : true,
            pause: !!(window.__isLyricsManuallyPaused
                ? window.__isLyricsManuallyPaused()
                : (body && body.classList.contains('lyrics-window-hidden')))
        };
    })()"#;

    crate::eval_json(app, script, |app, value| {
        let Some(handles) = app.try_state::<TrayHandles>() else {
            return;
        };
        let flag = |key: &str, default: bool| {
            value
                .as_ref()
                .and_then(|v| v.get(key))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(default)
        };
        let _ = handles.fancy.set_checked(flag("fancy", true));
        let _ = handles.blur.set_checked(flag("blur", true));
        let _ = handles.word_sync.set_checked(flag("wordSync", true));
        let _ = handles.album_name.set_checked(flag("albumName", true));
        let _ = handles.pause.set_checked(flag("pause", false));
    });
}

/// Syncs "Disable Tips Intro" if toggled manually from the page console.
#[tauri::command]
pub fn set_disable_tips_intro(app: AppHandle, disabled: bool) {
    if crate::disable_tips_intro_enabled() == disabled {
        return;
    }
    crate::set_disable_tips_intro(&app, disabled);
}

/// Mirrors the page's `lyrics-window-hidden` state into the Pause Lyrics item.
/// The page owns this state (playback can pause/resume it at any time), so it
/// pushes changes instead of relying on a click-time eval or load snapshot.
#[tauri::command]
pub fn set_lyrics_window_hidden(app: AppHandle, hidden: bool) {
    if let Some(handles) = app.try_state::<TrayHandles>() {
        let _ = handles.pause.set_checked(hidden);
    }
}

/// Closes tray-latched Lyric Control from the page's top-right close button.
#[tauri::command]
pub fn close_lyric_control(app: AppHandle) {
    crate::set_lyric_control_latched(&app, false);
}

/// Exits the Tauri desktop wrapper (and shuts down the managed server via
/// `RunEvent::Exit`) when triggered from the Lyric Control overlay.
#[tauri::command]
pub fn quit_app(app: AppHandle) {
    app.exit(0);
}

/// Syncs "Disable hide on hover" from the lyrics page (e.g. automatically
/// enabled when lyric width exceeds 50% and disabled below 50%).
#[tauri::command]
pub fn set_disable_hover_hide(app: AppHandle, disabled: bool) {
    if hover::disabled() == disabled {
        return;
    }
    hover::set_disabled(disabled);
    if let Some(handles) = app.try_state::<TrayHandles>() {
        let _ = handles.hover_hide.set_checked(disabled);
    }
    crate::save_overlay_settings(&app);
}

/// Mirrors `message` in the tray tooltip.
pub fn set_tooltip(app: &AppHandle, message: &str) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let first_line = message.lines().next().unwrap_or("");
        let tooltip = if first_line.is_empty() {
            "Floating Lyrics".to_string()
        } else {
            // Windows truncates tooltips at 127 characters.
            let short: String = first_line.chars().take(110).collect();
            format!("Floating Lyrics: {short}")
        };
        let _ = tray.set_tooltip(Some(tooltip));
    }
}

fn format_version(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("desktop-") {
        return format_version(rest);
    }
    if let Some(rest) = trimmed.strip_prefix('v').or_else(|| trimmed.strip_prefix('V')) {
        format!("v{rest}")
    } else {
        format!("v{trimmed}")
    }
}

pub fn version_status_descriptor(
    server_status: &server::Status,
    client_status: &updater::Status,
) -> (String, bool) {
    let current = if client_status.current_version.is_empty() {
        env!("CARGO_PKG_VERSION")
    } else {
        client_status.current_version.as_str()
    };
    let client_ver = format_version(current);
    let client_plain = client_ver.strip_prefix('v').unwrap_or(&client_ver);
    let serverless = crate::serverless_mode();
    let server_installed = server_status
        .installed_version
        .as_deref()
        .map(format_version);
    let server_latest = server_status.latest_version.as_deref().map(format_version);

    if client_status.phase == updater::Phase::Downloading {
        let label = match (
            client_status.available_version.as_deref().map(format_version),
            client_status.download_percent,
        ) {
            (Some(ver), Some(pct)) => format!("Downloading client {ver}... {pct}%"),
            (Some(ver), None) => format!("Downloading client {ver}..."),
            (None, Some(pct)) => format!("Downloading client update... {pct}%"),
            (None, None) => "Downloading client update...".to_string(),
        };
        return (label, false);
    }

    if !serverless {
        match server_status.phase {
            server::Phase::Downloading => {
                let label = match (server_latest.as_deref(), server_status.download_percent) {
                    (Some(latest), Some(percent)) => {
                        format!("Downloading server {latest}... {percent}%")
                    }
                    (Some(latest), None) => format!("Downloading server {latest}..."),
                    (None, Some(percent)) => format!("Downloading server... {percent}%"),
                    (None, None) => "Downloading server...".to_string(),
                };
                return (label, false);
            }
            server::Phase::Installing => {
                let label = server_latest
                    .as_deref()
                    .map(|latest| format!("Installing server {latest}..."))
                    .unwrap_or_else(|| "Installing server...".to_string());
                return (label, false);
            }
            _ => {}
        }
    }

    if client_status.phase == updater::Phase::Checking
        || (!serverless && server_status.phase == server::Phase::ResolvingLatest)
    {
        return ("Checking for updates...".to_string(), false);
    }

    if let Some(ver) = client_status.available_version.as_deref().map(format_version) {
        let label = if client_status.phase == updater::Phase::Failed {
            format!("Update client to {ver} (retry)")
        } else {
            format!("Update client to {ver}")
        };
        return (label, true);
    }

    if serverless {
        return match crate::serverless_target() {
            Some(_) => (format!("Serverless (on v.{client_plain})"), false),
            None => (
                format!("Serverless: no server - retry (on v.{client_plain})"),
                true,
            ),
        };
    }

    if server_status.phase == server::Phase::Idle {
        match (server_installed.as_deref(), server_latest.as_deref()) {
            (Some(installed), Some(latest)) if installed != latest => {
                return (
                    format!("Server {installed} → {latest} (on v.{client_plain})"),
                    true,
                );
            }
            (None, Some(latest)) => {
                return (
                    format!("Server {latest} available (on v.{client_plain})"),
                    true,
                );
            }
            _ => {}
        }
    }

    if server_status.phase == server::Phase::Failed
        || client_status.phase == updater::Phase::Failed
    {
        let label = match server_installed.as_deref() {
            Some(installed) => format!("Server {installed} - retry (on v.{client_plain})"),
            None if server_status.phase == server::Phase::Failed => {
                format!("Retry server download (on v.{client_plain})")
            }
            None => format!("Check failed - retry (on v.{client_plain})"),
        };
        return (label, true);
    }

    let label = match server_installed.as_deref() {
        Some(installed) => format!("Server {installed} (on v.{client_plain})"),
        None => format!("Server unknown (on v.{client_plain})"),
    };
    (label, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle_client(ver: &str) -> updater::Status {
        updater::Status {
            current_version: ver.to_string(),
            available_version: None,
            download_percent: None,
            phase: updater::Phase::Idle,
        }
    }

    fn idle_server(installed: Option<&str>, latest: Option<&str>) -> server::Status {
        server::Status {
            phase: server::Phase::Idle,
            installed_version: installed.map(ToOwned::to_owned),
            latest_version: latest.map(ToOwned::to_owned),
            download_percent: None,
            message: None,
        }
    }

    #[test]
    fn merges_idle_client_and_server_versions_as_disabled_grey_label() {
        if crate::serverless_mode() {
            return;
        }
        let (label, enabled) = version_status_descriptor(
            &idle_server(Some("v2.1.0"), Some("v2.1.0")),
            &idle_client("2.0.5"),
        );
        assert_eq!(label, "Server v2.1.0 (on v.2.0.5)");
        assert!(!enabled);
    }

    #[test]
    fn shows_checking_while_either_side_resolves() {
        if crate::serverless_mode() {
            return;
        }
        let mut client = idle_client("2.0.5");
        client.phase = updater::Phase::Checking;
        let (label, enabled) =
            version_status_descriptor(&idle_server(Some("v2.1.0"), None), &client);
        assert_eq!(label, "Checking for updates...");
        assert!(!enabled);

        let mut srv = idle_server(Some("v2.1.0"), None);
        srv.phase = server::Phase::ResolvingLatest;
        let (label, enabled) = version_status_descriptor(&srv, &idle_client("2.0.5"));
        assert_eq!(label, "Checking for updates...");
        assert!(!enabled);
    }

    #[test]
    fn surfaces_client_update_and_download_progress() {
        let mut client = idle_client("2.0.5");
        client.available_version = Some("2.0.6".to_string());
        let (label, enabled) =
            version_status_descriptor(&idle_server(Some("v2.1.0"), Some("v2.1.0")), &client);
        assert_eq!(label, "Update client to v2.0.6");
        assert!(enabled);

        client.phase = updater::Phase::Downloading;
        client.download_percent = Some(42);
        let (label, enabled) =
            version_status_descriptor(&idle_server(Some("v2.1.0"), Some("v2.1.0")), &client);
        assert_eq!(label, "Downloading client v2.0.6... 42%");
        assert!(!enabled);
    }
}

/// Best-effort LAN address: a UDP connect makes the OS pick the outbound
/// interface without sending any packet.
pub fn detect_local_ipv4() -> Ipv4Addr {
    UdpSocket::bind("0.0.0.0:0")
        .and_then(|socket| {
            let _ = socket.connect("8.8.8.8:80");
            socket.local_addr()
        })
        .ok()
        .and_then(|addr| match addr.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
            _ => None,
        })
        .unwrap_or(Ipv4Addr::new(127, 0, 0, 1))
}
