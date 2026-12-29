//! macOS Now Playing media source.
//!
//! Uses a hybrid strategy so macOS works out of the box on macOS 15.4+ where
//! Apple restricted direct `MediaRemote.framework` access:
//! 1. If `media-control` (Homebrew) is installed, reads universal Now Playing
//!    (browsers, YouTube Music, Tidal, Spotify, Apple Music, etc.).
//! 2. Otherwise falls back to a lightweight JXA (`osascript -l JavaScript`)
//!    query against already-running Spotify / Apple Music processes (never
//!    launches closed apps).

use std::path::PathBuf;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use crate::{
    cover_aspect_ratio, detect_mime, is_active_status, is_browser_session,
    is_definitely_not_music, is_music_eligible_session, now_ms, prefer_previous_session,
    select_best_session, stable_video_id, MediaPlaybackType, MediaSource, PlaybackStatus,
    SessionSnapshot, SmtcPayload,
};

const PLAYING_POLL_INTERVAL: Duration = Duration::from_millis(500);
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(1200);
const SESSION_GRACE: Duration = Duration::from_secs(2);

/// JXA script that inspects Spotify and Apple Music only when already running.
/// Returns a JSON array of player objects.
const JXA_POLL_SCRIPT: &str = r#"
function queryApp(name, bundleId, durationDivisor, hasArtworkUrl) {
    try {
        var app = Application(name);
        if (!app.running()) return null;
        var state = String(app.playerState());
        if (state !== "playing" && state !== "paused") return null;
        var track = app.currentTrack;
        var title = String(track.name() || "");
        var artist = String(track.artist() || "");
        if (!title || !artist) return null;
        var album = "";
        try { album = String(track.album() || ""); } catch (e) {}
        var duration = 0;
        try { duration = Number(track.duration() || 0) / durationDivisor; } catch (e) {}
        var elapsed = 0;
        try { elapsed = Number(app.playerPosition() || 0); } catch (e) {}
        var artworkUrl = null;
        if (hasArtworkUrl) {
            try {
                var u = String(track.artworkUrl() || "");
                if (u) artworkUrl = u;
            } catch (e) {}
        }
        return {
            sourceApp: bundleId,
            title: title,
            artist: artist,
            album: album,
            duration: duration,
            elapsed: elapsed,
            playing: state === "playing",
            artworkUrl: artworkUrl
        };
    } catch (e) {
        return null;
    }
}
var out = [];
var spotify = queryApp("Spotify", "com.spotify.client", 1000.0, true);
if (spotify) out.push(spotify);
var music = queryApp("Music", "com.apple.Music", 1.0, false);
if (music) out.push(music);
var swinsian = queryApp("Swinsian", "com.swinsian.Swinsian", 1.0, false);
if (swinsian) out.push(swinsian);
JSON.stringify(out);
"#;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MediaControlPayload {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    artist: Option<String>,
    #[serde(default)]
    album: Option<String>,
    #[serde(default)]
    duration: Option<f64>,
    #[serde(default)]
    elapsed_time: Option<f64>,
    #[serde(default)]
    playing: Option<bool>,
    #[serde(default)]
    bundle_identifier: Option<String>,
    #[serde(default)]
    artwork_data: Option<String>,
    #[serde(default)]
    artwork_mime_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JxaPlayerPayload {
    source_app: String,
    title: String,
    artist: String,
    #[serde(default)]
    album: String,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    elapsed: f64,
    #[serde(default)]
    playing: bool,
    #[serde(default)]
    artwork_url: Option<String>,
}

struct MacCandidate {
    snapshot: SessionSnapshot,
    elapsed_seconds: f64,
    image_src: Option<String>,
}

pub struct MacosMediaSource {
    media_control_bin: Option<PathBuf>,
    next_wake: Option<Instant>,
    previous: Option<SessionSnapshot>,
    last_payload: Option<(Value, Instant)>,
}

impl Default for MacosMediaSource {
    fn default() -> Self {
        Self::new()
    }
}

impl MacosMediaSource {
    pub fn new() -> Self {
        Self {
            media_control_bin: find_media_control(),
            next_wake: None,
            previous: None,
            last_payload: None,
        }
    }

    fn wait_for_next_poll(&mut self) {
        if let Some(deadline) = self.next_wake.take() {
            let now = Instant::now();
            if deadline > now {
                thread::sleep(deadline - now);
            }
        }
    }

