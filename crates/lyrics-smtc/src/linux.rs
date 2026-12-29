//! Linux MPRIS media source over the D-Bus session bus.
//!
//! Uses pure-Rust `zbus` (no `libdbus` C dependency) to discover active
//! `org.mpris.MediaPlayer2.*` players, apply the same session ranking and
//! hysteresis as the Windows SMTC backend, and emit `SmtcPayload` JSON.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::Value;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedValue, Value as ZValue};

use crate::{
    cover_aspect_ratio, detect_mime, is_active_status, is_browser_session,
    is_definitely_not_music, is_music_eligible_session, now_ms, prefer_previous_session,
    select_best_session, stable_video_id, MediaPlaybackType, MediaSource, PlaybackStatus,
    SessionSnapshot, SmtcPayload, STALE_PLAYING_MS,
};

const PLAYING_POLL_INTERVAL: Duration = Duration::from_millis(250);
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(1000);
const SESSION_GRACE: Duration = Duration::from_secs(2);
const ART_CACHE_CAPACITY: usize = 64;
const MAX_LOCAL_ART_BYTES: usize = 8 * 1024 * 1024;
const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";

struct BoundedCache<K, V> {
    map: HashMap<K, V>,
    order: VecDeque<K>,
    capacity: usize,
}

impl<K: Eq + Hash + Clone, V> BoundedCache<K, V> {
    fn new(capacity: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            capacity,
        }
    }

    fn get(&mut self, key: &K) -> Option<&V> {
        if self.map.contains_key(key) {
            if let Some(pos) = self.order.iter().position(|entry| entry == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key.clone());
        }
        self.map.get(key)
    }

    fn insert(&mut self, key: K, value: V) {
        if self.map.insert(key.clone(), value).is_none() {
            self.order.push_back(key);
            while self.order.len() > self.capacity {
                if let Some(oldest) = self.order.pop_front() {
                    self.map.remove(&oldest);
                }
            }
        }
    }
}

#[derive(Clone)]
struct CachedArt {
    data_url: String,
    aspect_ratio: Option<f64>,
}

struct TimelineTracker {
    track_key: String,
    last_position_us: i64,
    last_changed_ms: i64,
}

struct PlayerCandidate {
    snapshot: SessionSnapshot,
    elapsed_seconds: f64,
    image_src: Option<String>,
}

pub struct LinuxMediaSource {
    connection: Option<Connection>,
    next_wake: Option<Instant>,
    art_cache: BoundedCache<String, CachedArt>,
    timelines: HashMap<String, TimelineTracker>,
    previous: Option<SessionSnapshot>,
    last_payload: Option<(Value, Instant)>,
}

impl Default for LinuxMediaSource {
    fn default() -> Self {
        Self::new()
    }
}

