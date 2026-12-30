//! Automatic background updater for the Windows desktop wrapper.
//!
//! On release builds, checks GitHub Releases (`dnecra/floating-lyrics`) for a
//! newer `desktop-v*` release containing a Windows NSIS setup `.exe`, verifies
//! size, SHA-256 digest (when provided by GitHub), and PE (`MZ`) header, then
//! runs the installer silently (`/S`) after this process exits and relaunches
//! the upgraded app.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Manager};

use crate::{server, tray};

const RELEASE_OWNER: &str = "dnecra";
const RELEASE_REPO: &str = "floating-lyrics";
const API_BASE: &str = "https://api.github.com";

const UPDATES_DIR: &str = "client-updates";
const LOGS_DIR: &str = "logs";
const LOG_FILE: &str = "updater.log";
const STATE_FILE: &str = "client-update.json";
const STARTUP_DELAY: Duration = Duration::from_secs(4);
const API_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_INSTALLER_BYTES: u64 = 128 * 1024 * 1024;
/// Minimum cooldown before re-attempting the exact same version if a previous
/// silent install somehow failed to replace the binary.
const RETRY_COOLDOWN_SECS: u64 = 15 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SemVer(u64, u64, u64);

impl std::fmt::Display for SemVer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "v{}.{}.{}", self.0, self.1, self.2)
    }
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct ReleaseAsset {
    id: u64,
    name: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

#[derive(Debug, Clone)]
struct DesktopRelease {
    tag: String,
    version: SemVer,
    asset: ReleaseAsset,
}

#[derive(Debug)]
enum LookupResult {
    NotModified,
    NoDesktopRelease,
    Found {
        release: DesktopRelease,
        etag: Option<String>,
    },
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct UpdateState {
    #[serde(default)]
    etag: Option<String>,
    #[serde(default)]
    last_attempted_tag: Option<String>,
    #[serde(default)]
    last_attempted_asset_id: Option<u64>,
    #[serde(default)]
    last_attempted_at_secs: Option<u64>,
}

/// Spawns a background check for a newer desktop client release.
///
/// Skipped in debug builds (unless `FLOATING_LYRICS_FORCE_UPDATE_CHECK=1`) and
/// in `serverless` builds so dev runs and serverless installs are never
/// overwritten unexpectedly.
pub fn spawn_background_check(app: AppHandle) {
    let forced = std::env::var("FLOATING_LYRICS_FORCE_UPDATE_CHECK")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    if (cfg!(debug_assertions) && !forced) || crate::serverless_mode() {
        return;
    }

    let current = parse_semver(&app.package_info().version.to_string());
    let Some(current_version) = current else {
        return;
    };

    std::thread::spawn(move || {
        let Ok(data_dir) = app.path().app_data_dir() else {
            return;
        };
        std::thread::sleep(STARTUP_DELAY);
        cleanup_old_installers(&data_dir);

        if let Err(err) = check_and_upgrade(&app, &data_dir, API_BASE, current_version) {
            log_line(&data_dir, &format!("update check error: {err}"));
            eprintln!("client auto-update skipped: {err}");
        }
    });
}

fn check_and_upgrade(
    app: &AppHandle,
    data_dir: &Path,
    api_base: &str,
    current_version: SemVer,
) -> Result<(), String> {
    let mut state = load_state(data_dir);
    let now = now_unix_secs();

    let lookup = fetch_latest_desktop_release(api_base, state.etag.as_deref())?;
    let (release, etag) = match lookup {
        LookupResult::NotModified => {
            log_line(data_dir, &format!("current {current_version}: 304 Not Modified"));
            return Ok(());
        }
        LookupResult::NoDesktopRelease => {
            log_line(data_dir, &format!("current {current_version}: no desktop release found"));
            return Ok(());
        }
        LookupResult::Found { release, etag } => (release, etag),
    };

    if release.version <= current_version {
        log_line(
            data_dir,
            &format!("current {current_version} is up to date (latest {})", release.version),
        );
        if etag.is_some() && etag != state.etag {
            state.etag = etag;
            save_state(data_dir, &state);
        }
        return Ok(());
    }

    if is_in_retry_cooldown(&state, &release.tag, release.asset.id, now) {
        log_line(
            data_dir,
            &format!("{} in retry cooldown; skipping auto-install", release.version),
        );
        tray::set_tooltip(
            app,
            &format!("Client update {} available", release.version),
        );
        return Ok(());
    }

    log_line(
        data_dir,
        &format!(
            "upgrading {current_version} -> {} ({})",
            release.version, release.asset.name
        ),
    );
    tray::set_tooltip(app, &format!("Downloading client update {}...", release.version));
    let installer_path = download_installer(data_dir, &release.asset)?;

    tray::set_tooltip(app, &format!("Installing client update {}...", release.version));
    spawn_silent_installer(&installer_path)?;

    if etag.is_some() {
        state.etag = etag;
    }
    state.last_attempted_tag = Some(release.tag.clone());
    state.last_attempted_asset_id = Some(release.asset.id);
    state.last_attempted_at_secs = Some(now);
    save_state(data_dir, &state);
    log_line(
        data_dir,
        &format!("launched silent installer {}; exiting for upgrade", installer_path.display()),
    );

    app.exit(0);
    Ok(())
}

fn cleanup_old_installers(data_dir: &Path) {
    let dir = data_dir.join(UPDATES_DIR);
    if dir.exists() {
        let _ = fs::remove_dir_all(&dir);
    }
}

fn is_in_retry_cooldown(state: &UpdateState, tag: &str, asset_id: u64, now_secs: u64) -> bool {
    let same_target = state.last_attempted_tag.as_deref() == Some(tag)
        && state.last_attempted_asset_id == Some(asset_id);
    if !same_target {
        return false;
    }
    match state.last_attempted_at_secs {
        Some(prev) => now_secs.saturating_sub(prev) < RETRY_COOLDOWN_SECS,
        None => false,
    }
}

fn parse_semver(raw: &str) -> Option<SemVer> {
    let cleaned = raw
        .trim()
        .strip_prefix("desktop-v")
        .or_else(|| raw.trim().strip_prefix("desktop-"))
        .or_else(|| raw.trim().strip_prefix('v'))
        .unwrap_or(raw.trim());
    // Strip optional pre-release/build suffix (e.g. "2.1.0+1" -> "2.1.0").
    let core = cleaned.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(SemVer(major, minor, patch))
}

fn is_desktop_setup_asset(asset: &ReleaseAsset) -> bool {
    let lower = asset.name.to_ascii_lowercase();
    lower.ends_with("-setup.exe") && !lower.contains("serverless")
}

fn pick_latest_desktop_release(releases: Vec<Release>) -> Option<DesktopRelease> {
    releases
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| {
            let version = parse_semver(&r.tag_name)?;
            let asset = r.assets.into_iter().find(is_desktop_setup_asset)?;
            Some(DesktopRelease {
                tag: r.tag_name,
                version,
                asset,
            })
        })
        .max_by_key(|r| r.version)
}

fn api_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(API_TIMEOUT))
        .http_status_as_error(false)
        .user_agent(format!(
            "floating-lyrics-desktop/{}",
            env!("CARGO_PKG_VERSION")
        ))
        .build();
    config.into()
}

