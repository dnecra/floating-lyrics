//! Checks, downloads and runs the core lyrics server.
//!
//! This module deliberately knows nothing about Tauri so its logic can be unit
//! tested: callers pass in the app data directory and a status callback.
//!
//! Release contract: the latest GitHub release carries a self-contained `.exe`
//! (preferably named [`PREFERRED_ASSET_NAME`]). It is installed to
//! `<app data>/server-bin/` and tracked in `<app data>/server-update.json`.
//!
//! Update strategy:
//! - On first run (missing exe), downloads and installs the latest release
//!   before starting the server.
//! - On subsequent runs, applies any already-staged update and starts the
//!   installed server immediately without blocking on GitHub.
//! - Runs a single async background check (using `If-None-Match` ETag caching)
//!   and, if a newer release is found, stages it, restarts the server once, and
//!   invokes the restart hook so the UI reloads the updated frontend.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const HOST: &str = "127.0.0.1";
/// Bind address for the managed server: all interfaces (the server's own
/// default), so the LAN address listed in the tray actually answers. The
/// wrapper itself keeps talking to it over loopback ([`HOST`]).
pub const BIND_HOST: &str = "0.0.0.0";
pub const PORT: u16 = 1312;
/// Trailing slash matters: the server redirects `/lyrics` to `/lyrics/`, and the
/// readiness probe only accepts a direct 200.
pub const LYRICS_PATH: &str = "/lyrics/";
pub const READY_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Release source
// ---------------------------------------------------------------------------

const RELEASE_OWNER: &str = "dnecra";
const RELEASE_REPO: &str = "floating-lyrics";
const API_BASE: &str = "https://api.github.com";

/// Asset picked when the release has several matching files.
#[cfg(target_os = "windows")]
const PREFERRED_ASSET_NAME: &str = "floating-lyrics-server.exe";
#[cfg(not(target_os = "windows"))]
const PREFERRED_ASSET_NAME: &str = "floating-lyrics-server";

#[cfg(target_os = "windows")]
const RELEASE_ASSET_SUFFIX: &str = ".exe";
#[cfg(not(target_os = "windows"))]
const FALLBACK_ASSET_NAMES: &[&str] = &[];

/// Name of the executable on disk under `<app data>/server-bin/`.
#[cfg(target_os = "windows")]
const SERVER_EXE_NAME: &str = "floating-lyrics-server.exe";
#[cfg(not(target_os = "windows"))]
const SERVER_EXE_NAME: &str = "floating-lyrics-server";

/// File names older versions installed the server under; removed on install.
const LEGACY_SERVER_EXE_NAMES: &[&str] = &["lyrics-server-x64.exe"];

const USER_AGENT: &str = "floating-lyrics-client";
const READY_POLL: Duration = Duration::from_millis(250);
const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const PROBE_IO_TIMEOUT: Duration = Duration::from_millis(1000);
const API_TIMEOUT: Duration = Duration::from_secs(8);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// A release can exist for a moment before its exe is uploaded.
const MISSING_ASSET_RETRIES: u32 = 6;
const MISSING_ASSET_DELAY: Duration = Duration::from_secs(5);
const LOG_ROTATE_BYTES: u64 = 1_000_000;

const WATCHDOG_POLL: Duration = Duration::from_secs(2);
const MAX_RESTARTS: u32 = 5;
const STABLE_AFTER: Duration = Duration::from_secs(60);

static SERVER_CHILD: Mutex<Option<Child>> = Mutex::new(None);
/// Serialises start / restart / watchdog recovery.
static LIFECYCLE: Mutex<()> = Mutex::new(());
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
/// Only one watchdog may run, however often the server is (re)started.
static SUPERVISING: AtomicBool = AtomicBool::new(false);
/// Serialises background and manual server update checks.
static CHECKING: AtomicBool = AtomicBool::new(false);
/// A staged update is applied at most once per app run (never a restart loop).
static AUTO_APPLIED: AtomicBool = AtomicBool::new(false);
/// Run after the background update check restarts the server, so the UI can
/// reload the page: the front end is served by the process that was replaced.
static RESTART_HOOK: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);
/// Run whenever [`STATUS`] changes, keeping the tray menu in sync with zero polling.
static STATUS_HOOK: Mutex<Option<Box<dyn Fn(&Status) + Send>>> = Mutex::new(None);

static API_AGENT: OnceLock<ureq::Agent> = OnceLock::new();
static DOWNLOAD_AGENT: OnceLock<ureq::Agent> = OnceLock::new();
static HEALTH_AGENT: OnceLock<ureq::Agent> = OnceLock::new();

fn api_agent() -> &'static ureq::Agent {
    API_AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(API_TIMEOUT))
            .build()
            .into()
    })
}

fn download_agent() -> &'static ureq::Agent {
    DOWNLOAD_AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(DOWNLOAD_TIMEOUT))
            .build()
            .into()
    })
}

fn health_agent() -> &'static ureq::Agent {
    HEALTH_AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_connect(Some(Duration::from_millis(500)))
            .timeout_global(Some(Duration::from_millis(800)))
            .build()
            .into()
    })
}

struct SupervisorSlot;
impl Drop for SupervisorSlot {
    fn drop(&mut self) {
        SUPERVISING.store(false, Ordering::SeqCst);
    }
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, Deserialize)]
struct ReleaseAsset {
    id: u64,
    name: String,
    #[serde(default)]
    size: u64,
    /// `sha256:<hex>`; present on newer GitHub assets, verified when available.
    #[serde(default)]
    digest: Option<String>,
    browser_download_url: String,
}

struct ResolvedRelease {
    tag: String,
    asset: ReleaseAsset,
    etag: Option<String>,
}

enum ReleaseLookup {
    NotModified,
    Found(ResolvedRelease),
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct InstallRecord {
    #[serde(default)]
    installed_version: Option<String>,
    #[serde(default)]
    installed_asset_id: Option<u64>,
    #[serde(default)]
    pending_version: Option<String>,
    #[serde(default)]
    pending_asset_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    latest_etag: Option<String>,
}

impl InstallRecord {
    fn is_installed_current(&self, release: &ResolvedRelease) -> bool {
        self.installed_version.as_deref() == Some(release.tag.as_str())
            && self
                .installed_asset_id
                .is_none_or(|id| id == release.asset.id)
    }

    fn is_staged_current(&self, release: &ResolvedRelease, staged_path: &Path) -> bool {
        self.pending_version.as_deref() == Some(release.tag.as_str())
            && self.pending_asset_id == Some(release.asset.id)
            && staged_path.is_file()
    }
}

#[derive(Clone)]
struct Paths {
    bin_dir: PathBuf,
    exe: PathBuf,
    staged: PathBuf,
    record: PathBuf,
    log_dir: PathBuf,
}

fn paths(data_dir: &Path) -> Paths {
    let bin_dir = data_dir.join("server-bin");
    Paths {
        exe: bin_dir.join(SERVER_EXE_NAME),
        staged: bin_dir.join(format!("{SERVER_EXE_NAME}.new")),
        record: data_dir.join("server-update.json"),
        log_dir: data_dir.join("logs"),
        bin_dir,
    }
}

/// Reports progress / errors to the UI: `(message, window_should_be_visible)`.
pub type Report<'a> = &'a dyn Fn(&str, bool);

/// What the server manager is doing right now, mirrored in the tray menu.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    ResolvingLatest,
    Downloading,
    Installing,
    Failed,
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub phase: Phase,
    pub installed_version: Option<String>,
    pub latest_version: Option<String>,
    pub download_percent: Option<u8>,
    pub message: Option<String>,
}

