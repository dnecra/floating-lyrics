//! Static file serving, ported from the Node server's wildcard handler.

use std::io::Write;
use std::path::{Component, Path, PathBuf};

use axum::body::Body;
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};

pub fn mime_for_extension(ext: &str) -> &'static str {
    match ext {
        ".html" => "text/html",
        ".css" => "text/css",
        ".js" => "application/javascript",
        ".webmanifest" => "application/manifest+json",
        ".json" => "application/json",
        ".png" => "image/png",
        ".jpg" | ".jpeg" => "image/jpeg",
        ".gif" => "image/gif",
        ".svg" => "image/svg+xml",
        ".ico" => "image/x-icon",
        ".webp" => "image/webp",
        ".webm" => "audio/webm",
        ".woff2" => "font/woff2",
        ".woff" => "font/woff",
        _ => "application/octet-stream",
    }
}

fn is_compressible_extension(ext: &str) -> bool {
    matches!(
        ext,
        ".html" | ".css" | ".js" | ".json" | ".webmanifest" | ".svg"
    )
}

const STATIC_COMPRESSION_MIN_BYTES: u64 = 1024;

fn text_response(message: &'static str, status: StatusCode) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=UTF-8")],
        message,
    )
        .into_response()
}

pub fn not_found() -> Response {
    text_response("404 Not Found", StatusCode::NOT_FOUND)
}

fn forbidden() -> Response {
    text_response("Forbidden", StatusCode::FORBIDDEN)
}

/// WHATWG URL dot-segment normalisation, applied before percent-decoding.
pub fn normalize_dot_segments(raw_path: &str) -> String {
    let mut segments: Vec<&str> = Vec::new();
    let had_leading_slash = raw_path.starts_with('/');
    for segment in raw_path.split('/') {
        if segment.is_empty() {
            continue;
        }
        let lower = segment.to_ascii_lowercase();
        let is_dot = matches!(lower.as_str(), "." | "%2e");
        let is_dotdot = matches!(lower.as_str(), ".." | ".%2e" | "%2e." | "%2e%2e");
        if is_dot {
            continue;
        }
        if is_dotdot {
            segments.pop();
            continue;
        }
        segments.push(segment);
    }
    let joined = segments.join("/");
    if had_leading_slash {
        format!("/{joined}")
    } else {
        joined
    }
}

/// `decodeURIComponent` semantics: malformed escapes or invalid UTF-8 fail.
pub fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            let value = u8::from_str_radix(hex, 16).ok()?;
            out.push(value);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Lexically normalises an absolute path (no filesystem access, so symlinks
/// behave exactly as in the Node version).
pub fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn is_within(root: &Path, candidate: &Path) -> bool {
    let root = lexical_normalize(root);
    let candidate = lexical_normalize(candidate);
    let root_components: Vec<String> = root
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    let candidate_components: Vec<String> = candidate
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    candidate_components.len() >= root_components.len()
        && candidate_components[..root_components.len()] == root_components[..]
}

fn pick_content_encoding(accept_encoding: Option<&str>) -> Option<&'static str> {
    let value = accept_encoding.unwrap_or("").to_lowercase();
    let has = |token: &str| {
        value
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .any(|part| part == token)
    };
    if has("br") {
        return Some("br");
    }
    if has("gzip") {
        return Some("gzip");
    }
    None
}

fn header_str<'a>(headers: &'a HeaderMap, name: header::HeaderName) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn mtime_ms(metadata: &std::fs::Metadata) -> f64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as f64)
        .unwrap_or(0.0)
}

fn build_etag(size: u64, mtime: f64) -> String {
    format!("W/\"{:x}-{:x}\"", size, mtime.floor() as u64)
}

fn compress(data: &[u8], encoding: &str) -> std::io::Result<Vec<u8>> {
    match encoding {
        "br" => {
            let mut out = Vec::new();
            {
                let mut writer = brotli::CompressorWriter::new(&mut out, 4096, 5, 22);
                writer.write_all(data)?;
            }
            Ok(out)
        }
        "gzip" => {
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::new(6));
            encoder.write_all(data)?;
            encoder.finish()
        }
        _ => Ok(data.to_vec()),
    }
}

