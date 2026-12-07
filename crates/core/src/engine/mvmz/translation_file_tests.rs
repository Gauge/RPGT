//! The translation file after Inject: live answers into its live section,
//! the seen list in its `seen` section in both modes, mismatches into the
//! issue log, and export and import of a translation file. A synthetic MZ game in an isolated app home.

use super::*;
use crate::autofix::seen::{SeenList, Stretch};
use crate::autofix::Item;
use std::fs;
use std::process::Command;

const FIRST: &str = "村へようこそ。";
const SECOND: &str = "扉は北にある。";
const ITEM: &str = "薬草";
const ITEM_HELP: &str = "体力を回復する";

fn item(text: &str) -> Item {
    Item {
        text: text.into(),
        source: None,
        runtime_only: false,
        seen: true,
        shown: None,
    }
}

#[test]
fn merge_live_adds_only_what_changed() {
    let mut file = skeleton("MZ", "f", "Japanese", "English");
    file["files"]["data/Map001.json"] = json!([{"op": "set", "at": "/a", "was": "x", "to": "A"}]);
    file["labels"]["薬草"] = json!({"to": "Herb", "where": ["Items.json:/1/name"]});
    let same: BTreeMap<String, Value> = [(
        "data/Map001.json".to_owned(),
        json!([{"op": "set", "at": "/a", "was": "x", "to": "A"}]),
    )]
    .into();
    let labels = json!({"薬草": {"to": "Herb", "where": []}});
    let row = json!({"v": 1, "exact": ["扉", "Door"]});
    // Nothing new: no live section at all.
    assert_eq!(
        merge_live(&mut file, &same, &labels, &[]),
        LiveWritten::default()
    );
    assert!(file.get("live").is_none());
    // A changed file, a new label and a drawn row, each once.
    let changed: BTreeMap<String, Value> = [(
        "data/Map001.json".to_owned(),
        json!([{"op": "set", "at": "/a", "was": "x", "to": "B"}]),
    )]
    .into();
    let labels = json!({"薬草": {"to": "Healing herb", "where": []}});
    let written = merge_live(&mut file, &changed, &labels, &[row.clone(), row.clone()]);
    assert_eq!(
        written,
        LiveWritten {
            files: 1,
            labels: 1,
            drawn: 1
        }
    );
    assert_eq!(file["live"]["files"]["data/Map001.json"][0]["to"], "B");
    assert_eq!(file["live"]["labels"]["薬草"]["to"], "Healing herb");
    assert_eq!(file["live"]["drawn"], json!([row.clone()]));
    // The live section now says it: repeating changes nothing.
    assert_eq!(
        merge_live(&mut file, &changed, &labels, &[row]),
        LiveWritten::default()
    );
}

#[test]
fn the_translation_file_end_to_end() {
    let home = crate::runtime::tests::TestHome::new();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "engine::mvmz::translation_file::tests::translation_file_child",
            "--nocapture",
        ])
        .env("RPGMRT_HOME", home.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn game_fixture(root: &Path) {
    write(&root.join("js/rmmz_core.js"), "// core\n");
    write(&root.join("js/rmmz_objects.js"), "// objects\n");
    write(
        &root.join("Game.exe"),
        include_str!("../../../../../tests/fixtures/windows_program.bin"),
    );
    write(
        &root.join("js/plugins.js"),
        "var $plugins =\n[\n{\"name\":\"Core\",\"status\":true,\"description\":\"\",\"parameters\":{}}\n];\n",
    );
    write(
        &root.join("data/System.json"),
        "{\"gameTitle\": \"題名\", \"terms\": {\"commands\": [\"アイテム\"], \"messages\": {}}}",
    );
    write(
        &root.join("data/Items.json"),
        &json!([null, {"id": 1, "name": ITEM, "description": ITEM_HELP, "note": ""}]).to_string(),
    );
    let list = json!([
        {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, ""]},
        {"code": 401, "indent": 0, "parameters": [FIRST]},
        {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, ""]},
        {"code": 401, "indent": 0, "parameters": [SECOND]},
        {"code": 0, "indent": 0, "parameters": []},
    ]);
    write(
        &root.join("data/Map001.json"),
        &json!({"displayName": "", "events": [null, {"name": "EV001", "pages": [{"list": list}]}]})
            .to_string(),
    );
}

fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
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
                files.insert(name, fs::read(&path).unwrap());
            }
        }
    }
    files
}

fn replay(game: &Game, key: &str, ops: &Value) -> Value {
    let file = key.strip_prefix("data/").unwrap();
    let mut data = data::load_data_file(&layout::data_path(game, file))
        .unwrap()
        .0;
    let ops: Vec<loadtime::Op> = ops
        .as_array()
        .unwrap()
        .iter()
        .map(|op| loadtime::Op::from_json(op).unwrap())
        .collect();
    let (_, skipped) = loadtime::apply_ops(&mut data, &ops);
    assert!(skipped.is_empty());
    data
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn translation_file_child() {
    let home = crate::config::app_dir();
    let root = home.join("originals/Sample");
    game_fixture(&root);
    let cfg: crate::config::Settings = serde_json::from_value(json!({
        "source_language": "Japanese", "target_language": "English",
        "translation_mode": "load_time",
    }))
    .unwrap();
    let game = Game::detect(root.to_str().unwrap()).unwrap();
    let mut log = |line: &str| eprintln!("{line}");
    let mut cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
    cache.put(FIRST, "Welcome to the village.");
    cache.flush().unwrap();
    drop(cache);
    let before = snapshot(&root);
    let report = crate::flow::inject_game(
        &game,
        &cfg,
        "Japanese",
        "English",
        false,
        &mut log,
        &Default::default(),
    )
    .unwrap();
    let copy = report.workdir.clone();
    let place = Place::new(&game, "Japanese", "English");
    let path = place.existing().unwrap();
    assert_eq!(path.parent(), Some(root.as_path()));
    let built = fs::read(&path).unwrap();
    let copy_data = snapshot(&copy.join("data"));

    // ---- A live answer: operations, a label, drawn rows; atomic ----
    let mut cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
    cache.put(SECOND, "The door is to the north.");
    cache.put(ITEM_HELP, "Restores health.");
    cache.put(ITEM, "Herb");
    cache.flush().unwrap();
    let scan_cfg = crate::flow::scan_cfg(&cfg, &game).unwrap();
    let assets = game.assets();
    let ex = crate::extract::extract(&game, scan_cfg.as_ref(), assets.as_ref()).unwrap();
    let answered: BTreeSet<&str> = [SECOND, ITEM_HELP, ITEM].into();
    let rows = vec![json!({"v": 1, "exact": [SECOND, "The door is to the north."]})];
    let written = write_live(&game, &copy, &ex, &cache, &answered, &rows, &mut log).unwrap();
    assert_eq!(written.files, 2, "{written:?}");
    assert_eq!(written.labels, 1, "{written:?}");
    assert_eq!(written.drawn, 1, "{written:?}");
    let file = read(&path).unwrap();
    // The map's new list carries the earlier answer and the new one.
    let map = replay(
        &game,
        "data/Map001.json",
        &file["live"]["files"]["data/Map001.json"],
    );
    let lines: Vec<&str> = map["events"][1]["pages"][0]["list"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|command| command["code"] == 401)
        .map(|command| command["parameters"][0].as_str().unwrap())
        .collect();
    assert_eq!(
        lines,
        ["Welcome to the village.", "The door is to the north."]
    );
    let items = replay(
        &game,
        "data/Items.json",
        &file["live"]["files"]["data/Items.json"],
    );
    assert_eq!(items[1]["description"], "Restores health.");
    assert_eq!(items[1]["name"], ITEM, "a label stays original in memory");
    assert_eq!(file["live"]["labels"][ITEM]["to"], "Herb");
    assert_eq!(file["live"]["drawn"], json!(rows));
    // Written atomically, the previous version kept as the backup, no
    // temporary file left, the copy and the original untouched.
    assert_eq!(
        fs::read(root.join(format!("{}.bak", place.name))).unwrap(),
        built
    );
    let mut after = snapshot(&root);
    after.remove(&place.name);
    after.remove(&format!("{}.bak", place.name));
    assert_eq!(after, before);
    assert_eq!(snapshot(&copy.join("data")), copy_data, "nothing injected");
    // The same answers again change nothing, not even the backup.
    let bytes = fs::read(&path).unwrap();
    let again = write_live(&game, &copy, &ex, &cache, &answered, &rows, &mut log).unwrap();
    assert_eq!(again, LiveWritten::default());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    // Copy mode is unchanged: the live table.
    let mut copy_cfg = cfg.clone();
    copy_cfg.insert("translation_mode".into(), "copy".into());
    publish_live(
        &game, &copy_cfg, &copy, &ex, &cache, &answered, &rows, &mut log,
    )
    .unwrap();
    assert!(crate::game_store::copy_path(copy.as_ref(), crate::game_store::LIVE_TABLE).is_file());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::remove_file(crate::game_store::copy_path(
        copy.as_ref(),
        crate::game_store::LIVE_TABLE,
    ))
    .unwrap();
    drop(cache);

    // ---- The seen list in both modes, carried when the mode changes ----
    let mut list = SeenList::for_game(&game.path, "Japanese", "English", false).unwrap();
    list.add(&[item("一"), item("二")]).unwrap();
    list.set_stretch(Some(Stretch { done: 3, total: 5 }))
        .unwrap();
    list.flush();
    let seen_json = crate::observe::coverage_dir(&game.path, "Japanese", "English")
        .unwrap()
        .join(crate::autofix::seen::FILE_NAME);
    assert!(seen_json.is_file());
    drop(list);
    // A Translate-queued mismatch shares the section and is left alone.
    update(
        &place,
        || unreachable!(),
        |json| {
            json["seen"] =
                json!([{"where": "data/Map001.json:/events/1", "state": "queued", "tries": 1}]);
            Ok(true)
        },
    )
    .unwrap();
    let before_loadtime = fs::read(&path).unwrap();
    let mut list = SeenList::for_game(&game.path, "Japanese", "English", true).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list.stretch(), Some(Stretch { done: 3, total: 5 }));
    assert!(seen_json.is_file(), "kept in seen.json during play");
    assert_eq!(
        fs::read(&path).unwrap(),
        before_loadtime,
        "opening in load-time mode does not rewrite the translation file"
    );
    list.settle(&["一".into()], &["二".into()]).unwrap();
    list.flush();
    assert_eq!(
        fs::read(&path).unwrap(),
        before_loadtime,
        "settling seen lines during play does not rewrite the translation file"
    );
    // Syncing at session end writes the seen list into the translation file
    // (preserving Translate's mismatch entries) and retires seen.json.
    list.sync().unwrap();
    assert!(
        !seen_json.exists(),
        "retired once synced to the translation file"
    );
    let seen = read(&path).unwrap()["seen"].clone();
    assert_eq!(seen.as_array().unwrap().len(), 2, "{seen}");
    assert_eq!(seen[0]["where"], "data/Map001.json:/events/1");
    assert_eq!(seen[1]["text"], "二");
    assert_eq!(seen[1]["state"], "failed");
    assert_eq!(seen[1]["tries"], 1);
    // Read back as after a restart, then a rebuild keeps it.
    drop(list);
    assert_eq!(
        SeenList::peek(&game.path, "Japanese", "English", true)
            .unwrap()
            .0,
        1
    );
    crate::flow::inject_game(
        &game,
        &cfg,
        "Japanese",
        "English",
        false,
        &mut log,
        &Default::default(),
    )
    .unwrap();
    let rebuilt = read(&path).unwrap();
    assert!(rebuilt.get("live").is_none(), "folded into the operations");
    assert!(rebuilt["files"]["data/Items.json"].is_array());
    assert_eq!(rebuilt["labels"][ITEM]["to"], "Herb");
    assert!(rebuilt["seen"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["text"] == "二"));
    // Back to copy mode: the list moves to seen.json.
    let list = SeenList::for_game(&game.path, "Japanese", "English", false).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list.entries()[0].tries, 1);
    assert!(seen_json.is_file());
    assert!(!read(&path).unwrap()["seen"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry.get("text").is_some()));
    drop(list);

    // ---- Mismatches reach the issue log, each once ----
    let plugin_log = crate::game_store::copy_path(copy.as_ref(), loadtime::LOG_FILE);
    fs::write(
        &plugin_log,
        concat!(
            "{\"v\":1,\"kind\":\"timing\",\"file\":\"data/Map001.json\",\"ms\":1}\n",
            "{\"v\":1,\"kind\":\"mismatch\",\"file\":\"data/Map001.json\",\"at\":\"/events/1/pages/0/list\",\"op\":\"splice\"}\n",
            "{\"v\":1,\"kind\":\"mismatch\",\"file\":\"data/Items.json\",\"at\":\"/1/description\",\"op\":\"set\",\"live\":true}\n",
        ),
    )
    .unwrap();
    assert_eq!(report_mismatches(&game.path, &copy).unwrap(), 2);
    assert_eq!(report_mismatches(&game.path, &copy).unwrap(), 0);
    let issues_path = crate::config::app_dir()
        .join("diagnostics/play")
        .join(crate::cache::game_key(&game.path).unwrap())
        .join("issues.jsonl");
    let issues: Vec<Value> = fs::read_to_string(&issues_path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(issues.len(), 2);
    assert!(issues
        .iter()
        .all(|issue| issue["kind"] == "load-time-mismatch"));
    assert_eq!(issues[0]["source"]["data_file"], "data/Map001.json");
    assert_eq!(issues[1]["mechanism"]["stage"], "live-answer");
    assert_eq!(issues[0]["fingerprint"].as_str().unwrap().len(), 16);
    // The next rebuild queues them in `seen` and starts the log afresh.
    crate::flow::inject_game(
        &game,
        &cfg,
        "Japanese",
        "English",
        false,
        &mut log,
        &Default::default(),
    )
    .unwrap();
    assert!(!plugin_log.exists());
    assert!(read(&path).unwrap()["seen"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["where"] == "data/Items.json:/1/description"));

    // ---- A copy of the file, imported, installs it and fills the cache ----
    let out = home.join("shared/translation.json");
    fs::create_dir_all(out.parent().unwrap()).unwrap();
    fs::copy(&path, &out).unwrap();
    crate::cache::clear_pair("Japanese", "English").unwrap();
    fs::remove_file(&path).unwrap();
    let imported = import(&game.path, &out, &cfg).unwrap();
    assert_eq!(imported.path, path);
    assert!(imported.fingerprint_matches);
    assert_eq!(fs::read(&path).unwrap(), fs::read(&out).unwrap());
    let cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
    assert_eq!(cache.get(ITEM), Some("Herb"), "labels come back");
    assert_eq!(
        cache.get(ITEM_HELP),
        Some("Restores health."),
        "whole-line sets come back"
    );
    assert_eq!(cache.get(FIRST), Some("Welcome to the village."));
    drop(cache);

    let mut after = snapshot(&root);
    after.remove(&place.name);
    after.remove(&format!("{}.bak", place.name));
    assert_eq!(
        after, before,
        "the original only gained the translation file"
    );
}

