//! Pinned HTTPS download, resume, and SHA-256 verification for managed assets.
//!
//! Owns `DownloadStore`, `Download`, `DownloadProgress`, `VerifiedDownload`,
//! `ModelState`, `Storage`, and verification receipts under `<app dir>/models/`.
//! Docs: `docs/local-hosting.md`.

use super::platform;
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::Duration;

const RECEIPT_VERSION: u32 = 1;
const RECEIPT_SUFFIX: &str = ".verified.json";
const MAX_REDIRECTS: usize = 5;

enum RedirectHost {
    Exact(&'static str),
    /// Matches `<subdomain><suffix>` where `suffix` starts with `.`.
    Suffix(&'static str),
}

/// Origin -> known file-storage redirect targets for pinned downloads.
/// Starting hosts not listed here may only redirect to themselves.
const ALLOWED_REDIRECT_HOSTS: &[(&str, &[RedirectHost])] = &[
    (
        "huggingface.co",
        &[
            // Regional/cloud CDN subdomains (observed: `us.aws.cdn.hf.co`),
            // Xet CAS storage, and LFS storage hosts.
            RedirectHost::Suffix(".cdn.hf.co"),
            RedirectHost::Suffix(".xethub.hf.co"),
            RedirectHost::Exact("cdn-lfs.hf.co"),
            RedirectHost::Exact("cdn-lfs-us-1.hf.co"),
            RedirectHost::Exact("cdn-lfs-eu-1.hf.co"),
        ],
    ),
    (
        "github.com",
        &[
            RedirectHost::Exact("objects.githubusercontent.com"),
            RedirectHost::Exact("release-assets.githubusercontent.com"),
        ],
    ),
];

fn is_allowed_redirect_host(start_host: &str, target_host: &str) -> bool {
    target_host == start_host
        || ALLOWED_REDIRECT_HOSTS
            .iter()
            .find(|(origin, _)| *origin == start_host)
            .is_some_and(|(_, patterns)| {
                patterns.iter().any(|p| match p {
                    RedirectHost::Exact(exact) => target_host == *exact,
                    RedirectHost::Suffix(s) => {
                        target_host.len() > s.len() && target_host.ends_with(s)
                    }
                })
            })
}

fn resolve_redirect(current: &str, location: &str) -> Result<String> {
    if location
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case("http://"))
        || location
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("https://"))
    {
        return Ok(location.to_owned());
    }
    let base: ureq::http::Uri = current
        .parse()
        .with_context(|| format!("invalid base URL: {current}"))?;
    let scheme = base.scheme_str().unwrap_or("https");
    if location.starts_with("//") {
        return Ok(format!("{scheme}:{location}"));
    }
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

fn validate_redirect_target(start_url: &str, next_url: &str) -> Result<()> {
    let start_uri: ureq::http::Uri = start_url
        .parse()
        .with_context(|| format!("invalid download URL: {start_url}"))?;
    let next_uri: ureq::http::Uri = next_url
        .parse()
        .with_context(|| format!("invalid redirect URL: {next_url}"))?;
    let start_host = start_uri
        .host()
        .ok_or_else(|| anyhow::anyhow!("download URL missing host: {start_url}"))?
        .to_ascii_lowercase();
    let next_host = next_uri
        .host()
        .ok_or_else(|| anyhow::anyhow!("redirect URL missing host: {next_url}"))?
        .to_ascii_lowercase();
    let allow_http = cfg!(test)
        && start_uri.scheme_str() == Some("http")
        && crate::http::is_loopback_url(start_url);
    ensure!(
        next_uri.scheme_str() == Some("https")
            || (allow_http && next_uri.scheme_str() == Some("http")),
        "refusing non-HTTPS download redirect to {next_host}"
    );
    ensure!(
        is_allowed_redirect_host(&start_host, &next_host),
        "refusing download redirect from {start_host} to disallowed host {next_host}"
    );
    Ok(())
}

fn get_checked_download(
    agent: &ureq::Agent,
    entry: Download,
    range_header: Option<&str>,
) -> Result<ureq::http::Response<ureq::Body>> {
    let mut current = entry.url.to_owned();
    for hop in 0..=MAX_REDIRECTS {
        let mut request = agent.get(&current).header("Accept-Encoding", "identity");
        if let Some(range) = range_header {
            request = request.header("Range", range);
        }
        let response = request.call().context("requesting pinned download")?;
        if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            ensure!(
                hop < MAX_REDIRECTS,
                "too many redirects downloading {}",
                entry.file_name
            );
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow::anyhow!("download redirect missing Location header"))?;
            let next = resolve_redirect(&current, location)?;
            validate_redirect_target(entry.url, &next)?;
            current = next;
            continue;
        }
        return Ok(response);
    }
    bail!("too many redirects downloading {}", entry.file_name)
}

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct VerificationReceipt {
    version: u32,
    catalogue_id: String,
    sha256: String,
    revision: crate::platform::FileRevision,
}

#[cfg(test)]
thread_local! {
    static VERIFY_HASH_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static VERIFY_BYTES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy)]
struct SourceRange {
    offset: u64,
    source_bytes: u64,
}

