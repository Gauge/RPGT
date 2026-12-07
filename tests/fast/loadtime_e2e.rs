//! Load-time mode end to end: `rpgt inject --mode load_time` on a synthetic
//! MZ game writes the translation file beside the game's executable and
//! nothing else in the game folder, keeps the copy's data files original, and
//! installs the plugin after text fit. A game folder that can't be written
//! keeps the file in the working copy instead.

use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let parent = std::env::temp_dir();
        for index in 0.. {
            let path = parent.join(format!("rpgt-lt-{tag}-{}-{index}", std::process::id()));
            if fs::create_dir(&path).is_ok() {
                return Self(path);
            }
        }
        unreachable!()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = make_writable(&self.0.join("Game"));
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

fn make_writable(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return set_mode(path, 0o755);
    #[cfg(not(unix))]
    {
        let mut permissions = fs::metadata(path)?.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)
    }
}

const LINE: &str = "こんにちは";
const CHOICE: &str = "はい";
const ITEM: &str = "薬草";
const ITEM_HELP: &str = "体力を回復する";
const MAP_NAME: &str = "森の道";
const COMMAND: &str = "アイテム";
const MENU_LABEL: &str = "メニュー";
const MENU_HELP: &str = "メニューを開きます。";
const CSV_LINE: &str = "こんにちは、元気ですか。";