fn download_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(DOWNLOAD_TIMEOUT))
        .http_status_as_error(false)
        .user_agent(format!(
            "floating-lyrics-desktop/{}",
            env!("CARGO_PKG_VERSION")
        ))
        .build();
    config.into()
}

fn github_token() -> Option<String> {
    std::env::var("GITHUB_TOKEN")
        .ok()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
}

fn fetch_latest_desktop_release(
    api_base: &str,
    etag: Option<&str>,
) -> Result<LookupResult, String> {
    let url = format!("{api_base}/repos/{RELEASE_OWNER}/{RELEASE_REPO}/releases?per_page=50");
    let mut request = api_agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json");
    if let Some(token) = github_token() {
        request = request.header("Authorization", &format!("Bearer {token}"));
    }
    if let Some(etag) = etag.map(str::trim).filter(|v| !v.is_empty()) {
        request = request.header("If-None-Match", etag);
    }

    let mut response = request
        .call()
        .map_err(|e| format!("failed to fetch desktop releases: {e}"))?;

    let status = response.status().as_u16();
    if status == 304 {
        return Ok(LookupResult::NotModified);
    }
    if !(200..300).contains(&status) {
        return Err(format!("GitHub releases check returned HTTP {status}"));
    }

    let response_etag = response
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());

    let releases: Vec<Release> = response
        .body_mut()
        .read_json()
        .map_err(|e| format!("failed to parse desktop releases: {e}"))?;

    match pick_latest_desktop_release(releases) {
        Some(release) => Ok(LookupResult::Found {
            release,
            etag: response_etag,
        }),
        None => Ok(LookupResult::NoDesktopRelease),
    }
}

fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("floating-lyrics-setup.exe");
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "floating-lyrics-setup.exe".to_string()
    } else {
        clean
    }
}

