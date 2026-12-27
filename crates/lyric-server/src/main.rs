#![cfg_attr(feature = "no-console", windows_subsystem = "windows")]

mod config;
mod http;
mod song_state;
mod state;
mod static_files;
mod ws;

use std::sync::Arc;

use serde_json::Value;
use tokio::sync::broadcast;

use config::Config;
use lyrics_api::ImageProxy;
use song_state::{Clock, SongState, SystemClock};
use state::AppState;
use static_files::LyricsPage;

use lyrics_core::cache::{CacheNaming, LyricsCache, RomanizationCache, TranslationCache};
use lyrics_core::js;
use lyrics_core::lrc::normalize_line_breaks;
use lyrics_core::lrc_red::LrcRedClient;
use lyrics_core::lrclib::LrclibClient;
use lyrics_core::pipeline::Pipeline;
use lyrics_core::romanization::Romanizer;
use lyrics_core::translation::TranslateClient;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async_main())
}

async fn async_main() -> Result<(), Box<dyn std::error::Error>> {
    let config = Arc::new(Config::from_env());

    // Caches ----------------------------------------------------------------
    let cache_naming = Arc::new(CacheNaming::new());
    let lyrics_cache = Arc::new(LyricsCache::new(
        &config.lyrics_dir,
        config.lyrics_inmemory_max_entries,
        Arc::clone(&cache_naming),
    ));
    lyrics_cache.init().await?;
    let romanization_cache = Arc::new(RomanizationCache::new(
        &config.lyrics_dir,
        config.romanization_inmemory_max_entries,
        Arc::clone(&cache_naming),
    ));
    let translation_cache = Arc::new(TranslationCache::new(
        &config.lyrics_dir,
        config.translation_inmemory_max_entries,
        Arc::clone(&cache_naming),
    ));

    // Providers -------------------------------------------------------------
    let romanizer: Arc<dyn Romanizer> = Arc::new(lyrics_romanization::engine());
    let lrc_red = LrcRedClient::new(config.lrc_red_base_url.clone());
    let lrclib = LrclibClient::new(config.lrclib_base_url.clone());
    let translate = TranslateClient::new(config.translate_base_url.clone());
    let pipeline = Arc::new(Pipeline::new(
        romanizer,
        lrc_red,
        lrclib,
        translate,
        Arc::clone(&lyrics_cache),
        Arc::clone(&romanization_cache),
        Arc::clone(&translation_cache),
    ));

    let (broadcast_tx, _) = broadcast::channel::<String>(512);
    let image_proxy = Arc::new(ImageProxy::new(config.image.clone()));
    image_proxy.spawn_cleanup();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);

    let state = Arc::new(AppState {
        config: Arc::clone(&config),
        pipeline,
        song_state: Arc::new(parking_lot::Mutex::new(SongState::default())),
        broadcast_tx,
        translation_excluded: Arc::new(parking_lot::RwLock::new(Vec::new())),
        image_proxy,
        lyrics_page: Arc::new(LyricsPage::new(&config.public_dir)),
        clock,
        connected_clients: std::sync::atomic::AtomicUsize::new(0),
    });

    let address = format!("{}:{}", config.host, config.port);
    let listener = tokio::net::TcpListener::bind(&address).await?;
    lyrics_core::log::log_block(
        "SERVER",
        "lyrics server ready",
        &[
            ("listening", format!("http://{}:{}/", config.host, config.port)),
            ("smtc", source_description(config.smtc_source.as_deref())),
            ("public", config.public_dir.display().to_string()),
            ("lyrics", config.lyrics_dir.display().to_string()),
            (
                "image",
                format!(
                    "ttl={}ms max={}B entries={} memory={}B",
                    config.image.cache_ttl_ms,
                    config.image.max_size_bytes,
                    config.image.cache_max_entries,
                    config.image.cache_max_memory_bytes
                ),
            ),
            (
                "romanize",
                lyrics_romanization::enabled_features().join(", "),
            ),
            ("cache", "lazy, per-song loading".to_string()),
        ],
    );

    spawn_smtc_pump(Arc::clone(&state), config.smtc_source.clone());

    axum::serve(listener, http::router(state))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

