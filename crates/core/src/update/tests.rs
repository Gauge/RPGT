//! Unit and mock-server tests for self-update check, download, verify, and swap.
//!
//! Exercises GitHub release polling, SHA-256 verification, staging, backup
//! manifests, and rollback behavior without contacting live endpoints.
//! Docs: `docs/releasing.md`.

use super::*;
use flate2::write::GzEncoder;
use flate2::Compression;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rpgt-update-test-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct FakeReply {
    status: &'static str,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl FakeReply {
    fn json(body: impl Into<String>) -> Self {
        Self {
            status: "200 OK",
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: body.into().into_bytes(),
        }
    }

    fn bytes(body: Vec<u8>) -> Self {
        Self {
            status: "200 OK",
            headers: vec![("Content-Type".into(), "application/octet-stream".into())],
            body,
        }
    }

    fn redirect(location: impl Into<String>) -> Self {
        Self {
            status: "302 Found",
            headers: vec![("Location".into(), location.into())],
            body: Vec::new(),
        }
    }
}

struct FakeServer {
    base_url: String,
    hits: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FakeServer {
    fn start(handler: impl Fn(&str) -> FakeReply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let hits_clone = Arc::clone(&hits);
        let stop_clone = Arc::clone(&stop);
        let handler = Arc::new(handler);

        let handle = thread::spawn(move || {
            while !stop_clone.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        hits_clone.fetch_add(1, Ordering::Relaxed);
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let reply = handler(path);
                        let mut head = format!(
                            "HTTP/1.1 {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                            reply.status,
                            reply.body.len()
                        );
                        for (k, v) in &reply.headers {
                            head.push_str(&format!("{k}: {v}\r\n"));
                        }
                        head.push_str("\r\n");
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(&reply.body);
                        let _ = stream.flush();
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            base_url: format!("http://127.0.0.1:{}", addr.port()),
            hits,
            stop,
            handle: Some(handle),
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::Relaxed)
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn make_release_dir(base: &Path) -> PathBuf {
    let dir = base.join("install");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("THIRD-PARTY-LICENSES"), "MIT").unwrap();
    let exe = dir.join(if cfg!(windows) { "rpgt.exe" } else { "rpgt" });
    fs::write(&exe, b"old-exe").unwrap();
    exe
}

fn tar_entry(name: &str, kind: u8, linkname: &str, data: &[u8], mode: u32) -> Vec<u8> {
    let mut header = [0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[100..107].copy_from_slice(format!("{mode:07o}").as_bytes());
    header[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
    header[148..156].fill(b' ');
    header[156] = kind;
    header[157..157 + linkname.len()].copy_from_slice(linkname.as_bytes());
    header[257..265].copy_from_slice(b"ustar  \0");
    let sum: u32 = header.iter().map(|&b| u32::from(b)).sum();
    header[148..154].copy_from_slice(format!("{sum:06o}").as_bytes());
    header[154] = 0;
    let mut out = header.to_vec();
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(512), 0);
    out
}

fn build_tar_gz(entries: Vec<Vec<u8>>) -> Vec<u8> {
    let mut tar = Vec::new();
    for e in entries {
        tar.extend_from_slice(&e);
    }
    tar.extend_from_slice(&[0u8; 1024]);
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(&tar).unwrap();
    gz.finish().unwrap()
}

fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buf);
        for &(name, data) in entries {
            let opts = zip::write::SimpleFileOptions::default();
            writer.start_file(name, opts).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }
    buf.into_inner()
}

fn build_zip_with_symlink(name: &str, target: &str) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default();
        writer.add_symlink(name, target, opts).unwrap();
        writer.finish().unwrap();
    }
    buf.into_inner()
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn release_json(tag: &str, base: &str, draft: bool, prerelease: bool) -> String {
    let v = tag.trim_start_matches('v');
    let archive = platform_archive_name(v).unwrap();
    let sums = checksums_asset_name(v);
    serde_json::json!({
        "tag_name": tag,
        "html_url": format!("https://github.com/Gauge/RPGT/releases/tag/{tag}"),
        "draft": draft,
        "prerelease": prerelease,
        "assets": [
            {
                "name": archive,
                "browser_download_url": format!("{base}/download/{archive}"),
                "size": 1024
            },
            {
                "name": sums,
                "browser_download_url": format!("{base}/download/{sums}"),
                "size": 128
            }
        ]
    })
    .to_string()
}

#[test]
fn semver_ordering_and_rc_handling() {
    let v5_rc1 = SemVer::parse("5.0.0-rc.1").unwrap();
    let v5_rc2 = SemVer::parse("5.0.0-rc.2").unwrap();
    let v5 = SemVer::parse("v5.0.0").unwrap();
    let v5_build = SemVer::parse("5.0.0+abc1234").unwrap();
    let v5_0_1 = SemVer::parse("5.0.1").unwrap();

    assert!(v5_rc1 < v5_rc2);
    assert!(v5_rc1 < v5);
    assert!(v5_rc2 < v5);
    assert_eq!(v5, v5_build);
    assert!(v5 < v5_0_1);
    assert!(SemVer::parse("4.9.9").unwrap() < v5_rc1);
    assert!(SemVer::parse("not-a-version").is_err());
    assert!(SemVer::parse("01.0.0").is_err());
}

#[test]
fn check_newer_same_older_prerelease_and_rc() {
    let tmp = TempDir::new("versions");
    let exe = make_release_dir(tmp.path());

    // Newer release (5.0.0 > 4.0.0)
    let server = FakeServer::start(|_| {
        FakeReply::json(release_json("v5.0.0", "http://127.0.0.1:1", false, false))
    });
    let ep = UpdateEndpoints::for_test(&server.base_url);
    let newer = check_latest_with_endpoints("4.0.0", &exe, &ep)
        .unwrap()
        .expect("5.0.0 should be newer than 4.0.0");
    assert_eq!(newer.version, "5.0.0");
    assert!(newer.can_self_update);

    // Running RC build (5.0.0-rc.1) sees 5.0.0 as newer
    let from_rc = check_latest_with_endpoints("5.0.0-rc.1", &exe, &ep)
        .unwrap()
        .expect("5.0.0 should be newer than 5.0.0-rc.1");
    assert_eq!(from_rc.version, "5.0.0");

    // Same version -> None
    assert!(check_latest_with_endpoints("5.0.0", &exe, &ep)
        .unwrap()
        .is_none());

    // Older version -> None
    assert!(check_latest_with_endpoints("5.1.0", &exe, &ep)
        .unwrap()
        .is_none());

    // Prerelease-only -> None
    let pre_server = FakeServer::start(|_| {
        FakeReply::json(release_json(
            "v6.0.0-rc.1",
            "http://127.0.0.1:1",
            false,
            true,
        ))
    });
    let pre_ep = UpdateEndpoints::for_test(&pre_server.base_url);
    assert!(check_latest_with_endpoints("4.0.0", &exe, &pre_ep)
        .unwrap()
        .is_none());

    // Draft -> None
    let draft_server = FakeServer::start(|_| {
        FakeReply::json(release_json("v6.0.0", "http://127.0.0.1:1", true, false))
    });
    let draft_ep = UpdateEndpoints::for_test(&draft_server.base_url);
    assert!(check_latest_with_endpoints("4.0.0", &exe, &draft_ep)
        .unwrap()
        .is_none());
}

#[test]
fn check_offline_and_malformed_json_fail_cleanly() {
    let tmp = TempDir::new("offline");
    let exe = make_release_dir(tmp.path());

    // Offline: bind an ephemeral port and immediately drop it.
    let closed_port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let offline_ep = UpdateEndpoints::for_test(format!("http://127.0.0.1:{closed_port}"));
    assert!(check_latest_with_endpoints("4.0.0", &exe, &offline_ep).is_err());

    // Malformed JSON
    let bad_server = FakeServer::start(|_| FakeReply::json("{not valid json"));
    let bad_ep = UpdateEndpoints::for_test(&bad_server.base_url);
    assert!(check_latest_with_endpoints("4.0.0", &exe, &bad_ep).is_err());
}

#[test]
fn check_follows_no_redirects() {
    let tmp = TempDir::new("check-redirect");
    let exe = make_release_dir(tmp.path());

    let target = FakeServer::start(|_| {
        FakeReply::json(release_json("v9.9.9", "http://127.0.0.1:1", false, false))
    });
    let location = format!("{}/repos/Gauge/RPGT/releases/latest", target.base_url);
    let origin = FakeServer::start(move |_| FakeReply {
        status: "301 Moved Permanently",
        headers: vec![("Location".into(), location.clone())],
        body: Vec::new(),
    });
    let ep = UpdateEndpoints::for_test(&origin.base_url);

    let err = check_latest_with_endpoints("4.0.0", &exe, &ep).unwrap_err();
    assert!(
        err.to_string().contains("HTTP 301"),
        "expected HTTP 301 error, got: {err:#}"
    );
    assert_eq!(origin.hits(), 1);
    assert_eq!(target.hits(), 0, "release check must not follow redirects");
}

#[test]
fn toggle_off_makes_zero_requests() {
    let server = FakeServer::start(|_| {
        FakeReply::json(release_json("v9.9.9", "http://127.0.0.1:1", false, false))
    });
    let mut cfg = crate::config::defaults();
    assert!(check_for_updates_enabled(&cfg));
    cfg.insert(CHECK_FOR_UPDATES_KEY.into(), false.into());
    assert!(!check_for_updates_enabled(&cfg));

    // When toggle is off, check_for_update returns Ok(None) with zero network calls.
    assert!(check_for_update(&cfg).unwrap().is_none());
    assert_eq!(server.hits(), 0);
}

#[test]
fn redirect_to_disallowed_host_is_refused() {
    // Production policy checks
    let prod = download::HostPolicy::production();
    assert!(prod
        .validate_url(
            "https://github.com/Gauge/RPGT/releases/download/v5.0.0/rpgt-5.0.0-linux-x86_64.tar.gz",
            false
        )
        .is_ok());
    assert!(prod
        .validate_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123",
            true
        )
        .is_ok());
    assert!(prod
        .validate_url(
            "https://release-assets.githubusercontent.com/github-production-release-asset/123",
            true
        )
        .is_ok());
    assert!(prod
        .validate_url("https://evil.example/rpgt.tar.gz", true)
        .is_err());
    assert!(prod
        .validate_url("http://objects.githubusercontent.com/downgrade", true)
        .is_err());

