//! Safe archive unpacking (`.tar.gz` and `.zip`) into `<app dir>/updates/<v>/staged/`.
//!
//! Rejects absolute paths, `..` traversal, symlinks, hard links, and special
//! file types. Strips a single common top-level directory wrapper if present.

use anyhow::{bail, ensure, Context, Result};
use flate2::read::GzDecoder;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

const TAR_HEADER: usize = 512;
const MAX_ENTRIES: usize = 4096;

/// Unpack a `.tar.gz` or `.zip` release archive into `staged_dir`.
/// Clears any existing contents in `staged_dir` first.
pub fn unpack_archive(archive_path: &Path, staged_dir: &Path) -> Result<Vec<PathBuf>> {
    if staged_dir.exists() {
        fs::remove_dir_all(staged_dir)
            .with_context(|| format!("clearing {}", staged_dir.display()))?;
    }
    fs::create_dir_all(staged_dir).with_context(|| format!("creating {}", staged_dir.display()))?;

    let name = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let result = if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        unpack_tar_gz(archive_path, staged_dir)
    } else if name.ends_with(".zip") {
        unpack_zip(archive_path, staged_dir)
    } else {
        bail!("unsupported release archive format: {name}");
    };

    match result {
        Ok(files) => {
            ensure!(!files.is_empty(), "release archive contained no files");
            flatten_single_wrapper(staged_dir, files)
        }
        Err(err) => {
            let _ = fs::remove_dir_all(staged_dir);
            Err(err)
        }
    }
}

/// Validate a relative archive entry path: reject empty, absolute, drive-prefixed,
/// backslash-prefixed, `..` traversal, or null bytes.
fn validate_entry_path(raw: &str) -> Result<PathBuf> {
    ensure!(!raw.is_empty(), "empty archive entry path");
    ensure!(!raw.contains('\0'), "archive entry path contains NUL byte");
    ensure!(
        !raw.starts_with('/') && !raw.starts_with('\\'),
        "archive entry has absolute path: {raw:?}"
    );
    // Reject Windows drive letters like `C:` or `C:\...` on any OS.
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        bail!("archive entry has drive prefix: {raw:?}");
    }

    let normalized = raw.replace('\\', "/");
    let mut clean = PathBuf::new();
    for component in Path::new(&normalized).components() {
        match component {
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                ensure!(
                    !s.is_empty() && s != "." && s != "..",
                    "unsafe archive path component: {raw:?}"
                );
                clean.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("unsafe archive path traversal: {raw:?}");
            }
        }
    }
    ensure!(
        !clean.as_os_str().is_empty(),
        "archive path resolved empty: {raw:?}"
    );
    Ok(clean)
}

/// If every unpacked file lives inside one shared top-level wrapper folder
/// (e.g. `rpgt-5.0.0-linux-x86_64/...`), move its contents up into `staged_dir`.
fn flatten_single_wrapper(staged_dir: &Path, files: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    let first_root = files[0].components().next();
    let single_wrapper = match first_root {
        Some(Component::Normal(root))
            if files.iter().all(|p| {
                let mut comps = p.components();
                comps.next() == Some(Component::Normal(root)) && comps.next().is_some()
            }) =>
        {
            Some(root.to_os_string())
        }
        _ => None,
    };

    let Some(wrapper) = single_wrapper else {
        return Ok(files);
    };

    let wrapper_dir = staged_dir.join(&wrapper);
    let mut flattened = Vec::with_capacity(files.len());
    for rel in &files {
        let stripped = rel
            .strip_prefix(&wrapper)
            .context("stripping archive wrapper")?
            .to_path_buf();
        let src = staged_dir.join(rel);
        let dst = staged_dir.join(&stripped);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(&src, &dst)?;
        flattened.push(stripped);
    }
    let _ = fs::remove_dir_all(&wrapper_dir);
    Ok(flattened)
}

fn unpack_tar_gz(archive_path: &Path, staged_dir: &Path) -> Result<Vec<PathBuf>> {
    let file =
        File::open(archive_path).with_context(|| format!("opening {}", archive_path.display()))?;
    let mut input = GzDecoder::new(file);
    extract_tar(&mut input, staged_dir)
}

