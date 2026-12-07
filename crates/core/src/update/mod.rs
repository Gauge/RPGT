//! Background update check, verified release download, safe unpacking, and
//! atomic self-update with backup and rollback.

pub mod download;
pub mod install;
pub mod unpack;

#[cfg(test)]
mod tests;

pub use download::{DownloadOutcome, DownloadProgress};
pub use install::{
    backup_root, cleanup_after_start, failed_path, manifest_path, old_sibling_path, pending_path,
    prune_old_downloads, read_manifest, read_pending, read_started, record_successful_start,
    remove_pending, remove_started, rollback_from_manifest, started_path, swap_files_for_version,
    swap_files_with_backup, take_failed, write_failed, write_pending, write_started, FailedUpdate,
    ManifestEntry, PendingUpdate, StartedMarker, SwapManifest, BACKUP_DIR_NAME, FAILED_VERSION,
    MANIFEST_FILE_NAME, MANIFEST_VERSION, PENDING_VERSION, STARTED_VERSION,
};
pub use unpack::unpack_archive;

use crate::config::Settings;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::cmp::Ordering as CmpOrdering;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const CHECK_FOR_UPDATES_KEY: &str = "check_for_updates";
pub const DOWNLOAD_PAGE_URL: &str = "https://gauge.github.io/RPGT/";
pub const LATEST_RELEASE_URL: &str = "https://api.github.com/repos/Gauge/RPGT/releases/latest";
const RELEASE_HTML_PREFIX: &str = "https://github.com/Gauge/RPGT/";
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const LOCK_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const STARTUP_CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

/// Whether start-up update checks are enabled in settings (default: `true`).
pub fn check_for_updates_enabled(cfg: &Settings) -> bool {
    cfg.interface.check_for_updates.unwrap_or(true)
}

/// The clean package semver of this binary (without `+commit` build metadata).
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// User-Agent header sent for update requests: `RPGT/<version>`.
pub fn user_agent(version: &str) -> String {
    let clean = version.split('+').next().unwrap_or(version);
    format!("RPGT/{clean}")
}

/// A parsed Semantic Version 2.0.0 value (build metadata ignored in comparison).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Vec<PreId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreId {
    Num(u64),
    Alpha(String),
}

impl Ord for PreId {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        match (self, other) {
            (Self::Num(a), Self::Num(b)) => a.cmp(b),
            // SemVer 2.0.0 §11.4.3: numeric identifiers always have lower precedence
            // than non-numeric identifiers.
            (Self::Num(_), Self::Alpha(_)) => CmpOrdering::Less,
            (Self::Alpha(_), Self::Num(_)) => CmpOrdering::Greater,
            (Self::Alpha(a), Self::Alpha(b)) => a.cmp(b),
        }
    }
}

impl PartialOrd for PreId {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
                // SemVer 2.0.0 §11.3: a pre-release version has lower precedence
                // than a normal version.
                (true, true) => CmpOrdering::Equal,
                (true, false) => CmpOrdering::Greater,
                (false, true) => CmpOrdering::Less,
                (false, false) => self.pre.cmp(&other.pre),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            f.write_str("-")?;
            for (i, id) in self.pre.iter().enumerate() {
                if i > 0 {
                    f.write_str(".")?;
                }
                match id {
                    PreId::Num(n) => write!(f, "{n}")?,
                    PreId::Alpha(s) => f.write_str(s)?,
                }
            }
        }
        Ok(())
    }
}

impl SemVer {
    /// Parse a SemVer 2.0.0 string, tolerating a leading `v` or `V` and `+build` metadata.
    pub fn parse(raw: &str) -> Result<Self> {
        let trimmed = raw.trim();
        let trimmed = trimmed
            .strip_prefix('v')
            .or_else(|| trimmed.strip_prefix('V'))
            .unwrap_or(trimmed);
        // Strip +build metadata (ignored in precedence per SemVer 2.0.0 §10).
        let core_and_pre = trimmed.split('+').next().unwrap_or("");
        let (core, pre_str) = match core_and_pre.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (core_and_pre, None),
        };
        let mut nums = core.split('.');
        let major_s = nums.next().context("missing major version")?;
        let minor_s = nums.next().context("missing minor version")?;
        let patch_s = nums.next().context("missing patch version")?;
        ensure!(
            nums.next().is_none(),
            "too many version components: {raw:?}"
        );

