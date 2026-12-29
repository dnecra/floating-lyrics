//! SMTC media source abstraction.
//!
//! The Node/C# split (a helper executable printing NDJSON) collapses into one
//! process: the Windows implementation reads SMTC directly on a dedicated
//! thread, while replay/mock sources make the whole server testable anywhere.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(windows)]
pub mod windows;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;

/// Payload printed by the C# bridge, in the same camelCase schema.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmtcPayload {
    pub has_session: bool,
    pub no_session_reason: Option<String>,
    pub is_music_eligible: bool,
    pub video_id: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub elapsed_seconds: f64,
    pub song_duration: f64,
    pub is_paused: bool,
    pub image_src: Option<String>,
    pub source_app_user_model_id: Option<String>,
    pub sampled_at_ms: i64,
    pub error: Option<String>,
}

impl SmtcPayload {
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            error: Some(message.into()),
            ..Default::default()
        }
    }

    pub fn no_session(reason: &str, sampled_at_ms: i64) -> Self {
        Self {
            has_session: false,
            no_session_reason: Some(reason.to_string()),
            sampled_at_ms,
            ..Default::default()
        }
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// A source of bridge payloads. `next_payload` blocks until a payload is
/// available and returns `None` when the source has ended.
pub trait MediaSource: Send {
    fn next_payload(&mut self) -> Option<Value>;
}

/// Replays a recorded NDJSON stream (the C# helper's stdout).
pub struct ReplaySource {
    lines: std::collections::VecDeque<String>,
}

impl ReplaySource {
    pub fn from_ndjson(text: &str) -> Self {
        Self {
            lines: text.lines().map(|line| line.to_string()).collect(),
        }
    }

    pub fn from_file(path: &std::path::Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Ok(Self::from_ndjson(&text))
    }
}

impl MediaSource for ReplaySource {
    fn next_payload(&mut self) -> Option<Value> {
        while let Some(line) = self.lines.pop_front() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(value) => return Some(value),
                Err(error) => {
                    return Some(
                        SmtcPayload::error(format!("Invalid JSON from bridge: {error}")).to_value(),
                    )
                }
            }
        }
        None
    }
}

/// In-memory mock source, used by unit tests.
#[derive(Default)]
pub struct MockSource {
    payloads: std::collections::VecDeque<Value>,
}

impl MockSource {
    pub fn new(payloads: Vec<Value>) -> Self {
        Self {
            payloads: payloads.into(),
        }
    }
}

impl MediaSource for MockSource {
    fn next_payload(&mut self) -> Option<Value> {
        self.payloads.pop_front()
    }
}

/// Non-Windows fallback: reports a single empty session.
pub struct StubSource {
    emitted: bool,
}

impl Default for StubSource {
    fn default() -> Self {
        Self { emitted: false }
    }
}

