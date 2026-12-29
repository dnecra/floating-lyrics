//! Song-state machine ported from `server.js`.

use std::sync::atomic::{AtomicI64, Ordering};

use serde_json::{json, Map, Value};

use lyrics_core::js;

pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        lyrics_core::cache::now_ms()
    }
}

/// Deterministic clock for golden-trace tests.
#[derive(Debug, Default)]
#[allow(dead_code)]
pub struct FakeClock {
    now: AtomicI64,
}

#[allow(dead_code)]
impl FakeClock {
    pub fn new(start: i64) -> Self {
        Self {
            now: AtomicI64::new(start),
        }
    }

    pub fn set(&self, value: i64) {
        self.now.store(value, Ordering::SeqCst);
    }

    pub fn advance(&self, delta: i64) {
        self.now.fetch_add(delta, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }
}

const NEW_SONG_TIMING_GUARD_MS: i64 = 1500;
const NEW_SONG_TIMING_GUARD_MAX_INITIAL_ELAPSED_SECONDS: f64 = 1.0;

/// During a manual skip a player can update title, artist and album one at a time, and each mix
/// hashes to its own video id. A new id must stay unchanged this long before it is believed.
const SONG_SWITCH_HOLD_MS: i64 = 600;
/// Same title under a new id is almost always such a mix, so it has to last much longer.
const SAME_TITLE_HOLD_MS: i64 = 2500;

#[derive(Debug, Clone, PartialEq)]
struct SongSnapshot {
    video_id: String,
    title: String,
    artist: String,
    album: String,
    image_src: String,
    is_paused: bool,
}

#[derive(Debug, Default)]
pub struct SongState {
    latest: Option<Value>,
    last_snapshot: Option<SongSnapshot>,
    last_progress_second: Option<i64>,
    last_playback_paused: Option<bool>,
    guard_video_id: Option<String>,
    guard_started_at: i64,
    /// A new video id waiting to be confirmed, and when it was first seen.
    pending_song: Option<(String, i64)>,
}

fn value_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(_) => "[object Object]".to_string(),
    }
}

fn truthy_string(value: Option<&Value>) -> String {
    match value {
        Some(v) if js::js_truthy(v) => value_string(Some(v)),
        _ => String::new(),
    }
}

/// `input.x ?? fallback` (nullish coalescing).
fn nullish<'a>(value: Option<&'a Value>, fallback: &'a Value) -> &'a Value {
    match value {
        Some(Value::Null) | None => fallback,
        Some(v) => v,
    }
}

/// `normalizeSongData(input)` from `server.js`.
pub fn normalize_song_data(input: &Value) -> Option<Value> {
    let object = input.as_object()?;
    let video_id_value = object
        .get("videoId")
        .filter(|v| js::js_truthy(v))
        .or_else(|| object.get("id").filter(|v| js::js_truthy(v)));
    let video_id_value = video_id_value?;
    if !js::js_truthy(video_id_value) {
        return None;
    }
    let now = lyrics_core::cache::now_ms();

    let mut output: Map<String, Value> = object.clone();
    output.insert("videoId".into(), video_id_value.clone());

    let elapsed = js::js_number(nullish(
        object.get("elapsedSeconds"),
        nullish(object.get("progress"), &json!(0)),
    ));
    output.insert(
        "elapsedSeconds".into(),
        js::js_number_to_json(if elapsed.is_finite() && elapsed != 0.0 { elapsed } else { 0.0 }),
    );
    let duration = js::js_number(nullish(
        object.get("songDuration"),
        nullish(object.get("duration"), &json!(0)),
    ));
    output.insert(
        "songDuration".into(),
        js::js_number_to_json(if duration.is_finite() && duration != 0.0 { duration } else { 0.0 }),
    );
    let is_paused = nullish(object.get("isPaused"), &Value::Bool(false));
    output.insert("isPaused".into(), Value::Bool(js::js_truthy(is_paused)));
    let music_eligible = match object.get("isMusicEligible") {
        Some(Value::Bool(b)) => Value::Bool(*b),
        _ => Value::Null,
    };
    output.insert("isMusicEligible".into(), music_eligible);
    output.insert(
        "imageSrc".into(),
        Value::String(truthy_string(object.get("imageSrc"))),
    );
    output.insert(
        "albumArtist".into(),
        Value::String(truthy_string(object.get("albumArtist"))),
    );
    for (key, source) in [
        ("trackNumber", "trackNumber"),
        ("albumTrackCount", "albumTrackCount"),
    ] {
        let value = js::js_number(object.get(source).unwrap_or(&json!(0)));
        output.insert(
            key.into(),
            js::js_number_to_json(if value.is_finite() && value != 0.0 { value } else { 0.0 }),
        );
    }
    let genres = match object.get("genres") {
        Some(Value::Array(items)) => Value::Array(items.clone()),
        _ => Value::Array(Vec::new()),
    };
    output.insert("genres".into(), genres);
    output.insert(
        "playbackType".into(),
        Value::String(truthy_string(object.get("playbackType"))),
    );
    let sampled = js::js_number(nullish(
        object.get("sampledAtMs"),
        nullish(object.get("serverReceivedAtMs"), &json!(now)),
    ));
    output.insert(
        "sampledAtMs".into(),
        js::js_number_to_json(if sampled.is_finite() && sampled != 0.0 {
            sampled
        } else {
            now as f64
        }),
    );
    Some(Value::Object(output))
}

