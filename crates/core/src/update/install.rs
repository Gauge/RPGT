//! Pending marker, atomic swap with backup manifest, rollback on failure,
//! startup confirmation marker, and post-start cleanup.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

pub const PENDING_VERSION: u32 = 1;
pub const FAILED_VERSION: u32 = 1;
pub const STARTED_VERSION: u32 = 1;
pub const MANIFEST_VERSION: u32 = 1;
pub const BACKUP_DIR_NAME: &str = ".rpgt-update-backup";
pub const MANIFEST_FILE_NAME: &str = "manifest.json";

/// `<app dir>/updates/pending.json` (version 1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingUpdate {
    pub version: u32,
    pub target_version: String,
    pub old_version: String,
    pub staged_dir: PathBuf,
    pub exe_dir: PathBuf,
    pub exe_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_url: Option<String>,
}

/// `<app dir>/updates/failed.json` (version 1) — written if a background apply
/// step rolled back so the restarted old version opens in State 5.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedUpdate {
    pub version: u32,
    pub target_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub html_url: Option<String>,
}

/// `<app dir>/updates/started.json` (version 1) — written by the new version
/// after rendering its first GUI frame to confirm a successful start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartedMarker {
    pub version: u32,
    pub app_version: String,
}

/// `<exe dir>/.rpgt-update-backup/manifest.json` (version 1) — records every
/// file placed and every backup or `.old` sibling created by a swap so both
/// rollback and post-start cleanup touch only files the swap itself created.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwapManifest {
    pub version: u32,
    pub old_version: String,
    pub target_version: String,
    pub backup_dir: PathBuf,
    pub replaced: Vec<ManifestEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// Relative path inside `exe_dir`.
    pub rel: PathBuf,
    /// Where the previous file was moved (inside `backup_dir` or as a `.old`
    /// sibling in `exe_dir`), or `None` if this file was newly added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<PathBuf>,
    /// True if `backup` is an in-place `.old` sibling created by the swap.
    #[serde(default)]
    pub is_old_sibling: bool,
}

pub fn pending_path(app_dir: &Path) -> PathBuf {
    app_dir.join("updates").join("pending.json")
}

pub fn failed_path(app_dir: &Path) -> PathBuf {
    app_dir.join("updates").join("failed.json")
}

pub fn started_path(app_dir: &Path) -> PathBuf {
    app_dir.join("updates").join("started.json")
}

pub fn backup_root(exe_dir: &Path) -> PathBuf {
    exe_dir.join(BACKUP_DIR_NAME)
}

pub fn manifest_path(exe_dir: &Path) -> PathBuf {
    backup_root(exe_dir).join(MANIFEST_FILE_NAME)
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec_pretty(value)?;
    crate::config::atomic_write(path, &data)
}

pub fn read_pending(app_dir: &Path) -> Result<Option<PendingUpdate>> {
    let path = pending_path(app_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    let pending: PendingUpdate =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    ensure!(
        pending.version == PENDING_VERSION,
        "unsupported pending update version {}",
        pending.version
    );
    Ok(Some(pending))
}

pub fn write_pending(app_dir: &Path, pending: &PendingUpdate) -> Result<()> {
    write_json(&pending_path(app_dir), pending)
}

pub fn remove_pending(app_dir: &Path) {
    let _ = fs::remove_file(pending_path(app_dir));
}

pub fn write_failed(app_dir: &Path, failed: &FailedUpdate) -> Result<()> {
    write_json(&failed_path(app_dir), failed)
}

pub fn take_failed(app_dir: &Path) -> Option<FailedUpdate> {
    let path = failed_path(app_dir);
    let raw = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    let parsed: FailedUpdate = serde_json::from_str(&raw).ok()?;
    (parsed.version == FAILED_VERSION).then_some(parsed)
}

pub fn write_started(app_dir: &Path, app_version: &str) -> Result<()> {
    write_json(
        &started_path(app_dir),
        &StartedMarker {
            version: STARTED_VERSION,
            app_version: app_version.to_owned(),
        },
    )
}

pub fn read_started(app_dir: &Path) -> Option<StartedMarker> {
    let raw = fs::read_to_string(started_path(app_dir)).ok()?;
    let parsed: StartedMarker = serde_json::from_str(&raw).ok()?;
    (parsed.version == STARTED_VERSION).then_some(parsed)
}

pub fn remove_started(app_dir: &Path) {
    let _ = fs::remove_file(started_path(app_dir));
}

pub fn read_manifest(exe_dir: &Path) -> Result<Option<SwapManifest>> {
    let path = manifest_path(exe_dir);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    let manifest: SwapManifest =
        serde_json::from_str(&raw).with_context(|| format!("parsing {}", path.display()))?;
    ensure!(
        manifest.version == MANIFEST_VERSION,
        "unsupported swap manifest version {}",
        manifest.version
    );
    Ok(Some(manifest))
}

/// Collect all relative file paths under `root`, sorted deterministically.
fn collect_files(root: &Path, prefix: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(root)?.collect::<std::result::Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let meta = entry.metadata()?;
        let rel = prefix.join(entry.file_name());
        if meta.is_dir() {
            collect_files(&entry.path(), &rel, out)?;
        } else if meta.is_file() {
            out.push(rel);
        }
    }
    Ok(())
}

