//! End-to-end inject: a synthetic MZ game is detected, the cache is filled by
//! hand, and `rpgt inject` runs as a real process with RPGMRT_HOME pointed at
//! a temp directory — so the user's cache, config and game library are never
//! touched, and the assertions run on the files the tool actually wrote.

use rpgt_test_support::pin;
use std::fs;
use std::path::Path;
use std::process::Command;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

const HI: &str = "こんにちは\\C[3]世界";
const CHOICE: &str = "選択肢A\n逃げる";
const NAME: &str = "名前帳";
const TITLE: &str = "例」題";
const HTML_TITLE: &str = "テスト";
const GREETING: &str = "こんにちは";

fn synthetic_game(root: &Path) {
    write(
        &root.join("package.json"),
        "{\n    \"name\": \"Example\",\n    \"title\": \"例」題\",\n    \"description\": \"\",\n    \"windowSize\": {\"width\": 1104, \"height\": 624}\n}\n",
    );
    write(
        &root.join("index.html"),
        "<html><head><title>テスト</title></head><body></body></html>",
    );
    // MZ markers: the engine core file is what detection looks for.
    write(&root.join("js/rmmz_core.js"), "// core\n");
    write(&root.join("js/rmmz_objects.js"), "// objects\n");
    write(
        &root.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    write(
        &root.join("data/System.json"),
        "{\n\"gameTitle\": \"例」題\", \n\"terms\": { \n\"messages\": { \n\"alwaysLoad\": \"必ず読み込み\" \n} \n} \n}",
    );
    // A map with a speaker (MZ code 101 p4), a message line (401) carrying a
    // control code, a choice list (102 p0), and an editor-only event name.
    let map = format!(
        "{{\n\"displayName\": \"テストマップB\", \n\"events\": [ null, \n{{ \n\"name\": \"編私名\", \n\"pages\": [ \n{{ \n\"list\": [ \n{{ \"code\": 101, \"parameters\": [ \"\", 0, 0, 0, \"{NAME}\" ] }}, \n{{ \"code\": 401, \"parameters\": [ \"{}\" ] }}, \n{{ \"code\": 102, \"parameters\": [ \"{}\", 0, 0, 2, 0 ] }} \n] \n}} \n] \n}} \n] \n}}",
        HI.escape_debug(),
        CHOICE.escape_debug()
    );
    write(&root.join("data/Map002.json"), &map);
    write(
        &root.join("js/plugins.js"),
        "// plugintools\nvar $plugins =\n[\n{\"name\":\"Core\",\"status\":true,\"description\":\"\",\"parameters\":{}}, \n{\"name\":\"Talk\",\"status\":true,\"description\":\"\",\"parameters\":{\"greeting\":\"こんにちは\",\"file\":\"bgm1\"}}\n];\n",
    );
    // A shipped asset: an audio name living in a text field must never be
    // offered for translation, so it must not appear in the cache either.
    fs::create_dir_all(root.join("audio/bgm")).unwrap();
    fs::write(root.join("audio/bgm/Title.wav"), "").unwrap();
}

fn rpgt(home: &Path, args: &[&str]) -> String {
    pin::copy_mode(home);
    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(args)
        .env("RPGMRT_HOME", home)
        .output()
        .expect("run rpgt");
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    text
}

/// A game plus an isolated RPGMRT_HOME whose cache translates every string in
/// it except the choice list.
fn setup_with_cache(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let game = tmp.join("ExampleGame");
    let home = tmp.join("home");
    synthetic_game(&game);

    let mut entries = String::new();
    let mut put = |src: &str, tr: &str| {
        if !entries.is_empty() {
            entries.push_str(", ");
        }
        entries.push_str(&format!(
            "\"{}\": \"{}\"",
            sha256_hex(src),
            tr.escape_debug()
        ));
    };
    put(HI, "[Hello \\C[3]World]");
    put(NAME, "[NameBox]");
    put(TITLE, "[Sample Title]");
    put("Example", "Poisoned package identity");
    put(HTML_TITLE, "[Test]");
    put(GREETING, "[Hello]");
    put("必ず読み込み", "[Always Load]");
    write(
        &home.join("config.json"),
        "{\"source_language\": \"Japanese\", \"target_language\": \"English\"}",
    );
    write(
        &home.join("cache/japanese_english.json"),
        &format!("{{{entries}}}"),
    );
    (game, home)
}

struct IsolatedInjectDir(std::path::PathBuf);

impl IsolatedInjectDir {
    fn new() -> Self {
        let parent = std::env::temp_dir();
        let pid = std::process::id();
        for index in 0.. {
            let path = parent.join(format!("rpgt-inj-{pid}-{index}"));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("creating the injection fixture: {error}"),
            }
        }
        unreachable!("an injection fixture directory can be reserved")
    }
}

impl Drop for IsolatedInjectDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn inject_translates_and_leaves_the_original_alone() {
    // Reserve a directory atomically. A PID can be shared by test runners
    // under separate Wine prefixes or PID namespaces with the same temp root.
    let tmp = IsolatedInjectDir::new();
    let (game, home) = setup_with_cache(&tmp.0);

    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Applied"), "{out}");
    // The copy lives under the translation directory — never beside the game it
    // was made from — and it carries the marker that names its origin.
    let wd = home.join("games/ExampleGame.english");
    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(wd.join("data/Map002.json")).unwrap()).unwrap();

    // speaker (MZ code 101 param 4) translated
    assert_eq!(
        map["events"][1]["pages"][0]["list"][0]["parameters"][4],
        "[NameBox]"
    );
    // message line translated with its control code intact
    assert_eq!(
        map["events"][1]["pages"][0]["list"][1]["parameters"][0],
        "[Hello \\C[3]World]"
    );
    // the string with no cache entry stays byte-identical to the original
    assert_eq!(
        map["events"][1]["pages"][0]["list"][2]["parameters"][0],
        CHOICE
    );
    // the editor-only event name was never offered, so it is untouched
    assert_eq!(map["events"][1]["name"], "編私名");

    // --- plugins.js: header preserved, ASCII parameter untouched, and the
    // text-fit plugin appended last
    let plugins = fs::read_to_string(wd.join("js/plugins.js")).unwrap();
    assert!(
        plugins.starts_with("// plugintools\nvar $plugins =\n"),
        "{plugins}"
    );
    assert!(plugins.contains("\"greeting\": \"[Hello]\""), "{plugins}");
    assert!(plugins.contains("\"file\": \"bgm1\""), "{plugins}");
    assert!(plugins.trim_end().ends_with("];"), "{plugins}");
    let body = plugins
        .split_once('=')
        .unwrap()
        .1
        .trim()
        .trim_end_matches(';');
    let arr: Vec<serde_json::Value> = serde_json::from_str(body).unwrap();
    assert_eq!(
        arr.len(),
        4,
        "expected boot guard, Core, Talk, TranslatorTextFit: {arr:?}"
    );
    assert_eq!(arr[0]["name"], "RPGMrtBootGuard");
    assert_eq!(arr[3]["name"], "TranslatorTextFit");
    assert_eq!(arr[3]["status"], true);
    // the plugin file itself is present in the copy, never in the original
    assert!(wd.join("js/plugins/TranslatorTextFit.js").is_file());
    assert!(!game.join("js/plugins/TranslatorTextFit.js").exists());

    // --- index.html title replaced, tags intact
    let html = fs::read_to_string(wd.join("index.html")).unwrap();
    assert!(html.contains("<title>[Test]</title>"), "{html}");

    // --- package.json keeps its 4-space style
    let pj = fs::read_to_string(wd.join("package.json")).unwrap();
    assert!(pj.starts_with("{\n    \"name\": \"Example\""), "{pj}");
    let pjv: serde_json::Value = serde_json::from_str(&pj).unwrap();
    assert_eq!(pjv["title"], "[Sample Title]");

    // --- the original is untouched in every file
    assert!(!fs::read_to_string(game.join("data/Map002.json"))
        .unwrap()
        .contains("NameBox"));
    assert!(!fs::read_to_string(game.join("index.html"))
        .unwrap()
        .contains("Test"));
    assert!(!fs::read_to_string(game.join("js/plugins.js"))
        .unwrap()
        .contains("Hello]"));
    assert!(!fs::read_to_string(game.join("package.json"))
        .unwrap()
        .contains("Sample"));
    // …and nothing was created next to it either: the `<original>_EN/` layout is
    // gone, so a game folder holds only what the game shipped with.
    assert!(!tmp.0.join("ExampleGame_EN").exists());
    let marker: serde_json::Value =
        serde_json::from_slice(&fs::read(wd.join(".rpgmrt-source")).unwrap()).unwrap();
    assert_eq!(
        marker,
        serde_json::json!({
            "version": 1, "original": game.canonicalize().unwrap(), "target": "english"
        })
    );
}

