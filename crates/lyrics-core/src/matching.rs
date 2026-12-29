//! Matching and ranking helpers from `lib/lyrics.js`.

use serde_json::{Map, Value};

use crate::js;
use crate::text::{jaro_winkler, js_string_or_empty};

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object().and_then(|o| o.get(key))
}

/// How precisely a lyric payload is timed, following lrc.red's model: its
/// track JSON reports `sync` as `"word"`, `"line"` or `"none"`, and its TTML
/// uses the same names as timing values.
///
/// The ordering is deliberate: `Word < Line < None`, so sorting by the enum
/// puts word-synced lyrics first and plain text last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum LyricSync {
    Word,
    Line,
    None,
}

impl LyricSync {
    /// Parses lrc.red's track `sync` field.
    pub fn from_track_sync(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "word" => Self::Word,
            "line" => Self::Line,
            _ => Self::None,
        }
    }

    /// Parses lrc.red's TTML `lrc:timing` attribute (`Word`/`Line`/`None`).
    pub fn from_ttml_timing(value: &str) -> Self {
        Self::from_track_sync(value)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Word => "word",
            Self::Line => "line",
            Self::None => "none",
        }
    }

    pub fn is_synced(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// The sync level of a lyric record or candidate, in lrc.red's terms.
///
/// Word-synced payloads win, then line-synced ones. Enhanced LRC stored under
/// `syncedLyrics` counts as word-synced even before it is split.
pub fn lyric_sync(item: &Value) -> LyricSync {
    let truthy = |key: &str| field(item, key).map(js::js_truthy).unwrap_or(false);
    if truthy("wordSyncedLyrics") || truthy("wordSyncLyrics") || truthy("wordSynced") {
        return LyricSync::Word;
    }
    let synced = ["syncLyrics", "syncedLyrics", "synced"]
        .into_iter()
        .find(|key| truthy(key));
    if let Some(key) = synced {
        if let Some(Value::String(text)) = field(item, key) {
            if crate::lrc::has_word_sync_tags(text) {
                return LyricSync::Word;
            }
            // Plain text stashed under a synced field is still plain lyrics.
            if !crate::lrc::has_timed_lines(text) {
                return LyricSync::None;
            }
        }
        return LyricSync::Line;
    }
    LyricSync::None
}

fn string_field(value: &Value, key: &str) -> String {
    js_string_or_empty(field(value, key))
}

/// `normalizeTitleForComparison(title)`.
pub fn normalize_title_for_comparison(title: &str) -> String {
    let lowered = title.to_lowercase();
    let mut out = String::with_capacity(lowered.len());
    let mut pending_space = false;
    for c in lowered.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(c);
        } else {
            pending_space = true;
        }
    }
    out
}

/// `computeTitleMatchScore(searchTitle, candidateTitle)`.
pub fn compute_title_match_score(search_title: &str, candidate_title: &str) -> f64 {
    let search_normalized = normalize_title_for_comparison(search_title);
    let candidate_normalized = normalize_title_for_comparison(candidate_title);
    if search_normalized.is_empty() || candidate_normalized.is_empty() {
        return 0.0;
    }
    if search_normalized == candidate_normalized {
        return 10.0;
    }
    let mut score = jaro_winkler(&search_normalized, &candidate_normalized) * 5.0;
    if candidate_normalized.contains(&search_normalized)
        || search_normalized.contains(&candidate_normalized)
    {
        score += 1.5;
    }
    score
}

fn duration_of(item: &Value) -> f64 {
    field(item, "duration").map(js::js_number).unwrap_or(0.0)
}

fn get_f64(item: &Value, key: &str) -> f64 {
    field(item, key).map(js::js_number).unwrap_or(0.0)
}

