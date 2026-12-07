//! Observer feed tests: HTTP parsing, recording, serving, plugin install.

use rpgt::engine::mvmz::PLUGIN_JS;
#[cfg(target_os = "linux")]
use rpgt::engine::mvmz::PLUGIN_NAME;
use rpgt::observe::*;
use serde_json::Value;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::net::TcpStream;
use std::path::PathBuf;

fn tempdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "rpgt-observe-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn parses_a_post_with_a_body() {
    let raw = b"POST /feed HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\n\r\nhello";
    let (m, p, b) = parse_http(raw).unwrap();
    assert_eq!(m, "POST");
    assert_eq!(p, "/feed");
    assert_eq!(b, b"hello");
}

#[test]
fn refuses_incomplete_and_garbage() {
    assert!(parse_http(b"GET /feed HTTP/1.1\r\nContent-Length: 9").is_err());
    assert!(parse_http(b"nonsense").is_err());
}

#[test]
fn feed_accepts_legacy_and_current_snapshots_and_refuses_future_versions() {
    let dir = tempdir("record");
    let c = Collector::new(dir.clone()).unwrap();
    assert!(c.record(br#"{"tick":0}"#).is_ok());
    assert!(c.record(br#"{"v":1,"tick":1}"#).is_ok());
    assert!(c.record(b"not json").is_err());
    assert!(c
        .record(br#"{"v":2,"tick":2,"src":[],"log":[],"windows":[],"drawn":[]}"#)
        .is_ok());
    assert!(c
        .record(br#"{"v":3,"tick":3,"overflow":[{"t":"Synthetic","count":3}]}"#)
        .is_ok());
    let error = c.record(br#"{"v":4}"#).unwrap_err().to_string();
    assert!(
        error.contains("unsupported observer feed version 4"),
        "{error}"
    );
    assert!(c.record(br#"{"v":"2"}"#).is_err());
    assert_eq!(c.events.load(std::sync::atomic::Ordering::Relaxed), 4);
    let feed = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("feed-")
        })
        .unwrap();
    let feed = std::fs::read_to_string(feed).unwrap();
    let records: Vec<Value> = feed
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 4);
    assert_eq!(records[0], serde_json::json!({"tick":0,"v":1}));
    assert_eq!(records[1], serde_json::json!({"tick":1,"v":1}));
    let latest: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("latest.json")).unwrap()).unwrap();
    assert_eq!(latest, records[3]);
    assert_eq!(latest["tick"], 3);
    assert_eq!(latest["v"], 3);
    assert_eq!(latest["overflow"][0]["count"], 3);
    std::fs::remove_dir_all(dir).unwrap();
}

fn near_full_monitor_feed() -> String {
    let mut old = String::new();
    let padding = "x".repeat(48 * 1024);
    for tick in 1..=170 {
        old.push_str(&format!(
            "{{\"v\":3,\"tick\":{tick},\"text\":\"{padding}\"}}\n"
        ));
    }
    let final_row = "{\"v\":3,\"tick\":9001,\"text\":\"";
    let fill = 8 * 1024 * 1024 - old.len() - final_row.len() - 4;
    old.push_str(final_row);
    old.extend(std::iter::repeat_n('x', fill));
    old.push_str("\"}\n");
    old
}

fn stage_observer(dir: &std::path::Path) -> &'static str {
    let name = "RPGMrtObserve.js";
    std::fs::write(dir.join(name), PLUGIN_JS).unwrap();
    name
}

fn write_monitor_snapshots(dir: &std::path::Path, mode: Option<&str>) -> Vec<u8> {
    let fixture = "typewriter_monitor.js";
    std::fs::write(
        dir.join(fixture),
        include_bytes!("../typewriter_monitor.js"),
    )
    .unwrap();
    let mut command = std::process::Command::new("node");
    command
        .args([fixture, stage_observer(dir)])
        .arg(
            serde_json::json!({
                "frame": ["[", "]"], "text": "synthetic text", "testRotation": mode.is_none()
            })
            .to_string(),
        )
        .env("RPGMRT_OBSERVE", "fixture")
        .env_remove("RPGMRT_DIAGNOSTIC")
        .env_remove("RPGMRT_EXPLORER")
        .current_dir(dir);
    match mode {
        Some("diagnostic") => command.env("RPGMRT_DIAGNOSTIC", "1"),
        Some("explorer") => command.env("RPGMRT_EXPLORER", "{}"),
        _ => &mut command,
    };
    let output = command
        .output()
        .expect("Node.js is required for the observer plugin fixtures");
    assert!(output.status.success(), "{output:?}");
    output.stdout
}

#[test]
fn monitor_plugin_rotates_after_sharing_errors_and_keeps_recent_complete_rows() {
    let dir = tempdir("bounded-plugin");
    let feed = dir.join(FEED_FILE);
    std::fs::write(&feed, near_full_monitor_feed()).unwrap();
    let transport: Value = serde_json::from_slice(&write_monitor_snapshots(&dir, None)).unwrap();
    assert_eq!(transport["renames"], 6);
    let temps = transport["tempNames"].as_array().unwrap();
    assert_eq!(temps.len(), 3);
    assert_ne!(temps[0], temps[1]);
    assert_ne!(temps[1], temps[2]);
    let retained = std::fs::read_to_string(&feed).unwrap();
    assert!(retained.len() <= 8 * 1024 * 1024);
    let rows: Vec<Value> = retained
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(rows.iter().any(|row| row["tick"] == 9001));
    assert!(!rows
        .iter()
        .any(|row| row.get("text").is_some() && row["tick"] == 1));
    assert!(rows.last().unwrap().get("text").is_none());
    assert!(!std::fs::read_dir(&dir).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".tmp-")
    }));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn explorer_and_diagnostics_keep_the_whole_monitor_feed() {
    let original = near_full_monitor_feed();
    for mode in ["explorer", "diagnostic"] {
        let dir = tempdir(mode);
        let feed = dir.join(FEED_FILE);
        std::fs::write(&feed, &original).unwrap();
        write_monitor_snapshots(&dir, Some(mode));
        let finished = std::fs::read_to_string(&feed).unwrap();
        assert!(finished.len() > 8 * 1024 * 1024, "{mode}");
        assert!(finished.starts_with(&original), "{mode}");
        assert!(finished[original.len()..]
            .lines()
            .all(|line| serde_json::from_str::<Value>(line).is_ok()));
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn monitor_tail_mirrors_a_replaced_feed_without_replaying_its_overlap() {
    let dir = tempdir("tail-rotation");
    let feed = dir.join(FEED_FILE);
    let collector = Collector::new(dir.clone()).unwrap();
    let snapshot = |tick| format!("{{\"v\":3,\"tick\":{tick}}}\n");
    std::fs::write(&feed, snapshot(1) + &snapshot(2)).unwrap();
    let mut polls = 0;
    tail_and_display(
        &feed,
        &collector,
        || {
            polls += 1;
            if polls == 2 {
                let temp = feed.with_extension("tmp");
                std::fs::write(&temp, snapshot(2) + &snapshot(3) + &snapshot(4)).unwrap();
                std::fs::rename(temp, &feed).unwrap();
            }
            polls == 2
        },
        &mut |_| {},
    );
    let mirror = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("feed-")
        })
        .unwrap();
    let ticks: Vec<_> = std::fs::read_to_string(mirror)
        .unwrap()
        .lines()
        .map(|row| {
            serde_json::from_str::<Value>(row).unwrap()["tick"]
                .as_u64()
                .unwrap()
        })
        .collect();
    assert_eq!(ticks, [1, 2, 3, 4]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn serves_feed_and_status() {
    let dir = tempdir("serve");
    let collector = Collector::new(dir.clone()).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let t = std::thread::spawn(move || {
        let mut n = 0;
        for conn in listener.incoming() {
            let Ok(mut s) = conn else { continue };
            handle_conn(&mut s, &collector);
            n += 1;
            if n >= 7 {
                break;
            }
        }
    });
    let base = format!("127.0.0.1:{port}");
    let send = |req: String| -> String {
        let mut s = TcpStream::connect(&base).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        String::from_utf8_lossy(&out).to_string()
    };
    let body = r#"{"v":1,"tick":7,"scene":"Scene_Map","windows":[],"drawn":[]}"#;
    let resp = send(format!(
        "POST /feed HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    ));
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    assert!(dir.join("latest.json").is_file());
    // Garbage is refused without poisoning the feed.
    let resp = send("POST /feed HTTP/1.1\r\nContent-Length: 4\r\n\r\nnope".to_string());
    assert!(resp.starts_with("HTTP/1.1 400"), "{resp}");
    // Status counts the one good event.
    let resp = send("GET /status HTTP/1.1\r\n\r\n".to_string());
    let json = resp.split("\r\n\r\n").nth(1).unwrap().trim();
    let v: Value = serde_json::from_str(json).unwrap();
    assert_eq!(v["events"], 1);

    let latest_path = dir.join("latest.json");
    let latest = || send("GET /latest HTTP/1.1\r\n\r\n".into());
    let current = latest();
    assert!(
        current.starts_with("HTTP/1.1 200") && current.contains(r#""v":1"#),
        "{current}"
    );
    std::fs::write(&latest_path, r#"{"tick":8}"#).unwrap();
    let legacy = latest();
    assert!(
        legacy.starts_with("HTTP/1.1 200") && legacy.contains(r#""v":1"#),
        "{legacy}"
    );
    std::fs::write(&latest_path, r#"{"v":4,"future":[]}"#).unwrap();
    let future = latest();
    assert!(
        future.starts_with("HTTP/1.1 500")
            && future.contains("unsupported observer feed version 4"),
        "{future}"
    );

    let body = r#"{"v":4}"#;
    let resp = send(format!(
        "POST /feed HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
        body.len(),
    ));
    assert!(
        resp.starts_with("HTTP/1.1 400") && resp.contains("unsupported observer feed version 4"),
        "{resp}"
    );
    t.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn ledger_export_versions_accept_legacy_and_reject_future_reports() {
    let dir = tempdir("versioned-ledger");
    let c = Collector::new(dir.clone()).unwrap();
    c.record(br#"{"v":2,"tick":1,"src":[{"k":"show_text","t":"Synthetic dialogue"}]}"#)
        .unwrap();

    assert!(!dir.join("untranslated.txt").exists());
    assert!(!dir.join("strings.jsonl").exists());
    let strings = c.ledger.lock().unwrap().jsonl();
    let mut record = parse_string_record(strings.lines().next().unwrap().as_bytes()).unwrap();
    assert_eq!(record["text"], "Synthetic dialogue");
    assert_eq!(
        record.as_object_mut().unwrap().shift_remove("v"),
        Some(1.into())
    );
    assert_eq!(
        parse_string_record(record.to_string().as_bytes()).unwrap(),
        record
    );
    let error = parse_string_record(br#"{"v":2,"future":[]}"#)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("unsupported observer strings.jsonl version 2"),
        "{error}"
    );

    let report = c.ledger.lock().unwrap().report();
    assert!(
        report.starts_with("# RPGMrt untranslated.txt v1\n"),
        "{report}"
    );
    let body = parse_report(&report).unwrap();
    assert!(body.starts_with("# Still in "), "{body}");
    assert_eq!(parse_report(body).unwrap(), body);
    let error = parse_report("# RPGMrt untranslated.txt v2\n")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("unsupported untranslated.txt version 2"),
        "{error}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(target_os = "linux")] // Uses the recording Proton shell harness.
fn observer_fixture(tag: &str, script: &str) -> (PathBuf, PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;

    let root = tempdir(tag);
    let game = root.join("Fixture");
    let home = root.join("home");
    let proton = root.join("Proton-Harness");
    for dir in [
        game.join("js"),
        game.join("data"),
        home.clone(),
        proton.clone(),
    ] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(
        game.join("Game.exe"),
        include_bytes!("../fixtures/windows_program.bin"),
    )
    .unwrap();
    std::fs::write(game.join("js/rmmz_core.js"), "// core stub").unwrap();
    std::fs::write(
        game.join("js/plugins.js"),
        "// plugintools\nvar $plugins =\n[\n {\"name\":\"CoreEngine\",\"status\":true,\"parameters\":{}}\n];\n",
    ).unwrap();
    std::fs::write(game.join("data/System.json"), "{}").unwrap();
    std::fs::write(
        home.join("config.json"),
        serde_json::json!({ "proton": proton }).to_string(),
    )
    .unwrap();
    let launcher = proton.join("proton");
    std::fs::write(&launcher, script).unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
    (root, game, home)
}

#[cfg(target_os = "linux")] // Uses the recording Proton shell harness.
fn observe_command(home: &std::path::Path, game: &std::path::Path) -> std::process::Command {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_rpgt"));
    command
        .env("RPGMRT_HOME", home)
        .arg("observe")
        .arg(game)
        .args(["--port", "0"]);
    command
}

#[cfg(target_os = "linux")] // Uses the recording Proton shell harness.
fn observer_status(copy: &std::path::Path) -> Value {
    let raw = std::fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    assert!(raw.starts_with("// plugintools\nvar $plugins ="));
    let body = &raw[raw.find('[').unwrap()..=raw.rfind(']').unwrap()];
    let plugins: Value = serde_json::from_str(body).unwrap();
    assert_eq!(plugins.as_array().unwrap().len(), 3);
    assert_eq!(plugins[0]["name"], "RPGMrtBootGuard");
    assert_eq!(plugins[0]["status"], true);
    assert_eq!(plugins[1]["name"], "CoreEngine");
    assert_eq!(plugins[1]["status"], true);
    assert_eq!(plugins[2]["name"], PLUGIN_NAME);
    assert!(plugins[2]["description"].is_string());
    plugins[2]["status"].clone()
}

#[test]
#[cfg(target_os = "linux")] // Uses the recording Proton shell harness.
fn observe_drains_the_last_feed_and_disables_plugin_after_each_launch() {
    let (root, game, home) = observer_fixture(
        "session",
        r#"#!/bin/sh
set -eu
test "$RPGMRT_OBSERVE" = "$(cat .rpgmrt-observe-active)"
grep -A1 '"name": "RPGMrtObserve"' js/plugins.js | grep -q '"status": true'
printf '%s\n' '{"v":2,"tick":1,"playtime":67,"windows":[],"drawn":[],"src":[{"k":"show_text","t":"Synthetic dialogue"}]}' > rpgmrt-observe.jsonl
printf '{"v":1,"run":"%s","kind":"alert","message":"Synthetic modal text","scene":"Scene_Boot","path":"js/plugins/CoreEngine.js"}\n' "$RPGMRT_BOOT_RUN" >> rpgmrt-game-errors.jsonl
"#,
    );
    let copy = home.join("games/Fixture.english");
    for _ in 0..2 {
        let out = observe_command(&home, &game).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{stdout} {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(stdout.contains("collected 1 distinct strings"), "{stdout}");
        assert!(!stdout.contains("Synthetic modal text"), "{stdout}");
        assert!(copy.join("js/plugins/RPGMrtObserve.js").is_file());
        assert_eq!(observer_status(&copy), false);
        assert!(!copy.join(".rpgmrt-observe-active").exists());
        // Every new root entry must have a name recognised by shipped
        // builds. Plugin scripts go into the existing js directory.
        for entry in std::fs::read_dir(&copy).unwrap() {
            let name = entry.unwrap().file_name();
            let name = name.to_str().unwrap();
            assert!(
                game.join(name).exists()
                    || matches!(
                        name,
                        ".rpgmrt"
                            | ".rpgmrt-source"
                            | ".rpgmrt-copy.json"
                            | ".rpgmrt-play.lock"
                            | ".proton"
                            | "rpgmrt-diagnostic-text.json"
                            | "rpgmrt-observe.jsonl"
                            | "rpgmrt-game-errors.jsonl"
                            | "translator_launch.log"
                    )
                    || name.starts_with(".rpgmrt-stderr-"),
                "unrecognised file created by Observe: {name}"
            );
        }
    }
    let saved = std::process::Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .env("RPGMRT_HOME", &home)
        .args(["activity", "--show", "last", "--type", "gameplay"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&saved.stdout);
    assert!(saved.status.success(), "{:?}", saved.stderr);
    assert_eq!(
        text.matches("Synthetic modal text · Scene_Boot · js/plugins/CoreEngine.js")
            .count(),
        1,
        "{text}"
    );
    assert!(!game.join("js/plugins/RPGMrtObserve.js").exists());

    use std::os::unix::fs::MetadataExt;
    let lock = home.join("state/locks/observe/Fixture.english");
    let inode = std::fs::metadata(&lock).unwrap().ino();
    let legacy = copy.join(".rpgmrt-observe.lock");
    std::fs::write(&legacy, []).unwrap();
    let rebuilt = std::process::Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .env("RPGMRT_HOME", &home)
        .args(["inject", "--fresh", "--lang", "Japanese"])
        .arg(&game)
        .output()
        .unwrap();
    assert!(
        rebuilt.status.success(),
        "{} {}",
        String::from_utf8_lossy(&rebuilt.stdout),
        String::from_utf8_lossy(&rebuilt.stderr)
    );
    assert_eq!(std::fs::metadata(lock).unwrap().ino(), inode);
    assert!(!legacy.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn capture_lock_does_not_follow_a_link_to_the_original() {
    let (root, game, home) = observer_fixture("capture-linked-lock", "#!/bin/sh\nexit 0\n");
    let locks = home.join("state/locks");
    std::fs::create_dir_all(&locks).unwrap();
    std::os::unix::fs::symlink(&game, locks.join("observe")).unwrap();
    let out = observe_command(&home, &game).output().unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("refusing to write through a game link"),
        "{stderr}"
    );
    assert!(!game.join("Fixture.english").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(target_os = "linux")] // Uses the recording Proton shell harness.
fn ctrl_c_prints_summary_and_stops_capture_without_stopping_game() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let _serial = rpgt_test_support::serial::exclusive();

    let (root, game, home) = observer_fixture(
        "interrupt",
        r#"#!/bin/sh
set -eu
printf '%s\n' '{"v":2,"tick":1,"src":[{"k":"show_text","t":"Synthetic dialogue"}]}' > rpgmrt-observe.jsonl
for unused in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    if [ -f finish-game ]; then
        printf 'finished\n' > after-stop
        exit 0
    fi
    sleep 0.2
done
"#,
    );
    let cli = observe_command(&home, &game)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let copy = home.join("games/Fixture.english");
    let wait_for = |file: &str| {
        let until = Instant::now() + Duration::from_secs(2);
        while !copy.join(file).is_file() {
            assert!(Instant::now() < until, "{file} never appeared");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait_for(FEED_FILE);
    assert!(Command::new("kill")
        .args(["-INT", &cli.id().to_string()])
        .status()
        .unwrap()
        .success());
    let out = cli.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains("collected 1 distinct strings"),
        "{stdout}"
    );
    assert_eq!(observer_status(&copy), false);
    assert!(!copy.join(".rpgmrt-observe-active").exists());
    std::fs::write(copy.join("finish-game"), "").unwrap();
    wait_for("after-stop");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn capture_cleanup_waits_for_the_replacement_token_edit() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let _serial = rpgt_test_support::serial::exclusive();

    let (root, game, home) = observer_fixture(
        "capture-replacement",
        "#!/bin/sh\ntouch ready-to-stop\nfor n in $(seq 1 100); do [ ! -f finish-game ] || exit; sleep 0.05; done\n",
    );
    let copy = home.join("games/Fixture.english");
    let mut cli = observe_command(&home, &game)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !copy.join("ready-to-stop").exists() {
        assert!(
            Instant::now() < deadline,
            "the recording harness did not start"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let edit = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(home.join("state/locks/observe/Fixture.english"))
        .unwrap();
    edit.lock().unwrap();
    assert!(Command::new("kill")
        .args(["-INT", &cli.id().to_string()])
        .status()
        .unwrap()
        .success());
    // While a new launch owns the edit, the old collector may stop but it
    // cannot inspect its token and change the plugin list.
    let deadline = Instant::now() + Duration::from_millis(750);
    let mut early_exit = None;
    while Instant::now() < deadline {
        early_exit = cli.try_wait().unwrap();
        if early_exit.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let token = copy.join(".rpgmrt-observe-active");
    std::fs::write(&token, "replacement").unwrap();
    drop(edit);
    assert!(cli.wait().unwrap().success());
    std::fs::write(copy.join("finish-game"), "").unwrap();
    assert!(early_exit.is_none(), "cleanup ignored the edit lock");
    assert_eq!(std::fs::read_to_string(token).unwrap(), "replacement");
    assert_eq!(observer_status(&copy), true);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(target_os = "linux")] // Uses the recording Proton shell harness.
fn failed_spawn_rolls_back_observer_activation() {
    let (root, game, home) = observer_fixture("spawn-failed", "#!/missing-interpreter\n");
    let out = observe_command(&home, &game).output().unwrap();
    assert!(!out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!stdout.contains("/status"), "{stdout}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("could not start"));
    let copy = home.join("games/Fixture.english");
    assert!(!copy.join(".rpgmrt-observe-active").exists());
    assert_eq!(observer_status(&copy), false);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(target_os = "linux")] // Uses the recording Proton shell harness.
fn plain_launch_disables_a_legacy_enabled_observer() {
    let (root, game, home) = observer_fixture(
        "legacy",
        r#"#!/bin/sh
if [ -z "${RPGMRT_OBSERVE:-}" ]; then
    grep -A1 '"name": "RPGMrtObserve"' js/plugins.js | grep -q '"status": false' &&
        touch plain-launch-verified
fi
"#,
    );
    let out = observe_command(&home, &game).output().unwrap();
    assert!(out.status.success());
    let copy = home.join("games/Fixture.english");
    let list = copy.join("js/plugins.js");
    let raw = std::fs::read_to_string(&list).unwrap();
    std::fs::write(&list, raw.replace("\"status\": false", "\"status\": true")).unwrap();
    std::fs::write(copy.join(".rpgmrt-observe-active"), "stale").unwrap();

    let out = std::process::Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .env("RPGMRT_HOME", &home)
        .env("RPGMRT_OBSERVE", "stale")
        .arg("launch")
        .arg(&game)
        .arg("--proton")
        .arg(root.join("Proton-Harness"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(observer_status(&copy), false);
    assert!(!copy.join(".rpgmrt-observe-active").exists());
    assert!(copy.join("plain-launch-verified").is_file());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn observer_normalizes_openness_and_preserves_engine_exceptions() {
    assert!(PLUGIN_JS.contains("open: (w.openness || 0) / 255"));
    let wrapper = PLUGIN_JS
        .split_once("function instant(fn)")
        .unwrap()
        .1
        .split_once("function hookInstant")
        .unwrap()
        .0;
    assert_eq!(wrapper.matches("fn.apply(this, arguments)").count(), 1);
    assert!(wrapper.find("fn.apply").unwrap() < wrapper.find("try").unwrap());
}

#[test]
fn text_fit_inspector_host_is_fixed_to_loopback() {
    let plugin = include_str!("../../assets/TranslatorTextFit.js");
    assert!(plugin.contains("var _bhost = \"127.0.0.1\";"));
    assert!(!plugin.contains("inspectHost"));
}

#[test]
fn plugin_diagnostic_outputs_carry_their_format_stamp() {
    assert!(PLUGIN_JS.contains(
        r#""rpgmrt-observe-error.txt",
        "[v1] ""#
    ));
    assert!(PLUGIN_JS.contains(
        r#""rpgmrt-observe-diag.txt",
            "[v1] flush#""#
    ));
    assert!(PLUGIN_JS.contains(
        r#""rpgmrt-observe-boot.txt",
        "[v1] ready"#
    ));
    let text_fit = include_str!("../../assets/TranslatorTextFit.js");
    assert!(text_fit.contains(r#"_fs.writeFileSync(_ms, "[v1] opened"#));
    assert!(text_fit.contains(r#"_fs.writeFileSync(_ms, "[v1] failed:"#));
}

/// The observer plugin ships as source text and is evaluated by the game, so a
/// syntax error is invisible until the game fails to boot — and NW.js reports
/// that by simply never creating a window. Parsing it with a real ECMAScript
/// parser is the only check that cannot lie, and this machine has no node.
#[test]
fn plugin_parses_as_javascript() {
    use boa_ast::scope::Scope;
    use boa_interner::Interner;
    use boa_parser::{Parser, Source};

    let mut interner = Interner::new();
    let mut parser = Parser::new(Source::from_bytes(PLUGIN_JS));
    if let Err(e) = parser.parse_script(&Scope::default(), &mut interner) {
        // Debug prints the error position; Display alone does not.
        panic!("RPGMrtObserve.js does not parse: {e:?}");
    }
}

/// The capture points the old plugin lacked must be hooked by name: a typo in a
/// prototype path fails silently inside the game and the feed just comes back
/// empty, so the assertion has to live where a build will run it.
#[test]
fn plugin_hooks_the_engine_sources_of_text() {
    for hook in [
        "Game_Interpreter.prototype.executeCommand", // text as its command produced it
        "Window_BattleLog.prototype.addText",        // log lines that scroll away
        "Bitmap.prototype.clear",                    // so redrawn text counts again
        "pendingSrc.push",
        "pendingLog.push",
        "assemble(payload.drawn)", // per-glyph runs rejoined
    ] {
        assert!(
            PLUGIN_JS.contains(hook),
            "observer plugin no longer hooks {hook}"
        );
    }
}

/// The draw hook reads `_rpgmrtSeen` on any bitmap that has `_rpgmrtDrawn`, and
/// a bitmap tagged with only one of the two throws inside the hook's own
/// try/catch — which means the game plays perfectly and the feed is simply
/// empty. Nothing in a Rust test can see that, so the pairing is asserted here.
#[test]
fn draw_state_is_always_tagged_as_a_pair() {
    let js = PLUGIN_JS;
    assert!(
        js.contains("if (!this._rpgmrtSeen) this._rpgmrtSeen = Object.create(null);"),
        "the draw hook must create the dedup map before reading it"
    );
    // One more `_rpgmrtSeen` than `_rpgmrtDrawn`: the extra is the reset when a
    // bitmap is cleared, which has no pair to create.
    let drawn = js.matches("_rpgmrtDrawn = [];").count();
    let seen = js.matches("_rpgmrtSeen = Object.create(null);").count();
    assert!(drawn >= 3, "expected several tag sites, found {drawn}");
    assert_eq!(
        seen,
        drawn + 1,
        "every site that creates _rpgmrtDrawn must create _rpgmrtSeen beside it"
    );
}

#[test]
fn attributes_a_string_to_the_command_that_produced_it() {
    let body: Value = serde_json::from_str(
        r#"{"v":2,"tick":1,"src":[{"k":"script",
        "t":"\\c[27]テスト文字列が表示されました…！",
        "w":{"kind":"common_event","common":1,"map":1,"cmd":1,"code":355}}],
        "windows":[],"drawn":[],"log":[]}"#,
    )
    .unwrap();
    let seen = feed_strings(&body);
    assert_eq!(seen.len(), 1);
    let s = &seen[0];
    assert_eq!(s.kind, "script");
    // Escape codes survive: this is the string as the data file holds it, the
    // only form that can be put back into the game translated.
    assert!(s.text.starts_with("\\c[27]"), "{}", s.text);
    assert!(s.whence.contains("common_event 1"), "{}", s.whence);
    assert!(s.whence.contains("command 1"), "{}", s.whence);
    assert_eq!(
        s.file_hint.as_deref(),
        Some("data/CommonEvents.json → [1].list[1]")
    );
}

#[test]
fn file_hints_follow_the_ids_the_engine_reports() {
    // In these files the id is the index (a leading null holds slot 0), while
    // page numbers count from 1 and `pages` counts from 0.
    let map: Value =
        serde_json::from_str(r#"{"kind":"map","map":50,"event":3,"page":2,"cmd":7,"code":101}"#)
            .unwrap();
    assert_eq!(
        where_hint(&map).as_deref(),
        Some("data/Map050.json → events[3].pages[1].list[7]")
    );
    let battle: Value =
        serde_json::from_str(r#"{"kind":"battle_event","troop":4,"page":1,"cmd":2,"code":355}"#)
            .unwrap();
    assert_eq!(
        where_hint(&battle).as_deref(),
        Some("data/Troops.json → [4].pages[0].list[2]")
    );
    // A bare map has no more specific place to point at.
    let bare: Value = serde_json::from_str(r#"{"kind":"map","map":7}"#).unwrap();
    assert_eq!(where_hint(&bare).as_deref(), Some("data/Map007.json"));
}

#[test]
fn reads_battle_log_lines_and_assembled_runs() {
    let body: Value = serde_json::from_str(
        r#"{"v":2,"tick":1,"src":[],
            "log":["\\c[27]テスト文字列が表示されました…！"],
            "windows":[],
            "lines":[{"w":"Sprite_TestPopup","t":"テスト表示","x":120,"y":64,"s":28}],
            "drawn":[{"w":"Sprite_TestPopup","t":"テ","x":120,"y":64,"s":28}]}"#,
    )
    .unwrap();
    let seen = feed_strings(&body);
    let kinds: Vec<&str> = seen.iter().map(|s| s.kind.as_str()).collect();
    assert!(kinds.contains(&"battle_log"), "{kinds:?}");
    // `lines` wins over the per-glyph `drawn` it was assembled from, so one
    // line of screen text is one string and not twenty-four single characters.
    let drawn: Vec<&str> = seen
        .iter()
        .filter(|s| s.kind == "drawn")
        .map(|s| s.text.as_str())
        .collect();
    assert_eq!(drawn, vec!["テスト表示"]);
    assert!(
        seen.iter()
            .any(|s| s.whence.starts_with("Sprite_TestPopup at 120,64")),
        "{seen:?}"
    );
}

#[test]
fn ledger_keeps_text_that_flashed_by_and_flags_what_is_still_source() {
    let dir = tempdir("ledger");
    let c = Collector::with_languages(dir.clone(), "Japanese", "English").unwrap();
    let snapshot = r#"{"v":2,"tick":1,"playtime":6952,"src":[],"windows":[],"drawn":[],
        "log":["\\c[27]テスト文字列が表示されました…！","HP"]}
        "#
    .as_bytes();
    let fresh = c.record(snapshot).unwrap();
    // Both lines are recorded — "HP" is a string a player reads — but only the
    // one still written in the source language is announced as a problem.
    assert_eq!(fresh.len(), 2, "{fresh:?}");
    let flagged: Vec<&String> = fresh
        .iter()
        .filter(|f| f.contains("still source language"))
        .collect();
    assert_eq!(flagged.len(), 1, "{fresh:?}");
    assert!(flagged[0].contains("テスト文字列"), "{}", flagged[0]);
    assert!(flagged[0].contains("battle log"), "{}", flagged[0]);

    // The same line again is not news, and does not reprint.
    assert!(c.record(snapshot).unwrap().is_empty());

    // Translated text is not flagged, and neither is a decorative glyph.
    let more = r#"{"v":2,"tick":2,"src":[],"log":[],"drawn":[],
        "windows":[{"w":"Window_Message","text":"Sample translated text…","open":1}],
        "lines":[{"w":"Window_Status","t":"■","x":1,"y":1,"s":24}]}"#
        .as_bytes();
    assert_eq!(c.record(more).unwrap().len(), 1);
    let report = c.ledger.lock().unwrap().report();
    assert!(report.contains("テスト文字列"), "{report}");
    assert!(!report.contains("sample translated"), "{report}");
    assert!(
        !report.contains("■"),
        "glyph noise must not reach the report"
    );
    let jsonl = c.ledger.lock().unwrap().jsonl();
    assert_eq!(jsonl.lines().count(), 3, "{jsonl}");
    assert!(jsonl.contains("\"first_playtime\":6952"), "{jsonl}");
    assert!(
        jsonl.contains("\"seen\":2"),
        "the repeat was counted, not duplicated"
    );

    // /status tells the truth about what is still outstanding.
    let status: Value = serde_json::from_str(&c.status_json()).unwrap();
    assert_eq!(status["strings"], 3);
    assert_eq!(status["untranslated"], 1);
}

#[test]
fn a_report_for_a_clean_language_says_so() {
    let dir = tempdir("clean");
    let c = Collector::with_languages(dir.clone(), "Japanese", "English").unwrap();
    c.record(
        r#"{"v":2,"tick":1,"src":[],"log":[],"drawn":[],
        "windows":[{"w":"Window_Message","text":"Sample translated text","open":1}]}"#
            .as_bytes(),
    )
    .unwrap();
    let report = c.ledger.lock().unwrap().report();
    assert!(report.contains("none"), "{report}");
}

#[test]
#[cfg(target_os = "linux")] // Uses the recording Proton shell harness.
fn observe_installs_and_runs_only_in_the_selected_target() {
    let (root, game, home) = observer_fixture(
        "target",
        r#"#!/bin/sh
set -eu
test "$RPGMRT_OBSERVE" = "$(cat .rpgmrt-observe-active)"
printf '%s\n' "$STEAM_COMPAT_DATA_PATH" > observed-prefix
printf '%s\n' '{"v":2,"tick":1,"src":[{"k":"show_text","t":"Synthetic dialogue"}]}' > rpgmrt-observe.jsonl
"#,
    );
    let english = home.join("games/Fixture.english");
    let spanish = home.join("games/Fixture.spanish");
    let out = observe_command(&home, &game)
        .args(["--target", "Español"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("collected 1 distinct strings"));
    assert_eq!(observer_status(&spanish), false);
    assert_eq!(
        std::fs::read_to_string(spanish.join("observed-prefix"))
            .unwrap()
            .trim(),
        spanish.join(".proton").to_str().unwrap()
    );
    assert!(!english.exists());

    let out = observe_command(&home, &game).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(observer_status(&english), false);
    assert_eq!(
        std::fs::read_to_string(english.join("observed-prefix"))
            .unwrap()
            .trim(),
        english.join(".proton").to_str().unwrap()
    );
    assert!(!game.join("observed-prefix").exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(target_os = "linux")] // Uses the recording Proton shell harness.
fn coverage_history_judges_distinct_text_and_exports_only_on_request() {
    let (root, game, home) = observer_fixture(
        "coverage-history",
        r#"#!/bin/sh
set -eu
cat >rpgmrt-observe.jsonl <<'JSON'
{"v":2,"tick":1,"window_title":{"route":"window-title","t":"The English title stays for this edition."},"visible":[{"route":"dom","cls":"Title","window":"dom","t":"The window needs to close before midnight."}],"src":[{"k":"show_text","t":"The guard is waiting behind the door.","w":{"map":1,"event":1,"page":1,"cmd":0}}],"log":["The guard is waiting behind the door.","The guard is waiting behind the door.","Anna Bell","16","HP"],"lines":[{"w":"Window_Notice","t":"We should wait here until the rain finally stops."},{"w":"Window_Command","t":"Ready"}]}
JSON
"#,
    );
    let cfg = home.join("config.json");
    let mut settings: Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
    settings["source_language"] = "English".into();
    settings["target_language"] = "Spanish".into();
    std::fs::write(&cfg, settings.to_string()).unwrap();
    std::fs::write(
        game.join("data/System.json"),
        r#"{"gameTitle":"The lights go out at midnight."}"#,
    )
    .unwrap();
    std::fs::write(
        game.join("data/Map001.json"),
        r#"{"events":[null,{"pages":[{"list":[{"code":401,"parameters":["The guard is waiting behind the door."]}]}]}]}"#,
    ).unwrap();
    let cache_dir = home.join("cache");
    std::fs::create_dir(&cache_dir).unwrap();
    let cache = serde_json::json!({
        "$version": 2,
        rpgt::rpgmaker::text_key("Preparations are complete."): {
            "t": "Ready", "meta": {"pass":"manual","reviewed":true}
        },
        rpgt::rpgmaker::text_key("The lights go out at midnight."): {
            "t": "The English title stays for this edition.", "meta": {"pass":"manual","reviewed":true}
        },
    });
    std::fs::write(cache_dir.join("english_spanish.json"), cache.to_string()).unwrap();

    for _ in 0..2 {
        let run = observe_command(&home, &game).output().unwrap();
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(
            stdout.contains("33.3% of on-screen text translated (1 of 3 judged)"),
            "{stdout}"
        );
    }
    let game_data = std::fs::read_dir(home.join("observe/coverage"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let pair = game_data.join("english_spanish.json");
    let count = std::fs::read_dir(&pair)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_name().to_string_lossy().starts_with("session-")
                && entry.path().extension().is_some_and(|ext| ext == "json")
        })
        .count();
    assert_eq!(count, 2);
    let queue: Value =
        serde_json::from_slice(&std::fs::read(pair.join("queue.json")).unwrap()).unwrap();
    let pending: std::collections::BTreeSet<_> = [
        "The guard is waiting behind the door.",
        "We should wait here until the rain finally stops.",
    ]
    .into_iter()
    .map(rpgt::rpgmaker::text_key)
    .collect();
    assert_eq!(queue["pending"], serde_json::json!(pending));

    let coverage = |extra: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .env("RPGMRT_HOME", &home)
            .arg("coverage")
            .arg(&game)
            .args(extra)
            .output()
            .unwrap()
    };
    let run = coverage(&[]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let report = String::from_utf8(run.stdout).unwrap();
    assert!(report.contains("Window_Notice") && report.contains("until the rain"));
    assert!(report.contains("[window-title] The window needs to close before midnight."));
    assert!(!report.contains("The English title stays for this edition."));
    assert!(!report.contains("The guard"));
    assert!(!pair.join("untranslated.txt").exists());
    let saved = root.join("coverage.txt");
    let args = ["--save", saved.to_str().unwrap()];
    assert!(coverage(&args).status.success());
    assert_eq!(std::fs::read_to_string(&saved).unwrap(), report);
    assert!(!coverage(&args).status.success());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(target_os = "linux")] // Uses the recording Proton shell harness.
fn learn_scopes_display_sink_evidence_and_demotes_on_counterexample() {
    let (root, game, home) = observer_fixture(
        "learn",
        r#"#!/bin/sh
set -eu
if test -f "$RPGMRT_HOME/demote"; then
  printf '%s\n' '{"v":2,"tick":3,"scripts":[{"map":1,"event":1,"page":1,"cmd":0}]}' >rpgmrt-observe.jsonl
else
  cat >rpgmrt-observe.jsonl <<'JSON'
{"v":2,"tick":1,"scripts":[{"map":1,"event":1,"page":1,"cmd":0}],"lines":[{"t":"The watchman waits by the gate."}]}
JSON
  cat "$RPGMRT_HOME/glyph-frame.json" >>rpgmrt-observe.jsonl
fi
"#,
    );
    let glyphs = "The lantern is burning brightly."
        .chars()
        .enumerate()
        .map(|(i, t)| {
            serde_json::json!({
                "w":"Window_Message","b":0,"t":t.to_string(),"x":i*10,"y":0,"s":20
            })
        })
        .collect::<Vec<_>>();
    let frame = serde_json::json!({
        "v":2,"tick":2,"scripts":[{"map":1,"event":1,"page":1,"cmd":1}],"drawn":glyphs
    });
    std::fs::write(home.join("glyph-frame.json"), format!("{frame}\n")).unwrap();
    std::fs::write(
        game.join("data/Map001.json"),
        r#"{"events":[null,{"pages":[{"list":[
        {"code":355,"parameters":["Fixture.popup('The watchman waits by the gate.');"]},
        {"code":355,"parameters":["Fixture.popup('The lantern is burning brightly.');"]},
        {"code":355,"parameters":["Fixture.popup('This unseen argument must stay unchanged.');"]},
        {"code":355,"parameters":["$gameVariables.setValue(1, 'This token is a lookup key.');"]}
    ]}]}]}"#,
    )
    .unwrap();
    let learn = || {
        let out = observe_command(&home, &game)
            .arg("--learn")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let scan = || {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .env("RPGMRT_HOME", &home)
            .arg("literals")
            .arg(&game)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(
        learn()
            .matches("Learned display sink fixture.popup")
            .count(),
        2
    );
    let policy = std::fs::read_dir(home.join("observe/coverage"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("rpgmrt-text-policy.json");
    let body = std::fs::read_to_string(&policy).unwrap();
    assert!(
        body.contains("events[1].pages[0].list[0].parameters[0]"),
        "{body}"
    );
    assert!(!body.contains("The watchman") && !game.join("rpgmrt-text-policy.json").exists());
    let scanned = scan();
    assert!(
        scanned.contains("The watchman") && scanned.contains("The lantern"),
        "{scanned}"
    );
    std::fs::write(home.join("demote"), "").unwrap();
    assert_eq!(
        learn()
            .matches("Demoted learned sink fixture.popup")
            .count(),
        2
    );
    let policy: Value = serde_json::from_slice(&std::fs::read(&policy).unwrap()).unwrap();
    assert!(policy["learned_literals"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["decision"] == "never"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_script_sighting_uses_the_range_of_the_whole_command() {
    let where_ =
        serde_json::json!({"kind":"common_event","common":2,"cmd":4,"cmd_end":6,"code":355});
    assert_eq!(
        rpgt::observe::where_text(&where_),
        "common_event 2 · command 4..=6 · code 355"
    );
    assert_eq!(
        rpgt::observe::where_hint(&where_).as_deref(),
        Some("data/CommonEvents.json → [2].list[4..=6]")
    );
    let old_snapshot = serde_json::json!({"kind":"common_event","common":2,"cmd":4,"code":355});
    assert_eq!(
        rpgt::observe::where_hint(&old_snapshot).as_deref(),
        Some("data/CommonEvents.json → [2].list[4]")
    );
}

#[test]
#[cfg(target_os = "linux")] // Uses the recording Proton shell harness.
fn learn_comment_tags_requires_synchronous_draws_and_unchanged_locations() {
    let (root, game, home) = observer_fixture(
        "learn-comments",
        r#"#!/bin/sh
set -eu
cp "$RPGMRT_HOME/comment-feed.jsonl" rpgmrt-observe.jsonl
"#,
    );
    let first = "Wait for the watchman.";
    let second = "Keep the lantern burning.";
    let unseen = "This text is never drawn.";
    let duplicate = "Check the cellar.";
    let tag = |text: &str| format!("<Choice Help: {text}>");
    let source = |lines: &[&str]| rpgt::rpgmaker::text_key(&serde_json::json!(lines).to_string());
    let event = serde_json::json!({"events":[null,{"pages":[{"list":[
        {"code":108,"parameters":["TODO: The guard page needs work."]},
        {"code":408,"parameters":[tag(first)]},
        {"code":108,"parameters":[tag(second)]},
        {"code":108,"parameters":[tag(unseen)]},
        {"code":108,"parameters":[tag(duplicate)]},
        {"code":408,"parameters":[duplicate]}
    ]}]}]});
    let map = game.join("data/Map001.json");
    std::fs::write(&map, event.to_string()).unwrap();
    let observation = |cmd, source: &str, draw| serde_json::json!({"map":1,"event":1,"page":1,"cmd":cmd,"source":source,"draws":[draw]});
    let feed = serde_json::json!({
        "v":2,
        "comments":[
            observation(0, &source(&["TODO: The guard page needs work.", &tag(first)]), first),
            observation(2, &source(&[&tag(second)]), second),
            observation(3, "old unrelated block", unseen),
            observation(4, &source(&[&tag(duplicate), duplicate]), duplicate)
        ],
        "lines":[{"t":unseen}]
    });
    std::fs::write(home.join("comment-feed.jsonl"), format!("{feed}\n")).unwrap();
    let learned = observe_command(&home, &game)
        .arg("--learn")
        .output()
        .unwrap();
    assert!(
        learned.status.success(),
        "{}",
        String::from_utf8_lossy(&learned.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&learned.stdout)
            .matches("Learned display sink comment-tag:Choice Help")
            .count(),
        2
    );
    let scan = || {
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .env("RPGMRT_HOME", &home)
            .arg("scan")
            .arg(&game)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    assert!(scan().contains("2 total, 2 unique"));
    let mut updated = event;
    updated["events"][1]["pages"][0]["list"][0]["parameters"][0] = "Changed note.".into();
    std::fs::write(&map, updated.to_string()).unwrap();
    assert!(scan().contains("1 total, 1 unique"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn observer_captures_only_draws_inside_the_comment_command() {
    let dir = tempdir("comment-draw-hook");
    std::fs::write(dir.join(".rpgmrt-observe-active"), "fixture").unwrap();
    let script = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const crypto = require('node:crypto');
const vm = require('node:vm');
global.PluginManager = { parameters: () => ({}) };
global.SceneManager = { _scene: { children: [] } };
global.setInterval = () => 0;
const initializers = [];
global.setTimeout = fn => initializers.push(fn);
global.Bitmap = function () {};
Bitmap.prototype.drawText = function () {};
const bitmap = new Bitmap();
const drawn = "Follow the lantern.";
const first = 'TODO: adjust the weather.';
const second = '<Choice Help: ' + drawn + '>';
global.Game_Interpreter = function () {
    this._index = 0;
    this._eventInfo = { mapId: 7, eventId: 3, page: 2 };
    this._list = [
        { code: 108, parameters: [first] },
        { code: 408, parameters: [second] }
    ];
};
Game_Interpreter.prototype.currentCommand = function () {
    return this._list[this._index];
};
Game_Interpreter.prototype.executeCommand = function () {
    bitmap.fontSize = 20;
    Array.from(drawn).forEach((glyph, i) => bitmap.drawText(glyph, i * 11, 0));
    ++this._index;
    return true;
};
global.require = require;
vm.runInThisContext(fs.readFileSync(process.argv[1], 'utf8'));
initializers.forEach(fn => fn());
const interpreter = new Game_Interpreter();
bitmap.drawText('An unrelated draw before.');
assert.equal(interpreter.executeCommand(), true);
bitmap.drawText('An unrelated draw after.');
RPGMrtObserve.flush(true);
const snapshot = JSON.parse(fs.readFileSync('rpgmrt-observe.jsonl', 'utf8'));
assert.equal(snapshot.comments.length, 1);
const [comment] = snapshot.comments;
assert.deepEqual(comment.draws, [drawn]);
assert.equal(comment.map, 7);
assert.equal(comment.event, 3);
assert.equal(comment.page, 2);
assert.equal(comment.cmd, 0);
assert.equal(comment.source, crypto.createHash('sha256').update(JSON.stringify([first, second])).digest('hex'));
assert.equal(JSON.stringify(snapshot).includes(first), false);
"#;
    let output = std::process::Command::new("node")
        .args(["-e", script])
        .arg(stage_observer(&dir))
        .env("RPGMRT_OBSERVE", "fixture")
        .current_dir(&dir)
        .output()
        .expect("run Node.js observer fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn mv_and_mz_draw_routes_reach_the_monitor_and_backstop() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/observe_routes.js");
    let output = std::process::Command::new("node")
        .arg(fixture)
        .output()
        .expect("run Node.js screen capture fixtures");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn f8_requests_current_visible_lines_only_while_monitoring() {
    let dir = tempdir("observe-f8");
    std::fs::write(dir.join(".rpgmrt-observe-active"), "fixture").unwrap();
    let script = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
global.PluginManager = { parameters: () => ({}) };
global.setInterval = () => 0;
global.setTimeout = fn => fn();
global.Bitmap = function () {};
const paints = [];
Bitmap.prototype.drawText = function (text) { paints.push(text); };
Bitmap.prototype.clear = function () {};
class Window_Menu {
    constructor() {
        this.visible = true;
        this.openness = 255;
        this.contents = new Bitmap();
    }
}
const menu = new Window_Menu();
menu.commandName = () => 'Stale menu label';
menu.maxItems = () => 1;
const closed = new Window_Menu();
closed.openness = 0;
const hidden = new Window_Menu();
const staging = new Bitmap();
const sprite = new Bitmap();
class Window_Message extends Window_Menu {}
const message = new Window_Message();
message._textState = {text: 'Rendered message'};
global.$gameMessage = {_texts: ['Undrawn source message']};
global.SceneManager = { _scene: { children: [
    menu, closed, message, {visible: false, children: [hidden]}, {bitmap: sprite}
] } };
// The F8 "Improve text on screen" key is gone: no key handler.
let listeners = 0;
global.document = {
    addEventListener() { listeners++; },
    removeEventListener() {}
};
global.require = require;
const legacyBuiltins = [[Array.prototype, 'find'], [Array, 'from'], [Object, 'values'], [Object, 'assign']];
const nativeBuiltins = legacyBuiltins.map(([owner, name]) => owner[name]);
legacyBuiltins.forEach(([owner, name]) => { owner[name] = undefined; });
vm.runInThisContext(fs.readFileSync(process.argv[1], 'utf8'));
menu.contents.drawText('Earlier display', 0, 0);
global.window = {__tfitStats: {geometry: true}};
message.contents.drawText('R', 0, 0);
closed.contents.drawText('Hidden display', 0, 0);
const label = () => ({
    t: 'Synthetic label', x: 4, y: 12, box: [200, 24], size: 20, overflow: {cell: 0}
});
RPGMrtObserve.recordOverflow(menu.contents, label(), 140);
RPGMrtObserve.recordOverflow(menu.contents, label(), 140);
RPGMrtObserve.recordCompanion(menu.contents, 12, 180, 130);
RPGMrtObserve.recordOverflow(closed.contents, {...label(), overflow: {width: 15}});
RPGMrtObserve.recordOverflow(hidden.contents, {...label(), overflow: {width: 15}});
RPGMrtObserve.recordOverflow(staging, {...label(), overflow: {width: 15}});
RPGMrtObserve.recordOverflow(menu.contents, {...label(), x: 50, overflow: {width: 15}});
menu.contents.clear();
RPGMrtObserve.recordOverflow(menu.contents, label(), 140);
RPGMrtObserve.recordOverflow(menu.contents, label(), 140);
RPGMrtObserve.recordCompanion(menu.contents, 12, 180, 130);
RPGMrtObserve.recordOverflow(sprite, {...label(), overflow: {width: 15}});
RPGMrtObserve.drawWrappedLabel(sprite, 'Synthetic wrapped label', () => {
    sprite.drawText('Synthetic', 0, 0);
    sprite.drawText('wrapped label', 0, 14);
});
assert.deepEqual(paints.slice(-2), ['Synthetic', 'wrapped label']);
RPGMrtObserve.flush(true);
menu.contents.clear();
menu.contents.drawText('Current display', 0, 0);
RPGMrtObserve.flush(true);
fs.unlinkSync('.rpgmrt-observe-active');
RPGMrtObserve.flush(true);
legacyBuiltins.forEach(([owner, name], index) => { owner[name] = nativeBuiltins[index]; });
const snapshots = fs.readFileSync('rpgmrt-observe.jsonl', 'utf8').trim().split('\n').map(JSON.parse);
assert.equal(snapshots.length, 2);
assert.equal(listeners, 0);
assert.ok(snapshots.every(snapshot => snapshot.improve === undefined));
assert.deepEqual(snapshots[1].visible, [
    {t:'Current display', window:'menu', cls:'Window_Menu', raster:true, route:'bitmap'},
    {t:'Rendered message', window:'message window', cls:'Window_Message', route:'bitmap'}
]);
assert.equal(snapshots[1].rendered_windows, true);
assert.ok(!snapshots[0].drawn.some(row => row.t === 'Hidden display'));
assert.ok(snapshots[0].drawn.some(row => row.t === 'Synthetic wrapped label'));
assert.ok(!snapshots[0].drawn.some(row => row.t === 'Synthetic' || row.t === 'wrapped label'));
assert.deepEqual(snapshots[0].overflow, [{
    ...label(), overflow: {cell: 14}, count: 1, window: 'Window_Menu'
}, {
    ...label(), overflow: {width: 15}, count: 1, window: 'Object'
}]);
assert.deepEqual(snapshots[1].overflow, []);
"#;
    let output = std::process::Command::new("node")
        .args(["-e", script])
        .arg(stage_observer(&dir))
        .env("RPGMRT_OBSERVE", "fixture")
        .current_dir(&dir)
        .output()
        .expect("run Node.js observer fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_marker_run_stays_one_line_in_the_monitor() {
    let dir = tempdir("observe-marker-run");
    std::fs::write(dir.join(".rpgmrt-observe-active"), "fixture").unwrap();
    let script = r#"
const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
global.PluginManager = { parameters: () => ({}) };
global.setInterval = () => 0;
global.setTimeout = fn => fn();
global.Bitmap = function () { this.fontSize = 23; };
Bitmap.prototype.drawText = function () {};
Bitmap.prototype.clear = function () {};
class Window_Message {
    constructor() { this.contents = new Bitmap(); this.openness = 255; this.visible = true; }
}
const message = new Window_Message();
global.$gameMessage = { _texts: [] };
global.SceneManager = { _scene: { children: [message] } };
global.require = require;
vm.runInThisContext(fs.readFileSync(process.argv[1], 'utf8'));
// A proportional font advances a marker's wide glyphs further apart than the
// observer's step for its font size. Cutting the answer in half there leaves
// two lines of text that no data file holds.
const answer = "\u27e6EN\u27e7ABCDEFGHIJKL";
let x = 168;
Array.from(answer).forEach(function (glyph) {
    message.contents.drawText(glyph, x, 0);
    x += 34;
});
RPGMrtObserve.flush(true);
const snapshot = JSON.parse(fs.readFileSync('rpgmrt-observe.jsonl', 'utf8'));
const visible = snapshot.visible
    .filter(row => row.cls === 'Window_Message')
    .map(row => row.t);
assert.deepEqual(visible, [answer]);
"#;
    let output = std::process::Command::new("node")
        .args(["-e", script])
        .arg(stage_observer(&dir))
        .env("RPGMRT_OBSERVE", "fixture")
        .current_dir(&dir)
        .output()
        .expect("run Node.js marker-run fixture");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rendered_window_feeds_do_not_count_undrawn_state() {
    let mut ledger = Ledger::new("English", "Spanish");
    ledger.note(&serde_json::json!({
        "v": 2,
        "rendered_windows": true,
        "src": [{"k": "show_text", "t": "This source line was never painted"}],
        "log": ["This battle text was never painted"],
        "windows": [{"w": "Window_MenuCommand", "items": ["This entry was never painted"]}],
        "visible": [{
            "t": "The menu actually shows this",
            "window": "menu",
            "cls": "Window_MenuCommand"
        }]
    }));
    let entries = ledger.recent(10);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0, "The menu actually shows this");
    assert_eq!(entries[0].1.whence, "Window_MenuCommand");
}

#[test]
fn old_message_bitmaps_join_glyphs_across_snapshots() {
    let mut ledger = Ledger::new("Japanese", "English");
    let draw = |x, glyph| {
        serde_json::json!({
            "v":2,"scene":"Scene_Map","drawn":[{"w":"Window_Message", "b":0, "x":x,"y":0,"s":20,"t":glyph}]
        })
    };
    for (x, glyph) in [(0, "灯"), (20, "台"), (40, "の"), (60, "扉")] {
        ledger.note(&draw(x, glyph));
    }
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger.recent(1)[0].0, "灯台の扉");
}

#[test]
fn growing_log_draws_leave_only_the_longest_sighting() {
    let mut ledger = Ledger::new("Japanese", "English");
    for text in ["Ada", "Adaの", "Adaの灯", "Adaの灯台が見えた"] {
        let draw =
            serde_json::json!({"w":"Window_Log","bitmap":7,"b":2,"x":5,"y":12,"s":20,"t":text});
        ledger.note(&serde_json::json!({"v":2, "drawn":[draw], "lines":[draw]}));
    }
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger.recent(1)[0].0, "Adaの灯台が見えた");
    assert_eq!(ledger.untranslated_count(), 1);
    assert!(!ledger.report().contains("[drawn] Adaの灯\n"));
    assert_eq!(ledger.jsonl().lines().count(), 1);
}
