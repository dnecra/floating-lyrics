//! Tray action: ask the lyrics server for the next lyrics candidate.
//!
//! The server exposes `GET /api/v1/lyrics/candidate?offset=N`. A successful
//! swap is broadcast as `lyrics_updated`, so the overlay page updates on its
//! own. The displayed lyrics start at candidate 0, so the first click asks for
//! 1 and later clicks walk the list, wrapping around with the reported total.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::Value;

/// `(video_id, next_offset)` tracked across tray clicks.
static NEXT: Mutex<(String, usize)> = Mutex::new((String::new(), 1));
static BUSY: AtomicBool = AtomicBool::new(false);
static AGENT: OnceLock<ureq::Agent> = OnceLock::new();

fn http_agent() -> &'static ureq::Agent {
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            // A 404 carries the candidate count, which is needed to wrap around.
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into()
    })
}

struct BusyGuard;

impl Drop for BusyGuard {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

/// Swaps to the next lyrics candidate against `base_url` (e.g. `http://127.0.0.1:1312`).
/// Blocking (provider lookups): call from a worker thread.
pub fn swap_lyrics_candidate(base_url: &str) -> Result<String, String> {
    if BUSY.swap(true, Ordering::SeqCst) {
        return Err("already changing lyrics".into());
    }
    let _guard = BusyGuard;

    let base = base_url.trim_end_matches('/');
    let agent = http_agent();

    let (status, song) = get_json(agent, &format!("{base}/api/v1/song"))?;
    if status != 200 {
        return Err("no song is playing".into());
    }
    let field = |key: &str| {
        song.get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let video_id = field("videoId");
    let artist = field("artist");
    let title = field("title");
    let album = field("album");
    let duration = song
        .get("songDuration")
        .and_then(Value::as_f64)
        .unwrap_or_default();
    if video_id.is_empty() || artist.is_empty() || title.is_empty() {
        return Err("no song is playing".into());
    }

    let offset = {
        let mut slot = NEXT.lock().unwrap_or_else(|error| error.into_inner());
        if slot.0 != video_id {
            *slot = (video_id.clone(), 1);
        }
        slot.1
    };

    let url = |offset: usize| {
        format!(
            "{base}/api/v1/lyrics/candidate?videoId={}&artist={}&title={}&album={}&duration={}&offset={offset}",
            encode(&video_id),
            encode(&artist),
            encode(&title),
            encode(&album),
            duration
        )
    };

    let (status, mut body) = get_json(agent, &url(offset))?;
    let mut chosen = body
        .get("candidateOffset")
        .and_then(Value::as_u64)
        .unwrap_or(offset as u64);
    let mut total = body
        .get("totalCandidates")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mut success = body
        .get("success")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    // Past the last candidate: wrap around to the first one.
    if !success && status == 404 && total > 0 && offset != 0 {
        let (_, wrapped) = get_json(agent, &url(0))?;
        success = wrapped
            .get("success")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if success {
            chosen = wrapped
                .get("candidateOffset")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            total = wrapped
                .get("totalCandidates")
                .and_then(Value::as_u64)
                .unwrap_or(total);
            body = wrapped;
        }
    }

    if !success {
        let error = body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("no alternate lyrics");
        return Err(error.to_string());
    }

    let mut slot = NEXT.lock().unwrap_or_else(|error| error.into_inner());
    *slot = (
        video_id,
        if total > 0 {
            (chosen as usize + 1) % total as usize
        } else {
            1
        },
    );
    Ok(format!("Lyrics {} of {}", chosen + 1, total.max(1)))
}

fn get_json(agent: &ureq::Agent, url: &str) -> Result<(u16, Value), String> {
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| format!("lyrics server unreachable: {error}"))?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .read_json::<Value>()
        .unwrap_or(Value::Null);
    Ok((status, body))
}

/// Percent-encodes a query value (RFC 3986 unreserved characters stay as-is).
fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values_are_percent_encoded() {
        assert_eq!(encode("simple-title_1.0~"), "simple-title_1.0~");
        assert_eq!(encode("a b&c=d/ü"), "a%20b%26c%3Dd%2F%C3%BC");
    }
}