#[test]
fn seen_list_deferred_during_play_crash_and_end() {
    let home = crate::runtime::tests::TestHome::new();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "engine::mvmz::translation_file::tests::seen_list_deferred_child",
            "--nocapture",
        ])
        .env("RPGMRT_HOME", home.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[ignore = "invoked by seen_list_deferred_during_play_crash_and_end with an isolated RPGMRT_HOME"]
fn seen_list_deferred_child() {
    use crate::autofix::seen::{SeenEntry, SeenRecord, SeenStore};
    use crate::autofix::Session;

    let home = crate::config::app_dir();
    let root = home.join("game");
    game_fixture(&root);
    let game = Game::detect(root.to_str().unwrap()).unwrap();
    let cfg: crate::config::Settings = serde_json::from_value(json!({
        "source_language": "Japanese",
        "target_language": "English",
        "translation_mode": "load_time",
        "working_copy": "thin",
    }))
    .unwrap();
    let mut log = |_: &str| {};

    let mut cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
    cache.put(FIRST, "Welcome to the village.");
    cache.put(ITEM, "Herb");
    cache.flush().unwrap();
    drop(cache);

    let copy = crate::flow::inject_game(
        &game,
        &cfg,
        "Japanese",
        "English",
        false,
        &mut log,
        &Default::default(),
    )
    .unwrap()
    .workdir;
    let place = Place::new(&game, "Japanese", "English");
    let path = place.existing().expect("translation file written");
    let seen_json = crate::observe::coverage_dir(&game.path, "Japanese", "English")
        .unwrap()
        .join(crate::autofix::seen::FILE_NAME);

    // ---- 1. During play: seen-list changes do not touch the translation file;
    //         publishing a live answer writes it with the current seen list ----
    let before_bytes = fs::read(&path).unwrap();
    let before_mtime = fs::metadata(&path).unwrap().modified().unwrap();
    let mut session = Session::resume(&game, &copy, ("Japanese", "English"), true, &mut log);
    for i in 0..25 {
        session.seen.add(&[item(&format!("未訳の行{i}"))]).unwrap();
    }
    session
        .seen
        .settle(&["未訳の行0".into()], &["未訳の行1".into()])
        .unwrap();
    session.seen.remove(&["未訳の行2".into()]).unwrap();
    session
        .seen
        .set_stretch(Some(Stretch { done: 4, total: 27 }))
        .unwrap();
    session.seen.flush();
    assert_eq!(
        fs::read(&path).unwrap(),
        before_bytes,
        "seen-list updates during play must not rewrite the translation file"
    );
    assert_eq!(
        fs::metadata(&path).unwrap().modified().unwrap(),
        before_mtime,
        "seen-list updates during play must not change translation file mtime"
    );
    assert!(seen_json.is_file(), "seen-list updates go to seen.json");

    // Publish a live answer: the translation file is written anyway, and gets
    // the current seen list + stretch in the same write.
    let mut cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
    cache.put(ITEM_HELP, "Restores health.");
    cache.flush().unwrap();
    let scan_cfg = crate::flow::scan_cfg(&cfg, &game).unwrap();
    let assets = game.assets();
    let ex = crate::extract::extract(&game, scan_cfg.as_ref(), assets.as_ref()).unwrap();
    let answered: BTreeSet<&str> = [ITEM_HELP].into();
    let rows = vec![json!({"v": 1, "exact": [SECOND, "The door is north."]})];
    publish_live(&game, &cfg, &copy, &ex, &cache, &answered, &rows, &mut log).unwrap();
    drop(cache);

    let after_live = read(&path).unwrap();
    assert_ne!(fs::read(&path).unwrap(), before_bytes);
    assert_eq!(
        after_live["live"]["drawn"],
        json!([{"v": 1, "exact": [SECOND, "The door is north."]}])
    );
    let live_seen = after_live["seen"].as_array().unwrap();
    assert_eq!(live_seen.len(), 23, "25 added - 1 done - 1 removed");
    assert_eq!(after_live["stretch"], json!({"done": 4, "total": 27}));
    assert!(live_seen
        .iter()
        .any(|entry| entry["text"] == "未訳の行1" && entry["state"] == "failed"));

    // Adding another seen line after live publish still does not rewrite it.
    let after_live_bytes = fs::read(&path).unwrap();
    let after_live_mtime = fs::metadata(&path).unwrap().modified().unwrap();
    session.seen.add(&[item("追加の行")]).unwrap();
    session.seen.flush();
    assert_eq!(fs::read(&path).unwrap(), after_live_bytes);
    assert_eq!(
        fs::metadata(&path).unwrap().modified().unwrap(),
        after_live_mtime
    );

    // ---- 2. Simulated crash (no session end): next session resumes all lines ----
    drop(session);
    assert_eq!(
        fs::read(&path).unwrap(),
        after_live_bytes,
        "dropping a session (crash) does not rewrite the translation file"
    );
    let (peek_count, peek_stretch) =
        SeenList::peek(&game.path, "Japanese", "English", true).unwrap();
    assert_eq!(peek_count, 24);
    assert_eq!(peek_stretch, Stretch { done: 4, total: 28 });

    let mut resumed = Session::resume(&game, &copy, ("Japanese", "English"), true, &mut log);
    assert_eq!(resumed.seen.len(), 24);
    assert!(resumed
        .seen
        .entries()
        .iter()
        .any(|entry| entry.text == "追加の行"));
    assert_eq!(resumed.seen.stretch(), Some(Stretch { done: 4, total: 27 }));

    // Also verify crash after emptying the seen list: settled lines do not resurrect.
    resumed.seen.clear().unwrap();
    resumed.seen.flush();
    drop(resumed);
    assert_eq!(
        SeenList::peek(&game.path, "Japanese", "English", true)
            .unwrap()
            .0,
        0
    );
    let resumed_empty = Session::resume(&game, &copy, ("Japanese", "English"), true, &mut log);
    assert_eq!(resumed_empty.seen.len(), 0);
    resumed_empty.end(false, &mut log);
    assert!(!seen_json.exists());

    // ---- 3. Session end and Inject produce byte-identical output to the old code ----
    // Seed a Translate-queued `where` entry to verify it is preserved identically.
    update(
        &place,
        || unreachable!(),
        |json| {
            json["seen"] =
                json!([{"where": "data/Map001.json:/events/1", "state": "queued", "tries": 1}]);
            Ok(true)
        },
    )
    .unwrap();
    let baseline = fs::read(&path).unwrap();

    // Part A: Session::end writes byte-identical translation file.
    let mut session = Session::resume(&game, &copy, ("Japanese", "English"), true, &mut log);
    session
        .seen
        .add(&[item("甲"), item("乙"), item("丙")])
        .unwrap();
    session.seen.settle(&["甲".into()], &["乙".into()]).unwrap();
    session.seen.flush();
    assert_eq!(fs::read(&path).unwrap(), baseline);
    session.end(false, &mut log);
    assert!(!seen_json.exists());
    let from_session_end = fs::read(&path).unwrap();

    // Reproduce the exact same state using TranslationFileStore::save directly
    // (what the old code wrote) on the baseline file.
    fs::write(&path, &baseline).unwrap();
    let expected_record = SeenRecord {
        entries: vec![
            SeenEntry {
                text: "乙".into(),
                source: None,
                runtime_only: false,
                seen: true,
                tries: 1,
                shown: None,
            },
            SeenEntry {
                text: "丙".into(),
                source: None,
                runtime_only: false,
                seen: true,
                tries: 0,
                shown: None,
            },
        ],
        stretch: Some(Stretch { done: 0, total: 0 }),
    };
    TranslationFileStore::for_game(&game.path, "Japanese", "English")
        .save(&expected_record)
        .unwrap();
    let from_old_code = fs::read(&path).unwrap();
    assert_eq!(
        from_session_end, from_old_code,
        "session end must write bytes identical to the old code"
    );

    // Part B: Inject (`rebuild`) with unsynced seen.json produces byte-identical output.
    let mut crashed = SeenList::for_game(&game.path, "Japanese", "English", true).unwrap();
    crashed.add(&[item("丁")]).unwrap();
    crashed.flush();
    drop(crashed);
    assert_eq!(fs::read(&path).unwrap(), from_old_code);

    crate::flow::inject_game(
        &game,
        &cfg,
        "Japanese",
        "English",
        false,
        &mut log,
        &Default::default(),
    )
    .unwrap();
    let from_inject_with_seen_json = fs::read(&path).unwrap();

    // Compare against Inject when the same entries were already in the
    // translation file and seen.json did not exist (old code path).
    let _ = fs::remove_file(&seen_json);
    crate::flow::inject_game(
        &game,
        &cfg,
        "Japanese",
        "English",
        false,
        &mut log,
        &Default::default(),
    )
    .unwrap();
    let from_inject_old_path = fs::read(&path).unwrap();
    assert_eq!(
        from_inject_with_seen_json, from_inject_old_path,
        "Inject with deferred seen.json must write bytes identical to the old code"
    );
    let rebuilt_seen = read(&path).unwrap()["seen"].clone();
    assert!(rebuilt_seen
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["text"] == "丁"));
}

