//! Shared HTTP surface for lyrics: fetch, candidates, translation exclusions
//! and the image proxy.
//!
//! Both `lyric-server` and `yt-share-server` mount exactly these routes, so
//! the wire behaviour of the lyrics API cannot drift between the two apps.
//! Everything app-specific (song state, queue, relay, static files) stays in
//! the app and only enters here through [`LyricsHost`].

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use parking_lot::RwLock;
use serde_json::{json, Value};
use tokio::sync::broadcast;

use lyrics_core::js::{js_number_to_json, js_parse_float, js_parse_int};
use lyrics_core::pipeline::{Broadcast, FetchOptions, Pipeline};
use lyrics_core::text::normalize_excluded_language_codes;

pub mod image_proxy;

pub use image_proxy::{
    is_private_host, ImageError, ImageProxy, ImageProxyConfig, ImageResult,
};

/// What the shared handlers need from an app's state.
///
/// The app implements this for its own `AppState`; the blanket impl below lets
/// it pass `Arc<AppState>` as the axum state, which is what both servers do.
pub trait LyricsHost: Send + Sync + 'static {
    fn pipeline(&self) -> Arc<Pipeline>;
    /// Fan-out used by the pipeline's `lyrics_updated` push.
    fn lyrics_broadcast(&self) -> Broadcast;
    fn translation_excluded(&self) -> Arc<RwLock<Vec<String>>>;
    fn image_proxy(&self) -> Arc<ImageProxy>;
    /// `Some(false)` disables lyrics for this video.
    ///
    /// Only `lyric-server` has a song-state machine that can answer this;
    /// `yt-share-server` keeps the default (`None` = allow).
    fn music_eligible(&self, _video_id: &str) -> Option<bool> {
        None
    }
}

impl<T: LyricsHost> LyricsHost for Arc<T> {
    fn pipeline(&self) -> Arc<Pipeline> {
        (**self).pipeline()
    }

    fn lyrics_broadcast(&self) -> Broadcast {
        (**self).lyrics_broadcast()
    }

    fn translation_excluded(&self) -> Arc<RwLock<Vec<String>>> {
        (**self).translation_excluded()
    }

    fn image_proxy(&self) -> Arc<ImageProxy> {
        (**self).image_proxy()
    }

    fn music_eligible(&self, video_id: &str) -> Option<bool> {
        (**self).music_eligible(video_id)
    }
}

/// `Broadcast` callback backed by an app's broadcast channel, skipping
/// serialization when nobody is connected.
pub fn broadcast_from(tx: &broadcast::Sender<String>) -> Broadcast {
    let tx = tx.clone();
    Arc::new(move |message: Value| {
        if tx.receiver_count() == 0 {
            return;
        }
        if let Ok(text) = serde_json::to_string(&message) {
            let _ = tx.send(text);
        }
    })
}

/// The lyrics routes, ready to merge into an app router that is still missing
/// its state.
pub fn routes<S: LyricsHost + Clone>() -> Router<S> {
    Router::new()
        .route("/api/v1/lyrics", get(api_lyrics::<S>))
        .route("/api/v1/lyrics/candidate", get(api_lyrics_candidate::<S>))
        .route(
            "/api/v1/preferences/translation-exclusions",
            get(get_translation_exclusions::<S>).post(post_translation_exclusions::<S>),
        )
        .route("/api/v1/image-proxy", get(api_image_proxy::<S>))
}

// ----- helpers --------------------------------------------------------------

/// First value wins, matching `new URLSearchParams` lookups in Hono.
fn parse_query(raw: Option<&str>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(raw) = raw {
        for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
            map.entry(key.to_string())
                .or_insert_with(|| value.to_string());
        }
    }
    map
}

fn param<'a>(params: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    params.get(key).map(|value| value.as_str())
}

fn json_response(status: StatusCode, value: Value) -> Response {
    (status, Json(value)).into_response()
}

