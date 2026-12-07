use super::*;

#[cfg(target_os = "linux")]
mod live_redirects {
    use super::*;
    use crate::runtime::tests::TestHome;
    use std::io::{BufRead, BufReader};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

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
    fn follows_redirect_to_allowed_host_and_preserves_range_on_resume() {
        let home = TestHome::new();
        let (origin, entry) = fixture();
        let target = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_port = target.local_addr().unwrap().port();
        let target_url = format!("http://127.0.0.1:{target_port}/cdn/fixture.gguf");

        let origin_thread = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = request(&origin);
                write!(
                    stream,
                    "HTTP/1.1 302 Found\r\nLocation: {target_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
        });
        let target_thread = thread::spawn(move || {
            // First transfer: truncated after PREFIX bytes.
            let (mut first, headers) = request(&target);
            assert!(!headers.contains("range:"));
            write!(
                first,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MODEL.len()
            )
            .unwrap();
            first.write_all(&MODEL[..PREFIX]).unwrap();
            drop(first);

            // Second transfer (resume after redirect): must send the Range header.
            let (mut second, headers) = request(&target);
            assert!(
                headers.contains(&format!("range: bytes={PREFIX}-\r\n")),
                "expected Range header after redirect, got:\n{headers}"
            );
            write!(
                second,
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {PREFIX}-{}/{}\r\nConnection: close\r\n\r\n",
                MODEL.len() - PREFIX,
                MODEL.len() - 1,
                MODEL.len()
            )
            .unwrap();
            second.write_all(&MODEL[PREFIX..]).unwrap();
        });

        let store = DownloadStore::new(home.path());
        assert!(store
            .download(Storage::Models, entry, accepting)
            .unwrap_err()
            .to_string()
            .contains("interrupted"));
        let verified = store.download(Storage::Models, entry, accepting).unwrap();
        assert_eq!(fs::read(verified.path()).unwrap(), MODEL);
        origin_thread.join().unwrap();
        target_thread.join().unwrap();
    }

    #[test]
    fn refuses_redirect_to_disallowed_host_without_contacting_target() {
        let home = TestHome::new();
        let (origin, entry) = fixture();
        let forbidden = TcpListener::bind("127.0.0.1:0").unwrap();
        forbidden.set_nonblocking(true).unwrap();
        let forbidden_port = forbidden.local_addr().unwrap().port();
        // `localhost` is a different host than `127.0.0.1` and not in the allowlist.
        let forbidden_url = format!("http://localhost:{forbidden_port}/steal.gguf");

        let origin_thread = thread::spawn(move || {
            let (mut stream, _) = request(&origin);
            write!(
                stream,
                "HTTP/1.1 302 Found\r\nLocation: {forbidden_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .unwrap();
        });

        let store = DownloadStore::new(home.path());
        let err = store
            .download(Storage::Models, entry, accepting)
            .unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("disallowed host localhost"),
            "expected clear redirect refusal error, got: {msg}"
        );
        origin_thread.join().unwrap();
        assert!(
            matches!(forbidden.accept(), Err(e) if e.kind() == io::ErrorKind::WouldBlock),
            "disallowed redirect target must receive zero requests"
        );
    }
}

#[test]
fn redirect_allowlist_permits_known_file_hosts_and_refuses_others() {
    let hf = "https://huggingface.co/org/repo/resolve/abc/model.gguf";
    let gh = "https://github.com/org/repo/releases/download/v1/asset.zip";
    let unity = "https://download.unity3d.com/download_unity/hash/setup.exe";
    let bepinex = "https://builds.bepinex.dev/projects/bepinex_be/793/pkg.zip";
    let vc = "https://download.visualstudio.microsoft.com/download/pr/id/vc.vsix";

    // Allowed hops.
    for (start, next) in [
        (hf, "https://huggingface.co/api/resolve-cache/models/abc"),
        (hf, "https://us.aws.cdn.hf.co/repos/abc/model.gguf"),
        (hf, "https://eu.aws.cdn.hf.co/repos/abc/model.gguf"),
        (hf, "https://cas-bridge.xethub.hf.co/xet/abc"),
        (hf, "https://cdn-lfs.hf.co/repos/abc"),
        (hf, "https://cdn-lfs-us-1.hf.co/repos/abc"),
        (hf, "https://cdn-lfs-eu-1.hf.co/repos/abc"),
        (
            gh,
            "https://github.com/org/repo/releases/download/v1/other.zip",
        ),
        (
            gh,
            "https://release-assets.githubusercontent.com/github-production-release-asset/1",
        ),
        (
            gh,
            "https://objects.githubusercontent.com/github-production-release-asset/1",
        ),
        (unity, "https://download.unity3d.com/other/setup.exe"),
        (bepinex, "https://builds.bepinex.dev/other/pkg.zip"),
        (
            vc,
            "https://download.visualstudio.microsoft.com/other/vc.vsix",
        ),
    ] {
        validate_redirect_target(start, next)
            .unwrap_or_else(|e| panic!("expected allowed redirect {start} -> {next}: {e}"));
    }

    // Refused hops: arbitrary hosts, wrong origin's CDN, lookalike suffixes, HTTP downgrade.
    for (start, next) in [
        (hf, "https://evil.example/model.gguf"),
        (hf, "https://evilcdn.hf.co/model.gguf"),
        (hf, "https://cdn.hf.co/model.gguf"),
        (hf, "https://us.aws.cdn.hf.co.evil.example/model.gguf"),
        (
            hf,
            "https://release-assets.githubusercontent.com/model.gguf",
        ),
        (hf, "http://us.aws.cdn.hf.co/repos/abc/model.gguf"),
        (gh, "https://evil.example/asset.zip"),
        (gh, "https://us.aws.cdn.hf.co/asset.zip"),
        (gh, "http://release-assets.githubusercontent.com/asset.zip"),
        (unity, "https://cdn.example.com/setup.exe"),
        (bepinex, "https://cdn.example.com/pkg.zip"),
        (vc, "https://cdn.example.com/vc.vsix"),
    ] {
        assert!(
            validate_redirect_target(start, next).is_err(),
            "expected refused redirect {start} -> {next}"
        );
    }
}

#[test]
fn check_pin_accepts_loopback_forms_in_tests_and_rejects_lookalikes() {
    let sha = "a".repeat(64);
    for ok in [
        "https://huggingface.co/model.gguf",
        "http://127.0.0.1:8080/model.gguf",
        "http://localhost:8080/model.gguf",
        "http://[::1]:8080/model.gguf",
    ] {
        check_pin("model.gguf", ok, 10, &sha).unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    for bad in [
        "http://127.0.0.1.example.com/model.gguf",
        "http://localhost.evil/model.gguf",
        "http://example.com/model.gguf",
    ] {
        assert!(check_pin("model.gguf", bad, 10, &sha).is_err(), "{bad}");
    }
}