static STATUS: Mutex<Status> = Mutex::new(Status {
    phase: Phase::Idle,
    installed_version: None,
    latest_version: None,
    download_percent: None,
    message: None,
});

pub fn status() -> Status {
    STATUS
        .lock()
        .map(|status| status.clone())
        .unwrap_or_default()
}

/// Seeds `STATUS.installed_version` from disk early at startup so the tray
/// immediately shows the installed server version before boot runs.
pub fn init_installed_version(data_dir: &Path) {
    let record = read_record(&paths(data_dir).record);
    if let Some(installed) = record.installed_version {
        set_status(|status| {
            if status.installed_version.is_none() {
                status.installed_version = Some(installed);
            }
        });
    }
}

/// True while a server update check, download, or install is in progress.
pub fn is_busy() -> bool {
    CHECKING.load(Ordering::SeqCst)
        || matches!(
            status().phase,
            Phase::ResolvingLatest | Phase::Downloading | Phase::Installing
        )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualCheckOutcome {
    UpToDate(Option<String>),
    Updated(String),
}

/// Installs the callback invoked whenever [`STATUS`] changes (replaces 1 s tray polling).
pub fn set_status_hook(hook: impl Fn(&Status) + Send + 'static) {
    if let Ok(mut slot) = STATUS_HOOK.lock() {
        *slot = Some(Box::new(hook));
    }
    let snapshot = status();
    notify_status(&snapshot);
}

fn notify_status(snapshot: &Status) {
    if let Ok(slot) = STATUS_HOOK.lock()
        && let Some(hook) = slot.as_ref()
    {
        hook(snapshot);
    }
}

fn set_status(update: impl FnOnce(&mut Status)) {
    let snapshot = {
        let Ok(mut status) = STATUS.lock() else {
            return;
        };
        update(&mut status);
        status.clone()
    };
    notify_status(&snapshot);
}

fn set_phase(phase: Phase, latest: Option<String>) {
    set_status(|status| {
        status.phase = phase;
        if latest.is_some() {
            status.latest_version = latest;
        }
        if phase != Phase::Downloading {
            status.download_percent = None;
        } else if status.download_percent.is_none() {
            status.download_percent = Some(0);
        }
        if phase == Phase::Idle {
            status.message = None;
        }
    });
}

fn set_download_percent(percent: u8) {
    set_status(|status| {
        status.phase = Phase::Downloading;
        status.download_percent = Some(percent.min(100));
    });
}

fn set_failed(message: String) {
    set_status(|status| {
        status.phase = Phase::Failed;
        status.message = Some(message);
    });
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Makes sure a server answers on [`PORT`]: reuses one that already does,
/// otherwise starts the installed managed binary immediately (downloading on
/// first run) and triggers a single async background update check.
pub fn launch(data_dir: &Path, report: Report) -> Result<(), String> {
    let _guard = LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    SHUTTING_DOWN.store(false, Ordering::SeqCst);
    let p = paths(data_dir);
    let record = read_record(&p.record);
    set_status(|status| status.installed_version = record.installed_version.clone());

    if probe() {
        if running_server_is_ours(&p) {
            spawn_background_update_check(data_dir.to_path_buf());
        }
        return Ok(());
    }
    let freshly_installed = start_managed(&p, report)?;
    // Skip redundant immediate GitHub check when first-time bootstrap just downloaded latest.
    if !freshly_installed {
        spawn_background_update_check(data_dir.to_path_buf());
    }
    Ok(())
}

/// Stops the managed server, applies a staged update if any, starts it again,
/// and runs a background check for any newer release.
pub fn restart(data_dir: &Path, report: Report) -> Result<(), String> {
    restart_inner(data_dir, report, true)
}

fn restart_inner(data_dir: &Path, report: Report, check_updates: bool) -> Result<(), String> {
    let _guard = LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
    SHUTTING_DOWN.store(false, Ordering::SeqCst);
    let p = paths(data_dir);

    kill_child();
    // A server of ours left over from an earlier run (it answers but is no
    // child of this app) can be replaced; anyone else's must not be killed.
    if probe() && running_server_is_ours(&p) {
        if let Some(pid) = running_server_pid() {
            terminate_process(pid);
        }
        wait_until_port_free(Duration::from_secs(5));
    }
    if probe() {
        // An external Floating Lyrics server (e.g. a dev server started outside
        // the wrapper) is already healthy on this port: don't kill it or fail a
        // manual restart — keep it idle so the caller still reloads the page.
        if check_updates && running_server_pid().is_some() {
            set_phase(Phase::Idle, None);
            return Ok(());
        }
        let error = format!(
            "another program is already serving {HOST}:{PORT}; close it and try again"
        );
        set_failed(error.clone());
        return Err(error);
    }
    let freshly_installed = start_managed(&p, report)?;
    if check_updates && !freshly_installed {
        spawn_background_update_check(data_dir.to_path_buf());
    }
    Ok(())
}

/// Called when the app exits. The Windows job object also kills the server if
/// this never runs (crash, Task Manager).
pub fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::SeqCst);
    kill_child();
}

/// Installs the callback invoked after a background server update restarted
/// the managed server. The front end is served by that server, so the UI has
/// to reload its page or it keeps showing the old client. Set once at startup.
pub fn set_restart_hook(hook: impl Fn() + Send + 'static) {
    if let Ok(mut slot) = RESTART_HOOK.lock() {
        *slot = Some(Box::new(hook));
    }
}

fn notify_restarted() {
    if let Ok(slot) = RESTART_HOOK.lock()
        && let Some(hook) = slot.as_ref()
    {
        hook();
    }
}

/// Restarts the managed server if it dies, with exponential backoff. Calls
/// `on_event(Ok)` after a successful recovery and `on_event(Err)` when giving
/// up. Runs until [`shutdown`] or until it gives up.
pub fn supervise(data_dir: PathBuf, on_event: impl Fn(Result<(), String>) + Send + 'static) {
    if SUPERVISING.swap(true, Ordering::SeqCst) {
        return; // already watching
    }
    std::thread::spawn(move || {
        let _slot = SupervisorSlot;
        let p = paths(&data_dir);
        let mut failures: u32 = 0;
        let mut healthy_since = Instant::now();
        // Set when a restart attempt itself failed, so the next tick retries.
        let mut retry_reason: Option<String> = None;
        loop {
            std::thread::sleep(WATCHDOG_POLL);
            if SHUTTING_DOWN.load(Ordering::SeqCst) {
                return;
            }
            let _guard = LIFECYCLE.lock().unwrap_or_else(|e| e.into_inner());
            if SHUTTING_DOWN.load(Ordering::SeqCst) {
                return;
            }
            let reason = match take_exited_child() {
                Some(status) => format!("exited unexpectedly ({status})"),
                None => match retry_reason.take() {
                    Some(reason) => reason,
                    None => continue, // running, or not ours to restart
                },
            };
            eprintln!("lyrics server problem: {reason}; restarting");

            if healthy_since.elapsed() >= STABLE_AFTER {
                failures = 0;
            }
            failures += 1;
            if failures > MAX_RESTARTS {
                on_event(Err(format!(
                    "the lyrics server keeps failing (last problem: {reason}); see server.log"
                )));
                return;
            }
            // 2s, 4s, 8s ... capped at 30s.
            let backoff = Duration::from_secs((1u64 << failures).min(30));
            std::thread::sleep(backoff);

            let result = spawn_server(&p).and_then(|()| wait_until_ready(READY_TIMEOUT));
            match result {
                Ok(()) => {
                    healthy_since = Instant::now();
                    on_event(Ok(()));
                }
                Err(error) => {
                    kill_child();
                    retry_reason = Some(error);
                }
            }
        }
    });
}