fn requested_excluded_languages<S: LyricsHost>(
    params: &HashMap<String, String>,
    state: &S,
) -> Vec<String> {
    let requested = normalize_excluded_language_codes(
        param(params, "translationExclude")
            .map(|value| Value::String(value.to_string()))
            .as_ref(),
    );
    if requested.is_empty() {
        state.translation_excluded().read().clone()
    } else {
        requested
    }
}

// ----- handlers -------------------------------------------------------------

async fn api_lyrics<S: LyricsHost + Clone>(State(state): State<S>, uri: Uri) -> Response {
    let params = parse_query(uri.query());
    let video_id = param(&params, "videoId").unwrap_or("").to_string();
    let artist = param(&params, "artist").unwrap_or("").to_string();
    let title = param(&params, "title").unwrap_or("").to_string();
    let album = param(&params, "album").unwrap_or("").to_string();
    let duration = js_parse_float(param(&params, "duration").unwrap_or("0"));
    let excluded = requested_excluded_languages(&params, &state);

    if video_id.is_empty() || title.is_empty() {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": "Missing required parameters: videoId, title"}),
        );
    }
    if state.music_eligible(&video_id) == Some(false) {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({"success": false, "error": "Lyrics disabled for non-music session"}),
        );
    }

    let pipeline = state.pipeline();
    let broadcast = state.lyrics_broadcast();
    let options = FetchOptions {
        excluded_languages: excluded,
    };
    let backfill_pipeline = Arc::clone(&pipeline);
    let backfill_broadcast = Arc::clone(&broadcast);
    let backfill_options = options.clone();
    let backfill_video_id = video_id.clone();
    let backfill_artist = artist.clone();
    let backfill_title = title.clone();
    let backfill_album = album.clone();
    // Detached from the connection: a client disconnect must not abort the
    // fetch, the cache write or the lyrics_updated broadcast (Node behaviour).
    let handle = tokio::spawn(async move {
        pipeline
            .fetch_lyrics(
                &video_id,
                &artist,
                &title,
                &album,
                duration,
                Some(&broadcast),
                &options,
            )
            .await
    });
    match handle.await {
        Ok(result) => {
            if result.success
                && result.cached
                && (backfill_album.trim().is_empty() || backfill_artist.trim().is_empty())
            {
                let has_str = |key: &str| {
                    result
                        .data
                        .as_ref()
                        .and_then(|d| d.get(key))
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
                };
                let missing_album = backfill_album.trim().is_empty() && !has_str("albumName");
                let missing_artist = backfill_artist.trim().is_empty() && !has_str("artistName");
                if missing_album || missing_artist {
                    tokio::spawn(async move {
                        backfill_pipeline
                            .backfill_missing_metadata(
                                &backfill_video_id,
                                &backfill_artist,
                                &backfill_title,
                                duration,
                                &backfill_broadcast,
                                &backfill_options,
                            )
                            .await;
                    });
                }
            }
            let status = if result.success {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            };
            json_response(status, result.to_json())
        }
        Err(error) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": error.to_string()}),
        ),
    }
}