    // Live redirect to a disallowed host on the fake server
    let tmp = TempDir::new("redirect");
    let server = FakeServer::start(|path| {
        if path.ends_with("SHA256SUMS") {
            FakeReply::redirect("https://evil.example/SHA256SUMS")
        } else {
            FakeReply::bytes(Vec::new())
        }
    });
    let ep = UpdateEndpoints::for_test(&server.base_url);
    let cancel = AtomicBool::new(false);
    let err = download::download_and_verify(
        tmp.path(),
        "rpgt-5.0.0-linux-x86_64.tar.gz",
        &format!(
            "{}/download/rpgt-5.0.0-linux-x86_64.tar.gz",
            server.base_url
        ),
        &format!("{}/download/rpgt-5.0.0-SHA256SUMS", server.base_url),
        None,
        "RPGT/4.0.0",
        &ep.host_policy,
        &cancel,
        |_| {},
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("refusing"),
        "expected refusal error, got: {err:#}"
    );
}

#[test]
fn checksum_mismatch_deletes_partial_and_fails() {
    let tmp = TempDir::new("checksum");
    let archive_name = "rpgt-5.0.0-linux-x86_64.tar.gz";
    let payload = b"corrupted-archive-bytes".to_vec();
    let wrong_hash = "0".repeat(64);
    let sums = format!("{wrong_hash}  {archive_name}\n");

    let payload_c = payload.clone();
    let sums_c = sums.clone();
    let server = FakeServer::start(move |path| {
        if path.ends_with("SHA256SUMS") {
            FakeReply::bytes(sums_c.as_bytes().to_vec())
        } else {
            FakeReply::bytes(payload_c.clone())
        }
    });
    let ep = UpdateEndpoints::for_test(&server.base_url);
    let cancel = AtomicBool::new(false);
    let err = download::download_and_verify(
        tmp.path(),
        archive_name,
        &format!("{}/download/{archive_name}", server.base_url),
        &format!("{}/download/rpgt-5.0.0-SHA256SUMS", server.base_url),
        Some(payload.len() as u64),
        "RPGT/4.0.0",
        &ep.host_policy,
        &cancel,
        |_| {},
    )
    .unwrap_err();
    assert!(err.to_string().contains("SHA-256 mismatch"), "{err:#}");
    assert!(!tmp.path().join(format!("{archive_name}.part")).exists());
    assert!(!tmp.path().join(archive_name).exists());
}