/// Serves a static file for `path`; `public_dir` must be absolute.
pub async fn serve_static(
    public_dir: &Path,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Response {
    let raw_path = uri.path();
    let normalized = normalize_dot_segments(raw_path);
    let Some(decoded) = percent_decode(&normalized) else {
        return not_found();
    };
    let relative = decoded.trim_start_matches('/');
    let mut requested = lexical_normalize(&public_dir.join(relative));

    if !is_within(public_dir, &requested) {
        return forbidden();
    }

    let Ok(mut metadata) = tokio::fs::metadata(&requested).await else {
        return not_found();
    };
    if metadata.is_dir() {
        requested = requested.join("index.html");
        let Ok(index_metadata) = tokio::fs::metadata(&requested).await else {
            return not_found();
        };
        metadata = index_metadata;
    }
    if !metadata.is_file() {
        return not_found();
    }

    let ext = requested
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_lowercase()))
        .unwrap_or_default();
    let size = metadata.len();
    let mtime = mtime_ms(&metadata);
    let is_compressible = is_compressible_extension(&ext) && size >= STATIC_COMPRESSION_MIN_BYTES;
    let encoding = if is_compressible {
        pick_content_encoding(header_str(headers, header::ACCEPT_ENCODING))
    } else {
        None
    };
    let etag = build_etag(size, mtime);

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::ETAG, etag.as_str())
        .header(
            header::LAST_MODIFIED,
            metadata
                .modified()
                .map(httpdate::fmt_http_date)
                .unwrap_or_else(|_| "Thu, 01 Jan 1970 00:00:00 GMT".to_string()),
        )
        .header(header::CACHE_CONTROL, "no-cache")
        .header("X-Content-Type-Options", "nosniff")
        .header(header::CONTENT_TYPE, mime_for_extension(&ext));
    if is_compressible {
        builder = builder.header(header::VARY, "Accept-Encoding");
    }
    if let Some(encoding) = encoding {
        builder = builder.header(header::CONTENT_ENCODING, encoding);
    }

    if let Some(if_none_match) = header_str(headers, header::IF_NONE_MATCH) {
        if if_none_match.split(',').any(|value| value.trim() == etag) {
            return builder
                .status(StatusCode::NOT_MODIFIED)
                .body(Body::empty())
                .unwrap_or_else(|_| not_found());
        }
    }
    if let Some(if_modified_since) = header_str(headers, header::IF_MODIFIED_SINCE) {
        if let Ok(since) = httpdate::parse_http_date(if_modified_since) {
            let since_ms = since
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as f64)
                .unwrap_or(f64::NAN);
            if since_ms.is_finite() && since_ms >= (mtime / 1000.0).floor() * 1000.0 {
                return builder
                    .status(StatusCode::NOT_MODIFIED)
                    .body(Body::empty())
                    .unwrap_or_else(|_| not_found());
            }
        }
    }

    if method == Method::HEAD {
        if encoding.is_none() {
            builder = builder.header(header::CONTENT_LENGTH, size.to_string());
        }
        return builder
            .body(Body::empty())
            .unwrap_or_else(|_| not_found());
    }

    let Ok(data) = tokio::fs::read(&requested).await else {
        return not_found();
    };

    match encoding {
        Some(encoding) => match compress(&data, encoding) {
            Ok(compressed) => {
                // A stream body has no known length, so hyper uses chunked
                // transfer encoding exactly like the Node stream pipeline.
                let stream = futures::stream::once(async move {
                    Ok::<_, std::io::Error>(axum::body::Bytes::from(compressed))
                });
                builder
                    .body(Body::from_stream(stream))
                    .unwrap_or_else(|_| not_found())
            }
            Err(_) => not_found(),
        },
        None => {
            builder = builder.header(header::CONTENT_LENGTH, size.to_string());
            builder
                .body(Body::from(data))
                .unwrap_or_else(|_| not_found())
        }
    }
}

/// The Svelte client, compiled into the executable by `build.rs`
/// (`$OUT_DIR/lyric-client/lyrics/...` mirrors the `/lyrics/...` URL space).
#[derive(rust_embed::RustEmbed)]
#[folder = "$OUT_DIR/lyric-client"]
struct ClientAssets;

/// True when a client build was embedded into this executable.
pub fn embedded_client_available() -> bool {
    ClientAssets::get("lyrics/index.html").is_some()
}

