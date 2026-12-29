//! Disk + memory caches, byte-compatible with the Node implementation.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use serde_json::{Map, Value};

use crate::lrc::{normalize_lyrics_data_for_cache, sanitize_lyrics_cache_data};
use crate::video_id::is_safe_video_id;

pub const ROMANIZATION_CACHE_SUFFIX: &str = ".romanized.json";
pub const TRANSLATION_CACHE_SUFFIX: &str = ".translated.en.json";

/// Shortest videoId prefix used in a readable cache file name.
const CACHE_ID_MIN_CHARS: usize = 6;
/// Longest artist/title component kept in a readable cache file name.
const CACHE_NAME_MAX_CHARS: usize = 40;

/// Turns free-form metadata into a lowercase, filename-safe component:
/// alphanumerics are kept, runs of everything else become one `_`.
fn sanitize_cache_component(input: &str) -> String {
    let mut out = String::new();
    let mut chars = 0;
    let mut separator = false;
    for c in input.chars() {
        if chars >= CACHE_NAME_MAX_CHARS {
            break;
        }
        if c.is_alphanumeric() {
            for lower in c.to_lowercase() {
                out.push(lower);
                chars += 1;
            }
            separator = false;
        } else if !separator && !out.is_empty() {
            out.push('_');
            separator = true;
            chars += 1;
        }
    }
    let trimmed = out.trim_end_matches('_');
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Milliseconds since the Unix epoch, mirroring `Date.now()`.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn number(value: f64) -> Value {
    crate::js::js_number_to_json(value)
}

/// Counter for unique temp-file names, so concurrent writers of the same
/// cache key cannot clobber each other's partial file.
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

async fn write_json_atomically(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let text = format!("{}\n", serde_json::to_string_pretty(value)?);
    let unique = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!(
        "{}.{}.{}.tmp",
        std::process::id(),
        unique,
        path.extension().and_then(|e| e.to_str()).unwrap_or("json")
    ));
    tokio::fs::write(&tmp, text).await?;
    if let Err(error) = tokio::fs::rename(&tmp, path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(error);
    }
    Ok(())
}

/// Bounded in-memory cache with least-recently-used eviction.
///
/// Every hit promotes its entry, and eviction only runs once the capacity is
/// exceeded, trimming back to 90% so the sort is amortized instead of paid on
/// every insert.
struct MemoryCache {
    entries: HashMap<String, MemoryEntry>,
    capacity: usize,
    clock: u64,
}

struct MemoryEntry {
    value: Arc<Value>,
    last_used: u64,
}

impl MemoryCache {
    fn new(capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            capacity,
            clock: 0,
        }
    }

    fn get(&mut self, key: &str) -> Option<Arc<Value>> {
        self.clock += 1;
        let clock = self.clock;
        let entry = self.entries.get_mut(key)?;
        entry.last_used = clock;
        Some(Arc::clone(&entry.value))
    }

    fn set(&mut self, key: String, value: Arc<Value>) {
        self.clock += 1;
        let last_used = self.clock;
        self.entries.insert(key, MemoryEntry { value, last_used });
        self.evict();
    }

    fn remove(&mut self, key: &str) {
        self.entries.remove(key);
    }

    fn evict(&mut self) {
        if self.capacity == 0 {
            self.entries.clear();
            return;
        }
        if self.entries.len() <= self.capacity {
            return;
        }
        let target = (self.capacity - self.capacity / 10).max(1);
        let mut ages: Vec<(u64, String)> = self
            .entries
            .iter()
            .map(|(key, entry)| (entry.last_used, key.clone()))
            .collect();
        ages.sort_unstable_by_key(|(age, _)| *age);
        let remove_count = self.entries.len() - target;
        for (_, key) in ages.into_iter().take(remove_count) {
            self.entries.remove(&key);
        }
    }
}

/// Shared mapping from a videoId to its readable lyrics cache file, so the
/// main cache and the derived romanization/translation files for one song
/// always share the same name stem.
#[derive(Default)]
pub struct CacheNaming {
    paths: Mutex<HashMap<String, PathBuf>>,
}