#[test]
fn tar_slip_and_zip_slip_are_rejected() {
    let tmp = TempDir::new("slip");
    let outside = tmp.path().join("outside.txt");
    fs::write(&outside, b"keep").unwrap();
    let staged = tmp.path().join("staged");

    // Tar-slip cases: .., absolute path, symlink, hard link
    let bad_tars = [
        build_tar_gz(vec![tar_entry(
            "pkg/../outside.txt",
            b'0',
            "",
            b"pwn",
            0o644,
        )]),
        build_tar_gz(vec![tar_entry("/etc/rpgt-pwn", b'0', "", b"pwn", 0o644)]),
        build_tar_gz(vec![tar_entry(
            "pkg/link",
            b'2',
            "../outside.txt",
            b"",
            0o777,
        )]),
        build_tar_gz(vec![tar_entry(
            "pkg/hlink",
            b'1',
            "../outside.txt",
            b"",
            0o644,
        )]),
    ];
    for (i, bytes) in bad_tars.iter().enumerate() {
        let arc = tmp.path().join(format!("bad-{i}.tar.gz"));
        fs::write(&arc, bytes).unwrap();
        assert!(
            unpack_archive(&arc, &staged).is_err(),
            "tar case {i} must be rejected"
        );
    }

    // Zip-slip cases: .., absolute path, drive prefix, symlink
    let bad_zips = [
        build_zip(&[("pkg/../outside.txt", b"pwn")]),
        build_zip(&[("/etc/rpgt-pwn", b"pwn")]),
        build_zip(&[("C:\\Windows\\rpgt-pwn", b"pwn")]),
        build_zip_with_symlink("pkg/sym", "../outside.txt"),
    ];
    for (i, bytes) in bad_zips.iter().enumerate() {
        let arc = tmp.path().join(format!("bad-{i}.zip"));
        fs::write(&arc, bytes).unwrap();
        assert!(
            unpack_archive(&arc, &staged).is_err(),
            "zip case {i} must be rejected"
        );
    }

    assert_eq!(fs::read(&outside).unwrap(), b"keep");
}