/// `materializeSongDataForDispatch(songData, nowMs)`.
pub fn materialize_song_data(song_data: &Value, now_ms: i64) -> Value {
    let Some(object) = song_data.as_object() else {
        return song_data.clone();
    };
    let sampled_at = object.get("sampledAtMs").map(js::js_number).unwrap_or(f64::NAN);
    let elapsed = object
        .get("elapsedSeconds")
        .map(js::js_number)
        .unwrap_or(f64::NAN);
    let duration = object
        .get("songDuration")
        .map(js::js_number)
        .unwrap_or(f64::NAN);
    let is_paused = object.get("isPaused").map(js::js_truthy).unwrap_or(false);
    if !sampled_at.is_finite() || !elapsed.is_finite() || is_paused {
        return song_data.clone();
    }
    let delta_seconds = ((now_ms as f64 - sampled_at) / 1000.0).max(0.0);
    let mut projected = elapsed + delta_seconds;
    if duration.is_finite() && duration > 0.0 {
        projected = projected.min(duration);
    }
    let mut updated = object.clone();
    updated.insert(
        "elapsedSeconds".into(),
        js::js_number_to_json(projected),
    );
    updated.insert("sampledAtMs".into(), js::js_number_to_json(now_ms as f64));
    Value::Object(updated)
}

impl SongState {
    pub fn materialize_latest(&self, now_ms: i64) -> Option<Value> {
        self.latest.as_ref().map(|song| materialize_song_data(song, now_ms))
    }

    /// `getEffectiveMusicEligibilityForVideoId(videoId)`.
    pub fn effective_music_eligibility(&self, video_id: &str) -> Option<bool> {
        let normalized = video_id.trim();
        if normalized.is_empty() {
            return None;
        }
        let latest = self.latest.as_ref()?;
        let current = value_string(latest.get("videoId"));
        let current = current.trim();
        if current.is_empty() || current != normalized {
            return None;
        }
        latest.get("isMusicEligible").and_then(|v| v.as_bool())
    }

    /// `handleSmtcPayload(payload)` plus the broadcast decisions.
    pub fn on_payload(&mut self, payload: &Value, now_ms: i64) -> Vec<Value> {
        let mut messages = Vec::new();
        let Some(object) = payload.as_object() else {
            return messages;
        };
        if object.get("error").map(js::js_truthy).unwrap_or(false) {
            lyrics_core::log::log_event(
                "error",
                "SMTC",
                &value_string(object.get("error")),
            );
            return messages;
        }
        if matches!(object.get("hasSession"), Some(Value::Bool(false))) {
            self.pending_song = None;
            if let Some(latest) = self.latest.clone() {
                let mut updated = latest.as_object().cloned().unwrap_or_default();
                updated.insert("isPaused".into(), Value::Bool(true));
                updated.insert("sampledAtMs".into(), js::js_number_to_json(now_ms as f64));
                let updated = Value::Object(updated);
                self.latest = Some(updated.clone());
                self.last_playback_paused = Some(true);
                if let Some(snapshot) = self.last_snapshot.as_mut() {
                    snapshot.is_paused = true;
                }
                messages.push(json!({"type": "playback_updated", "data": updated}));
            }
            return messages;
        }
        // A session the source itself flagged as non-music (a video playing in
        // a browser, a podcast page, ...) must never reach a client. The old
        // web page hid it; doing it here keeps every front end quiet, and the
        // following no-session poll still reports the pause.
        if matches!(object.get("isMusicEligible"), Some(Value::Bool(false))) {
            return messages;
        }
        let mut input = object.clone();
        input.insert("serverReceivedAtMs".into(), js::js_number_to_json(now_ms as f64));
        let Some(song_data) = normalize_song_data(&Value::Object(input)) else {
            return messages;
        };
        if !self.song_confirmed(&song_data, now_ms) {
            return messages;
        }
        self.maybe_broadcast(song_data, now_ms, &mut messages);
        messages
    }