/// `filterLyricsResults(results, searchArtist, searchTitle, searchDuration)`.
pub fn filter_lyrics_results(
    results: &[Value],
    search_artist: &str,
    search_title: &str,
    search_duration: f64,
) -> Vec<Value> {
    if results.is_empty() {
        return Vec::new();
    }
    let title_only = search_artist.trim().is_empty();
    let artist_tokens: Vec<String> = search_artist
        .to_lowercase()
        .split(['&', ','])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let mut filtered: Vec<Value> = results
        .iter()
        .filter(|item| {
            if field(item, "instrumental").map(js::js_truthy).unwrap_or(false) {
                return false;
            }
            if title_only {
                let track_name = {
                    let name = string_field(item, "trackName");
                    if !name.is_empty() {
                        name
                    } else {
                        let n = string_field(item, "name");
                        if !n.is_empty() {
                            n
                        } else {
                            string_field(item, "title")
                        }
                    }
                };
                if compute_title_match_score(search_title, &track_name) < 4.0 {
                    return false;
                }
                let item_duration = duration_of(item);
                if search_duration > 0.0
                    && item_duration != 0.0
                    && (item_duration - search_duration).abs() > 15.0
                {
                    return false;
                }
                return true;
            }
            let item_artist = string_field(item, "artistName").to_lowercase();
            if item_artist.is_empty() {
                return false;
            }
            for token in &artist_tokens {
                if !token.is_empty() && item_artist.contains(token.as_str()) {
                    return true;
                }
            }
            jaro_winkler(&search_artist.to_lowercase(), &item_artist) >= 0.8
        })
        .map(|item| {
            let track_name = {
                let name = string_field(item, "trackName");
                if !name.is_empty() {
                    name
                } else {
                    let n = string_field(item, "name");
                    if !n.is_empty() {
                        n
                    } else {
                        string_field(item, "title")
                    }
                }
            };
            let title_score = compute_title_match_score(search_title, &track_name);
            let item_duration = duration_of(item);
            let duration_delta = if search_duration > 0.0 && item_duration != 0.0 {
                (item_duration - search_duration).abs()
            } else {
                f64::INFINITY
            };
            let mut object = item.as_object().cloned().unwrap_or_default();
            object.insert(
                "__titleMatchScore".into(),
                js::js_number_to_json(title_score),
            );
            object.insert(
                "__durationDelta".into(),
                js::js_number_to_json(duration_delta),
            );
            Value::Object(object)
        })
        .collect();

    js::js_sort_by(&mut filtered, |a, b| {
        let score_delta = get_f64(b, "__titleMatchScore") - get_f64(a, "__titleMatchScore");
        if score_delta.abs() > 0.01 {
            return score_delta;
        }
        let sync_delta = lyric_sync(a) as i32 - lyric_sync(b) as i32;
        if sync_delta != 0 {
            return sync_delta as f64;
        }
        let a_duration = duration_of(a);
        let b_duration = duration_of(b);
        if search_duration > 0.0 && a_duration != 0.0 && b_duration != 0.0 {
            let da = if get_f64(a, "__durationDelta").is_finite() {
                get_f64(a, "__durationDelta")
            } else {
                let diff = a_duration - search_duration;
                if diff.is_nan() { 0.0 } else { diff.abs() }
            };
            let db = if get_f64(b, "__durationDelta").is_finite() {
                get_f64(b, "__durationDelta")
            } else {
                let diff = b_duration - search_duration;
                if diff.is_nan() { 0.0 } else { diff.abs() }
            };
            return da - db;
        }
        0.0
    });
    filtered
}

/// `selectBestMatch(candidates, searchDuration)`.
pub fn select_best_match(candidates: &[Value], search_duration: f64) -> Option<Value> {
    if candidates.is_empty() {
        return None;
    }
    let mut synced: Vec<Value> = candidates
        .iter()
        .filter(|item| lyric_sync(item).is_synced())
        .cloned()
        .collect();
    if !synced.is_empty() {
        js::js_sort_by(&mut synced, |a, b| {
            // Word-synced lyrics first, then line-synced ones.
            let sync_delta = lyric_sync(a) as i32 - lyric_sync(b) as i32;
            if sync_delta != 0 {
                return sync_delta as f64;
            }
            let score_delta = get_f64(b, "__titleMatchScore") - get_f64(a, "__titleMatchScore");
            if score_delta.abs() > 0.01 {
                return score_delta;
            }
            if search_duration > 0.0 {
                return (duration_of(a) - search_duration).abs()
                    - (duration_of(b) - search_duration).abs();
            }
            0.0
        });
        return synced.into_iter().next();
    }
    if search_duration > 0.0 {
        let mut by_duration: Vec<Value> = candidates
            .iter()
            .filter(|item| duration_of(item) != 0.0)
            .cloned()
            .collect();
        js::js_sort_by(&mut by_duration, |a, b| {
            let score_delta = get_f64(b, "__titleMatchScore") - get_f64(a, "__titleMatchScore");
            if score_delta.abs() > 0.01 {
                return score_delta;
            }
            (duration_of(a) - search_duration).abs() - (duration_of(b) - search_duration).abs()
        });
        if let Some(first) = by_duration.into_iter().next() {
            return Some(first);
        }
    }
    candidates.first().cloned()
}

