//! Windows SMTC implementation (in-process replacement for the C# helper).
//!
//! [`WindowsMediaSource`] is a blocking WinRT poll loop. The server calls
//! [`MediaSource::next_payload`] repeatedly from one dedicated OS thread; each
//! call waits for the next poll instant and returns one JSON payload. The
//! behaviour mirrors `tools/smtc-bridge-cs/Program.cs` (session ranking, music
//! heuristics, elapsed-time drift, artwork sniffing), reusing the pure helpers
//! from the crate root.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::Value;
use sha1::{Digest, Sha1};

use windows::core::Interface;
use windows::Foundation::{AsyncStatus, EventRegistrationToken, TypedEventHandler};
use windows::Media::Control::{
    CurrentSessionChangedEventArgs, GlobalSystemMediaTransportControlsSession,
    GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
    GlobalSystemMediaTransportControlsSessionTimelineProperties, MediaPropertiesChangedEventArgs,
    PlaybackInfoChangedEventArgs, SessionsChangedEventArgs, TimelinePropertiesChangedEventArgs,
};
use windows::Media::MediaPlaybackType as WinMediaPlaybackType;
use windows::Storage::Streams::{DataReader, IInputStream, IRandomAccessStreamReference};

use crate::{
    cover_aspect_ratio, detect_mime, is_active_status, is_browser_session,
    is_definitely_not_music, is_music_eligible_session, now_ms, prefer_previous_session,
    select_best_session, MediaPlaybackType, MediaSource, PlaybackStatus, SessionSnapshot,
    SmtcPayload, STALE_PLAYING_MS,
};

// ---------------------------------------------------------------------------
// Polling / caching constants (from the C# helper)
// ---------------------------------------------------------------------------

const PLAYING_POLL_INTERVAL: Duration = Duration::from_millis(250);
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(1000);
const MANAGER_TIMEOUT: Duration = Duration::from_millis(5000);
const MANAGER_POLL_STEP: Duration = Duration::from_millis(100);
const ERROR_RETRY_DELAY: Duration = Duration::from_secs(1);
/// How long the last payload is repeated when a session cannot be read for a
/// poll or two, instead of reporting that no media session exists.
const SESSION_GRACE: Duration = Duration::from_secs(2);

/// The C# helper keeps an unbounded `CoverCache`; a small LRU is enough here.
const COVER_CACHE_CAPACITY: usize = 64;
/// Base64-encoded artwork memoised by content hash, so a 4 Hz poll does not
/// re-encode the same image.
const IMAGE_CACHE_CAPACITY: usize = 64;

/// 100 ns ticks between the WinRT `DateTime` epoch (1601-01-01) and the Unix
/// epoch (1970-01-01), in milliseconds.
const FILETIME_UNIX_EPOCH_OFFSET_MS: i64 = 11_644_473_600_000;
const TICKS_PER_SECOND: f64 = 10_000_000.0;

// ---------------------------------------------------------------------------
// WinRT apartment initialisation
// ---------------------------------------------------------------------------

/// `COINIT_MULTITHREADED` from `objbase.h`.
const COINIT_MULTITHREADED: u32 = 0;

#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *const core::ffi::c_void, coinit: u32) -> i32;
}

/// Puts the calling thread in the multi-threaded apartment. `S_FALSE` (already
/// initialised) and `RPC_E_CHANGED_MODE` (someone already made this an STA) are
/// both ignored: the server owns this thread, so in practice it is fresh.
fn initialize_winrt() {
    // SAFETY: CoInitializeEx has no memory-safety preconditions; a null
    // reserved pointer and a valid apartment flag are all it needs.
    unsafe {
        let _ = CoInitializeEx(core::ptr::null(), COINIT_MULTITHREADED);
    }
}

// ---------------------------------------------------------------------------
// Bounded cache
// ---------------------------------------------------------------------------