async fn api_lyrics_candidate<S: LyricsHost + Clone>(State(state): State<S>, uri: Uri) -> Response {
    let params = parse_query(uri.query());
    let video_id = param(&params, "videoId").unwrap_or("").to_string();
    let artist = param(&params, "artist").unwrap_or("").to_string();
    let title = param(&params, "title").unwrap_or("").to_string();
    let album = param(&params, "album").unwrap_or("").to_string();
    let duration = js_parse_float(param(&params, "duration").unwrap_or("0"));
    let offset_number = match param(&params, "offset") {
        Some(raw) => js_parse_int(raw, 10)
            .map(|value| value as f64)
            .unwrap_or(f64::NAN),
        None => 0.0,
    };
    let safe_offset = if offset_number.is_finite() {
        offset_number.max(0.0) as i64
    } else {
        0
    };
    let excluded = requested_excluded_languages(&params, &state);

    if video_id.is_empty() || title.is_empty() {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": "Missing required parameters: videoId, title"}),
        );
    }
    if state.music_eligible(&video_id) == Some(false) {
        return json_response(
            StatusCode::NOT_FOUND,
            json!({
                "success": false,
                "error": "Lyrics disabled for non-music session",
                "candidateOffset": js_number_to_json(offset_number),
                "totalCandidates": 0
            }),
        );
    }

    let pipeline = state.pipeline();
    let broadcast = state.lyrics_broadcast();
    let options = FetchOptions {
        excluded_languages: excluded,
    };
    let handle = tokio::spawn(async move {
        pipeline
            .fetch_lyrics_candidate(
                &video_id,
                &artist,
                &title,
                &album,
                duration,
                safe_offset,
                Some(&broadcast),
                &options,
            )
            .await
    });
    match handle.await {
        Ok(result) => {
            let status = if result.success {
                StatusCode::OK
            } else {
                StatusCode::NOT_FOUND
            };
            json_response(status, result.to_json())
        }
        Err(error) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": error.to_string()}),
        ),
    }
}

async fn get_translation_exclusions<S: LyricsHost + Clone>(State(state): State<S>) -> Response {
    let languages = state.translation_excluded().read().clone();
    json_response(
        StatusCode::OK,
        json!({"success": true, "languages": languages}),
    )
}

async fn post_translation_exclusions<S: LyricsHost + Clone>(
    State(state): State<S>,
    body: Bytes,
) -> Response {
    // Invalid JSON is swallowed and clears the list, matching the Node quirk.
    let payload: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let selected = payload
        .get("languages")
        .filter(|value| !value.is_null())
        .or_else(|| payload.get("translationExclude").filter(|value| !value.is_null()))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let normalized = normalize_excluded_language_codes(Some(&selected));
    *state.translation_excluded().write() = normalized.clone();
    state.lyrics_broadcast()(json!({
        "type": "translation_exclusions_updated",
        "data": {"languages": normalized}
    }));
    json_response(
        StatusCode::OK,
        json!({"success": true, "languages": normalized}),
    )
}

async fn api_image_proxy<S: LyricsHost + Clone>(State(state): State<S>, uri: Uri) -> Response {
    let params = parse_query(uri.query());
    let url = param(&params, "url").unwrap_or("").to_string();
    if url.is_empty() {
        return json_response(
            StatusCode::BAD_REQUEST,
            json!({"error": "URL parameter is required"}),
        );
    }

    let proxy = state.image_proxy();
    if proxy.config().block_private_ranges {
        if let Ok(parsed) = url::Url::parse(&url) {
            if let Some(host) = parsed.host_str() {
                if is_private_host(host) {
                    return json_response(
                        StatusCode::FORBIDDEN,
                        json!({"error": "Failed to fetch image", "message": "Private address blocked"}),
                    );
                }
            }
        }
    }

    let handle = tokio::spawn(async move { proxy.fetch_image(&url).await });
    match handle.await {
        Ok(Ok(result)) => Response::builder()
            .status(StatusCode::OK)
            .header(axum::http::header::CONTENT_TYPE, result.content_type)
            .header(axum::http::header::CACHE_CONTROL, "public, max-age=3600")
            .header(
                axum::http::header::CONTENT_LENGTH,
                result.data.len().to_string(),
            )
            .body(axum::body::Body::from(result.data))
            .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response()),
        Ok(Err(error)) => json_response(
            StatusCode::from_u16(error.status.unwrap_or(500))
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            json!({"error": "Failed to fetch image", "message": error.message}),
        ),
        Err(error) => json_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "Failed to fetch image", "message": error.to_string()}),
        ),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_parsing_keeps_first_value_and_decodes_plus() {
        let params = parse_query(Some("a=1&a=2&b=hello+world&c=%E4%B8%96"));
        assert_eq!(params.get("a").map(String::as_str), Some("1"));
        assert_eq!(params.get("b").map(String::as_str), Some("hello world"));
        assert_eq!(params.get("c").map(String::as_str), Some("世"));
    }
}