/// Place `staged_file` onto `dst_file` on `exe_dir`'s filesystem.
/// Uses `fs::rename` if on the same filesystem, otherwise copies to a sibling
/// temp file on `exe_dir`'s filesystem and renames atomically.
fn place_staged_file(staged_file: &Path, dst_file: &Path) -> Result<()> {
    if let Some(parent) = dst_file.parent() {
        fs::create_dir_all(parent)?;
    }
    // Try direct rename first (fast path when app_dir and exe_dir share a filesystem).
    if fs::rename(staged_file, dst_file).is_ok() {
        return Ok(());
    }
    // Cross-filesystem fallback: copy to sibling temp file, preserve permissions, rename.
    let file_name = dst_file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp = dst_file.with_file_name(format!(".rpgt-update-new-{file_name}"));
    let _ = fs::remove_file(&tmp);
    fs::copy(staged_file, &tmp)
        .with_context(|| format!("copying {} to {}", staged_file.display(), tmp.display()))?;
    if let Ok(meta) = fs::metadata(staged_file) {
        let _ = fs::set_permissions(&tmp, meta.permissions());
    }
    if let Ok(f) = File::open(&tmp) {
        let _ = f.sync_all();
    }
    fs::rename(&tmp, dst_file).with_context(|| {
        let _ = fs::remove_file(&tmp);
        format!("moving {} into {}", tmp.display(), dst_file.display())
    })
}

#[cfg(target_os = "windows")]
fn is_windows_lockable_exe(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("rpgt.exe")
                || name.eq_ignore_ascii_case("rpgt.com")
                || name.eq_ignore_ascii_case("rpgt-ct2.exe")
        })
}

/// Move an existing file out of the way before placing the new file.
/// Returns `(backup_path, is_old_sibling)`.
fn displace_existing(dst_file: &Path, backup_file: &Path) -> Result<(PathBuf, bool)> {
    #[cfg(target_os = "windows")]
    if is_windows_lockable_exe(dst_file) {
        let old_path = old_sibling_path(dst_file);
        let _ = fs::remove_file(&old_path);
        fs::rename(dst_file, &old_path).with_context(|| {
            format!("renaming {} to {}", dst_file.display(), old_path.display())
        })?;
        return Ok((old_path, true));
    }

    if let Some(parent) = backup_file.parent() {
        fs::create_dir_all(parent)?;
    }
    if backup_file.exists() {
        let _ = fs::remove_file(backup_file);
    }
    match fs::rename(dst_file, backup_file) {
        Ok(()) => Ok((backup_file.to_path_buf(), false)),
        Err(rename_err) => {
            #[cfg(target_os = "windows")]
            {
                let old_path = old_sibling_path(dst_file);
                let _ = fs::remove_file(&old_path);
                if fs::rename(dst_file, &old_path).is_ok() {
                    return Ok((old_path, true));
                }
            }
            Err(rename_err).with_context(|| {
                format!(
                    "backing up {} to {}",
                    dst_file.display(),
                    backup_file.display()
                )
            })
        }
    }
}

/// Windows `.old` sibling path, e.g. `rpgt.exe` -> `rpgt.exe.old`.
pub fn old_sibling_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".old");
    PathBuf::from(os)
}

/// Replace only the files present in `staged_dir` inside `exe_dir`, backing up
/// replaced files to `<exe_dir>/.rpgt-update-backup/<old_version>/` and writing
/// `<exe_dir>/.rpgt-update-backup/manifest.json` (v1).
///
/// If any step fails, restores every already-replaced file from backup and
/// removes any newly created files so `exe_dir` returns to its previous state.
pub fn swap_files_with_backup(
    exe_dir: &Path,
    staged_dir: &Path,
    old_version: &str,
) -> Result<SwapManifest> {
    swap_files_with_hook(exe_dir, staged_dir, old_version, "", |_| Ok(()))
}

/// Same as `swap_files_with_backup`, recording `target_version` in the manifest.
pub fn swap_files_for_version(
    exe_dir: &Path,
    staged_dir: &Path,
    old_version: &str,
    target_version: &str,
) -> Result<SwapManifest> {
    swap_files_with_hook(exe_dir, staged_dir, old_version, target_version, |_| Ok(()))
}

