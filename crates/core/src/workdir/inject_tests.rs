use super::*;
use serde_json::json;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rpgt-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn parallel_inject_and_loadtime_build_are_byte_identical_to_single_thread() {
    let root = scratch("parallel-determinism");
    let game_dir = root.join("game");
    let data_dir = game_dir.join("data");
    let js_dir = game_dir.join("js");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(&js_dir).unwrap();
    std::fs::write(game_dir.join("game.rmmzproject"), "RPGMZ 1.0.0").unwrap();

    let system = json!({
        "gameTitle": "テストゲーム",
        "currencyUnit": "円",
        "elements": ["", "炎", "氷"],
        "skillTypes": ["", "魔法"],
        "weaponTypes": ["", "剣"],
        "armorTypes": ["", "盾"],
        "equipTypes": ["", "武器"],
        "terms": {
            "basic": ["レベル", "Lv"],
            "commands": ["戦う", "逃げる"],
            "params": ["最大HP"],
            "messages": {"obtainItem": "%1を手に入れた！"}
        }
    });
    std::fs::write(data_dir.join("System.json"), system.to_string()).unwrap();
    std::fs::write(
        data_dir.join("Actors.json"),
        json!([null, {"id": 1, "name": "アリス", "nickname": "勇者", "profile": "旅の少女です。"}])
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        data_dir.join("Items.json"),
        json!([null, {"id": 1, "name": "薬草", "description": "体力を少し回復します。"}])
            .to_string(),
    )
    .unwrap();
    std::fs::write(
        data_dir.join("CommonEvents.json"),
        json!([
            null,
            {
                "id": 1,
                "name": "Intro",
                "list": [
                    {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "アリス"]},
                    {"code": 401, "indent": 0, "parameters": ["おはようございます。"]},
                    {"code": 401, "indent": 0, "parameters": ["今日はいい天気ですね。"]},
                    {"code": 102, "indent": 0, "parameters": [["戦う", "逃げる"], 1, 0, 2, 0]},
                    {"code": 0, "indent": 0, "parameters": []}
                ]
            }
        ])
        .to_string(),
    )
    .unwrap();
    for i in 1..=12 {
        let map = json!({
            "displayName": format!("森{i}"),
            "events": [
                null,
                {
                    "id": 1,
                    "pages": [{
                        "list": [
                            {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "アリス"]},
                            {"code": 401, "indent": 0, "parameters": [format!("マップ{i}の会話です。")]},
                            {"code": 0, "indent": 0, "parameters": []}
                        ]
                    }]
                }
            ]
        });
        std::fs::write(data_dir.join(format!("Map{i:03}.json")), map.to_string()).unwrap();
    }
    std::fs::write(
        js_dir.join("plugins.js"),
        concat!(
            "var $plugins =\n[\n",
            "{\"name\":\"Menu\",\"status\":true,\"description\":\"\",\"parameters\":",
            "{\"Command\":\"薬草\",\"Help\":\"メニューを開きます。\",",
            "\"List\":\"[\\\"{\\\\\\\"Title\\\\\\\":\\\\\\\"設定画面を開きます。\\\\\\\"}\\\"]\"}}\n",
            "];\n",
        ),
    )
    .unwrap();

    let g = Game {
        path: game_dir.clone(),
        engine: crate::engine::EngineKind::Mz,
        exe: None,
        title: "Test".into(),
        js_base: "js".into(),
        data_base: "data".into(),
    };
    let assets = g.assets();
    let scfg = crate::flow::scan_cfg(&Default::default(), &g).unwrap();
    let ex = crate::extract::extract(&g, scfg.as_ref(), assets.as_ref()).unwrap();

    let mut cache =
        crate::cache::TranslationCache::at(root.join("cache.json"), "Japanese", "English").unwrap();
    for (src, dst) in [
        ("テストゲーム", "Test Game"),
        ("円", "G"),
        ("炎", "Fire"),
        ("氷", "Ice"),
        ("魔法", "Magic"),
        ("剣", "Sword"),
        ("盾", "Shield"),
        ("武器", "Weapon"),
        ("レベル", "Level"),
        ("戦う", "Fight"),
        ("逃げる", "Escape"),
        ("最大HP", "Max HP"),
        ("%1を手に入れた！", "Obtained %1!"),
        ("アリス", "Alice"),
        ("勇者", "Hero"),
        ("旅の少女です。", "A traveling girl."),
        ("薬草", "Herb"),
        ("体力を少し回復します。", "Restores a little HP."),
        (
            "おはようございます。\n今日はいい天気ですね。",
            "Good morning.\nNice weather today.\nLet us go.",
        ),
        ("メニューを開きます。", "Opens the menu."),
        ("設定画面を開きます。", "Opens the settings screen."),
    ] {
        cache.put(src, dst);
    }
    for i in 1..=12 {
        cache.put(&format!("森{i}"), &format!("Forest {i}"));
        cache.put(
            &format!("マップ{i}の会話です。"),
            &format!("Dialogue on map {i}."),
        );
    }

    let seed_copy = |tag: &str| -> PathBuf {
        let wd = root.join(tag);
        std::fs::create_dir_all(wd.join("data")).unwrap();
        std::fs::create_dir_all(wd.join("js")).unwrap();
        for entry in std::fs::read_dir(&data_dir).unwrap() {
            let entry = entry.unwrap();
            std::fs::copy(entry.path(), wd.join("data").join(entry.file_name())).unwrap();
        }
        std::fs::copy(js_dir.join("plugins.js"), wd.join("js/plugins.js")).unwrap();
        wd
    };

    let snapshot_dir = |dir: &Path| -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        for sub in ["data", "js"] {
            for entry in std::fs::read_dir(dir.join(sub)).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_file() {
                    let rel = format!("{sub}/{}", entry.file_name().to_string_lossy());
                    out.insert(rel, std::fs::read(entry.path()).unwrap());
                }
            }
        }
        out
    };

    let run_once = |threads: usize, load_time: bool, wd: &Path| {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap();
        pool.install(|| {
            let mut logs = Vec::new();
            let mut log = |msg: &str| logs.push(msg.to_owned());
            let ((changed, lits), captured) = if load_time {
                crate::engine::mvmz::data::capture_data_files(|| {
                    apply(&g, &ex, &cache, wd, "Japanese", "English", &mut log)
                })
                .unwrap()
            } else {
                crate::engine::mvmz::data::capture_and_write_data_files(|| {
                    apply(&g, &ex, &cache, wd, "Japanese", "English", &mut log)
                })
                .unwrap()
            };
            let built =
                crate::engine::mvmz::loadtime::build(&g, &ex, &cache, &captured, Vec::new())
                    .unwrap();
            let tf_bytes = serde_json::to_vec(&built.json).unwrap();
            (
                changed,
                lits,
                logs,
                tf_bytes,
                built.operations,
                built.labels,
                built.choice_notes,
            )
        })
    };

    for load_time in [true, false] {
        let mode = if load_time { "lt" } else { "cp" };
        let wd1 = seed_copy(&format!("{mode}-t1"));
        let wd4 = seed_copy(&format!("{mode}-t4"));
        let r1 = run_once(1, load_time, &wd1);
        let r4 = run_once(4, load_time, &wd4);
        assert_eq!(r1.0, r4.0, "{mode}: changed counts differ");
        assert_eq!(r1.1, r4.1, "{mode}: applied_lits differ");
        assert_eq!(r1.2, r4.2, "{mode}: log lines differ");
        assert_eq!(r1.3, r4.3, "{mode}: translation file bytes differ");
        assert_eq!(r1.4, r4.4, "{mode}: operation counts differ");
        assert_eq!(r1.5, r4.5, "{mode}: label counts differ");
        assert_eq!(r1.6, r4.6, "{mode}: choice notes differ");
        assert!(r4.4 > 0, "{mode}: expected non-zero operations");
        let files1 = snapshot_dir(&wd1);
        let files4 = snapshot_dir(&wd4);
        assert_eq!(files1, files4, "{mode}: written data files differ");

        // Rule A5: re-injecting changes 0 bytes.
        let r4_again = run_once(4, load_time, &wd4);
        assert_eq!(
            r4.3, r4_again.3,
            "{mode}: re-inject changed translation file"
        );
        assert_eq!(
            files4,
            snapshot_dir(&wd4),
            "{mode}: re-inject changed working copy bytes"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}