    fn poll_once(&mut self) -> Value {
        let sampled_at = now_ms();
        let candidates = self.collect_candidates();

        if candidates.is_empty() {
            self.previous = None;
            self.next_wake = Some(Instant::now() + IDLE_POLL_INTERVAL);
            return self.no_session_or_grace("no_sessions", sampled_at);
        }

        let snapshots: Vec<SessionSnapshot> =
            candidates.iter().map(|c| c.snapshot.clone()).collect();
        let best = select_best_session(&snapshots);
        let chosen_index = prefer_previous_session(&snapshots, best, self.previous.as_ref());

        let Some(index) = chosen_index else {
            self.previous = None;
            self.next_wake = Some(Instant::now() + IDLE_POLL_INTERVAL);
            return self.no_session_or_grace("no_music_session", sampled_at);
        };

        let chosen = &candidates[index];
        self.previous = Some(chosen.snapshot.clone());

        let is_playing = is_active_status(chosen.snapshot.playback_status);
        let interval = if is_playing {
            PLAYING_POLL_INTERVAL
        } else {
            IDLE_POLL_INTERVAL
        };
        self.next_wake = Some(Instant::now() + interval);

        let video_id = stable_video_id(
            &chosen.snapshot.title,
            &chosen.snapshot.artist,
            &chosen.snapshot.album,
            &chosen.snapshot.source_app,
        );
        let payload = SmtcPayload {
            has_session: true,
            no_session_reason: None,
            is_music_eligible: is_music_eligible_session(&chosen.snapshot)
                || !is_definitely_not_music(&chosen.snapshot),
            video_id: Some(video_id),
            title: Some(chosen.snapshot.title.clone()),
            artist: Some(chosen.snapshot.artist.clone()),
            album: (!chosen.snapshot.album.is_empty()).then(|| chosen.snapshot.album.clone()),
            elapsed_seconds: chosen.elapsed_seconds,
            song_duration: chosen.snapshot.duration_seconds,
            is_paused: !is_playing,
            image_src: chosen.image_src.clone(),
            source_app_user_model_id: Some(chosen.snapshot.source_app.clone()),
            sampled_at_ms: sampled_at,
            error: None,
        }
        .to_value();

        self.last_payload = Some((payload.clone(), Instant::now()));
        payload
    }

    fn collect_candidates(&self) -> Vec<MacCandidate> {
        if let Some(bin) = &self.media_control_bin {
            if let Ok(output) = Command::new(bin).arg("get").output() {
                if output.status.success() {
                    let stdout = String::from_utf8_lossy(&output.stdout);
                    if let Some(candidate) = parse_media_control_json(&stdout) {
                        return vec![candidate];
                    }
                }
            }
        }

        if let Ok(output) = Command::new("/usr/bin/osascript")
            .args(["-l", "JavaScript", "-e", JXA_POLL_SCRIPT])
            .output()
        {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                return parse_jxa_json(&stdout);
            }
        }

        Vec::new()
    }

    fn no_session_or_grace(&mut self, reason: &str, sampled_at_ms: i64) -> Value {
        if let Some((payload, saved_at)) = &self.last_payload {
            if saved_at.elapsed() < SESSION_GRACE {
                return payload.clone();
            }
        }
        self.last_payload = None;
        SmtcPayload::no_session(reason, sampled_at_ms).to_value()
    }
}

impl MediaSource for MacosMediaSource {
    fn next_payload(&mut self) -> Option<Value> {
        self.wait_for_next_poll();
        Some(self.poll_once())
    }
}