/// Waits for `GET /lyrics/` to answer 200 *from the server this app started*.
/// Fails fast if the managed server process has already exited, or if the port
/// is held by another process.
pub fn wait_until_ready(timeout: Duration) -> Result<(), String> {
    let started = Instant::now();
    let expected_pid = managed_child_pid();
    let mut foreign_pid: Option<u32> = None;
    let mut foreign_hits = 0;
    loop {
        if probe() {
            match running_server_pid() {
                // A server without the identity endpoint (older build) is trusted as before.
                None => return Ok(()),
                Some(pid) if expected_pid.is_none() || expected_pid == Some(pid) => return Ok(()),
                Some(pid) => {
                    if foreign_pid == Some(pid) {
                        foreign_hits += 1;
                    } else {
                        foreign_pid = Some(pid);
                        foreign_hits = 1;
                    }
                    if foreign_hits >= 5 {
                        return Err(format!(
                            "another program (pid {pid}) is already serving {HOST}:{PORT}; close it and try again"
                        ));
                    }
                }
            }
        }
        if let Some(status) = take_exited_child() {
            return Err(format!(
                "the lyrics server exited right after starting ({status}); see server.log"
            ));
        }
        if started.elapsed() >= timeout {
            return Err("the lyrics server did not become ready in time".to_string());
        }
        std::thread::sleep(READY_POLL);
    }
}

/// Waits for nothing to answer on the port anymore (a just-terminated server
/// can take a moment to release it).
fn wait_until_port_free(timeout: Duration) -> bool {
    let started = Instant::now();
    while probe() {
        if started.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(READY_POLL);
    }
    true
}

// ---------------------------------------------------------------------------
// Startup / install / update
// ---------------------------------------------------------------------------

/// Applies any staged update, downloads on first run only if the binary is
/// missing, then starts the managed server immediately.
/// Returns `Ok(true)` if a fresh first-time install happened (so the caller can
/// skip an immediate duplicate background check).
fn start_managed(p: &Paths, report: Report) -> Result<bool, String> {
    apply_staged_update(p);

    let mut freshly_installed = false;
    if !p.exe.is_file() {
        report("Downloading the lyrics server…", true);
        if let Err(error) = install_first_time(p, API_BASE) {
            set_failed(error.clone());
            return Err(error);
        }
        freshly_installed = true;
    }

    report("Starting the lyrics server…", false);
    if let Err(error) = spawn_server(p).and_then(|()| wait_until_ready(READY_TIMEOUT)) {
        set_failed(error.clone());
        return Err(error);
    }
    Ok(freshly_installed)
}

fn resolve_latest_release_with_retry(
    api_base: &str,
    etag: Option<&str>,
) -> Result<ReleaseLookup, String> {
    let mut attempt = 0;
    loop {
        match resolve_latest_release(api_base, etag) {
            Ok(lookup) => return Ok(lookup),
            Err(ResolveError::NoAsset(message)) if attempt + 1 < MISSING_ASSET_RETRIES => {
                eprintln!("{message}; retrying");
                attempt += 1;
                std::thread::sleep(MISSING_ASSET_DELAY);
            }
            Err(error) => return Err(error.to_string()),
        }
    }
}

fn install_first_time(p: &Paths, api_base: &str) -> Result<(), String> {
    set_phase(Phase::ResolvingLatest, None);
    let release = match resolve_latest_release_with_retry(api_base, None)? {
        ReleaseLookup::Found(release) => release,
        ReleaseLookup::NotModified => {
            return Err("GitHub returned 304 Not Modified without a local server binary".into());
        }
    };
    set_status(|status| status.latest_version = Some(release.tag.clone()));
    install_release(p, &release)
}

fn install_release(p: &Paths, release: &ResolvedRelease) -> Result<(), String> {
    fs::create_dir_all(&p.bin_dir).map_err(|e| e.to_string())?;
    set_phase(Phase::Downloading, Some(release.tag.clone()));
    let part = p.bin_dir.join(format!("{SERVER_EXE_NAME}.part"));
    download_asset(&release.asset, &part)?;
    set_phase(Phase::Installing, Some(release.tag.clone()));
    replace_file(&part, &p.exe)?;
    for legacy in LEGACY_SERVER_EXE_NAMES {
        let _ = fs::remove_file(p.bin_dir.join(legacy));
    }
    let mut record = read_record(&p.record);
    record.installed_version = Some(release.tag.clone());
    record.installed_asset_id = Some(release.asset.id);
    record.pending_version = None;
    record.pending_asset_id = None;
    if release.etag.is_some() {
        record.latest_etag = release.etag.clone();
    }
    write_record(&p.record, &record)?;
    set_status(|status| {
        status.phase = Phase::Idle;
        status.installed_version = Some(release.tag.clone());
        status.latest_version = Some(release.tag.clone());
        status.download_percent = None;
        status.message = None;
    });
    Ok(())
}

fn spawn_background_update_check(data_dir: PathBuf) {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(move || {
        struct CheckGuard;
        impl Drop for CheckGuard {
            fn drop(&mut self) {
                CHECKING.store(false, Ordering::SeqCst);
            }
        }
        let _guard = CheckGuard;

        let p = paths(&data_dir);
        match stage_update(&p, API_BASE) {
            Ok(Some(tag)) => {
                // Once an update is staged, apply it immediately (once per app run)
                // without spawning another duplicate update check.
                if !AUTO_APPLIED.swap(true, Ordering::SeqCst) {
                    let report = |message: &str, _visible: bool| eprintln!("{message}");
                    match restart_inner(&data_dir, &report, false) {
                        Ok(()) => notify_restarted(),
                        Err(error) => eprintln!("could not apply server update {tag}: {error}"),
                    }
                }
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!("server update check failed: {error}");
                set_failed(error);
            }
        }
    });
}

