//! System tray menu construction, state mirroring, and menu actions.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};

use tauri::{
    menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::TrayIconBuilder,
    AppHandle, Manager,
};
use tauri_plugin_opener::OpenerExt;

use crate::{candidate, hover, server, updater};

pub const TRAY_ID: &str = "main";

/// All tray menu handles in one managed state struct so updates never touch
/// unrelated items or spawn polling threads.
pub struct TrayHandles {
    pub status: MenuItem<tauri::Wry>,
    pub client_update: MenuItem<tauri::Wry>,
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
    let (status_text, status_enabled) = server_status_descriptor(&server::status());
    let status = MenuItem::with_id(
        app,
        "server_status",
        status_text,
        status_enabled,
        None::<&str>,
    )?;
    let (client_text, client_enabled) = client_update_descriptor(&updater::status());
    let client_update = MenuItem::with_id(
        app,
        "client_update",
        client_text,
        client_enabled,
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
        false,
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
    let restart_app = MenuItem::with_id(app, "restart_app", "Restart App", true, None::<&str>)?;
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
            &status,
            &client_update,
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
        items.push(&restart_app);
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
        status,
        client_update,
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
        .on_menu_event(|app, event| handle_menu_event(app, event.id.as_ref()));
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
        "disable_intro" => crate::eval_bool(
            app,
            "window.toggleDisableIntro ? !!window.toggleDisableIntro() : null",
            |app, disabled| {
                if let Some(handles) = app.try_state::<TrayHandles>() {
                    if let Some(disabled) = disabled {
                        let _ = handles.disable_intro.set_checked(disabled);
                    }
                }
            },
        ),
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
        "client_update" => {
            if !updater::has_update() || updater::is_downloading() {
                return;
            }
            updater::spawn_interactive_update(app.clone());
        }
        "restart_app" => app.restart(),
        "server_status" | "restart_server" => {
            let app = app.clone();
            std::thread::spawn(move || crate::restart_server(&app));
        }
        "quit" => app.exit(0),
        _ => {}
    }
}

/// Pushes a client update status change straight into the tray item (zero polling).
pub fn update_client_status(app: &AppHandle, status: &updater::Status) {
    let Some(handles) = app.try_state::<TrayHandles>() else {
        return;
    };
    let (text, enabled) = client_update_descriptor(status);
    let text_changed = handles
        .client_update
        .text()
        .map(|current| current != text)
        .unwrap_or(true);
    let enabled_changed = handles
        .client_update
        .is_enabled()
        .map(|current| current != enabled)
        .unwrap_or(true);
    if text_changed {
        let _ = handles.client_update.set_text(text);
    }
    if enabled_changed {
        let _ = handles.client_update.set_enabled(enabled);
    }
}

pub fn client_update_descriptor(status: &updater::Status) -> (String, bool) {
    let current = if status.current_version.is_empty() {
        env!("CARGO_PKG_VERSION")
    } else {
        status.current_version.as_str()
    };
    match status.phase {
        updater::Phase::Downloading => (
            match (status.available_version.as_deref(), status.download_percent) {
                (Some(ver), Some(pct)) => format!("Downloading client v{ver}... {pct}%"),
                (Some(ver), None) => format!("Downloading client v{ver}..."),
                (None, Some(pct)) => format!("Downloading client update... {pct}%"),
                (None, None) => "Downloading client update...".to_string(),
            },
            false,
        ),
        updater::Phase::Failed => match status.available_version.as_deref() {
            Some(ver) => (format!("Update client to v{ver} (retry)"), true),
            None => (format!("Client v{current}"), false),
        },
        updater::Phase::Idle => match status.available_version.as_deref() {
            Some(ver) => (format!("Update client to v{ver}"), true),
            None => (format!("Client v{current}"), false),
        },
    }
}

/// Pushes a server status update straight into the tray's top item (zero polling).
pub fn update_server_status(app: &AppHandle, status: &server::Status) {
    let Some(handles) = app.try_state::<TrayHandles>() else {
        return;
    };
    let (text, enabled) = server_status_descriptor(status);
    let text_changed = handles
        .status
        .text()
        .map(|current| current != text)
        .unwrap_or(true);
    let enabled_changed = handles
        .status
        .is_enabled()
        .map(|current| current != enabled)
        .unwrap_or(true);
    if text_changed {
        let _ = handles.status.set_text(text);
    }
    if enabled_changed {
        let _ = handles.status.set_enabled(enabled);
    }
    if crate::serverless_mode() {
        let label = crate::serverless_target()
            .map(|url| url.trim_start_matches("http://").to_string())
            .unwrap_or_else(|| format!("{}:{}", detect_local_ipv4(), server::PORT));
        let _ = handles.local_ipv4.set_text(label);
    }
}

/// Syncs page-owned toggle checkmarks (fancy, blur, pause) after a page load
/// so the tray always reflects actual persisted page state.
pub fn sync_page_toggles(app: &AppHandle) {
    let script = r#"(() => {
        const root = document.documentElement;
        const body = document.body;
        return {
            fancy: !(root && root.classList.contains('dev-no-fancy')),
            blur: !(root && root.classList.contains('dev-no-blur')),
            wordSync: window.__isWordSyncEnabled ? !!window.__isWordSyncEnabled() : true,
            albumName: window.__isAlbumNameEnabled ? !!window.__isAlbumNameEnabled() : true,
            disableIntro: window.__isIntroDisabled ? !!window.__isIntroDisabled() : false,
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
        let _ = handles.disable_intro.set_checked(flag("disableIntro", false));
        let _ = handles.pause.set_checked(flag("pause", false));
    });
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

pub fn server_status_descriptor(status: &server::Status) -> (String, bool) {
    if crate::serverless_mode() {
        return match crate::serverless_target() {
            Some(target) => (format!("Serverless: {target}"), false),
            None => ("Serverless: no server found - retry".to_string(), true),
        };
    }

    use server::Phase;

    let installed = status.installed_version.as_deref();
    let latest = status.latest_version.as_deref();

    match status.phase {
        Phase::Idle => match (installed, latest) {
            (Some(installed), Some(latest)) if installed != latest => {
                (format!("Server {installed} - update {latest} ready"), true)
            }
            (Some(installed), _) => (format!("Server {installed}"), false),
            (None, Some(latest)) => (format!("Server {latest} available"), true),
            (None, None) => ("Server version unknown".to_string(), false),
        },
        Phase::ResolvingLatest => ("Checking for server updates...".to_string(), false),
        Phase::Downloading => (
            match (latest, status.download_percent) {
                (Some(latest), Some(percent)) => format!("Downloading server {latest}... {percent}%"),
                (Some(latest), None) => format!("Downloading server {latest}..."),
                (None, Some(percent)) => format!("Downloading server... {percent}%"),
                (None, None) => "Downloading server...".to_string(),
            },
            false,
        ),
        Phase::Installing => (
            latest
                .map(|latest| format!("Installing server {latest}..."))
                .unwrap_or_else(|| "Installing server...".to_string()),
            false,
        ),
        Phase::Failed => (
            installed
                .map(|installed| format!("Server {installed} - retry download"))
                .unwrap_or_else(|| "Retry server download".to_string()),
            true,
        ),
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