#[test]
fn dev_build_and_unwritable_folder_disable_self_update() {
    let tmp = TempDir::new("cant-self-update");

    // Dev build under target/debug/
    let dev_dir = tmp.path().join("target").join("debug");
    fs::create_dir_all(&dev_dir).unwrap();
    let dev_exe = dev_dir.join("rpgt");
    fs::write(&dev_exe, b"bin").unwrap();
    fs::write(dev_dir.join("THIRD-PARTY-LICENSES"), "MIT").unwrap();
    assert!(is_dev_build(&dev_exe));
    assert!(!can_self_update_at(&dev_exe));

    // Missing release archive layout (no companion files)
    let bare_dir = tmp.path().join("bare");
    fs::create_dir_all(&bare_dir).unwrap();
    let bare_exe = bare_dir.join("rpgt");
    fs::write(&bare_exe, b"bin").unwrap();
    assert!(is_dev_build(&bare_exe));
    assert!(!can_self_update_at(&bare_exe));

    // Non-writable folder (on Unix, unless running as root)
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let ro_dir = tmp.path().join("readonly");
        fs::create_dir_all(&ro_dir).unwrap();
        let ro_exe = ro_dir.join("rpgt");
        fs::write(&ro_exe, b"bin").unwrap();
        fs::write(ro_dir.join("THIRD-PARTY-LICENSES"), "MIT").unwrap();
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).unwrap();
        let writable = is_dir_writable(&ro_dir);
        let can_update = can_self_update_at(&ro_exe);
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755)).unwrap();
        if !writable {
            assert!(!can_update, "read-only folder must disable self-update");
        }
    }
}