/// Quietly checks GitHub Releases (using ETag `If-None-Match`) when the tray
/// menu is opened, downloading and applying any newer server release without
/// flickering status or clobbering the tray on transient offline errors.
pub fn refresh_on_tray_open(data_dir: &Path) {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    struct CheckGuard;
    impl Drop for CheckGuard {
        fn drop(&mut self) {
            CHECKING.store(false, Ordering::SeqCst);
        }
    }
    let _guard = CheckGuard;

    let p = paths(data_dir);
    if !p.exe.is_file() {
        return;
    }
    match stage_update_inner(&p, API_BASE, false, true) {
        Ok(Some(tag)) => {
            let report = |message: &str, _visible: bool| eprintln!("{message}");
            match restart_inner(data_dir, &report, false) {
                Ok(()) => notify_restarted(),
                Err(error) => eprintln!("could not apply server update {tag}: {error}"),
            }
        }
        Ok(None) => {}
        Err(error) => {
            eprintln!("tray refresh server update check skipped: {error}");
        }
    }
}

/// Manually checks GitHub (bypassing ETag cache) for a newer server release,
/// downloads and applies it immediately if found, and reloads the UI.
pub fn check_for_updates_now(data_dir: &Path) -> Result<ManualCheckOutcome, String> {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return Ok(ManualCheckOutcome::UpToDate(status().installed_version));
    }
    struct CheckGuard;
    impl Drop for CheckGuard {
        fn drop(&mut self) {
            CHECKING.store(false, Ordering::SeqCst);
        }
    }
    let _guard = CheckGuard;

    let p = paths(data_dir);
    let report = |message: &str, _visible: bool| eprintln!("{message}");

    if !p.exe.is_file() {
        restart_inner(data_dir, &report, false)?;
        notify_restarted();
        let installed = read_record(&p.record)
            .installed_version
            .unwrap_or_else(|| "latest".to_string());
        return Ok(ManualCheckOutcome::Updated(installed));
    }

    match stage_update_inner(&p, API_BASE, true, false) {
        Ok(Some(tag)) => {
            restart_inner(data_dir, &report, false)?;
            notify_restarted();
            Ok(ManualCheckOutcome::Updated(tag))
        }
        Ok(None) => {
            let record = read_record(&p.record);
            if let Some(pending) = record.pending_version.filter(|_| p.staged.is_file()) {
                restart_inner(data_dir, &report, false)?;
                notify_restarted();
                return Ok(ManualCheckOutcome::Updated(pending));
            }
            Ok(ManualCheckOutcome::UpToDate(record.installed_version))
        }
        Err(error) => {
            eprintln!("manual server update check failed: {error}");
            set_failed(error.clone());
            Err(error)
        }
    }
}

/// Checks GitHub (using `If-None-Match` when an ETag is recorded) and stages a
/// newer release next to the running exe without touching it.
/// Returns the staged tag, if anything was newly staged.
fn stage_update(p: &Paths, api_base: &str) -> Result<Option<String>, String> {
    stage_update_inner(p, api_base, false, false)
}

fn stage_update_inner(
    p: &Paths,
    api_base: &str,
    bypass_etag: bool,
    quiet: bool,
) -> Result<Option<String>, String> {
    if !quiet {
        set_phase(Phase::ResolvingLatest, None);
    }
    let mut record = read_record(&p.record);
    let etag = if bypass_etag {
        None
    } else {
        record
            .installed_version
            .as_deref()
            .filter(|_| p.exe.is_file())
            .and(record.latest_etag.as_deref())
    };

    let release = match resolve_latest_release(api_base, etag).map_err(|e| e.to_string())? {
        ReleaseLookup::NotModified => {
            set_status(|status| {
                status.phase = Phase::Idle;
                if status.latest_version.is_none() {
                    status.latest_version = record.installed_version.clone();
                }
                status.message = None;
            });
            return Ok(None);
        }
        ReleaseLookup::Found(release) => release,
    };
    set_status(|status| status.latest_version = Some(release.tag.clone()));

    if record.is_installed_current(&release) || record.is_staged_current(&release, &p.staged) {
        if release.etag.is_some() && record.latest_etag != release.etag {
            record.latest_etag = release.etag;
            let _ = write_record(&p.record, &record);
        }
        set_phase(Phase::Idle, None);
        return Ok(None);
    }

    fs::create_dir_all(&p.bin_dir).map_err(|e| e.to_string())?;
    set_phase(Phase::Downloading, Some(release.tag.clone()));
    let part = p.bin_dir.join(format!("{SERVER_EXE_NAME}.new.part"));
    download_asset(&release.asset, &part)?;
    replace_file(&part, &p.staged)?;

    record.pending_version = Some(release.tag.clone());
    record.pending_asset_id = Some(release.asset.id);
    if release.etag.is_some() {
        record.latest_etag = release.etag;
    }
    write_record(&p.record, &record)?;
    set_phase(Phase::Idle, None);
    Ok(Some(release.tag))
}

/// Swaps a staged exe in. Only safe while no managed server is running; if the
/// exe is still locked the staged file is kept for the next attempt.
fn apply_staged_update(p: &Paths) {
    let mut record = read_record(&p.record);
    let Some(pending) = record.pending_version.clone() else {
        return;
    };
    if !p.staged.is_file() {
        record.pending_version = None;
        record.pending_asset_id = None;
        let _ = write_record(&p.record, &record);
        return;
    }
    if let Err(error) = replace_file(&p.staged, &p.exe) {
        eprintln!("could not apply the staged server update yet: {error}");
        return;
    }
    record.installed_version = Some(pending);
    record.installed_asset_id = record.pending_asset_id.take();
    record.pending_version = None;
    let _ = write_record(&p.record, &record);
    set_status(|status| {
        status.installed_version = record.installed_version.clone();
        status.phase = Phase::Idle;
        status.message = None;
    });
}

/// Moves `from` over `to`, keeping the old file until the move succeeded.
fn replace_file(from: &Path, to: &Path) -> Result<(), String> {
    let backup = to.with_extension("bak");
    let _ = fs::remove_file(&backup);
    let had_old = to.exists();
    if had_old {
        fs::rename(to, &backup).map_err(|e| format!("cannot replace {}: {e}", to.display()))?;
    }
    if let Err(error) = fs::rename(from, to) {
        if had_old {
            let _ = fs::rename(&backup, to);
        }
        return Err(error.to_string());
    }
    let _ = fs::remove_file(&backup);
    Ok(())
}

fn read_record(path: &Path) -> InstallRecord {
    fs::read_to_string(path)
        .ok()
        .and_then(|contents| serde_json::from_str(&contents).ok())
        .unwrap_or_default()
}

fn write_record(path: &Path, record: &InstallRecord) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let json = serde_json::to_string_pretty(record).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &json).map_err(|e| e.to_string())?;
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(path);
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(&tmp);
            fs::write(path, json).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// GitHub
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum ResolveError {
    /// The release exists but has no usable exe (yet).
    NoAsset(String),
    Other(String),
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolveError::NoAsset(m) | ResolveError::Other(m) => f.write_str(m),
        }
    }
}

fn github_token() -> Option<String> {
    std::env::var("GITHUB_TOKEN")
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
}