        let major = parse_semver_num(major_s, raw)?;
        let minor = parse_semver_num(minor_s, raw)?;
        let patch = parse_semver_num(patch_s, raw)?;

        let mut pre = Vec::new();
        if let Some(p) = pre_str {
            ensure!(!p.is_empty(), "empty prerelease identifier: {raw:?}");
            for part in p.split('.') {
                ensure!(!part.is_empty(), "empty prerelease segment: {raw:?}");
                ensure!(
                    part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                    "invalid prerelease character in {raw:?}"
                );
                if part.bytes().all(|b| b.is_ascii_digit()) {
                    pre.push(PreId::Num(parse_semver_num(part, raw)?));
                } else {
                    pre.push(PreId::Alpha(part.to_owned()));
                }
            }
        }

        Ok(Self {
            major,
            minor,
            patch,
            pre,
        })
    }
}

fn parse_semver_num(s: &str, full: &str) -> Result<u64> {
    ensure!(!s.is_empty(), "empty numeric segment in {full:?}");
    ensure!(
        s.len() == 1 || !s.starts_with('0'),
        "leading zero in numeric segment of {full:?}"
    );
    s.parse::<u64>()
        .with_context(|| format!("invalid version number in {full:?}"))
}

/// Endpoints and host policy for update checks and downloads.
#[derive(Clone, Debug)]
pub struct UpdateEndpoints {
    latest_url: String,
    host_policy: download::HostPolicy,
    https_only: bool,
}

impl UpdateEndpoints {
    pub fn production() -> Self {
        Self {
            latest_url: LATEST_RELEASE_URL.to_owned(),
            host_policy: download::HostPolicy::production(),
            https_only: true,
        }
    }

    #[cfg(test)]
    pub fn for_test(base_url: impl Into<String>) -> Self {
        let base = base_url.into().trim_end_matches('/').to_owned();
        Self {
            latest_url: format!("{base}/repos/Gauge/RPGT/releases/latest"),
            host_policy: download::HostPolicy::for_test_origin(&base),
            https_only: false,
        }
    }
}

/// One downloadable asset from a GitHub release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
}

/// Information about a newer available release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableUpdate {
    pub version: String,
    pub html_url: String,
    pub archive: Option<ReleaseAsset>,
    pub checksums_url: Option<String>,
    pub can_self_update: bool,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
}

/// Expected archive file name for the current platform and target version.
pub fn platform_archive_name(version: &str) -> Option<String> {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(format!("rpgt-{version}-linux-x86_64.tar.gz"))
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some(format!("rpgt-{version}-windows-x86_64.zip"))
    } else {
        None
    }
}

/// Expected SHA256SUMS asset name for a version.
pub fn checksums_asset_name(version: &str) -> String {
    format!("rpgt-{version}-SHA256SUMS")
}

/// Validate a release `html_url` before opening it in a browser.
pub fn safe_release_url(raw: &str) -> String {
    if raw.starts_with(RELEASE_HTML_PREFIX) {
        raw.to_owned()
    } else {
        DOWNLOAD_PAGE_URL.to_owned()
    }
}

/// Returns `true` if `exe_path` looks like a dev / `cargo run` build rather
/// than an unpacked release archive.
pub fn is_dev_build(exe_path: &Path) -> bool {
    // 1. Executable inside a Cargo `target/` directory.
    if exe_path.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("target"))
    }) {
        return true;
    }
    // 2. Release archive layout check: at least one companion file shipped by
    //    `tools/release.sh` must sit beside the executable.
    let Some(dir) = exe_path.parent() else {
        return true;
    };
    const RELEASE_MARKERS: &[&str] = &[
        "THIRD-PARTY-LICENSES",
        "RPGTTranslate.dll",
        "rpgt-ct2",
        "rpgt-ct2.exe",
        "rpgt.com",
    ];
    !RELEASE_MARKERS.iter().any(|name| dir.join(name).is_file())
}