#[test]
fn swap_with_backup_and_rollback_on_mid_swap_failure() {
    let tmp = TempDir::new("swap");
    let exe_dir = tmp.path().join("exe");
    let staged = tmp.path().join("staged");
    fs::create_dir_all(exe_dir.join("icons")).unwrap();
    fs::create_dir_all(staged.join("icons")).unwrap();

    // Existing install files + an unrelated user file that must never be touched.
    fs::write(exe_dir.join("a_file.txt"), b"old-a").unwrap();
    fs::write(exe_dir.join("b_file.txt"), b"old-b").unwrap();
    fs::write(exe_dir.join("user-extra.txt"), b"keep-me").unwrap();
    fs::write(exe_dir.join("icons/rpgt.png"), b"old-icon").unwrap();

    // Staged update files (including a brand new file c_new.txt).
    fs::write(staged.join("a_file.txt"), b"new-a").unwrap();
    fs::write(staged.join("b_file.txt"), b"new-b").unwrap();
    fs::write(staged.join("c_new.txt"), b"new-c").unwrap();
    fs::write(staged.join("icons/rpgt.png"), b"new-icon").unwrap();

    // 1. Inject failure on b_file.txt -> verify full rollback!
    let err = install::swap_files_with_hook(&exe_dir, &staged, "4.0.0", "5.0.0", |rel| {
        if rel == Path::new("b_file.txt") {
            anyhow::bail!("simulated failure on b_file.txt");
        }
        Ok(())
    })
    .unwrap_err();
    assert!(err.to_string().contains("rolled back"), "{err:#}");
    assert_eq!(fs::read(exe_dir.join("a_file.txt")).unwrap(), b"old-a");
    assert_eq!(fs::read(exe_dir.join("b_file.txt")).unwrap(), b"old-b");
    assert_eq!(
        fs::read(exe_dir.join("user-extra.txt")).unwrap(),
        b"keep-me"
    );
    assert!(!exe_dir.join("c_new.txt").exists());
    assert!(!backup_root(&exe_dir).exists());

    // Re-populate staged since a_file.txt was moved during the aborted attempt.
    fs::write(staged.join("a_file.txt"), b"new-a").unwrap();

    // 2. Full swap succeeds, creates backup, leaves user-extra.txt untouched.
    swap_files_with_backup(&exe_dir, &staged, "4.0.0").unwrap();
    assert_eq!(fs::read(exe_dir.join("a_file.txt")).unwrap(), b"new-a");
    assert_eq!(fs::read(exe_dir.join("b_file.txt")).unwrap(), b"new-b");
    assert_eq!(fs::read(exe_dir.join("c_new.txt")).unwrap(), b"new-c");
    assert_eq!(
        fs::read(exe_dir.join("icons/rpgt.png")).unwrap(),
        b"new-icon"
    );
    assert_eq!(
        fs::read(exe_dir.join("user-extra.txt")).unwrap(),
        b"keep-me"
    );
    assert_eq!(
        fs::read(backup_root(&exe_dir).join("4.0.0/a_file.txt")).unwrap(),
        b"old-a"
    );

    // 3. Post-start cleanup removes backup.
    cleanup_after_start(&exe_dir);
    assert!(!backup_root(&exe_dir).exists());
    assert_eq!(
        fs::read(exe_dir.join("user-extra.txt")).unwrap(),
        b"keep-me"
    );
}

#[cfg(target_os = "windows")]
#[test]
fn windows_old_rename_and_cleanup() {
    let tmp = TempDir::new("win-old");
    let exe_dir = tmp.path().join("exe");
    let staged = tmp.path().join("staged");
    fs::create_dir_all(&exe_dir).unwrap();
    fs::create_dir_all(&staged).unwrap();

    fs::write(exe_dir.join("rpgt.exe"), b"old-exe").unwrap();
    fs::write(exe_dir.join("rpgt.com"), b"old-com").unwrap();
    fs::write(exe_dir.join("rpgt-ct2.exe"), b"old-ct2").unwrap();
    fs::write(exe_dir.join("README.md"), b"old-readme").unwrap();

    fs::write(staged.join("rpgt.exe"), b"new-exe").unwrap();
    fs::write(staged.join("rpgt.com"), b"new-com").unwrap();
    fs::write(staged.join("rpgt-ct2.exe"), b"new-ct2").unwrap();
    fs::write(staged.join("README.md"), b"new-readme").unwrap();

    swap_files_with_backup(&exe_dir, &staged, "4.0.0").unwrap();

    assert_eq!(fs::read(exe_dir.join("rpgt.exe")).unwrap(), b"new-exe");
    assert_eq!(fs::read(exe_dir.join("rpgt.com")).unwrap(), b"new-com");
    assert_eq!(fs::read(exe_dir.join("rpgt-ct2.exe")).unwrap(), b"new-ct2");
    assert_eq!(fs::read(exe_dir.join("rpgt.exe.old")).unwrap(), b"old-exe");
    assert_eq!(fs::read(exe_dir.join("rpgt.com.old")).unwrap(), b"old-com");
    assert_eq!(
        fs::read(exe_dir.join("rpgt-ct2.exe.old")).unwrap(),
        b"old-ct2"
    );

    cleanup_after_start(&exe_dir);
    assert!(!exe_dir.join("rpgt.exe.old").exists());
    assert!(!exe_dir.join("rpgt.com.old").exists());
    assert!(!exe_dir.join("rpgt-ct2.exe.old").exists());
    assert!(!backup_root(&exe_dir).exists());
}

