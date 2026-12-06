//! Download and SHA-256 verification for RPGT release archives.

use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const ALLOWED_REDIRECT_HOSTS: &[&str] = &[
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const MAX_REDIRECTS: usize = 5;
const INITIAL_DOWNLOAD_PREFIX: &str = "https://github.com/Gauge/RPGT/releases/download/";

/// Progress callback payload for archive downloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DownloadProgress {
    pub received: u64,
    pub total: Option<u64>,
}

/// Result of a download attempt.
#[derive(Debug)]
pub enum DownloadOutcome {
    /// Archive downloaded and verified against `SHA256SUMS`.
    Verified(PathBuf),
    /// Cancelled by the user; any partial file has been deleted.
    Cancelled,
}

/// Host policy for release downloads. Production builds only allow HTTPS on
/// GitHub's release hosts. Tests may supply a single `127.0.0.1:<port>` origin.
#[derive(Clone, Debug)]
pub(crate) struct HostPolicy {
    #[cfg(any(test, feature = "gui-test-support"))]
    test_origin: Option<String>,
}

impl HostPolicy {
    pub(crate) fn production() -> Self {
        Self {
            #[cfg(any(test, feature = "gui-test-support"))]
            test_origin: None,
        }
    }

    #[cfg(any(test, feature = "gui-test-support"))]
    pub(crate) fn for_test_origin(origin: impl Into<String>) -> Self {
        Self {
            test_origin: Some(origin.into().trim_end_matches('/').to_owned()),
        }
    }

    fn is_test_origin(&self) -> bool {
        #[cfg(any(test, feature = "gui-test-support"))]
        {
            self.test_origin.is_some()
        }
        #[cfg(not(any(test, feature = "gui-test-support")))]
        {
            false
        }
    }

    /// Validate an initial release download URL or a redirect target.
    pub(crate) fn validate_url(&self, raw_url: &str, is_redirect: bool) -> Result<()> {
        #[cfg(any(test, feature = "gui-test-support"))]
        if let Some(origin) = &self.test_origin {
            let prefix = format!("{origin}/");
            ensure!(
                raw_url == origin || raw_url.starts_with(&prefix),
                "refusing update URL outside allowed test origin: {raw_url}"
            );
            return Ok(());
        }

        let uri: ureq::http::Uri = raw_url
            .parse()
            .with_context(|| format!("invalid update URL: {raw_url}"))?;
        ensure!(
            uri.scheme_str() == Some("https"),
            "refusing non-HTTPS update URL: {raw_url}"
        );
        let host = uri
            .host()
            .ok_or_else(|| anyhow::anyhow!("update URL missing host: {raw_url}"))?
            .to_ascii_lowercase();

        if !is_redirect {
            ensure!(
                raw_url.starts_with(INITIAL_DOWNLOAD_PREFIX),
                "refusing initial download URL outside Gauge/RPGT releases: {raw_url}"
            );
            return Ok(());
        }

        if host == "github.com" {
            let path = uri.path();
            ensure!(
                path.starts_with("/Gauge/RPGT/releases/download/"),
                "refusing github.com redirect outside Gauge/RPGT releases: {raw_url}"
            );
            return Ok(());
        }

        ensure!(
            ALLOWED_REDIRECT_HOSTS.contains(&host.as_str()),
            "refusing redirect to disallowed host {host}: {raw_url}"
        );
        Ok(())
    }
}

fn build_agent(https_only: bool, timeout: Option<Duration>) -> ureq::Agent {
    let mut cfg = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .https_only(https_only)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(15)));
    if let Some(global) = timeout {
        cfg = cfg.timeout_global(Some(global));
    }
    if !https_only {
        cfg = cfg.proxy(None);
    }
    cfg.build().new_agent()
}

/// Resolve a redirect `Location` header against the current URL.
fn resolve_redirect(current: &str, location: &str) -> Result<String> {
    if location.starts_with("http://") || location.starts_with("https://") {
        return Ok(location.to_owned());
    }
    let base: ureq::http::Uri = current
        .parse()
        .with_context(|| format!("invalid base URL: {current}"))?;
    let scheme = base.scheme_str().unwrap_or("https");
    let authority = base
        .authority()
        .ok_or_else(|| anyhow::anyhow!("missing authority in {current}"))?;
    if location.starts_with('/') {
        Ok(format!("{scheme}://{authority}{location}"))
    } else {
        let dir = base.path().rsplit_once('/').map_or("", |(d, _)| d);
        Ok(format!("{scheme}://{authority}{dir}/{location}"))
    }
}

