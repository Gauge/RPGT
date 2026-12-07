//! End-to-end launch: a harness stands in for Proton and records the exact
//! argv, environment and working directory the game would be started with, so
//! the Proton contract (STEAM_COMPAT_*, `run <exe>`, cwd, detached, logged) is
//! verified without opening a game window.

#[cfg(target_os = "linux")]
use anyhow::{ensure, Context};
use rpgt_test_support::serial;
use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::Command;
#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A fake Proton install whose `proton` script dumps its invocation as JSON.
#[cfg(target_os = "linux")] // Requires the recording Proton harness or Linux discovery.
fn harness_proton(dir: &Path, record: &Path) -> std::path::PathBuf {
    let install = dir.join("Proton-Harness");
    write(
        &install.join("proton"),
        &format!(
            r#"#!/usr/bin/env python3
import json, os, sys
json.dump({{"argv": sys.argv[1:], "cwd": os.getcwd(),
            "compat_data": os.environ.get("STEAM_COMPAT_DATA_PATH"),
            "steam_runtime": os.environ.get("STEAM_RUNTIME"),
            "client": os.environ.get("STEAM_COMPAT_CLIENT_INSTALL_PATH"),
            "libs": os.environ.get("STEAM_COMPAT_LIBRARY_PATHS"),
            "audio": {{key: os.environ.get(key) for key in (
                "PULSE_SERVER", "PIPEWIRE_REMOTE", "ALSA_CONFIG_PATH", "WINEDLLOVERRIDES"
            )}}}},
          open({record:?}, "w"))
print("harness proton ok")
"#
        ),
    );
    fs::set_permissions(install.join("proton"), fs::Permissions::from_mode(0o755)).unwrap();
    install
}

#[cfg(target_os = "linux")] // Requires the recording Proton harness or Linux discovery.
fn wait_for_harness(record: &Path, copy: &Path) -> (serde_json::Value, String) {
    let log_path = copy.join("translator_launch.log");
    // The CLI returns after spawning the detached harness. Wait until its
    // record is complete and its stdout has been written to the launch log.
    let deadline = Instant::now() + Duration::from_secs(10);
    let read_output = || -> anyhow::Result<_> {
        let raw = fs::read(record)
            .with_context(|| format!("waiting for harness record {}", record.display()))?;
        let invocation = serde_json::from_slice(&raw)
            .with_context(|| format!("waiting for complete JSON in {}", record.display()))?;
        let log = fs::read_to_string(&log_path)
            .with_context(|| format!("waiting for launch log {}", log_path.display()))?;
        ensure!(
            log.lines().any(|line| line == "harness proton ok"),
            "waiting for 'harness proton ok' in {}",
            log_path.display()
        );
        Ok((invocation, log))
    };
    loop {
        match read_output() {
            Ok(output) => return output,
            Err(error) if Instant::now() >= deadline => {
                panic!("Proton harness did not finish within 10 s: {error:#}");
            }
            Err(_) => thread::sleep(Duration::from_millis(10)),
        }
    }
}