fn resolve_latest_release(
    api_base: &str,
    etag: Option<&str>,
) -> Result<ReleaseLookup, ResolveError> {
    let url = format!("{api_base}/repos/{RELEASE_OWNER}/{RELEASE_REPO}/releases/latest");
    let mut request = api_agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json");
    if let Some(token) = github_token() {
        request = request.header("Authorization", &format!("Bearer {token}"));
    }
    if let Some(etag) = etag.map(str::trim).filter(|value| !value.is_empty()) {
        request = request.header("If-None-Match", etag);
    }
    let mut response = request
        .call()
        .map_err(|e| ResolveError::Other(format!("failed to fetch the latest server release: {e}")))?;

    let status = response.status().as_u16();
    if status == 304 {
        return Ok(ReleaseLookup::NotModified);
    }
    if !(200..300).contains(&status) {
        return Err(ResolveError::Other(format!(
            "GitHub release check returned HTTP {status}"
        )));
    }

    let response_etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    let release: Release = response
        .body_mut()
        .read_json()
        .map_err(|e| ResolveError::Other(format!("failed to parse the server release: {e}")))?;

    let asset = select_release_asset(&release.assets)
        .cloned()
        .ok_or_else(|| {
            ResolveError::NoAsset(format!(
                "release {} has no {} asset",
                release.tag_name, PREFERRED_ASSET_NAME
            ))
        })?;

    Ok(ReleaseLookup::Found(ResolvedRelease {
        tag: release.tag_name,
        asset,
        etag: response_etag,
    }))
}

fn select_release_asset(assets: &[ReleaseAsset]) -> Option<&ReleaseAsset> {
    if let Some(preferred) = assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(PREFERRED_ASSET_NAME))
    {
        return Some(preferred);
    }
    #[cfg(target_os = "windows")]
    {
        assets.iter().find(|asset| {
            asset
                .name
                .to_ascii_lowercase()
                .ends_with(RELEASE_ASSET_SUFFIX)
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        FALLBACK_ASSET_NAMES.iter().find_map(|fallback| {
            assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(fallback))
        })
    }
}

fn is_valid_executable_header(header: &[u8]) -> bool {
    #[cfg(target_os = "windows")]
    {
        header.starts_with(b"MZ")
    }
    #[cfg(not(target_os = "windows"))]
    {
        !header.is_empty()
    }
}

fn invalid_executable_message(asset_name: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        format!("{asset_name} is not a Windows executable")
    }
    #[cfg(not(target_os = "windows"))]
    {
        format!("{asset_name} is not a valid executable")
    }
}

/// Streams the asset to `part`, verifying size, sha256 (when GitHub provides
/// one) and that it looks like a native executable. Removes `part` on failure.
fn download_asset(asset: &ReleaseAsset, part: &Path) -> Result<(), String> {
    let result = download_asset_inner(asset, part);
    if result.is_err() {
        let _ = fs::remove_file(part);
    }
    result
}

fn download_asset_inner(asset: &ReleaseAsset, part: &Path) -> Result<(), String> {
    let _ = fs::remove_file(part);
    let mut response = download_agent()
        .get(&asset.browser_download_url)
        .call()
        .map_err(|e| format!("failed to download {}: {e}", asset.name))?;

    let expected_size = if asset.size != 0 {
        asset.size
    } else {
        response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let mut reader = response.body_mut().as_reader();
    let mut file = File::create(part).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    let mut last_percent: Option<u8> = None;
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|e| format!("download of {} was interrupted: {e}", asset.name))?;
        if read == 0 {
            break;
        }
        if total == 0 && !is_valid_executable_header(&buffer[..read]) {
            return Err(invalid_executable_message(&asset.name));
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read]).map_err(|e| e.to_string())?;
        total += read as u64;
        if expected_size > 0 {
            let percent = ((total.saturating_mul(100)) / expected_size).min(100) as u8;
            if last_percent != Some(percent) {
                last_percent = Some(percent);
                set_download_percent(percent);
            }
        }
    }
    file.flush().map_err(|e| e.to_string())?;
    drop(file);

    if total == 0 {
        return Err(format!("{} downloaded empty", asset.name));
    }
    if asset.size != 0 && total != asset.size {
        return Err(format!(
            "{} is incomplete: got {total} of {} bytes",
            asset.name, asset.size
        ));
    }
    if let Some(expected) = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
    {
        let actual: String = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(format!("{} failed its sha256 check", asset.name));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(part, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("cannot mark {} executable: {e}", part.display()))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Process management
// ---------------------------------------------------------------------------

fn spawn_server(p: &Paths) -> Result<(), String> {
    if !p.exe.is_file() {
        return Err(format!("server executable is missing: {}", p.exe.display()));
    }
    fs::create_dir_all(&p.log_dir).map_err(|e| e.to_string())?;
    let log_path = p.log_dir.join("server.log");
    if fs::metadata(&log_path).map(|m| m.len()).unwrap_or(0) > LOG_ROTATE_BYTES {
        let _ = fs::rename(&log_path, p.log_dir.join("server.log.1"));
    }
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|e| format!("cannot open {}: {e}", log_path.display()))?;
    let log_err = log.try_clone().map_err(|e| e.to_string())?;

    let mut command = Command::new(&p.exe);
    command
        .current_dir(&p.bin_dir)
        // Listen on every interface so the LAN address in the tray is reachable.
        .env("HOST", BIND_HOST)
        .env("PORT", PORT.to_string())
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err);

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }

    let child = command
        .spawn()
        .map_err(|e| format!("failed to start the lyrics server: {e}"))?;
    #[cfg(windows)]
    job::assign(&child);

    if let Ok(mut slot) = SERVER_CHILD.lock() {
        *slot = Some(child);
    }
    Ok(())
}

fn kill_child() {
    let child = SERVER_CHILD.lock().ok().and_then(|mut slot| slot.take());
    if let Some(mut child) = child {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// If the managed server has exited, forgets it and returns its exit status.
fn take_exited_child() -> Option<std::process::ExitStatus> {
    let mut slot = SERVER_CHILD.lock().ok()?;
    let status = slot.as_mut()?.try_wait().ok().flatten()?;
    *slot = None;
    Some(status)
}

/// True when `HEAD /lyrics/` answers HTTP 200 on the loopback port.
pub fn probe() -> bool {
    reachable(HOST, PORT, LYRICS_PATH)
}

// ---------------------------------------------------------------------------
// Identity of the running server
// ---------------------------------------------------------------------------

/// Pid of the server answering on the port, when it reports one.
fn running_server_pid() -> Option<u32> {
    let mut response = health_agent()
        .get(&format!("http://{HOST}:{PORT}/api/v1/health"))
        .call()
        .ok()?;
    let body = response.body_mut().read_json::<serde_json::Value>().ok()?;
    body.get("pid")
        .and_then(|pid| pid.as_u64())
        .map(|pid| pid as u32)
}

/// Pid of the server child this app tracks, if it is still running.
fn managed_child_pid() -> Option<u32> {
    SERVER_CHILD.lock().ok()?.as_ref().map(Child::id)
}

/// True when the server answering on the port runs from the exe this app
/// installed (a leftover process from an earlier run, not a dev server).
fn running_server_is_ours(p: &Paths) -> bool {
    running_server_pid().is_some_and(|pid| process_is_exe(pid, &p.exe))
}

fn process_is_exe(pid: u32, exe: &Path) -> bool {
    process_exe_path(pid).is_some_and(|path| same_path(&path, exe))
}

fn same_path(a: &Path, b: &Path) -> bool {
    let full = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    full(a)
        .to_string_lossy()
        .eq_ignore_ascii_case(&full(b).to_string_lossy())
}

#[cfg(windows)]
fn process_exe_path(pid: u32) -> Option<PathBuf> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };

    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let ok =
            QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buffer.as_mut_ptr(), &mut length);
        CloseHandle(handle);
        if ok == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(
            &buffer[..length as usize],
        )))
    }
}

