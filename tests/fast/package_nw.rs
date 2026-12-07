//! An MZ release that keeps its whole game in an unpacked
//! `package.nw/` folder beside the NW.js executable. It is listed, translated
//! (against a loopback server), injected into a working copy and launched like
//! any MZ game, and nothing inside the original changes.
use rpgt_test_support::pin;
use rpgt_test_support::{Reply, Script, CHAT, MODEL};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const TITLE: &str = "テストゲーム";
const TITLE_EN: &str = "Test Game";
const LINE: &str = "地下室の扉を開けてください。";
const LINE_EN: &str = "Please open the cellar door.";

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Every file under `dir` with its bytes, to prove the original is untouched.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        for entry in fs::read_dir(&next).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if !path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("rpgmrt-translation."))
            {
                // The translation file beside Game.exe is the one file
                // RPGT writes in the game's folder.
                out.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }
    out
}

fn package_nw_game(library: &Path) -> PathBuf {
    let game = library.join("NwFixture");
    let web = game.join("package.nw");
    write(
        &game.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    write(
        &web.join("package.json"),
        &json!({"name": "nw-fixture", "main": "index.html"}).to_string(),
    );
    write(&web.join("index.html"), "<html></html>");
    write(&web.join("js/rmmz_core.js"), "// MZ core stub");
    write(&web.join("js/plugins.js"), "var $plugins = [];");
    write(
        &web.join("data/System.json"),
        &json!({"gameTitle": TITLE}).to_string(),
    );
    write(
        &web.join("data/Map001.json"),
        &json!({"events": [null, {"pages": [{"list": [{"code": 401, "parameters": [LINE]}]}]}]})
            .to_string(),
    );
    write(&web.join("save/file1.rmmzsave"), "synthetic save");
    game
}

fn cli(home: &Path, args: &[&std::ffi::OsStr]) -> (bool, String) {
    pin::copy_mode(home);
    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(args)
        .env("RPGMRT_HOME", home)
        .env_remove("RPGMRT_DEBUG")
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .output()
        .unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

#[test]
fn a_package_nw_game_is_listed_translated_injected_and_launched() {
    let root = std::env::temp_dir().join(format!("rpgt-package-nw-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let library = root.join("library");
    let game = package_nw_game(&library);
    let before = snapshot(&game);

    let mut script = Script::default();
    // Capability probes and the preflight, as every endpoint run starts.
    script.chat(Reply::completion(
        "[\"uno\",\"dos\",\"tres\",\"cuatro\"]",
        "stop",
        None,
    ));
    script.chat(Reply::chat(r#"{"a":"ok"}"#));
    script.chat(Reply::chat("OK"));
    script.expect("POST", CHAT, |req| Reply::chat(req.user()));
    script.expect("POST", CHAT, |req| {
        assert!(req.user().contains(TITLE) && !req.user().contains(LINE));
        Reply::chat(&json!([TITLE_EN]).to_string())
    });
    script.expect("POST", CHAT, |req| {
        assert!(req.user().contains(LINE));
        Reply::chat(&json!([LINE_EN]).to_string())
    });
    let server = script.start();

    let home = root.join("home");
    write(
        &home.join("config.json"),
        &json!({
            "config_version": 2,
            "connections": [{"id": "fixture", "name": "Fixture", "address": server.url(), "model": MODEL}],
            "active_connection": "fixture",
            "source_language": "Japanese",
            "target_language": "English",
        })
        .to_string(),
    );

    // Listed as an MZ game, not as an unsupported folder.
    let (ok, list) = cli(
        &home,
        &["library".as_ref(), "--path".as_ref(), library.as_ref()],
    );
    assert!(ok, "{list}");
    let row = list
        .lines()
        .find(|line| line.starts_with("NwFixture"))
        .unwrap();
    assert!(row.contains("MZ") && !row.contains("skip"), "{list}");

    let (ok, out) = cli(&home, &["translate".as_ref(), game.as_ref()]);
    assert!(ok, "{out}");
    server.finish();

    let copy = home.join("games/NwFixture.english");
    let data = fs::read_to_string(copy.join("package.nw/data/System.json")).unwrap();
    assert!(data.contains(TITLE_EN), "{data}");
    let map = fs::read_to_string(copy.join("package.nw/data/Map001.json")).unwrap();
    assert!(map.contains(LINE_EN), "{map}");
    assert_eq!(
        fs::read_to_string(copy.join("package.nw/save/file1.rmmzsave")).unwrap(),
        "synthetic save",
        "saves are copied from the original"
    );
    assert!(copy.join("Game.exe").is_file());
    assert_eq!(snapshot(&game), before, "the original is never written");

    #[cfg(target_os = "linux")]
    launch_check(&root, &home, &copy);
    assert_eq!(
        snapshot(&game),
        before,
        "launching never writes the original"
    );
    fs::remove_dir_all(root).unwrap();
}

/// The recording Proton harness stands in for Proton: the copy's own
/// `Game.exe` is started in the copy, which NW.js runs from `package.nw/`.
#[cfg(target_os = "linux")]
fn launch_check(root: &Path, home: &Path, copy: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let record = root.join("record.json");
    let proton = root.join("Proton-Harness/proton");
    write(
        &proton,
        &format!(
            "#!/usr/bin/env python3\nimport json, os, sys\njson.dump({{\"argv\": sys.argv[1:], \"cwd\": os.getcwd()}}, open({record:?}, \"w\"))\n"
        ),
    );
    fs::set_permissions(&proton, fs::Permissions::from_mode(0o755)).unwrap();
    let (ok, out) = cli(
        home,
        &[
            "launch".as_ref(),
            copy.as_ref(),
            "--proton".as_ref(),
            proton.parent().unwrap().as_ref(),
        ],
    );
    assert!(ok && out.contains("Launched Game.exe"), "{out}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let invocation: serde_json::Value = loop {
        if let Some(value) = fs::read(&record)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
        {
            break value;
        }
        assert!(std::time::Instant::now() < deadline, "harness never ran");
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let copy = copy.canonicalize().unwrap();
    let argv = invocation["argv"].as_array().unwrap();
    assert_eq!(argv[..2], [json!("run"), json!(copy.join("Game.exe"))]);
    // NW.js gets a private profile inside the copy, so its storage is never
    // shared with the original's.
    let profile = argv[2].as_str().unwrap();
    assert!(
        profile.starts_with("--user-data-dir=") && profile.contains("NwFixture.english"),
        "{profile}"
    );
    assert_eq!(invocation["cwd"], json!(copy));
}