    /// True when `song_data` is the same track as `self.latest` whose `album`
    /// just transitioned from empty to populated (late metadata enrichment, not
    /// a half-updated track skip).
    fn is_album_refinement(&self, song_data: &Value) -> bool {
        self.latest.as_ref().is_some_and(|latest| {
            let title = truthy_string(latest.get("title"));
            !title.is_empty()
                && title == truthy_string(song_data.get("title"))
                && truthy_string(latest.get("artist")) == truthy_string(song_data.get("artist"))
                && truthy_string(latest.get("album")).is_empty()
                && !truthy_string(song_data.get("album")).is_empty()
        })
    }

    /// False while a new song has not yet lasted long enough to be trusted.
    fn song_confirmed(&mut self, song_data: &Value, now_ms: i64) -> bool {
        let id = value_string(song_data.get("videoId"));
        let Some(latest) = self.latest.as_ref() else {
            return true; // the first song has nothing to flicker against
        };
        if value_string(latest.get("videoId")) == id {
            self.pending_song = None;
            return true;
        }
        if self.is_album_refinement(song_data) {
            self.pending_song = None;
            return true;
        }
        let since = match &self.pending_song {
            Some((pending, since)) if *pending == id => *since,
            _ => {
                self.pending_song = Some((id, now_ms));
                now_ms
            }
        };
        let same_title =
            truthy_string(latest.get("title")) == truthy_string(song_data.get("title"));
        let hold = if same_title { SAME_TITLE_HOLD_MS } else { SONG_SWITCH_HOLD_MS };
        if now_ms - since < hold {
            return false;
        }
        self.pending_song = None;
        true
    }

