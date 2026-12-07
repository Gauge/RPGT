//! Load-time translation as the default, and "Write translations into a game
//! copy" per game: the defaults, the upgrade of an existing copy, and switching
//! a translated game both ways.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn write(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn hash_tree(root: &Path) -> Vec<(PathBuf, String, std::time::SystemTime)> {
    fn visit(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, String, std::time::SystemTime)>) {
        let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap()).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).unwrap();
            let relative = path.strip_prefix(root).unwrap().to_path_buf();
            if meta.is_dir() {
                visit(root, &path, out);
            } else {
                out.push((
                    relative,
                    sha256(&fs::read(&path).unwrap()),
                    meta.modified().unwrap(),
                ));
            }
        }
    }
    let mut out = Vec::new();
    visit(root, root, &mut out);
    out
}

const LINE: &str = "こんにちは";

fn game(root: &Path) {
    write(&root.join("package.json"), b"{\"name\": \"Example\"}\n");
    write(
        &root.join("index.html"),
        b"<html><head><title>x</title></head></html>",
    );
    write(&root.join("js/rmmz_core.js"), &[b'c'; 32 * 1024]);
    write(&root.join("js/rmmz_objects.js"), &[b'o'; 32 * 1024]);
    write(&root.join("js/main.js"), b"// main\n");
    write(
        &root.join("Game.exe"),
        include_bytes!("../fixtures/windows_program.bin"),
    );
    write(
        &root.join("js/plugins.js"),
        b"var $plugins =\n[\n{\"name\":\"Core\",\"status\":true,\"description\":\"\",\"parameters\":{}}\n];\n",
    );
    write(&root.join("js/plugins/Core.js"), b"// core plugin\n");
    write(
        &root.join("data/System.json"),
        b"{\n\"gameTitle\": \"Example\"\n}",
    );
    write(
        &root.join("data/Map001.json"),
        format!(
            "{{\n\"events\": [ null, {{ \"name\": \"e\", \"pages\": [ {{ \"list\": [ {{ \"code\": 401, \"parameters\": [ \"{LINE}\" ] }} ] }} ] }} ]\n}}"
        )
        .as_bytes(),
    );
    write(&root.join("img/pictures/Title.png"), &[b'p'; 64 * 1024]);
    write(&root.join("audio/bgm/Theme.ogg"), &[b'g'; 64 * 1024]);
    write(&root.join("fonts/mplus.woff"), &[b'f'; 16 * 1024]);
    write(&root.join("save/file1.rmmzsave"), b"original save");
}

fn rpgt(home: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(args)
        .env("RPGMRT_HOME", home)
        .output()
        .expect("run rpgt");
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "rpgt {args:?} failed:\n{text}");
    text
}

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        let pid = std::process::id();
        for index in 0.. {
            let path = std::env::temp_dir().join(format!("rpgt-mode-e2e-{pid}-{index}"));
            match fs::create_dir(&path) {
                Ok(()) => return Scratch(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("{error}"),
            }
        }
        unreachable!()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn line(field: &str, output: &str) -> String {
    output
        .lines()
        .find_map(|l| l.strip_prefix(field))
        .unwrap_or_else(|| panic!("no {field} in\n{output}"))
        .trim()
        .to_owned()
}

const FILE: &str = "rpgmrt-translation.japanese-english.json";

fn setup(config: &str) -> (Scratch, PathBuf, PathBuf) {
    let tmp = Scratch::new();
    let original = tmp.0.join("ExampleGame");
    let home = tmp.0.join("home");
    game(&original);
    write(&home.join("config.json"), config.as_bytes());
    write(
        &home.join("cache/japanese_english.json"),
        format!("{{\"{}\": \"[Hello]\"}}", sha256(LINE.as_bytes())).as_bytes(),
    );
    (tmp, original, home)
}

const PAIR: &str = r#"{"source_language": "Japanese", "target_language": "English"}"#;

/// The original as it was, apart from the translation file and its backup.
fn without_translation_file(
    tree: Vec<(PathBuf, String, std::time::SystemTime)>,
) -> Vec<(PathBuf, String, std::time::SystemTime)> {
    tree.into_iter()
        .filter(|(path, _, _)| {
            let name = path.to_string_lossy();
            name != FILE && name != format!("{FILE}.bak")
        })
        .collect()
}

fn plugins(copy: &Path) -> String {
    fs::read_to_string(copy.join("js/plugins.js")).unwrap()
}

fn game_choice(home: &Path) -> serde_json::Value {
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(home.join("config.json")).unwrap()).unwrap();
    config["games"].clone()
}