impl CacheNaming {
    pub fn new() -> Self {
        Self::default()
    }

    /// The main lyrics cache file for `video_id`, once resolved.
    pub fn path(&self, video_id: &str) -> Option<PathBuf> {
        self.paths.lock().get(video_id).cloned()
    }

    /// Records the main lyrics cache file for `video_id`.
    pub fn record(&self, video_id: &str, path: PathBuf) {
        self.paths.lock().insert(video_id.to_string(), path);
    }

    /// File name of a derived cache: the lyrics file stem plus `suffix`
    /// (`artist-title-123abc.romanized.json`). Falls back to the legacy
    /// `<videoId><suffix>` name until the lyrics file has been resolved.
    pub fn sidecar_path(&self, dir: &Path, video_id: &str, suffix: &str) -> PathBuf {
        match self
            .path(video_id)
            .and_then(|path| path.file_stem().map(|stem| stem.to_owned()))
        {
            Some(stem) => dir.join(format!("{}{suffix}", stem.to_string_lossy())),
            None => dir.join(format!("{video_id}{suffix}")),
        }
    }

    /// The pre-existing hash-named sidecar, kept as a read fallback.
    pub fn legacy_sidecar_path(&self, dir: &Path, video_id: &str, suffix: &str) -> PathBuf {
        dir.join(format!("{video_id}{suffix}"))
    }
}

/// The main lyrics cache (`artist-title-<id prefix>.json`, plus the legacy
/// `<videoId>.json` and single-file formats).
pub struct LyricsCache {
    dir: PathBuf,
    memory: Mutex<MemoryCache>,
    /// Readable file names shared with the derived caches.
    naming: Arc<CacheNaming>,
    /// The legacy `lyrics-cache.json` map, read once on first miss.
    legacy: tokio::sync::OnceCell<HashMap<String, Value>>,
    /// Bumped on every save. A slow fetch that started earlier can read it
    /// before writing and notice that a newer entry (for example a picked
    /// lyrics candidate) already landed, so it must not overwrite it.
    generations: Mutex<HashMap<String, u64>>,
}

impl LyricsCache {
    pub fn new(
        dir: impl Into<PathBuf>,
        max_memory_entries: usize,
        naming: Arc<CacheNaming>,
    ) -> Self {
        Self {
            dir: dir.into(),
            memory: Mutex::new(MemoryCache::new(max_memory_entries)),
            naming,
            legacy: tokio::sync::OnceCell::new(),
            generations: Mutex::new(HashMap::new()),
        }
    }