fn find_media_control() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("/opt/homebrew/bin/media-control"),
        PathBuf::from("/usr/local/bin/media-control"),
    ];
    for path in candidates {
        if path.is_file() {
            return Some(path);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("media-control");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn parse_media_control_json(raw: &str) -> Option<MacCandidate> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return None;
    }
    let parsed: MediaControlPayload = serde_json::from_str(trimmed).ok()?;
    let title = parsed.title?.trim().to_string();
    let artist = parsed.artist.unwrap_or_default().trim().to_string();
    if title.is_empty() || artist.is_empty() {
        return None;
    }
    let album = parsed.album.unwrap_or_default().trim().to_string();
    let source_app = parsed
        .bundle_identifier
        .unwrap_or_else(|| "macos.nowplaying".to_string());
    let duration = parsed
        .duration
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or(0.0);
    let mut elapsed = parsed
        .elapsed_time
        .filter(|e| e.is_finite() && *e >= 0.0)
        .unwrap_or(0.0);
    if duration > 0.0 {
        elapsed = elapsed.min(duration);
    }
    let playback_status = if parsed.playing.unwrap_or(false) {
        PlaybackStatus::Playing
    } else {
        PlaybackStatus::Paused
    };

    let (image_src, has_thumbnail, thumbnail_aspect_ratio) =
        decode_base64_artwork(parsed.artwork_data.as_deref(), parsed.artwork_mime_type.as_deref());

    let is_browser = is_browser_session(&source_app.to_lowercase());
    let media_playback_type = if is_browser {
        None
    } else {
        Some(MediaPlaybackType::Music)
    };

    Some(MacCandidate {
        snapshot: SessionSnapshot {
            source_app,
            title,
            artist,
            album,
            playback_status,
            media_playback_type,
            session_playback_type: media_playback_type,
            duration_seconds: duration,
            has_thumbnail,
            thumbnail_aspect_ratio,
            ..Default::default()
        },
        elapsed_seconds: elapsed,
        image_src,
    })
}

fn decode_base64_artwork(
    b64: Option<&str>,
    mime_hint: Option<&str>,
) -> (Option<String>, bool, Option<f64>) {
    use base64::Engine as _;

    let Some(b64) = b64.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, false, None);
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) else {
        return (None, false, None);
    };
    if bytes.is_empty() {
        return (None, false, None);
    }
    let ratio = cover_aspect_ratio(&bytes);
    let mime = mime_hint
        .map(str::trim)
        .filter(|m| m.starts_with("image/"))
        .unwrap_or_else(|| detect_mime(&bytes));
    let data_url = format!("data:{mime};base64,{b64}");
    (Some(data_url), true, ratio)
}

fn parse_jxa_json(raw: &str) -> Vec<MacCandidate> {
    let Ok(items) = serde_json::from_str::<Vec<JxaPlayerPayload>>(raw.trim()) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| {
            let title = item.title.trim().to_string();
            let artist = item.artist.trim().to_string();
            if title.is_empty() || artist.is_empty() {
                return None;
            }
            let duration = if item.duration.is_finite() && item.duration > 0.0 {
                item.duration
            } else {
                0.0
            };
            let mut elapsed = if item.elapsed.is_finite() && item.elapsed >= 0.0 {
                item.elapsed
            } else {
                0.0
            };
            if duration > 0.0 {
                elapsed = elapsed.min(duration);
            }
            let image_src = item
                .artwork_url
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty());
            let has_thumbnail = image_src.is_some();
            Some(MacCandidate {
                snapshot: SessionSnapshot {
                    source_app: item.source_app,
                    title,
                    artist,
                    album: item.album.trim().to_string(),
                    playback_status: if item.playing {
                        PlaybackStatus::Playing
                    } else {
                        PlaybackStatus::Paused
                    },
                    media_playback_type: Some(MediaPlaybackType::Music),
                    session_playback_type: Some(MediaPlaybackType::Music),
                    duration_seconds: duration,
                    has_thumbnail,
                    ..Default::default()
                },
                elapsed_seconds: elapsed,
                image_src,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_media_control_payload() {
        let json = r#"{
            "title": "Nights",
            "artist": "Frank Ocean",
            "album": "Blonde",
            "duration": 307.1,
            "elapsedTime": 42.5,
            "playing": true,
            "bundleIdentifier": "com.spotify.client"
        }"#;
        let c = parse_media_control_json(json).expect("should parse");
        assert_eq!(c.snapshot.title, "Nights");
        assert_eq!(c.snapshot.artist, "Frank Ocean");
        assert_eq!(c.snapshot.playback_status, PlaybackStatus::Playing);
        assert_eq!(c.elapsed_seconds, 42.5);
    }

    #[test]
    fn parses_jxa_players() {
        let json = r#"[{
            "sourceApp": "com.apple.Music",
            "title": "Blinding Lights",
            "artist": "The Weeknd",
            "album": "After Hours",
            "duration": 200.0,
            "elapsed": 12.0,
            "playing": false,
            "artworkUrl": null
        }]"#;
        let list = parse_jxa_json(json);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].snapshot.source_app, "com.apple.Music");
        assert_eq!(list[0].snapshot.playback_status, PlaybackStatus::Paused);
    }
}