/// Serves an embedded client file for a `/lyrics/...` request.
pub fn serve_embedded(method: &Method, uri: &Uri, headers: &HeaderMap) -> Response {
    let Some(decoded) = percent_decode(uri.path()) else {
        return not_found();
    };
    let mut key = decoded.trim_start_matches('/').to_string();
    if key.split('/').any(|segment| segment == "..") {
        return forbidden();
    }
    if key.ends_with('/') {
        key.push_str("index.html");
    }
    let Some(file) = ClientAssets::get(&key) else {
        return not_found();
    };

    let ext = Path::new(&key)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_lowercase()))
        .unwrap_or_default();
    let size = file.data.len() as u64;
    let is_compressible = is_compressible_extension(&ext) && size >= STATIC_COMPRESSION_MIN_BYTES;
    let encoding = if is_compressible {
        pick_content_encoding(header_str(headers, header::ACCEPT_ENCODING))
    } else {
        None
    };
    let hash: String = file
        .metadata
        .sha256_hash()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let etag = format!("W/\"{hash}\"");
    // Vite fingerprints everything under _app/immutable, so it can be cached forever.
    let cache_control = if key.contains("/_app/immutable/") {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::ETAG, etag.as_str())
        .header(header::CACHE_CONTROL, cache_control)
        .header("X-Content-Type-Options", "nosniff")
        .header(header::CONTENT_TYPE, mime_for_extension(&ext));
    if is_compressible {
        builder = builder.header(header::VARY, "Accept-Encoding");
    }
    if let Some(encoding) = encoding {
        builder = builder.header(header::CONTENT_ENCODING, encoding);
    }

    if let Some(if_none_match) = header_str(headers, header::IF_NONE_MATCH) {
        if if_none_match.split(',').any(|value| value.trim() == etag) {
            return builder
                .status(StatusCode::NOT_MODIFIED)
                .body(Body::empty())
                .unwrap_or_else(|_| not_found());
        }
    }
    if method == Method::HEAD {
        return builder.body(Body::empty()).unwrap_or_else(|_| not_found());
    }

    let body: Vec<u8> = match encoding {
        Some(encoding) => match compress(&file.data, encoding) {
            Ok(compressed) => compressed,
            Err(_) => return not_found(),
        },
        None => file.data.into_owned(),
    };
    builder
        .header(header::CONTENT_LENGTH, body.len().to_string())
        .body(Body::from(body))
        .unwrap_or_else(|_| not_found())
}

/// Port of the `/lyrics` page cache: read once, cached for the process life.
pub struct LyricsPage {
    path: PathBuf,
    cached: parking_lot::Mutex<Option<String>>,
}

impl LyricsPage {
    pub fn new(public_dir: &Path) -> Self {
        Self {
            path: public_dir.join("lyrics.html"),
            cached: parking_lot::Mutex::new(None),
        }
    }

    pub async fn get(&self) -> Result<String, std::io::Error> {
        if let Some(cached) = self.cached.lock().clone() {
            return Ok(cached);
        }
        match tokio::fs::read_to_string(&self.path).await {
            Ok(html) => {
                *self.cached.lock() = Some(html.clone());
                Ok(html)
            }
            Err(error) => Err(error),
        }
    }
}

/// Ensures a directory is absolute for containment checks.
pub fn absolute_dir(dir: &Path) -> PathBuf {
    if dir.is_absolute() {
        lexical_normalize(dir)
    } else {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        lexical_normalize(&cwd.join(dir))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_segments_collapse_before_decoding() {
        assert_eq!(
            normalize_dot_segments("/%2e%2e/%2e%2e/etc/passwd"),
            "/etc/passwd"
        );
        assert_eq!(normalize_dot_segments("/a/./b/../c"), "/a/c");
        assert_eq!(normalize_dot_segments("/..%2fetc"), "/..%2fetc");
    }

    #[test]
    fn percent_decode_matches_decode_uri_component() {
        assert_eq!(percent_decode("/a%20b").as_deref(), Some("/a b"));
        assert_eq!(percent_decode("/a%2Fb").as_deref(), Some("/a/b"));
        assert_eq!(percent_decode("/%E4%B8%96"), Some("/世".to_string()));
        assert_eq!(percent_decode("/%zz"), None);
        assert_eq!(percent_decode("/%E4"), None);
    }

    #[test]
    fn containment_blocks_traversal() {
        let base = if cfg!(windows) {
            PathBuf::from("C:\\")
        } else {
            PathBuf::from("/")
        };
        let root = base.join("public");
        assert!(is_within(&root, &root.join("a").join("b")));
        assert!(!is_within(&root, &base.join("other")));
        assert!(!is_within(&root, &root.join("..").join("other")));
    }

    #[test]
    fn lexical_normalization_handles_parent_segments() {
        let base = if cfg!(windows) {
            PathBuf::from("C:\\")
        } else {
            PathBuf::from("/")
        };
        assert_eq!(
            lexical_normalize(&base.join("a").join("b").join("..").join("c")),
            base.join("a").join("c")
        );
    }

    #[test]
    fn encoding_selection_prefers_brotli_by_regex() {
        assert_eq!(pick_content_encoding(Some("gzip, br")), Some("br"));
        assert_eq!(pick_content_encoding(Some("br;q=0, gzip")), Some("br"));
        assert_eq!(pick_content_encoding(Some("gzip")), Some("gzip"));
        assert_eq!(pick_content_encoding(Some("identity")), None);
    }
}