/// Metadata supplied by the embedded release or model catalogue.
#[derive(Clone, Copy, Debug)]
pub struct Download {
    pub file_name: &'static str,
    pub url: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Storage {
    Models,
    ModelBundle(&'static str),
    Runtime,
    /// The tools that go into Unity game copies.
    Unity,
}

impl Storage {
    fn directory(self) -> &'static str {
        match self {
            Self::Models | Self::ModelBundle(_) => "models",
            Self::Runtime => "runtime",
            Self::Unity => "unity",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DownloadProgress {
    pub received: u64,
    pub total: u64,
}

/// A file that passed verification during this download or cache lookup.
#[derive(Debug)]
pub struct VerifiedDownload {
    path: PathBuf,
    pub(super) storage: Storage,
}

impl VerifiedDownload {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelState {
    Missing,
    Partial(u64),
    Downloaded,
    Invalid,
}

impl std::fmt::Display for ModelState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("not downloaded"),
            Self::Partial(bytes) => write!(f, "partial ({bytes} bytes)"),
            Self::Downloaded => f.write_str("downloaded"),
            Self::Invalid => f.write_str("invalid download"),
        }
    }
}

pub struct DownloadStore {
    app_dir: PathBuf,
}

/// A replaced model is no longer fetched; its replacement is named instead.
fn ensure_offered(entry: &super::CatalogueEntry) -> Result<()> {
    if let Some(id) = &entry.replaced_by {
        let replacement = super::catalogue_model(id)?;
        anyhow::bail!(
            "{} is no longer offered for download. It was replaced by {}: choose it on the \
             Translator page, or run `rpgt models download {id}`.",
            entry.display_name,
            replacement.display_name
        );
    }
    Ok(())
}

impl DownloadStore {
    pub fn new(app_dir: impl Into<PathBuf>) -> Self {
        Self {
            app_dir: app_dir.into(),
        }
    }

    pub(super) fn download(
        &self,
        storage: Storage,
        entry: Download,
        progress: impl FnMut(DownloadProgress) -> ControlFlow<()>,
    ) -> Result<VerifiedDownload> {
        self.download_with_space(storage, entry, progress, platform::free_space)
    }

    /// `starting` is called before anything is downloaded.
    pub(crate) fn unity_tool(
        &self,
        tool: &rpgt_unity::packages::Package,
        starting: impl FnOnce(),
        stopped: impl Fn() -> bool,
    ) -> Result<VerifiedDownload> {
        self.unity_asset(tool, None, starting, stopped)
    }

    pub(crate) fn unity_corlibs(
        &self,
        core: &rpgt_unity::corlibs::Package,
        starting: impl FnOnce(),
        stopped: impl Fn() -> bool,
    ) -> Result<VerifiedDownload> {
        self.unity_asset(
            &core.download,
            Some(SourceRange {
                offset: core.offset,
                source_bytes: core.installer_bytes,
            }),
            starting,
            stopped,
        )
    }

    fn unity_asset(
        &self,
        tool: &rpgt_unity::packages::Package,
        range: Option<SourceRange>,
        starting: impl FnOnce(),
        stopped: impl Fn() -> bool,
    ) -> Result<VerifiedDownload> {
        let dir = managed_directory(&self.app_dir, Storage::Unity)?;
        let _lock = lock(&dir.join(".downloads.lock"))?;
        if existing(&dir.join(tool.name))?.is_none() {
            starting();
        }
        let entry = Download {
            file_name: tool.name,
            url: tool.url,
            bytes: tool.bytes,
            sha256: tool.sha256,
        };
        Self::download_in(
            &dir,
            Storage::Unity,
            entry,
            None,
            range,
            |_| {
                if stopped() {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
            Some(platform::free_space),
        )
    }

    /// Apply the same fit check as the picker before opening an existing file
    /// or issuing any network request.
    pub fn download_model(
        &self,
        entry: &'static super::CatalogueEntry,
        hardware: &super::Hardware,
        cpu_only: bool,
        progress: impl FnMut(DownloadProgress) -> ControlFlow<()>,
    ) -> Result<VerifiedDownload> {
        ensure!(
            super::catalogue_models()?.any(|candidate| std::ptr::eq(candidate, entry)),
            "only release catalogue entries can be downloaded"
        );
        let fit = entry.match_hardware(hardware, cpu_only);
        ensure!(
            fit.fit != super::Fit::WontFit,
            "Can't run {} on this PC. {}",
            entry.display_name,
            fit.reason
        );
        self.download_catalogue_model(entry, progress)
    }

    fn download_catalogue_model(
        &self,
        entry: &'static super::CatalogueEntry,
        progress: impl FnMut(DownloadProgress) -> ControlFlow<()>,
    ) -> Result<VerifiedDownload> {
        let already_downloaded = self.model_state(entry)? == ModelState::Downloaded;
        if !already_downloaded {
            ensure_offered(entry)?;
            self.ensure_licence_accepted(entry)?;
        }
        let storage = entry
            .bundle_id()
            .map_or(Storage::Models, Storage::ModelBundle);
        let dir = managed_directory(&self.app_dir, storage)?;
        let _lock = lock(&dir.join(".downloads.lock"))?;
        self.download_catalogue_locked(entry, &dir, storage, already_downloaded, progress)
    }

    fn download_catalogue_locked(
        &self,
        entry: &'static super::CatalogueEntry,
        dir: &Path,
        storage: Storage,
        already_downloaded: bool,
        mut progress: impl FnMut(DownloadProgress) -> ControlFlow<()>,
    ) -> Result<VerifiedDownload> {
        // A concurrent removal can turn verification into a fresh download.
        if already_downloaded && self.model_state(entry)? != ModelState::Downloaded {
            ensure_offered(entry)?;
            self.ensure_licence_accepted(entry)?;
        }
        if storage == Storage::Models {
            Self::download_in(
                dir,
                storage,
                entry.download.download(),
                Some(entry.id.as_str()),
                None,
                progress,
                Some(platform::free_space),
            )
        } else {
            Self::download_bundle(entry, dir, storage, &mut progress, platform::free_space)
        }
    }

    fn download_bundle(
        entry: &'static super::CatalogueEntry,
        dir: &Path,
        storage: Storage,
        progress: &mut impl FnMut(DownloadProgress) -> ControlFlow<()>,
        free_space: impl FnOnce(&Path) -> Result<u64>,
    ) -> Result<VerifiedDownload> {
        // Completed files are verified in place and partial files resume in place.
        let remaining = entry
            .files()
            .try_fold(0, |remaining, file| -> Result<u64> {
                if existing(&dir.join(&file.file_name))?.is_some() {
                    return Ok(remaining);
                }
                let received = existing(&dir.join(format!("{}.part", file.file_name)))?
                    .map_or(Ok(0), |partial| {
                        partial.metadata().map(|metadata| metadata.len())
                    })?;
                Ok(remaining + file.bytes.saturating_sub(received))
            })?;
        if remaining > 0 {
            let available = free_space(dir)?;
            ensure!(
                available >= remaining,
                "not enough disk space for {}: {} bytes available, {} more needed",
                entry.display_name,
                available,
                remaining
            );
        }
        let total = entry.download_bytes();
        let mut complete = 0;
        let mut fetch = |file: &'static super::catalogue::PinnedModel| {
            let verified = Self::download_in(
                dir,
                storage,
                file.download(),
                Some(entry.id.as_str()),
                None,
                |progress_file| {
                    progress(DownloadProgress {
                        received: complete + progress_file.received,
                        total,
                    })
                },
                None::<fn(&Path) -> Result<u64>>,
            )?;
            complete += file.bytes;
            Ok::<_, anyhow::Error>(verified)
        };
        // Publish the weights last, after all supporting files are verified.
        for file in &entry.additional_files {
            fetch(file)?;
        }
        fetch(&entry.download)
    }

    /// Whether `entry` appears in the model list here: a replaced model only
    /// while its download is complete, so an existing download keeps working.
    pub fn offered(&self, entry: &super::CatalogueEntry) -> bool {
        entry.replaced_by.is_none()
            || self
                .model_state(entry)
                .is_ok_and(|state| state == ModelState::Downloaded)
    }

    fn ensure_licence_accepted(&self, entry: &super::CatalogueEntry) -> Result<()> {
        let licence = &entry.licence;
        if !licence.needs_acceptance() {
            return Ok(());
        }
        let accepted: Vec<super::LicenceAcceptance> =
            crate::config::read_object(&self.app_dir.join("config.json"))?
                .and_then(|config| config.get(crate::config::ACCEPTED_LICENCES_KEY).cloned())
                .and_then(|records| serde_json::from_value(records).ok())
                .unwrap_or_default();
        ensure!(
            licence.accepted_in(&accepted),
            "{} needs its licence ({}) accepted before it is downloaded. Download it on the \
             Translator page, or run `rpgt models download {}`.",
            entry.display_name,
            licence.id,
            entry.id
        );
        Ok(())
    }

    pub fn model_state(&self, entry: &super::CatalogueEntry) -> Result<ModelState> {
        // An added file is used in place: it is ready while it is unchanged.
        if let Some(user) = &entry.user {
            return Ok(match std::fs::metadata(&user.path) {
                Ok(_) if user.verify().is_ok() => ModelState::Downloaded,
                Ok(_) => ModelState::Invalid,
                Err(error) if error.kind() == io::ErrorKind::NotFound => ModelState::Missing,
                Err(error) => return Err(error.into()),
            });
        }
        let mut dir = self.app_dir.join(Storage::Models.directory());
        if let Some(bundle) = entry.bundle_id() {
            dir.push(bundle);
            match fs::symlink_metadata(&dir) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => return Ok(ModelState::Invalid),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Ok(ModelState::Missing)
                }
                Err(error) => return Err(error.into()),
            }
        }
        let len = |path: &Path| -> Result<Option<u64>> {
            std::fs::symlink_metadata(path).map_or_else(
                |error| {
                    if error.kind() == io::ErrorKind::NotFound {
                        Ok(None)
                    } else {
                        Err(error.into())
                    }
                },
                |metadata| {
                    ensure!(
                        metadata.is_file(),
                        "expected a regular file at {}",
                        path.display()
                    );
                    Ok(Some(metadata.len()))
                },
            )
        };
        let mut received = 0;
        let mut complete = true;
        let mut has_files = false;
        for file in entry.files() {
            let name = &file.file_name;
            if let Some(bytes) = len(&dir.join(name))? {
                if bytes != file.bytes {
                    return Ok(ModelState::Invalid);
                }
                received += bytes;
                has_files = true;
            } else {
                complete = false;
                if let Some(bytes) = len(&dir.join(format!("{name}.part")))? {
                    if bytes > file.bytes {
                        return Ok(ModelState::Invalid);
                    }
                    received += bytes;
                    has_files = true;
                }
            }
        }
        Ok(if complete {
            ModelState::Downloaded
        } else if has_files {
            ModelState::Partial(received)
        } else {
            ModelState::Missing
        })
    }

    fn download_with_space(
        &self,
        storage: Storage,
        entry: Download,
        progress: impl FnMut(DownloadProgress) -> ControlFlow<()>,
        free_space: impl FnOnce(&Path) -> Result<u64>,
    ) -> Result<VerifiedDownload> {
        let dir = managed_directory(&self.app_dir, storage)?;
        let _lock = lock(&dir.join(".downloads.lock"))?;
        Self::download_in(&dir, storage, entry, None, None, progress, Some(free_space))
    }

    fn download_in(
        dir: &Path,
        storage: Storage,
        entry: Download,
        catalogue_id: Option<&str>,
        range: Option<SourceRange>,
        mut progress: impl FnMut(DownloadProgress) -> ControlFlow<()>,
        free_space: Option<impl FnOnce(&Path) -> Result<u64>>,
    ) -> Result<VerifiedDownload> {
        check_entry(entry)?;
        let source = range.unwrap_or(SourceRange {
            offset: 0,
            source_bytes: entry.bytes,
        });
        let source_end = source
            .offset
            .checked_add(entry.bytes)
            .context("invalid download range")?;
        ensure!(source_end <= source.source_bytes, "invalid download range");
        let path = dir.join(entry.file_name);
        if let Some(file) = existing(&path)? {
            if let Some(catalogue_id) = catalogue_id {
                if receipt_matches(dir, catalogue_id, entry, &file) {
                    notify(&mut progress, entry.bytes, entry.bytes)?;
                    return Ok(VerifiedDownload { path, storage });
                }
            }
            let revision = verify_or_remove(&path, file, entry, &mut progress)?;
            if let Some(catalogue_id) = catalogue_id {
                write_receipt(dir, catalogue_id, entry, revision)?;
            }
            return Ok(VerifiedDownload { path, storage });
        }

        let partial = dir.join(format!("{}.part", entry.file_name));
        let mut received = match existing(&partial)? {
            Some(file) => file.metadata()?.len(),
            None => 0,
        };
        notify(&mut progress, received, entry.bytes)?;
        if received > entry.bytes {
            fs::remove_file(&partial)?;
            bail!(
                "{} is larger than the pinned download; discarded partial file",
                entry.file_name
            );
        }
        if received < entry.bytes {
            if let Some(free_space) = free_space {
                let available = free_space(dir)?;
                ensure!(
                    available >= entry.bytes - received,
                    "not enough disk space for {}: {} bytes available, {} more needed",
                    entry.file_name,
                    available,
                    entry.bytes - received,
                );
            }
            let agent = crate::http::external(crate::http::ExternalOpts {
                proxy: if crate::http::is_loopback_url(entry.url) {
                    crate::http::ProxyPolicy::None
                } else {
                    crate::http::ProxyPolicy::System
                },
                max_redirects: Some(0),
                https_only: entry.url.starts_with("https://"),
                http_status_as_error: false,
                timeout_connect: Some(Duration::from_secs(10)),
                timeout_recv_response: Some(Duration::from_secs(10)),
                timeout_per_read: Some(Duration::from_secs(5)),
                ..Default::default()
            });
            let response_start = source.offset + received;
            let range_header = if range.is_some() {
                Some(format!("bytes={response_start}-{}", source_end - 1))
            } else if received > 0 {
                Some(format!("bytes={received}-"))
            } else {
                None
            };
            let response = get_checked_download(&agent, entry, range_header.as_deref())?;
            notify(&mut progress, received, entry.bytes)?;
            ensure!(
                response
                    .headers()
                    .get("content-encoding")
                    .is_none_or(|v| v == "identity"),
                "download server sent an unexpected Content-Encoding"
            );
            let mut output = match response.status().as_u16() {
                206 if range.is_some() || received > 0 => {
                    let expected = format!(
                        "bytes {response_start}-{}/{}",
                        source_end - 1,
                        source.source_bytes
                    );
                    ensure!(
                        response
                            .headers()
                            .get("content-range")
                            .is_some_and(|v| v == expected.as_str()),
                        "download server returned a different range; kept partial file"
                    );
                    platform::open_managed(&partial, received > 0, received == 0)?
                }
                200 if range.is_none() => {
                    // This origin ignored Range. Overwriting the prefix is safer
                    // than appending a full response to the old partial file.
                    let file = platform::open_managed(&partial, false, true)?;
                    file.set_len(0)?;
                    received = 0;
                    notify(&mut progress, received, entry.bytes)?;
                    file
                }
                code => bail!("download of {} returned HTTP {code}", entry.file_name),
            };
            let mut response_body = response.into_body();
            let mut body = response_body
                .with_config()
                .limit(entry.bytes - received + 1)
                .reader();
            let mut buffer = [0; 64 * 1024];
            loop {
                let read = body.read(&mut buffer);
                notify(&mut progress, received, entry.bytes)?;
                let read = read.context("download interrupted; kept partial file")?;
                if read == 0 {
                    break;
                }
                ensure!(
                    read as u64 <= entry.bytes - received,
                    "download exceeds pinned size"
                );
                output.write_all(&buffer[..read])?;
                received += read as u64;
                notify(&mut progress, received, entry.bytes)?;
            }
            ensure!(
                received == entry.bytes,
                "download interrupted at {received} of {} bytes; kept partial file",
                entry.bytes
            );
            output.sync_all()?;
        }

        verify_or_remove(
            &partial,
            platform::open_managed(&partial, false, false)?,
            entry,
            &mut progress,
        )?;
        fs::rename(&partial, &path).with_context(|| format!("publishing {}", path.display()))?;
        if let Some(catalogue_id) = catalogue_id {
            // Capture identity after rename because rename updates ctime on Linux.
            let published = platform::open_managed(&path, false, false)
                .with_context(|| format!("opening published {}", path.display()))?;
            let revision = crate::platform::file_revision_of(&published)
                .with_context(|| format!("reading file identity for {}", path.display()))?;
            write_receipt(dir, catalogue_id, entry, revision)?;
        }
        Ok(VerifiedDownload { path, storage })
    }

    /// Remove all managed files associated with this catalogue entry.
    pub fn remove_catalogue_model(&self, entry: &'static super::CatalogueEntry) -> Result<()> {
        let Some(bundle) = entry.bundle_id() else {
            return self.remove_model(&entry.download.file_name);
        };
        let dir = managed_directory(&self.app_dir, Storage::ModelBundle(bundle))?;
        let _lock = lock(&dir.join(".downloads.lock"))?;
        for file in entry.files() {
            platform::remove_file_in(&dir, &file.file_name)?;
            platform::remove_file_in(&dir, &format!("{}.part", file.file_name))?;
            platform::remove_file_in(&dir, &receipt_file_name(&file.file_name))?;
        }
        Ok(())
    }

    /// Remove a model and its resumable partial and verification receipt, if present.
    pub fn remove_model(&self, file_name: &str) -> Result<()> {
        check_name(file_name)?;
        let dir = managed_directory(&self.app_dir, Storage::Models)?;
        let _lock = lock(&dir.join(".downloads.lock"))?;
        platform::remove_file_in(&dir, file_name)?;
        platform::remove_file_in(&dir, &format!("{file_name}.part"))?;
        platform::remove_file_in(&dir, &receipt_file_name(file_name))
    }
}

fn receipt_file_name(file_name: &str) -> String {
    format!("{file_name}{RECEIPT_SUFFIX}")
}

fn receipt_path(dir: &Path, file_name: &str) -> PathBuf {
    dir.join(receipt_file_name(file_name))
}

fn receipt_matches(dir: &Path, catalogue_id: &str, entry: Download, file: &File) -> bool {
    let Ok(revision) = crate::platform::file_revision_of(file) else {
        return false;
    };
    if !revision.is_reliable() || revision.len() != entry.bytes {
        return false;
    }
    let path = receipt_path(dir, entry.file_name);
    let Ok(mut receipt_file) = platform::open_managed(&path, false, false) else {
        return false;
    };
    let mut bytes = Vec::new();
    if receipt_file.read_to_end(&mut bytes).is_err() {
        return false;
    }
    let Ok(receipt) = serde_json::from_slice::<VerificationReceipt>(&bytes) else {
        return false;
    };
    receipt.version == RECEIPT_VERSION
        && receipt.catalogue_id == catalogue_id
        && receipt.sha256 == entry.sha256
        && receipt.revision == revision
}

fn write_receipt(
    dir: &Path,
    catalogue_id: &str,
    entry: Download,
    revision: crate::platform::FileRevision,
) -> Result<()> {
    if !revision.is_reliable() {
        return Ok(());
    }
    let receipt = VerificationReceipt {
        version: RECEIPT_VERSION,
        catalogue_id: catalogue_id.to_string(),
        sha256: entry.sha256.to_string(),
        revision,
    };
    let path = receipt_path(dir, entry.file_name);
    let bytes = serde_json::to_vec_pretty(&receipt)?;
    crate::config::atomic_write(&path, &bytes)
        .with_context(|| format!("writing verification receipt {}", path.display()))
}

fn verify_or_remove(
    path: &Path,
    mut file: File,
    entry: Download,
    progress: &mut impl FnMut(DownloadProgress) -> ControlFlow<()>,
) -> Result<crate::platform::FileRevision> {
    #[cfg(test)]
    VERIFY_HASH_CALLS.with(|calls| calls.set(calls.get() + 1));
    let size_matches = file.metadata()?.len() == entry.bytes;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    if size_matches {
        notify(progress, entry.bytes, entry.bytes)?;
        loop {
            let read = file.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            #[cfg(test)]
            VERIFY_BYTES_READ.with(|bytes| bytes.set(bytes.get() + read as u64));
            hash.update(&buffer[..read]);
            notify(progress, entry.bytes, entry.bytes)?;
        }
    }
    if !size_matches || format!("{:x}", hash.finalize()) != entry.sha256 {
        drop(file);
        fs::remove_file(path)
            .with_context(|| format!("verification failed; could not delete {}", path.display()))?;
        bail!(
            "size or SHA-256 mismatch for {}; deleted unverified file",
            entry.file_name
        );
    }
    crate::platform::file_revision_of(&file)
        .with_context(|| format!("reading file identity for {}", path.display()))
}

fn existing(path: &Path) -> Result<Option<File>> {
    match platform::open_managed(path, false, false) {
        Ok(file) => Ok(Some(file)),
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(e) => Err(e).with_context(|| format!("opening {}", path.display())),
    }
}

fn notify(
    progress: &mut impl FnMut(DownloadProgress) -> ControlFlow<()>,
    received: u64,
    total: u64,
) -> Result<()> {
    ensure!(
        progress(DownloadProgress { received, total }).is_continue(),
        "download cancelled"
    );
    Ok(())
}

fn check_entry(entry: Download) -> Result<()> {
    check_pin(entry.file_name, entry.url, entry.bytes, entry.sha256)
}

pub(super) fn check_pin(file_name: &str, url: &str, bytes: u64, sha256: &str) -> Result<()> {
    check_name(file_name)?;
    ensure!(
        bytes > 0 && bytes < u64::MAX,
        "invalid pinned download size"
    );
    ensure!(
        sha256.len() == 64
            && sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "invalid pinned SHA-256"
    );
    // Plain HTTP is available only to loopback test servers.
    ensure!(
        url.starts_with("https://")
            || (cfg!(test) && url.starts_with("http://") && crate::http::is_loopback_url(url)),
        "pinned downloads require HTTPS"
    );
    Ok(())
}

fn check_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && !name.starts_with('.')
            && !name.ends_with('.')
            && !name.ends_with(".part")
            && !name.ends_with(RECEIPT_SUFFIX)
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)),
        "invalid managed filename: {name:?}"
    );
    Ok(())
}