/// Same as `swap_files_with_backup`, with a per-file hook used by tests to
/// inject a mid-swap failure and verify complete rollback.
pub(crate) fn swap_files_with_hook(
    exe_dir: &Path,
    staged_dir: &Path,
    old_version: &str,
    target_version: &str,
    mut before_place: impl FnMut(&Path) -> Result<()>,
) -> Result<SwapManifest> {
    ensure!(
        staged_dir.is_dir(),
        "staged update directory does not exist: {}",
        staged_dir.display()
    );
    let mut staged_files = Vec::new();
    collect_files(staged_dir, Path::new(""), &mut staged_files)?;
    ensure!(
        !staged_files.is_empty(),
        "staged update directory is empty: {}",
        staged_dir.display()
    );

    let safe_old_ver = old_version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    let backup_dir = backup_root(exe_dir).join(if safe_old_ver.is_empty() {
        "previous"
    } else {
        safe_old_ver.as_str()
    });
    fs::create_dir_all(&backup_dir)
        .with_context(|| format!("creating backup directory {}", backup_dir.display()))?;

    let mut replaced: Vec<ManifestEntry> = Vec::with_capacity(staged_files.len());
    let mut failure: Option<anyhow::Error> = None;

    for rel in &staged_files {
        let src = staged_dir.join(rel);
        let dst = exe_dir.join(rel);
        let bkp = backup_dir.join(rel);

        let step = (|| -> Result<()> {
            before_place(rel)?;
            let (backup, is_old_sibling) = if dst.exists() {
                let (loc, is_old) = displace_existing(&dst, &bkp)?;
                (Some(loc), is_old)
            } else {
                (None, false)
            };
            if let Err(err) = place_staged_file(&src, &dst) {
                if let Some(loc) = backup {
                    restore_one(&dst, &loc);
                }
                return Err(err);
            }
            replaced.push(ManifestEntry {
                rel: rel.clone(),
                backup,
                is_old_sibling,
            });
            Ok(())
        })();

        if let Err(err) = step {
            failure = Some(err);
            break;
        }
    }

    if let Some(err) = failure {
        rollback_entries(exe_dir, &replaced, &backup_dir);
        bail!("update swap failed and was rolled back: {err:#}");
    }

    let manifest = SwapManifest {
        version: MANIFEST_VERSION,
        old_version: old_version.to_owned(),
        target_version: target_version.to_owned(),
        backup_dir: backup_dir.clone(),
        replaced,
    };
    if let Err(err) = write_json(&manifest_path(exe_dir), &manifest) {
        rollback_entries(exe_dir, &manifest.replaced, &backup_dir);
        bail!("writing update manifest failed and was rolled back: {err:#}");
    }

    Ok(manifest)
}

/// Restore `exe_dir` to its exact pre-swap state using `manifest` (for example
/// when the newly installed executable crashes before rendering its first frame).
pub fn rollback_from_manifest(exe_dir: &Path, manifest: &SwapManifest) {
    rollback_entries(exe_dir, &manifest.replaced, &manifest.backup_dir);
}

fn rollback_entries(exe_dir: &Path, entries: &[ManifestEntry], backup_dir: &Path) {
    for item in entries.iter().rev() {
        let dst = exe_dir.join(&item.rel);
        let _ = fs::remove_file(&dst);
        if let Some(loc) = &item.backup {
            restore_one(&dst, loc);
        } else {
            // Remove any empty parent directories created only for a newly added file.
            let mut cur = dst.parent();
            while let Some(dir) = cur {
                if dir == exe_dir {
                    break;
                }
                if fs::remove_dir(dir).is_err() {
                    break;
                }
                cur = dir.parent();
            }
        }
    }
    let _ = fs::remove_file(manifest_path(exe_dir));
    let _ = fs::remove_dir_all(backup_dir);
    let _ = fs::remove_dir_all(backup_root(exe_dir));
}

fn restore_one(dst: &Path, src: &Path) {
    if let Some(parent) = dst.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if fs::rename(src, dst).is_err() {
        let _ = fs::copy(src, dst);
        let _ = fs::remove_file(src);
    }
}

/// Remove `<exe_dir>/.rpgt-update-backup/` and ONLY the `.old` siblings listed
/// in its `manifest.json`. Never touches unrelated `*.old` files in `exe_dir`.
pub fn cleanup_after_start(exe_dir: &Path) {
    if let Ok(Some(manifest)) = read_manifest(exe_dir) {
        for entry in &manifest.replaced {
            if entry.is_old_sibling {
                if let Some(old_path) = &entry.backup {
                    let _ = fs::remove_file(old_path);
                }
            }
        }
    }
    let backup = backup_root(exe_dir);
    if backup.exists() {
        let _ = fs::remove_dir_all(&backup);
    }
}

