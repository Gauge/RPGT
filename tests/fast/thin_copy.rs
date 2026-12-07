//! A thin working copy end to end: `rpgt inject` with `working_copy = "thin"`
//! builds it, `copy-info` reports it, writes into it and a `--fresh` rebuild
//! leave every byte of the original as it was.

use rpgt_test_support::pin;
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
            } else if relative
                .to_string_lossy()
                .starts_with("rpgmrt-translation.")
            {
                // The translation file is the one file RPGT writes in
                // the game's folder, in both modes.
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
    pin::copy_mode(home);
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
            let path = std::env::temp_dir().join(format!("rpgt-thin-e2e-{pid}-{index}"));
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

#[test]
fn a_thin_copy_is_built_reported_rebuilt_and_never_writes_the_original() {
    let tmp = Scratch::new();
    let original = tmp.0.join("ExampleGame");
    let home = tmp.0.join("home");
    game(&original);
    write(
        &home.join("config.json"),
        br#"{"source_language": "Japanese", "target_language": "English", "working_copy": "thin"}"#,
    );
    write(
        &home.join("cache/japanese_english.json"),
        format!("{{\"{}\": \"[Hello]\"}}", sha256(LINE.as_bytes())).as_bytes(),
    );
    let before = hash_tree(&original);
    let game_arg = original.to_str().unwrap();

    let out = rpgt(&home, &["inject", game_arg]);
    assert!(out.contains("Applied"), "{out}");
    assert!(out.contains("(thin: "), "{out}");
    let copy = home.join("games/ExampleGame.english");
    let map = fs::read_to_string(copy.join("data/Map001.json")).unwrap();
    assert!(map.contains("[Hello]"), "{map}");
    assert_eq!(hash_tree(&original), before, "inject wrote the original");

    let info = rpgt(&home, &["copy-info", game_arg]);
    assert_eq!(line("Layout:", &info), "thin", "{info}");
    let now = line("Now:", &info);
    // Whatever the file system offers, data and plugins have their own files:
    // a write into them in place leaves the original alone.
    for rel in [
        "data/Map001.json",
        "js/plugins.js",
        "js/plugins/Core.js",
        "save/file1.rmmzsave",
        "index.html",
    ] {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(copy.join(rel))
            .unwrap();
        std::io::Write::write_all(&mut file, b"// plugin wrote this").unwrap();
    }
    write(&copy.join("save/file2.rmmzsave"), b"new save");
    assert_eq!(
        hash_tree(&original),
        before,
        "a write in the copy reached the original ({now})"
    );

    // Rebuild: a fresh thin copy, the copy's saves carried over.
    let out = rpgt(&home, &["inject", "--fresh", game_arg]);
    assert!(
        out.contains("carried over") && out.contains("(thin: "),
        "{out}"
    );
    assert_eq!(
        fs::read(copy.join("save/file2.rmmzsave")).unwrap(),
        b"new save"
    );
    assert!(!fs::read_to_string(copy.join("js/plugins/Core.js"))
        .unwrap()
        .contains("plugin wrote this"));
    assert_eq!(
        hash_tree(&original),
        before,
        "the rebuild wrote the original"
    );

    // Switching back to a full copy rebuilds without links.
    write(
        &home.join("config.json"),
        br#"{"source_language": "Japanese", "target_language": "English", "working_copy": "full"}"#,
    );
    let out = rpgt(&home, &["inject", "--fresh", game_arg]);
    assert!(
        out.contains("(full: ") && out.contains(", 0 linked,"),
        "{out}"
    );
    let info = rpgt(&home, &["copy-info", game_arg]);
    assert_eq!(line("Layout:", &info), "full", "{info}");
    assert!(line("Now:", &info).contains(" 0 linked"), "{info}");
    assert_eq!(hash_tree(&original), before);
}

#[test]
fn a_load_time_thin_copy_shares_everything_but_what_is_written() {
    let tmp = Scratch::new();
    let original = tmp.0.join("ExampleGame");
    let home = tmp.0.join("home");
    game(&original);
    write(
        &home.join("config.json"),
        br#"{"source_language": "Japanese", "target_language": "English", "working_copy": "thin", "translation_mode": "load_time"}"#,
    );
    write(
        &home.join("cache/japanese_english.json"),
        format!("{{\"{}\": \"[Hello]\"}}", sha256(LINE.as_bytes())).as_bytes(),
    );
    let game_arg = original.to_str().unwrap();
    let out = rpgt(&home, &["inject", game_arg]);
    assert!(out.contains("(thin: "), "{out}");
    // The translation file beside the executable is the one write to the
    // original folder; everything the game shipped is unchanged.
    let shipped = |tree: Vec<(PathBuf, String, std::time::SystemTime)>| {
        tree.into_iter()
            .filter(|(path, _, _)| !path.to_string_lossy().starts_with("rpgmrt-translation."))
            .collect::<Vec<_>>()
    };
    let info = rpgt(&home, &["copy-info", game_arg]);
    let now = line("Now:", &info);
    let counts: Vec<u64> = now
        .split(',')
        .map(|part| part.trim().split(' ').next().unwrap().parse().unwrap())
        .collect();
    let (cloned, linked, copied) = (counts[0], counts[1], counts[2]);
    // Shared: the engine, the plugin, data and assets. Own: the plugin list,
    // the page, package.json, the save, RPGT's plugins and state.
    assert!(cloned + linked >= 8, "{info}");
    assert!(
        cloned > 0 || linked > 0,
        "nothing shared on this file system: {info}"
    );
    let _ = copied;
    let map = fs::read(original.join("data/Map001.json")).unwrap();
    assert_eq!(
        fs::read(home.join("games/ExampleGame.english/data/Map001.json")).unwrap(),
        map
    );
    let before = shipped(hash_tree(&original));
    let out = rpgt(&home, &["inject", "--fresh", game_arg]);
    assert!(out.contains("(thin: "), "{out}");
    assert_eq!(shipped(hash_tree(&original)), before);
}