#[test]
fn pending_marker_waits_for_instance_lock_and_applies_on_next_start() {
    let tmp = TempDir::new("pending");
    let app_dir = tmp.path().join("app");
    let exe_dir = tmp.path().join("exe");
    let staged = app_dir.join("updates/5.0.0/staged");
    fs::create_dir_all(&app_dir).unwrap();
    fs::create_dir_all(&exe_dir).unwrap();
    fs::create_dir_all(&staged).unwrap();

    fs::write(exe_dir.join("README.md"), b"old").unwrap();
    fs::write(staged.join("README.md"), b"new").unwrap();

    let pending = PendingUpdate {
        version: PENDING_VERSION,
        target_version: "5.0.0".into(),
        old_version: "4.0.0".into(),
        staged_dir: staged.clone(),
        exe_dir: exe_dir.clone(),
        // Non-existent exe name so spawn_restarted_exe doesn't launch a real binary,
        // while still verifying the swap + pending removal path.
        exe_name: "nonexistent-test-bin".into(),
        html_url: None,
    };
    write_pending(&app_dir, &pending).unwrap();
    assert_eq!(read_pending(&app_dir).unwrap(), Some(pending.clone()));

    // While another RPGT process holds the shared instance lock, update stays pending!
    let shared_lock = acquire_instance_shared_lock(&app_dir).expect("acquire shared lock");
    assert_eq!(
        apply_pending_on_startup(&app_dir),
        StartupUpdateAction::Continue
    );
    assert!(
        pending_path(&app_dir).exists(),
        "pending.json must remain while locked"
    );
    assert_eq!(fs::read(exe_dir.join("README.md")).unwrap(), b"old");

    // Once the other process exits (drops lock), next start applies the update!
    drop(shared_lock);
    let app_dir_c = app_dir.clone();
    let action = apply_pending_with(
        &app_dir,
        Duration::from_secs(2),
        move |_new_exe| {
            // Simulate the new version rendering its first frame and writing started.json.
            write_started(&app_dir_c, "5.0.0").unwrap();
            spawn_noop_child()
        },
        |_| Ok(()),
    );
    assert_eq!(action, StartupUpdateAction::ExitForRestart);
    assert!(
        !pending_path(&app_dir).exists(),
        "pending.json removed after swap"
    );
    assert_eq!(fs::read(exe_dir.join("README.md")).unwrap(), b"new");
}

/// Spawn a tiny real child process that exits immediately, for testing
/// `Child` lifecycle on both Linux and Windows/Wine.
fn spawn_noop_child() -> Result<Child> {
    #[cfg(unix)]
    {
        Ok(Command::new("/bin/sh").arg("-c").arg("exit 0").spawn()?)
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Command::new("cmd").args(["/C", "exit", "0"]).spawn()?)
    }
}