/// Tiny insertion-ordered map with a fixed capacity; the oldest entry is
/// evicted when full. Lookups refresh recency.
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
            if let Some(position) = self.order.iter().position(|entry| entry == key) {
                self.order.remove(position);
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

// ---------------------------------------------------------------------------
// Event pulse
// ---------------------------------------------------------------------------

/// Condvar-backed replacement for the C# `AsyncPulseSignal`: WinRT event
/// handlers bump the generation, the poll loop waits for a change or timeout.
struct Pulse {
    generation: Mutex<u64>,
    condvar: Condvar,
}

impl Pulse {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            generation: Mutex::new(0),
            condvar: Condvar::new(),
        })
    }

    fn signal(&self) {
        let mut generation = self
            .generation
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *generation = generation.wrapping_add(1);
        drop(generation);
        self.condvar.notify_all();
    }

    fn wait(&self, timeout: Duration) {
        let generation = self
            .generation
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let current = *generation;
        let _ = self
            .condvar
            .wait_timeout_while(generation, timeout, |generation| *generation == current)
            .unwrap_or_else(|error| error.into_inner());
    }
}

// ---------------------------------------------------------------------------
// Media source
// ---------------------------------------------------------------------------

/// Per-session event subscriptions; only the tokens are kept because the
/// event source holds its own reference to each handler.
struct ObservedSession {
    session: GlobalSystemMediaTransportControlsSession,
    timeline: Option<EventRegistrationToken>,
    playback: Option<EventRegistrationToken>,
    media: Option<EventRegistrationToken>,
}

/// In-process SMTC reader. Runs its own blocking WinRT poll loop; the server
/// calls `next_payload` from a dedicated thread.
pub struct WindowsMediaSource {
    initialized: bool,
    manager: Option<GlobalSystemMediaTransportControlsSessionManager>,
    manager_current_session: Option<EventRegistrationToken>,
    manager_sessions: Option<EventRegistrationToken>,
    observed_session: Option<ObservedSession>,
    pulse: Arc<Pulse>,
    /// Earliest instant of the next poll (keeps the C# "emit, then sleep"
    /// cadence without delaying the payload itself).
    next_wake: Option<Instant>,
    cover_cache: BoundedCache<String, String>,
    image_cache: BoundedCache<[u8; 20], String>,
    /// The session chosen on the previous poll: kept while it is still active
    /// so two players claiming playback cannot make the output alternate.
    previous: Option<SessionSnapshot>,
    /// Last payload that carried a session, replayed across a momentary gap.
    last_payload: Option<(Value, Instant)>,
}

impl WindowsMediaSource {
    pub fn new() -> Self {
        Self {
            initialized: false,
            manager: None,
            manager_current_session: None,
            manager_sessions: None,
            observed_session: None,
            pulse: Pulse::new(),
            next_wake: None,
            cover_cache: BoundedCache::new(COVER_CACHE_CAPACITY),
            image_cache: BoundedCache::new(IMAGE_CACHE_CAPACITY),
            previous: None,
            last_payload: None,
        }
    }

    fn wait_for_next_poll(&mut self) {
        if let Some(deadline) = self.next_wake.take() {
            let now = Instant::now();
            if deadline > now {
                self.pulse.wait(deadline - now);
            }
        }
    }

    /// Subscribes to manager-level change events once per acquired manager.
    fn subscribe_manager(&mut self, manager: &GlobalSystemMediaTransportControlsSessionManager) {
        if self.manager_current_session.is_none() {
            let pulse = self.pulse.clone();
            let handler = TypedEventHandler::<
                GlobalSystemMediaTransportControlsSessionManager,
                CurrentSessionChangedEventArgs,
            >::new(move |_, _| {
                pulse.signal();
                Ok(())
            });
            if let Ok(token) = manager.CurrentSessionChanged(&handler) {
                self.manager_current_session = Some(token);
            }
        }
        if self.manager_sessions.is_none() {
            let pulse = self.pulse.clone();
            let handler = TypedEventHandler::<
                GlobalSystemMediaTransportControlsSessionManager,
                SessionsChangedEventArgs,
            >::new(move |_, _| {
                pulse.signal();
                Ok(())
            });
            if let Ok(token) = manager.SessionsChanged(&handler) {
                self.manager_sessions = Some(token);
            }
        }
    }