    fn maybe_broadcast(&mut self, song_data: Value, now_ms: i64, messages: &mut Vec<Value>) {
        let previous_video_id = {
            let value = value_string(self.latest.as_ref().and_then(|latest| latest.get("videoId")));
            value.trim().to_string()
        };
        let next_video_id = {
            let value = value_string(song_data.get("videoId"));
            value.trim().to_string()
        };
        let album_refinement = self.is_album_refinement(&song_data);
        let song_changed =
            !next_video_id.is_empty() && next_video_id != previous_video_id && !album_refinement;
        if song_changed {
            self.guard_video_id = Some(next_video_id.clone());
            self.guard_started_at = now_ms;
        }

        let guarded = {
            let is_guarded = self
                .guard_video_id
                .as_ref()
                .map(|id| !next_video_id.is_empty() && *id == next_video_id)
                .unwrap_or(false);
            if !is_guarded {
                song_data
            } else {
                let guard_age = (now_ms - self.guard_started_at).max(0);
                let elapsed = song_data
                    .get("elapsedSeconds")
                    .map(js::js_number)
                    .unwrap_or(f64::NAN);
                let is_paused = song_data
                    .get("isPaused")
                    .map(js::js_truthy)
                    .unwrap_or(false);
                let hold = !is_paused
                    && elapsed.is_finite()
                    && elapsed > NEW_SONG_TIMING_GUARD_MAX_INITIAL_ELAPSED_SECONDS
                    && guard_age <= NEW_SONG_TIMING_GUARD_MS;
                if hold {
                    let mut object = song_data.as_object().cloned().unwrap_or_default();
                    object.insert("elapsedSeconds".into(), json!(0));
                    object.insert("sampledAtMs".into(), js::js_number_to_json(now_ms as f64));
                    Value::Object(object)
                } else {
                    self.guard_video_id = None;
                    self.guard_started_at = 0;
                    song_data
                }
            }
        };

        let comparable = SongSnapshot {
            video_id: value_string(guarded.get("videoId")),
            title: truthy_string(guarded.get("title")),
            artist: truthy_string(guarded.get("artist")),
            album: truthy_string(guarded.get("album")),
            image_src: truthy_string(guarded.get("imageSrc")),
            is_paused: guarded.get("isPaused").map(js::js_truthy).unwrap_or(false),
        };
        let snapshot_changed = self
            .last_snapshot
            .as_ref()
            .map(|last| *last != comparable)
            .unwrap_or(true);
        if snapshot_changed {
            self.last_snapshot = Some(comparable);
            messages.push(json!({"type": "song_updated", "data": guarded.clone()}));
        }

        let elapsed = guarded
            .get("elapsedSeconds")
            .map(js::js_number)
            .unwrap_or(0.0);
        let progress_second = if elapsed.is_finite() && elapsed != 0.0 {
            elapsed.floor() as i64
        } else {
            0
        };
        if self.last_progress_second != Some(progress_second) {
            self.last_progress_second = Some(progress_second);
            messages.push(json!({
                "type": "song_progress",
                "data": {
                    "elapsedSeconds": guarded.get("elapsedSeconds").cloned().unwrap_or(json!(0)),
                    "songDuration": guarded.get("songDuration").cloned().unwrap_or(json!(0)),
                    "videoId": guarded.get("videoId").cloned().unwrap_or(Value::Null),
                    "isPaused": guarded.get("isPaused").map(js::js_truthy).unwrap_or(false),
                    "sampledAtMs": guarded.get("sampledAtMs").cloned().unwrap_or(Value::Null),
                }
            }));
        }

        let paused = guarded.get("isPaused").map(js::js_truthy).unwrap_or(false);
        if self.last_playback_paused != Some(paused) {
            self.last_playback_paused = Some(paused);
            messages.push(json!({"type": "playback_updated", "data": guarded.clone()}));
        }

        self.latest = Some(guarded);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(elapsed: f64, paused: bool) -> Value {
        json!({
            "hasSession": true,
            "isMusicEligible": true,
            "videoId": "vid1",
            "title": "Song",
            "artist": "Artist",
            "album": "Album",
            "imageSrc": "data:image/png;base64,AA==",
            "elapsedSeconds": elapsed,
            "songDuration": 200,
            "isPaused": paused,
            "sampledAtMs": 1000,
        })
    }

    #[test]
    fn new_song_is_held_at_start_and_emits_three_messages() {
        let mut state = SongState::default();
        let messages = state.on_payload(&payload(30.0, false), 1000);
        let types: Vec<&str> = messages
            .iter()
            .map(|m| m["type"].as_str().unwrap())
            .collect();
        assert_eq!(types, vec!["song_updated", "song_progress", "playback_updated"]);
        assert_eq!(messages[0]["data"]["elapsedSeconds"], json!(0));
    }

    #[test]
    fn pause_emits_all_three_again() {
        let mut state = SongState::default();
        state.on_payload(&payload(30.0, false), 1000);
        let messages = state.on_payload(&payload(30.0, true), 1100);
        let types: Vec<&str> = messages
            .iter()
            .map(|m| m["type"].as_str().unwrap())
            .collect();
        assert_eq!(types, vec!["song_updated", "song_progress", "playback_updated"]);
    }

    #[test]
    fn no_session_emits_playback_updated_every_time() {
        let mut state = SongState::default();
        state.on_payload(&payload(30.0, false), 1000);
        let no_session = json!({"hasSession": false, "noSessionReason": "no_sessions"});
        let first = state.on_payload(&no_session, 2000);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0]["type"], "playback_updated");
        assert_eq!(first[0]["data"]["isPaused"], true);
        let second = state.on_payload(&no_session, 3000);
        assert_eq!(second.len(), 1);
    }

    #[test]
    fn resume_after_no_session_emits_song_and_playback_updated() {
        let mut state = SongState::default();
        state.on_payload(&payload(30.0, false), 1000);
        // Session temporarily lost (e.g. player paused/recreated session).
        state.on_payload(
            &json!({"hasSession": false, "noSessionReason": "no_sessions"}),
            2000,
        );
        // Resuming the same song at the same second must still emit both
        // song_updated and playback_updated with isPaused: false.
        let resumed = state.on_payload(&payload(30.0, false), 3000);
        let types: Vec<&str> = resumed
            .iter()
            .map(|m| m["type"].as_str().unwrap())
            .collect();
        assert!(types.contains(&"song_updated"));
        assert!(types.contains(&"playback_updated"));
        assert_eq!(resumed[0]["data"]["isPaused"], json!(false));
    }

    #[test]
    fn late_album_arriving_for_same_track_is_not_held_or_rewound() {
        let mut state = SongState::default();
        let mut first = payload(12.0, false);
        first["videoId"] = json!("vid_no_album");
        first["album"] = json!("");
        state.on_payload(&first, 1000);
        // Clear initial timing guard.
        let mut later = first.clone();
        later["elapsedSeconds"] = json!(15.0);
        state.on_payload(&later, 3000);

        // Album arrives 200 ms later with a new hashed videoId, same title+artist.
        let mut enriched = later.clone();
        enriched["videoId"] = json!("vid_with_album");
        enriched["album"] = json!("Real Album");
        enriched["elapsedSeconds"] = json!(15.2);
        let messages = state.on_payload(&enriched, 3200);
        assert!(
            messages.iter().any(|m| m["type"] == "song_updated"),
            "late album should broadcast immediately without 2.5s SAME_TITLE_HOLD_MS"
        );
        let updated = messages.iter().find(|m| m["type"] == "song_updated").unwrap();
        assert_eq!(updated["data"]["album"], json!("Real Album"));
        assert_eq!(updated["data"]["elapsedSeconds"], json!(15.2));
    }

    #[test]
    fn half_updated_metadata_during_a_skip_is_not_broadcast() {
        let mut state = SongState::default();
        state.on_payload(&payload(30.0, false), 1000);
        let mut mix = payload(31.0, false);
        mix["videoId"] = json!("mix");
        mix["artist"] = json!("Next Artist");
        assert!(state.on_payload(&mix, 2000).is_empty());
        let mut next = payload(0.0, false);
        next["videoId"] = json!("vid2");
        next["title"] = json!("Next Song");
        assert!(state.on_payload(&next, 2250).is_empty());
        let messages = state.on_payload(&next, 2900);
        assert_eq!(messages[0]["data"]["videoId"], json!("vid2"));
    }

    #[test]
    fn error_payloads_are_not_broadcast() {
        let mut state = SongState::default();
        let messages = state.on_payload(&json!({"error": "boom"}), 1000);
        assert!(messages.is_empty());
    }

    #[test]
    fn non_music_sessions_are_ignored() {
        let mut state = SongState::default();
        let mut session = payload(30.0, false);
        session["isMusicEligible"] = json!(false);
        let messages = state.on_payload(&session, 1000);
        assert!(messages.is_empty());
        assert!(state.latest.is_none());
        // A following no-session poll still reaches clients as a pause.
        let no_session = json!({"hasSession": false, "isMusicEligible": false});
        assert!(state.on_payload(&no_session, 2000).is_empty());
    }

    #[test]
    fn materialize_projects_elapsed_and_clamps() {
        let song = json!({"sampledAtMs": 1000, "elapsedSeconds": 10.0, "songDuration": 12.0, "isPaused": false});
        let out = materialize_song_data(&song, 5000);
        assert_eq!(out["elapsedSeconds"], json!(12));
        assert_eq!(out["sampledAtMs"], json!(5000));
    }

    #[test]
    fn materialize_leaves_paused_songs_unchanged() {
        let song = json!({"sampledAtMs": 1000, "elapsedSeconds": 10.0, "songDuration": 100.0, "isPaused": true});
        assert_eq!(materialize_song_data(&song, 5000), song);
    }

    #[test]
    fn normalize_defaults_match_node() {
        let out = normalize_song_data(&json!({"videoId": "x", "title": "T"})).unwrap();
        assert_eq!(out["elapsedSeconds"], json!(0));
        assert_eq!(out["songDuration"], json!(0));
        assert_eq!(out["isPaused"], json!(false));
        assert_eq!(out["isMusicEligible"], Value::Null);
        assert_eq!(out["imageSrc"], json!(""));
        assert_eq!(out["genres"], json!([]));
        assert!(out["sampledAtMs"].is_number());
    }

    #[test]
    fn progress_suppresses_duplicate_seconds() {
        let mut state = SongState::default();
        state.on_payload(&payload(30.0, false), 1000);
        // Guard expired, same second: no song_progress.
        let messages = state.on_payload(&payload(0.4, false), 4000);
        assert!(!messages.iter().any(|m| m["type"] == "song_progress"));
    }
}