/// `normalizeTitleForLyricsFallback(title)`.
pub fn normalize_title_for_lyrics_fallback(title: &str) -> String {
    static PAREN: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let paren = PAREN.get_or_init(|| regex::Regex::new(r"\s*\([^)]*\)").expect("valid paren regex"));
    let cleaned = paren.replace_all(title, "");
    let cleaned = cleaned
        .split(|c| matches!(c, '-' | '\u{2013}' | '\u{2014}'))
        .next()
        .unwrap_or("");
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `getLyricsProvider(...values)`.
pub fn get_lyrics_provider(values: &[Option<&Value>]) -> String {
    for value in values.iter().flatten() {
        if let Value::String(s) = value {
            if !s.trim().is_empty() {
                return s.trim().to_lowercase();
            }
        }
        if let Value::Object(_) = value {
            if let Some(Value::String(provider)) = field(value, "provider") {
                if !provider.trim().is_empty() {
                    return provider.trim().to_lowercase();
                }
            }
        }
    }
    "lrclib".to_string()
}

/// `withLyricsProvider(data, provider)`.
pub fn with_lyrics_provider(data: &Value, provider: &str) -> Value {
    if !data.is_object() {
        return data.clone();
    }
    let mut object = data.as_object().cloned().unwrap_or_default();
    let resolved = get_lyrics_provider(&[Some(&Value::String(provider.to_string())), Some(data)]);
    object.insert("provider".into(), Value::String(resolved));
    crate::lrc::normalize_lyrics_data_for_cache(&Value::Object(object))
}

pub fn has_synced_lyrics(data: &Value) -> bool {
    lyric_sync(data).is_synced()
}

pub fn has_any_lyrics(data: &Value) -> bool {
    has_synced_lyrics(data) || field(data, "plainLyrics").map(js::js_truthy).unwrap_or(false)
}

/// `buildLyricsCandidateKey(item)`.
pub fn build_lyrics_candidate_key(item: &Value) -> String {
    let provider = get_lyrics_provider(&[Some(item)]);
    let artist = string_field(item, "artistName").trim().to_lowercase();
    let title = {
        let track = string_field(item, "trackName");
        let value = if !track.is_empty() {
            track
        } else {
            let name = string_field(item, "name");
            if !name.is_empty() {
                name
            } else {
                string_field(item, "title")
            }
        };
        value.trim().to_lowercase()
    };
    let duration = duration_of(item);
    let sync = lyric_sync(item);
    let plain = field(item, "plainLyrics").map(js::js_truthy).unwrap_or(false);
    serde_json::json!([provider, artist, title, duration, sync.as_str(), plain]).to_string()
}

fn timestamp_tag_regex() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    // Both LRC forms: `[mm:ss.xx]` (line) and `<mm:ss.xx>` (word).
    RE.get_or_init(|| regex::Regex::new(r"\[[^\]]*\]|<[^>]*>").expect("valid timestamp regex"))
}

/// The candidate's lyric text without timestamps, lowercased and
/// whitespace-collapsed. Two candidates with the same fingerprint are the
/// same lyrics, even when their timestamps or metadata durations differ.
pub fn lyrics_text_fingerprint(item: &Value) -> Option<String> {
    let text = [
        "wordSyncedLyrics",
        "wordSyncLyrics",
        "wordSynced",
        "syncLyrics",
        "syncedLyrics",
        "synced",
    ]
    .iter()
    .find_map(|key| field(item, key))
    .and_then(|value| value.as_str())?;
    let without_tags = timestamp_tag_regex().replace_all(text, " ");
    let normalized = without_tags
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    (!normalized.is_empty()).then_some(normalized)
}

/// `isLyricsCandidateUsable(item, duration)`.
pub fn is_lyrics_candidate_usable(item: &Value, duration: f64) -> bool {
    let item_duration = duration_of(item);
    if lyric_sync(item).is_synced() {
        if duration > 0.0 && item_duration != 0.0 && (item_duration - duration).abs() > 15.0 {
            return false;
        }
        return true;
    }
    duration == 0.0
        || item_duration == 0.0
        || (item_duration - duration).abs() <= 15.0
}