/// A working copy the way `inject` leaves one: the game's tree, and the marker
/// that names the game it was made from. That marker — not a folder-name suffix —
/// is what tells `launch` this folder is already a copy and can be started as it
/// stands.
#[cfg(target_os = "linux")] // Requires the recording Proton harness or Linux discovery.
fn game_copy(tmp: &Path) -> std::path::PathBuf {
    let wd = tmp.join("home/games/ExampleGame");
    write(&wd.join(".rpgmrt-source"), "/games/ExampleGame\n");
    write(
        &wd.join("ExampleGame.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    write(
        &wd.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    write(&wd.join("package.json"), "{}");
    wd
}

#[test]
#[cfg(target_os = "linux")]
fn observe_leaves_the_active_copy_feed_when_play_reservation_is_denied() {
    let _serial = serial::exclusive();
    let tmp = std::env::temp_dir().join(format!("rpgt-observe-reservation-{}", std::process::id()));
    let wd = game_copy(&tmp);
    let original = tmp.join("original");
    write(&original.join("js/rmmz_core.js"), "// core");
    write(&original.join("js/plugins.js"), "var $plugins = [];\n");
    write(&original.join("data/System.json"), "{}");
    write(&original.join("index.html"), "<html></html>");
    write(
        &wd.join(".rpgmrt-source"),
        &serde_json::json!({"version": 1, "original": original.canonicalize().unwrap(), "target": "en"}).to_string(),
    );
    let home = tmp.join("home");
    let record = tmp.join("proton.json");
    let proton = harness_proton(&tmp, &record);
    write(
        &home.join("config.json"),
        &serde_json::json!({"proton": proton}).to_string(),
    );
    for (name, bytes) in [
        ("rpgmrt-observe.jsonl", "earlier feed"),
        ("rpgmrt-observe-diag.txt", "earlier diagnostics"),
        (".rpgmrt-observe-active", "earlier monitor token"),
    ] {
        write(&wd.join(name), bytes);
    }
    let lease = fs::File::create(wd.join(".rpgmrt-play.lock")).unwrap();
    lease.try_lock().unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(["observe", wd.to_str().unwrap()])
        .env("RPGMRT_HOME", &home)
        .output()
        .unwrap();
    assert!(!result.status.success());
    let text = String::from_utf8_lossy(&result.stderr);
    assert!(
        text.contains("could not reserve this working copy for Play"),
        "{text}"
    );
    for (name, bytes) in [
        ("rpgmrt-observe.jsonl", "earlier feed"),
        ("rpgmrt-observe-diag.txt", "earlier diagnostics"),
        (".rpgmrt-observe-active", "earlier monitor token"),
    ] {
        assert_eq!(fs::read_to_string(wd.join(name)).unwrap(), bytes);
    }
    assert!(!record.exists());
    drop(lease);
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
#[cfg(target_os = "linux")] // Requires the recording Proton harness or Linux discovery.
fn launch_invokes_proton_the_way_steam_does() {
    let _serial = serial::exclusive();
    let tmp = std::env::temp_dir().join(format!("rpgt-launch-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let wd = game_copy(&tmp);
    let record = tmp.join("record.json");
    let proton = harness_proton(&tmp, &record);
    let home = tmp.join("home");
    fs::create_dir_all(&home).unwrap();
    write(&home.join("config.json"), r#"{"trace_api":true}"#);

    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args([
            "launch",
            wd.to_str().unwrap(),
            "--proton",
            proton.to_str().unwrap(),
        ])
        .env("RPGMRT_HOME", &home)
        .output()
        .expect("run rpgt");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    // Two programs: RPG Maker's player name, Game.exe, comes first
    // (docs/platforms.md, "Choosing the game's executable").
    assert!(text.contains("Launched Game.exe"), "{text}");

    let (rec, log) = wait_for_harness(&record, &wd);

    // argv: `proton run <exe>` — the switch Steam itself uses
    assert_eq!(
        rec["argv"],
        serde_json::json!(["run", wd.canonicalize().unwrap().join("Game.exe")])
    );
    // cwd: the working copy, so the game finds its own data/ folder
    assert_eq!(
        rec["cwd"].as_str().unwrap(),
        wd.canonicalize().unwrap().to_string_lossy()
    );
    // a private prefix inside the copy: saves never touch the original
    assert_eq!(
        rec["compat_data"],
        serde_json::json!(wd.join(".proton").to_string_lossy().to_string())
    );
    assert!(wd.join(".proton").is_dir(), "prefix was not created");
    assert_eq!(rec["steam_runtime"], serde_json::json!("0"));
    assert!(rec["client"].is_string());
    assert!(rec["libs"].is_string());

    // the harness' stdout landed in the game log next to the copy
    assert!(log.contains("harness proton ok"), "{log}");
    assert!(
        log.lines().any(
            |line| line.starts_with("===== launch: Game.exe with Proton-Harness")
                && line.ends_with("[v1] =====")
        ),
        "{log}"
    );

    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn launch_rejects_a_proton_prefix_link() {
    let _serial = serial::exclusive();
    let root = std::env::temp_dir().join(format!("rpgt-launch-prefix-{}", std::process::id()));
    let copy = game_copy(&root);
    let other_prefix = root.join("another Wine prefix");
    write(&other_prefix.join("fixture-save"), "keep this save");
    fs::create_dir(copy.join(".proton")).unwrap();
    std::os::unix::fs::symlink(&other_prefix, copy.join(".proton/pfx")).unwrap();
    let record = root.join("record.json");
    let proton = harness_proton(&root, &record);

    let output = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(["launch", "--proton"])
        .arg(proton)
        .arg(&copy)
        .env("RPGMRT_HOME", root.join("home"))
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        error.contains("refusing to write through a game link"),
        "{error}"
    );
    assert!(error.contains(".proton/pfx"), "{error}");
    assert!(!record.exists(), "Proton started with a redirected prefix");
    assert_eq!(
        fs::read_to_string(other_prefix.join("fixture-save")).unwrap(),
        "keep this save"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn boot_check_mutes_nwjs_and_wine_without_changing_play_audio() {
    let _serial = serial::exclusive();
    let temp = std::env::temp_dir().join(format!("rpgt-launch-audio-{}", std::process::id()));
    fs::create_dir(&temp).unwrap();
    let root = temp.as_path();
    let copy = game_copy(root);
    write(
        &copy.join("package.json"),
        r#"{"name":"fixture","main":"index.html"}"#,
    );
    write(&root.join("home/config.json"), r#"{"trace_api":true}"#);
    let bin = "fixture tools é";
    let gamescope = root.join(bin).join("gamescope");
    write(
        &gamescope,
        "#!/bin/sh\nwhile test \"$1\" != --; do shift; done\nshift\nexec \"$@\"\n",
    );
    fs::set_permissions(&gamescope, fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = vec![std::path::PathBuf::from(bin)];
    path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let inherited = [
        ("PULSE_SERVER", "unix:/fixture/pulse"),
        ("PIPEWIRE_REMOTE", "fixture-remote"),
        ("ALSA_CONFIG_PATH", "/fixture/alsa.conf"),
        ("WINEDLLOVERRIDES", "*WinePulse.drv,foo=b;bar=n;winealsa=b"),
    ];
    for check in [false, true] {
        let run = root.join(if check { "check" } else { "play" });
        let record = run.join("record.json");
        let proton = harness_proton(&run, &record);
        let mut command = Command::new(env!("CARGO_BIN_EXE_rpgt"));
        command
            .current_dir(root)
            .arg("launch")
            .arg("--gamescope")
            .arg(&copy)
            .arg("--proton")
            .arg(proton)
            .env("PATH", std::env::join_paths(&path).unwrap())
            .env("RPGMRT_HOME", root.join("home"))
            .envs(inherited);
        if check {
            command.args(["--check", "--seconds", "0"]);
        }
        let output = command.output().unwrap();
        // The recording executable exits without reaching a playable scene.
        assert_eq!(output.status.success(), !check, "{:?}", output);
        let (record, _) = wait_for_harness(&record, &copy);
        assert_eq!(
            record["argv"]
                .as_array()
                .unwrap()
                .iter()
                .any(|arg| arg == "--mute-audio"),
            check
        );
        let expected = if check {
            [
                "unix:/dev/null",
                "/dev/null",
                "/dev/null",
                "foo=b;bar=n;winepulse.drv=d;winealsa.drv=d",
            ]
        } else {
            inherited.map(|(_, value)| value)
        };
        for ((key, _), value) in inherited.into_iter().zip(expected) {
            assert_eq!(record["audio"][key], value, "{key}");
        }
    }
    fs::remove_dir_all(root).unwrap();
}

/// A game folder with no working copy must not be launched: running the
/// original shows the untranslated text and confuses it with a failure of the
/// translation.
#[test]
fn launch_refuses_an_untranslated_original() {
    let _serial = serial::exclusive();
    let tmp = std::env::temp_dir().join(format!("rpgt-launch-noisy-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let game = tmp.join("ExampleGame");
    write(&game.join("js/rmmz_objects.js"), "// core");
    write(&game.join("data/Map001.json"), "[]");
    write(
        &game.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    let home = tmp.join("home");
    fs::create_dir_all(&home).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .arg("launch")
        .arg(game.to_str().unwrap())
        .env("RPGMRT_HOME", &home)
        .output()
        .expect("run rpgt");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success(),
        "launching an original must fail: {text}"
    );
    assert!(
        text.contains("inject"),
        "expected a pointer to inject: {text}"
    );

    fs::remove_dir_all(&tmp).unwrap();
}

/// A typo'd Proton name must list what is actually installed rather than
/// silently falling back to a different version.
#[test]
#[cfg(target_os = "linux")] // Requires the recording Proton harness or Linux discovery.
fn launch_rejects_an_unknown_proton_name() {
    let _serial = serial::exclusive();
    let tmp = std::env::temp_dir().join(format!("rpgt-launch-bad-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let wd = game_copy(&tmp);
    let home = tmp.join("home");
    fs::create_dir_all(&home).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args([
            "launch",
            wd.to_str().unwrap(),
            "--proton",
            "Proton Not Installed",
        ])
        .env("RPGMRT_HOME", &home)
        .output()
        .expect("run rpgt");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!out.status.success(), "{text}");
    assert!(text.contains("not found"), "{text}");

    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
#[cfg(target_os = "linux")] // Requires the recording Proton harness or Linux discovery.
fn legacy_launch_survives_unverified_or_unreadable_observer_entries() {
    let _serial = serial::exclusive();
    let tmp = std::env::temp_dir().join(format!("rpgt-launch-monitor-{}", std::process::id()));
    let home = tmp.join("home");
    write(&home.join("config.json"), r#"{"trace_api":true}"#);
    let record = tmp.join("record.json");
    let proton = harness_proton(&tmp, &record);
    let original = tmp.join("Original");
    fs::create_dir_all(&original).unwrap();

    for (name, raw, note) in [
        (
            "Disabled_EN",
            r#"var $plugins = [{"name":"RPGMrtObserve","status":false}];"#,
            None,
        ),
        (
            "Marked_EN",
            r#"var $plugins = [{"name":"RPGMrtObserve","status":true}];"#,
            Some("monitor cleanup skipped"),
        ),
        (
            "Malformed_EN",
            "RPGMrtObserve",
            Some("monitor cleanup failed"),
        ),
    ] {
        let copy = home.join("games").join(name);
        let plugins = copy.join("js/plugins.js");
        write(
            &copy.join("Game.exe"),
            include_str!("../fixtures/windows_program.bin"),
        );
        write(&plugins, raw);
        let source = if name == "Marked_EN" {
            tmp.join("UnreachableOriginal")
        } else {
            original.clone()
        };
        write(&copy.join(".rpgmrt-source"), source.to_str().unwrap());
        let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .env("RPGMRT_HOME", &home)
            .arg("launch")
            .arg(&copy)
            .arg("--proton")
            .arg(&proton)
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.status.success() && text.contains("Launched Game.exe"),
            "{name}: {text}"
        );
        if let Some(note) = note {
            assert!(text.contains(note), "{name}: {text}");
        } else {
            assert!(!text.contains("monitor cleanup"), "{name}: {text}");
        }
        let current = fs::read_to_string(plugins).unwrap();
        if name == "Disabled_EN" {
            let entries: serde_json::Value = serde_json::from_str(
                &current[current.find('[').unwrap()..=current.rfind(']').unwrap()],
            )
            .unwrap();
            assert_eq!(entries[0]["name"], "RPGMrtObserve");
            assert_eq!(entries[0]["status"], false);
            assert!(entries[0]["description"].is_string());
            assert!(entries[0]["parameters"].is_object());
        } else {
            assert_eq!(current, raw);
        }
        wait_for_harness(&record, &copy);
        fs::remove_file(&record).unwrap();
    }

    let original_with_suffix = tmp.join("Original_EN");
    write(&original_with_suffix.join("js/rmmz_core.js"), "// core");
    write(&original_with_suffix.join("data/System.json"), "{}");
    write(
        &original_with_suffix.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .env("RPGMRT_HOME", &home)
        .arg("launch")
        .arg(&original_with_suffix)
        .arg("--proton")
        .arg(&proton)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!record.exists());
    assert!(!original_with_suffix.join(".proton").exists());
    assert!(!original_with_suffix.join("translator_launch.log").exists());

    fs::remove_dir_all(tmp).unwrap();
}

#[test]
#[cfg(target_os = "linux")] // Requires the recording Proton harness or Linux discovery.
fn launch_selects_the_configured_or_explicit_target_and_records_its_prefix() {
    let _serial = serial::exclusive();
    let tmp = std::env::temp_dir().join(format!("rpgt-launch-target-{}", std::process::id()));
    let home = tmp.join("home");
    let game = tmp.join("Fixture");
    let record = tmp.join("record.json");
    let proton = harness_proton(&tmp, &record);
    write(&game.join("js/rmmz_core.js"), "// core");
    write(&game.join("data/System.json"), "{}");
    write(
        &game.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    write(
        &home.join("config.json"),
        r#"{"target_language":"Spanish","source_language":"Japanese","trace_api":true}"#,
    );

    let bin = env!("CARGO_BIN_EXE_rpgt");
    for target in ["English", "Spanish"] {
        let out = Command::new(bin)
            .env("RPGMRT_HOME", &home)
            .arg("inject")
            .arg(&game)
            .args(["--target", target])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let english = home.join("games/Fixture.english");
    let spanish = home.join("games/Fixture.spanish");
    let renamed = home.join("games/Renamed.spanish");
    for (path, flags, expected) in [
        (&game, &[][..], &spanish),
        (&game, &["--lang", "en"][..], &english),
        (&renamed, &[][..], &renamed),
    ] {
        if path == &renamed {
            fs::rename(&english, &renamed).unwrap();
        }
        let out = Command::new(bin)
            .env("RPGMRT_HOME", &home)
            .arg("launch")
            .arg(path)
            .args(flags)
            .arg("--proton")
            .arg(&proton)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let (invocation, _) = wait_for_harness(&record, expected);
        assert_eq!(invocation["cwd"], expected.to_str().unwrap());
        assert_eq!(
            invocation["compat_data"],
            expected.join(".proton").to_str().unwrap()
        );
        fs::remove_file(&record).unwrap();
        // The renamed copy is launched again and needs its own completion line.
        fs::remove_file(expected.join("translator_launch.log")).unwrap();
    }

    let out = Command::new(bin)
        .env("RPGMRT_HOME", &home)
        .arg("launch")
        .arg(&renamed)
        .args(["--target", "Spanish"])
        .arg("--proton")
        .arg(&proton)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("is a copy for english"));
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
#[cfg(target_os = "linux")] // Requires the recording Proton harness or Linux discovery.
fn nwjs_under_proton_passes_the_wine_path_of_its_private_profile() {
    let _serial = serial::exclusive();
    let tmp = std::env::temp_dir().join(format!("rpgt-launch-nwjs-{}", std::process::id()));
    let home = tmp.join("home");
    let game = tmp.join("Fixture");
    let record = tmp.join("record.json");
    let proton = harness_proton(&tmp, &record);
    write(&game.join("js/rmmz_core.js"), "// core");
    write(&game.join("data/System.json"), "{}");
    write(
        &game.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    write(
        &game.join("package.json"),
        r#"{"name":"KADOKAWA/RPGMV","main":"index.html"}"#,
    );
    write(
        &home.join("config.json"),
        r#"{"target_language":"English","source_language":"Japanese","trace_api":true}"#,
    );
    let original_prefix = tmp.join("original-prefix");
    let store = original_prefix
        .join("drive_c/users/player/AppData/Local/KADOKAWA/RPGMV/Default/Local Storage/slot");
    write(&store, "nested Wine save");
    let bin = env!("CARGO_BIN_EXE_rpgt");
    let out = Command::new(bin)
        .env("RPGMRT_HOME", &home)
        .env("WINEPREFIX", &original_prefix)
        .arg("inject")
        .arg(&game)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let copy = home.join("games/Fixture.english");
    let profile = copy.join(".rpgmrt/nw-profile");
    assert_eq!(
        fs::read_to_string(profile.join("Default/Local Storage/slot")).unwrap(),
        "nested Wine save"
    );
    // Exercise migration from an older copy's nested Proton prefix on launch.
    let legacy = copy.join(".proton/pfx/drive_c/users/player/AppData/Local/KADOKAWA/RPGMV");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    fs::rename(&profile, &legacy).unwrap();

    let out = Command::new(bin)
        .env("RPGMRT_HOME", &home)
        .arg("launch")
        .arg(&game)
        .arg("--proton")
        .arg(&proton)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (rec, _) = wait_for_harness(&record, &copy);
    let nested_save = profile.join("Default/Local Storage/slot");
    assert_eq!(fs::read_to_string(nested_save).unwrap(), "nested Wine save");
    assert_eq!(fs::read_to_string(store).unwrap(), "nested Wine save");
    let argument = format!(
        "--user-data-dir=Z:{}",
        profile.to_string_lossy().replace('/', "\\")
    );
    assert_eq!(
        rec["argv"],
        serde_json::json!([
            "run",
            copy.canonicalize().unwrap().join("Game.exe"),
            argument
        ])
    );
    assert!(!game.join(".rpgmrt").exists());
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn relative_manifest_profile_is_seeded_and_redirected_in_the_copy() {
    let _serial = serial::exclusive();
    let tmp = std::env::temp_dir().join(format!("rpgt-launch-custom-nwjs-{}", std::process::id()));
    let home = tmp.join("home");
    write(&home.join("config.json"), r#"{"trace_api":true}"#);
    let game = tmp.join("Fixture");
    let record = tmp.join("record.json");
    let proton = harness_proton(&tmp, &record);
    write(&game.join("js/rmmz_core.js"), "// core");
    write(&game.join("data/System.json"), "{}");
    write(
        &game.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    let manifest = r#"{"name":"Fixture","main":"index.html","chromium-args":"--mode=fast --user-data-dir=\"./Profile Folder\" --disable-gpu"}"#;
    write(&game.join("package.json"), manifest);
    let original_slot = game.join("Profile Folder/Default/IndexedDB/slot");
    write(&original_slot, "original browser save");
    let bin = env!("CARGO_BIN_EXE_rpgt");
    let injection = Command::new(bin)
        .env("RPGMRT_HOME", &home)
        .args(["inject", "--lang", "Japanese"])
        .arg(&game)
        .output()
        .unwrap();
    assert!(
        injection.status.success(),
        "{}",
        String::from_utf8_lossy(&injection.stderr)
    );
    let out = Command::new(bin)
        .env("RPGMRT_HOME", &home)
        .args(["launch", "--proton"])
        .arg(&proton)
        .arg(&game)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let copy = home.join("games/Fixture.english");
    let (launch, _) = wait_for_harness(&record, &copy);
    let copy_manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(copy.join("package.json")).unwrap()).unwrap();
    assert_eq!(copy_manifest["name"], "Fixture");
    let flags = copy_manifest["chromium-args"].as_str().unwrap();
    assert_eq!(
        flags.split_whitespace().collect::<Vec<_>>(),
        ["--mode=fast", "--disable-gpu"]
    );
    let profile = copy.join(".rpgmrt/nw-profile");
    assert_eq!(
        launch["argv"][2],
        format!(
            "--user-data-dir=Z:{}",
            profile.to_string_lossy().replace('/', "\\")
        )
    );
    assert_eq!(
        fs::read_to_string(profile.join("Default/IndexedDB/slot")).unwrap(),
        "original browser save"
    );
    assert_eq!(
        fs::read_to_string(original_slot).unwrap(),
        "original browser save"
    );
    assert_eq!(
        fs::read_to_string(game.join("package.json")).unwrap(),
        manifest
    );
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn gamescope_close_cleans_only_its_group_and_recorded_helpers() {
    let _serial = serial::exclusive();
    let tmp = std::env::temp_dir().join(format!("rpgt-gamescope-{}", std::process::id()));
    let home = tmp.join("home");
    let copy = game_copy(&tmp);
    let prefix = copy.join(".proton/pfx");
    fs::create_dir_all(&prefix).unwrap();
    let config = home.join("config.json");
    let mut launch_config = serde_json::json!({
        "gamescope": true,
        "launch_width": 1280,
        "launch_height": 720,
        "launch_refresh": 90,
    });
    let local_bin = tmp.join("bin");
    let proton = tmp.join("Proton-Harness");
    let fake_executables = [
        (
            local_bin.join("gamescope"),
            r#"#!/usr/bin/python3
import json, pathlib, subprocess, sys, time
args = sys.argv[1:]
pathlib.Path("gamescope-args").write_text(json.dumps(args[:args.index("--")]))
if "-f" in args:
    # Gamescope's Xwayland is orphaned but still in its launch group.
    init_display = """import subprocess
server = subprocess.Popen(["/usr/bin/python3", "-c",
    "import ctypes, time; ctypes.CDLL(None).prctl(15, b'Xwayland', 0, 0, 0); time.sleep(20)"],
    stdout=subprocess.DEVNULL)
print(server.pid)
"""
    display = int(subprocess.check_output(["/usr/bin/python3", "-c", init_display]))
game = subprocess.Popen(args[args.index("--") + 1:])
while not pathlib.Path("close").exists(): time.sleep(.01)
if "-f" in args:
    import os, signal
    os.kill(display, signal.SIGTERM)
    game.wait()
"#,
        ),
        (
            proton.join("proton"),
            r#"#!/usr/bin/python3
import json, os, pathlib, subprocess, time
with open("rpgmrt-game-errors.jsonl", "a") as log:
    print(json.dumps({"v": 1, "kind": "boot", "run": os.environ["RPGMRT_BOOT_RUN"]}), file=log)
script = "import signal, time; signal.signal(signal.SIGTERM, signal.SIG_IGN); time.sleep(20)"
children = [subprocess.Popen(["/usr/bin/python3", "-c", script], start_new_session=detach)
            for detach in [False, True]]
pathlib.Path("child-pids").write_text(" ".join(str(p.pid) for p in children))
for p in children: p.wait()
"#,
        ),
        (
            proton.join("files/bin/wineserver"),
            r#"#!/usr/bin/python3
import json, os, pathlib, sys
prefix = pathlib.Path(os.environ["WINEPREFIX"])
(prefix.parent.parent / "wine-stop").write_text(json.dumps([str(prefix), *sys.argv[1:]]))
"#,
        ),
    ];
    for (path, body) in fake_executables {
        write(&path, body);
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(std::iter::once(local_bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let log = copy.join("rpgmrt-game-errors.jsonl");
    let legacy = "99999999-123";
    let sibling = home.join("games/PreviousGame");
    write(&sibling.join(".rpgmrt-source"), "/games/PreviousGame\n");
    write(
        &sibling.join("rpgmrt-game-errors.jsonl"),
        &format!(
            "{}\n",
            serde_json::json!({"v": 1, "run": legacy, "kind": "start"})
        ),
    );
    let mut stale = Command::new("/bin/sleep")
        .arg("20")
        .env("RPGMRT_BOOT_RUN", legacy)
        .spawn()
        .unwrap();
    let mut other = Command::new("/bin/sleep")
        .arg("20")
        .env("RPGMRT_BOOT_RUN", "unrelated-launch")
        .spawn()
        .unwrap();

    for fullscreen in [false, true] {
        launch_config["gamescope_fullscreen"] = fullscreen.into();
        write(&config, &launch_config.to_string());
        let stdout = fs::File::create(tmp.join("stdout")).unwrap();
        let stderr = stdout.try_clone().unwrap();
        let mut cli = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .args(["launch", "--width", "1280", "--height", "720", "--proton"])
            .arg(&proton)
            .arg(&copy)
            .env("PATH", &path)
            .env("RPGMRT_HOME", &home)
            .env("WINEPREFIX", tmp.join("unrelated-prefix"))
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        let pids = loop {
            if let Ok(pids) = fs::read_to_string(copy.join("child-pids")) {
                let pids = pids.split_whitespace().collect::<Vec<_>>();
                if pids.len() == 2 {
                    break pids.iter().map(|pid| pid.to_string()).collect::<Vec<_>>();
                }
            }
            assert!(
                Instant::now() < deadline && cli.try_wait().unwrap().is_none(),
                "{}",
                fs::read_to_string(tmp.join("stdout")).unwrap()
            );
            thread::sleep(Duration::from_millis(20));
        };
        assert!(
            stale.try_wait().unwrap().is_some(),
            "stale launch still running"
        );
        assert!(
            other.try_wait().unwrap().is_none(),
            "unrelated process was stopped"
        );
        let args: Vec<String> =
            serde_json::from_slice(&fs::read(copy.join("gamescope-args")).unwrap()).unwrap();
        let expected = [
            "--force-windows-fullscreen",
            "-S",
            "fit",
            "-w",
            "1280",
            "-h",
            "720",
            "-W",
            "1280",
            "-H",
            "720",
            "-r",
            "90",
        ];
        assert_eq!(&args[usize::from(fullscreen)..], expected);
        assert_eq!(args.iter().any(|arg| arg == "-f"), fullscreen);

        if fullscreen {
            // Give the supervisor a polling interval to record the display PID.
            thread::sleep(Duration::from_millis(300));
        }
        let closed = Instant::now();
        write(&copy.join("close"), "");
        let status = loop {
            if let Some(status) = cli.try_wait().unwrap() {
                break status;
            }
            assert!(
                closed.elapsed() < Duration::from_secs(4),
                "game cleanup took too long"
            );
            thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success());
        for pid in pids {
            let stat = fs::read_to_string(format!("/proc/{pid}/stat"));
            assert!(
                !stat.is_ok_and(|stat| !stat.rsplit_once(") ").unwrap().1.starts_with("Z ")),
                "child {pid} still running"
            );
        }
        let wine: serde_json::Value =
            serde_json::from_slice(&fs::read(copy.join("wine-stop")).unwrap()).unwrap();
        assert_eq!(wine, serde_json::json!([prefix, "-k"]));
        let ledger = fs::read_to_string(&log).unwrap();
        let last: serde_json::Value = serde_json::from_str(ledger.lines().last().unwrap()).unwrap();
        assert_eq!(last["kind"], "exit", "{last}");
        assert_eq!(last["message"], "Game exited");
        assert!(last["signal"].is_null());
        for file in ["close", "child-pids", "wine-stop"] {
            fs::remove_file(copy.join(file)).unwrap();
        }
    }
    other.kill().unwrap();
    other.wait().unwrap();
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
#[cfg(target_os = "linux")]
fn game_exit_cleans_up_fullscreen_gamescope_and_wine_services() {
    check_gamescope_game_exit("exit");
}

#[test]
#[cfg(target_os = "linux")]
fn gamescope_session_survives_game_relaunch() {
    check_gamescope_game_exit("relaunch");
}

#[test]
#[cfg(target_os = "linux")]
fn gamescope_session_survives_handoff_to_another_game_executable() {
    check_gamescope_game_exit("handoff");
}

#[cfg(target_os = "linux")]
fn check_gamescope_game_exit(scenario: &str) {
    let _serial = serial::exclusive();
    let tmp = std::env::temp_dir().join(format!("rpgt-game-{scenario}-{}", std::process::id()));
    let home = tmp.join("home");
    let copy = game_copy(&tmp);
    write(
        &copy.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    let prefix = copy.join(".proton/pfx");
    fs::create_dir_all(&prefix).unwrap();
    write(
        &home.join("config.json"),
        r#"{"gamescope":true,"gamescope_fullscreen":true}"#,
    );
    let bin = tmp.join("bin");
    let proton = tmp.join("Proton-Harness");
    for (file, body) in [
        (
            bin.join("gamescope"),
            r#"#!/usr/bin/python3
import os, pathlib, signal, subprocess, sys, time
signal.signal(signal.SIGTERM, signal.SIG_IGN)
pathlib.Path("scope-pid").write_text(str(os.getpid()))
subprocess.Popen(sys.argv[sys.argv.index("--") + 1:]).wait()
time.sleep(12)
"#,
        ),
        (
            proton.join("proton"),
            r#"#!/usr/bin/python3
import json, os, pathlib, signal, subprocess, sys, time
signal.signal(signal.SIGTERM, signal.SIG_IGN)
os.environ["WINEPREFIX"] = os.environ["STEAM_COMPAT_DATA_PATH"] + "/pfx/"
with open("rpgmrt-game-errors.jsonl", "a") as log:
    print(json.dumps({"v": 1, "kind": "boot", "run": os.environ["RPGMRT_BOOT_RUN"]}), file=log)
initial = """
import os, pathlib, subprocess, sys, time
end = time.monotonic() + 12
while not pathlib.Path("exit-menu").exists() and time.monotonic() < end:
    time.sleep(.01)
if sys.argv[1] == "handoff":
    subprocess.Popen([sys.argv[2], "-c", sys.argv[3]], executable="/usr/bin/python3")
"""
replacement = """
import os, pathlib, time
pathlib.Path("replacement-pid").write_text(str(os.getpid()))
end = time.monotonic() + 12
while not pathlib.Path("exit-replacement").exists() and time.monotonic() < end:
    time.sleep(.01)
"""
scenario = os.environ["RPGMRT_TEST_GAME_EXIT"]
target = "Z:" + sys.argv[2].replace("/", "\\")
other = "Z:" + str(pathlib.Path("Game.exe").resolve()).replace("/", "\\")
main = subprocess.Popen([target, "-c", initial, scenario, other, replacement],
                        executable="/usr/bin/python3")
script = "import signal,time; signal.signal(signal.SIGTERM,signal.SIG_IGN); time.sleep(12)"
# One helper starts a new group and drops the launch token but stays in the tree.
service_env = dict(os.environ)
service_env.pop("RPGMRT_BOOT_RUN")
device = "winedevice.exe" if scenario == "exit" else r"C:\windows\system32\winedevice.exe"
service = subprocess.Popen([device, "-c", script], executable="/usr/bin/python3",
                           start_new_session=True, env=service_env)
pathlib.Path("game-pids").write_text(f"{main.pid} {service.pid} {os.getpid()}")
main.wait()
if scenario == "relaunch":
    time.sleep(.6)
    subprocess.Popen([target, "-c", replacement], executable="/usr/bin/python3")
service.wait()
"#,
        ),
        (
            proton.join("files/bin/wineserver"),
            r#"#!/usr/bin/python3
import json, os, pathlib, sys
prefix = pathlib.Path(os.environ["WINEPREFIX"])
(prefix.parent.parent / "wine-stop").write_text(json.dumps([str(prefix), *sys.argv[1:]]))
"#,
        ),
    ] {
        write(&file, body);
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let mut unrelated = Command::new("/usr/bin/python3")
        .arg0("winedevice.exe")
        .args(["-c", "import time; time.sleep(12)"])
        .env("WINEPREFIX", &prefix)
        .env_remove("RPGMRT_BOOT_RUN")
        .spawn()
        .unwrap();
    let mut cli = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(["launch", "--proton"])
        .arg(&proton)
        .arg(&copy)
        .env("PATH", &path)
        .env("RPGMRT_HOME", &home)
        .env("RPGMRT_TEST_GAME_EXIT", scenario)
        .spawn()
        .unwrap();
    let started = Instant::now();
    let mut pids = loop {
        if let (Ok(scope), Ok(game)) = (
            fs::read_to_string(copy.join("scope-pid")),
            fs::read_to_string(copy.join("game-pids")),
        ) {
            let pids: Vec<u32> = scope
                .split_whitespace()
                .chain(game.split_whitespace())
                .filter_map(|part| part.parse().ok())
                .collect();
            if pids.len() == 4 {
                break pids;
            }
        }
        assert!(started.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(20));
    };
    thread::sleep(Duration::from_millis(350));
    write(&copy.join("exit-menu"), "");
    let replacement_survived = if scenario == "exit" {
        true
    } else {
        // Keep the replacement live beyond the two-second grace interval.
        thread::sleep(Duration::from_millis(2800));
        let replacement = fs::read_to_string(copy.join("replacement-pid"))
            .ok()
            .and_then(|pid| pid.parse().ok());
        pids.extend(replacement);
        let survived = cli.try_wait().unwrap().is_none() && replacement.is_some_and(is_live);
        write(&copy.join("exit-replacement"), "");
        survived
    };
    let closed = Instant::now();
    let status = loop {
        if let Some(status) = cli.try_wait().unwrap() {
            break Some(status);
        }
        if closed.elapsed() >= Duration::from_secs(5) {
            cli.kill().unwrap();
            cli.wait().unwrap();
            // Clean up only the fixture processes if the regression fails.
            for &pid in &pids {
                let pid = rustix::process::Pid::from_raw(pid as i32).unwrap();
                if let Ok(fd) =
                    rustix::process::pidfd_open(pid, rustix::process::PidfdFlags::empty())
                {
                    let _ = rustix::process::pidfd_send_signal(&fd, rustix::process::Signal::KILL);
                }
            }
            break None;
        }
        thread::sleep(Duration::from_millis(20));
    };
    let unrelated_running = unrelated.try_wait().unwrap().is_none();
    if unrelated_running {
        unrelated.kill().unwrap();
    }
    unrelated.wait().unwrap();
    assert!(replacement_survived, "{scenario} was cut short");
    assert!(
        status.is_some_and(|status| status.success()),
        "session outlived the game"
    );
    assert!(
        unrelated_running,
        "an unrelated process in the same prefix was stopped"
    );
    for pid in pids {
        assert!(!is_live(pid), "session process {pid} is still running");
    }
    assert!(
        !copy.join("wine-stop").exists(),
        "prefix-wide shutdown could stop the other user of the prefix"
    );
    let events = fs::read_to_string(copy.join("rpgmrt-game-errors.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
    assert_eq!(last["message"], "Game exited");
    fs::remove_dir_all(tmp).unwrap();
}

#[cfg(target_os = "linux")]
fn is_live(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| !stat.rsplit_once(") ").unwrap().1.starts_with("Z "))
}

/// Launching an existing copy by its path skips prepare. A copy made before
/// Unicode aliasing existed must still get both forms before the game starts.
#[test]
#[cfg(target_os = "linux")] // Requires the recording Proton harness.
fn launching_an_existing_copy_gives_asset_names_both_unicode_forms() {
    let _serial = serial::exclusive();
    const NFC: &str = "\u{3058}1.png_";
    const NFD: &str = "\u{3057}\u{3099}1.png_";
    let tmp = std::env::temp_dir().join(format!("rpgt-launch-uni-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let original = tmp.join("library/ExampleGame");
    let wd = tmp.join("home/games/ExampleGame");
    for root in [&original, &wd] {
        write(
            &root.join("Game.exe"),
            include_str!("../fixtures/windows_program.bin"),
        );
        write(&root.join("package.json"), "{}");
        write(&root.join("index.html"), "<html></html>");
        write(&root.join("js/rmmz_core.js"), "// core");
        write(&root.join("js/plugins.js"), "var $plugins = [];\n");
        write(&root.join("data/System.json"), "{}");
        write(&root.join("img/pictures/Title").join(NFC), "encrypted");
    }
    let original = original.canonicalize().unwrap();
    write(
        &wd.join(".rpgmrt-source"),
        &format!("{}\n", original.display()),
    );
    let record = tmp.join("record.json");
    let proton = harness_proton(&tmp, &record);
    let home = tmp.join("home");

    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(["launch", wd.to_str().unwrap(), "--proton"])
        .arg(&proton)
        .env("RPGMRT_HOME", &home)
        .output()
        .expect("run rpgt");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("both Unicode forms"), "{text}");
    let title = wd.join("img/pictures/Title");
    assert_eq!(fs::read(title.join(NFD)).unwrap(), b"encrypted");
    assert!(!original.join("img/pictures/Title").join(NFD).exists());
    fs::remove_dir_all(&tmp).unwrap();
}

/// An old native Linux build whose bundled fontconfig cannot read the system
/// configuration gets a plain one, written into the checked copy before the
/// game starts. Launching the original folder writes nothing into it.
#[test]
#[cfg(target_os = "linux")]
fn native_build_font_configuration_is_written_only_into_a_checked_copy() {
    let _serial = serial::exclusive();
    let tmp = std::env::temp_dir().join(format!("rpgt-launch-fonts-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    // A system configuration in the newer syntax, through fontconfig's own
    // FONTCONFIG_PATH.
    let system = tmp.join("etc-fonts");
    write(
        &system.join("fonts.conf"),
        "<fontconfig><include>conf.d</include></fontconfig>",
    );
    write(
        &system.join("conf.d/48-guess.conf"),
        "<match><edit xsi:nil=\"true\"/></match>",
    );
    let native = |dir: &Path| {
        write(&dir.join("Game.desktop"), "[Desktop Entry]");
        write(&dir.join("package.json"), "{}");
        write(
            &dir.join("lib/libnw.so"),
            "Fontconfig warning: unknown element",
        );
        write(
            &dir.join("nw"),
            "#!/bin/sh\n{ printf '%s\\n' \"$FONTCONFIG_FILE\"; test -f \"$FONTCONFIG_FILE\" && echo present; } > fonts-seen.txt\n",
        );
        fs::set_permissions(dir.join("nw"), fs::Permissions::from_mode(0o755)).unwrap();
    };
    let home = tmp.join("home");
    fs::create_dir_all(&home).unwrap();
    let launch = |dir: &Path| {
        Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .arg("launch")
            .arg(dir)
            .env("RPGMRT_HOME", &home)
            .env("FONTCONFIG_PATH", &system)
            .env_remove("FONTCONFIG_FILE")
            .output()
            .expect("run rpgt")
    };

    let original = tmp.join("Original");
    write(&original.join("js/rmmz_objects.js"), "// core");
    write(&original.join("data/Map001.json"), "[]");
    native(&original);
    let out = launch(&original);
    assert!(!out.status.success());
    assert!(
        !original.join(".rpgmrt").exists(),
        "the original was written"
    );
    assert!(
        !original.join("fonts-seen.txt").exists(),
        "the original was started"
    );

    let copy = game_copy(&tmp);
    fs::remove_file(copy.join("Game.exe")).unwrap();
    fs::remove_file(copy.join("ExampleGame.exe")).unwrap();
    native(&copy);
    let out = launch(&copy);
    let seen = fs::read_to_string(copy.join("fonts-seen.txt")).unwrap_or_else(|_| {
        panic!(
            "the game did not start: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    });
    let file = copy
        .canonicalize()
        .unwrap()
        .join(".rpgmrt/fontconfig/fonts.conf");
    assert_eq!(seen, format!("{}\npresent\n", file.display()));
    let text = fs::read_to_string(&file).unwrap();
    assert!(
        text.contains("<family>sans-serif</family>") && !text.contains("xsi:"),
        "{text}"
    );
    fs::remove_dir_all(&tmp).unwrap();
}