pub(super) fn managed_directory(app_dir: &Path, storage: Storage) -> Result<PathBuf> {
    fs::create_dir_all(app_dir)?;
    let root = app_dir.canonicalize()?;
    let dir = root.join(storage.directory());
    ensure_managed_directory(&dir)?;
    if let Storage::ModelBundle(bundle) = storage {
        check_name(bundle)?;
        let dir = dir.join(bundle);
        ensure_managed_directory(&dir)?;
        return Ok(dir);
    }
    Ok(dir)
}

fn ensure_managed_directory(dir: &Path) -> Result<()> {
    match fs::create_dir(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    ensure!(
        fs::symlink_metadata(dir)?.file_type().is_dir() && dir.canonicalize()? == dir,
        "managed directory is not a real directory: {}",
        dir.display()
    );
    Ok(())
}

pub(super) struct ManagedLock(File);

impl Drop for ManagedLock {
    fn drop(&mut self) {
        // Linux children can briefly inherit a close-on-exec descriptor
        // between fork and exec in another thread. Release the flock now.
        if let Err(error) = self.0.unlock() {
            eprintln!("Could not release managed resource lock: {error}");
        }
    }
}

pub(super) fn lock(path: &Path) -> Result<ManagedLock> {
    let file = platform::open_managed(path, false, true)?;
    file.try_lock().with_context(|| {
        format!(
            "managed resource already in use or cannot be locked: {}",
            path.display()
        )
    })?;
    Ok(ManagedLock(file))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::runtime::tests::TestHome;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    #[test]
    fn an_unaccepted_bundle_licence_leaves_no_download_lock() {
        let home = TestHome::new();
        let store = DownloadStore::new(home.path());
        let entry = crate::runtime::catalogue_model("quickmt-ja-en-v2").unwrap();
        let error = store
            .download_catalogue_model(entry, |_| panic!("download began"))
            .err()
            .unwrap();
        assert!(error.to_string().contains("needs its licence"), "{error}");
        assert!(!home
            .path()
            .join("models")
            .join(entry.bundle_id().unwrap())
            .join(".downloads.lock")
            .exists());
    }

    #[test]
    fn bundle_space_is_checked_up_front_with_partial_files_accounted_for() {
        let home = TestHome::new();
        let store = DownloadStore::new(home.path());
        let entry = crate::runtime::catalogue_model("quickmt-ja-en-v2").unwrap();
        let storage = Storage::ModelBundle(entry.bundle_id().unwrap());
        let dir = managed_directory(home.path(), storage).unwrap();
        let first = &entry.additional_files[0];
        let staged = dir.join(format!("{}.part", first.file_name));
        fs::File::create(&staged).unwrap();
        assert_eq!(store.model_state(entry).unwrap(), ModelState::Partial(0));
        fs::write(&staged, b"x").unwrap();

        // A full companion consumes no additional space, even though its hash
        // will still be verified when a download proceeds.
        let complete = &entry.additional_files[1];
        fs::File::create(dir.join(&complete.file_name))
            .unwrap()
            .set_len(complete.bytes)
            .unwrap();
        let remaining = entry.download_bytes() - complete.bytes - 1;
        let error = DownloadStore::download_bundle(
            entry,
            &dir,
            storage,
            &mut |_| panic!("a per-file download began"),
            |_| Ok(remaining - 1),
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains(&format!("{remaining} more needed")),
            "{error}"
        );
        assert!(!dir.join("model.bin.part").exists());
    }

    #[test]
    fn a_licence_with_conditions_blocks_any_fetch_until_accepted() {
        let home = TestHome::new();
        let store = DownloadStore::new(home.path());
        let entry = crate::runtime::catalogue_model("plamo-3-translate-0-8b").unwrap();
        let hardware = crate::runtime::Hardware::preview("desktop");
        // Refused before any network request: the URL is never contacted.
        let error = store
            .download_model(entry, &hardware, false, |_| ControlFlow::Continue(()))
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("needs its licence"), "{error}");
        assert!(
            error.contains("rpgt models download plamo-3-translate-0-8b"),
            "{error}"
        );
        assert!(!home.path().join("models").exists());
        // Accepted for other terms: still refused.
        let mut stale = entry.licence.acceptance("2026-12-01");
        stale.terms = Some("older terms".into());
        let write = |records: &[crate::runtime::LicenceAcceptance]| {
            fs::write(
                home.path().join("config.json"),
                serde_json::json!({ crate::config::ACCEPTED_LICENCES_KEY: records }).to_string(),
            )
            .unwrap();
        };
        write(std::slice::from_ref(&stale));
        assert!(store.ensure_licence_accepted(entry).is_err());
        write(&[entry.licence.acceptance("2026-12-01")]);
        store.ensure_licence_accepted(entry).unwrap();
        // A permissive licence needs nothing.
        write(&[]);
        store
            .ensure_licence_accepted(crate::runtime::catalogue_model("index-translate-2b").unwrap())
            .unwrap();
    }

    const MODEL: &[u8] = b"synthetic download fixture";
    const PREFIX: usize = 9;

    fn fixture() -> (TcpListener, Download) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let entry = Download {
            file_name: "fixture.gguf",
            url: format!("http://127.0.0.1:{port}/pinned/fixture.gguf").leak(),
            bytes: MODEL.len() as u64,
            sha256: format!("{:x}", Sha256::digest(MODEL)).leak(),
        };
        (listener, entry)
    }

    fn request(listener: &TcpListener) -> (TcpStream, String) {
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line.to_ascii_lowercase());
        }
        (stream, headers)
    }

    fn accepting(_: DownloadProgress) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }

    #[test]
    fn model_that_cannot_fit_is_refused_before_a_download_starts() {
        let home = TestHome::new();
        let hardware = super::super::Hardware {
            ram_bytes: Some(2 << 30),
            ..Default::default()
        };
        let entry = super::super::catalogue_model("hunyuan-hy-mt2-1-8b").unwrap();
        let error = DownloadStore::new(home.path())
            .download_model(entry, &hardware, false, |_| panic!("download started"))
            .unwrap_err();
        assert!(error.to_string().contains("Can't run"));
        assert!(!home.path().join("models").exists());
    }

    #[test]
    fn a_replaced_model_is_listed_and_kept_only_while_its_download_is_complete() {
        let home = TestHome::new();
        let store = DownloadStore::new(home.path());
        let hardware = super::super::Hardware {
            ram_bytes: Some(64 << 30),
            ..Default::default()
        };
        let entry = super::super::catalogue_model("hunyuan-hy-mt2-1-8b").unwrap();
        assert_eq!(entry.replaced_by.as_deref(), Some("hunyuan-hy-mt3-1-8b"));
        assert!(!store.offered(entry));
        let error = store
            .download_model(entry, &hardware, false, |_| panic!("download started"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("no longer offered"), "{error}");
        assert!(error.contains("Hy-MT3"), "{error}");
        assert!(store.offered(super::super::catalogue_model("hunyuan-hy-mt3-1-8b").unwrap()));
        let models = home.path().join("models");
        fs::create_dir_all(&models).unwrap();
        File::create(models.join(&entry.download.file_name))
            .unwrap()
            .set_len(entry.download.bytes)
            .unwrap();
        assert!(store.offered(entry));
    }

    #[test]
    fn a_removed_standalone_model_must_still_be_eligible_for_a_new_download() {
        let home = TestHome::new();
        let store = DownloadStore::new(home.path());
        let entry = crate::runtime::catalogue_model("hunyuan-hy-mt2-1-8b").unwrap();
        let dir = managed_directory(home.path(), Storage::Models).unwrap();
        let path = dir.join(&entry.download.file_name);
        File::create(&path)
            .unwrap()
            .set_len(entry.download.bytes)
            .unwrap();
        let already_downloaded = store.model_state(entry).unwrap() == ModelState::Downloaded;
        assert!(already_downloaded);
        store.remove_model(&entry.download.file_name).unwrap();

        let _lock = lock(&dir.join(".downloads.lock")).unwrap();
        let error = store
            .download_catalogue_locked(entry, &dir, Storage::Models, already_downloaded, |_| {
                panic!("a replacement download must be refused before it starts")
            })
            .unwrap_err();
        assert!(error.to_string().contains("no longer offered"), "{error}");
    }

    #[test]
    fn releases_a_lock_while_an_inherited_descriptor_is_still_open() {
        let home = TestHome::new();
        let path = home.path().join("resource.lock");
        let held = lock(&path).unwrap();
        let inherited = held.0.try_clone().unwrap();
        assert!(lock(&path).is_err());
        drop(held);
        let _locked_again = lock(&path).unwrap();
        drop(inherited);
    }

    #[test]
    fn resumes_a_truncated_transfer_at_the_existing_prefix() {
        let home = TestHome::new();
        let (listener, entry) = fixture();
        let server = thread::spawn(move || {
            let (mut first, headers) = request(&listener);
            assert!(!headers.contains("range:"));
            write!(
                first,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MODEL.len()
            )
            .unwrap();
            first.write_all(&MODEL[..PREFIX]).unwrap();
            drop(first);

            let (mut second, headers) = request(&listener);
            assert!(headers.contains("range: bytes=9-\r\n"));
            write!(second, "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {PREFIX}-{}/{}\r\nConnection: close\r\n\r\n",
                MODEL.len() - PREFIX, MODEL.len() - 1, MODEL.len()).unwrap();
            second.write_all(&MODEL[PREFIX..]).unwrap();
        });
        let store = DownloadStore::new(home.path());
        assert!(store
            .download(Storage::Models, entry, accepting)
            .unwrap_err()
            .to_string()
            .contains("interrupted"));
        let dir = home.path().join("models");
        assert!(!dir.join(entry.file_name).exists());
        assert_eq!(
            fs::read(dir.join("fixture.gguf.part")).unwrap(),
            &MODEL[..PREFIX]
        );

        let matched = store
            .download_with_space(Storage::Models, entry, accepting, |_| {
                Ok((MODEL.len() - PREFIX) as u64)
            })
            .unwrap();
        assert_eq!(fs::read(matched.path()).unwrap(), MODEL);
        assert!(!dir.join("fixture.gguf.part").exists());
        server.join().unwrap();
    }

    #[test]
    fn downloads_and_resumes_only_the_pinned_slice_of_an_installer() {
        let home = TestHome::new();
        let (listener, entry) = fixture();
        let offset = 40;
        let end = offset + MODEL.len() - 1;
        let source_bytes = 1000;
        let server = thread::spawn(move || {
            for (received, status) in [
                (0, "200 OK"),
                (0, "206 Partial Content"),
                (PREFIX, "206 Partial Content"),
            ] {
                let (mut stream, headers) = request(&listener);
                let start = offset + received;
                assert!(headers.contains(&format!("range: bytes={start}-{end}\r\n")));
                write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{source_bytes}\r\nConnection: close\r\n\r\n", MODEL.len() - received).unwrap();
                match (status, received) {
                    ("200 OK", _) => {}
                    (_, 0) => stream.write_all(&MODEL[..PREFIX]).unwrap(),
                    _ => stream.write_all(&MODEL[PREFIX..]).unwrap(),
                }
            }
        });
        let download = || {
            DownloadStore::download_in(
                home.path(),
                Storage::Unity,
                entry,
                None,
                Some(SourceRange {
                    offset: offset as u64,
                    source_bytes,
                }),
                accepting,
                None::<fn(&Path) -> Result<u64>>,
            )
        };
        let partial = home.path().join("fixture.gguf.part");
        assert!(download().unwrap_err().to_string().contains("HTTP 200"));
        assert!(!partial.exists());
        assert!(download().unwrap_err().to_string().contains("interrupted"));
        assert_eq!(fs::read(&partial).unwrap(), &MODEL[..PREFIX]);
        assert_eq!(fs::read(download().unwrap().path()).unwrap(), MODEL);
        assert!(!partial.exists());
        server.join().unwrap();
    }

    #[test]
    fn removes_a_mismatched_download_before_publication() {
        let home = TestHome::new();
        let (listener, entry) = fixture();
        let server = thread::spawn(move || {
            let (mut stream, _) = request(&listener);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MODEL.len()
            )
            .unwrap();
            stream.write_all(&vec![0; MODEL.len()]).unwrap();
        });
        let error = DownloadStore::new(home.path())
            .download(Storage::Runtime, entry, accepting)
            .unwrap_err();
        assert!(error.to_string().contains("SHA-256 mismatch"));
        assert!(!home.path().join("runtime/fixture.gguf").exists());
        assert!(!home.path().join("runtime/fixture.gguf.part").exists());
        server.join().unwrap();
    }

    #[test]
    fn verifies_cached_files_and_deletes_corrupt_ones() {
        let home = TestHome::new();
        let (listener, entry) = fixture();
        let dir = managed_directory(home.path(), Storage::Models).unwrap();
        let path = dir.join(entry.file_name);
        fs::write(&path, MODEL).unwrap();
        let store = DownloadStore::new(home.path());
        assert_eq!(
            store
                .download(Storage::Models, entry, accepting)
                .unwrap()
                .path(),
            path
        );
        fs::write(&path, b"bad data").unwrap();
        let error = store
            .download(Storage::Models, entry, accepting)
            .unwrap_err();
        assert!(error.to_string().contains("deleted unverified file"));
        assert!(!path.exists());
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn refuses_insufficient_space_before_opening_a_connection() {
        let home = TestHome::new();
        let (listener, entry) = fixture();
        listener.set_nonblocking(true).unwrap();
        let error = DownloadStore::new(home.path())
            .download_with_space(Storage::Models, entry, accepting, |_| Ok(1))
            .unwrap_err();
        assert!(error.to_string().contains("not enough disk space"));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(!home.path().join("models/fixture.gguf.part").exists());
    }

    #[test]
    fn cancels_after_progress_and_leaves_only_a_partial() {
        let home = TestHome::new();
        let (listener, entry) = fixture();
        let server = thread::spawn(move || {
            let (mut stream, _) = request(&listener);
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MODEL.len()
            )
            .unwrap();
            stream.write_all(&MODEL[..PREFIX]).unwrap();
            // Wait for cancellation to close the response while it is incomplete.
            let mut byte = [0u8; 1];
            assert_eq!(stream.read(&mut byte).unwrap(), 0);
        });
        let store = DownloadStore::new(home.path());
        let error = store
            .download(Storage::Models, entry, |state| {
                assert_eq!(state.total, MODEL.len() as u64);
                if state.received >= PREFIX as u64 {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .unwrap_err();
        assert!(error.to_string().contains("cancelled"));
        assert!(!home.path().join("models/fixture.gguf").exists());
        assert_eq!(
            fs::read(home.path().join("models/fixture.gguf.part")).unwrap(),
            &MODEL[..PREFIX]
        );
        server.join().unwrap();
    }

    #[test]
    fn removal_does_not_follow_links_or_traversal() {
        use std::os::unix::fs::symlink;

        let home = TestHome::new();
        let app = home.path().join("app");
        let dir = managed_directory(&app, Storage::Models).unwrap();
        let sentinel = home.path().join("keep.gguf");
        fs::write(&sentinel, MODEL).unwrap();
        symlink(&sentinel, dir.join("fixture.gguf")).unwrap();
        let store = DownloadStore::new(&app);
        assert!(store.remove_model("../../keep.gguf").is_err());
        store.remove_model("fixture.gguf").unwrap();
        assert!(dir.join("fixture.gguf").symlink_metadata().is_err());
        fs::rename(&dir, app.join("old-models")).unwrap();
        symlink(home.path(), &dir).unwrap();
        assert!(store.remove_model("keep.gguf").is_err());
        assert_eq!(fs::read(&sentinel).unwrap(), MODEL);
    }
}

#[cfg(test)]
mod receipt_tests {
    use super::*;
    use crate::runtime::tests::TestHome;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread;

    const MODEL: &[u8] = b"synthetic catalogue model fixture";
    const CATALOGUE_ID: &str = "plamo-3-translate-0-8b";

    fn reset_counters() {
        VERIFY_HASH_CALLS.with(|c| c.set(0));
        VERIFY_BYTES_READ.with(|b| b.set(0));
    }

    fn hash_calls() -> usize {
        VERIFY_HASH_CALLS.with(|c| c.get())
    }

    fn bytes_read() -> u64 {
        VERIFY_BYTES_READ.with(|b| b.get())
    }

    fn entry_for(url: String) -> Download {
        Download {
            file_name: "fixture-model.gguf",
            url: url.leak(),
            bytes: MODEL.len() as u64,
            sha256: format!("{:x}", Sha256::digest(MODEL)).leak(),
        }
    }

    fn accepting(_: DownloadProgress) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }

    fn verify_catalogue_file(dir: &Path, entry: Download) -> Result<VerifiedDownload> {
        DownloadStore::download_in(
            dir,
            Storage::Models,
            entry,
            Some(CATALOGUE_ID),
            None,
            accepting,
            None::<fn(&Path) -> Result<u64>>,
        )
    }

    #[test]
    fn second_start_on_unchanged_verified_file_skips_hashing() {
        let home = TestHome::new();
        let dir = managed_directory(home.path(), Storage::Models).unwrap();
        let entry = entry_for("https://example.invalid/fixture-model.gguf".into());
        let path = dir.join(entry.file_name);
        fs::write(&path, MODEL).unwrap();

        reset_counters();
        let first = verify_catalogue_file(&dir, entry).unwrap();
        assert_eq!(first.path(), path);
        assert_eq!(hash_calls(), 1);
        assert_eq!(bytes_read(), MODEL.len() as u64);
        assert!(receipt_path(&dir, entry.file_name).is_file());

        reset_counters();
        let mut saw_progress = false;
        let second = DownloadStore::download_in(
            &dir,
            Storage::Models,
            entry,
            Some(CATALOGUE_ID),
            None,
            |progress| {
                saw_progress = progress.received == entry.bytes && progress.total == entry.bytes;
                ControlFlow::Continue(())
            },
            None::<fn(&Path) -> Result<u64>>,
        )
        .unwrap();
        assert_eq!(second.path(), path);
        assert!(saw_progress);
        assert_eq!(hash_calls(), 0);
        assert_eq!(bytes_read(), 0);
    }

    #[test]
    fn fresh_download_writes_receipt_so_next_start_skips_hashing() {
        let home = TestHome::new();
        let dir = managed_directory(home.path(), Storage::Models).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let entry = entry_for(format!("http://127.0.0.1:{port}/fixture-model.gguf"));
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
            }
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MODEL.len()
            )
            .unwrap();
            stream.write_all(MODEL).unwrap();
        });

        reset_counters();
        let first = verify_catalogue_file(&dir, entry).unwrap();
        assert_eq!(fs::read(first.path()).unwrap(), MODEL);
        assert_eq!(hash_calls(), 1);
        assert_eq!(bytes_read(), MODEL.len() as u64);
        assert!(receipt_path(&dir, entry.file_name).is_file());
        server.join().unwrap();

        reset_counters();
        let second = verify_catalogue_file(&dir, entry).unwrap();
        assert_eq!(second.path(), first.path());
        assert_eq!(hash_calls(), 0);
        assert_eq!(bytes_read(), 0);
    }

    #[test]
    fn changing_bytes_length_or_mtime_forces_full_hash() {
        let home = TestHome::new();
        let dir = managed_directory(home.path(), Storage::Models).unwrap();
        let entry = entry_for("https://example.invalid/fixture-model.gguf".into());
        let path = dir.join(entry.file_name);

        // 1. Changing mtime (same valid bytes) forces a full hash and refreshes the receipt.
        fs::write(&path, MODEL).unwrap();
        verify_catalogue_file(&dir, entry).unwrap();
        let old_mtime = fs::metadata(&path).unwrap().modified().unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old_mtime + Duration::from_secs(5))
            .unwrap();
        reset_counters();
        verify_catalogue_file(&dir, entry).unwrap();
        assert_eq!(hash_calls(), 1);
        assert_eq!(bytes_read(), MODEL.len() as u64);
        // Refreshed receipt makes the next start skip hashing again.
        reset_counters();
        verify_catalogue_file(&dir, entry).unwrap();
        assert_eq!(hash_calls(), 0);
        assert_eq!(bytes_read(), 0);

        // 2. Changing length forces a full hash check, fails, and deletes the file.
        fs::write(&path, b"short").unwrap();
        reset_counters();
        let err = verify_catalogue_file(&dir, entry).unwrap_err();
        assert!(err.to_string().contains("deleted unverified file"), "{err}");
        assert_eq!(hash_calls(), 1);
        assert!(!path.exists());

        // 3. Changing bytes (same length) forces a full hash, fails, and deletes the file.
        fs::write(&path, MODEL).unwrap();
        verify_catalogue_file(&dir, entry).unwrap();
        let mut tampered = MODEL.to_vec();
        tampered[0] ^= 0xff;
        // Shift mtime forward to ensure modified timestamp changes even on coarse filesystems.
        fs::write(&path, &tampered).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old_mtime + Duration::from_secs(10))
            .unwrap();
        reset_counters();
        let err = verify_catalogue_file(&dir, entry).unwrap_err();
        assert!(err.to_string().contains("deleted unverified file"), "{err}");
        assert_eq!(hash_calls(), 1);
        assert_eq!(bytes_read(), MODEL.len() as u64);
        assert!(!path.exists());
    }

    #[test]
    fn tampered_file_with_same_size_and_mtime_but_different_identity_forces_hash_and_is_removed() {
        let home = TestHome::new();
        let dir = managed_directory(home.path(), Storage::Models).unwrap();
        let entry = entry_for("https://example.invalid/fixture-model.gguf".into());
        let path = dir.join(entry.file_name);
        fs::write(&path, MODEL).unwrap();
        verify_catalogue_file(&dir, entry).unwrap();

        let original_meta = fs::metadata(&path).unwrap();
        let original_mtime = original_meta.modified().unwrap();
        let original_rev = crate::platform::file_revision(&path).unwrap().unwrap();

        // Create the replacement while the original still exists so the OS
        // assigns a distinct inode (Linux) or file index (Windows).
        let replacement = dir.join("tampered-replacement.tmp");
        let mut tampered = MODEL.to_vec();
        tampered[0] ^= 0x55;
        assert_eq!(tampered.len(), MODEL.len());
        fs::write(&replacement, &tampered).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(original_mtime)
            .unwrap();
        fs::rename(&replacement, &path).unwrap();

        let new_meta = fs::metadata(&path).unwrap();
        assert_eq!(new_meta.len(), original_meta.len());
        assert_eq!(new_meta.modified().unwrap(), original_mtime);
        let new_rev = crate::platform::file_revision(&path).unwrap().unwrap();
        assert_ne!(new_rev, original_rev);

        reset_counters();
        let err = verify_catalogue_file(&dir, entry).unwrap_err();
        assert!(err.to_string().contains("deleted unverified file"), "{err}");
        assert_eq!(hash_calls(), 1);
        assert_eq!(bytes_read(), MODEL.len() as u64);
        assert!(!path.exists());
    }

    #[test]
    fn receipt_with_different_catalogue_pin_or_invalid_metadata_forces_full_hash() {
        let home = TestHome::new();
        let dir = managed_directory(home.path(), Storage::Models).unwrap();
        let entry = entry_for("https://example.invalid/fixture-model.gguf".into());
        let path = dir.join(entry.file_name);
        let receipt = receipt_path(&dir, entry.file_name);
        fs::write(&path, MODEL).unwrap();
        verify_catalogue_file(&dir, entry).unwrap();

        // 1. Different SHA-256 than the catalogue pin forces a full hash.
        let mut parsed: VerificationReceipt =
            serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
        parsed.sha256 = "0".repeat(64);
        fs::write(&receipt, serde_json::to_vec(&parsed).unwrap()).unwrap();
        reset_counters();
        verify_catalogue_file(&dir, entry).unwrap();
        assert_eq!(hash_calls(), 1);
        assert_eq!(bytes_read(), MODEL.len() as u64);
        assert!(path.exists());
        // Fresh receipt was written with the pinned SHA-256.
        let refreshed: VerificationReceipt =
            serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
        assert_eq!(refreshed.sha256, entry.sha256);

        // 2. Unknown receipt version forces a full hash and never deletes the valid file.
        parsed.sha256 = entry.sha256.to_string();
        parsed.version = RECEIPT_VERSION + 1;
        fs::write(&receipt, serde_json::to_vec(&parsed).unwrap()).unwrap();
        reset_counters();
        verify_catalogue_file(&dir, entry).unwrap();
        assert_eq!(hash_calls(), 1);
        assert_eq!(bytes_read(), MODEL.len() as u64);
        assert!(path.exists());

        // 3. Corrupt JSON receipt forces a full hash and never deletes the valid file.
        fs::write(&receipt, b"{not valid json").unwrap();
        reset_counters();
        verify_catalogue_file(&dir, entry).unwrap();
        assert_eq!(hash_calls(), 1);
        assert_eq!(bytes_read(), MODEL.len() as u64);
        assert!(path.exists());

        // 4. Receipt for a different catalogue id forces a full hash.
        parsed.version = RECEIPT_VERSION;
        parsed.catalogue_id = "other-model-id".into();
        fs::write(&receipt, serde_json::to_vec(&parsed).unwrap()).unwrap();
        reset_counters();
        verify_catalogue_file(&dir, entry).unwrap();
        assert_eq!(hash_calls(), 1);
        assert_eq!(bytes_read(), MODEL.len() as u64);
        assert!(path.exists());
    }

    #[test]
    fn removing_a_model_removes_its_receipt() {
        let home = TestHome::new();
        let store = DownloadStore::new(home.path());
        let dir = managed_directory(home.path(), Storage::Models).unwrap();
        let entry = entry_for("https://example.invalid/fixture-model.gguf".into());
        let path = dir.join(entry.file_name);
        let receipt = receipt_path(&dir, entry.file_name);
        fs::write(&path, MODEL).unwrap();
        verify_catalogue_file(&dir, entry).unwrap();
        assert!(receipt.exists());

        store.remove_model(entry.file_name).unwrap();
        assert!(!path.exists());
        assert!(!receipt.exists());

        // Bundle removal also removes receipts for every file in the bundle.
        let bundle_entry = crate::runtime::catalogue_model("quickmt-ja-en-v2").unwrap();
        let bundle_dir = managed_directory(
            home.path(),
            Storage::ModelBundle(bundle_entry.bundle_id().unwrap()),
        )
        .unwrap();
        for file in bundle_entry.files() {
            fs::write(bundle_dir.join(&file.file_name), b"x").unwrap();
            fs::write(receipt_path(&bundle_dir, &file.file_name), b"{}").unwrap();
        }
        store.remove_catalogue_model(bundle_entry).unwrap();
        for file in bundle_entry.files() {
            assert!(!bundle_dir.join(&file.file_name).exists());
            assert!(!receipt_path(&bundle_dir, &file.file_name).exists());
        }
    }
}

#[cfg(test)]
#[path = "download_tests.rs"]
mod redirect_tests;