impl MediaSource for StubSource {
    fn next_payload(&mut self) -> Option<Value> {
        if self.emitted {
            return None;
        }
        self.emitted = true;
        Some(SmtcPayload::no_session("no_sessions", now_ms()).to_value())
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Deterministic 40-char SHA-1 track identifier matching the Windows SMTC source.
pub fn stable_video_id(title: &str, artist: &str, album: &str, source_app: &str) -> String {
    use sha1::{Digest, Sha1};

    let raw = format!("{source_app}\n{title}\n{artist}\n{album}");
    let digest = Sha1::digest(raw.as_bytes());
    let mut out = String::with_capacity(40);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Builds the configured source. `SMTC_SOURCE=replay:<path>` replays a file;
/// anything else uses the platform default.
pub fn create_source(smtc_source: Option<&str>) -> Box<dyn MediaSource> {
    if let Some(spec) = smtc_source {
        let spec = spec.trim();
        if let Some(path) = spec.strip_prefix("replay:") {
            match ReplaySource::from_file(std::path::Path::new(path)) {
                Ok(source) => return Box::new(source),
                Err(error) => {
                    eprintln!("[SMTC] Failed to open replay file {path}: {error}");
                    return Box::new(StubSource::default());
                }
            }
        }
        if spec == "mock" {
            return Box::new(MockSource::default());
        }
        if spec == "stub" {
            return Box::new(StubSource::default());
        }
    }
    #[cfg(windows)]
    {
        Box::new(windows::WindowsMediaSource::new())
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(linux::LinuxMediaSource::new())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(macos::MacosMediaSource::new())
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Box::new(StubSource::default())
    }
}

// ---------------------------------------------------------------------------
// Pure session heuristics (ported from the C# helper)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackStatus {
    Playing,
    Paused,
    Stopped,
    Opened,
    Closed,
    Changing,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaPlaybackType {
    Music,
    Video,
    Image,
    Other,
}

#[derive(Debug, Clone, Default)]
pub struct SessionSnapshot {
    pub source_app: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub album_track_count: i32,
    pub playback_status: PlaybackStatus,
    pub media_playback_type: Option<MediaPlaybackType>,
    pub session_playback_type: Option<MediaPlaybackType>,
    pub duration_seconds: f64,
    pub has_thumbnail: bool,
    pub thumbnail_aspect_ratio: Option<f64>,
    /// The session says it plays, but its timeline has not moved for
    /// [`STALE_PLAYING_MS`]: only a tie-break hint, never a reason to treat it
    /// as paused (some players update their timeline rarely).
    pub timeline_stale: bool,
}

impl Default for PlaybackStatus {
    fn default() -> Self {
        Self::Unknown
    }
}

pub const PLAYING_SESSION_RANK: i32 = 300;
/// A session that is mid track-switch. It is still the player the user is
/// using, so it must outrank a merely paused session from another app.
pub const CHANGING_SESSION_RANK: i32 = 250;
pub const PAUSED_SESSION_RANK: i32 = 200;
pub const STOPPED_SESSION_RANK: i32 = 150;
pub const OPENED_SESSION_RANK: i32 = 100;
pub const UNKNOWN_SESSION_RANK: i32 = 50;

/// When `true`, a paused/stopped session is never reported while another
/// session is actively playing, even if that playing session is filtered out
/// (video, missing artist, artwork not readable yet, ...). In that case the
/// poll reports "no session" instead of letting the idle player take over.
/// Set to `false` to restore the old "fall back to the best paused session".
pub const BLOCK_IDLE_SESSIONS_WHILE_ANOTHER_PLAYS: bool = true;

pub const BROWSER_APP_HINTS: &[&str] = &[
    "chrome", "edge", "chromium", "firefox", "opera", "brave", "vivaldi", "iexplore", "browser",
    "yandex", "waterfox", "librewolf", "floorp", "thorium", "duckduckgo", "safari", "arc",
];

pub const MIN_MUSIC_DURATION_SECONDS: f64 = 30.0;
pub const MAX_MUSIC_DURATION_SECONDS: f64 = 3600.0;
pub const MAX_SQUARE_ASPECT_RATIO: f64 = 1.4;
/// Album art is square: artwork within this much of 1:1 is unmistakably a
/// cover. Wider or taller artwork is common for videos (4:3 stills, 9:16
/// Shorts), so a browser session must also carry album-layer metadata then.
pub const CLEARLY_SQUARE_TOLERANCE: f64 = 0.1;
/// A session that claims to play but has not moved its timeline for this long
/// is probably not the one being heard (a player paused elsewhere can keep its
/// old "playing" state). Used only to break ties between playing sessions.
pub const STALE_PLAYING_MS: i64 = 5000;

pub fn is_browser_session(source_app_lower: &str) -> bool {
    BROWSER_APP_HINTS
        .iter()
        .any(|hint| source_app_lower.contains(hint))
}

pub fn has_track_identity(title: &str, artist: &str) -> bool {
    !title.trim().is_empty() && !artist.trim().is_empty()
}

/// Best available artist string: prefers `artist`, falling back to `album_artist`
/// for players that only populate the album-artist tag.
pub fn effective_artist<'a>(artist: &'a str, album_artist: &'a str) -> &'a str {
    let primary = artist.trim();
    if !primary.is_empty() {
        primary
    } else {
        album_artist.trim()
    }
}

/// True when a session carries enough metadata to identify a music track.
///
/// Browsers must report both `title` and `artist` so arbitrary tabs do not
/// qualify. Dedicated native music players (non-browsers explicitly declaring
/// `Music` playback type) are also accepted with just `title` when they carry
/// album metadata or a music-length duration with artwork (e.g. `ytm-rs`/Aeri
/// and lightweight desktop players that omit `Artist` in SMTC).
pub fn has_session_identity(snapshot: &SessionSnapshot) -> bool {
    if snapshot.title.trim().is_empty() {
        return false;
    }
    if !effective_artist(&snapshot.artist, &snapshot.album_artist).is_empty() {
        return true;
    }
    let source_app = snapshot.source_app.to_lowercase();
    if is_browser_session(&source_app) {
        return false;
    }
    let explicit_music = snapshot.media_playback_type == Some(MediaPlaybackType::Music)
        || snapshot.session_playback_type == Some(MediaPlaybackType::Music);
    if !explicit_music {
        return false;
    }
    has_album_layer_metadata(snapshot)
        || (snapshot.duration_seconds >= MIN_MUSIC_DURATION_SECONDS && snapshot.has_thumbnail)
}

/// Album-level metadata: the fields a music player fills from a tagged file
/// and a video page never sets.
pub fn has_album_layer_metadata(snapshot: &SessionSnapshot) -> bool {
    !snapshot.album.trim().is_empty()
        || !snapshot.album_artist.trim().is_empty()
        || snapshot.album_track_count > 0
}

/// Artwork close enough to 1:1 to be a cover on its own.
pub fn is_clearly_square_artwork(ratio: f64) -> bool {
    (ratio - 1.0).abs() <= CLEARLY_SQUARE_TOLERANCE
}

/// Plausible cover shape: neither a 16:9 video still nor a 9:16 Short.
pub fn is_square_ish_artwork(ratio: f64) -> bool {
    (1.0 / MAX_SQUARE_ASPECT_RATIO..=MAX_SQUARE_ASPECT_RATIO).contains(&ratio)
}

pub fn is_likely_video_metadata(snapshot: &SessionSnapshot) -> bool {
    if snapshot.title.trim().is_empty() || snapshot.artist.trim().is_empty() {
        return false;
    }
    !has_album_layer_metadata(snapshot)
}

pub fn passes_browser_music_heuristics(snapshot: &SessionSnapshot) -> bool {
    if !has_track_identity(&snapshot.title, &snapshot.artist) {
        return false;
    }
    let duration = snapshot.duration_seconds;
    if duration > 0.0
        && !(MIN_MUSIC_DURATION_SECONDS..=MAX_MUSIC_DURATION_SECONDS).contains(&duration)
    {
        return false;
    }
    if !snapshot.has_thumbnail {
        return false;
    }
    let ratio = match snapshot.thumbnail_aspect_ratio {
        Some(ratio) if is_square_ish_artwork(ratio) => ratio,
        _ => return false,
    };
    // Browsers play everything, and Chrome reports Music for YouTube videos
    // too, so the artwork is the main discriminator: album art is square,
    // video stills are not. Only clearly square artwork is trusted on its
    // own; anything else also needs album-layer metadata, which video pages
    // do not provide.
    if !is_clearly_square_artwork(ratio) && !has_album_layer_metadata(snapshot) {
        return false;
    }
    true
}

pub fn is_music_eligible_session(snapshot: &SessionSnapshot) -> bool {
    let media_type = snapshot.media_playback_type;
    let session_type = snapshot.session_playback_type;
    if matches!(media_type, Some(MediaPlaybackType::Video) | Some(MediaPlaybackType::Image)) {
        return false;
    }
    if matches!(session_type, Some(MediaPlaybackType::Video) | Some(MediaPlaybackType::Image)) {
        return false;
    }
    // Video-shaped artwork is never album art. Reject it for every source, so
    // a video session from an app that (mis)labels itself Music - a browser
    // PWA, an unrecognised Chromium fork - cannot slip through on its type.
    if let Some(ratio) = snapshot.thumbnail_aspect_ratio {
        if !is_square_ish_artwork(ratio) {
            return false;
        }
    }
    let has_music_type = media_type == Some(MediaPlaybackType::Music)
        || session_type == Some(MediaPlaybackType::Music);
    let both_ambiguous = media_type != Some(MediaPlaybackType::Music)
        && session_type != Some(MediaPlaybackType::Music);
    if !has_music_type && !both_ambiguous {
        return false;
    }
    let source_app = snapshot.source_app.to_lowercase();
    if is_browser_session(&source_app) {
        return passes_browser_music_heuristics(snapshot);
    }
    if both_ambiguous {
        return !is_likely_video_metadata(snapshot)
            || snapshot
                .thumbnail_aspect_ratio
                .is_some_and(is_clearly_square_artwork);
    }
    true
}

pub fn rank_session(snapshot: &SessionSnapshot) -> Option<i32> {
    if !is_music_eligible_session(snapshot) {
        return None;
    }
    if !has_session_identity(snapshot) {
        return None;
    }
    Some(match snapshot.playback_status {
        PlaybackStatus::Playing => PLAYING_SESSION_RANK,
        PlaybackStatus::Changing => CHANGING_SESSION_RANK,
        PlaybackStatus::Paused => PAUSED_SESSION_RANK,
        PlaybackStatus::Stopped => STOPPED_SESSION_RANK,
        PlaybackStatus::Opened => OPENED_SESSION_RANK,
        _ => UNKNOWN_SESSION_RANK,
    })
}

/// `Playing`, or `Changing` (the brief state while a player switches tracks).
pub fn is_active_status(status: PlaybackStatus) -> bool {
    matches!(status, PlaybackStatus::Playing | PlaybackStatus::Changing)
}

/// Picks the best session; ties favour the earlier candidate.
///
/// If the winner is not active (paused, stopped, ...) but some other session
/// *is* active, that active session was filtered out or is momentarily
/// unreadable. Falling back to the idle winner would make a paused player
/// hijack the output, so `None` is returned instead (see
/// [`BLOCK_IDLE_SESSIONS_WHILE_ANOTHER_PLAYS`]).
pub fn select_best_session(snapshots: &[SessionSnapshot]) -> Option<usize> {
    let mut best: Option<(usize, i32)> = None;
    for (index, snapshot) in snapshots.iter().enumerate() {
        if let Some(rank) = rank_session(snapshot) {
            match best {
                Some((best_index, best_rank)) => {
                    // Same rank: prefer the session whose timeline advances; a
                    // background player can keep claiming "playing" while frozen.
                    let better = rank > best_rank
                        || (rank == best_rank
                            && snapshots[best_index].timeline_stale
                            && !snapshot.timeline_stale);
                    if better {
                        best = Some((index, rank));
                    }
                }
                None => best = Some((index, rank)),
            }
        }
    }
    let (best_index, _) = best?;
    if BLOCK_IDLE_SESSIONS_WHILE_ANOTHER_PLAYS
        && !is_active_status(snapshots[best_index].playback_status)
        && snapshots
            .iter()
            .any(|snapshot| is_active_status(snapshot.playback_status))
    {
        return None;
    }
    Some(best_index)
}

impl SessionSnapshot {
    /// True when both snapshots describe the same player showing the same
    /// track. The OS can hand out a fresh session object for the same player,
    /// so COM identity is not stable enough to carry a choice across polls.
    pub fn same_session_as(&self, other: &SessionSnapshot) -> bool {
        self.source_app == other.source_app
            && self.title == other.title
            && self.artist == other.artist
    }
}

/// Facts that rule a session out for good, as opposed to transient read
/// failures (artwork not loaded yet, empty artist mid track-change) that
/// hysteresis is meant to bridge.
pub fn is_definitely_not_music(snapshot: &SessionSnapshot) -> bool {
    let explicit_video = |playback_type: Option<MediaPlaybackType>| {
        matches!(
            playback_type,
            Some(MediaPlaybackType::Video) | Some(MediaPlaybackType::Image)
        )
    };
    if explicit_video(snapshot.media_playback_type)
        || explicit_video(snapshot.session_playback_type)
    {
        return true;
    }
    snapshot
        .thumbnail_aspect_ratio
        .is_some_and(|ratio| !is_square_ish_artwork(ratio))
}

/// Hysteresis on top of [`select_best_session`]: keeps the previously chosen
/// session while it is still listed and active.
///
/// Several players can claim to be playing at once (a background browser tab
/// keeps its stale "playing" state, or two windows of one app both show a
/// session). The OS "current session" then alternates between them, and with
/// each one carrying its own song id the overlay would reload its lyrics every
/// few seconds. Sticking to the previous choice makes the output stable; a real
/// switch still happens at once, because the player being left turns inactive
/// while the new one is active.
pub fn prefer_previous_session(
    snapshots: &[SessionSnapshot],
    best: Option<usize>,
    previous: Option<&SessionSnapshot>,
) -> Option<usize> {
    let Some(previous) = previous else {
        return best;
    };
    let Some(index) = snapshots
        .iter()
        .position(|snapshot| snapshot.same_session_as(previous))
    else {
        return best;
    };
    // The same session can stop being music (a browser player whose artwork
    // changes from a square placeholder to a video still, a page that starts a
    // video): hysteresis must never keep a session that is known not to
    // qualify. Transient read failures (artwork not loaded yet, an empty
    // artist mid track-change) are still bridged.
    if !is_music_eligible_session(&snapshots[index]) && is_definitely_not_music(&snapshots[index]) {
        return best;
    }
    let chosen = &snapshots[index];
    let chosen_active = is_active_status(chosen.playback_status);
    let another_active = snapshots
        .iter()
        .any(|snapshot| is_active_status(snapshot.playback_status));
    // Only a session whose timeline really advances may take over: another
    // player that merely claims "playing" while frozen must not steal it.
    let another_fresh_active = snapshots.iter().enumerate().any(|(other_index, snapshot)| {
        other_index != index
            && is_active_status(snapshot.playback_status)
            && !snapshot.timeline_stale
    });
    match best {
        // A different session won: keep the old one while it still plays (or
        // when nothing plays at all, so the last song stays on screen).
        Some(best_index) if best_index != index => {
            let keep = !another_active
                || (chosen_active && !(chosen.timeline_stale && another_fresh_active));
            if keep {
                Some(index)
            } else {
                best
            }
        }
        // Nothing won: keep the old one through a momentary gap.
        None if chosen_active || !another_active => Some(index),
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Artwork helpers (pure ports of the C# image sniffing)
// ---------------------------------------------------------------------------

pub fn detect_mime(data: &[u8]) -> &'static str {
    if data.len() >= 8
        && data[0] == 0x89
        && data[1] == 0x50
        && data[2] == 0x4E
        && data[3] == 0x47
        && data[4] == 0x0D
        && data[5] == 0x0A
        && data[6] == 0x1A
        && data[7] == 0x0A
    {
        return "image/png";
    }
    if data.len() >= 3 && data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF {
        return "image/jpeg";
    }
    if data.len() >= 6
        && data[0] == 0x47
        && data[1] == 0x49
        && data[2] == 0x46
        && data[3] == 0x38
        && (data[4] == 0x37 || data[4] == 0x39)
        && data[5] == 0x61
    {
        return "image/gif";
    }
    if data.len() >= 12
        && data[0] == 0x52
        && data[1] == 0x49
        && data[2] == 0x46
        && data[3] == 0x46
        && data[8] == 0x57
        && data[9] == 0x45
        && data[10] == 0x42
        && data[11] == 0x50
    {
        return "image/webp";
    }
    "image/jpeg"
}

/// Port of `TryGetImageDimensions`. Returns `(width, height)`.
pub fn try_get_image_dimensions(data: &[u8]) -> Option<(i64, i64)> {
    let mime = detect_mime(data);
    if mime == "image/png" {
        if data.len() < 24 {
            return None;
        }
        let width = i32::from_be_bytes([data[16], data[17], data[18], data[19]]) as i64;
        let height = i32::from_be_bytes([data[20], data[21], data[22], data[23]]) as i64;
        return (width > 0 && height > 0).then_some((width, height));
    }
    if mime == "image/gif" {
        if data.len() < 10 {
            return None;
        }
        let width = (data[6] as i64) | ((data[7] as i64) << 8);
        let height = (data[8] as i64) | ((data[9] as i64) << 8);
        return (width > 0 && height > 0).then_some((width, height));
    }
    if mime == "image/jpeg" {
        if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
            return None;
        }
        let mut i = 2usize;
        while i + 8 < data.len() {
            if data[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = data[i + 1];
            if marker == 0xD8 || marker == 0xD9 {
                i += 2;
                continue;
            }
            if i + 3 >= data.len() {
                return None;
            }
            let segment_length = ((data[i + 2] as usize) << 8) | data[i + 3] as usize;
            if segment_length < 2 || i + 2 + segment_length > data.len() {
                return None;
            }
            let is_start_of_frame = (0xC0..=0xC3).contains(&marker)
                || (0xC5..=0xC7).contains(&marker)
                || (0xC9..=0xCB).contains(&marker)
                || (0xCD..=0xCF).contains(&marker);
            if is_start_of_frame {
                let height = ((data[i + 5] as i64) << 8) | data[i + 6] as i64;
                let width = ((data[i + 7] as i64) << 8) | data[i + 8] as i64;
                return (width > 0 && height > 0).then_some((width, height));
            }
            i += 2 + segment_length;
        }
        return None;
    }
    if mime == "image/webp" {
        if data.len() < 30 {
            return None;
        }
        if !(data[0] == 0x52 && data[1] == 0x49 && data[2] == 0x46 && data[3] == 0x46) {
            return None;
        }
        if !(data[8] == 0x57 && data[9] == 0x45 && data[10] == 0x42 && data[11] == 0x50) {
            return None;
        }
        if data[12] == 0x56 && data[13] == 0x50 && data[14] == 0x38 && data[15] == 0x58 {
            let width = 1 + data[24] as i64 + ((data[25] as i64) << 8) + ((data[26] as i64) << 16);
            let height = 1 + data[27] as i64 + ((data[28] as i64) << 8) + ((data[29] as i64) << 16);
            return (width > 0 && height > 0).then_some((width, height));
        }
        if data[12] == 0x56 && data[13] == 0x50 && data[14] == 0x38 && data[15] == 0x4C {
            if data.len() < 25 {
                return None;
            }
            let bits = (data[21] as i64)
                | ((data[22] as i64) << 8)
                | ((data[23] as i64) << 16)
                | ((data[24] as i64) << 24);
            let width = (bits & 0x3FFF) + 1;
            let height = ((bits >> 14) & 0x3FFF) + 1;
            return (width > 0 && height > 0).then_some((width, height));
        }
    }
    None
}

/// Aspect ratio helper matching `TryGetCoverAspectRatio`.
pub fn cover_aspect_ratio(header: &[u8]) -> Option<f64> {
    let (width, height) = try_get_image_dimensions(header)?;
    if height == 0 {
        return None;
    }
    Some(width as f64 / height as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(app: &str) -> SessionSnapshot {
        SessionSnapshot {
            source_app: app.into(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            album_artist: "Artist".into(),
            album_track_count: 10,
            playback_status: PlaybackStatus::Playing,
            media_playback_type: Some(MediaPlaybackType::Music),
            session_playback_type: None,
            duration_seconds: 200.0,
            has_thumbnail: true,
            thumbnail_aspect_ratio: Some(1.0),
            timeline_stale: false,
        }
    }

    #[test]
    fn native_music_session_is_eligible() {
        let s = snapshot("Spotify.exe");
        assert!(is_music_eligible_session(&s));
        assert_eq!(rank_session(&s), Some(PLAYING_SESSION_RANK));
    }

    #[test]
    fn video_type_is_excluded() {
        let mut s = snapshot("chrome.exe");
        s.media_playback_type = Some(MediaPlaybackType::Video);
        assert!(!is_music_eligible_session(&s));
    }

    #[test]
    fn browser_needs_artwork_and_duration() {
        let mut s = snapshot("chrome.exe");
        assert!(is_music_eligible_session(&s));
        s.has_thumbnail = false;
        assert!(!is_music_eligible_session(&s));
        s.has_thumbnail = true;
        s.duration_seconds = 10.0;
        assert!(!is_music_eligible_session(&s));
    }

    /// A YouTube video as Chrome reports it: type Music on both fields, the
    /// channel as artist, no album metadata, 16:9 artwork.
    fn youtube_video(ratio: f64) -> SessionSnapshot {
        let mut s = snapshot("Chrome");
        s.title = "I Cancelled Every Cloud Subscription".into();
        s.artist = "Linus Tech Tips".into();
        s.album = String::new();
        s.album_artist = String::new();
        s.album_track_count = 0;
        s.media_playback_type = Some(MediaPlaybackType::Music);
        s.session_playback_type = Some(MediaPlaybackType::Music);
        s.duration_seconds = 1300.0;
        s.thumbnail_aspect_ratio = Some(ratio);
        s
    }

    #[test]
    fn youtube_video_is_not_music() {
        // 16:9 video still.
        assert!(!is_music_eligible_session(&youtube_video(16.0 / 9.0)));
        // 4:3 thumbnail: square-ish enough to pass the old ratio check.
        assert!(!is_music_eligible_session(&youtube_video(4.0 / 3.0)));
        // Vertical Shorts.
        assert!(!is_music_eligible_session(&youtube_video(9.0 / 16.0)));
    }

    #[test]
    fn square_artwork_without_album_is_still_music() {
        // SoundCloud and friends: square art, no album metadata.
        let mut s = youtube_video(1.0);
        s.source_app = "Chrome".into();
        assert!(is_music_eligible_session(&s));
    }

    #[test]
    fn wide_artwork_with_album_metadata_is_music() {
        // A browser music app exposing album data is trusted with 4:3 art.
        let mut s = youtube_video(4.0 / 3.0);
        s.album = "Album".into();
        assert!(is_music_eligible_session(&s));
    }

    #[test]
    fn a_native_music_typed_session_with_video_artwork_is_not_music() {
        // An unrecognised browser/PWA: no browser hint, type says Music.
        let mut s = youtube_video(16.0 / 9.0);
        s.source_app = "YouTube".into();
        assert!(!is_music_eligible_session(&s));
    }

    #[test]
    fn edge_is_recognised_as_a_browser() {
        let mut s = youtube_video(16.0 / 9.0);
        s.source_app = "Microsoft.MicrosoftEdge.Stable_8wekyb3d8bbwe!MSEdge".into();
        assert!(is_browser_session(&s.source_app.to_lowercase()));
        assert!(!is_music_eligible_session(&s));
    }

    #[test]
    fn ties_favour_the_earlier_candidate() {
        let a = snapshot("Spotify.exe");
        let b = snapshot("Spotify.exe");
        assert_eq!(select_best_session(&[a, b]), Some(0));
    }

    fn with_status(app: &str, status: PlaybackStatus) -> SessionSnapshot {
        let mut s = snapshot(app);
        s.playback_status = status;
        s
    }

    #[test]
    fn playing_session_beats_paused_session_in_any_order() {
        let playing = snapshot("Spotify.exe");
        let paused = with_status("chrome.exe", PlaybackStatus::Paused);
        assert_eq!(
            select_best_session(&[paused.clone(), playing.clone()]),
            Some(1)
        );
        assert_eq!(select_best_session(&[playing, paused]), Some(0));
    }

    #[test]
    fn paused_session_is_not_reported_while_a_video_plays() {
        let mut video = snapshot("chrome.exe");
        video.media_playback_type = Some(MediaPlaybackType::Video);
        let paused_music = with_status("Spotify.exe", PlaybackStatus::Paused);
        assert_eq!(
            select_best_session(&[video.clone(), paused_music.clone()]),
            None
        );
        assert_eq!(select_best_session(&[paused_music, video]), None);
    }

    #[test]
    fn paused_session_is_not_reported_while_playing_session_lacks_identity() {
        // e.g. a track change or blank session where title & artist are empty.
        let mut gap = snapshot("Spotify.exe");
        gap.title = String::new();
        gap.artist = String::new();
        gap.album_artist = String::new();
        let paused = with_status("chrome.exe", PlaybackStatus::Paused);
        assert_eq!(select_best_session(&[gap.clone(), paused.clone()]), None);
        assert_eq!(select_best_session(&[paused, gap]), None);
    }

    #[test]
    fn native_music_player_without_artist_is_detected() {
        // e.g. ytm-rs (Aeri) publishing Title + Album + Music type + Duration + Thumb,
        // with an empty Artist field.
        let mut s = snapshot("ytm-rs.exe");
        s.title = "Wild Goose Chase".into();
        s.artist = String::new();
        s.album = "Wild Goose Chase".into();
        s.album_artist = String::new();
        s.album_track_count = 0;
        s.duration_seconds = 278.56;
        s.media_playback_type = Some(MediaPlaybackType::Music);
        s.session_playback_type = Some(MediaPlaybackType::Music);
        assert!(is_music_eligible_session(&s));
        assert_eq!(rank_session(&s), Some(PLAYING_SESSION_RANK));
    }

    #[test]
    fn short_ad_without_artist_or_album_is_still_excluded() {
        let mut ad = snapshot("Spotify.exe");
        ad.title = "Advertisement".into();
        ad.artist = String::new();
        ad.album = String::new();
        ad.album_artist = String::new();
        ad.album_track_count = 0;
        ad.duration_seconds = 15.0;
        assert_eq!(rank_session(&ad), None);
    }

    #[test]
    fn ambiguous_native_player_with_square_art_is_eligible() {
        let mut s = snapshot("custom-player.exe");
        s.media_playback_type = None;
        s.session_playback_type = None;
        s.album = String::new();
        s.album_artist = String::new();
        s.album_track_count = 0;
        s.thumbnail_aspect_ratio = Some(1.0);
        assert!(is_music_eligible_session(&s));
        assert_eq!(rank_session(&s), Some(PLAYING_SESSION_RANK));
    }

    #[test]
    fn paused_session_is_not_reported_while_browser_artwork_is_unreadable() {
        // Browser session that is playing but whose artwork header could not
        // be read in time this poll (no aspect ratio).
        let mut browser = snapshot("chrome.exe");
        browser.thumbnail_aspect_ratio = None;
        let paused = with_status("Spotify.exe", PlaybackStatus::Paused);
        assert_eq!(select_best_session(&[browser, paused]), None);
    }

    #[test]
    fn changing_session_outranks_paused_session() {
        let changing = with_status("Spotify.exe", PlaybackStatus::Changing);
        let paused = with_status("chrome.exe", PlaybackStatus::Paused);
        assert_eq!(rank_session(&changing), Some(CHANGING_SESSION_RANK));
        assert_eq!(
            select_best_session(&[paused.clone(), changing.clone()]),
            Some(1)
        );
        assert_eq!(select_best_session(&[changing, paused]), Some(0));
    }

    #[test]
    fn paused_session_is_still_reported_when_nothing_plays() {
        let paused = with_status("Spotify.exe", PlaybackStatus::Paused);
        let stopped = with_status("chrome.exe", PlaybackStatus::Stopped);
        assert_eq!(select_best_session(&[paused.clone()]), Some(0));
        assert_eq!(select_best_session(&[stopped, paused]), Some(1));
    }

    #[test]
    fn two_playing_sessions_still_tie_to_the_earlier_one() {
        let a = snapshot("Spotify.exe");
        let b = snapshot("chrome.exe");
        assert_eq!(select_best_session(&[a.clone(), b.clone()]), Some(0));
        assert_eq!(select_best_session(&[b, a]), Some(0));
    }

    #[test]
    fn the_previous_playing_session_is_kept_when_another_ties() {
        // Two players both claim to play: the OS order (and its "current"
        // session) may change every poll, the choice must not.
        let a = snapshot("Spotify.exe");
        let b = snapshot("chrome.exe");
        let snapshots = [a.clone(), b.clone()];
        assert_eq!(prefer_previous_session(&snapshots, Some(0), Some(&b)), Some(1));
        assert_eq!(prefer_previous_session(&snapshots, Some(1), Some(&a)), Some(0));
    }

    #[test]
    fn a_previous_paused_session_steps_aside_for_a_playing_one() {
        let paused = with_status("Spotify.exe", PlaybackStatus::Paused);
        let playing = with_status("chrome.exe", PlaybackStatus::Playing);
        let snapshots = [paused.clone(), playing];
        assert_eq!(prefer_previous_session(&snapshots, Some(1), Some(&paused)), Some(1));
    }

    #[test]
    fn the_last_session_is_kept_when_nothing_plays() {
        let paused = with_status("Spotify.exe", PlaybackStatus::Paused);
        let stopped = with_status("chrome.exe", PlaybackStatus::Stopped);
        let snapshots = [stopped.clone(), paused.clone()];
        assert_eq!(prefer_previous_session(&snapshots, Some(1), Some(&stopped)), Some(0));
        assert_eq!(prefer_previous_session(&snapshots, Some(0), Some(&paused)), Some(1));
    }

    #[test]
    fn a_previous_session_that_stopped_being_music_is_dropped() {
        // A browser first exposes square placeholder artwork for a video page,
        // then the real 16:9 still. Hysteresis must not keep it selected.
        let was_music = snapshot("chrome.exe");
        let mut now_video = was_music.clone();
        now_video.thumbnail_aspect_ratio = Some(16.0 / 9.0);
        let snapshots = [now_video];
        assert_eq!(select_best_session(&snapshots), None);
        assert_eq!(
            prefer_previous_session(&snapshots, None, Some(&was_music)),
            None
        );
    }

    #[test]
    fn a_playing_session_survives_a_poll_it_cannot_be_ranked() {
        // Browser session whose artwork could not be read this poll: the
        // selection is blocked, but the session must not be dropped.
        let mut browser = snapshot("chrome.exe");
        browser.has_thumbnail = false;
        let paused = with_status("Spotify.exe", PlaybackStatus::Paused);
        let snapshots = [browser.clone(), paused];
        assert_eq!(select_best_session(&snapshots), None);
        assert_eq!(prefer_previous_session(&snapshots, None, Some(&browser)), Some(0));
    }

    #[test]
    fn a_stale_playing_session_loses_a_tie_to_a_real_one() {
        // Two players both claim to play; only one advances its timeline. The
        // stale one still counts as playing (never hide a playing song), it
        // just does not win the tie.
        let mut stale = snapshot("chrome.exe");
        stale.timeline_stale = true;
        let fresh = with_status("Spotify.exe", PlaybackStatus::Playing);
        assert_eq!(rank_session(&stale), Some(PLAYING_SESSION_RANK));
        assert_eq!(select_best_session(&[stale.clone(), fresh.clone()]), Some(1));
        assert_eq!(select_best_session(&[fresh.clone(), stale.clone()]), Some(0));
        assert_eq!(
            prefer_previous_session(&[stale.clone(), fresh], Some(1), Some(&stale)),
            Some(1)
        );
    }

    #[test]
    fn png_dimensions_are_big_endian() {
        let mut data = vec![0u8; 24];
        data[..8].copy_from_slice(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]);
        data[16..20].copy_from_slice(&300u32.to_be_bytes());
        data[20..24].copy_from_slice(&300u32.to_be_bytes());
        assert_eq!(try_get_image_dimensions(&data), Some((300, 300)));
        assert_eq!(cover_aspect_ratio(&data), Some(1.0));
    }

    #[test]
    fn gif_dimensions_are_little_endian() {
        let data = [0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x20, 0x00, 0x10, 0x00];
        assert_eq!(try_get_image_dimensions(&data), Some((32, 16)));
    }

    #[test]
    fn replay_source_yields_lines() {
        let mut source = ReplaySource::from_ndjson("{\"hasSession\":false}\n\n{\"hasSession\":true}\n");
        assert_eq!(source.next_payload().unwrap()["hasSession"], false);
        assert_eq!(source.next_payload().unwrap()["hasSession"], true);
        assert!(source.next_payload().is_none());
    }
}