fn game(root: &Path) {
    write(&root.join("js/rmmz_core.js"), "// core\n");
    write(&root.join("js/rmmz_objects.js"), "// objects\n");
    write(
        &root.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    write(
        &root.join("js/plugins/Menu.js"),
        "/*:\n * @param Command\n * @type string\n * @param Help\n * @type multiline_string\n */\nthis.addCommand(parameters.Command, 'menu');\nthis.drawText(parameters.Help);\n",
    );
    write(
        &root.join("js/plugins/ExternMessage.js"),
        "const CsvImportor = {};\nlet ValueReferenceColumnIndex = 1;\nfunction loadCSVFile(relative) { return require(\"fs\").readFileSync(\"data/\" + relative, \"utf8\"); }\n",
    );
    write(
        &root.join("js/plugins.js"),
        &format!(
            "var $plugins =\n[\n{{\"name\":\"Core\",\"status\":true,\"description\":\"\",\"parameters\":{{}}}},\n{{\"name\":\"Menu\",\"status\":true,\"description\":\"\",\"parameters\":{{\"Command\":\"{MENU_LABEL}\",\"Help\":\"{MENU_HELP}\"}}}},\n{{\"name\":\"ExternMessage\",\"status\":true,\"description\":\"\",\"parameters\":{{\"Csv File Path\":\"[\\\"unique/scene.csv\\\"]\",\"Csv File Encode\":\"utf-8\",\"Default Reference Column Index\":\"1\",\"Line Max\":\"4\"}}}}\n];\n"
        ),
    );
    write(
        &root.join("data/unique/scene.csv"),
        &format!("\u{feff}greeting,{CSV_LINE}\r\n"),
    );
    write(
        &root.join("data/System.json"),
        &format!(
            "{{\n\"gameTitle\": \"題名\",\n\"terms\": {{\n\"commands\": [\"{COMMAND}\"],\n\"messages\": {{\"obtainItem\": \"%1を手に入れた！\"}}\n}}\n}}"
        ),
    );
    write(
        &root.join("data/Items.json"),
        &format!(
            "[\nnull,\n{{\"id\":1,\"name\":\"{ITEM}\",\"description\":\"{ITEM_HELP}\",\"note\":\"\"}}\n]"
        ),
    );
    write(
        &root.join("data/Map002.json"),
        &format!(
            "{{\n\"displayName\": \"{MAP_NAME}\",\n\"events\": [null,\n{{\"name\":\"EV001\",\"pages\":[{{\"list\":[\n{{\"code\":101,\"indent\":0,\"parameters\":[\"\",0,0,2,\"\"]}},\n{{\"code\":401,\"indent\":0,\"parameters\":[\"{LINE}\"]}},\n{{\"code\":102,\"indent\":0,\"parameters\":[[\"{CHOICE}\",\"いいえ\"],1,0,2,0]}},\n{{\"code\":0,\"indent\":0,\"parameters\":[]}}\n]}}]}}\n]\n}}"
        ),
    );
}

fn home(root: &Path, mode: &str, help: &str) {
    let mut entries = String::new();
    for (source, answer) in [
        (LINE, "Hello"),
        (CHOICE, "Yes"),
        (ITEM, "Herb"),
        (ITEM_HELP, help),
        (MAP_NAME, "Forest Road"),
        (COMMAND, "Items"),
        ("題名", "Title"),
        ("%1を手に入れた！", "Obtained %1!"),
        (MENU_LABEL, "Menu"),
        (MENU_HELP, "Opens the menu."),
        (CSV_LINE, "Hello, how are you?"),
    ] {
        if !entries.is_empty() {
            entries.push(',');
        }
        entries.push_str(&format!(
            "\"{}\": \"{answer}\"",
            sha256_hex(source.as_bytes())
        ));
    }
    write(
        &root.join("config.json"),
        &format!(
            "{{\"source_language\": \"Japanese\", \"target_language\": \"English\", \"translation_mode\": \"{mode}\"}}"
        ),
    );
    write(
        &root.join("cache/japanese_english.json"),
        &format!("{{{entries}}}"),
    );
}

fn rpgt(home: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(args)
        .env("RPGMRT_HOME", home)
        .output()
        .expect("run rpgt");
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{args:?} failed:\n{text}");
    text
}

fn extern_message_peer(peer: Option<&str>) -> (String, Value) {
    let scratch = Scratch::new("peer-csv");
    let game_dir = scratch.0.join("Game");
    let home_dir = scratch.0.join("home");
    game(&game_dir);
    home(&home_dir, "load_time", "Restores health");
    let plugins = game_dir.join("js/plugins.js");
    let source = fs::read_to_string(&plugins).unwrap();
    write(
        &plugins,
        &source.replace(
            r#"unique/scene.csv\"]"#,
            r#"unique/scene.csv\",\"peer.csv\"]"#,
        ),
    );
    if let Some(contents) = peer {
        write(&game_dir.join("data/peer.csv"), contents);
    }
    let out = rpgt(&home_dir, &["inject", game_dir.to_str().unwrap()]);
    let table = game_dir.join(&translation_files(&game_dir)[0]);
    let data = serde_json::from_slice(&fs::read(table).unwrap()).unwrap();
    (out, data)
}

#[test]
fn refuses_extern_message_edits_if_a_peer_is_malformed() {
    let (out, data) = extern_message_peer(Some("id,\"unterminated"));
    assert!(
        out.contains("could not check peer message IDs in peer.csv"),
        "{out}"
    );
    assert!(data["files"]["data/unique/scene.csv"].is_null(), "{data}");
}

#[test]
fn keeps_extern_message_edits_if_a_peer_is_missing() {
    let (out, data) = extern_message_peer(None);
    assert!(out.contains("peer.csv"), "{out}");
    assert_eq!(
        data["files"]["data/unique/scene.csv"][0]["op"], "cell",
        "{data}"
    );
}

fn snapshot(root: &Path) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                files.insert(name, sha256_hex(&fs::read(&path).unwrap()));
            }
        }
    }
    files
}

fn translation_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("rpgmrt-translation."))
        .collect();
    names.sort();
    names
}