/// Check whether `dir` is writable by creating and deleting a temporary probe file.
pub fn is_dir_writable(dir: &Path) -> bool {
    static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = PROBE_SEQ.fetch_add(1, Ordering::Relaxed);
    let probe = dir.join(format!(
        ".rpgt-update-write-test-{}-{seq}",
        std::process::id()
    ));
    match OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Whether RPGT can self-update the installation at `exe_path`.
pub fn can_self_update_at(exe_path: &Path) -> bool {
    !is_dev_build(exe_path) && exe_path.parent().is_some_and(is_dir_writable)
}

/// Check for a newer release using the production endpoint, respecting
/// `check_for_updates` in `cfg`. When `check_for_updates` is false, makes
/// zero network requests.
pub fn check_for_update(cfg: &Settings) -> Result<Option<AvailableUpdate>> {
    if !check_for_updates_enabled(cfg) {
        return Ok(None);
    }
    let exe_path = std::env::current_exe().unwrap_or_default();
    check_latest_with_endpoints(current_version(), &exe_path, &UpdateEndpoints::production())
}

/// Check for a newer release against `endpoints` (used by tests and `check_for_update`).
pub fn check_latest_with_endpoints(
    current_ver: &str,
    exe_path: &Path,
    endpoints: &UpdateEndpoints,
) -> Result<Option<AvailableUpdate>> {
    let current = SemVer::parse(current_ver)?;
    let agent = crate::http::external(crate::http::ExternalOpts {
        proxy: if endpoints.https_only {
            crate::http::ProxyPolicy::System
        } else {
            crate::http::ProxyPolicy::None
        },
        max_redirects: Some(0),
        https_only: endpoints.https_only,
        http_status_as_error: false,
        timeout_global: Some(CHECK_TIMEOUT),
        timeout_connect: Some(CHECK_TIMEOUT),
        ..Default::default()
    });

    let response = agent
        .get(&endpoints.latest_url)
        .header("User-Agent", &user_agent(current_ver))
        .header("Accept", "application/vnd.github+json")
        .call()
        .context("requesting latest release")?;

    let status = response.status().as_u16();
    ensure!(status == 200, "release check returned HTTP {status}");

    let body = response
        .into_body()
        .with_config()
        .limit(512 * 1024)
        .read_to_string()
        .context("reading release response")?;
    let release: GithubRelease =
        serde_json::from_str(&body).context("parsing release response JSON")?;

    if release.draft || release.prerelease {
        return Ok(None);
    }

    let latest = SemVer::parse(&release.tag_name)?;
    if latest <= current {
        return Ok(None);
    }

    let version_str = latest.to_string();
    let expected_archive = platform_archive_name(&version_str);
    let expected_sums = checksums_asset_name(&version_str);

    let archive = expected_archive.as_deref().and_then(|wanted| {
        release
            .assets
            .iter()
            .find(|a| a.name == wanted)
            .map(|a| ReleaseAsset {
                name: a.name.clone(),
                url: a.browser_download_url.clone(),
                size: a.size,
            })
    });
    let checksums_url = release
        .assets
        .iter()
        .find(|a| a.name == expected_sums)
        .map(|a| a.browser_download_url.clone());

    let can_self_update =
        archive.is_some() && checksums_url.is_some() && can_self_update_at(exe_path);

    Ok(Some(AvailableUpdate {
        version: version_str,
        html_url: safe_release_url(&release.html_url),
        archive,
        checksums_url,
        can_self_update,
    }))
}

/// Directory where updates are downloaded and staged: `<app dir>/updates/<version>/`.
pub fn version_dir(app_dir: &Path, version: &str) -> PathBuf {
    app_dir.join("updates").join(version)
}

/// Result of downloading, verifying, and unpacking an update.
#[derive(Debug)]
pub enum StageOutcome {
    /// Unpacked and ready in `<app dir>/updates/<version>/staged/`.
    Ready(PathBuf),
    /// Cancelled by the user.
    Cancelled,
}

/// Download, SHA-256 verify, and unpack an update into `<app dir>/updates/<v>/staged/`.
pub fn download_and_stage(
    app_dir: &Path,
    update: &AvailableUpdate,
    endpoints: &UpdateEndpoints,
    cancel: &AtomicBool,
    on_progress: impl FnMut(DownloadProgress),
) -> Result<StageOutcome> {
    let archive = update
        .archive
        .as_ref()
        .context("release has no matching platform archive")?;
    let checksums_url = update
        .checksums_url
        .as_deref()
        .context("release is missing SHA256SUMS")?;

    let dest_dir = version_dir(app_dir, &update.version);
    let ua = user_agent(current_version());

    let outcome = download::download_and_verify(
        &dest_dir,
        &archive.name,
        &archive.url,
        checksums_url,
        archive.size,
        &ua,
        &endpoints.host_policy,
        cancel,
        on_progress,
    )?;

    match outcome {
        DownloadOutcome::Cancelled => Ok(StageOutcome::Cancelled),
        DownloadOutcome::Verified(archive_path) => {
            if cancel.load(Ordering::Relaxed) {
                return Ok(StageOutcome::Cancelled);
            }
            let staged_dir = dest_dir.join("staged");
            unpack::unpack_archive(&archive_path, &staged_dir)?;
            Ok(StageOutcome::Ready(staged_dir))
        }
    }
}

/// Path of the shared/exclusive app instance lock: `<app dir>/state/locks/instance.lock`.
pub fn instance_lock_path(app_dir: &Path) -> PathBuf {
    app_dir.join("state").join("locks").join("instance.lock")
}

fn open_instance_lock(app_dir: &Path) -> Result<File> {
    let path = instance_lock_path(app_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)?)
}