/// `buildLyricsDataFromCandidate(item)`.
///
/// Only timed lyrics are carried over: word-synced first, then line-synced.
/// Plain lyrics are blocked here, not just later in the pipeline.
pub fn build_lyrics_data_from_candidate(item: &Value) -> Value {
    let mut object = Map::new();
    object.insert(
        "provider".into(),
        Value::String(get_lyrics_provider(&[Some(item)])),
    );
    for key in ["wordSyncedLyrics", "wordSyncLyrics", "wordSynced"] {
        if let Some(value) = field(item, key) {
            object.insert("wordSyncedLyrics".into(), value.clone());
            break;
        }
    }
    for key in ["syncLyrics", "syncedLyrics", "synced"] {
        if let Some(value) = field(item, key) {
            object.insert("syncedLyrics".into(), value.clone());
            break;
        }
    }
    for (target, keys) in [
        ("albumName", ["albumName", "album"].as_slice()),
        ("artistName", ["artistName", "artist"].as_slice()),
    ] {
        for key in keys {
            if let Some(Value::String(text)) = field(item, key) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    object.insert(target.into(), Value::String(trimmed.to_string()));
                    break;
                }
            }
        }
    }
    crate::lrc::normalize_lyrics_data_for_cache(&Value::Object(object))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sync_model_follows_lrc_red() {
        assert_eq!(LyricSync::from_track_sync("word"), LyricSync::Word);
        assert_eq!(LyricSync::from_track_sync("line"), LyricSync::Line);
        assert_eq!(LyricSync::from_track_sync("none"), LyricSync::None);
        assert_eq!(LyricSync::from_ttml_timing("Word"), LyricSync::Word);
        assert!(LyricSync::Word < LyricSync::Line);
        assert!(LyricSync::Line < LyricSync::None);

        assert_eq!(
            lyric_sync(&json!({"wordSyncedLyrics": "[00:01.00] <00:01.00> a"})),
            LyricSync::Word
        );
        assert_eq!(
            lyric_sync(&json!({"syncedLyrics": "[00:01.00] a"})),
            LyricSync::Line
        );
        // Plain text under a synced field is still plain lyrics.
        assert_eq!(
            lyric_sync(&json!({"syncedLyrics": "just words"})),
            LyricSync::None
        );
        assert_eq!(
            lyric_sync(&json!({"plainLyrics": "just words"})),
            LyricSync::None
        );
    }

    #[test]
    fn title_normalization() {
        assert_eq!(normalize_title_for_comparison("Hello, World!"), "hello world");
        assert_eq!(normalize_title_for_comparison("  A  B  "), "a b");
        assert_eq!(normalize_title_for_comparison("Café"), "caf");
    }

    #[test]
    fn fallback_title_cleanup() {
        assert_eq!(normalize_title_for_lyrics_fallback("Song (Remastered)"), "Song");
        assert_eq!(normalize_title_for_lyrics_fallback("Song - Live"), "Song");
        assert_eq!(normalize_title_for_lyrics_fallback("A – B"), "A");
        assert_eq!(normalize_title_for_lyrics_fallback("Plain"), "Plain");
    }

    #[test]
    fn filters_by_artist() {
        let results = vec![
            json!({"artistName": "The Beatles", "trackName": "Help", "duration": 140, "syncedLyrics": "x"}),
            json!({"artistName": "Other", "trackName": "Help", "duration": 140}),
        ];
        let filtered = filter_lyrics_results(&results, "Beatles, Something", "Help", 140.0);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0]["artistName"], "The Beatles");
    }

    #[test]
    fn candidate_key_is_stable() {
        let a = json!({"provider": "lrclib", "artistName": "A", "trackName": "T", "duration": 12.0, "syncedLyrics": "x"});
        let b = json!({"provider": "LRCLIB", "artistName": " a ", "trackName": "t ", "duration": 12, "syncedLyrics": "x"});
        assert_eq!(build_lyrics_candidate_key(&a), build_lyrics_candidate_key(&b));
    }

    #[test]
    fn duration_tolerance_for_synced_candidates() {
        let item = json!({"syncedLyrics": "x", "duration": 100});
        assert!(is_lyrics_candidate_usable(&item, 110.0));
        assert!(!is_lyrics_candidate_usable(&item, 116.0));
    }

    #[test]
    fn lyric_text_fingerprint_ignores_timestamps() {
        let a = json!({"syncedLyrics": "[00:01.00] Hello world"});
        let b = json!({"syncedLyrics": "[00:01.05] hello   world"});
        let enhanced = json!({"wordSyncedLyrics": "[00:01.00] <00:01.00> Hello <00:01.50> world"});
        let other = json!({"syncedLyrics": "[00:01.00] Hello there"});
        assert_eq!(lyrics_text_fingerprint(&a), lyrics_text_fingerprint(&b));
        assert_eq!(lyrics_text_fingerprint(&a), lyrics_text_fingerprint(&enhanced));
        assert_ne!(lyrics_text_fingerprint(&a), lyrics_text_fingerprint(&other));
    }
}