impl LinuxMediaSource {
    pub fn new() -> Self {
        Self {
            connection: None,
            next_wake: None,
            art_cache: BoundedCache::new(ART_CACHE_CAPACITY),
            timelines: HashMap::new(),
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

    fn ensure_connection(&mut self) -> Result<&Connection, String> {
        if self.connection.is_none() {
            let conn = Connection::session()
                .map_err(|error| format!("D-Bus session bus unavailable: {error}"))?;
            self.connection = Some(conn);
        }
        Ok(self.connection.as_ref().expect("connection initialized"))
    }

    fn poll_once(&mut self) -> Value {
        let sampled_at = now_ms();
        let conn = match self.ensure_connection() {
            Ok(conn) => conn.clone(),
            Err(_) => {
                self.next_wake = Some(Instant::now() + IDLE_POLL_INTERVAL);
                return self.no_session_or_grace("no_session_bus", sampled_at);
            }
        };

        let names = match list_mpris_players(&conn) {
            Ok(names) => names,
            Err(_) => {
                // Drop stale connection so the next poll reconnects cleanly.
                self.connection = None;
                self.next_wake = Some(Instant::now() + IDLE_POLL_INTERVAL);
                return self.no_session_or_grace("dbus_error", sampled_at);
            }
        };

        if names.is_empty() {
            self.timelines.clear();
            self.previous = None;
            self.next_wake = Some(Instant::now() + IDLE_POLL_INTERVAL);
            return self.no_session_or_grace("no_sessions", sampled_at);
        }

        let mut candidates = Vec::with_capacity(names.len());
        let mut active_buses = Vec::with_capacity(names.len());
        for bus_name in names {
            if let Some(candidate) = self.read_player(&conn, &bus_name, sampled_at) {
                active_buses.push(bus_name);
                candidates.push(candidate);
            }
        }
        self.timelines
            .retain(|bus, _| active_buses.iter().any(|active| active == bus));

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

    fn no_session_or_grace(&mut self, reason: &str, sampled_at_ms: i64) -> Value {
        if let Some((payload, saved_at)) = &self.last_payload {
            if saved_at.elapsed() < SESSION_GRACE {
                return payload.clone();
            }
        }
        self.last_payload = None;
        SmtcPayload::no_session(reason, sampled_at_ms).to_value()
    }

    fn read_player(
        &mut self,
        conn: &Connection,
        bus_name: &str,
        sampled_at_ms: i64,
    ) -> Option<PlayerCandidate> {
        let proxy = Proxy::new(
            conn,
            bus_name,
            "/org/mpris/MediaPlayer2",
            "org.freedesktop.DBus.Properties",
        )
        .ok()?;
        let props: HashMap<String, OwnedValue> = proxy
            .call("GetAll", &("org.mpris.MediaPlayer2.Player",))
            .ok()?;

        let playback_status = props
            .get("PlaybackStatus")
            .and_then(|v| value_as_str(v))
            .map(parse_mpris_status)
            .unwrap_or(PlaybackStatus::Unknown);

        let position_us = props
            .get("Position")
            .and_then(|v| value_as_i64(v))
            .or_else(|| {
                proxy
                    .call::<_, _, OwnedValue>("Get", &("org.mpris.MediaPlayer2.Player", "Position"))
                    .ok()
                    .and_then(|v| value_as_i64(&v))
            })
            .unwrap_or(0)
            .max(0);
        let rate = props
            .get("Rate")
            .and_then(|v| value_as_f64(v))
            .filter(|r| r.is_finite() && *r > 0.0)
            .unwrap_or(1.0);

        let metadata = props
            .get("Metadata")
            .map(extract_metadata)
            .unwrap_or_default();

        let source_app = bus_name_to_source_app(bus_name);
        let is_browser = is_browser_session(&source_app.to_lowercase());

        let (image_src, has_thumbnail, thumbnail_aspect_ratio) =
            self.resolve_artwork(metadata.art_url.as_deref());

        let track_key = format!(
            "{}\n{}\n{}",
            metadata.title, metadata.artist, metadata.album
        );
        let timeline_stale =
            self.update_timeline_stale(bus_name, &track_key, position_us, playback_status, sampled_at_ms);

        let mut elapsed_seconds = position_us as f64 / 1_000_000.0;
        if playback_status == PlaybackStatus::Playing && !timeline_stale {
            // MPRIS Position is queried live, so only clamp against duration.
            let _ = rate;
        }
        if metadata.duration_seconds > 0.0 {
            elapsed_seconds = elapsed_seconds.min(metadata.duration_seconds);
        }

        let media_playback_type = if is_browser {
            None
        } else {
            Some(MediaPlaybackType::Music)
        };

        let snapshot = SessionSnapshot {
            source_app,
            title: metadata.title,
            artist: metadata.artist,
            album: metadata.album,
            album_artist: metadata.album_artist,
            album_track_count: metadata.track_number,
            playback_status,
            media_playback_type,
            session_playback_type: media_playback_type,
            duration_seconds: metadata.duration_seconds,
            has_thumbnail,
            thumbnail_aspect_ratio,
            timeline_stale,
        };

        Some(PlayerCandidate {
            snapshot,
            elapsed_seconds: elapsed_seconds.max(0.0),
            image_src,
        })
    }

    fn update_timeline_stale(
        &mut self,
        bus_name: &str,
        track_key: &str,
        position_us: i64,
        status: PlaybackStatus,
        now_ms: i64,
    ) -> bool {
        if !is_active_status(status) {
            self.timelines.remove(bus_name);
            return false;
        }
        match self.timelines.get_mut(bus_name) {
            Some(tracker) if tracker.track_key == track_key => {
                if tracker.last_position_us != position_us {
                    tracker.last_position_us = position_us;
                    tracker.last_changed_ms = now_ms;
                    false
                } else {
                    now_ms.saturating_sub(tracker.last_changed_ms) >= STALE_PLAYING_MS
                }
            }
            _ => {
                self.timelines.insert(
                    bus_name.to_string(),
                    TimelineTracker {
                        track_key: track_key.to_string(),
                        last_position_us: position_us,
                        last_changed_ms: now_ms,
                    },
                );
                false
            }
        }
    }

    fn resolve_artwork(&mut self, art_url: Option<&str>) -> (Option<String>, bool, Option<f64>) {
        let Some(art_url) = art_url.map(str::trim).filter(|u| !u.is_empty()) else {
            return (None, false, None);
        };

        if art_url.starts_with("http://") || art_url.starts_with("https://") {
            return (Some(art_url.to_string()), true, None);
        }

        if art_url.starts_with("file://") {
            if let Some(cached) = self.art_cache.get(&art_url.to_string()) {
                return (
                    Some(cached.data_url.clone()),
                    true,
                    cached.aspect_ratio,
                );
            }
            if let Ok(parsed) = url::Url::parse(art_url) {
                if let Ok(path) = parsed.to_file_path() {
                    if let Ok(meta) = std::fs::metadata(&path) {
                        if meta.len() > 0 && meta.len() <= MAX_LOCAL_ART_BYTES as u64 {
                            if let Ok(bytes) = std::fs::read(&path) {
                                let aspect_ratio = cover_aspect_ratio(&bytes);
                                let mime = detect_mime(&bytes);
                                let encoded =
                                    base64::engine::general_purpose::STANDARD.encode(&bytes);
                                let data_url = format!("data:{mime};base64,{encoded}");
                                self.art_cache.insert(
                                    art_url.to_string(),
                                    CachedArt {
                                        data_url: data_url.clone(),
                                        aspect_ratio,
                                    },
                                );
                                return (Some(data_url), true, aspect_ratio);
                            }
                        }
                    }
                }
            }
        }

        (None, false, None)
    }
}

impl MediaSource for LinuxMediaSource {
    fn next_payload(&mut self) -> Option<Value> {
        self.wait_for_next_poll();
        Some(self.poll_once())
    }
}

fn list_mpris_players(conn: &Connection) -> Result<Vec<String>, zbus::Error> {
    let proxy = Proxy::new(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )?;
    let names: Vec<String> = proxy.call("ListNames", &())?;
    Ok(names
        .into_iter()
        .filter(|name| name.starts_with(MPRIS_PREFIX))
        .collect())
}

pub(crate) fn bus_name_to_source_app(bus_name: &str) -> String {
    let suffix = bus_name.strip_prefix(MPRIS_PREFIX).unwrap_or(bus_name);
    // Strip `.instance1234` suffix used by Chromium/Firefox/Electron players.
    let base = suffix.split(".instance").next().unwrap_or(suffix);
    base.to_string()
}

pub(crate) fn parse_mpris_status(raw: &str) -> PlaybackStatus {
    match raw.trim().to_ascii_lowercase().as_str() {
        "playing" => PlaybackStatus::Playing,
        "paused" => PlaybackStatus::Paused,
        "stopped" => PlaybackStatus::Stopped,
        _ => PlaybackStatus::Unknown,
    }
}

#[derive(Default)]
struct MprisMetadata {
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    track_number: i32,
    duration_seconds: f64,
    art_url: Option<String>,
}

fn extract_metadata(value: &OwnedValue) -> MprisMetadata {
    let mut out = MprisMetadata::default();
    let ZValue::Dict(dict) = &**value else {
        return out;
    };
    for (k, v) in dict.iter() {
        let Some(key) = zvalue_as_str(k) else {
            continue;
        };
        match key {
            "xesam:title" => {
                if let Some(s) = zvalue_as_str(v) {
                    out.title = s.trim().to_string();
                }
            }
            "xesam:artist" => {
                out.artist = zvalue_as_string_list(v).join(", ");
            }
            "xesam:album" => {
                if let Some(s) = zvalue_as_str(v) {
                    out.album = s.trim().to_string();
                }
            }
            "xesam:albumArtist" => {
                out.album_artist = zvalue_as_string_list(v).join(", ");
            }
            "xesam:trackNumber" => {
                if let Some(n) = zvalue_as_i64(v) {
                    out.track_number = n.clamp(0, i32::MAX as i64) as i32;
                }
            }
            "mpris:length" => {
                if let Some(us) = zvalue_as_i64(v) {
                    if us > 0 {
                        out.duration_seconds = us as f64 / 1_000_000.0;
                    }
                }
            }
            "mpris:artUrl" => {
                if let Some(s) = zvalue_as_str(v) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        out.art_url = Some(trimmed.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    out
}

fn value_as_str(v: &OwnedValue) -> Option<&str> {
    zvalue_as_str(&**v)
}

fn zvalue_as_str<'a>(v: &'a ZValue<'a>) -> Option<&'a str> {
    match v {
        ZValue::Str(s) => Some(s.as_str()),
        ZValue::Value(inner) => zvalue_as_str(inner),
        _ => None,
    }
}

fn zvalue_as_string_list(v: &ZValue<'_>) -> Vec<String> {
    match v {
        ZValue::Str(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Vec::new()
            } else {
                vec![trimmed.to_string()]
            }
        }
        ZValue::Array(arr) => arr
            .iter()
            .filter_map(|item| zvalue_as_str(item))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect(),
        ZValue::Value(inner) => zvalue_as_string_list(inner),
        _ => Vec::new(),
    }
}

fn value_as_i64(v: &OwnedValue) -> Option<i64> {
    zvalue_as_i64(&**v)
}

fn zvalue_as_i64(v: &ZValue<'_>) -> Option<i64> {
    match v {
        ZValue::I64(n) => Some(*n),
        ZValue::U64(n) => i64::try_from(*n).ok(),
        ZValue::I32(n) => Some(*n as i64),
        ZValue::U32(n) => Some(*n as i64),
        ZValue::I16(n) => Some(*n as i64),
        ZValue::U16(n) => Some(*n as i64),
        ZValue::F64(f) if f.is_finite() => Some(*f as i64),
        ZValue::Value(inner) => zvalue_as_i64(inner),
        _ => None,
    }
}

fn value_as_f64(v: &OwnedValue) -> Option<f64> {
    match &**v {
        ZValue::F64(f) => Some(*f),
        ZValue::I64(n) => Some(*n as f64),
        ZValue::U64(n) => Some(*n as f64),
        ZValue::Value(inner) => match inner.as_ref() {
            ZValue::F64(f) => Some(*f),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bus_name_strips_mpris_prefix_and_instance_suffix() {
        assert_eq!(
            bus_name_to_source_app("org.mpris.MediaPlayer2.spotify"),
            "spotify"
        );
        assert_eq!(
            bus_name_to_source_app("org.mpris.MediaPlayer2.chromium.instance12345"),
            "chromium"
        );
        assert_eq!(
            bus_name_to_source_app("org.mpris.MediaPlayer2.firefox.instance_1_2"),
            "firefox"
        );
    }

    #[test]
    fn mpris_status_maps_all_known_states() {
        assert_eq!(parse_mpris_status("Playing"), PlaybackStatus::Playing);
        assert_eq!(parse_mpris_status("Paused"), PlaybackStatus::Paused);
        assert_eq!(parse_mpris_status("Stopped"), PlaybackStatus::Stopped);
        assert_eq!(parse_mpris_status("other"), PlaybackStatus::Unknown);
    }

    fn fake_png_bytes(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; 24];
        bytes[..8].copy_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        bytes[16..20].copy_from_slice(&width.to_be_bytes());
        bytes[20..24].copy_from_slice(&height.to_be_bytes());
        bytes
    }

    struct MockMprisPlayer {
        status: String,
        position_us: i64,
        title: String,
        artists: Vec<String>,
        album: String,
        length_us: u64,
        art_url: String,
    }

    #[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
    impl MockMprisPlayer {
        #[zbus(property)]
        fn playback_status(&self) -> &str {
            &self.status
        }

        #[zbus(property)]
        fn position(&self) -> i64 {
            self.position_us
        }

        #[zbus(property)]
        fn rate(&self) -> f64 {
            1.0
        }

        #[zbus(property)]
        fn metadata(&self) -> HashMap<String, OwnedValue> {
            let mut map = HashMap::new();
            map.insert(
                "xesam:title".to_string(),
                OwnedValue::from(zbus::zvariant::Str::from(self.title.clone())),
            );
            map.insert(
                "xesam:artist".to_string(),
                OwnedValue::try_from(ZValue::from(self.artists.clone())).unwrap(),
            );
            if !self.album.is_empty() {
                map.insert(
                    "xesam:album".to_string(),
                    OwnedValue::from(zbus::zvariant::Str::from(self.album.clone())),
                );
            }
            map.insert("mpris:length".to_string(), OwnedValue::from(self.length_us));
            if !self.art_url.is_empty() {
                map.insert(
                    "mpris:artUrl".to_string(),
                    OwnedValue::from(zbus::zvariant::Str::from(self.art_url.clone())),
                );
            }
            map
        }
    }

    #[test]
    #[ignore = "requires a D-Bus session bus (run via dbus-run-session)"]
    fn live_dbus_mpris_multi_player_selection_and_video_filtering() {
        let dir = std::env::temp_dir().join(format!("fl-mpris-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let square_art = dir.join("square.png");
        let wide_art = dir.join("wide.png");
        std::fs::write(&square_art, fake_png_bytes(300, 300)).unwrap();
        std::fs::write(&wide_art, fake_png_bytes(1280, 720)).unwrap();

        let square_url = url::Url::from_file_path(&square_art).unwrap().to_string();
        let wide_url = url::Url::from_file_path(&wide_art).unwrap().to_string();

        // 1. Spotify playing + VLC paused -> Spotify wins.
        let spotify = zbus::blocking::connection::Builder::session()
            .unwrap()
            .name("org.mpris.MediaPlayer2.spotify")
            .unwrap()
            .serve_at(
                "/org/mpris/MediaPlayer2",
                MockMprisPlayer {
                    status: "Playing".into(),
                    position_us: 42_500_000,
                    title: "Nights".into(),
                    artists: vec!["Frank Ocean".into()],
                    album: "Blonde".into(),
                    length_us: 307_000_000,
                    art_url: "https://i.scdn.co/image/test".into(),
                },
            )
            .unwrap()
            .build()
            .unwrap();

        let vlc = zbus::blocking::connection::Builder::session()
            .unwrap()
            .name("org.mpris.MediaPlayer2.vlc")
            .unwrap()
            .serve_at(
                "/org/mpris/MediaPlayer2",
                MockMprisPlayer {
                    status: "Paused".into(),
                    position_us: 10_000_000,
                    title: "Paused Song".into(),
                    artists: vec!["Someone".into()],
                    album: "Album".into(),
                    length_us: 180_000_000,
                    art_url: String::new(),
                },
            )
            .unwrap()
            .build()
            .unwrap();

        let mut source = LinuxMediaSource::new();
        let payload = source.next_payload().expect("payload");
        assert_eq!(payload["hasSession"], true);
        assert_eq!(payload["title"], "Nights");
        assert_eq!(payload["artist"], "Frank Ocean");
        assert_eq!(payload["album"], "Blonde");
        assert_eq!(payload["isPaused"], false);
        assert_eq!(payload["sourceAppUserModelId"], "spotify");
        assert_eq!(payload["elapsedSeconds"], 42.5);
        assert_eq!(payload["songDuration"], 307.0);
        assert_eq!(payload["imageSrc"], "https://i.scdn.co/image/test");
        assert_eq!(payload["videoId"].as_str().unwrap().len(), 40);

        drop(spotify);
        drop(vlc);

        // 2. Firefox YouTube Music with local square PNG -> accepted & base64-encoded.
        let firefox = zbus::blocking::connection::Builder::session()
            .unwrap()
            .name("org.mpris.MediaPlayer2.firefox.instance42")
            .unwrap()
            .serve_at(
                "/org/mpris/MediaPlayer2",
                MockMprisPlayer {
                    status: "Playing".into(),
                    position_us: 15_000_000,
                    title: "Pink + White".into(),
                    artists: vec!["Frank Ocean".into()],
                    album: "Blonde".into(),
                    length_us: 184_000_000,
                    art_url: square_url,
                },
            )
            .unwrap()
            .build()
            .unwrap();

        let mut source2 = LinuxMediaSource::new();
        let payload2 = source2.next_payload().expect("payload2");
        assert_eq!(payload2["hasSession"], true);
        assert_eq!(payload2["title"], "Pink + White");
        assert_eq!(payload2["sourceAppUserModelId"], "firefox");
        assert!(payload2["imageSrc"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,"));

        drop(firefox);

        // 3. Chromium playing a 16:9 YouTube video -> rejected as non-music.
        let chromium = zbus::blocking::connection::Builder::session()
            .unwrap()
            .name("org.mpris.MediaPlayer2.chromium.instance99")
            .unwrap()
            .serve_at(
                "/org/mpris/MediaPlayer2",
                MockMprisPlayer {
                    status: "Playing".into(),
                    position_us: 30_000_000,
                    title: "How Rust Works".into(),
                    artists: vec!["Tech Channel".into()],
                    album: String::new(),
                    length_us: 600_000_000,
                    art_url: wide_url,
                },
            )
            .unwrap()
            .build()
            .unwrap();

        let mut source3 = LinuxMediaSource::new();
        let payload3 = source3.next_payload().expect("payload3");
        assert_eq!(payload3["hasSession"], false);
        assert_eq!(payload3["noSessionReason"], "no_music_session");

        drop(chromium);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