/// Acquire a shared lock while a GUI instance is running. Multiple instances
/// may hold the shared lock; an updater requires an exclusive lock and will
/// wait or defer while any shared lock is held.
pub fn acquire_instance_shared_lock(app_dir: &Path) -> Option<File> {
    let file = open_instance_lock(app_dir).ok()?;
    file.try_lock_shared().ok()?;
    Some(file)
}

/// Try to acquire an exclusive lock before swapping binaries. Returns `None` if
/// another RPGT process is using the same app dir.
pub fn try_acquire_update_exclusive_lock(app_dir: &Path) -> Option<File> {
    let file = open_instance_lock(app_dir).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Action returned by [`apply_pending_on_startup`].
#[derive(Debug, PartialEq, Eq)]
pub enum StartupUpdateAction {
    /// No pending update applied; continue normal GUI start-up.
    Continue,
    /// Update was applied and the new executable has been launched; exit now.
    ExitForRestart,
}

/// Build a [`PendingUpdate`] record for the currently running executable.
pub fn make_pending_update(
    target_version: &str,
    staged_dir: PathBuf,
    html_url: Option<String>,
) -> Result<PendingUpdate> {
    let exe_path = std::env::current_exe().context("locating current executable")?;
    let exe_dir = exe_path
        .parent()
        .context("current executable has no parent directory")?
        .to_path_buf();
    let exe_name = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("current executable has invalid file name")?
        .to_owned();
    Ok(PendingUpdate {
        version: PENDING_VERSION,
        target_version: target_version.to_owned(),
        old_version: current_version().to_owned(),
        staged_dir,
        exe_dir,
        exe_name,
        html_url,
    })
}

/// Spawn the new (or restored old) RPGT executable with the same working
/// directory and no extra arguments.
pub fn spawn_restarted_child(exe_path: &Path) -> Result<Child> {
    let cwd = std::env::current_dir().ok();
    let mut cmd = Command::new(exe_path);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("starting {}", exe_path.display()))
}

/// Spawn the new (or restored old) RPGT executable with the same working
/// directory and no extra arguments.
pub fn spawn_restarted_exe(exe_path: &Path) -> Result<()> {
    let _ = spawn_restarted_child(exe_path)?;
    Ok(())
}