fn download_installer(data_dir: &Path, asset: &ReleaseAsset) -> Result<PathBuf, String> {
    if asset.size == 0 || asset.size > MAX_INSTALLER_BYTES {
        return Err(format!(
            "unexpected installer size ({} bytes) for {}",
            asset.size, asset.name
        ));
    }

    let dir = data_dir.join(UPDATES_DIR);
    fs::create_dir_all(&dir).map_err(|e| format!("failed to create updates dir: {e}"))?;

    let safe_name = sanitize_filename(&asset.name);
    let final_path = dir.join(&safe_name);
    let part_path = dir.join(format!("{safe_name}.part"));

    let result = download_installer_inner(asset, &part_path);
    if let Err(err) = result {
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    let _ = fs::remove_file(&final_path);
    fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = fs::remove_file(&part_path);
        format!("failed to finalize downloaded installer: {e}")
    })?;
    Ok(final_path)
}

fn download_installer_inner(asset: &ReleaseAsset, part: &Path) -> Result<(), String> {
    let mut request = download_agent().get(&asset.browser_download_url);
    if let Some(token) = github_token() {
        request = request.header("Authorization", &format!("Bearer {token}"));
    }

    let response = request
        .call()
        .map_err(|e| format!("failed to download {}: {e}", asset.name))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("installer download returned HTTP {status}"));
    }

    let mut reader = response.into_body().into_reader();
    let mut file = File::create(part)
        .map_err(|e| format!("failed to create {}: {e}", part.display()))?;
    let mut hasher = Sha256::new();
    let mut header = [0u8; 2];
    let mut header_len = 0usize;
    let mut written: u64 = 0;
    let mut buf = [0u8; 64 * 1024];

    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("installer download interrupted: {e}"))?;
        if n == 0 {
            break;
        }
        written = written.saturating_add(n as u64);
        if written > MAX_INSTALLER_BYTES {
            return Err(format!("{} exceeded maximum installer size", asset.name));
        }
        if header_len < header.len() {
            let take = (header.len() - header_len).min(n);
            header[header_len..header_len + take].copy_from_slice(&buf[..take]);
            header_len += take;
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .map_err(|e| format!("failed writing {}: {e}", part.display()))?;
    }
    file.sync_all()
        .map_err(|e| format!("failed flushing {}: {e}", part.display()))?;

    if written != asset.size {
        return Err(format!(
            "installer size mismatch: expected {} bytes, got {written}",
            asset.size
        ));
    }
    if header_len < 2 || &header != b"MZ" {
        return Err(format!("{} is not a valid Windows executable", asset.name));
    }
    if let Some(expected) = asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
    {
        let actual = hex_encode(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected.trim()) {
            return Err(format!("SHA-256 mismatch for {}", asset.name));
        }
    }

    Ok(())
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[cfg(windows)]
fn spawn_silent_installer(installer_path: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    // Shut down the managed lyrics server before upgrading so no child holds file locks.
    server::shutdown();

    // Tauri's NSIS installer natively supports:
    //   /S      - silent install (also skips our interactive autostart prompt via IfSilent)
    //   /UPDATE - upgrade in-place (preserves shortcuts/autostart, skips WebView2 re-check)
    //   /R      - relaunch floating-lyrics.exe automatically after install succeeds
    Command::new(installer_path)
        .args(["/S", "/UPDATE", "/R"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map_err(|e| format!("failed to launch installer {}: {e}", installer_path.display()))?;

    Ok(())
}

#[cfg(not(windows))]
fn spawn_silent_installer(_installer_path: &Path) -> Result<(), String> {
    Err("silent NSIS upgrades are only supported on Windows".to_string())
}

fn log_line(data_dir: &Path, message: &str) {
    let dir = data_dir.join(LOGS_DIR);
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(LOG_FILE);
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "[{}] {message}", now_unix_secs());
    }
}