#[cfg(unix)]
#[test]
fn a_new_game_is_translated_as_it_loads_in_a_thin_copy() {
    let (_tmp, original, home) = setup(PAIR);
    let before = hash_tree(&original);
    let game_arg = original.to_str().unwrap();
    let out = rpgt(&home, &["inject", game_arg]);
    assert!(out.contains("(thin: "), "{out}");
    let copy = home.join("games/ExampleGame.english");
    // The copy's data stay original; the translation file holds the line.
    assert!(!fs::read_to_string(copy.join("data/Map001.json"))
        .unwrap()
        .contains("[Hello]"));
    assert!(
        plugins(&copy).contains("RPGMrtLoadTime"),
        "{}",
        plugins(&copy)
    );
    let file = fs::read_to_string(original.join(FILE)).unwrap();
    assert!(file.contains("[Hello]"), "{file}");
    // The original is unchanged except for the translation file.
    assert_eq!(without_translation_file(hash_tree(&original)), before);
    let info = rpgt(&home, &["copy-info", game_arg]);
    assert_eq!(line("Layout:", &info), "thin", "{info}");
    // Where the copy hard-links (one volume, no clones), the data files stay
    // linked: load-time Inject never writes them.
    use std::os::unix::fs::MetadataExt;
    let inode = |path: &Path| fs::metadata(path).unwrap().ino();
    if inode(&copy.join("img/pictures/Title.png"))
        == inode(&original.join("img/pictures/Title.png"))
    {
        for data in ["data/Map001.json", "data/System.json"] {
            assert_eq!(
                inode(&copy.join(data)),
                inode(&original.join(data)),
                "{data}"
            );
        }
    }
}

#[test]
fn write_new_games_into_a_game_copy_makes_a_full_copy_with_written_files() {
    let (_tmp, original, home) = setup(
        r#"{"source_language": "Japanese", "target_language": "English", "copy_mode_default": true}"#,
    );
    let before = hash_tree(&original);
    let game_arg = original.to_str().unwrap();
    let out = rpgt(&home, &["inject", game_arg]);
    assert!(out.contains("(full: "), "{out}");
    let copy = home.join("games/ExampleGame.english");
    assert!(fs::read_to_string(copy.join("data/Map001.json"))
        .unwrap()
        .contains("[Hello]"));
    assert!(!plugins(&copy).contains("RPGMrtLoadTime"));
    assert!(copy.join(".rpgmrt-written.json").is_file());
    // A game copy writes the translation file too: it is what players share.
    let file = fs::read_to_string(original.join(FILE)).unwrap();
    assert!(file.contains("[Hello]"), "{file}");
    assert_eq!(
        without_translation_file(hash_tree(&original)),
        before,
        "copy mode wrote the original"
    );
}

#[test]
fn an_existing_full_copy_keeps_copy_mode_after_the_upgrade() {
    // An earlier version: copy mode was the only mode.
    let (_tmp, original, home) = setup(
        r#"{"source_language": "Japanese", "target_language": "English", "translation_mode": "copy", "working_copy": "full"}"#,
    );
    let game_arg = original.to_str().unwrap();
    rpgt(&home, &["inject", game_arg]);
    let copy = home.join("games/ExampleGame.english");
    // An older copy has no record of what it wrote.
    fs::remove_file(copy.join(".rpgmrt-written.json")).unwrap();
    // The new version, with nothing set by hand and no choice recorded.
    write(&home.join("config.json"), PAIR.as_bytes());
    let out = rpgt(&home, &["inject", game_arg]);
    assert!(!out.contains("load-time:"), "{out}");
    assert!(fs::read_to_string(copy.join("data/Map001.json"))
        .unwrap()
        .contains("[Hello]"));
    assert!(!plugins(&copy).contains("RPGMrtLoadTime"));
    assert!(
        original.join(FILE).is_file(),
        "a game copy writes the translation file too"
    );
}

#[test]
fn a_failed_mode_switch_keeps_the_previous_choice_for_a_retry() {
    let (_tmp, original, home) = setup(PAIR);
    let game_arg = original.to_str().unwrap();
    rpgt(&home, &["inject", "--mode", "copy", game_arg]);
    let copy = home.join("games/ExampleGame.english");
    let choices = game_choice(&home);
    let edited = b"{\"gameTitle\":\"Edited by hand\"}";
    write(&copy.join("data/System.json"), edited);
    let backup = copy.join(".rpgmrt-backup");
    write(&backup, b"obstruction");

    let output = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(["inject", "--mode", "load_time", game_arg])
        .env("RPGMRT_HOME", &home)
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    assert_eq!(fs::read(copy.join("data/System.json")).unwrap(), edited);
    assert_eq!(game_choice(&home), choices);

    fs::remove_file(&backup).unwrap();
    let output = rpgt(&home, &["inject", "--mode", "load_time", game_arg]);
    assert!(
        output.contains("Switched to load-time translation"),
        "{output}"
    );
    let saved = fs::read_dir(backup).unwrap().next().unwrap().unwrap();
    assert_eq!(
        fs::read(saved.path().join("data/System.json")).unwrap(),
        edited
    );
}