#[test]
fn affected_files_parses_each_file_once_across_many_positions() {
    let home = crate::runtime::tests::TestHome::new();
    let root = home.path().join("game");
    let copy = home.path().join("copy");
    fs::create_dir_all(root.join("data")).unwrap();
    fs::create_dir_all(root.join("js")).unwrap();
    fs::create_dir_all(&copy).unwrap();
    fs::write(root.join("js/rmmz_core.js"), "// MZ\n").unwrap();
    fs::write(root.join("js/plugins.js"), "var $plugins = [];\n").unwrap();
    fs::write(
        root.join("data/System.json"),
        r#"{"gameTitle":"","terms":{"basic":[],"commands":[],"params":[],"messages":{}}}"#,
    )
    .unwrap();
    let repeated = "同じセリフが何度も現れる。";
    let make_list = |n: usize| -> Value {
        let mut list: Vec<Value> = (0..n)
            .map(|_| json!({"code": 401, "indent": 0, "parameters": [repeated]}))
            .collect();
        list.push(json!({"code": 0, "indent": 0, "parameters": []}));
        Value::Array(list)
    };
    fs::write(
        root.join("data/CommonEvents.json"),
        serde_json::to_string(&json!([null, {"id": 1, "name": "CE1", "list": make_list(50)}]))
            .unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("data/Map001.json"),
        serde_json::to_string(&json!({
            "displayName": "",
            "events": [null, {"id": 1, "name": "EV1", "pages": [{"list": make_list(30)}]}]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("data/Map002.json"),
        serde_json::to_string(&json!({
            "displayName": "",
            "events": [null, {"id": 1, "name": "EV1", "pages": [{"list": make_list(20)}]}]
        }))
        .unwrap(),
    )
    .unwrap();

    let game = Game::detect(root.to_str().unwrap()).unwrap();
    let cfg = Settings::default();
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let assets = game.assets();
    let ex = crate::extract::extract(&game, scancfg.as_ref(), assets.as_ref()).unwrap();
    assert_eq!(
        ex.locations
            .iter()
            .filter(|(_, _, s)| s == repeated)
            .count(),
        100,
        "fixture should place the line at 100 positions across 3 files"
    );

    let answered = BTreeSet::from([repeated]);
    let (files, reads) =
        crate::engine::snapshot::count_disk_reads(|| affected_files(&game, &ex, &answered));
    let expected: BTreeSet<String> = ["CommonEvents.json", "Map001.json", "Map002.json"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(files, expected);
    for name in &expected {
        let path = layout::data_path(&game, name);
        assert_eq!(
            reads.get(&path).copied().unwrap_or(0),
            1,
            "affected_files must parse {name} once, not once per position"
        );
    }

    let cache_path = home.path().join("cache.json");
    let mut cache = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
    cache.put(repeated, "The same line appears many times.");
    let mut quiet = |_: &str| {};
    let (_, write_reads) = crate::engine::snapshot::count_disk_reads(|| {
        write_live(&game, &copy, &ex, &cache, &answered, &[], &mut quiet).unwrap()
    });
    for name in &expected {
        let path = layout::data_path(&game, name);
        assert_eq!(
            write_reads.get(&path).copied().unwrap_or(0),
            1,
            "write_live must parse {name} at most once per publish"
        );
    }
}

#[test]
fn parallel_and_sequential_live_files_produce_identical_output_and_conflicts() {
    let home = crate::runtime::tests::TestHome::new();
    let root = home.path().join("game");
    let copy = home.path().join("copy");
    fs::create_dir_all(root.join("data")).unwrap();
    fs::create_dir_all(root.join("js")).unwrap();
    fs::create_dir_all(&copy).unwrap();
    fs::write(root.join("js/rmmz_core.js"), "// MZ\n").unwrap();
    fs::write(root.join("js/plugins.js"), "var $plugins = [];\n").unwrap();
    fs::write(
        root.join("data/System.json"),
        r#"{"gameTitle":"","terms":{"basic":[],"commands":[],"params":[],"messages":{}}}"#,
    )
    .unwrap();
    let shared_label = "薬草";
    let map_label = "古い森";
    let line_a = "村の広場へようこそ。";
    let line_b = "森の奥に塔が見える。";
    fs::write(
        root.join("data/Items.json"),
        serde_json::to_string(&json!([
            null,
            {"id": 1, "name": shared_label, "description": "", "note": ""}
        ]))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("data/Weapons.json"),
        serde_json::to_string(&json!([
            null,
            {"id": 1, "name": shared_label, "description": "", "note": ""}
        ]))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("data/Map001.json"),
        serde_json::to_string(&json!({
            "displayName": map_label,
            "events": [null, {"id": 1, "name": "EV1", "pages": [{"list": [
                {"code": 401, "indent": 0, "parameters": [line_a]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        root.join("data/Map002.json"),
        serde_json::to_string(&json!({
            "displayName": map_label,
            "events": [null, {"id": 1, "name": "EV1", "pages": [{"list": [
                {"code": 401, "indent": 0, "parameters": [line_b]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]}]
        }))
        .unwrap(),
    )
    .unwrap();

    let game = Game::detect(root.to_str().unwrap()).unwrap();
    let cfg = Settings::default();
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let assets = game.assets();
    let ex = crate::extract::extract(&game, scancfg.as_ref(), assets.as_ref()).unwrap();

    let cache_path = home.path().join("cache.json");
    let mut cache = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
    cache.put(shared_label, "Herb");
    cache.put(map_label, "Old Forest");
    cache.put(line_a, "Welcome to the village square.");
    cache.put(line_b, "A tower is visible deep in the forest.");
    cache.flush().unwrap();
    // Give Weapons.json:/1/name a distinct scene override so merging Items.json
    // and Weapons.json produces a real label conflict.
    let weapon_loc = ex
        .locations
        .iter()
        .find(|(file, _, src)| file == "Weapons.json" && src == shared_label)
        .expect("weapon label location");
    let loc_key = crate::cache::location_key(&weapon_loc.0, &weapon_loc.1, None);
    let mut scene_edits = BTreeMap::from([(
        loc_key,
        crate::cache::SceneEdit {
            expected: None,
            value: crate::cache::Override {
                source: crate::rpgmaker::text_key(shared_label),
                entry: crate::cache::Entry::new(
                    "Healing Herb",
                    crate::cache::Provenance::new(crate::cache::Pass::Improved, None, false),
                ),
            },
        },
    )]);
    cache
        .publish_scene(&game.path, std::mem::take(&mut scene_edits))
        .unwrap();
    cache.read_game_overrides(&game.path).unwrap();

    let answered = BTreeSet::from([shared_label, map_label, line_a, line_b]);
    let files = affected_files(&game, &ex, &answered);
    assert_eq!(files.len(), 4);

    let (seq_ops, seq_labels) =
        collect_live_files(&game, &copy, &ex, &cache, &files, false).unwrap();
    let (par_ops, par_labels) =
        collect_live_files(&game, &copy, &ex, &cache, &files, true).unwrap();

    assert_eq!(
        seq_labels.conflicts, 1,
        "fixture must exercise cross-file label conflict counting"
    );
    assert_eq!(seq_labels.conflicts, par_labels.conflicts);

    let mut seq_file = skeleton("MZ", "fp", "Japanese", "English");
    let mut par_file = skeleton("MZ", "fp", "Japanese", "English");
    merge_live(&mut seq_file, &seq_ops, &seq_labels.to_json(), &[]);
    merge_live(&mut par_file, &par_ops, &par_labels.to_json(), &[]);
    assert_eq!(
        serde_json::to_vec(&seq_file).unwrap(),
        serde_json::to_vec(&par_file).unwrap(),
        "parallel and sequential live file processing must produce byte-identical translation files"
    );
}