/// Perform a GET following redirects manually, validating every hop against `policy`.
fn get_checked(
    url: &str,
    user_agent: &str,
    policy: &HostPolicy,
    timeout: Option<Duration>,
) -> Result<ureq::http::Response<ureq::Body>> {
    policy.validate_url(url, false)?;
    let https_only = !policy.is_test_origin();
    let agent = build_agent(https_only, timeout);
    let mut current = url.to_owned();

    for hop in 0..=MAX_REDIRECTS {
        let response = agent
            .get(&current)
            .header("User-Agent", user_agent)
            .call()
            .with_context(|| format!("requesting {current}"))?;
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            ensure!(hop < MAX_REDIRECTS, "too many redirects downloading update");
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow::anyhow!("redirect missing Location header"))?;
            let next = resolve_redirect(&current, location)?;
            policy.validate_url(&next, true)?;
            current = next;
            continue;
        }
        ensure!(status == 200, "update download returned HTTP {status}");
        return Ok(response);
    }
    bail!("too many redirects downloading update")
}

/// Parse a `SHA256SUMS` file and find the hex digest for `file_name`.
pub(crate) fn parse_sha256sums(contents: &str, file_name: &str) -> Result<String> {
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Standard sha256sum format: "<64-hex>  <filename>" or "<64-hex> *<filename>"
        let mut parts = line.splitn(2, char::is_whitespace);
        let Some(hash) = parts.next() else {
            continue;
        };
        let Some(rest) = parts.next() else {
            continue;
        };
        let name = rest.trim_start().trim_start_matches('*');
        if name == file_name {
            ensure!(
                hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid SHA-256 digest in SHA256SUMS for {file_name}"
            );
            return Ok(hash.to_ascii_lowercase());
        }
    }
    bail!("SHA256SUMS does not contain an entry for {file_name}")
}

/// Download `SHA256SUMS` and the release archive into `dest_dir`, verify the
/// SHA-256 digest, and rename `.part` into place.
#[allow(clippy::too_many_arguments)]
pub(crate) fn download_and_verify(
    dest_dir: &Path,
    archive_name: &str,
    archive_url: &str,
    checksums_url: &str,
    expected_size: Option<u64>,
    user_agent: &str,
    policy: &HostPolicy,
    cancel: &AtomicBool,
    mut on_progress: impl FnMut(DownloadProgress),
) -> Result<DownloadOutcome> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(DownloadOutcome::Cancelled);
    }

    fs::create_dir_all(dest_dir)
        .with_context(|| format!("creating update directory {}", dest_dir.display()))?;

    // 1. Fetch SHA256SUMS first so we have the expected digest before downloading.
    let sums_resp = get_checked(
        checksums_url,
        user_agent,
        policy,
        Some(Duration::from_secs(15)),
    )?;
    let sums_text = sums_resp
        .into_body()
        .with_config()
        .limit(256 * 1024)
        .read_to_string()
        .context("reading SHA256SUMS")?;
    let expected_sha256 = parse_sha256sums(&sums_text, archive_name)?;

    if cancel.load(Ordering::Relaxed) {
        return Ok(DownloadOutcome::Cancelled);
    }

    // 2. Stream archive to `<dest_dir>/<archive_name>.part` while hashing.
    let part_path = dest_dir.join(format!("{archive_name}.part"));
    let final_path = dest_dir.join(archive_name);
    let _ = fs::remove_file(&part_path);

    let response = get_checked(archive_url, user_agent, policy, None)?;
    let content_length = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .or(expected_size);

    on_progress(DownloadProgress {
        received: 0,
        total: content_length,
    });

    let mut file = File::create(&part_path)
        .with_context(|| format!("creating partial file {}", part_path.display()))?;
    let mut reader = response.into_body().into_reader();
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut received: u64 = 0;

    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Ok(DownloadOutcome::Cancelled);
        }
        let n = match reader.read(&mut buf) {
            Ok(n) => n,
            Err(err) => {
                drop(file);
                let _ = fs::remove_file(&part_path);
                return Err(err).context("reading update archive");
            }
        };
        if n == 0 {
            break;
        }
        if let Err(err) = file.write_all(&buf[..n]) {
            drop(file);
            let _ = fs::remove_file(&part_path);
            return Err(err).context("writing update archive");
        }
        hasher.update(&buf[..n]);
        received += n as u64;
        on_progress(DownloadProgress {
            received,
            total: content_length,
        });
    }

    file.sync_all().context("syncing downloaded update")?;
    drop(file);

    if cancel.load(Ordering::Relaxed) {
        let _ = fs::remove_file(&part_path);
        return Ok(DownloadOutcome::Cancelled);
    }

    // 3. Verify SHA-256.
    let actual_sha256 = format!("{:x}", hasher.finalize());
    if actual_sha256 != expected_sha256 {
        let _ = fs::remove_file(&part_path);
        bail!(
            "SHA-256 mismatch for {archive_name}: expected {expected_sha256}, got {actual_sha256}"
        );
    }

    // 4. Atomically rename `.part` to final archive path.
    if final_path.exists() {
        let _ = fs::remove_file(&final_path);
    }
    fs::rename(&part_path, &final_path).with_context(|| {
        format!(
            "renaming {} to {}",
            part_path.display(),
            final_path.display()
        )
    })?;

    Ok(DownloadOutcome::Verified(final_path))
}