#[test]
fn switching_both_ways_keeps_saves_and_backs_up_outside_changes() {
    let (_tmp, original, home) = setup(PAIR);
    let before = hash_tree(&original);
    let game_arg = original.to_str().unwrap();
    rpgt(&home, &["inject", game_arg]);
    let copy = home.join("games/ExampleGame.english");
    write(&copy.join("save/file2.rmmzsave"), b"made in load-time mode");

    // Load-time → copy: a full copy with written data files, no load-time plugin.
    let out = rpgt(&home, &["inject", "--mode", "copy", game_arg]);
    assert!(out.contains("Switched to a game copy"), "{out}");
    assert_eq!(game_choice(&home).as_object().unwrap().len(), 1);
    assert!(game_choice(&home)
        .as_object()
        .unwrap()
        .values()
        .all(|v| v["mode"] == "copy"));
    assert!(fs::read_to_string(copy.join("data/Map001.json"))
        .unwrap()
        .contains("[Hello]"));
    assert!(!plugins(&copy).contains("RPGMrtLoadTime"));
    let info = rpgt(&home, &["copy-info", game_arg]);
    assert_eq!(line("Layout:", &info), "full", "{info}");
    assert!(line("Now:", &info).contains(" 0 linked"), "{info}");
    assert_eq!(
        fs::read(copy.join("save/file2.rmmzsave")).unwrap(),
        b"made in load-time mode"
    );
    write(&copy.join("save/file3.rmmzsave"), b"made in copy mode");

    // Copy → load-time with nothing changed outside RPGT: no backup.
    let out = rpgt(&home, &["inject", "--mode", "load_time", game_arg]);
    assert!(out.contains("Switched to load-time translation"), "{out}");
    assert!(!out.contains("backed up"), "{out}");
    assert!(!copy.join(".rpgmrt-backup").exists());
    assert!(plugins(&copy).contains("RPGMrtLoadTime"));
    assert!(!fs::read_to_string(copy.join("data/Map001.json"))
        .unwrap()
        .contains("[Hello]"));
    let info = rpgt(&home, &["copy-info", game_arg]);
    assert_eq!(line("Layout:", &info), "thin", "{info}");
    for (save, bytes) in [
        ("save/file1.rmmzsave", &b"original save"[..]),
        ("save/file2.rmmzsave", b"made in load-time mode"),
        ("save/file3.rmmzsave", b"made in copy mode"),
    ] {
        assert_eq!(fs::read(copy.join(save)).unwrap(), bytes, "{save}");
    }

    // Back to copy, then change a data file outside RPGT and switch again.
    rpgt(&home, &["inject", "--mode", "copy", game_arg]);
    let edited = b"{\n\"gameTitle\": \"Edited by hand\"\n}";
    fs::write(copy.join("data/System.json"), edited).unwrap();
    let out = rpgt(&home, &["inject", "--mode", "load_time", game_arg]);
    assert!(out.contains("backed up"), "{out}");
    let backups: Vec<_> = fs::read_dir(copy.join(".rpgmrt-backup"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");
    let name = backups[0]
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(name.starts_with("data-"), "{name}");
    assert_eq!(
        fs::read(backups[0].join("data/System.json")).unwrap(),
        edited
    );
    // Only the changed file: Map001.json was RPGT's own.
    assert!(!backups[0].join("data/Map001.json").exists());
    assert_eq!(
        fs::read(copy.join("data/System.json")).unwrap(),
        fs::read(original.join("data/System.json")).unwrap()
    );
    assert_eq!(without_translation_file(hash_tree(&original)), before);
}

const LINE_TWO: &str = "さようなら";

#[test]
fn a_translation_file_from_another_player_is_taken_in_on_scan() {
    let (_tmp, original, home) = setup(PAIR);
    write(
        &original.join("data/Map002.json"),
        format!(
            "{{\n\"events\": [ null, {{ \"name\": \"e\", \"pages\": [ {{ \"list\": [ {{ \"code\": 401, \"parameters\": [ \"{LINE_TWO}\" ] }} ] }} ] }} ]\n}}"
        )
        .as_bytes(),
    );
    write(
        &home.join("cache/japanese_english.json"),
        format!(
            "{{\"{}\": \"[Hello]\", \"{}\": \"[Goodbye]\"}}",
            sha256(LINE.as_bytes()),
            sha256(LINE_TWO.as_bytes())
        )
        .as_bytes(),
    );
    let game_arg = original.to_str().unwrap();
    rpgt(&home, &["inject", game_arg]);
    assert!(original.join(FILE).is_file());
    // The file RPGT wrote itself is never taken in again.
    let out = rpgt(&home, &["scan", game_arg]);
    assert!(!out.contains("Translation file found"), "{out}");

    // Another player, with one line edited by hand, receives the file.
    let other = home.with_file_name("other-home");
    write(&other.join("config.json"), PAIR.as_bytes());
    rpgt(
        &other,
        &[
            "edit",
            game_arg,
            "--set",
            &sha256(LINE.as_bytes()),
            "Edited by hand",
        ],
    );
    let out = rpgt(&other, &["scan", game_arg]);
    assert!(
        out.contains("Translation file found beside the game: 1 lines taken in"),
        "{out}"
    );
    let cache = fs::read_to_string(other.join("cache/japanese_english.json")).unwrap();
    assert!(cache.contains("[Goodbye]"), "{cache}");
    assert!(
        cache.contains("Edited by hand") && !cache.contains("[Hello]"),
        "{cache}"
    );
    // Taken in once: the next scan finds nothing new.
    let out = rpgt(&other, &["scan", game_arg]);
    assert!(!out.contains("Translation file found"), "{out}");
}