/// Write a real runnable executable at `path` that exits immediately without
/// writing `started.json`.
fn write_crashing_fake_exe(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::write(path, b"#!/bin/sh\nexit 1\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    #[cfg(target_os = "windows")]
    {
        // Use a real built-in Windows/Wine executable that exits immediately with
        // no arguments (where.exe prints usage and exits 1; hostname/whoami exit 0).
        let windir = std::env::var("WINDIR").unwrap_or_else(|_| r"C:\windows".to_owned());
        let sys32 = PathBuf::from(windir).join("system32");
        let source = ["where.exe", "hostname.exe", "whoami.exe", "attrib.exe"]
            .into_iter()
            .map(|name| sys32.join(name))
            .find(|p| p.is_file())
            .expect("expected a Windows system32 executable for crash-rollback test");
        fs::copy(&source, path).unwrap();
    }
}

#[test]
fn user_old_file_survives_cleanup_with_and_without_update() {
    let tmp = TempDir::new("keep-old");
    let exe_dir = tmp.path().join("exe");
    let staged = tmp.path().join("staged");
    fs::create_dir_all(&exe_dir).unwrap();
    fs::create_dir_all(&staged).unwrap();

    // User's own file ending in `.old` must never be deleted (A2).
    let user_old = exe_dir.join("keep.old");
    fs::write(&user_old, b"user-data").unwrap();

    // 1. Without any finished update.
    cleanup_after_start(&exe_dir);
    assert_eq!(fs::read(&user_old).unwrap(), b"user-data");

    // 2. With a finished update that also created a manifest-listed `.old` sibling.
    fs::write(exe_dir.join("README.md"), b"old-readme").unwrap();
    fs::write(staged.join("README.md"), b"new-readme").unwrap();
    let mut manifest = swap_files_for_version(&exe_dir, &staged, "4.0.0", "5.0.0").unwrap();

    let swap_old = exe_dir.join("rpgt.exe.old");
    fs::write(&swap_old, b"old-exe").unwrap();
    manifest.replaced.push(ManifestEntry {
        rel: PathBuf::from("rpgt.exe"),
        backup: Some(swap_old.clone()),
        is_old_sibling: true,
    });
    fs::write(
        manifest_path(&exe_dir),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();

    cleanup_after_start(&exe_dir);
    assert!(!swap_old.exists(), "swap-created .old must be removed");
    assert!(
        !backup_root(&exe_dir).exists(),
        "backup dir must be removed"
    );
    assert_eq!(
        fs::read(&user_old).unwrap(),
        b"user-data",
        "user keep.old must survive finished update cleanup"
    );
}

#[test]
fn apply_helper_lock_timeout_respawns_old_exe_and_keeps_pending() {
    let tmp = TempDir::new("lock-timeout");
    let app_dir = tmp.path().join("app");
    let exe_dir = tmp.path().join("exe");
    let staged = app_dir.join("updates/5.0.0/staged");
    fs::create_dir_all(&app_dir).unwrap();
    fs::create_dir_all(&exe_dir).unwrap();
    fs::create_dir_all(&staged).unwrap();

    let exe_name = if cfg!(windows) { "rpgt.exe" } else { "rpgt" };
    fs::write(exe_dir.join(exe_name), b"old-exe").unwrap();
    fs::write(staged.join(exe_name), b"new-exe").unwrap();

    let pending = PendingUpdate {
        version: PENDING_VERSION,
        target_version: "5.0.0".into(),
        old_version: "4.0.0".into(),
        staged_dir: staged,
        exe_dir: exe_dir.clone(),
        exe_name: exe_name.into(),
        html_url: None,
    };
    write_pending(&app_dir, &pending).unwrap();

    // Hold the shared instance lock so the helper hits lock timeout.
    let _held = acquire_instance_shared_lock(&app_dir).expect("acquire shared lock");
    let mut respawned = Vec::new();
    run_apply_update_with(
        &app_dir,
        Duration::from_millis(80),
        Duration::from_secs(1),
        |_| panic!("new exe must not be spawned when lock times out"),
        |old| {
            respawned.push(old.to_path_buf());
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(respawned, vec![exe_dir.join(exe_name)]);
    assert!(pending_path(&app_dir).exists(), "pending.json must remain");
    assert_eq!(fs::read(exe_dir.join(exe_name)).unwrap(), b"old-exe");
}

#[test]
fn crashing_new_exe_rolls_back_writes_failed_json_and_respawns_old() {
    let tmp = TempDir::new("crash-rollback");
    let app_dir = tmp.path().join("app");
    let exe_dir = tmp.path().join("exe");
    let staged = app_dir.join("updates/5.0.0/staged");
    fs::create_dir_all(exe_dir.join("icons")).unwrap();
    fs::create_dir_all(staged.join("icons")).unwrap();

    let exe_name = if cfg!(windows) { "rpgt.exe" } else { "rpgt" };
    fs::write(exe_dir.join(exe_name), b"original-old-exe").unwrap();
    fs::write(exe_dir.join("README.md"), b"original-readme").unwrap();
    fs::write(exe_dir.join("icons/rpgt.png"), b"original-icon").unwrap();
    fs::write(exe_dir.join("user-extra.txt"), b"keep-me").unwrap();

    let snapshot = |dir: &Path| -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let mut map = std::collections::BTreeMap::new();
        fn walk(root: &Path, cur: &Path, out: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
            for e in fs::read_dir(cur).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    walk(root, &p, out);
                } else {
                    out.insert(
                        p.strip_prefix(root).unwrap().to_path_buf(),
                        fs::read(&p).unwrap(),
                    );
                }
            }
        }
        walk(dir, dir, &mut map);
        map
    };
    let before = snapshot(&exe_dir);

    // Stage a real fake exe that exits immediately without writing started.json.
    write_crashing_fake_exe(&staged.join(exe_name));
    fs::write(staged.join("README.md"), b"new-readme").unwrap();
    fs::write(staged.join("icons/rpgt.png"), b"new-icon").unwrap();
    fs::write(staged.join("brand-new.txt"), b"new-file").unwrap();

    let pending = PendingUpdate {
        version: PENDING_VERSION,
        target_version: "5.0.0".into(),
        old_version: "4.0.0".into(),
        staged_dir: staged,
        exe_dir: exe_dir.clone(),
        exe_name: exe_name.into(),
        html_url: Some("https://github.com/Gauge/RPGT/releases/tag/v5.0.0".into()),
    };
    write_pending(&app_dir, &pending).unwrap();

    let mut respawned_old = Vec::new();
    run_apply_update_with(
        &app_dir,
        Duration::from_secs(2),
        Duration::from_secs(5),
        spawn_restarted_child,
        |old| {
            respawned_old.push(old.to_path_buf());
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(snapshot(&exe_dir), before);
    assert!(!backup_root(&exe_dir).exists());
    assert!(!exe_dir.join(format!("{exe_name}.old")).exists());
    assert_eq!(respawned_old, vec![exe_dir.join(exe_name)]);
    let failed = take_failed(&app_dir).expect("failed.json must exist after crash rollback");
    assert_eq!(failed.version, FAILED_VERSION);
    assert_eq!(failed.target_version, "5.0.0");
}

#[test]
fn record_successful_start_writes_started_json_and_prunes_old_downloads() {
    let tmp = TempDir::new("prune");
    let app_dir = tmp.path().join("app");
    let exe_dir = tmp.path().join("exe");
    fs::create_dir_all(&exe_dir).unwrap();

    let v_old = app_dir.join("updates/4.9.0");
    let v_cur = app_dir.join("updates/5.0.0/staged");
    let v_pending = app_dir.join("updates/5.1.0/staged");
    fs::create_dir_all(&v_old).unwrap();
    fs::create_dir_all(&v_cur).unwrap();
    fs::create_dir_all(&v_pending).unwrap();
    fs::write(v_old.join("rpgt-4.9.0-linux-x86_64.tar.gz"), b"old-archive").unwrap();
    fs::write(v_cur.join("rpgt"), b"cur-bin").unwrap();
    fs::write(v_pending.join("rpgt"), b"pending-bin").unwrap();

    let pending = PendingUpdate {
        version: PENDING_VERSION,
        target_version: "5.1.0".into(),
        old_version: "5.0.0".into(),
        staged_dir: v_pending.clone(),
        exe_dir: exe_dir.clone(),
        exe_name: "rpgt".into(),
        html_url: None,
    };
    write_pending(&app_dir, &pending).unwrap();

    record_successful_start(&app_dir, &exe_dir, "5.0.0");

    let started = read_started(&app_dir).expect("started.json must be written");
    assert_eq!(started.version, STARTED_VERSION);
    assert_eq!(started.app_version, "5.0.0");
    assert!(!v_old.exists(), "old updates/4.9.0 must be pruned");
    assert!(
        !app_dir.join("updates/5.0.0").exists(),
        "finished updates/5.0.0 must be pruned"
    );
    assert!(
        v_pending.join("rpgt").exists(),
        "pending updates/5.1.0 must be preserved"
    );
    assert!(
        pending_path(&app_dir).exists(),
        "pending.json must be preserved"
    );
}

#[test]
fn full_download_verify_and_unpack_roundtrip() {
    let tmp = TempDir::new("e2e-download");
    let archive_name = "rpgt-5.0.0-linux-x86_64.tar.gz";
    let archive_bytes = build_tar_gz(vec![
        tar_entry(
            "rpgt-5.0.0-linux-x86_64/rpgt",
            b'0',
            "",
            b"new-binary",
            0o755,
        ),
        tar_entry(
            "rpgt-5.0.0-linux-x86_64/README.md",
            b'0',
            "",
            b"hello",
            0o644,
        ),
    ]);
    let digest = sha256_hex(&archive_bytes);
    let sums = format!("{digest}  {archive_name}\n");

    let arc_c = archive_bytes.clone();
    let sums_c = sums.clone();
    let server = FakeServer::start(move |path| {
        if path.ends_with("SHA256SUMS") {
            FakeReply::bytes(sums_c.as_bytes().to_vec())
        } else if path.ends_with(archive_name) {
            FakeReply::bytes(arc_c.clone())
        } else {
            FakeReply::json(release_json("v5.0.0", "", false, false))
        }
    });

    let ep = UpdateEndpoints::for_test(&server.base_url);
    let update = AvailableUpdate {
        version: "5.0.0".into(),
        html_url: "https://github.com/Gauge/RPGT/releases/tag/v5.0.0".into(),
        archive: Some(ReleaseAsset {
            name: archive_name.into(),
            url: format!("{}/download/{archive_name}", server.base_url),
            size: Some(archive_bytes.len() as u64),
        }),
        checksums_url: Some(format!(
            "{}/download/rpgt-5.0.0-SHA256SUMS",
            server.base_url
        )),
        can_self_update: true,
    };

    let cancel = AtomicBool::new(false);
    let mut progress_seen = false;
    let outcome = download_and_stage(tmp.path(), &update, &ep, &cancel, |p| {
        if p.received > 0 {
            progress_seen = true;
        }
    })
    .unwrap();
    assert!(progress_seen);
    let StageOutcome::Ready(staged) = outcome else {
        panic!("expected Ready");
    };
    assert_eq!(fs::read(staged.join("rpgt")).unwrap(), b"new-binary");
    assert_eq!(fs::read(staged.join("README.md")).unwrap(), b"hello");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(
            fs::metadata(staged.join("rpgt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0,
            "exec bit must be preserved"
        );
    }
}