fn plugin_names(copy: &Path) -> Vec<String> {
    let raw = fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    let body = raw.split_once('=').unwrap().1.trim().trim_end_matches(';');
    serde_json::from_str::<Vec<Value>>(body)
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn load_time_mode_writes_only_the_translation_file_into_the_game() {
    let tmp = Scratch::new("e2e");
    let game_dir = tmp.0.join("Game");
    let app = tmp.0.join("home");
    game(&game_dir);
    home(&app, "load_time", "Restores health.");
    let before = snapshot(&game_dir);

    let out = rpgt(&app, &["inject", game_dir.to_str().unwrap()]);
    assert!(out.contains("load-time:"), "{out}");
    let copy = app.join("games/Game.english");

    // The original gained exactly one file; nothing else changed.
    let names = translation_files(&game_dir);
    assert_eq!(names.len(), 1, "{names:?}");
    let name = names[0].clone();
    assert!(name.ends_with(".json"), "{name}");
    let mut after = snapshot(&game_dir);
    after.remove(&name);
    assert_eq!(before, after);

    // The copy's data files stay original.
    for file in ["data/System.json", "data/Items.json", "data/Map002.json"] {
        assert_eq!(
            fs::read(copy.join(file)).unwrap(),
            fs::read(game_dir.join(file)).unwrap(),
            "{file}"
        );
    }

    // Operations for sentences, choices and templates; labels apart.
    let file: Value = serde_json::from_slice(&fs::read(game_dir.join(&name)).unwrap()).unwrap();
    assert_eq!(file["v"], 1);
    assert_eq!(file["pair"]["source"], "Japanese");
    let ops = |data: &str| -> Vec<(String, Value)> {
        file["files"][data]
            .as_array()
            .unwrap()
            .iter()
            .map(|op| (op["at"].as_str().unwrap().to_owned(), op["to"].clone()))
            .collect()
    };
    let map = ops("data/Map002.json");
    assert!(map.contains(&(
        "/events/1/pages/0/list/1/parameters/0".into(),
        "Hello".into()
    )));
    assert!(map.contains(&(
        "/events/1/pages/0/list/2/parameters/0/0".into(),
        "Yes".into()
    )));
    assert!(!map.iter().any(|(at, _)| at == "/displayName"), "{map:?}");
    assert_eq!(
        ops("data/Items.json"),
        [("/1/description".into(), "Restores health.".into())]
    );
    assert_eq!(
        ops("data/System.json"),
        [("/terms/messages/obtainItem".into(), "Obtained %1!".into())]
    );
    for (source, answer, location) in [
        (ITEM, "Herb", "Items.json:/1/name"),
        (MAP_NAME, "Forest Road", "Map002.json:/displayName"),
        (COMMAND, "Items", "System.json:/terms/commands/0"),
        ("題名", "Title", "System.json:/gameTitle"),
    ] {
        assert_eq!(file["labels"][source]["to"], answer, "{source}");
        assert_eq!(file["labels"][source]["where"][0], location, "{source}");
    }
    assert!(file["files"][&name].is_null());
    let ops_hash = &file["files"]["data/Items.json"][0]["was"];
    assert_eq!(ops_hash.as_str().unwrap().len(), 16);

    // Plugin parameters: sentences are operations, labels are drawn.
    let params = &file["files"]["js/plugins.js"];
    assert_eq!(
        params,
        &serde_json::json!([{
            "op": "param", "plugin": "Menu", "at": "/Help",
            "was": params[0]["was"], "to": "Opens the menu."
        }]),
        "{params}"
    );
    assert_eq!(file["labels"][MENU_LABEL]["to"], "Menu");
    assert_eq!(
        file["labels"][MENU_LABEL]["where"][0],
        "js/plugins.js:Menu/Command"
    );
    // A plugin text file: one cell, located in the text and in the bytes.
    let cells = file["files"]["data/unique/scene.csv"].as_array().unwrap();
    assert_eq!(cells.len(), 1, "{cells:?}");
    let csv = fs::read_to_string(game_dir.join("data/unique/scene.csv")).unwrap();
    let units: Vec<u16> = csv.trim_start_matches('\u{feff}').encode_utf16().collect();
    let (start, end) = (
        cells[0]["start"].as_u64().unwrap() as usize,
        cells[0]["end"].as_u64().unwrap() as usize,
    );
    assert_eq!(String::from_utf16(&units[start..end]).unwrap(), CSV_LINE);
    let bytes = fs::read(game_dir.join("data/unique/scene.csv")).unwrap();
    let (bstart, bend) = (
        cells[0]["bstart"].as_u64().unwrap() as usize,
        cells[0]["bend"].as_u64().unwrap() as usize,
    );
    assert_eq!(&bytes[bstart..bend], CSV_LINE.as_bytes());
    assert!(cells[0]["to"]
        .as_str()
        .unwrap()
        .contains("Hello, how are you?"));
    // The copy keeps the original parameters and text file.
    assert_eq!(fs::read(copy.join("data/unique/scene.csv")).unwrap(), bytes);
    let copy_list = fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    assert!(copy_list.contains(MENU_HELP) && copy_list.contains(MENU_LABEL));

    // The plugin follows text fit and points at the file; the same script
    // runs first, before the other plugins read their parameters.
    let plugins = plugin_names(&copy);
    let fit = plugins
        .iter()
        .position(|n| n == "TranslatorTextFit")
        .unwrap();
    assert_eq!(plugins[fit + 1], "RPGMrtLoadTime", "{plugins:?}");
    let early = plugins
        .iter()
        .position(|n| n == "RPGMrtLoadTimeEarly")
        .unwrap();
    assert!(
        plugins[..early]
            .iter()
            .all(|name| name == "RPGMrtBootGuard"),
        "{plugins:?}"
    );
    assert!(copy.join("js/plugins/RPGMrtLoadTime.js").is_file());
    assert_eq!(
        fs::read(copy.join("js/plugins/RPGMrtLoadTimeEarly.js")).unwrap(),
        fs::read(copy.join("js/plugins/RPGMrtLoadTime.js")).unwrap()
    );
    let raw = fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    assert!(raw.contains(&name), "{raw}");

    // A second Translate keeps one backup of the previous version.
    home(&app, "load_time", "Restores some health.");
    rpgt(&app, &["inject", game_dir.to_str().unwrap()]);
    let names = translation_files(&game_dir);
    assert_eq!(names, [name.clone(), format!("{name}.bak")]);
    let backup: Value =
        serde_json::from_slice(&fs::read(game_dir.join(format!("{name}.bak"))).unwrap()).unwrap();
    assert_eq!(backup, file);
    let mut after = snapshot(&game_dir);
    after.remove(&name);
    after.remove(&format!("{name}.bak"));
    assert_eq!(before, after);

    // Copy mode again: the copy's files carry the translation and the
    // plugin is gone.
    let out = rpgt(
        &app,
        &["inject", "--mode", "copy", game_dir.to_str().unwrap()],
    );
    assert!(!out.contains("load-time:"), "{out}");
    assert!(!plugin_names(&copy).contains(&"RPGMrtLoadTime".to_owned()));
    assert!(!plugin_names(&copy).contains(&"RPGMrtLoadTimeEarly".to_owned()));
    let copy_list = fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    assert!(copy_list.contains("Opens the menu."), "{copy_list}");
    let items: Value =
        serde_json::from_slice(&fs::read(copy.join("data/Items.json")).unwrap()).unwrap();
    assert_eq!(items[1]["name"], "Herb");
}

#[cfg(unix)]
#[test]
fn an_unwritable_game_folder_keeps_the_file_in_the_copy() {
    let tmp = Scratch::new("readonly");
    let game_dir = tmp.0.join("Game");
    let app = tmp.0.join("home");
    game(&game_dir);
    home(&app, "copy", "Restores health.");
    // Make the copy first, then lock the game folder.
    rpgt(&app, &["inject", game_dir.to_str().unwrap()]);
    // Copy mode wrote the translation file beside the executable; this test
    // is about a folder that never had one.
    for file in translation_files(&game_dir) {
        fs::remove_file(game_dir.join(file)).unwrap();
    }
    let before = snapshot(&game_dir);
    set_mode(&game_dir, 0o555).unwrap();
    if fs::write(game_dir.join("probe"), "").is_ok() {
        // Running with privileges that ignore permissions.
        let _ = fs::remove_file(game_dir.join("probe"));
        return;
    }
    let out = rpgt(
        &app,
        &["inject", "--mode", "load_time", game_dir.to_str().unwrap()],
    );
    make_writable(&game_dir).unwrap();
    assert!(out.contains("The game folder can't be written"), "{out}");
    let copy = app.join("games/Game.english");
    assert!(translation_files(&game_dir).is_empty());
    assert_eq!(translation_files(&copy).len(), 1);
    assert_eq!(snapshot(&game_dir), before);
    let raw = fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    assert!(raw.contains(copy.to_str().unwrap()), "{raw}");
    // The copy mode run translated the copy; load-time mode restored it.
    assert_eq!(
        fs::read(copy.join("data/Items.json")).unwrap(),
        fs::read(game_dir.join("data/Items.json")).unwrap()
    );
}
