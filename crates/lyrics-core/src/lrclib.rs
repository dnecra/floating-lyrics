//! LRCLIB search client with the same short-lived cache as the Node server.

use std::sync::Mutex;

use indexmap::IndexMap;
use serde_json::Value;

const LRCLIB_SEARCH_CACHE_MAX_ENTRIES: usize = 200;
const LRCLIB_SEARCH_CACHE_TTL_MS: i64 = 5 * 60 * 1000;
const LRCLIB_REQUEST_TIMEOUT_MS: u64 = 8000;
/// Upper bound for one lookup, retries and queueing included.
const LRCLIB_TOTAL_BUDGET_MS: u64 = 10_000;
const LRCLIB_MAX_ATTEMPTS: usize = 3;
const LRCLIB_RETRY_DELAY_MS: u64 = 350;
const LRCLIB_MAX_RETRY_AFTER_SECS: u64 = 3;
const LRCLIB_MAX_CONCURRENT: usize = 4;
/// LRCLIB asks clients to identify themselves. Put your project URL here.
const LRCLIB_USER_AGENT: &str = concat!("lyrics-core/", env!("CARGO_PKG_VERSION"));

pub struct LrclibClient {
    http: reqwest::Client,
    base_url: String,
    cache: Mutex<IndexMap<String, (Value, i64)>>,
    permits: tokio::sync::Semaphore,
}

impl LrclibClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(LRCLIB_REQUEST_TIMEOUT_MS))
            .user_agent(LRCLIB_USER_AGENT)
            .build()
            .unwrap_or_default();
        Self {
            http,
            base_url: base_url.into(),
            cache: Mutex::new(IndexMap::new()),
            permits: tokio::sync::Semaphore::new(LRCLIB_MAX_CONCURRENT),
        }
    }

    fn build_url(&self, title: &str, artist: &str, album: &str) -> String {
        let mut parts = Vec::new();
        if !artist.trim().is_empty() {
            parts.push(format!("artist_name={}", form_encode(artist)));
        }
        parts.push(format!("track_name={}", form_encode(title)));
        if !album.is_empty() {
            parts.push(format!("album_name={}", form_encode(album)));
        }
        format!(
            "{}/api/search?{}",
            self.base_url.trim_end_matches('/'),
            parts.join("&")
        )
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}{path}", self.base_url.trim_end_matches('/'))
    }

    /// `searchLRCLib(searchTitle, searchArtist, album)`.
    ///
    /// `None` means the lookup failed; `Some(vec![])` means nothing matched.
    pub async fn search(&self, title: &str, artist: &str, album: &str) -> Option<Vec<Value>> {
        self.fetch(self.build_url(title, artist, album)).await
    }

    /// Full-text search (`?q=`): tolerant of metadata split the wrong way.
    pub async fn search_query(&self, query: &str) -> Option<Vec<Value>> {
        let url = self.endpoint(&format!("/api/search?q={}", form_encode(query)));
        self.fetch(url).await
    }

    /// Exact signature lookup (`/api/get`, duration matched within 2 s).
    pub async fn get(
        &self,
        title: &str,
        artist: &str,
        album: &str,
        duration: f64,
    ) -> Option<Vec<Value>> {
        let mut url = self.endpoint(&format!(
            "/api/get?artist_name={}&track_name={}&duration={}",
            form_encode(artist),
            form_encode(title),
            duration.round()
        ));
        if !album.is_empty() {
            url.push_str(&format!("&album_name={}", form_encode(album)));
        }
        self.fetch(url).await
    }

    fn cached(&self, url: &str) -> Option<Vec<Value>> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let (data, timestamp) = cache.get(url)?;
        if crate::cache::now_ms() - timestamp >= LRCLIB_SEARCH_CACHE_TTL_MS {
            return None;
        }
        data.as_array().cloned()
    }

    fn remember(&self, url: String, results: &[Value]) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= LRCLIB_SEARCH_CACHE_MAX_ENTRIES {
            cache.shift_remove_index(0);
        }
        cache.insert(url, (Value::Array(results.to_vec()), crate::cache::now_ms()));
    }

    async fn fetch(&self, url: String) -> Option<Vec<Value>> {
        if let Some(results) = self.cached(&url) {
            return Some(results);
        }
        let budget = std::time::Duration::from_millis(LRCLIB_TOTAL_BUDGET_MS);
        let results = tokio::time::timeout(budget, self.fetch_with_retry(&url))
            .await
            .ok()
            .flatten()?;
        self.remember(url, &results);
        Some(results)
    }

    async fn fetch_with_retry(&self, url: &str) -> Option<Vec<Value>> {
        let _permit = self.permits.acquire().await.ok()?;
        for attempt in 0..LRCLIB_MAX_ATTEMPTS {
            let mut delay =
                std::time::Duration::from_millis(LRCLIB_RETRY_DELAY_MS * (attempt as u64 + 1));
            let response = self
                .http
                .get(url)
                .header("Accept", "application/json")
                .send()
                .await;
            if let Ok(response) = response {
                let status = response.status().as_u16();
                if status == 404 {
                    return Some(Vec::new());
                }
                if status == 429 || status >= 500 {
                    let retry_after = response
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok());
                    if let Some(seconds) = retry_after {
                        delay = std::time::Duration::from_secs(
                            seconds.min(LRCLIB_MAX_RETRY_AFTER_SECS),
                        );
                    }
                } else if !(200..300).contains(&status) {
                    return None;
                } else {
                    // A truncated body is as transient as a dropped connection.
                    match response.json::<Value>().await {
                        Ok(Value::Array(items)) => return Some(items),
                        Ok(item @ Value::Object(_)) => return Some(vec![item]),
                        Ok(_) => return Some(Vec::new()),
                        Err(_) => {}
                    }
                }
            }
            if attempt + 1 < LRCLIB_MAX_ATTEMPTS {
                tokio::time::sleep(delay).await;
            }
        }
        None
    }
}

/// `URLSearchParams` / `application/x-www-form-urlencoded` encoding.
pub fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_encoding_matches_url_search_params() {
        assert_eq!(form_encode("a b"), "a+b");
        assert_eq!(form_encode("ü&="), "%C3%BC%26%3D");
        assert_eq!(form_encode("a*b-c._"), "a*b-c._");
    }
}