fn load_state(data_dir: &Path) -> UpdateState {
    fs::read_to_string(data_dir.join(STATE_FILE))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn save_state(data_dir: &Path, state: &UpdateState) {
    let _ = fs::create_dir_all(data_dir);
    if let Ok(json) = serde_json::to_string_pretty(state) {
        let tmp = data_dir.join(format!("{STATE_FILE}.tmp"));
        if fs::write(&tmp, json).is_ok() {
            let final_path = data_dir.join(STATE_FILE);
            let _ = fs::remove_file(&final_path);
            let _ = fs::rename(&tmp, &final_path);
        }
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    #[test]
    fn parses_desktop_and_plain_semver_tags() {
        assert_eq!(parse_semver("desktop-v2.1.0"), Some(SemVer(2, 1, 0)));
        assert_eq!(parse_semver("v2.3.4"), Some(SemVer(2, 3, 4)));
        assert_eq!(parse_semver("2.0.0"), Some(SemVer(2, 0, 0)));
        assert_eq!(parse_semver("desktop-v2.1.0-beta.1"), Some(SemVer(2, 1, 0)));
        assert_eq!(parse_semver("not-a-version"), None);
        assert!(SemVer(2, 1, 0) > SemVer(2, 0, 9));
    }

    #[test]
    fn picks_newest_non_draft_desktop_setup_release_ignoring_server_releases() {
        let asset = |id: u64, name: &str| ReleaseAsset {
            id,
            name: name.to_string(),
            size: 100,
            browser_download_url: "http://example.invalid/file".to_string(),
            digest: None,
        };
        let releases = vec![
            // Server-only release with a higher tag should be ignored.
            Release {
                tag_name: "v9.0.0".to_string(),
                draft: false,
                prerelease: false,
                assets: vec![asset(1, "floating-lyrics-server.exe")],
            },
            // Draft desktop release should be ignored.
            Release {
                tag_name: "desktop-v3.0.0".to_string(),
                draft: true,
                prerelease: false,
                assets: vec![asset(2, "Floating Lyrics_3.0.0_x64-setup.exe")],
            },
            // Older desktop release.
            Release {
                tag_name: "desktop-v2.0.0".to_string(),
                draft: false,
                prerelease: false,
                assets: vec![asset(3, "Floating Lyrics_2.0.0_x64-setup.exe")],
            },
            // Newer desktop release (should win).
            Release {
                tag_name: "desktop-v2.2.0".to_string(),
                draft: false,
                prerelease: false,
                assets: vec![
                    asset(4, "Floating Lyrics Serverless_2.2.0_x64-setup.exe"),
                    asset(5, "Floating Lyrics_2.2.0_x64-setup.exe"),
                ],
            },
        ];

        let picked = pick_latest_desktop_release(releases).expect("desktop release found");
        assert_eq!(picked.tag, "desktop-v2.2.0");
        assert_eq!(picked.version, SemVer(2, 2, 0));
        assert_eq!(picked.asset.id, 5);
    }

    #[test]
    fn retry_cooldown_prevents_immediate_reinstall_loop() {
        let state = UpdateState {
            etag: None,
            last_attempted_tag: Some("desktop-v2.1.0".to_string()),
            last_attempted_asset_id: Some(42),
            last_attempted_at_secs: Some(1_000),
        };
        assert!(is_in_retry_cooldown(&state, "desktop-v2.1.0", 42, 1_100));
        assert!(!is_in_retry_cooldown(
            &state,
            "desktop-v2.1.0",
            42,
            1_000 + RETRY_COOLDOWN_SECS
        ));
        assert!(!is_in_retry_cooldown(&state, "desktop-v2.2.0", 43, 1_100));
    }

    #[test]
    fn downloads_and_verifies_installer_sha256_and_mz_header() {
        let mut payload = vec![0x90u8; 256];
        payload[0] = b'M';
        payload[1] = b'Z';
        let digest = format!("sha256:{}", hex_encode(&Sha256::digest(&payload)));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = payload.clone();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 {
                if line == "\r\n" {
                    break;
                }
                line.clear();
            }
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
        });

        let temp_dir =
            std::env::temp_dir().join(format!("fl-updater-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        let asset = ReleaseAsset {
            id: 99,
            name: "Floating Lyrics_2.1.0_x64-setup.exe".to_string(),
            size: payload.len() as u64,
            browser_download_url: format!("http://{addr}/setup.exe"),
            digest: Some(digest),
        };

        let path = download_installer(&temp_dir, &asset).expect("download should succeed");
        assert_eq!(fs::read(&path).unwrap(), payload);

        handle.join().unwrap();
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn rejects_non_mz_installer_and_cleans_up_part_file() {
        let payload = b"not a windows exe at all".to_vec();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let body = payload.clone();
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 0 {
                if line == "\r\n" {
                    break;
                }
                line.clear();
            }
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
        });

        let temp_dir =
            std::env::temp_dir().join(format!("fl-updater-bad-{}", std::process::id()));
        let _ = fs::remove_dir_all(&temp_dir);
        let asset = ReleaseAsset {
            id: 100,
            name: "Floating Lyrics_2.1.0_x64-setup.exe".to_string(),
            size: payload.len() as u64,
            browser_download_url: format!("http://{addr}/setup.exe"),
            digest: None,
        };

        let err = download_installer(&temp_dir, &asset).unwrap_err();
        assert!(err.contains("not a valid Windows executable"), "err: {err}");
        assert!(!temp_dir.join(UPDATES_DIR).join("Floating Lyrics_2.1.0_x64-setup.exe.part").exists());

        handle.join().unwrap();
        let _ = fs::remove_dir_all(&temp_dir);
    }
}