    /// Mirrors `AttachObservedSession`: re-subscribes only when the selected
    /// session actually changes.
    fn attach_observed_session(
        &mut self,
        session: Option<&GlobalSystemMediaTransportControlsSession>,
    ) {
        let unchanged = match (&self.observed_session, session) {
            (None, None) => true,
            (Some(observed), Some(session)) => observed.session.as_raw() == session.as_raw(),
            _ => false,
        };
        if unchanged {
            return;
        }

        if let Some(observed) = self.observed_session.take() {
            if let Some(token) = observed.timeline {
                let _ = observed.session.RemoveTimelinePropertiesChanged(token);
            }
            if let Some(token) = observed.playback {
                let _ = observed.session.RemovePlaybackInfoChanged(token);
            }
            if let Some(token) = observed.media {
                let _ = observed.session.RemoveMediaPropertiesChanged(token);
            }
        }

        let Some(session) = session else {
            return;
        };

        let pulse = self.pulse.clone();
        let timeline_handler = TypedEventHandler::<
            GlobalSystemMediaTransportControlsSession,
            TimelinePropertiesChangedEventArgs,
        >::new(move |_, _| {
            pulse.signal();
            Ok(())
        });
        let timeline = session.TimelinePropertiesChanged(&timeline_handler).ok();

        let pulse = self.pulse.clone();
        let playback_handler = TypedEventHandler::<
            GlobalSystemMediaTransportControlsSession,
            PlaybackInfoChangedEventArgs,
        >::new(move |_, _| {
            pulse.signal();
            Ok(())
        });
        let playback = session.PlaybackInfoChanged(&playback_handler).ok();

        let pulse = self.pulse.clone();
        let media_handler = TypedEventHandler::<
            GlobalSystemMediaTransportControlsSession,
            MediaPropertiesChangedEventArgs,
        >::new(move |_, _| {
            pulse.signal();
            Ok(())
        });
        let media = session.MediaPropertiesChanged(&media_handler).ok();

        self.observed_session = Some(ObservedSession {
            session: session.clone(),
            timeline,
            playback,
            media,
        });
    }
}