fn source_description(spec: Option<&str>) -> String {
    match spec {
        Some(value) => value.to_string(),
        #[cfg(windows)]
        None => "in-process Windows SMTC".to_string(),
        #[cfg(target_os = "linux")]
        None => "in-process Linux MPRIS (D-Bus)".to_string(),
        #[cfg(target_os = "macos")]
        None => "in-process macOS Now Playing".to_string(),
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        None => "stub (no SMTC on this platform)".to_string(),
    }
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = async {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Reads bridge payloads on a dedicated OS thread and feeds the song state.
fn spawn_smtc_pump(state: Arc<AppState>, source_spec: Option<String>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    std::thread::Builder::new()
        .name("smtc-source".into())
        .spawn(move || {
            let mut attempts: u32 = 0;
            loop {
                let explicit = source_spec.is_some();
                let mut source = lyrics_smtc::create_source(source_spec.as_deref());
                let mut produced: u64 = 0;
                while let Some(payload) = source.next_payload() {
                    produced += 1;
                    if tx.send(payload).is_err() {
                        return;
                    }
                }
                if produced > 0 {
                    attempts = 0;
                }
                // Replay/stub sources are finite; live OS sources restart with
                // the Node bridge's 3s x 2^n backoff (cap 30s).
                if explicit || cfg!(not(any(windows, target_os = "linux", target_os = "macos"))) {
                    return;
                }
                let delay = (3000u64.saturating_mul(2u64.saturating_pow(attempts.min(4)))).min(30_000);
                attempts = attempts.saturating_add(1);
                lyrics_core::log::log_event(
                    "warn",
                    "SMTC",
                    &format!(
                        "SMTC source ended; reconnecting in {}s",
                        delay / 1000
                    ),
                );
                std::thread::sleep(std::time::Duration::from_millis(delay));
            }
        })
        .expect("spawn SMTC thread");

    tokio::spawn(async move {
        let mut activity = SmtcActivity::default();
        while let Some(payload) = rx.recv().await {
            activity.observe(&payload);
            let now = state.clock.now_ms();
            let messages = {
                let mut song_state = state.song_state.lock();
                song_state.on_payload(&payload, now)
            };
            for message in messages {
                state.broadcast(&message);
            }
        }
        lyrics_core::log::log_event("info", "SMTC", "SMTC source ended");
    });
}

/// Human-readable SMTC activity for the console. Logs state transitions and
/// a slow heartbeat so the server visibly works with no client connected.
#[derive(Default)]
struct SmtcActivity {
    last_video_id: Option<String>,
    last_paused: Option<bool>,
    had_session: bool,
    last_status_log: i64,
}

impl SmtcActivity {
    fn observe(&mut self, payload: &Value) {
        if payload.get("error").map(js::js_truthy).unwrap_or(false) {
            // The song-state machine already logs the error itself.
            self.last_status_log = lyrics_core::cache::now_ms();
            return;
        }
        let now = lyrics_core::cache::now_ms();
        let has_session = payload
            .get("hasSession")
            .map(js::js_truthy)
            .unwrap_or(false);
        if !has_session {
            if self.had_session {
                self.had_session = false;
                lyrics_core::log::log_event("warn", "SMTC", "Media session lost");
            } else {
                lyrics_core::log::log_once("SMTC", "No media session; waiting for a player…");
            }
            self.last_status_log = now;
            return;
        }

        let video_id = field_string(payload, "videoId");
        let title = field_string(payload, "title");
        let artist = field_string(payload, "artist");
        let is_paused = payload.get("isPaused").map(js::js_truthy).unwrap_or(false);
        let elapsed = payload
            .get("elapsedSeconds")
            .map(js::js_number)
            .unwrap_or(0.0);
        let duration = payload
            .get("songDuration")
            .map(js::js_number)
            .unwrap_or(0.0);

        let track_changed = self.last_video_id.as_deref() != Some(video_id.as_str())
            || !self.had_session;
        let paused_changed = self.last_paused != Some(is_paused);
        let heartbeat = now - self.last_status_log >= 60_000;

        if track_changed {
            lyrics_core::log::log_event(
                "success",
                "SMTC",
                &format!(
                    "Now playing: \"{title}\" by {artist} [{}] ({})",
                    short_id(&video_id),
                    if is_paused { "paused" } else { "playing" }
                ),
            );
        } else if paused_changed {
            lyrics_core::log::log_event(
                "info",
                "SMTC",
                if is_paused { "Playback paused" } else { "Playback resumed" },
            );
        } else if heartbeat {
            lyrics_core::log::log_debug(
                "SMTC",
                &format!(
                    "Status: \"{title}\" {} / {} ({})",
                    format_time(elapsed),
                    format_time(duration),
                    if is_paused { "paused" } else { "playing" }
                ),
            );
        }
        if track_changed || paused_changed || heartbeat {
            self.last_status_log = now;
        }
        self.last_video_id = Some(video_id);
        self.last_paused = Some(is_paused);
        self.had_session = true;
    }
}

fn field_string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn short_id(video_id: &str) -> &str {
    if video_id.len() > 8 {
        &video_id[..8]
    } else {
        video_id
    }
}

fn format_time(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "--:--".to_string();
    }
    let total = seconds.floor() as u64;
    format!("{:02}:{:02}", total / 60, total % 60)
}

// Kept for the plain-lyrics normalisation used by future modules.
#[allow(dead_code)]
fn normalize_text(text: &str) -> String {
    normalize_line_breaks(text)
}