/// A working copy made before the move — `<original>_EN/`, beside the game — is
/// found once and moved under the translation directory. The translated text a
/// person already paid for is kept, and the old folder is not left behind to be
/// mistaken for a second game.
#[test]
fn an_old_copy_beside_the_game_is_moved_once() {
    let tmp = std::env::temp_dir().join(format!("rpgt-migrate-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let (game, home) = setup_with_cache(&tmp);
    let old = tmp.join("ExampleGame_EN");
    fixture_copy(&game, &old);
    write(&old.join("sentinel.txt"), "work already done here");

    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("moved the existing working copy"), "{out}");
    let wd = home.join("games/ExampleGame.english");
    assert_eq!(
        fs::read_to_string(wd.join("sentinel.txt")).unwrap(),
        "work already done here",
        "the copy was remade instead of moved"
    );
    assert!(!old.exists(), "nothing may be left beside the game");
    // The moved copy is the one that gets its text: it was a full tree, so the
    // injection lands in it rather than in a freshly copied one.
    let map = fs::read_to_string(wd.join("data/Map002.json")).unwrap();
    assert!(map.contains("[NameBox]"), "{map}");

    fs::remove_dir_all(&tmp).unwrap();
}

/// Injecting twice with the same cache must not change a byte: proof that the
/// writer reads the original rather than its own previous output.
#[test]
fn injecting_twice_is_a_no_op() {
    let tmp = std::env::temp_dir().join(format!("rpgt-twice-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let (game, home) = setup_with_cache(&tmp);
    let wd = home.join("games/ExampleGame.english");

    rpgt(&home, &["inject", game.to_str().unwrap()]);
    let before = fs::read(wd.join("data/Map002.json")).unwrap();
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Applied"), "{out}");
    assert_eq!(before, fs::read(wd.join("data/Map002.json")).unwrap());
    // and the title, located by tag on the second run, is not double wrapped
    let html = fs::read_to_string(wd.join("index.html")).unwrap();
    assert_eq!(html.matches("[Test]").count(), 1, "{html}");

    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn vx_ace_root_saves_survive_injection_and_rebuilds() {
    let tmp = IsolatedInjectDir::new();
    let game = tmp.0.join("ExampleAce");
    let home = tmp.0.join("home");
    write(
        &home.join("config.json"),
        r#"{"source_language":"Japanese","target_language":"English"}"#,
    );
    write(
        &game.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    write(
        &game.join("Game.ini"),
        "[Game]\nLibrary=System\\RGSS301.dll\n",
    );
    fs::create_dir_all(game.join("Data")).unwrap();
    // An empty Marshal object. The save lifecycle needs no translatable text.
    fs::write(game.join("Data/System.rvdata2"), b"\x04\x08o:\x06A\0").unwrap();
    let original_save = game.join("Save01.rvdata2");
    write(&original_save, "original save");

    let game_arg = game.to_str().unwrap();
    let out = rpgt(&home, &["inject", game_arg]);
    assert!(out.contains("Applied"), "{out}");
    let copy = home.join("games/ExampleAce.english");
    let copy_save = copy.join("Save01.rvdata2");
    assert_eq!(fs::read(&copy_save).unwrap(), b"original save");

    write(&copy_save, "working save");
    let out = rpgt(&home, &["inject", "--fresh", game_arg]);
    assert!(out.contains("Applied"), "{out}");
    assert_eq!(fs::read(&copy_save).unwrap(), b"working save");

    let out = rpgt(&home, &["inject", "--fresh", "--replace-saves", game_arg]);
    assert!(out.contains("Applied"), "{out}");
    assert_eq!(fs::read(&copy_save).unwrap(), b"original save");
    assert_eq!(fs::read(&original_save).unwrap(), b"original save");
    let backups = fs::read_dir(copy.join(".rpgmrt-backup")).unwrap();
    let backup = backups.collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(backup.len(), 1);
    assert_eq!(
        fs::read(backup[0].path().join("Save01.rvdata2")).unwrap(),
        b"working save"
    );
}

/// `--fresh` rebuilds the copy from the untouched original — so it repairs a
/// corrupted working copy — while carrying the player's save folder over.
#[test]
fn fresh_rebuild_replaces_a_damaged_copy_and_keeps_saves() {
    let tmp = std::env::temp_dir().join(format!("rpgt-fresh-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let (game, home) = setup_with_cache(&tmp);
    let wd = home.join("games/ExampleGame.english");

    rpgt(&home, &["inject", game.to_str().unwrap()]);
    fs::create_dir_all(wd.join("save")).unwrap();
    write(&wd.join("save/file1.rvdata2"), "savegame");
    // Damage the copy the way a bad injection would: not valid JSON at all.
    write(
        &wd.join("data/Map002.json"),
        "{\"events\": [ {\"broken\": tru",
    );

    let out = rpgt(&home, &["inject", "--fresh", game.to_str().unwrap()]);
    assert!(
        out.contains("carried over") && out.contains("Applied"),
        "{out}"
    );
    assert_eq!(
        fs::read_to_string(wd.join("save/file1.rvdata2")).unwrap(),
        "savegame"
    );
    // the data file is valid JSON again and carries the translation
    let map: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(wd.join("data/Map002.json")).unwrap())
            .expect("rebuilt file must be valid JSON");
    assert_eq!(
        map["events"][1]["pages"][0]["list"][0]["parameters"][4],
        "[NameBox]"
    );
    // the copy was rebuilt from the original: the string with no cache entry
    // is back in place, which a patched-in-place damaged file could not have
    assert_eq!(
        map["events"][1]["pages"][0]["list"][2]["parameters"][0],
        CHOICE
    );
    assert!(!fs::read_to_string(wd.join("data/Map002.json"))
        .unwrap()
        .contains("broken"));

    fs::remove_dir_all(&tmp).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn audit_refuses_rebuild_while_play_holds_the_copy_lease() {
    use std::os::unix::fs::MetadataExt;

    let tmp = IsolatedInjectDir::new();
    let (game, home) = setup_with_cache(&tmp.0);
    let wd = home.join("games/ExampleGame.english");
    let arg = game.to_str().unwrap();
    assert!(rpgt(&home, &["inject", arg]).contains("Applied"));
    let lease = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(wd.join(".rpgmrt-play.lock"))
        .unwrap();
    lease.lock().unwrap();
    write(&wd.join("save/file1.rmmzsave"), "copy save");
    let out = rpgt(&home, &["inject", "--fresh", "--replace-saves", arg]);
    assert!(out.contains("close the game first"), "{out}");
    assert_eq!(
        fs::read(wd.join("save/file1.rmmzsave")).unwrap(),
        b"copy save"
    );
    let inode = lease.metadata().unwrap().ino();
    drop(lease);
    assert!(rpgt(&home, &["inject", "--fresh", arg]).contains("Applied"));
    let lease = fs::File::options()
        .write(true)
        .open(wd.join(".rpgmrt-play.lock"))
        .unwrap();
    assert_eq!(lease.metadata().unwrap().ino(), inode);
    lease.try_lock().unwrap();
}

/// A cache entry that no longer passes the safety checks (here: the control
/// code vanished) must be refused and reported, never written into a data file.
#[test]
fn inject_refuses_unsafe_cache_entries() {
    let tmp = std::env::temp_dir().join(format!("rpgt-bad-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let game = tmp.join("BadGame");
    let home = tmp.join("home");
    synthetic_game(&game);
    write(
        &home.join("config.json"),
        "{\"source_language\": \"Japanese\", \"target_language\": \"English\"}",
    );
    write(
        &home.join("cache/japanese_english.json"),
        &format!("{{\"{}\": \"Hello world\"}}", sha256_hex(HI)),
    );

    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("refused"), "{out}");
    let map = fs::read_to_string(home.join("games/BadGame.english/data/Map002.json")).unwrap();
    assert!(
        !map.contains("Hello world"),
        "an unsafe translation was written"
    );
    // the original is still there, control code intact
    assert!(map.contains("こんにちは"), "{map}");

    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn rebuild_preserves_nested_saves_and_keeps_original_saves_out_by_default() {
    let tmp = std::env::temp_dir().join(format!("rpgt-nested-saves-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let wd = home.join("games/ExampleGame.english");
    let game_arg = game.to_str().unwrap();
    write(&game.join("www/save/slot"), "original save");
    write(&game.join("save/removed-slot"), "original only");
    let out = rpgt(&home, &["inject", game_arg]);
    assert!(out.contains("Applied"), "{out}");
    assert_eq!(
        fs::read(wd.join("www/save/slot")).unwrap(),
        b"original save"
    );
    assert_eq!(
        fs::read(wd.join("save/removed-slot")).unwrap(),
        b"original only"
    );

    write(&wd.join("www/save/slot"), "copy save");
    write(&wd.join(".proton/pfx/player-data"), "copy prefix");
    fs::remove_dir_all(wd.join("save")).unwrap();
    let out = rpgt(&home, &["inject", "--fresh", game_arg]);
    assert!(out.contains("Applied"), "{out}");
    assert_eq!(fs::read(wd.join("www/save/slot")).unwrap(), b"copy save");
    assert_eq!(
        fs::read(wd.join(".proton/pfx/player-data")).unwrap(),
        b"copy prefix"
    );
    assert!(!wd.join("save").exists());
    assert_eq!(
        fs::read(game.join("www/save/slot")).unwrap(),
        b"original save"
    );
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn failed_save_preservation_leaves_the_entire_copy_intact() {
    let tmp = std::env::temp_dir().join(format!("rpgt-preserve-error-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let wd = home.join("games/ExampleGame.english");
    let game_arg = game.to_str().unwrap();
    rpgt(&home, &["inject", game_arg]);
    write(&wd.join("save/slot"), "copy save");
    write(&wd.join(".proton/pfx/player-data"), "copy prefix");
    write(&wd.join("www"), "blocks discovery of nested saves");
    write(&wd.join("untouched"), "other working copy data");

    let out = rpgt(&home, &["inject", "--fresh", game_arg]);
    assert!(!out.contains("Applied"), "{out}");
    assert!(out.contains("www"), "{out}");
    assert_eq!(fs::read(wd.join("save/slot")).unwrap(), b"copy save");
    assert_eq!(
        fs::read(wd.join(".proton/pfx/player-data")).unwrap(),
        b"copy prefix"
    );
    assert_eq!(
        fs::read(wd.join("www")).unwrap(),
        b"blocks discovery of nested saves"
    );
    assert_eq!(
        fs::read(wd.join("untouched")).unwrap(),
        b"other working copy data"
    );
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn replace_saves_backs_up_copy_saves_and_keeps_prefix_and_prior_backups() {
    let tmp = std::env::temp_dir().join(format!("rpgt-replace-saves-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let wd = home.join("games/ExampleGame.english");
    let game_arg = game.to_str().unwrap();
    write(&game.join("www/save/slot"), "original save");
    let out = rpgt(&home, &["inject", "--replace-saves", game_arg]);
    assert!(out.contains("--fresh"), "{out}");
    assert!(!out.contains("Applied"), "{out}");

    rpgt(&home, &["inject", game_arg]);
    write(&wd.join("www/save/slot"), "copy save");
    write(&wd.join("savedata/extra"), "copy-only save");
    write(&wd.join(".proton/pfx/player-data"), "copy prefix");
    let out = rpgt(&home, &["inject", "--fresh", "--replace-saves", game_arg]);
    assert!(out.contains("Applied"), "{out}");
    assert_eq!(
        fs::read(wd.join("www/save/slot")).unwrap(),
        b"original save"
    );
    assert_eq!(
        fs::read(wd.join(".proton/pfx/player-data")).unwrap(),
        b"copy prefix"
    );
    assert!(!wd.join("savedata").exists());
    let mut backups = fs::read_dir(wd.join(".rpgmrt-backup")).unwrap();
    let backup = backups.next().unwrap().unwrap().path();
    assert!(backup
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("saves-"));
    assert!(backups.next().is_none());
    assert_eq!(
        fs::read(backup.join("www/save/slot")).unwrap(),
        b"copy save"
    );
    assert_eq!(
        fs::read(backup.join("savedata/extra")).unwrap(),
        b"copy-only save"
    );
    assert_eq!(
        fs::read(game.join("www/save/slot")).unwrap(),
        b"original save"
    );

    let out = rpgt(&home, &["inject", "--fresh", game_arg]);
    assert!(out.contains("Applied"), "{out}");
    assert_eq!(
        fs::read(backup.join("www/save/slot")).unwrap(),
        b"copy save"
    );
    fs::remove_dir_all(&tmp).unwrap();
}

fn failed_backup(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let (game, home) = setup_with_cache(tmp);
    let wd = home.join("games/ExampleGame.english");
    let game_arg = game.to_str().unwrap();
    rpgt(&home, &["inject", game_arg]);
    write(&wd.join("save/slot"), "copy save");
    write(&wd.join(".proton/pfx/player-data"), "copy prefix");
    write(&wd.join(".rpgmrt-backup"), "blocks backup creation");
    write(&wd.join("untouched"), "other working copy data");

    let out = rpgt(&home, &["inject", "--fresh", "--replace-saves", game_arg]);
    assert!(!out.contains("Applied"), "{out}");
    assert!(out.contains("recover the staged data"), "{out}");
    let stage = fs::read_dir(home.join("games"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".rpgmrt-rebuild-ExampleGame.english-")
        })
        .unwrap();
    assert!(out.contains(stage.to_str().unwrap()), "{out}");
    assert_eq!(
        fs::read(stage.join("previous/save/slot")).unwrap(),
        b"copy save"
    );
    assert_eq!(
        fs::read(stage.join("previous/untouched")).unwrap(),
        b"other working copy data"
    );
    assert_eq!(
        fs::read(stage.join("next/.proton/pfx/player-data")).unwrap(),
        b"copy prefix"
    );
    assert_eq!(
        fs::read(stage.join("next/.rpgmrt-backup")).unwrap(),
        b"blocks backup creation"
    );
    (game, home, stage)
}

#[test]
fn next_inject_recovers_the_previous_copy_and_player_data() {
    let tmp = std::env::temp_dir().join(format!("rpgt-restore-stage-{}", std::process::id()));
    let (game, home, stage) = failed_backup(&tmp);
    let wd = home.join("games/ExampleGame.english");

    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Recovered working copy"), "{out}");
    assert!(out.contains("Applied"), "{out}");
    assert_eq!(fs::read(wd.join("save/slot")).unwrap(), b"copy save");
    assert_eq!(
        fs::read(wd.join(".proton/pfx/player-data")).unwrap(),
        b"copy prefix"
    );
    assert_eq!(
        fs::read(wd.join("untouched")).unwrap(),
        b"other working copy data"
    );
    assert_eq!(
        fs::read(wd.join(".rpgmrt-backup")).unwrap(),
        b"blocks backup creation"
    );
    assert!(!stage.exists());
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn recovery_restores_saves_already_moved_into_the_candidate_backup() {
    let tmp = std::env::temp_dir().join(format!("rpgt-restore-replaced-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let wd = home.join("games/ExampleGame.english");
    let game_arg = game.to_str().unwrap();
    write(&game.join("www/save/slot"), "original save");
    rpgt(&home, &["inject", game_arg]);
    write(&wd.join("www/save/slot"), "copy save");
    write(
        &wd.join(".rpgmrt-backup/saves-earlier/save/slot"),
        "earlier backup",
    );
    // The candidate cannot publish its source marker after staging has finished.
    fs::create_dir(game.join(".rpgmrt-source")).unwrap();
    let out = rpgt(&home, &["inject", "--fresh", "--replace-saves", game_arg]);
    assert!(out.contains("recover the staged data"), "{out}");
    assert!(!wd.exists());

    let out = rpgt(&home, &["inject", game_arg]);
    assert!(out.contains("Recovered working copy"), "{out}");
    assert_eq!(fs::read(wd.join("www/save/slot")).unwrap(), b"copy save");
    assert_eq!(
        fs::read(wd.join(".rpgmrt-backup/saves-earlier/save/slot")).unwrap(),
        b"earlier backup"
    );
    assert_eq!(
        fs::read(game.join("www/save/slot")).unwrap(),
        b"original save"
    );
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn next_inject_refuses_to_start_over_when_recovery_would_overwrite_player_data() {
    let tmp = std::env::temp_dir().join(format!("rpgt-conflict-stage-{}", std::process::id()));
    let (game, home, stage) = failed_backup(&tmp);
    let wd = home.join("games/ExampleGame.english");
    write(
        &stage.join("previous/.proton/pfx/player-data"),
        "conflicting prefix",
    );
    let out = rpgt(&home, &["inject", "--fresh", game.to_str().unwrap()]);
    assert!(out.contains("Manual recovery"), "{out}");
    assert!(out.contains(stage.to_str().unwrap()), "{out}");
    assert!(out.contains("move the staging folder"), "{out}");
    assert!(!out.contains("Applied"), "{out}");
    assert!(!wd.exists());
    assert_eq!(
        fs::read(stage.join("previous/.proton/pfx/player-data")).unwrap(),
        b"conflicting prefix"
    );
    assert_eq!(
        fs::read(stage.join("next/.proton/pfx/player-data")).unwrap(),
        b"copy prefix"
    );
    assert_eq!(
        fs::read(stage.join("next/.rpgmrt-backup")).unwrap(),
        b"blocks backup creation"
    );
    fs::remove_dir_all(&tmp).unwrap();
}

fn leftover_completed_rebuild(
    tmp: &Path,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let (game, home) = setup_with_cache(tmp);
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Applied"), "{out}");

    let wd = home.join("games/ExampleGame.english");
    write(&wd.join(".proton/pfx/player-data"), "copy prefix");
    write(
        &wd.join(".rpgmrt-backup/saves-123/www/save/slot"),
        "backed-up save",
    );

    // A published rebuild has already renamed next to the live copy.
    let stage = home.join("games/.rpgmrt-rebuild-ExampleGame.english-123-456");
    write(&stage.join("previous/old-game-file"), "old game files");
    write(&stage.join("original-state/save/slot"), "original save");
    write(
        &stage.join("rebuild.json"),
        &serde_json::json!({
            "version": 1,
            "original": game.canonicalize().unwrap(),
            "moves": [
                {"rel": ".proton", "in_backup": false},
                {"rel": "www/save", "in_backup": true}
            ]
        })
        .to_string(),
    );
    (game, home, stage)
}

#[test]
fn next_inject_cleans_up_a_completed_rebuild() {
    let tmp = std::env::temp_dir().join(format!("rpgt-completed-stage-{}", std::process::id()));
    let (game, home, stage) = leftover_completed_rebuild(&tmp);
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Cleaned up completed rebuild"), "{out}");
    assert!(out.contains("Applied"), "{out}");
    assert!(!stage.exists());
    let wd = home.join("games/ExampleGame.english");
    assert_eq!(
        fs::read(wd.join(".proton/pfx/player-data")).unwrap(),
        b"copy prefix"
    );
    assert_eq!(
        fs::read(wd.join(".rpgmrt-backup/saves-123/www/save/slot")).unwrap(),
        b"backed-up save"
    );
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn rebuild_recovery_accepts_unstamped_v1_and_preserves_future_journals() {
    let tmp = std::env::temp_dir().join(format!("rpgt-journal-version-{}", std::process::id()));
    let (game, home, stage) = leftover_completed_rebuild(&tmp);
    let journal = stage.join("rebuild.json");
    let mut old: serde_json::Map<String, serde_json::Value> =
        serde_json::from_slice(&fs::read(&journal).unwrap()).unwrap();
    assert_eq!(old.shift_remove("version"), Some(1.into()));

    let future = r#"{"version":42,"different_layout":[]}"#;
    write(&journal, future);
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(
        out.contains("unsupported rebuild journal version 42") && !out.contains("Applied"),
        "{out}"
    );
    assert_eq!(fs::read_to_string(&journal).unwrap(), future);
    assert!(stage.join("previous/old-game-file").is_file());

    write(&journal, &serde_json::to_string(&old).unwrap());
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(
        out.contains("Cleaned up completed rebuild") && out.contains("Applied"),
        "{out}"
    );
    assert!(!stage.exists());
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn future_config_policy_and_cache_are_refused_before_creating_a_copy() {
    let tmp = std::env::temp_dir().join(format!("rpgt-future-formats-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let config = home.join("config.json");
    let original_cfg = fs::read(&config).unwrap();
    let policy = game.join(rpgt::sinks::POLICY_FILE);
    let cache_version = home.join("cache/japanese_english.version.json");
    let files = [
        (&config, r#"{"config_version":42}"#, "config.json"),
        (
            &policy,
            r#"{"policy_version":42}"#,
            rpgt::sinks::POLICY_FILE,
        ),
        (
            &cache_version,
            r#"{"version":42}"#,
            "japanese_english.version.json",
        ),
    ];
    for (file, body, name) in files {
        write(file, body);
        let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
        assert!(out.contains(name) && out.contains("version 42"), "{out}");
        assert!(!home.join("games/ExampleGame.english").exists());
        assert_eq!(fs::read_to_string(file).unwrap(), body);
        fs::remove_file(file).unwrap();
        fs::write(&config, &original_cfg).unwrap();
    }
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn next_inject_refuses_cleanup_when_a_completed_rebuild_is_missing_a_target() {
    let tmp = std::env::temp_dir().join(format!("rpgt-missing-target-{}", std::process::id()));
    let (game, home, stage) = leftover_completed_rebuild(&tmp);
    let wd = home.join("games/ExampleGame.english");
    fs::remove_dir_all(wd.join(".rpgmrt-backup/saves-123/www/save")).unwrap();
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Manual recovery"), "{out}");
    assert!(out.contains("missing preserved path"), "{out}");
    let reported = out
        .lines()
        .find_map(|line| line.strip_prefix("Error: Manual recovery required for "))
        .and_then(|line| line.split_once(". Back up the staging folder"))
        .map(|(path, _)| std::path::Path::new(path).canonicalize().unwrap());
    assert_eq!(reported, Some(stage.canonicalize().unwrap()), "{out}");
    assert!(!out.contains("Applied"), "{out}");
    assert_eq!(
        fs::read(stage.join("previous/old-game-file")).unwrap(),
        b"old game files"
    );
    assert_eq!(
        fs::read(stage.join("original-state/save/slot")).unwrap(),
        b"original save"
    );
    assert!(stage.join("rebuild.json").is_file());
    fs::remove_dir_all(&tmp).unwrap();
}

#[cfg(unix)]
#[test]
fn inject_refuses_linked_save_storage_without_touching_the_original() {
    let tmp = std::env::temp_dir().join(format!("rpgt-linked-saves-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    write(&game.join("player-data/slot"), "original save");
    std::os::unix::fs::symlink(game.join("player-data"), game.join("save")).unwrap();
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("is a link to another location"), "{out}");
    assert!(out.contains("write outside the working copy"), "{out}");
    assert!(out.contains("back up the saves"), "{out}");
    let wd = home.join("games/ExampleGame.english");
    assert!(!wd.exists());

    fs::remove_file(game.join("save")).unwrap();
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Applied"), "{out}");
    std::os::unix::fs::symlink(game.join("player-data"), wd.join("save")).unwrap();
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("is a link to another location"), "{out}");
    assert!(out.contains("write outside the working copy"), "{out}");
    assert!(out.contains("back up the saves"), "{out}");
    assert!(!out.contains("Applied"), "{out}");
    assert_eq!(
        fs::read(game.join("player-data/slot")).unwrap(),
        b"original save"
    );
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn inject_stops_on_an_unparsable_cache_and_preserves_it() {
    let tmp = std::env::temp_dir().join(format!("rpgt-corrupt-cache-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let path = home.join("cache/japanese_english.json");
    write(&path, "{broken");
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("could not parse translation cache"), "{out}");
    assert!(out.contains("japanese_english.json"), "{out}");
    assert!(!home.join("games/ExampleGame.english").exists());
    assert_eq!(fs::read(path).unwrap(), b"{broken");
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn translate_reports_an_unset_endpoint() {
    let tmp = std::env::temp_dir().join(format!("rpgt-unset-endpoint-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    // The pinned language reaches preflight and auto detection uses the LLM constructor.
    for config in [r#"{"source_language":"Japanese","api_url":" "}"#, "{}"] {
        write(&home.join("config.json"), config);
        let out = rpgt(&home, &["translate", game.to_str().unwrap()]);
        assert!(out.contains("no endpoint configured"), "{out}");
    }
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn shared_translate_path_honors_the_rebuild_option() {
    const GAME_ENV: &str = "RPGMRT_TEST_REBUILD_GAME";
    if let Ok(game) = std::env::var(GAME_ENV) {
        let game = rpgt::detect::Game::detect(&game).unwrap();
        let mut cfg = rpgt::config::load_config();
        rpgt::flow::translate_and_inject(
            &game,
            &mut cfg,
            Some(0),
            false,
            true,
            &mut |_| {},
            &rpgt::pipeline::Ctl::silent(),
            || {},
        )
        .unwrap();
        return;
    }

    let tmp = std::env::temp_dir().join(format!("rpgt-translate-rebuild-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Applied"), "{out}");
    let wd = home.join("games/ExampleGame.english");
    write(&wd.join("old-game-file"), "remove me on rebuild");
    write(&wd.join("www/save/slot"), "keep this save");

    // Run the GUI's shared entry point in an isolated app home.
    let out = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "inject_e2e::shared_translate_path_honors_the_rebuild_option",
        ])
        .env("RPGMRT_HOME", &home)
        .env(GAME_ENV, &game)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!wd.join("old-game-file").exists());
    assert_eq!(
        fs::read(wd.join("www/save/slot")).unwrap(),
        b"keep this save"
    );
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn target_copies_keep_their_own_translations_saves_and_prefixes() {
    let tmp = std::env::temp_dir().join(format!("rpgt-target-copies-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    write(&game.join("save/slot"), "original save");
    write(
        &home.join("cache/japanese_spanish.json"),
        &serde_json::json!({
            sha256_hex(TITLE): "Un título de ejemplo"
        })
        .to_string(),
    );
    let english = home.join("games/ExampleGame.english");
    let spanish = home.join("games/ExampleGame.spanish");
    let game_arg = game.to_str().unwrap();

    let out = rpgt(&home, &["inject", game_arg]);
    assert!(out.contains("Applied"), "{out}");
    assert_eq!(
        fs::read(english.join("save/slot")).unwrap(),
        b"original save"
    );
    write(&english.join("save/slot"), "English save");
    write(&english.join(".proton/pfx/player-data"), "English prefix");

    let out = rpgt(&home, &["inject", game_arg, "--target", "es"]);
    assert!(out.contains("Applied"), "{out}");
    assert_eq!(
        fs::read(spanish.join("save/slot")).unwrap(),
        b"original save"
    );
    assert!(!spanish.join(".proton").exists());
    write(&spanish.join("save/slot"), "Spanish save");
    write(&spanish.join(".proton/pfx/player-data"), "Spanish prefix");

    let out = rpgt(
        &home,
        &["inject", game_arg, "--target", "Spanish", "--fresh"],
    );
    assert!(out.contains("Applied"), "{out}");
    assert!(fs::read_to_string(spanish.join("data/System.json"))
        .unwrap()
        .contains("Un título de ejemplo"));
    assert!(fs::read_to_string(english.join("data/System.json"))
        .unwrap()
        .contains("[Sample Title]"));
    for (copy, save, prefix) in [
        (&english, "English save", "English prefix"),
        (&spanish, "Spanish save", "Spanish prefix"),
    ] {
        assert_eq!(fs::read_to_string(copy.join("save/slot")).unwrap(), save);
        assert_eq!(
            fs::read_to_string(copy.join(".proton/pfx/player-data")).unwrap(),
            prefix
        );
    }
    assert_eq!(fs::read(game.join("save/slot")).unwrap(), b"original save");
    assert!(!game.join(".proton").exists());
    fs::remove_dir_all(&tmp).unwrap();
}

fn install_old_app_copy(game: &Path, home: &Path) -> std::path::PathBuf {
    let old = home.join("games/ExampleGame");
    synthetic_game(&old);
    write(
        &old.join(".rpgmrt-source"),
        &format!("{}\n", game.canonicalize().unwrap().display()),
    );
    write(&old.join("save/slot"), "legacy save");
    write(&old.join(".proton/pfx/player-data"), "legacy prefix");
    old
}

#[test]
fn the_configured_target_adopts_the_old_app_copy() {
    let tmp = std::env::temp_dir().join(format!("rpgt-app-migrate-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let old = install_old_app_copy(&game, &home);
    let game_arg = game.to_str().unwrap();

    let out = rpgt(&home, &["inject", game_arg, "--target", "Spanish"]);
    assert!(out.contains("Applied"), "{out}");
    assert_eq!(fs::read(old.join("save/slot")).unwrap(), b"legacy save");
    assert!(!home.join("games/ExampleGame.spanish/save/slot").exists());

    let out = rpgt(&home, &["inject", game_arg]);
    assert!(out.contains("moved the existing working copy"), "{out}");
    let wd = home.join("games/ExampleGame.english");
    assert!(!old.exists());
    assert_eq!(fs::read(wd.join("save/slot")).unwrap(), b"legacy save");
    assert_eq!(
        fs::read(wd.join(".proton/pfx/player-data")).unwrap(),
        b"legacy prefix"
    );
    let marker: serde_json::Value =
        serde_json::from_slice(&fs::read(wd.join(".rpgmrt-source")).unwrap()).unwrap();
    assert_eq!(marker["target"], "english");

    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn adoption_refuses_an_existing_destination_and_preserves_both_copies() {
    let tmp = std::env::temp_dir().join(format!("rpgt-app-conflict-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let game_arg = game.to_str().unwrap();
    let out = rpgt(&home, &["inject", game_arg]);
    assert!(out.contains("Applied"), "{out}");
    let wd = home.join("games/ExampleGame.english");
    write(&wd.join("save/slot"), "new copy's save");
    let old = install_old_app_copy(&game, &home);
    let old_marker = fs::read(old.join(".rpgmrt-source")).unwrap();

    let out = rpgt(&home, &["inject", game_arg, "--fresh"]);
    assert!(
        out.contains("already exists") && out.contains("both copies"),
        "{out}"
    );
    assert!(!out.contains("Applied"), "{out}");
    assert_eq!(fs::read(wd.join("save/slot")).unwrap(), b"new copy's save");
    assert_eq!(fs::read(old.join("save/slot")).unwrap(), b"legacy save");
    assert_eq!(fs::read(old.join(".rpgmrt-source")).unwrap(), old_marker);
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn adoption_recovers_a_legacy_rebuild_before_moving_the_copy() {
    let tmp = std::env::temp_dir().join(format!("rpgt-app-recover-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let old = install_old_app_copy(&game, &home);
    let stage = home.join("games/.rpgmrt-rebuild-ExampleGame-123-456");
    fs::create_dir(&stage).unwrap();
    fs::rename(&old, stage.join("previous")).unwrap();
    write(
        &stage.join("rebuild.json"),
        &serde_json::json!({
            "version": 1, "original": game.canonicalize().unwrap(), "moves": []
        })
        .to_string(),
    );

    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Recovered working copy"), "{out}");
    assert!(out.contains("moved the existing working copy"), "{out}");
    assert!(!stage.exists() && !old.exists());
    assert_eq!(
        fs::read(home.join("games/ExampleGame.english/save/slot")).unwrap(),
        b"legacy save"
    );
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn adoption_refuses_an_unverifiable_legacy_rebuild() {
    let tmp = std::env::temp_dir().join(format!("rpgt-app-refuse-stage-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let old = install_old_app_copy(&game, &home);
    let stage = home.join("games/.rpgmrt-rebuild-ExampleGame-123-456");
    fs::create_dir(&stage).unwrap();
    fs::rename(&old, stage.join("previous")).unwrap();

    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(
        out.contains("Manual recovery required") && out.contains("missing rebuild journal"),
        "{out}"
    );
    assert!(!home.join("games/ExampleGame.english").exists());
    assert_eq!(
        fs::read(stage.join("previous/save/slot")).unwrap(),
        b"legacy save"
    );
    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn library_status_uses_the_configured_target_copy_or_pair_cache() {
    let tmp = std::env::temp_dir().join(format!("rpgt-library-target-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let library = tmp.join("library");
    fs::create_dir(&library).unwrap();
    let original = library.join("ExampleGame");
    fs::rename(&game, &original).unwrap();

    let out = rpgt(
        &home,
        &["inject", original.to_str().unwrap(), "--target", "Spanish"],
    );
    assert!(out.contains("Applied 0 string(s)"), "{out}");
    let check_library =
        |target: &str, status: &str| {
            write(&home.join("config.json"), &serde_json::json!({
            "source_language": "Japanese", "target_language": target, "library_path": library
        }).to_string());
            let out = rpgt(&home, &["library"]);
            let row = out
                .lines()
                .find(|line| line.starts_with("ExampleGame"))
                .unwrap();
            assert!(row.split_whitespace().any(|word| word == status), "{out}");
        };
    check_library("Spanish", "done");
    check_library("English", "todo");
    write(
        &home.join("cache/japanese_english.games.txt"),
        "ExampleGame\n",
    );
    check_library("English", "done");
    fs::remove_dir_all(tmp).unwrap();
}

#[cfg(unix)]
#[test]
fn a_linked_prefix_cannot_be_inherited_by_a_target_copy() {
    let tmp = std::env::temp_dir().join(format!("rpgt-linked-prefix-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    write(&game.join("player-data/slot"), "original save");
    std::os::unix::fs::symlink(game.join("player-data"), game.join(".proton")).unwrap();
    let out = rpgt(
        &home,
        &["inject", game.to_str().unwrap(), "--target", "Spanish"],
    );
    assert!(
        out.contains(".proton") && out.contains("is a link to another location"),
        "{out}"
    );
    assert!(!home.join("games/ExampleGame.spanish").exists());
    assert_eq!(
        fs::read(game.join("player-data/slot")).unwrap(),
        b"original save"
    );
    fs::remove_dir_all(tmp).unwrap();
}

fn fixture_copy(from: &std::path::Path, to: &std::path::Path) {
    fs::create_dir(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            fixture_copy(&entry.path(), &dest);
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// Separate the fixture's platform profile lookup from the developer's real home.
fn inject_with_browser_source(
    home: &Path,
    game: &Path,
    profile_root: &Path,
    args: &[&str],
) -> String {
    pin::copy_mode(home);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .env("RPGMRT_HOME", home)
        .env("WINEPREFIX", profile_root)
        .env("LOCALAPPDATA", profile_root)
        .env("XDG_CONFIG_HOME", profile_root)
        .arg("inject")
        .arg(game)
        .args(args)
        .output()
        .unwrap();
    let output = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{output}");
    output
}

fn browser_root(prefix: &Path) -> std::path::PathBuf {
    if cfg!(windows) {
        prefix.join("SyntheticNW")
    } else {
        prefix.join("drive_c/users/player/AppData/Local/SyntheticNW")
    }
}

#[test]
fn nwjs_saves_seed_once_and_replace_only_after_backup() {
    let tmp = std::env::temp_dir().join(format!("rpgt-browser-saves-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let manifest = r#"{"name":"SyntheticNW","main":"index.html"}"#;
    write(&game.join("package.json"), manifest);
    let original_prefix = tmp.join("original-prefix");
    let original = browser_root(&original_prefix).join("Default");
    write(
        &original.join("Local Storage/slot"),
        "original local storage",
    );
    write(&original.join("IndexedDB/slot"), "original database");
    write(&original.join("Cookies"), "unrelated");
    inject_with_browser_source(&home, &game, &original_prefix, &[]);
    let copy = home.join("games/ExampleGame.english");
    let profile = copy.join(".rpgmrt/nw-profile/Default");
    let copied = profile.join("Local Storage/slot");
    assert_eq!(
        fs::read_to_string(&copied).unwrap(),
        "original local storage"
    );
    assert_eq!(
        fs::read_to_string(profile.join("IndexedDB/slot")).unwrap(),
        "original database"
    );
    assert!(!profile.join("Cookies").exists());
    assert_eq!(
        fs::read_to_string(game.join("package.json")).unwrap(),
        manifest
    );
    assert_eq!(
        fs::read_to_string(copy.join("package.json")).unwrap(),
        manifest
    );

    write(&copied, "working copy save");
    write(&profile.join("Preferences"), "copy's player data");
    write(&original.join("Local Storage/slot"), "new original save");
    for options in [&[][..], &["--fresh"][..]] {
        inject_with_browser_source(&home, &game, &original_prefix, options);
        assert_eq!(fs::read_to_string(&copied).unwrap(), "working copy save");
    }
    inject_with_browser_source(
        &home,
        &game,
        &original_prefix,
        &["--fresh", "--replace-saves"],
    );
    assert_eq!(fs::read_to_string(&copied).unwrap(), "new original save");
    assert_eq!(
        fs::read_to_string(original.join("Local Storage/slot")).unwrap(),
        "new original save"
    );
    let backup = fs::read_dir(copy.join(".rpgmrt-backup"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join(".rpgmrt/nw-profile/Default");
    assert_eq!(
        fs::read_to_string(backup.join("Local Storage/slot")).unwrap(),
        "working copy save"
    );
    assert_eq!(
        fs::read_to_string(backup.join("Preferences")).unwrap(),
        "copy's player data"
    );
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn ambiguous_nwjs_storage_reports_paths_and_leaves_saves_in_place() {
    let tmp = std::env::temp_dir().join(format!("rpgt-browser-ambiguous-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    write(
        &game.join("package.json"),
        r#"{"name":"SyntheticNW","main":"index.html"}"#,
    );
    let prefix = tmp.join("orig-profiles");
    let original = browser_root(&prefix);
    let first = original.join("Local Storage/slot");
    let second = original.join("Default/IndexedDB/slot");
    write(&first, "first");
    write(&second, "second");
    let output = inject_with_browser_source(&home, &game, &prefix, &[]);
    assert!(
        output.contains("Several NW.js save profiles were found")
            && output.contains("No browser saves were copied"),
        "{output}"
    );
    assert!(
        output.contains(&original.display().to_string())
            && output.contains(&original.join("Default").display().to_string()),
        "{output}"
    );
    let profile = home.join("games/ExampleGame.english/.rpgmrt/nw-profile");
    assert_eq!(fs::read_dir(&profile).unwrap().count(), 0);
    let copied = profile.join("Local Storage/slot");
    write(&copied, "copy");
    inject_with_browser_source(&home, &game, &prefix, &["--fresh", "--replace-saves"]);
    assert_eq!(fs::read_to_string(copied).unwrap(), "copy");
    assert_eq!(fs::read_to_string(first).unwrap(), "first");
    assert_eq!(fs::read_to_string(second).unwrap(), "second");
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn nested_nwjs_profile_seeds_native_browser_saves() {
    let tmp = std::env::temp_dir().join(format!("rpgt-browser-nested-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    let manifest = r#"{"name":"KADOKAWA/RPGMV","main":"index.html"}"#;
    write(&game.join("package.json"), manifest);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        write(&game.join("Game.desktop"), "[Desktop Entry]\n");
        write(&game.join("nw"), "#!/bin/sh\n");
        fs::set_permissions(game.join("nw"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let profiles = tmp.join("native-profiles");
    let original = profiles.join("KADOKAWA/RPGMV/Default/IndexedDB/slot");
    write(&original, "nested native database");
    inject_with_browser_source(&home, &game, &profiles, &[]);
    let copy = home.join("games/ExampleGame.english");
    let copied = copy.join(".rpgmrt/nw-profile/Default/IndexedDB/slot");
    assert_eq!(
        fs::read_to_string(copied).unwrap(),
        "nested native database"
    );
    assert_eq!(
        fs::read_to_string(original).unwrap(),
        "nested native database"
    );
    assert_eq!(
        fs::read_to_string(copy.join("package.json")).unwrap(),
        manifest
    );
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn parent_profile_name_warns_and_injection_still_prepares_a_copy() {
    let tmp = std::env::temp_dir().join(format!("rpgt-browser-parent-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    write(
        &game.join("package.json"),
        r#"{"name":"..","main":"index.html"}"#,
    );
    let profiles = tmp.join("profiles");
    let source_root = browser_root(&profiles);
    fs::create_dir_all(&source_root).unwrap();
    let outside = source_root
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("Local Storage/slot");
    write(&outside, "outside the named profile");
    let output = inject_with_browser_source(&home, &game, &profiles, &[]);
    assert!(output.contains("Skipping browser-save seeding"), "{output}");
    let copy = home.join("games/ExampleGame.english");
    assert!(copy.join(".rpgmrt-source").is_file());
    assert!(fs::read_to_string(copy.join("data/Map002.json"))
        .unwrap()
        .contains("Hello"));
    assert_eq!(
        fs::read_dir(copy.join(".rpgmrt/nw-profile"))
            .unwrap()
            .count(),
        0
    );
    assert_eq!(
        fs::read_to_string(outside).unwrap(),
        "outside the named profile"
    );
    fs::remove_dir_all(tmp).unwrap();
}

#[cfg(windows)]
#[test]
fn locked_working_copy_is_rejected_before_any_injection_file_is_written() {
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = std::env::temp_dir().join(format!("rpgt-locked-inject-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    rpgt(&home, &["inject", game.to_str().unwrap()]);
    let wd = home.join("games/ExampleGame.english");
    let locked = wd.join("data/System.json");
    let map = wd.join("data/Map002.json");
    let original = fs::read(&locked).unwrap();
    write(&map, "keep this byte-for-byte");
    let held = fs::File::options()
        .read(true)
        .share_mode(1)
        .open(&locked)
        .unwrap();
    let output = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(output.contains("close the game first"), "{output}");
    assert_eq!(fs::read(&locked).unwrap(), original);
    assert_eq!(fs::read(&map).unwrap(), b"keep this byte-for-byte");
    drop(held);
    fs::remove_dir_all(tmp).unwrap();
}

#[cfg(windows)]
#[test]
fn injection_rejects_a_case_alias_of_an_extracted_file() {
    let tmp = std::env::temp_dir().join(format!("rpgt-case-alias-{}", std::process::id()));
    let (game, home) = setup_with_cache(&tmp);
    rpgt(&home, &["inject", game.to_str().unwrap()]);
    let data = home.join("games/ExampleGame.english/data");
    let temporary = data.join("rename.tmp");
    fs::rename(data.join("System.json"), &temporary).unwrap();
    fs::rename(&temporary, data.join("system.json")).unwrap();
    let original = fs::read(data.join("system.json")).unwrap();
    let earlier = data.join("Map002.json");
    write(&earlier, "copy sentinel");
    let output = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(
        output.contains("case-insensitive name collision"),
        "{output}"
    );
    assert_eq!(fs::read(data.join("system.json")).unwrap(), original);
    assert_eq!(fs::read(earlier).unwrap(), b"copy sentinel");
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn injects_versioned_runtime_answers_and_only_the_target_font() {
    use serde_json::{json, Value};

    let tmp = std::env::temp_dir().join(format!("rpgt-backstop-{}", std::process::id()));
    fs::create_dir(&tmp).unwrap();
    let (game, home) = setup_with_cache(&tmp);
    let config = home.join("config.json");
    let ledger = home.join("observe/例_題/strings.jsonl");
    let pair_cache = home.join("cache/japanese_english.json");
    let mut cache: Value = serde_json::from_str(&fs::read_to_string(&pair_cache).unwrap()).unwrap();
    cache[sha256_hex(GREETING)] = json!("Hello there");
    let exact = "まだ翻訳されていない動的な挨拶";
    let pattern = "金貨を\\V[1]枚手に入れた";
    let partial = "翻訳の途中";
    let foreign_pair = "前の言語ペアの行";
    let unsafe_answer = "不正な制御コード";
    let entries = [
        (exact, json!("A greeting assembled at runtime")),
        (pattern, json!("You gained \\V[1] gold")),
        (partial, json!({"t": "Partial", "meta": {"partial": true}})),
        (foreign_pair, json!("Previous language pair")),
        (unsafe_answer, json!("\\$Open the gold window")),
    ];
    let mut records = String::new();
    for (source, answer) in entries {
        cache[sha256_hex(source)] = answer;
        let target = if source == foreign_pair {
            "Spanish"
        } else {
            "en"
        };
        records.push_str(
            &json!({
                "v": 1, "text": source, "kind": "drawn",
                "source_language": "ja", "target_language": target
            })
            .to_string(),
        );
        records.push('\n');
    }
    records.push_str(&json!({"v": 1, "text": GREETING, "kind": "drawn"}).to_string());
    records.push('\n');
    write(&ledger, &records);
    write(&pair_cache, &cache.to_string());

    let source_plugins = fs::read(game.join("js/plugins.js")).unwrap();
    let source_map = fs::read(game.join("data/Map002.json")).unwrap();
    let cwd = home.join("games/ExampleGame.english");
    let apply = || rpgt(&home, &["inject", game.to_str().unwrap()]);
    let read_params = || {
        let raw = fs::read_to_string(cwd.join("js/plugins.js")).unwrap();
        let body = raw.split_once('=').unwrap().1.trim().trim_end_matches(';');
        let entries: Vec<Value> = serde_json::from_str(body).unwrap();
        entries.last().unwrap()["parameters"].clone()
    };
    let out = apply();
    assert!(out.contains("backstop: 2 exact, 1 patterns"), "{out}");
    let params = read_params();
    let table: Value = serde_json::from_str(params["backstop"].as_str().unwrap()).unwrap();
    assert_eq!(
        table,
        json!({
            "version": 1,
            "exact": [[GREETING, "Hello there"], [exact, "A greeting assembled at runtime"]],
            "patterns": [[["金貨を", 0, "枚手に入れた"], ["You gained ", 0, " gold"]]],
            // The name-entry commands for Japanese → English.
            "windows": {"Window_NameInput": [
                ["カナ", "Page"], ["英数", "Page"], ["かな", "Page"], ["決定", "OK"]
            ]}
        })
    );
    assert_eq!(params["font"], "RPGMrtLatin.ttf");
    let fonts = cwd.join("js/plugins/rpgmrt-fonts");
    let mut files: Vec<_> = fs::read_dir(&fonts)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    files.sort();
    assert_eq!(files, ["OFL.txt", "RPGMrtLatin.ttf"]);
    assert!(fs::read_to_string(fonts.join("OFL.txt"))
        .unwrap()
        .contains("SIL OPEN FONT LICENSE"));
    let installed_plugins = fs::read(cwd.join("js/plugins.js")).unwrap();
    let installed_map = fs::read(cwd.join("data/Map002.json")).unwrap();
    assert_ne!(installed_map, source_map);
    assert!(!String::from_utf8_lossy(&installed_map).contains("assembled at runtime"));

    // A subsequent session can see only the translation. Keep previous
    // diagnostic draws addressable from this game's pair-specific archive.
    use sha2::{Digest, Sha256};
    let game_key = format!(
        "{:x}",
        Sha256::digest(game.canonicalize().unwrap().as_os_str().as_encoded_bytes())
    );
    let archive = home
        .join("observe/coverage")
        .join(game_key)
        .join("japanese_english.json");
    let feed = format!(
        "{}\n",
        json!({
            "v": 2, "lines": [{"t": exact}, {"t": pattern}, {"t": GREETING}]
        })
    );
    write(&archive.join("session-001.jsonl"), &feed);
    write(
        &archive.join("session-001.json"),
        &json!({
            "v": 1,
            "bytes": feed.len(),
            "measurement": {"distinct": 2, "judged": 2, "untranslated": 2},
            "diagnostic": [sha256_hex(exact), sha256_hex("金貨を 枚手に入れた")]
        })
        .to_string(),
    );
    write(&ledger, "");
    let out = apply();
    assert!(out.contains("backstop: 2 exact, 1 patterns"), "{out}");
    assert_eq!(
        fs::read(cwd.join("js/plugins.js")).unwrap(),
        installed_plugins
    );
    assert_eq!(
        fs::read(cwd.join("data/Map002.json")).unwrap(),
        installed_map
    );
    assert_eq!(
        fs::read(game.join("js/plugins.js")).unwrap(),
        source_plugins
    );
    assert_eq!(fs::read(game.join("data/Map002.json")).unwrap(), source_map);
    assert!(!game.join("js/plugins/rpgmrt-fonts").exists());

    let set_config = |fit: bool, backstop: bool| {
        write(
            &config,
            &json!({
                "source_language": "Japanese", "target_language": "English",
                "text_fit_enabled": fit, "text_backstop_enabled": backstop
            })
            .to_string(),
        );
    };
    set_config(false, true);
    let out = apply();
    assert!(out.contains("backstop: 2 exact, 1 patterns"), "{out}");
    assert_eq!(read_params()["enabled"], false);
    set_config(true, false);
    assert!(apply().contains("Applied"));
    assert_eq!(read_params()["backstop"], Value::Null);
    assert_eq!(
        fs::read(cwd.join("data/Map002.json")).unwrap(),
        installed_map
    );
    set_config(false, false);
    assert!(apply().contains("removed previously installed plugin"));
    assert!(!cwd.join("js/plugins/TranslatorTextFit.js").exists());

    fs::remove_dir_all(tmp).unwrap();
}

/// A game that requests `し\u{3099}` (NFD) while its file is `じ` (NFC) dies in
/// Scene_Boot. Every prepare gives the copy's asset names both forms, existing
/// copies included, and the original keeps its exact name set.
#[test]
fn asset_names_get_both_unicode_forms_and_the_original_is_untouched() {
    const NFC: &str = "\u{3058}1.png_";
    const NFD: &str = "\u{3057}\u{3099}1.png_";
    let tmp = IsolatedInjectDir::new();
    let (game, home) = setup_with_cache(&tmp.0);
    write(&game.join("img/pictures/Title").join(NFC), "encrypted");
    write(&game.join("data").join(NFC), "not an asset");
    let names = |dir: &Path| -> Vec<String> {
        let mut v: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        v.sort();
        v
    };
    let original_titles = names(&game.join("img/pictures/Title"));
    let original_data = names(&game.join("data"));
    let wd = home.join("games/ExampleGame.english");

    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("both Unicode forms"), "{out}");
    let title = wd.join("img/pictures/Title");
    assert_eq!(fs::read(title.join(NFD)).unwrap(), b"encrypted");
    assert!(!wd.join("data").join("\u{3057}\u{3099}1.png_").exists());

    // An existing copy from before the fix gains the alias on its next prepare.
    fs::remove_file(title.join(NFD)).unwrap();
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("both Unicode forms"), "{out}");
    assert!(title.join(NFD).is_file());
    // Once in place, the next prepare has nothing to say.
    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(!out.contains("both Unicode forms"), "{out}");
    let out = rpgt(&home, &["inject", "--fresh", game.to_str().unwrap()]);
    assert!(out.contains("both Unicode forms"), "{out}");
    assert!(title.join(NFD).is_file());

    assert_eq!(names(&game.join("img/pictures/Title")), original_titles);
    assert_eq!(names(&game.join("data")), original_data);
    assert_eq!(
        fs::read(game.join("img/pictures/Title").join(NFC)).unwrap(),
        b"encrypted"
    );
}

#[test]
fn inject_translates_every_window_title_source_of_a_www_deployment() {
    // An MV deployment keeps its launch page in `www/`; its `<title>`
    // and the manifests' `window.title` are the desktop window title until
    // Scene_Boot sets `document.title`, so all of them must be translated.
    let tmp = IsolatedInjectDir::new();
    let game = tmp.0.join("WwwGame");
    let home = tmp.0.join("home");
    let manifest = |main: &str| {
        format!("{{\"name\":\"\",\"main\":\"{main}\",\"window\":{{\"title\":\"{TITLE}\",\"width\":816}}}}")
    };
    write(&game.join("package.json"), &manifest("www/index.html"));
    write(&game.join("www/package.json"), &manifest("index.html"));
    write(
        &game.join("www/index.html"),
        &format!("<html><head><title>{TITLE}</title></head><body></body></html>"),
    );
    write(&game.join("www/js/rpg_core.js"), "// core\n");
    write(&game.join("www/js/rpg_objects.js"), "// objects\n");
    write(
        &game.join("www/js/plugins.js"),
        "// plugintools\nvar $plugins =\n[\n];\n",
    );
    write(
        &game.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    write(
        &game.join("www/data/System.json"),
        &format!("{{\"gameTitle\": \"{TITLE}\"}}"),
    );
    write(
        &home.join("config.json"),
        "{\"source_language\": \"Japanese\", \"target_language\": \"English\"}",
    );
    write(
        &home.join("cache/japanese_english.json"),
        &format!("{{\"{}\": \"[Sample Title]\"}}", sha256_hex(TITLE)),
    );

    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Applied"), "{out}");
    let wd = home.join("games/WwwGame.english");
    let html = fs::read_to_string(wd.join("www/index.html")).unwrap();
    assert!(html.contains("<title>[Sample Title]</title>"), "{html}");
    for rel in ["package.json", "www/package.json"] {
        let manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(wd.join(rel)).unwrap()).unwrap();
        assert_eq!(manifest["window"]["title"], "[Sample Title]", "{rel}");
        // The package name is NW.js's application identity: never touched.
        assert_eq!(manifest["name"], "", "{rel}");
    }
    let system: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(wd.join("www/data/System.json")).unwrap())
            .unwrap();
    assert_eq!(system["gameTitle"], "[Sample Title]");
    // The original is untouched.
    let original = fs::read_to_string(game.join("www/index.html")).unwrap();
    assert!(original.contains(&format!("<title>{TITLE}</title>")));
}