    /// Monotonic per-`video_id` save counter (0 before the first save).
    pub fn generation(&self, video_id: &str) -> u64 {
        self.generations
            .lock()
            .get(video_id)
            .copied()
            .unwrap_or(0)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub async fn init(&self) -> std::io::Result<()> {
        tokio::fs::create_dir_all(&self.dir).await
    }

    pub fn memory_get(&self, video_id: &str) -> Option<Arc<Value>> {
        self.memory.lock().get(video_id)
    }

    fn memory_set(&self, video_id: &str, entry: Arc<Value>) {
        self.memory.lock().set(video_id.to_string(), entry);
    }

    fn sanitized_entry(entry: &Value) -> Value {
        let mut sanitized = entry.as_object().cloned().unwrap_or_default();
        let data = sanitize_lyrics_cache_data(entry.get("data").unwrap_or(&Value::Null));
        sanitized.insert("data".into(), data);
        Value::Object(sanitized)
    }

    /// `loadLyricsCacheEntryFromDisk(videoId)`.
    pub async fn load(&self, video_id: &str) -> Option<Arc<Value>> {
        if !is_safe_video_id(video_id) {
            return None;
        }
        if let Some(cached) = self.memory_get(video_id) {
            return Some(cached);
        }

        // Old flat name, still used by migrated entries.
        let flat = self.dir.join(format!("{video_id}.json"));
        if let Some(entry) = self.load_file(video_id, &flat).await {
            return Some(entry);
        }

        // Readable name: `artist-title-<id prefix>.json`.
        if let Some(path) = self.naming.path(video_id) {
            if let Some(entry) = self.load_file(video_id, &path).await {
                return Some(entry);
            }
        }
        if let Some(path) = self.find_readable(video_id).await {
            if let Some(entry) = self.load_file(video_id, &path).await {
                self.naming.record(video_id, path);
                return Some(entry);
            }
        }

        // Legacy single-file cache, migrated on first hit. It is parsed once;
        // later misses never touch the file again.
        let legacy_entry = self.legacy_entries().await.get(video_id)?.clone();
        if !legacy_entry
            .get("timestamp")
            .map(crate::js::js_truthy)
            .unwrap_or(false)
        {
            return None;
        }
        let entry = Arc::new(Self::sanitized_entry(&legacy_entry));
        self.memory_set(video_id, Arc::clone(&entry));
        let _ = write_json_atomically(&flat, &entry).await;
        Some(entry)
    }

    async fn load_file(&self, video_id: &str, path: &Path) -> Option<Arc<Value>> {
        let raw = tokio::fs::read_to_string(path).await.ok()?;
        let entry: Value = serde_json::from_str(&raw).ok()?;
        if !entry.get("timestamp").map(crate::js::js_truthy).unwrap_or(false) {
            return None;
        }
        let entry = Arc::new(Self::sanitized_entry(&entry));
        self.memory_set(video_id, Arc::clone(&entry));
        Some(entry)
    }

    /// Finds a readable cache file whose id suffix is a prefix of `video_id`.
    async fn find_readable(&self, video_id: &str) -> Option<PathBuf> {
        let total = video_id.chars().count();
        let min = CACHE_ID_MIN_CHARS.min(total).max(1);
        let suffixes: Vec<String> = (min..=total)
            .map(|len| format!("-{}", video_id.chars().take(len).collect::<String>()))
            .collect();
        let mut dir = tokio::fs::read_dir(&self.dir).await.ok()?;
        let mut candidates = Vec::new();
        while let Ok(Some(entry)) = dir.next_entry().await {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(stem) = name.strip_suffix(".json") else {
                continue;
            };
            if stem.ends_with(".romanized") || stem.ends_with(".translated.en") {
                continue;
            }
            if suffixes.iter().any(|suffix| stem.ends_with(suffix)) {
                candidates.push(entry.path());
            }
        }
        for path in candidates {
            let Ok(raw) = tokio::fs::read_to_string(&path).await else {
                continue;
            };
            let Ok(entry) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            if entry.get("videoId").and_then(|v| v.as_str()) == Some(video_id) {
                return Some(path);
            }
        }
        None
    }

    async fn legacy_entries(&self) -> &HashMap<String, Value> {
        self.legacy
            .get_or_init(|| async {
                let path = self.dir.join("lyrics-cache.json");
                tokio::fs::read_to_string(path)
                    .await
                    .ok()
                    .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                    .and_then(|parsed| parsed.as_object().cloned())
                    .map(|entries| entries.into_iter().collect())
                    .unwrap_or_default()
            })
            .await
    }

    /// `saveLyricsCacheEntryToDisk(videoId, entry)`; also fills the memory cache.
    pub async fn save(
        &self,
        video_id: &str,
        artist: &str,
        title: &str,
        entry: Arc<Value>,
    ) -> std::io::Result<()> {
        if !is_safe_video_id(video_id) || entry.is_null() {
            return Ok(());
        }
        self.memory_set(video_id, Arc::clone(&entry));
        *self
            .generations
            .lock()
            .entry(video_id.to_string())
            .or_default() += 1;
        // When the player omits artist metadata (e.g. title-only SMTC reports),
        // prefer the matched artist stored inside the lyrics payload so cache
        // files and their sidecars are not named `unknown-<title>-<id>`.
        let effective_artist = if artist.trim().is_empty() {
            entry
                .get("data")
                .and_then(|d| d.get("artistName"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(artist)
        } else {
            artist
        };
        let base = format!(
            "{}-{}",
            sanitize_cache_component(effective_artist),
            sanitize_cache_component(title)
        );
        let old_path = self.naming.path(video_id);
        let path = self.resolve_save_path(video_id, &base).await;
        write_json_atomically(&path, &entry).await?;
        self.naming.record(video_id, path.clone());
        // If this entry moved from e.g. `unknown-<title>-<id>.json` to a real
        // `<artist>-<title>-<id>.json`, migrate its sidecars and drop the old file.
        if let Some(old) = old_path {
            if old != path {
                if let (Some(old_stem), Some(new_stem)) = (old.file_stem(), path.file_stem()) {
                    for suffix in [ROMANIZATION_CACHE_SUFFIX, TRANSLATION_CACHE_SUFFIX] {
                        let old_sidecar =
                            self.dir.join(format!("{}{suffix}", old_stem.to_string_lossy()));
                        let new_sidecar =
                            self.dir.join(format!("{}{suffix}", new_stem.to_string_lossy()));
                        if old_sidecar != new_sidecar && old_sidecar.exists() && !new_sidecar.exists()
                        {
                            let _ = tokio::fs::rename(&old_sidecar, &new_sidecar).await;
                        }
                    }
                }
                let _ = tokio::fs::remove_file(old).await;
            }
        }
        // Drop the old flat name once the readable file is safely written.
        let flat = self.dir.join(format!("{video_id}.json"));
        if flat != path {
            let _ = tokio::fs::remove_file(flat).await;
        }
        Ok(())
    }

    /// Picks the readable file for `video_id`, growing the id suffix only when
    /// another song already uses the same name.
    async fn resolve_save_path(&self, video_id: &str, base: &str) -> PathBuf {
        let total = video_id.chars().count();
        let mut len = CACHE_ID_MIN_CHARS.min(total).max(1);
        loop {
            let prefix: String = video_id.chars().take(len).collect();
            let path = self.dir.join(format!("{base}-{prefix}.json"));
            match tokio::fs::read_to_string(&path).await {
                Err(_) => return path,
                Ok(raw) => {
                    let same = serde_json::from_str::<Value>(&raw)
                        .ok()
                        .and_then(|entry| {
                            entry
                                .get("videoId")
                                .and_then(|v| v.as_str())
                                .map(|id| id == video_id)
                        })
                        .unwrap_or(false);
                    if same {
                        return path;
                    }
                }
            }
            if len < total {
                len += 1;
            } else {
                // Same visible name and full id prefix: use a counter.
                let mut counter = 1;
                loop {
                    let path = self.dir.join(format!("{base}-{video_id}-{counter}.json"));
                    if tokio::fs::metadata(&path).await.is_err() {
                        return path;
                    }
                    counter += 1;
                }
            }
        }
    }
}

/// Romanization cache (`<lyrics file stem>.romanized.json`).
pub struct RomanizationCache {
    dir: PathBuf,
    memory: Mutex<MemoryCache>,
    naming: Arc<CacheNaming>,
}

impl RomanizationCache {
    pub fn new(dir: impl Into<PathBuf>, max_entries: usize, naming: Arc<CacheNaming>) -> Self {
        Self {
            dir: dir.into(),
            memory: Mutex::new(MemoryCache::new(max_entries)),
            naming,
        }
    }

    pub async fn get(&self, video_id: &str) -> Option<Arc<Value>> {
        if !is_safe_video_id(video_id) {
            return None;
        }
        {
            let mut memory = self.memory.lock();
            if let Some(entry) = memory.get(video_id) {
                if entry.get("timestamp").map(|v| v.is_number()).unwrap_or(false) {
                    return Some(entry);
                }
                memory.remove(video_id);
            }
        }
        let path = self
            .naming
            .sidecar_path(&self.dir, video_id, ROMANIZATION_CACHE_SUFFIX);
        let raw = match tokio::fs::read_to_string(&path).await {
            Ok(raw) => raw,
            Err(_) => {
                let legacy = self
                    .naming
                    .legacy_sidecar_path(&self.dir, video_id, ROMANIZATION_CACHE_SUFFIX);
                if legacy == path {
                    return None;
                }
                tokio::fs::read_to_string(legacy).await.ok()?
            }
        };
        let parsed: Value = serde_json::from_str(&raw).ok()?;
        if !parsed
            .get("timestamp")
            .map(|v| v.is_number())
            .unwrap_or(false)
            || !parsed.get("data").map(|v| v.is_object()).unwrap_or(false)
        {
            return None;
        }
        let entry = Arc::new(serde_json::json!({
            "timestamp": parsed["timestamp"],
            "data": normalize_lyrics_data_for_cache(&parsed["data"]),
        }));
        self.memory
            .lock()
            .set(video_id.to_string(), Arc::clone(&entry));
        Some(entry)
    }

    pub async fn set(&self, video_id: &str, data: &Value, source_hash: Option<&str>) {
        if !is_safe_video_id(video_id) {
            return;
        }
        let mut entry = serde_json::json!({
            "timestamp": number(now_ms() as f64),
            "data": normalize_lyrics_data_for_cache(data),
        });
        if let Some(hash) = source_hash {
            entry
                .as_object_mut()
                .map(|o| o.insert("sourceHash".into(), Value::String(hash.to_string())));
        }
        let entry = Arc::new(entry);
        self.memory
            .lock()
            .set(video_id.to_string(), Arc::clone(&entry));
        let path = self
            .naming
            .sidecar_path(&self.dir, video_id, ROMANIZATION_CACHE_SUFFIX);
        let _ = write_json_atomically(&path, &entry).await;
    }
}

/// Translation cache (`<lyrics file stem>.translated.en.json`).
pub struct TranslationCache {
    dir: PathBuf,
    memory: Mutex<MemoryCache>,
    naming: Arc<CacheNaming>,
}

impl TranslationCache {
    pub fn new(dir: impl Into<PathBuf>, max_entries: usize, naming: Arc<CacheNaming>) -> Self {
        Self {
            dir: dir.into(),
            memory: Mutex::new(MemoryCache::new(max_entries)),
            naming,
        }
    }

    pub async fn get(&self, video_id: &str) -> Option<Arc<Value>> {
        if !is_safe_video_id(video_id) {
            return None;
        }
        {
            let mut memory = self.memory.lock();
            if let Some(entry) = memory.get(video_id) {
                if entry.get("timestamp").map(|v| v.is_number()).unwrap_or(false) {
                    return Some(entry);
                }
                memory.remove(video_id);
            }
        }
        let path = self
            .naming
            .sidecar_path(&self.dir, video_id, TRANSLATION_CACHE_SUFFIX);
        let raw = match tokio::fs::read_to_string(&path).await {
            Ok(raw) => raw,
            Err(_) => {
                let legacy = self
                    .naming
                    .legacy_sidecar_path(&self.dir, video_id, TRANSLATION_CACHE_SUFFIX);
                if legacy == path {
                    return None;
                }
                tokio::fs::read_to_string(legacy).await.ok()?
            }
        };
        let parsed: Value = serde_json::from_str(&raw).ok()?;
        if !parsed
            .get("timestamp")
            .map(|v| v.is_number())
            .unwrap_or(false)
            || !parsed.get("data").map(|v| v.is_object()).unwrap_or(false)
        {
            return None;
        }
        let entry = Arc::new(serde_json::json!({
            "timestamp": parsed["timestamp"],
            "data": parsed["data"],
        }));
        self.memory
            .lock()
            .set(video_id.to_string(), Arc::clone(&entry));
        Some(entry)
    }

    pub async fn set(&self, video_id: &str, data: &Value, source_hash: Option<&str>) {
        if !is_safe_video_id(video_id) {
            return;
        }
        let mut entry = serde_json::json!({
            "timestamp": number(now_ms() as f64),
            "data": data,
        });
        if let Some(hash) = source_hash {
            entry
                .as_object_mut()
                .map(|o| o.insert("sourceHash".into(), Value::String(hash.to_string())));
        }
        let entry = Arc::new(entry);
        self.memory
            .lock()
            .set(video_id.to_string(), Arc::clone(&entry));
        let path = self
            .naming
            .sidecar_path(&self.dir, video_id, TRANSLATION_CACHE_SUFFIX);
        let _ = write_json_atomically(&path, &entry).await;
    }
}

/// Builds a lyrics cache entry, preserving the Node field order and adding
/// the videoId needed to resolve readable file names.
pub fn lyrics_cache_entry(
    video_id: &str,
    data: &Value,
    provider: &str,
    matched_candidate: Option<&str>,
) -> Value {
    let mut map = Map::new();
    map.insert("data".into(), data.clone());
    map.insert("timestamp".into(), number(now_ms() as f64));
    map.insert("provider".into(), Value::String(provider.to_string()));
    map.insert(
        "matchedCandidate".into(),
        matched_candidate
            .map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null),
    );
    map.insert("videoId".into(), Value::String(video_id.to_string()));
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn writes_pretty_json_with_trailing_newline() {
        let dir = std::env::temp_dir().join(format!("lyrics-cache-test-{}", now_ms()));
        let cache = LyricsCache::new(&dir, 300, Arc::new(CacheNaming::new()));
        cache.init().await.unwrap();
        let entry = Arc::new(lyrics_cache_entry(
            "abc",
            &serde_json::json!({"syncedLyrics": "[00:01.00] x", "provider": "lrclib"}),
            "lrclib",
            None,
        ));
        cache
            .save("abc", "Artist", "Song", Arc::clone(&entry))
            .await
            .unwrap();
        let raw = tokio::fs::read_to_string(dir.join("artist-song-abc.json"))
            .await
            .unwrap();
        assert!(raw.ends_with('\n'));
        assert!(raw.contains("  \"data\""));
        let loaded = cache.load("abc").await.unwrap();
        assert_eq!(loaded["provider"], "lrclib");
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn rejects_path_traversal_ids() {
        let dir = std::env::temp_dir().join(format!("lyrics-cache-test2-{}", now_ms()));
        let cache = LyricsCache::new(&dir, 300, Arc::new(CacheNaming::new()));
        assert!(
            cache
                .save(
                    "../escape",
                    "Artist",
                    "Song",
                    Arc::new(serde_json::json!({"timestamp": 1})),
                )
                .await
                .is_ok()
        );
        assert!(!dir.join("..").join("escape.json").exists());
        assert!(cache.load("../escape").await.is_none());
    }

    #[tokio::test]
    async fn save_fills_the_memory_cache() {
        let dir = std::env::temp_dir().join(format!("lyrics-cache-test3-{}", now_ms()));
        let cache = LyricsCache::new(&dir, 10, Arc::new(CacheNaming::new()));
        cache.init().await.unwrap();
        let entry = Arc::new(serde_json::json!({"data": {"plainLyrics": "x"}, "timestamp": 1}));
        cache.save("abc", "Artist", "Song", entry).await.unwrap();
        assert!(cache.memory_get("abc").is_some());
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn legacy_cache_is_only_read_once() {
        let dir = std::env::temp_dir().join(format!("lyrics-cache-test4-{}", now_ms()));
        let cache = LyricsCache::new(&dir, 300, Arc::new(CacheNaming::new()));
        cache.init().await.unwrap();
        let legacy = serde_json::json!({
            "one": {"data": {"plainLyrics": "a"}, "timestamp": 1},
            "two": {"data": {"plainLyrics": "b"}, "timestamp": 2}
        });
        tokio::fs::write(dir.join("lyrics-cache.json"), legacy.to_string())
            .await
            .unwrap();
        let first = cache.load("one").await.unwrap();
        assert_eq!(first["data"]["plainLyrics"], "a");
        // The legacy map now lives in memory: the second entry still loads
        // even with the file gone.
        tokio::fs::remove_file(dir.join("lyrics-cache.json")).await.unwrap();
        let second = cache.load("two").await.unwrap();
        assert_eq!(second["data"]["plainLyrics"], "b");
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[test]
    fn memory_cache_evicts_least_recently_used() {
        let mut cache = MemoryCache::new(2);
        cache.set("a".into(), Arc::new(serde_json::json!({"timestamp": 1})));
        cache.set("b".into(), Arc::new(serde_json::json!({"timestamp": 2})));
        assert!(cache.get("a").is_some()); // promote a
        cache.set("c".into(), Arc::new(serde_json::json!({"timestamp": 3})));
        assert!(cache.get("a").is_some());
        assert!(cache.get("b").is_none());
        assert!(cache.get("c").is_some());
    }

    #[tokio::test]
    async fn readable_names_survive_a_cold_lookup() {
        let dir = std::env::temp_dir().join(format!("lyrics-cache-test5-{}", now_ms()));
        let cache = LyricsCache::new(&dir, 300, Arc::new(CacheNaming::new()));
        cache.init().await.unwrap();
        let id = "0123456789abcdef";
        let entry = Arc::new(lyrics_cache_entry(
            id,
            &serde_json::json!({"syncedLyrics": "[00:01.00] x"}),
            "lrclib",
            None,
        ));
        cache
            .save(id, "Car Seat Headrest", "Sober to Death", entry)
            .await
            .unwrap();
        assert!(dir
            .join("car_seat_headrest-sober_to_death-012345.json")
            .exists());

        // Simulate a restart: no memory or path knowledge.
        let fresh = LyricsCache::new(&dir, 300, Arc::new(CacheNaming::new()));
        let loaded = fresh.load(id).await.unwrap();
        assert_eq!(loaded["videoId"], id);
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn colliding_names_grow_the_id_suffix() {
        let dir = std::env::temp_dir().join(format!("lyrics-cache-test6-{}", now_ms()));
        let cache = LyricsCache::new(&dir, 300, Arc::new(CacheNaming::new()));
        cache.init().await.unwrap();
        let first = "123abc111";
        let second = "123abc222";
        for (id, text) in [(first, "[00:01.00] a"), (second, "[00:01.00] b")] {
            let entry = Arc::new(lyrics_cache_entry(
                id,
                &serde_json::json!({ "syncedLyrics": text }),
                "lrclib",
                None,
            ));
            cache.save(id, "Artist", "Song", entry).await.unwrap();
        }
        assert!(dir.join("artist-song-123abc.json").exists());
        assert!(dir.join("artist-song-123abc2.json").exists());

        let fresh = LyricsCache::new(&dir, 300, Arc::new(CacheNaming::new()));
        assert_eq!(
            fresh.load(first).await.unwrap()["data"]["syncedLyrics"],
            "[00:01.00] a"
        );
        assert_eq!(
            fresh.load(second).await.unwrap()["data"]["syncedLyrics"],
            "[00:01.00] b"
        );
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn derived_caches_share_the_lyrics_file_stem() {
        let dir = std::env::temp_dir().join(format!("lyrics-cache-test7-{}", now_ms()));
        let naming = Arc::new(CacheNaming::new());
        let cache = LyricsCache::new(&dir, 300, Arc::clone(&naming));
        cache.init().await.unwrap();
        let id = "0123456789abcdef";
        let entry = Arc::new(lyrics_cache_entry(
            id,
            &serde_json::json!({"syncedLyrics": "[00:01.00] x"}),
            "lrclib",
            None,
        ));
        cache
            .save(id, "Car Seat Headrest", "Sober to Death", entry)
            .await
            .unwrap();

        let romanization = RomanizationCache::new(&dir, 10, Arc::clone(&naming));
        romanization
            .set(id, &serde_json::json!({"syncedLyrics": "[00:01.00] x"}), None)
            .await;
        assert!(dir
            .join("car_seat_headrest-sober_to_death-012345.romanized.json")
            .exists());

        let translation = TranslationCache::new(&dir, 10, Arc::clone(&naming));
        translation
            .set(id, &serde_json::json!({"translatedSyncedLyrics": []}), None)
            .await;
        assert!(dir
            .join("car_seat_headrest-sober_to_death-012345.translated.en.json")
            .exists());

        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn cached_enhanced_lrc_is_upgraded_to_word_sync_on_read() {
        let dir = std::env::temp_dir().join(format!("lyrics-cache-test9-{}", now_ms()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let id = "abc123def";
        let entry = serde_json::json!({
            "timestamp": 1,
            "provider": "lrclib",
            "data": {
                "syncedLyrics": "[00:01.00] <00:01.00> hello <00:01.40> world"
            }
        });
        tokio::fs::write(dir.join(format!("{id}.json")), entry.to_string())
            .await
            .unwrap();
        let cache = LyricsCache::new(&dir, 10, Arc::new(CacheNaming::new()));
        let loaded = cache.load(id).await.unwrap();
        assert_eq!(
            loaded["data"]["wordSyncedLyrics"],
            "[00:01.00] <00:01.00> hello <00:01.40> world"
        );
        assert_eq!(loaded["data"]["syncedLyrics"], "[00:01.00] hello world");
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn legacy_sidecar_names_are_still_read() {
        let dir = std::env::temp_dir().join(format!("lyrics-cache-test8-{}", now_ms()));
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let id = "abc123def";
        tokio::fs::write(
            dir.join(format!("{id}.romanized.json")),
            serde_json::json!({"timestamp": 1, "data": {"syncedLyrics": "[00:01.00] x"}})
                .to_string(),
        )
        .await
        .unwrap();
        let cache = RomanizationCache::new(&dir, 10, Arc::new(CacheNaming::new()));
        let loaded = cache.get(id).await.unwrap();
        assert_eq!(loaded["data"]["syncedLyrics"], "[00:01.00] x");
        let _ = tokio::fs::remove_dir_all(dir).await;
    }

    #[tokio::test]
    async fn empty_artist_falls_back_to_data_artist_name_and_migrates_unknown_file() {
        let dir = std::env::temp_dir().join(format!("lyrics-cache-test10-{}", now_ms()));
        let naming = Arc::new(CacheNaming::new());
        let cache = LyricsCache::new(&dir, 10, Arc::clone(&naming));
        cache.init().await.unwrap();
        let id = "b818e0ca3138f5c4";

        // First saved without artist anywhere -> `unknown-tunnel_vision-b818e0.json`
        let bare = Arc::new(lyrics_cache_entry(
            id,
            &serde_json::json!({"syncedLyrics": "[00:01.00] x"}),
            "lrc.red",
            None,
        ));
        cache.save(id, "", "Tunnel Vision", bare).await.unwrap();
        let unknown_main = dir.join("unknown-tunnel_vision-b818e0.json");
        assert!(unknown_main.exists());

        let trans = TranslationCache::new(&dir, 10, Arc::clone(&naming));
        trans
            .set(id, &serde_json::json!({"translatedSyncedLyrics": []}), None)
            .await;
        let unknown_tr = dir.join("unknown-tunnel_vision-b818e0.translated.en.json");
        assert!(unknown_tr.exists());

        // Later saved with `artistName` inside `data` (still empty SMTC `artist`).
        let enriched = Arc::new(lyrics_cache_entry(
            id,
            &serde_json::json!({
                "syncedLyrics": "[00:01.00] x",
                "artistName": "Magdalena Bay"
            }),
            "lrc.red",
            None,
        ));
        cache.save(id, "", "Tunnel Vision", enriched).await.unwrap();

        assert!(dir.join("magdalena_bay-tunnel_vision-b818e0.json").exists());
        assert!(dir
            .join("magdalena_bay-tunnel_vision-b818e0.translated.en.json")
            .exists());
        assert!(!unknown_main.exists());
        assert!(!unknown_tr.exists());
        let _ = tokio::fs::remove_dir_all(dir).await;
    }
}