/// Delete every `<app_dir>/updates/<v>/` directory except the one referenced
/// by `pending.json` (if any). Top-level marker files are kept.
pub fn prune_old_downloads(app_dir: &Path) {
    let updates_dir = app_dir.join("updates");
    let Ok(entries) = fs::read_dir(&updates_dir) else {
        return;
    };
    let keep_dir = read_pending(app_dir)
        .ok()
        .flatten()
        .and_then(|p| p.staged_dir.parent().map(Path::to_path_buf));

    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if keep_dir.as_ref().is_some_and(|keep| keep == &path) {
            continue;
        }
        let _ = fs::remove_dir_all(&path);
    }
}

/// Called by the GUI after rendering its first frame: writes `started.json`,
/// cleans up `.rpgt-update-backup/` and manifest-listed `.old` siblings, and
/// prunes old `<app_dir>/updates/<v>/` downloads.
pub fn record_successful_start(app_dir: &Path, exe_dir: &Path, app_version: &str) {
    let _ = write_started(app_dir, app_version);
    cleanup_after_start(exe_dir);
    prune_old_downloads(app_dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pending(app_dir: &Path, target_version: &str) -> PendingUpdate {
        PendingUpdate {
            version: PENDING_VERSION,
            target_version: target_version.to_owned(),
            old_version: "5.0.0".to_owned(),
            staged_dir: app_dir.join("updates").join(target_version).join("staged"),
            exe_dir: app_dir.join("exe"),
            exe_name: "rpgt".to_owned(),
            html_url: None,
        }
    }

    #[test]
    fn updater_markers_survive_stale_temp_and_rewrite() {
        let dir = crate::platform::tests::TestDir::new();
        let app_dir = &dir.0;

        write_pending(app_dir, &sample_pending(app_dir, "5.0.1")).unwrap();
        write_failed(
            app_dir,
            &FailedUpdate {
                version: FAILED_VERSION,
                target_version: "5.0.1".to_owned(),
                html_url: None,
            },
        )
        .unwrap();
        write_started(app_dir, "5.0.1").unwrap();

        // A stale fixed `.json.tmp` path must not block rewrites now that
        // `config::atomic_write` allocates unique temp files.
        for marker in [
            pending_path(app_dir),
            failed_path(app_dir),
            started_path(app_dir),
        ] {
            fs::create_dir_all(marker.with_extension("json.tmp")).unwrap();
        }

        write_pending(app_dir, &sample_pending(app_dir, "5.0.2")).unwrap();
        write_failed(
            app_dir,
            &FailedUpdate {
                version: FAILED_VERSION,
                target_version: "5.0.2".to_owned(),
                html_url: None,
            },
        )
        .unwrap();
        write_started(app_dir, "5.0.2").unwrap();

        assert_eq!(
            read_pending(app_dir).unwrap().unwrap().target_version,
            "5.0.2"
        );
        assert_eq!(read_started(app_dir).unwrap().app_version, "5.0.2");
        assert_eq!(take_failed(app_dir).unwrap().target_version, "5.0.2");
    }

    #[cfg(unix)]
    #[test]
    fn updater_markers_never_disappear_during_rewrite() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let dir = crate::platform::tests::TestDir::new();
        let app_dir = dir.0.clone();
        write_pending(&app_dir, &sample_pending(&app_dir, "5.0.1")).unwrap();
        write_started(&app_dir, "5.0.1").unwrap();

        let done = Arc::new(AtomicBool::new(false));
        let reader_done = Arc::clone(&done);
        let reader_dir = app_dir.clone();
        let reader = std::thread::spawn(move || {
            let mut reads = 0usize;
            while !reader_done.load(Ordering::Relaxed) || reads == 0 {
                let pending = read_pending(&reader_dir)
                    .expect("pending.json must never be torn during rewrite")
                    .expect("pending.json must never disappear during rewrite");
                assert!(
                    matches!(pending.target_version.as_str(), "5.0.1" | "5.0.2"),
                    "unexpected pending version: {}",
                    pending.target_version
                );
                let started = read_started(&reader_dir)
                    .expect("started.json must never disappear during rewrite");
                assert!(
                    matches!(started.app_version.as_str(), "5.0.1" | "5.0.2"),
                    "unexpected started version: {}",
                    started.app_version
                );
                reads += 1;
            }
            reads
        });

        for i in 0..250 {
            let ver = if i % 2 == 0 { "5.0.2" } else { "5.0.1" };
            write_pending(&app_dir, &sample_pending(&app_dir, ver)).unwrap();
            write_started(&app_dir, ver).unwrap();
        }
        done.store(true, Ordering::Relaxed);
        let reads = reader.join().unwrap();
        assert!(reads > 0);
    }
}