/// Wait up to `confirm_timeout` for the spawned new executable to write
/// `started.json` for `pending.target_version`.
/// - If the marker appears: returns `Ok(true)`.
/// - If the child exits before the marker appears: rolls back `exe_dir` from
///   `manifest`, writes `failed.json`, respawns the old exe via `spawn_old`,
///   and returns `Ok(false)`.
/// - If `confirm_timeout` elapses while the child is still running without a
///   marker: leaves everything as-is and returns `Ok(true)`.
fn wait_for_started_or_rollback(
    app_dir: &Path,
    pending: &PendingUpdate,
    manifest: &SwapManifest,
    mut child: Child,
    confirm_timeout: Duration,
    mut spawn_old: impl FnMut(&Path) -> Result<()>,
) -> Result<bool> {
    let deadline = Instant::now() + confirm_timeout;
    let marker_ready =
        |dir: &Path, target: &str| read_started(dir).is_some_and(|m| m.app_version == target);

    loop {
        if marker_ready(app_dir, &pending.target_version) {
            return Ok(true);
        }
        if let Ok(Some(_status)) = child.try_wait() {
            if marker_ready(app_dir, &pending.target_version) {
                return Ok(true);
            }
            rollback_from_manifest(&pending.exe_dir, manifest);
            let _ = write_failed(
                app_dir,
                &FailedUpdate {
                    version: FAILED_VERSION,
                    target_version: pending.target_version.clone(),
                    html_url: pending.html_url.clone(),
                },
            );
            let exe_path = pending.exe_dir.join(&pending.exe_name);
            let _ = spawn_old(&exe_path);
            return Ok(false);
        }
        if Instant::now() >= deadline {
            // Child is still running after timeout with no marker: leave everything as-is.
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Apply a pending update before the GUI opens (for "On next start").
/// If another RPGT process holds the app dir lock, keeps the update pending.
pub fn apply_pending_on_startup(app_dir: &Path) -> StartupUpdateAction {
    apply_pending_with(
        app_dir,
        STARTUP_CONFIRM_TIMEOUT,
        spawn_restarted_child,
        spawn_restarted_exe,
    )
}

pub(crate) fn apply_pending_with(
    app_dir: &Path,
    confirm_timeout: Duration,
    mut spawn_new: impl FnMut(&Path) -> Result<Child>,
    mut spawn_old: impl FnMut(&Path) -> Result<()>,
) -> StartupUpdateAction {
    let pending = match read_pending(app_dir) {
        Ok(Some(p)) => p,
        Ok(None) => return StartupUpdateAction::Continue,
        Err(err) => {
            eprintln!("Could not read pending update marker: {err:#}");
            remove_pending(app_dir);
            return StartupUpdateAction::Continue;
        }
    };

    let Some(lock) = try_acquire_update_exclusive_lock(app_dir) else {
        // Another RPGT process is running on this app dir; keep pending.
        return StartupUpdateAction::Continue;
    };

    let manifest = match swap_files_for_version(
        &pending.exe_dir,
        &pending.staged_dir,
        &pending.old_version,
        &pending.target_version,
    ) {
        Ok(manifest) => manifest,
        Err(err) => {
            eprintln!("Pending update failed and was rolled back: {err:#}");
            remove_pending(app_dir);
            let _ = write_failed(
                app_dir,
                &FailedUpdate {
                    version: FAILED_VERSION,
                    target_version: pending.target_version,
                    html_url: pending.html_url,
                },
            );
            drop(lock);
            return StartupUpdateAction::Continue;
        }
    };

    remove_pending(app_dir);
    remove_started(app_dir);
    drop(lock);

    let new_exe = pending.exe_dir.join(&pending.exe_name);
    let child = match spawn_new(&new_exe) {
        Ok(child) => child,
        Err(err) => {
            eprintln!(
                "Updated RPGT, but could not start {}: {err:#}",
                new_exe.display()
            );
            rollback_from_manifest(&pending.exe_dir, &manifest);
            let _ = write_failed(
                app_dir,
                &FailedUpdate {
                    version: FAILED_VERSION,
                    target_version: pending.target_version,
                    html_url: pending.html_url,
                },
            );
            return StartupUpdateAction::Continue;
        }
    };

    let _ = wait_for_started_or_rollback(
        app_dir,
        &pending,
        &manifest,
        child,
        confirm_timeout,
        &mut spawn_old,
    );
    StartupUpdateAction::ExitForRestart
}

/// Spawn the short-lived apply step for "Restart now", after writing `pending.json`.
/// Runs the staged executable (if present) or the current executable with the
/// hidden `apply-update` subcommand so the current process can exit and release
/// its instance lock and Windows file handles first.
pub fn spawn_apply_step(app_dir: &Path, pending: &PendingUpdate) -> Result<()> {
    write_pending(app_dir, pending)?;
    let helper_exe = {
        let staged = pending.staged_dir.join(&pending.exe_name);
        if staged.is_file() {
            staged
        } else {
            std::env::current_exe().context("locating current executable")?
        }
    };
    let cwd = std::env::current_dir().ok();
    let mut cmd = Command::new(&helper_exe);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.arg("apply-update")
        .arg("--app-dir")
        .arg(app_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("spawning update apply helper {}", helper_exe.display()))?;
    Ok(())
}

/// Execute the hidden `apply-update` helper: wait up to 10 s for the previous
/// GUI process to exit and release its lock, swap files with backup/rollback,
/// spawn the new exe and wait up to 60 s for `started.json` (rolling back and
/// respawning the old exe if the new exe exits early). If the lock cannot be
/// acquired in time, keeps `pending.json` and respawns the old exe so the user
/// is not left with no window open.
pub fn run_apply_update_helper(app_dir: &Path) -> Result<()> {
    run_apply_update_with(
        app_dir,
        LOCK_WAIT_TIMEOUT,
        STARTUP_CONFIRM_TIMEOUT,
        spawn_restarted_child,
        spawn_restarted_exe,
    )
}

pub(crate) fn run_apply_update_with(
    app_dir: &Path,
    lock_timeout: Duration,
    confirm_timeout: Duration,
    mut spawn_new: impl FnMut(&Path) -> Result<Child>,
    mut spawn_old: impl FnMut(&Path) -> Result<()>,
) -> Result<()> {
    let pending = match read_pending(app_dir)? {
        Some(p) => p,
        None => return Ok(()),
    };

    let exe_path = pending.exe_dir.join(&pending.exe_name);
    let deadline = Instant::now() + lock_timeout;
    let lock = loop {
        if let Some(lock) = try_acquire_update_exclusive_lock(app_dir) {
            break lock;
        }
        if Instant::now() >= deadline {
            // Another RPGT process still holds the lock: keep pending.json and
            // respawn the old exe so the user is not left with no app open.
            let _ = spawn_old(&exe_path);
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let manifest = match swap_files_for_version(
        &pending.exe_dir,
        &pending.staged_dir,
        &pending.old_version,
        &pending.target_version,
    ) {
        Ok(manifest) => manifest,
        Err(err) => {
            remove_pending(app_dir);
            let _ = write_failed(
                app_dir,
                &FailedUpdate {
                    version: FAILED_VERSION,
                    target_version: pending.target_version,
                    html_url: pending.html_url,
                },
            );
            drop(lock);
            let _ = spawn_old(&exe_path);
            return Err(err);
        }
    };

    remove_pending(app_dir);
    remove_started(app_dir);
    drop(lock);

    let child = match spawn_new(&exe_path) {
        Ok(child) => child,
        Err(err) => {
            rollback_from_manifest(&pending.exe_dir, &manifest);
            let _ = write_failed(
                app_dir,
                &FailedUpdate {
                    version: FAILED_VERSION,
                    target_version: pending.target_version,
                    html_url: pending.html_url,
                },
            );
            let _ = spawn_old(&exe_path);
            return Err(err);
        }
    };

    let _ = wait_for_started_or_rollback(
        app_dir,
        &pending,
        &manifest,
        child,
        confirm_timeout,
        &mut spawn_old,
    );
    Ok(())
}