#[cfg(not(windows))]
fn process_exe_path(_pid: u32) -> Option<PathBuf> {
    None
}

/// Ends a process this app owns (only called after its exe was identified).
#[cfg(windows)]
fn terminate_process(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let ok = TerminateProcess(handle, 0) != 0;
        WaitForSingleObject(handle, 5000);
        CloseHandle(handle);
        ok
    }
}

#[cfg(unix)]
fn terminate_process(pid: u32) -> bool {
    let raw_pid = pid as libc::pid_t;
    if raw_pid <= 1 {
        return false;
    }
    if unsafe { libc::kill(raw_pid, libc::SIGTERM) } != 0 {
        return false;
    }
    let started = Instant::now();
    let mut escalated = false;
    while started.elapsed() < Duration::from_secs(5) {
        if unsafe { libc::kill(raw_pid, 0) } != 0 {
            return true;
        }
        if !escalated && started.elapsed() >= Duration::from_secs(3) {
            let _ = unsafe { libc::kill(raw_pid, libc::SIGKILL) };
            escalated = true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

#[cfg(not(any(windows, unix)))]
fn terminate_process(_pid: u32) -> bool {
    false
}

/// Endpoints tried in order in serverless mode; the first HTTP 200 wins.
pub const SERVERLESS_ENDPOINTS: &[(&str, u16, &str)] = &[
    ("localhost", PORT, "/lyrics/"),
    ("192.168.1.101", PORT, "/lyrics/"),
    ("192.168.99.42", PORT, "/lyrics/"),
];

/// Probes the serverless endpoints and returns the first reachable URL.
pub fn find_serverless_url() -> Option<String> {
    SERVERLESS_ENDPOINTS
        .iter()
        .find(|(host, port, path)| reachable(host, *port, path))
        .map(|(host, port, path)| format!("http://{host}:{port}{path}"))
}

/// Follows up to 4 redirects and reports whether the final answer is a 200.
fn reachable(host: &str, port: u16, path: &str) -> bool {
    let mut path = path.to_string();
    for _ in 0..4 {
        match probe_at(host, port, &path) {
            Some((200, _)) => return true,
            Some((status, Some(location))) if (300..400).contains(&status) => {
                path = normalize_location(&location);
            }
            _ => return false,
        }
    }
    false
}

fn normalize_location(location: &str) -> String {
    let Some(rest) = location
        .strip_prefix("http://")
        .or_else(|| location.strip_prefix("https://"))
    else {
        return location.to_string();
    };
    match rest.find('/') {
        Some(index) => rest[index..].to_string(),
        None => "/".to_string(),
    }
}

fn probe_at(host: &str, port: u16, path: &str) -> Option<(u16, Option<String>)> {
    for addr in (host, port).to_socket_addrs().ok()? {
        if let Some(result) = probe_addr_once(addr, host, path) {
            return Some(result);
        }
    }
    None
}

fn probe_addr_once(
    addr: SocketAddr,
    host: &str,
    path: &str,
) -> Option<(u16, Option<String>)> {
    let mut stream = TcpStream::connect_timeout(&addr, PROBE_CONNECT_TIMEOUT).ok()?;
    let _ = stream.set_read_timeout(Some(PROBE_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(PROBE_IO_TIMEOUT));

    let request = format!("HEAD {path} HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).ok()?;

    let mut head: Vec<u8> = Vec::with_capacity(256);
    let mut chunk = [0u8; 256];
    while head.len() < 4096
        && !head.windows(4).any(|window| window == b"\r\n\r\n")
        && !head.windows(2).any(|window| window == b"\n\n")
    {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(read) => head.extend_from_slice(&chunk[..read]),
        }
    }

    let head = String::from_utf8_lossy(&head);
    let mut lines = head.lines();
    let status = lines.next()?.split_whitespace().nth(1)?.parse::<u16>().ok()?;
    let location = lines
        .take_while(|line| !line.trim().is_empty())
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("location"))
        .map(|(_, value)| value.trim().to_string());
    Some((status, location))
}

#[cfg(test)]
fn probe_addr(addr: SocketAddr) -> bool {
    matches!(probe_addr_once(addr, HOST, LYRICS_PATH), Some((200, _)))
}

#[cfg(test)]
fn status_line_is_200(head: &[u8]) -> bool {
    let line = head.split(|b| *b == b'\r' || *b == b'\n').next().unwrap_or(&[]);
    let line = String::from_utf8_lossy(line);
    let mut parts = line.split_whitespace();
    matches!(parts.next(), Some(version) if version.starts_with("HTTP/")) && parts.next() == Some("200")
}

// ---------------------------------------------------------------------------
// Windows job object: the server dies with the app, even if the app is killed.
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod job {
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    /// The handle is intentionally never closed: the OS closes it when this
    /// process ends for any reason, which kills every process in the job.
    static JOB: OnceLock<isize> = OnceLock::new();

    fn job() -> Option<HANDLE> {
        let raw = *JOB.get_or_init(|| unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return 0;
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const core::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok == 0 {
                0
            } else {
                handle as isize
            }
        });
        if raw == 0 {
            None
        } else {
            Some(raw as HANDLE)
        }
    }

    pub fn assign(child: &Child) {
        if let Some(job) = job() {
            // Best effort: fails harmlessly if we are already inside a job
            // that forbids nesting.
            unsafe {
                AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fl-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Serves fixed responses by request path on an ephemeral port.
    fn fake_http(routes: Vec<(String, Vec<u8>, &'static str)>) -> (String, ()) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        serve_on(listener, routes, None);
        (base, ())
    }

    fn fake_exe(len: usize) -> Vec<u8> {
        let mut data = vec![7u8; len.max(4)];
        #[cfg(target_os = "windows")]
        {
            data[0] = b'M';
            data[1] = b'Z';
        }
        data
    }

    fn release_json(base: &str, tag: &str, id: u64, exe: &[u8], digest: Option<&str>) -> Vec<u8> {
        let digest = digest
            .map(|d| format!(",\"digest\":\"{d}\""))
            .unwrap_or_default();
        format!(
            "{{\"tag_name\":\"{tag}\",\"assets\":[\
             {{\"id\":1,\"name\":\"floating-lyrics-server.7z\",\"size\":5,\"browser_download_url\":\"{base}/x.7z\"}},\
             {{\"id\":{id},\"name\":\"{PREFERRED_ASSET_NAME}\",\"size\":{},\"browser_download_url\":\"{base}/exe\"{digest}}}]}}",
            exe.len()
        )
        .into_bytes()
    }

    fn sha256_hex(data: &[u8]) -> String {
        Sha256::digest(data)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    #[test]
    fn status_line_parsing_is_strict() {
        assert!(status_line_is_200(b"HTTP/1.1 200 OK\r\nX: y\r\n"));
        assert!(status_line_is_200(b"HTTP/1.0 200 OK\r\n"));
        assert!(!status_line_is_200(
            b"HTTP/1.1 308 Permanent Redirect\r\nContent-Length: 200 \r\n"
        ));
        assert!(!status_line_is_200(b"HTTP/1.1 404 Not Found\r\nX: 200 \r\n"));
        assert!(!status_line_is_200(b"garbage 200 OK"));
        assert!(!status_line_is_200(b""));
    }

    #[test]
    fn probe_accepts_only_a_real_200() {
        let (base, _s) = fake_http(vec![("/lyrics/".into(), b"<html>".to_vec(), "text/html")]);
        let addr: SocketAddr = base.trim_start_matches("http://").parse().unwrap();
        assert!(probe_addr(addr));

        let (base404, _s2) = fake_http(vec![]);
        let addr404: SocketAddr = base404.trim_start_matches("http://").parse().unwrap();
        assert!(!probe_addr(addr404));
    }

    #[test]
    fn serverless_probe_checks_the_full_url() {
        let (base, _s) = fake_http(vec![("/lyrics/".into(), b"<html>".to_vec(), "text/html")]);
        let addr: SocketAddr = base.trim_start_matches("http://").parse().unwrap();
        assert!(reachable("127.0.0.1", addr.port(), "/lyrics/"));
        assert!(!reachable("127.0.0.1", addr.port(), "/missing"));
    }

    #[test]
    fn redirect_locations_are_normalized() {
        assert_eq!(normalize_location("/lyrics/"), "/lyrics/");
        assert_eq!(
            normalize_location("http://127.0.0.1:1312/lyrics/"),
            "/lyrics/"
        );
        assert_eq!(normalize_location("http://127.0.0.1:1312"), "/");
    }

    #[test]
    fn probe_does_not_hang_on_a_silent_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let held: Vec<_> = listener.incoming().take(1).collect();
            std::thread::sleep(Duration::from_secs(5));
            drop(held);
        });
        let started = Instant::now();
        assert!(!probe_addr(addr));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn first_install_downloads_verifies_and_records() {
        let exe = fake_exe(200_000);
        let digest = format!("sha256:{}", sha256_hex(&exe));
        let base = fake_github("v2.0.1", 42, &exe, Some(&digest));
        let dir = temp_dir("install");
        let p = paths(&dir);
        install_first_time(&p, &base).unwrap();
        assert_eq!(fs::read(&p.exe).unwrap(), exe);
        let record = read_record(&p.record);
        assert_eq!(record.installed_version.as_deref(), Some("v2.0.1"));
        assert_eq!(record.installed_asset_id, Some(42));
        assert!(!p.bin_dir.join(format!("{SERVER_EXE_NAME}.part")).exists());
    }

    fn serve_on(
        listener: TcpListener,
        routes: Vec<(String, Vec<u8>, &'static str)>,
        etag: Option<String>,
    ) {
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap_or(0);
                let mut if_none_match: Option<String> = None;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = h.split_once(':')
                        && name.eq_ignore_ascii_case("if-none-match")
                    {
                        if_none_match = Some(value.trim().to_string());
                    }
                }
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                match routes.iter().find(|(p, _, _)| *p == path) {
                    Some((_, body, ctype)) => {
                        if let (Some(expected), Some(sent)) = (&etag, &if_none_match)
                            && expected == sent
                            && path.ends_with("/releases/latest")
                        {
                            let _ = write!(
                                stream,
                                "HTTP/1.1 304 Not Modified\r\nETag: {expected}\r\nConnection: close\r\n\r\n"
                            );
                            continue;
                        }
                        let etag_header = etag
                            .as_deref()
                            .filter(|_| path.ends_with("/releases/latest"))
                            .map(|value| format!("ETag: {value}\r\n"))
                            .unwrap_or_default();
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\n{etag_header}Content-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(body);
                    }
                    None => {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
            }
        });
    }

    /// Spins up a fake GitHub for one release and returns its base URL.
    fn fake_github(tag: &str, id: u64, exe: &[u8], digest: Option<&str>) -> String {
        fake_github_with_etag(tag, id, exe, digest, None)
    }

    fn fake_github_with_etag(
        tag: &str,
        id: u64,
        exe: &[u8],
        digest: Option<&str>,
        etag: Option<&str>,
    ) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        serve_on(
            l,
            vec![
                (
                    format!("/repos/{RELEASE_OWNER}/{RELEASE_REPO}/releases/latest"),
                    release_json(&base, tag, id, exe, digest),
                    "application/json",
                ),
                ("/exe".to_string(), exe.to_vec(), "application/octet-stream"),
            ],
            etag.map(ToOwned::to_owned),
        );
        base
    }

    #[test]
    fn etag_304_short_circuits_without_redownloading() {
        let dir = temp_dir("etag");
        let p = paths(&dir);
        let v1 = fake_exe(1_000);
        let base = fake_github_with_etag("v2.1.0", 11, &v1, None, Some("W/\"abc123\""));
        install_first_time(&p, &base).unwrap();
        assert_eq!(read_record(&p.record).latest_etag.as_deref(), Some("W/\"abc123\""));

        // Second check sends If-None-Match and receives 304 Not Modified.
        assert_eq!(stage_update(&p, &base).unwrap(), None);
        assert!(!p.staged.exists());

        // Manual check bypasses ETag and resolves against GitHub cleanly.
        assert_eq!(stage_update_inner(&p, &base, true, false).unwrap(), None);
        assert!(!p.staged.exists());
    }

    #[test]
    fn corrupt_download_is_rejected_and_cleaned_up() {
        let exe = fake_exe(50_000);
        let bad_digest = format!("sha256:{}", "0".repeat(64));
        let base = fake_github("v2.0.2", 7, &exe, Some(&bad_digest));
        let dir = temp_dir("corrupt");
        let p = paths(&dir);
        let error = install_first_time(&p, &base).unwrap_err();
        assert!(error.contains("sha256"), "{error}");
        assert!(!p.exe.exists());
        assert!(!p.bin_dir.join(format!("{SERVER_EXE_NAME}.part")).exists());
    }

    #[test]
    fn non_executable_download_is_rejected() {
        let not_exe = vec![1u8; 10_000];
        let base = fake_github("v2.0.3", 8, &not_exe, None);
        let dir = temp_dir("notexe");
        let p = paths(&dir);
        let error = install_first_time(&p, &base).unwrap_err();
        assert!(error.contains("executable"), "{error}");
        assert!(!p.exe.exists());
    }

    #[test]
    fn update_is_staged_then_applied_on_next_launch() {
        let dir = temp_dir("update");
        let p = paths(&dir);

        let v1 = fake_exe(1_000);
        let base1 = fake_github("v2.0.0", 1, &v1, None);
        install_first_time(&p, &base1).unwrap();

        assert_eq!(stage_update(&p, &base1).unwrap(), None);

        let v2 = fake_exe(2_000);
        let base2 = fake_github("v2.1.0", 2, &v2, None);
        assert_eq!(stage_update(&p, &base2).unwrap().as_deref(), Some("v2.1.0"));
        assert_eq!(fs::read(&p.exe).unwrap(), v1);
        assert_eq!(fs::read(&p.staged).unwrap(), v2);
        assert_eq!(stage_update(&p, &base2).unwrap(), None);

        apply_staged_update(&p);
        assert_eq!(fs::read(&p.exe).unwrap(), v2);
        assert!(!p.staged.exists());
        let record = read_record(&p.record);
        assert_eq!(record.installed_version.as_deref(), Some("v2.1.0"));
        assert_eq!(record.installed_asset_id, Some(2));
        assert_eq!(record.pending_version, None);
    }

    #[test]
    fn reuploaded_asset_under_same_tag_is_detected() {
        let dir = temp_dir("reupload");
        let p = paths(&dir);
        let v1 = fake_exe(1_000);
        install_first_time(&p, &fake_github("v2.0.0", 1, &v1, None)).unwrap();
        let v1b = fake_exe(1_500);
        let staged = stage_update(&p, &fake_github("v2.0.0", 99, &v1b, None)).unwrap();
        assert_eq!(staged.as_deref(), Some("v2.0.0"));
    }

    #[test]
    fn legacy_record_without_asset_id_counts_as_current() {
        let dir = temp_dir("legacy");
        let p = paths(&dir);
        let v1 = fake_exe(1_000);
        fs::create_dir_all(&p.bin_dir).unwrap();
        fs::write(&p.exe, &v1).unwrap();
        fs::write(&p.record, r#"{ "installed_version": "v2.0.0" }"#).unwrap();
        let base = fake_github("v2.0.0", 5, &v1, None);
        assert_eq!(stage_update(&p, &base).unwrap(), None);
    }

    #[test]
    fn large_download_is_not_truncated_by_a_body_limit() {
        let exe = fake_exe(12 * 1024 * 1024);
        let base = fake_github(
            "v3.0.0",
            3,
            &exe,
            Some(&format!("sha256:{}", sha256_hex(&exe))),
        );
        let dir = temp_dir("large");
        let p = paths(&dir);
        install_first_time(&p, &base).unwrap();
        assert_eq!(fs::metadata(&p.exe).unwrap().len(), exe.len() as u64);
    }

    #[test]
    fn unreachable_github_is_a_quick_error_not_a_hang() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        drop(l);
        let started = Instant::now();
        assert!(resolve_latest_release(&base, None).is_err());
        assert!(started.elapsed() < API_TIMEOUT + Duration::from_secs(2));
    }

    #[test]
    fn replace_file_restores_the_old_file_when_the_move_fails() {
        let dir = temp_dir("replace");
        let to = dir.join("a.exe");
        fs::write(&to, b"old").unwrap();
        let missing = dir.join("does-not-exist");
        assert!(replace_file(&missing, &to).is_err());
        assert_eq!(fs::read(&to).unwrap(), b"old");
    }

    #[test]
    fn same_path_ignores_case() {
        let dir = temp_dir("same-path");
        let exe = dir.join("Server.EXE");
        fs::write(&exe, b"MZ").unwrap();
        assert!(same_path(&exe, &dir.join("server.exe")));
        assert!(!same_path(&exe, &dir.join("other.exe")));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Real processes against the fixed port, so everything lives in one test.
    #[cfg(unix)]
    #[test]
    fn process_lifecycle_fail_fast_logging_and_watchdog() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::mpsc;

        let dir = temp_dir("proc");
        let p = paths(&dir);
        fs::create_dir_all(&p.bin_dir).unwrap();
        let write_exe = |body: &str| {
            fs::write(&p.exe, body).unwrap();
            fs::set_permissions(&p.exe, fs::Permissions::from_mode(0o755)).unwrap();
        };

        // 1. A server that dies immediately is reported fast, not after 30 s.
        write_exe("#!/bin/sh\necho boom >&2\nexit 3\n");
        spawn_server(&p).unwrap();
        let started = Instant::now();
        let error = wait_until_ready(Duration::from_secs(20)).unwrap_err();
        assert!(error.contains("exited right after starting"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(5));
        let log = fs::read_to_string(p.log_dir.join("server.log")).unwrap();
        assert!(log.contains("boom"), "stderr must land in server.log: {log}");

        // 2. A working server (binds HOST:PORT from the environment) becomes ready.
        write_exe(
            "#!/usr/bin/env python3\nimport os,http.server,socketserver\n\
             class S(http.server.HTTPServer):\n\
             \tdef server_bind(self):\n\t\tsocketserver.TCPServer.server_bind(self)\n\t\tself.server_name='localhost';self.server_port=self.server_address[1]\n\
             class H(http.server.BaseHTTPRequestHandler):\n\
             \tdef do_HEAD(s):\n\t\ts.send_response(200 if s.path=='/lyrics/' else 404);s.end_headers()\n\
             \tdo_GET=do_HEAD\n\
             \tdef log_message(s,*a):pass\n\
             S((os.environ['HOST'],int(os.environ['PORT'])),H).serve_forever()\n",
        );
        spawn_server(&p).unwrap();
        wait_until_ready(Duration::from_secs(10)).unwrap();
        assert!(probe());

        // 3. The watchdog notices a killed server and brings it back, even when
        //    the first restart attempt itself fails (flag file => fail once).
        let flag = dir.join("failed-once");
        let flaky = format!(
            "#!/usr/bin/env python3\n\
             import os, sys, pathlib, http.server, socketserver\n\
             flag = pathlib.Path({flag_path:?})\n\
             if not flag.exists():\n\
             \tflag.touch()\n\
             \tsys.exit(1)\n\
             class S(http.server.HTTPServer):\n\
             \tdef server_bind(self):\n\t\tsocketserver.TCPServer.server_bind(self)\n\t\tself.server_name='localhost';self.server_port=self.server_address[1]\n\
             class H(http.server.BaseHTTPRequestHandler):\n\
             \tdef do_HEAD(s):\n\t\ts.send_response(200 if s.path=='/lyrics/' else 404);s.end_headers()\n\
             \tdo_GET=do_HEAD\n\
             \tdef log_message(s,*a):pass\n\
             S((os.environ['HOST'],int(os.environ['PORT'])),H).serve_forever()\n",
            flag_path = flag.to_string_lossy()
        );
        let tmp = dir.join("flaky.tmp");
        fs::write(&tmp, flaky).unwrap();
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755)).unwrap();
        fs::rename(&tmp, &p.exe).unwrap();
        let (tx, rx) = mpsc::channel();
        SHUTTING_DOWN.store(false, Ordering::SeqCst);
        supervise(dir.clone(), move |event| {
            let _ = tx.send(event);
        });
        {
            let mut slot = SERVER_CHILD.lock().unwrap();
            let child = slot.as_mut().unwrap();
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let event = rx.recv_timeout(Duration::from_secs(40)).unwrap_or_else(|e| {
            let log = fs::read_to_string(p.log_dir.join("server.log")).unwrap_or_default();
            panic!("watchdog event: {e}\nserver.log:\n{log}");
        });
        assert!(event.is_ok(), "{event:?}");
        assert!(flag.exists(), "the first restart attempt should have failed");
        assert!(probe());

        // 4. shutdown() stops it and the port closes.
        shutdown();
        std::thread::sleep(Duration::from_millis(500));
        assert!(!probe());
    }
}