impl Default for WindowsMediaSource {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaSource for WindowsMediaSource {
    fn next_payload(&mut self) -> Option<Value> {
        if !self.initialized {
            initialize_winrt();
            self.initialized = true;
        }
        self.wait_for_next_poll();

        if self.manager.is_none() {
            match request_manager_with_timeout() {
                Ok(manager) => self.manager = Some(manager),
                Err(message) => {
                    self.next_wake = Some(Instant::now() + ERROR_RETRY_DELAY);
                    return Some(
                        SmtcPayload::error(format!("RequestAsync failed: {message}")).to_value(),
                    );
                }
            }
        }

        let manager = self
            .manager
            .as_ref()
            .expect("manager was just acquired")
            .clone();
        self.subscribe_manager(&manager);
        match poll_once(
            &manager,
            self.previous.as_ref(),
            &mut self.cover_cache,
            &mut self.image_cache,
        ) {
            Ok(outcome) => {
                if let Some(selected) = outcome.selected.clone() {
                    self.previous = Some(selected);
                }
                self.attach_observed_session(outcome.observed.as_ref());
                self.next_wake = Some(Instant::now() + outcome.delay);
                let payload = outcome.payload.to_value();
                if outcome.payload.has_session {
                    self.last_payload = Some((payload.clone(), Instant::now()));
                    return Some(payload);
                }
                // A session that vanished for one poll (two players fighting
                // over the OS "current session", or a track change) must not
                // read as "playback stopped": repeat the last known payload
                // for a moment instead. Only while something still plays:
                // when the player was paused (or closed on pause), the stop
                // is real and must reach the client at once.
                if outcome.saw_active_session {
                    if let Some((last, at)) = &self.last_payload {
                        if at.elapsed() < SESSION_GRACE {
                            return Some(last.clone());
                        }
                        self.last_payload = None;
                    }
                } else {
                    self.last_payload = None;
                }
                Some(payload)
            }
            Err(message) => {
                self.next_wake = Some(Instant::now() + IDLE_POLL_INTERVAL);
                let mut payload = SmtcPayload::error(message);
                payload.sampled_at_ms = now_ms();
                Some(payload.to_value())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Manager acquisition
// ---------------------------------------------------------------------------

fn request_manager_with_timeout() -> Result<GlobalSystemMediaTransportControlsSessionManager, String>
{
    let operation = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .map_err(|error| error.to_string())?;
    let mut waited = Duration::ZERO;
    loop {
        let status = operation.Status().map_err(|error| error.to_string())?;
        if status == AsyncStatus::Completed {
            return operation.GetResults().map_err(|error| error.to_string());
        }
        if status == AsyncStatus::Error {
            return Err(operation
                .ErrorCode()
                .map(|code| code.message())
                .unwrap_or_else(|_| "Unknown WinRT error".to_string()));
        }
        if status == AsyncStatus::Canceled {
            return Err("SMTC manager request cancelled".to_string());
        }
        if status != AsyncStatus::Started {
            return Err(format!("Unknown async status: {}", status.0));
        }
        if waited >= MANAGER_TIMEOUT {
            return Err("Timed out waiting for SMTC manager".to_string());
        }
        thread::sleep(MANAGER_POLL_STEP);
        waited += MANAGER_POLL_STEP;
    }
}

// ---------------------------------------------------------------------------
// One poll iteration
// ---------------------------------------------------------------------------

/// A session captured for ranking plus the WinRT objects needed to build the
/// payload (`Thumbnail` is not part of [`SessionSnapshot`]).
struct CapturedSession {
    session: GlobalSystemMediaTransportControlsSession,
    snapshot: SessionSnapshot,
    timeline: GlobalSystemMediaTransportControlsSessionTimelineProperties,
    playback_status: PlaybackStatus,
    thumbnail: Option<IRandomAccessStreamReference>,
}

/// One poll's payload plus the session it came from (for event attachment)
/// and how long to wait before polling again.
struct PollOutcome {
    payload: SmtcPayload,
    delay: Duration,
    observed: Option<GlobalSystemMediaTransportControlsSession>,
    /// Identity of the session the payload came from, carried to the next poll.
    selected: Option<SessionSnapshot>,
    /// Some session was actively playing this poll: a missing payload is then
    /// a momentary gap (track change, session hand-off), not a real stop.
    saw_active_session: bool,
}

fn poll_once(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
    previous: Option<&SessionSnapshot>,
    cover_cache: &mut BoundedCache<String, String>,
    image_cache: &mut BoundedCache<[u8; 20], String>,
) -> Result<PollOutcome, String> {
    let current = manager.GetCurrentSession().ok();
    let sessions = manager
        .GetSessions()
        .map_err(|error| format!("GetSessions failed: {error}"))?;

    let mut candidates: Vec<GlobalSystemMediaTransportControlsSession> = Vec::new();
    if let Some(current) = &current {
        candidates.push(current.clone());
    }
    let count = sessions
        .Size()
        .map_err(|error| format!("GetSessions failed: {error}"))?;
    for index in 0..count {
        let session = match sessions.GetAt(index) {
            Ok(session) => session,
            Err(_) => continue,
        };
        if let Some(current) = &current {
            // The C# helper uses ReferenceEquals; raw COM identity is the
            // closest Rust equivalent (the projection may wrap the same
            // object more than once).
            if current.as_raw() == session.as_raw() {
                continue;
            }
        }
        candidates.push(session);
    }

    if candidates.is_empty() {
        return Ok(PollOutcome {
            payload: SmtcPayload::no_session("no_sessions", now_ms()),
            delay: IDLE_POLL_INTERVAL,
            observed: None,
            selected: None,
            saw_active_session: false,
        });
    }

    let mut captures: Vec<CapturedSession> = Vec::new();
    let mut snapshots: Vec<SessionSnapshot> = Vec::new();
    let mut saw_active_session = false;
    let mut saw_music_typed_session = false;
    for session in &candidates {
        let Some(captured) = capture_session(session) else {
            continue;
        };
        if is_active_status(captured.snapshot.playback_status) {
            saw_active_session = true;
        }
        if is_music_eligible_session(&captured.snapshot) {
            saw_music_typed_session = true;
        }
        snapshots.push(captured.snapshot.clone());
        captures.push(captured);
    }

    let best = prefer_previous_session(&snapshots, select_best_session(&snapshots), previous);
    let Some(best_index) = best else {
        let reason = if saw_active_session {
            if saw_music_typed_session {
                "blocked_music_candidate"
            } else {
                "non_music_playing"
            }
        } else {
            "no_playing_session"
        };
        return Ok(PollOutcome {
            payload: SmtcPayload::no_session(reason, now_ms()),
            delay: IDLE_POLL_INTERVAL,
            observed: None,
            selected: None,
            saw_active_session,
        });
    };

    let captured = &captures[best_index];
    let snapshot = &captured.snapshot;

    let title = snapshot.title.trim().to_string();
    let artist = snapshot.artist.trim().to_string();
    let album = snapshot.album.trim().to_string();
    let source_app = snapshot.source_app.trim().to_string();
    let video_id = stable_video_id(&title, &artist, &album, &source_app);

    let is_paused = captured.playback_status != PlaybackStatus::Playing;
    let delay = if is_paused {
        IDLE_POLL_INTERVAL
    } else {
        PLAYING_POLL_INTERVAL
    };

    let duration = captured
        .timeline
        .EndTime()
        .map(|end| ticks_to_seconds(end.Duration))
        .map_err(|error| format!("EndTime failed: {error}"))?;
    let elapsed = elapsed_seconds(&captured.timeline, captured.playback_status)?;

    // Always re-read the live thumbnail first: some players update title and
    // artist before artwork, and cache-first behaviour would keep the previous
    // song's cover for the whole track.
    let is_browser = is_browser_session(&source_app.to_lowercase());
    let cached_image = if is_browser {
        None
    } else {
        cover_cache.get(&video_id).cloned()
    };
    // Never abort the poll if Windows SMTC fails to stream the thumbnail on a
    // pause/resume or track change: fall back to the cached cover so playback
    // state transitions still reach clients.
    let live_image = read_thumbnail_data_url(captured.thumbnail.as_ref(), image_cache)
        .ok()
        .flatten();
    let image_src = match live_image {
        Some(live) => {
            cover_cache.insert(video_id.clone(), live.clone());
            Some(live)
        }
        None => cached_image,
    };

    // Hysteresis (`prefer_previous_session`) can intentionally keep a
    // previously-eligible music session across a transient read glitch (e.g.
    // unreadable thumbnail on resume). Mark it eligible unless it is definitely
    // non-music so downstream `SongState` does not drop the resume update.
    let is_music_eligible =
        is_music_eligible_session(snapshot) || !is_definitely_not_music(snapshot);

    let payload = SmtcPayload {
        has_session: true,
        is_music_eligible,
        video_id: Some(video_id),
        title: Some(title),
        artist: Some(artist),
        album: Some(album),
        elapsed_seconds: elapsed,
        song_duration: duration,
        is_paused,
        image_src: Some(image_src.unwrap_or_default()),
        source_app_user_model_id: Some(source_app),
        sampled_at_ms: now_ms(),
        error: None,
        ..Default::default()
    };
    Ok(PollOutcome {
        payload,
        delay,
        observed: Some(captured.session.clone()),
        selected: Some(snapshot.clone()),
        saw_active_session: is_active_status(captured.playback_status),
    })
}

fn capture_session(session: &GlobalSystemMediaTransportControlsSession) -> Option<CapturedSession> {
    let playback = session.GetPlaybackInfo().ok()?;
    let timeline = session.GetTimelineProperties().ok()?;
    let media_op = session.TryGetMediaPropertiesAsync().ok()?;
    if !wait_until_complete(|| media_op.Status(), Duration::from_millis(1000)) {
        return None;
    }
    let media = media_op.GetResults().ok()?;

    let playback_status = playback
        .PlaybackStatus()
        .map(map_playback_status)
        .unwrap_or(PlaybackStatus::Unknown);
    let session_playback_type = playback
        .PlaybackType()
        .ok()
        .and_then(|reference| reference.Value().ok())
        .map(map_media_playback_type);
    let media_playback_type = media
        .PlaybackType()
        .ok()
        .and_then(|reference| reference.Value().ok())
        .map(map_media_playback_type);

    let thumbnail = media.Thumbnail().ok();
    let thumbnail_aspect_ratio = thumbnail.as_ref().and_then(read_thumbnail_aspect_ratio);

    // A player paused by another one can keep saying "playing" with a frozen
    // timeline; that stale claim must not compete with the real player.
    let last_updated_age_ms = timeline
        .LastUpdatedTime()
        .ok()
        .filter(|time| time.UniversalTime != 0)
        .map(|time| now_ms() - filetime_to_unix_ms(time.UniversalTime));
    let timeline_stale = playback_status == PlaybackStatus::Playing
        && last_updated_age_ms.map_or(false, |age| age > STALE_PLAYING_MS);

    let snapshot = SessionSnapshot {
        source_app: session
            .SourceAppUserModelId()
            .map(|id| id.to_string())
            .unwrap_or_default(),
        title: media
            .Title()
            .map(|value| value.to_string())
            .unwrap_or_default(),
        artist: media
            .Artist()
            .map(|value| value.to_string())
            .unwrap_or_default(),
        album: media
            .AlbumTitle()
            .map(|value| value.to_string())
            .unwrap_or_default(),
        album_artist: media
            .AlbumArtist()
            .map(|value| value.to_string())
            .unwrap_or_default(),
        album_track_count: media.AlbumTrackCount().unwrap_or(0),
        playback_status,
        media_playback_type,
        session_playback_type,
        duration_seconds: timeline
            .EndTime()
            .map(|end| ticks_to_seconds(end.Duration))
            .unwrap_or(0.0),
        has_thumbnail: thumbnail.is_some(),
        thumbnail_aspect_ratio,
        timeline_stale,
    };

    Some(CapturedSession {
        session: session.clone(),
        snapshot,
        timeline,
        playback_status,
        thumbnail,
    })
}

// ---------------------------------------------------------------------------
// Payload fields
// ---------------------------------------------------------------------------

fn elapsed_seconds(
    timeline: &GlobalSystemMediaTransportControlsSessionTimelineProperties,
    playback_status: PlaybackStatus,
) -> Result<f64, String> {
    let position = timeline
        .Position()
        .map_err(|error| format!("Position failed: {error}"))?;
    let end = timeline
        .EndTime()
        .map_err(|error| format!("EndTime failed: {error}"))?;

    let mut elapsed = ticks_to_seconds(position.Duration);
    let duration = ticks_to_seconds(end.Duration);

    if playback_status == PlaybackStatus::Playing {
        let last_updated = timeline
            .LastUpdatedTime()
            .map_err(|error| format!("LastUpdatedTime failed: {error}"))?;
        // An unset WinRT DateTime projects to 1601, so treat 0 as "unset"
        // rather than reproducing the C# default(DateTimeOffset) comparison.
        if last_updated.UniversalTime != 0 {
            let drift_ms = now_ms() - filetime_to_unix_ms(last_updated.UniversalTime);
            if drift_ms > 0 {
                elapsed += drift_ms as f64 / 1000.0;
            }
        }
    }

    if duration > 0.0 {
        elapsed = elapsed.min(duration);
    }
    Ok(elapsed.max(0.0))
}

fn stable_video_id(title: &str, artist: &str, album: &str, source_app: &str) -> String {
    let raw = format!("{source_app}\n{title}\n{artist}\n{album}");
    let digest = Sha1::digest(raw.as_bytes());
    let mut out = String::with_capacity(40);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn ticks_to_seconds(ticks: i64) -> f64 {
    ticks as f64 / TICKS_PER_SECOND
}

fn filetime_to_unix_ms(universal_time: i64) -> i64 {
    universal_time / 10_000 - FILETIME_UNIX_EPOCH_OFFSET_MS
}

fn map_playback_status(
    status: GlobalSystemMediaTransportControlsSessionPlaybackStatus,
) -> PlaybackStatus {
    if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing {
        PlaybackStatus::Playing
    } else if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused {
        PlaybackStatus::Paused
    } else if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Stopped {
        PlaybackStatus::Stopped
    } else if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Opened {
        PlaybackStatus::Opened
    } else if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Closed {
        PlaybackStatus::Closed
    } else if status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Changing {
        PlaybackStatus::Changing
    } else {
        PlaybackStatus::Unknown
    }
}

fn map_media_playback_type(playback_type: WinMediaPlaybackType) -> MediaPlaybackType {
    if playback_type == WinMediaPlaybackType::Music {
        MediaPlaybackType::Music
    } else if playback_type == WinMediaPlaybackType::Video {
        MediaPlaybackType::Video
    } else if playback_type == WinMediaPlaybackType::Image {
        MediaPlaybackType::Image
    } else {
        MediaPlaybackType::Other
    }
}

// ---------------------------------------------------------------------------
// Artwork
// ---------------------------------------------------------------------------

/// Reads the whole thumbnail and returns a `data:` URL. Cached by content hash
/// so repeated polls of the same artwork only sniff and encode once.
fn read_thumbnail_data_url(
    thumbnail: Option<&IRandomAccessStreamReference>,
    image_cache: &mut BoundedCache<[u8; 20], String>,
) -> Result<Option<String>, String> {
    let Some(thumbnail) = thumbnail else {
        return Ok(None);
    };
    let operation = thumbnail
        .OpenReadAsync()
        .map_err(|error| format!("Thumbnail open failed: {error}"))?;
    if !wait_until_complete(|| operation.Status(), Duration::from_millis(500)) {
        return Err("Thumbnail open timed out".to_string());
    }
    let stream = operation
        .GetResults()
        .map_err(|error| format!("Thumbnail open failed: {error}"))?;
    let size = stream
        .Size()
        .map_err(|error| format!("Thumbnail size failed: {error}"))?;
    if size == 0 {
        return Ok(None);
    }

    let input: IInputStream = stream
        .cast()
        .map_err(|error| format!("Thumbnail stream failed: {error}"))?;
    let reader = DataReader::CreateDataReader(&input)
        .map_err(|error| format!("Thumbnail reader failed: {error}"))?;
    let load = reader
        .LoadAsync(size.min(u32::MAX as u64) as u32)
        .map_err(|error| format!("Thumbnail read failed: {error}"))?;
    if !wait_until_complete(|| load.Status(), Duration::from_millis(1000)) {
        let _ = reader.Close();
        return Err("Thumbnail read timed out".to_string());
    }
    let loaded = load
        .GetResults()
        .map_err(|error| format!("Thumbnail read failed: {error}"))?;
    let mut buffer = vec![0u8; loaded as usize];
    let result = reader
        .ReadBytes(&mut buffer)
        .map_err(|error| format!("Thumbnail read failed: {error}"));
    let _ = reader.Close();
    result?;

    let hash = content_hash(&buffer);
    if let Some(cached) = image_cache.get(&hash) {
        return Ok(Some(cached.clone()));
    }
    let mime = detect_mime(&buffer);
    let encoded = base64::engine::general_purpose::STANDARD.encode(&buffer);
    let data_url = format!("data:{mime};base64,{encoded}");
    image_cache.insert(hash, data_url.clone());
    Ok(Some(data_url))
}

/// Reads up to 64 KiB of the thumbnail header (enough for PNG/GIF/WebP and
/// JPEGs whose SOF marker follows EXIF/DQT metadata) with bounded timeouts.
fn read_thumbnail_aspect_ratio(thumbnail: &IRandomAccessStreamReference) -> Option<f64> {
    const MAX_HEADER_BYTES: u64 = 65_536;
    let operation = thumbnail.OpenReadAsync().ok()?;
    if !wait_until_complete(|| operation.Status(), Duration::from_millis(500)) {
        return None;
    }
    let stream = operation.GetResults().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 {
        return None;
    }
    let header_size = size.min(MAX_HEADER_BYTES) as u32;

    let input: IInputStream = stream.cast().ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    let load = reader.LoadAsync(header_size).ok()?;
    if !wait_until_complete(|| load.Status(), Duration::from_millis(200)) {
        return None;
    }
    let loaded = load.GetResults().ok()?;
    let mut header = vec![0u8; loaded as usize];
    let result = reader.ReadBytes(&mut header);
    let _ = reader.Close();
    result.ok()?;
    cover_aspect_ratio(&header)
}

/// Polls a WinRT async status until it leaves `Started` or the timeout fires.
fn wait_until_complete(
    mut status: impl FnMut() -> windows::core::Result<AsyncStatus>,
    timeout: Duration,
) -> bool {
    let started = Instant::now();
    loop {
        match status() {
            Ok(current) if current == AsyncStatus::Started => {
                if started.elapsed() >= timeout {
                    return false;
                }
                thread::sleep(Duration::from_millis(10));
            }
            _ => return true,
        }
    }
}

fn content_hash(data: &[u8]) -> [u8; 20] {
    let digest = Sha1::digest(data);
    let mut hash = [0u8; 20];
    hash.copy_from_slice(&digest);
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_id_matches_the_reference_vectors() {
        assert_eq!(
            stable_video_id("Title", "Artist", "Album", "Spotify.exe"),
            "63d81249aacf47ee142943c7684c3703188626cd"
        );
        assert_eq!(
            stable_video_id("夜に駆ける", "YOASOBI", "THE BOOK", "Chrome"),
            "f2ce68b9a97b2417248a3651d4b7d95665c6832a"
        );
    }

    #[test]
    fn timespan_ticks_are_100ns() {
        assert_eq!(ticks_to_seconds(10_000_000), 1.0);
        assert_eq!(ticks_to_seconds(0), 0.0);
    }

    #[test]
    fn filetime_converts_to_unix_milliseconds() {
        // 1970-01-01 in the 1601-based epoch.
        assert_eq!(
            filetime_to_unix_ms(FILETIME_UNIX_EPOCH_OFFSET_MS * 10_000),
            0
        );
    }

    #[test]
    fn bounded_cache_evicts_the_oldest_entry() {
        let mut cache = BoundedCache::new(2);
        cache.insert("a", 1);
        cache.insert("b", 2);
        assert_eq!(cache.get(&"a"), Some(&1));
        cache.insert("c", 3);
        assert_eq!(cache.get(&"b"), None);
        assert_eq!(cache.get(&"a"), Some(&1));
        assert_eq!(cache.get(&"c"), Some(&3));
    }

    #[test]
    #[ignore = "requires a live SMTC session manager"]
    fn live_smoke() {
        let mut source = WindowsMediaSource::new();
        for _ in 0..2 {
            let mut payload = source.next_payload().expect("windows source never ends");
            if let Some(image) = payload.get_mut("imageSrc") {
                let length = image.as_str().map(str::len).unwrap_or(0);
                *image = Value::String(format!("<{length} bytes>"));
            }
            println!("{payload}");
        }
    }
}