pub(crate) fn extract_tar(input: &mut impl Read, staged_dir: &Path) -> Result<Vec<PathBuf>> {
    let mut header = [0u8; TAR_HEADER];
    let mut entries = 0usize;
    let mut files = Vec::new();
    let mut long_name: Option<String> = None;

    loop {
        match input.read_exact(&mut header) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err).context("reading tar header"),
        }
        if header == [0u8; TAR_HEADER] {
            // End-of-archive zero block; consume remaining zero padding so gzip CRC is verified.
            let mut pad = [0u8; 4096];
            loop {
                let n = input.read(&mut pad)?;
                if n == 0 {
                    break;
                }
            }
            break;
        }
        entries += 1;
        ensure!(entries <= MAX_ENTRIES, "too many entries in tar archive");
        verify_tar_checksum(&header)?;

        let size = tar_octal(&header[124..136])?;
        let kind = header[156];

        // GNU long-name extension ('L'): payload is the NUL-terminated path of the next entry.
        if kind == b'L' {
            ensure!(size <= 4096, "tar GNU long name too large");
            let mut name_bytes = vec![0u8; size as usize];
            input.read_exact(&mut name_bytes)?;
            skip_tar_padding(input, size)?;
            while name_bytes.last() == Some(&0) {
                name_bytes.pop();
            }
            long_name =
                Some(String::from_utf8(name_bytes).context("invalid UTF-8 in tar long name")?);
            continue;
        }

        // PAX extended header ('x' / 'g'): skip metadata blocks safely.
        if kind == b'x' || kind == b'g' {
            skip_tar_bytes(input, size)?;
            skip_tar_padding(input, size)?;
            continue;
        }

        let raw_name = if let Some(name) = long_name.take() {
            name
        } else {
            let name_part = tar_text(&header[..100])?;
            let prefix_part = tar_text(&header[345..500])?;
            if prefix_part.is_empty() {
                name_part.to_owned()
            } else {
                format!("{prefix_part}/{name_part}")
            }
        };

        // Explicitly reject symlinks ('2') and hard links ('1') before path checks too.
        ensure!(
            kind != b'2',
            "tar archive contains forbidden symlink: {raw_name:?}"
        );
        ensure!(
            kind != b'1',
            "tar archive contains forbidden hard link: {raw_name:?}"
        );

        let trimmed = raw_name.trim_end_matches('/');
        if kind == b'5' {
            ensure!(size == 0, "tar directory entry has non-zero size");
            if !trimmed.is_empty() && trimmed != "." {
                let rel = validate_entry_path(trimmed)?;
                fs::create_dir_all(staged_dir.join(&rel))?;
            }
            continue;
        }

        ensure!(
            kind == b'0' || kind == 0,
            "unsupported tar entry type {} for {raw_name:?}",
            kind as char
        );

        let rel = validate_entry_path(&raw_name)?;
        let dst = staged_dir.join(&rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let mode = tar_octal(&header[100..108])?;
        let mut output = File::options()
            .write(true)
            .create_new(true)
            .open(&dst)
            .with_context(|| format!("creating staged file {}", dst.display()))?;
        let copied = io::copy(&mut input.by_ref().take(size), &mut output)?;
        ensure!(copied == size, "truncated tar entry: {raw_name:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
            output.set_permissions(fs::Permissions::from_mode(perms))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        output.sync_all()?;
        skip_tar_padding(input, size)?;
        files.push(rel);
    }

    Ok(files)
}

fn skip_tar_bytes(input: &mut impl Read, size: u64) -> Result<()> {
    let copied = io::copy(&mut input.by_ref().take(size), &mut io::sink())?;
    ensure!(copied == size, "truncated tar metadata entry");
    Ok(())
}

fn skip_tar_padding(input: &mut impl Read, size: u64) -> Result<()> {
    let pad = (TAR_HEADER as u64 - (size % TAR_HEADER as u64)) % TAR_HEADER as u64;
    if pad > 0 {
        let mut buf = [0u8; TAR_HEADER];
        input.read_exact(&mut buf[..pad as usize])?;
    }
    Ok(())
}

fn tar_text(field: &[u8]) -> Result<&str> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    Ok(std::str::from_utf8(&field[..end])?)
}

fn tar_octal(field: &[u8]) -> Result<u64> {
    let s = tar_text(field)?.trim();
    if s.is_empty() {
        return Ok(0);
    }
    Ok(u64::from_str_radix(s, 8)?)
}

fn verify_tar_checksum(header: &[u8; TAR_HEADER]) -> Result<()> {
    let sum: u64 = header
        .iter()
        .enumerate()
        .map(|(i, &b)| u64::from(if (148..156).contains(&i) { b' ' } else { b }))
        .sum();
    ensure!(
        sum == tar_octal(&header[148..156])?,
        "invalid tar header checksum"
    );
    Ok(())
}

fn unpack_zip(archive_path: &Path, staged_dir: &Path) -> Result<Vec<PathBuf>> {
    let file =
        File::open(archive_path).with_context(|| format!("opening {}", archive_path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("reading zip archive")?;
    ensure!(
        archive.len() <= MAX_ENTRIES,
        "too many entries in zip archive"
    );

    let mut files = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let raw_name = entry.name().to_owned();

        // Reject symlinks in zip (Unix mode S_IFMT == S_IFLNK = 0o120000).
        if let Some(mode) = entry.unix_mode() {
            ensure!(
                (mode & 0o170000) != 0o120000,
                "zip archive contains forbidden symlink: {raw_name:?}"
            );
        }
        ensure!(
            !entry.is_symlink(),
            "zip archive contains forbidden symlink: {raw_name:?}"
        );

        let trimmed = raw_name.trim_end_matches(['/', '\\']);
        if entry.is_dir() {
            if !trimmed.is_empty() && trimmed != "." {
                let rel = validate_entry_path(trimmed)?;
                fs::create_dir_all(staged_dir.join(&rel))?;
            }
            continue;
        }

        let rel = validate_entry_path(&raw_name)?;
        let dst = staged_dir.join(&rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = File::options()
            .write(true)
            .create_new(true)
            .open(&dst)
            .with_context(|| format!("creating staged file {}", dst.display()))?;
        io::copy(&mut entry, &mut output)?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let perms = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
            output.set_permissions(fs::Permissions::from_mode(perms))?;
        }
        output.sync_all()?;
        files.push(rel);
    }
    Ok(files)
}
