//! Regression tests for shorter Auto fix rounds:
//! - Model check runs once per session, re-runs on model switch or failed round,
//!   and request count log does not double-count preflight calls.
//! - Load-time mode with a one-line-per-request profile publishes each answered
//!   row exactly once and the final Auto fix pass makes no redundant live write.
//! - `section_map` is computed once for 100 progress reads of the same scan.
//! - A live round of 8 lines in a large synthetic game sends the exact same
//!   requests (same prompts) with session memos + scoped cache planning as
//!   without, and reloads the character resource file when its mtime changes.

use super::super::*;
use crate::test_server::{Reply, Request, Script};
use serde_json::{json, Value};
use std::fs;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

fn run_isolated_child(test_name: &str) {
    let home = crate::runtime::tests::TestHome::new();
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", test_name, "--nocapture"])
        .env("RPGMRT_HOME", home.path())
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn synthetic_game(root: &Path, map_lines: &[&str]) -> Game {
    fs::create_dir_all(root.join("data")).unwrap();
    fs::create_dir_all(root.join("js/plugins")).unwrap();
    fs::write(root.join("js/rmmz_core.js"), "// synthetic MZ core").unwrap();
    fs::write(root.join("js/plugins.js"), "var $plugins = [];").unwrap();
    fs::write(root.join("Game.exe"), b"").unwrap();
    let list: Vec<Value> = map_lines
        .iter()
        .map(|text| json!({"code": 401, "parameters": [text]}))
        .collect();
    let map = json!({"events": [null, {"pages": [{"list": list}]}]});
    fs::write(root.join("data/Map001.json"), map.to_string()).unwrap();
    fs::write(
        root.join("data/System.json"),
        json!({"gameTitle": "Synthetic", "locale": "ja_JP"}).to_string(),
    )
    .unwrap();
    Game::detect(root.to_str().unwrap()).unwrap()
}

fn item(text: &str) -> Item {
    Item {
        text: text.to_owned(),
        source: Some(text.to_owned()),
        runtime_only: false,
        seen: true,
        shown: None,
    }
}

fn translate_fixture(text: &str) -> String {
    match text {
        "扉を開けてください。" => "Please open the door.".into(),
        "鍵は机の上にあります。" => "The key is on the desk.".into(),
        "北の塔へ向かいましょう。" => "Let us head to the north tower.".into(),
        "古い地図を見つけました。" => "I found an old map.".into(),
        "村の宿屋で休みましょう。" => "Let us rest at the village inn.".into(),
        "井戸の水はとても冷たい。" => "The well water is very cold.".into(),
        other => format!("Translated: {other}"),
    }
}

#[test]
fn model_check_runs_once_per_session_and_reruns_on_switch_or_failure() {
    run_isolated_child("autofix::tests::round_work::model_check_session_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn model_check_session_child() {
    let preflight_calls = Arc::new(AtomicUsize::new(0));
    let translate_calls = Arc::new(AtomicUsize::new(0));
    let fail_next = Arc::new(AtomicBool::new(false));

    let pf = preflight_calls.clone();
    let tc = translate_calls.clone();
    let fl = fail_next.clone();
    let mut script = Script::default();
    script.respond(move |request: &Request| {
        let user = request.user();
        if user.starts_with("Reply with exactly: OK") {
            pf.fetch_add(1, Ordering::SeqCst);
            return Reply::chat("OK");
        }
        if user.contains("Hello") && user.contains("world") {
            pf.fetch_add(1, Ordering::SeqCst);
            return Reply::chat(r#"["uno","dos","tres","cuatro"]"#);
        }
        if user.contains("JSON object") || user.contains("{\"a\":") {
            pf.fetch_add(1, Ordering::SeqCst);
            return Reply::chat(r#"{"a":"ok"}"#);
        }
        tc.fetch_add(1, Ordering::SeqCst);
        let echo_fail = fl.load(Ordering::SeqCst);
        if let Some(line) = user
            .lines()
            .find_map(|line| line.strip_prefix("STRING TO TRANSLATE: "))
        {
            let text = line.trim();
            let translated = translate_fixture(text);
            return Reply::chat(if echo_fail { text } else { &translated });
        }
        let last = user.lines().last().unwrap_or_default();
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(last) {
            let answers: Vec<Value> = items
                .iter()
                .map(|item| {
                    let text = item
                        .as_str()
                        .or_else(|| item["t"].as_str())
                        .unwrap_or_default();
                    if echo_fail {
                        Value::from(text)
                    } else {
                        Value::from(translate_fixture(text))
                    }
                })
                .collect();
            return Reply::chat(&Value::Array(answers).to_string());
        }
        Reply::chat(r#"{"a":"ok"}"#)
    });
    let server = script.start();

    let home = config::app_dir();
    let write_cfg = |model: &str| {
        let cfg = json!({
            "config_version": 4,
            "connections": [{"id": "mt", "name": "MT", "address": server.url(), "model": model}],
            "active_connection": "mt",
            "source_language": "Japanese",
            "target_language": "English",
        });
        fs::write(home.join("config.json"), cfg.to_string()).unwrap();
        config::try_load_config().unwrap()
    };
    let cfg = write_cfg("mt-1");

    let lines = [
        "扉を開けてください。",
        "鍵は机の上にあります。",
        "北の塔へ向かいましょう。",
        "古い地図を見つけました。",
        "村の宿屋で休みましょう。",
    ];
    let game = synthetic_game(&home.join("originals/ModelCheck"), &lines);
    let mut quiet = |_: &str| {};
    let copy = crate::workdir::prepare_with_mode(
        &game,
        "English",
        "English",
        crate::workdir::CopyMode::Reuse,
        &mut quiet,
    )
    .unwrap();
    let mut session = Session::resume(&game, &copy, ("Japanese", "English"), true, &mut quiet);

    let run_one = |session: &mut Session, cfg: &Settings, line: &str| {
        let mut ctl = Ctl::default();
        session.prepare_batch_ctl(cfg, &mut ctl);
        let mut logs = Vec::new();
        let result = run_batch(
            &game,
            cfg,
            ("Japanese", "English"),
            &[item(line)],
            &ctl,
            None,
            &mut |l| logs.push(l.to_owned()),
        )
        .unwrap();
        session.finish_batch(&result).unwrap();
        (result, logs)
    };

    // Round 1: unchecked -> preflight runs.
    let (r1, _logs1) = run_one(&mut session, &cfg, lines[0]);
    assert_eq!(r1.fixed.len(), 1);
    let pf1 = preflight_calls.swap(0, Ordering::SeqCst);
    assert!(pf1 > 0, "round 1 must run preflight");
    assert!(r1.game_noted, "round 1 must note the game");

    // Round 2: same translator, model, source, target -> zero preflight calls!
    let (r2, _) = run_one(&mut session, &cfg, lines[1]);
    assert_eq!(r2.fixed.len(), 1);
    let pf2 = preflight_calls.swap(0, Ordering::SeqCst);
    assert_eq!(pf2, 0, "round 2 must skip preflight");

    // Round 3: model switch -> preflight runs again!
    let cfg2 = write_cfg("mt-2");
    let (r3, _) = run_one(&mut session, &cfg2, lines[2]);
    assert_eq!(r3.fixed.len(), 1);
    let pf3 = preflight_calls.swap(0, Ordering::SeqCst);
    assert!(pf3 > 0, "model switch must re-run preflight");

    // Round 4: line fails -> next round must re-run preflight!
    fail_next.store(true, Ordering::SeqCst);
    let (r4, _) = run_one(&mut session, &cfg2, lines[3]);
    assert_eq!(r4.failed.len(), 1);
    let pf4 = preflight_calls.swap(0, Ordering::SeqCst);
    assert_eq!(pf4, 0, "round 4 started with checked model");

    fail_next.store(false, Ordering::SeqCst);
    let (r5, _) = run_one(&mut session, &cfg2, lines[4]);
    assert_eq!(r5.fixed.len(), 1);
    let pf5 = preflight_calls.swap(0, Ordering::SeqCst);
    assert!(pf5 > 0, "round after a failed line must re-run preflight");
}

#[test]
fn load_time_one_line_profile_publishes_each_row_once() {
    run_isolated_child("autofix::tests::round_work::load_time_publish_once_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn load_time_publish_once_child() {
    let mut script = Script::default();
    script.respond(|request: &Request| {
        let user = request.user();
        if user.starts_with("Reply with exactly: OK") {
            return Reply::chat("OK");
        }
        if user.contains("Hello") && user.contains("world")
            || user.contains("4 English strings to Spanish")
        {
            return Reply::chat(r#"["uno","dos","tres","cuatro"]"#);
        }
        if user.contains("JSON object") || user.contains("{\"a\":") {
            return Reply::chat(r#"{"a":"ok"}"#);
        }
        let last = user.lines().last().unwrap_or_default();
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(last) {
            let answers: Vec<Value> = items
                .iter()
                .map(|item| {
                    let text = item
                        .as_str()
                        .or_else(|| item["t"].as_str())
                        .unwrap_or_default();
                    Value::from(translate_fixture(text))
                })
                .collect();
            if request.body.get("response_format").is_some() {
                return Reply::chat(&json!({"translations": answers}).to_string());
            }
            return Reply::chat(&Value::Array(answers).to_string());
        }
        if let Some(line) = user
            .lines()
            .find_map(|line| line.strip_prefix("STRING TO TRANSLATE: "))
        {
            return Reply::chat(&translate_fixture(line.trim()));
        }
        Reply::chat(r#"{"a":"ok"}"#)
    });
    let server = script.start();

    let home = config::app_dir();
    let cfg = json!({
        "config_version": 4,
        "translation_mode": "load_time",
        "batch_strings": 1,
        "connections": [{
            "id": "one-line",
            "name": "OneLine",
            "address": server.url(),
            "model": "one-line-model"
        }],
        "active_connection": "one-line",
        "source_language": "Japanese",
        "target_language": "English",
    });
    fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    let cfg = config::try_load_config().unwrap();

    let lines = [
        "扉を開けてください。",
        "鍵は机の上にあります。",
        "北の塔へ向かいましょう。",
        "古い地図を見つけました。",
        "村の宿屋で休みましょう。",
    ];
    let game = synthetic_game(&home.join("originals/PublishOnce"), &lines);
    assert!(
        crate::engine::mvmz::translation_file::load_time(&game, &cfg),
        "test must run in load-time mode"
    );
    // Pre-cache line 5 so we also verify cached-only lines still get published.
    let mut cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
    cache.put(lines[4], "Let us rest at the village inn.");
    cache.flush().unwrap();
    drop(cache);

    let mut quiet = |_: &str| {};
    let copy = crate::workdir::prepare_with_mode(
        &game,
        "English",
        "English",
        crate::workdir::CopyMode::Reuse,
        &mut quiet,
    )
    .unwrap();
    let mut session = Session::resume(&game, &copy, ("Japanese", "English"), true, &mut quiet);

    let before = crate::engine::mvmz::translation_file::write_live_calls();
    let mut ctl = Ctl::default();
    session.prepare_batch_ctl(&cfg, &mut ctl);
    let batch: Vec<Item> = lines[..4].iter().map(|line| item(line)).collect();
    let mut logs = Vec::new();
    let result = run_batch(
        &game,
        &cfg,
        ("Japanese", "English"),
        &batch,
        &ctl,
        None,
        &mut |l| logs.push(l.to_owned()),
    )
    .unwrap();
    let after = crate::engine::mvmz::translation_file::write_live_calls();
    assert_eq!(
        result.fixed.len(),
        4,
        "all 4 lines must be fixed: {result:?}\nlogs:\n{}",
        logs.join("\n")
    );
    assert!((1..=4).contains(&(after - before)));
    assert_eq!(
        publish::final_live_writes(),
        0,
        "Fixes::run must make no live writes after the publisher wrote all rows"
    );
    let mut place = crate::engine::mvmz::translation_file::Place::new(&game, "Japanese", "English");
    place.copy = copy.clone();
    let file = crate::engine::mvmz::translation_file::read(&place.existing().unwrap()).unwrap();
    let rows = file["live"]["drawn"].as_array().unwrap();
    for source in &lines[..4] {
        let matching: Vec<_> = rows
            .iter()
            .filter_map(|row| row["exact"].as_array())
            .filter(|pair| pair[0].as_str() == Some(*source))
            .collect();
        assert_eq!(matching.len(), 1, "{source}");
        assert_eq!(matching[0][1], translate_fixture(source));
    }

    // A cached-only line (not sent to translate_set) is still published by Fixes::run.
    let before_cached = crate::engine::mvmz::translation_file::write_live_calls();
    let mut ctl2 = Ctl::default();
    session.prepare_batch_ctl(&cfg, &mut ctl2);
    let result2 = run_batch(
        &game,
        &cfg,
        ("Japanese", "English"),
        &[item(lines[4])],
        &ctl2,
        None,
        &mut quiet,
    )
    .unwrap();
    let after_cached = crate::engine::mvmz::translation_file::write_live_calls();
    assert_eq!(result2.fixed.len(), 1);
    assert_eq!(result2.asked, 0);
    assert_eq!(
        after_cached - before_cached,
        1,
        "cached-only line must still be published once"
    );
}

#[test]
fn character_exchange_is_sent_in_both_auto_fix_modes() {
    run_isolated_child("autofix::tests::round_work::character_exchange_auto_fix_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn character_exchange_auto_fix_child() {
    const MODEL: &str = "plamo-3-translate-0-8b";
    const NAME: &str = "トリオ";
    const BEFORE: &str = "トリオに知らせた。";
    const ANSWER: &str = "He left early.";

    for (mode, line) in [
        ("load_time", "先に帰ってしまった。"),
        ("copy", "先に戻ってしまった。"),
    ] {
        let mut script = Script::default();
        script.expect("GET", "/v1/models", |_| {
            Reply::json(
                200,
                json!({
                    "data": [{"id": MODEL, "capabilities": {"chat_template_kwargs": true}}]
                }),
            )
        });
        script.chat(Reply::chat(ANSWER));
        let server = script.start();
        let home = config::app_dir();
        let cfg = json!({
            "config_version": 4,
            "translation_mode": mode,
            "connections": [{"id":"mt", "name":"MT", "address":server.url(), "model":MODEL}],
            "active_connection": "mt",
            "source_language": "Japanese",
            "target_language": "English",
        });
        fs::write(home.join("config.json"), cfg.to_string()).unwrap();
        let cfg = config::try_load_config().unwrap();
        let game = synthetic_game(&home.join("originals").join(mode), &[BEFORE, line]);
        fs::write(
            game.path.join("data/Actors.json"),
            json!([
                null,
                {"id": 1, "name": NAME, "profile": "he/him"}
            ])
            .to_string(),
        )
        .unwrap();
        fs::write(
            game.path.join("data/Map001.json"),
            json!({
                "events": [null, {"pages":[{"list":[
                    {"code":101,"parameters":["",0,0,2,""]},
                    {"code":401,"parameters":[BEFORE]},
                    {"code":401,"parameters":[line]},
                    {"code":0,"parameters":[]}
                ]}]}]
            })
            .to_string(),
        )
        .unwrap();
        let is_load_time = mode == "load_time";
        assert_eq!(
            crate::engine::mvmz::translation_file::load_time(&game, &cfg),
            is_load_time
        );
        let mut cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
        cache.put(NAME, "Torio");
        cache.put(BEFORE, "I told Torio.");
        cache.flush().unwrap();
        drop(cache);

        let mut quiet = |_: &str| {};
        let copy = crate::workdir::prepare_with_mode(
            &game,
            "English",
            "English",
            crate::workdir::CopyMode::Reuse,
            &mut quiet,
        )
        .unwrap();
        let mut session = Session::resume(
            &game,
            &copy,
            ("Japanese", "English"),
            is_load_time,
            &mut quiet,
        );
        let mut ctl = Ctl::default();
        session.prepare_batch_ctl(&cfg, &mut ctl);
        ctl.set_model_checked(true);
        let mut logs = Vec::new();
        let result = run_batch(
            &game,
            &cfg,
            ("Japanese", "English"),
            &[item(line)],
            &ctl,
            None,
            &mut |line| logs.push(line.to_owned()),
        )
        .unwrap();
        assert_eq!(
            result.fixed.len(),
            1,
            "{mode}: {result:?}\n{}",
            logs.join("\n")
        );
        let requests = server.finish();
        let request = requests
            .iter()
            .find(|request| request.path == crate::test_server::CHAT)
            .unwrap();
        assert_eq!(
            request.body["messages"],
            json!([
                {"role":"user", "content":"トリオの話をしよう。彼は男性だ。"},
                {"role":"assistant", "content":"Let's talk about Torio. He is a man."},
                {"role":"user", "content":line},
            ]),
            "{mode}"
        );
        assert_eq!(
            request.body["chat_template_kwargs"]["context"],
            format!("before: {BEFORE}")
        );
    }
}

#[test]
fn section_map_is_computed_once_for_100_progress_reads() {
    struct NoAssets;
    impl crate::engine::AssetIndex for NoAssets {
        fn is_asset(&self, _value: &str) -> bool {
            false
        }
    }
    static NO_ASSETS: NoAssets = NoAssets;

    let mut ex = crate::extract::Extraction::new(&NO_ASSETS);
    for i in 0..5_000usize {
        let text = format!("台詞の行番号{i}です。");
        let file = if i % 10 == 0 {
            "System.json"
        } else {
            "Map001.json"
        };
        ex.locations.push((
            file.to_owned(),
            vec![crate::extract::Seg::Idx(i)],
            text.clone(),
        ));
        ex.unique.push(text.clone());
        ex.seen.insert(text);
    }
    let session = Session::over(
        PathBuf::from("game"),
        Path::new("copy"),
        seen::SeenList::default(),
    );
    session.scan.seed_for_test(ex);
    let now = Instant::now();
    for _ in 0..100 {
        let _ = session.progress(now);
    }
    let builds = session.scan.current().unwrap().section_builds();
    assert_eq!(
        builds, 1,
        "section_map must be computed once for 100 progress reads of the same scan"
    );
}

#[test]
fn live_round_in_large_game_sends_same_requests_and_reloads_resources() {
    run_isolated_child("autofix::tests::round_work::live_round_parity_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn live_round_parity_child() {
    let recorded = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let rec = recorded.clone();
    let mut script = Script::default();
    script.respond(move |request: &Request| {
        let user = request.user();
        if user.starts_with("Reply with exactly: OK") {
            return Reply::chat("OK");
        }
        if user.contains("Hello") && user.contains("world")
            || user.contains("4 English strings to Spanish")
        {
            return Reply::chat(r#"["uno","dos","tres","cuatro"]"#);
        }
        if user.contains("JSON object") || user.contains("{\"a\":") {
            return Reply::chat(r#"{"a":"ok"}"#);
        }
        let system = request
            .body
            .get("messages")
            .and_then(Value::as_array)
            .and_then(|arr| arr.iter().find(|m| m["role"] == "system"))
            .and_then(|m| m["content"].as_str())
            .unwrap_or("")
            .to_owned();
        rec.lock().unwrap().push((system, user.to_owned()));
        let last = user.lines().last().unwrap_or_default();
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(last) {
            let answers: Vec<Value> = items
                .iter()
                .enumerate()
                .map(|(i, _)| Value::from(format!("Translated line number {i}.")))
                .collect();
            if request.body.get("response_format").is_some() {
                return Reply::chat(&json!({"translations": answers}).to_string());
            }
            return Reply::chat(&Value::Array(answers).to_string());
        }
        Reply::chat("Translated single line.")
    });
    let server = script.start();

    let home = config::app_dir();
    let cfg_json = json!({
        "config_version": 4,
        "connections": [{"id": "mt", "name": "MT", "address": server.url(), "model": "mt"}],
        "active_connection": "mt",
        "source_language": "Japanese",
        "target_language": "English",
    });
    fs::write(home.join("config.json"), cfg_json.to_string()).unwrap();
    let cfg = config::try_load_config().unwrap();

    // Build a large synthetic MZ game: 10 maps × 40 lines + Actors with profile pronouns.
    let root = home.join("originals/LargeParity");
    fs::create_dir_all(root.join("data")).unwrap();
    fs::create_dir_all(root.join("js/plugins")).unwrap();
    fs::write(root.join("js/rmmz_core.js"), "// synthetic MZ core").unwrap();
    fs::write(root.join("js/plugins.js"), "var $plugins = [];").unwrap();
    fs::write(root.join("Game.exe"), b"").unwrap();
    fs::write(
        root.join("data/System.json"),
        json!({"gameTitle": "LargeSynthetic", "locale": "ja_JP"}).to_string(),
    )
    .unwrap();
    fs::write(
        root.join("data/Actors.json"),
        json!([
            null,
            {"id": 1, "name": "ミナト", "nickname": "ミナ", "profile": "A traveler (she/her)."}
        ])
        .to_string(),
    )
    .unwrap();

    let mut target_lines = Vec::new();
    for map_idx in 1..=10usize {
        let mut list = Vec::new();
        for line_idx in 0..40usize {
            let text = if map_idx == 1 && line_idx < 10 {
                format!("ミナトは第{line_idx}の扉を調べた。")
            } else {
                format!("マップ{map_idx}の台詞{line_idx}番です。")
            };
            if map_idx == 1 && (2..10).contains(&line_idx) {
                target_lines.push(text.clone());
            }
            list.push(json!({"code": 101, "parameters": ["", 0, 0, 2, "ミナト"]}));
            list.push(json!({"code": 401, "parameters": [text]}));
        }
        let map = json!({"events": [null, {"pages": [{"list": list}]}]});
        fs::write(
            root.join(format!("data/Map{map_idx:03}.json")),
            map.to_string(),
        )
        .unwrap();
    }
    assert_eq!(target_lines.len(), 8);
    let game = Game::detect(root.to_str().unwrap()).unwrap();

    // Pre-cache the 2 lines preceding target_lines in Map001 plus 200 lines in other maps.
    let mut cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
    cache.put("ミナト", "Minato");
    cache.put("ミナトは第0の扉を調べた。", "Minato examined door 0.");
    cache.put("ミナトは第1の扉を調べた。", "Minato examined door 1.");
    for map_idx in 2..=6usize {
        for line_idx in 0..40usize {
            cache.put(
                &format!("マップ{map_idx}の台詞{line_idx}番です。"),
                &format!("Map {map_idx} line {line_idx}."),
            );
        }
    }
    cache.flush().unwrap();
    let cache_snapshot = fs::read(&cache.path).unwrap();
    let cache_path = cache.path.clone();
    drop(cache);

    let mut quiet = |_: &str| {};
    let copy = crate::workdir::prepare_with_mode(
        &game,
        "English",
        "English",
        crate::workdir::CopyMode::Reuse,
        &mut quiet,
    )
    .unwrap();
    let only: HashSet<String> = target_lines.iter().cloned().collect();

    // Run A: unmemoized path (no ScanMemo, fresh TranslationCache inside pipeline).
    let mut ctl_plain = Ctl::default();
    ctl_plain.set_model_checked(true);
    let scfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let mut chosen = cfg.clone();
    crate::pipeline::translate_only(
        &game,
        &mut chosen,
        scfg.as_ref(),
        &only,
        &mut quiet,
        &ctl_plain,
        None,
        None,
    )
    .unwrap();
    let plain_requests = std::mem::take(&mut *recorded.lock().unwrap());
    assert!(!plain_requests.is_empty(), "must send translation requests");

    // Restore exact initial cache before Run B.
    fs::write(&cache_path, &cache_snapshot).unwrap();

    // Run B: Auto fix live round with ScanMemo + shared cache + scoped CachePlan.
    let mut session = Session::resume(&game, &copy, ("Japanese", "English"), true, &mut quiet);
    // Warm ScanMemo once before the round.
    let mut ctl_warm = Ctl::default();
    session.prepare_batch_ctl(&cfg, &mut ctl_warm);
    let _ = run_batch(
        &game,
        &cfg,
        ("Japanese", "English"),
        &[],
        &ctl_warm,
        None,
        &mut quiet,
    )
    .unwrap();

    let mut ctl_memo = Ctl::default();
    session.prepare_batch_ctl(&cfg, &mut ctl_memo);
    ctl_memo.set_model_checked(true);
    let items: Vec<Item> = target_lines.iter().map(|t| item(t)).collect();
    let res = run_batch(
        &game,
        &cfg,
        ("Japanese", "English"),
        &items,
        &ctl_memo,
        None,
        &mut quiet,
    )
    .unwrap();
    assert_eq!(res.fixed.len(), 8);
    let memo_requests = std::mem::take(&mut *recorded.lock().unwrap());

    assert_eq!(
        memo_requests, plain_requests,
        "scoped live round with session memos must send identical prompts"
    );

    // Verify that modifying the character resource file reloads it in Scan::characters.
    let scan = session.scan.current().expect("session scan");
    let res_path = crate::resources::resource_path(&game, "Japanese", "English").unwrap();
    let before_chars = scan.characters(&game, ("Japanese", "English")).unwrap();
    assert!(before_chars.kept_names().is_empty());

    std::thread::sleep(Duration::from_millis(20));
    let mut file = crate::resources::read_resource_file(&res_path).unwrap();
    file.resources
        .glossary
        .insert(crate::rpgmaker::text_key("ミナト"), "ミナト".into());
    fs::create_dir_all(res_path.parent().unwrap()).unwrap();
    fs::write(&res_path, serde_json::to_vec_pretty(&file).unwrap()).unwrap();

    let after_chars = scan.characters(&game, ("Japanese", "English")).unwrap();
    assert_eq!(
        after_chars.kept_names(),
        vec!["ミナト"],
        "modifying the resource file must reload it in Scan::characters"
    );
}

#[test]
fn glossary_and_providers_writes_are_reused_across_three_rounds() {
    run_isolated_child("autofix::tests::round_work::glossary_and_providers_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn glossary_and_providers_child() {
    let mut script = Script::default();
    script.respond(|request: &Request| {
        let user = request.user();
        if user.starts_with("Reply with exactly: OK") {
            return Reply::chat("OK");
        }
        if user.contains("Hello") && user.contains("world")
            || user.contains("4 English strings to Spanish")
        {
            return Reply::chat(r#"["uno","dos","tres","cuatro"]"#);
        }
        if user.contains("JSON object") || user.contains("{\"a\":") {
            return Reply::chat(r#"{"a":"ok"}"#);
        }
        let last = user.lines().last().unwrap_or_default();
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(last) {
            let answers: Vec<Value> = items
                .iter()
                .map(|item| {
                    let text = item
                        .as_str()
                        .or_else(|| item["t"].as_str())
                        .unwrap_or_default();
                    Value::from(translate_fixture(text))
                })
                .collect();
            if request.body.get("response_format").is_some() {
                return Reply::chat(&json!({"translations": answers}).to_string());
            }
            return Reply::chat(&Value::Array(answers).to_string());
        }
        Reply::chat("Translated line.")
    });
    let server = script.start();

    let home = config::app_dir();
    let cfg = json!({
        "config_version": 4,
        "translation_mode": "load_time",
        "connections": [{
            "id": "mt",
            "name": "MT",
            "address": server.url(),
            "model": "mt"
        }],
        "active_connection": "mt",
        "source_language": "Japanese",
        "target_language": "English",
    });
    fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    let cfg = config::try_load_config().unwrap();

    let lines = [
        "扉を開けてください。",
        "鍵は机の上にあります。",
        "北の塔へ向かいましょう。",
    ];
    let game = synthetic_game(&home.join("originals/GlossaryProviders"), &lines);
    let mut quiet = |_: &str| {};
    let copy = crate::workdir::prepare_with_mode(
        &game,
        "English",
        "English",
        crate::workdir::CopyMode::Reuse,
        &mut quiet,
    )
    .unwrap();
    let mut session = Session::resume(&game, &copy, ("Japanese", "English"), true, &mut quiet);

    let mut writes_after_round = Vec::new();
    for line in lines {
        let mut ctl = Ctl::default();
        session.prepare_batch_ctl(&cfg, &mut ctl);
        let result = run_batch(
            &game,
            &cfg,
            ("Japanese", "English"),
            &[item(line)],
            &ctl,
            None,
            &mut quiet,
        )
        .unwrap();
        assert_eq!(result.fixed.len(), 1);
        session.finish_batch(&result).unwrap();
        writes_after_round.push(crate::provider::providers_writes());
    }

    let glossary_builds = session.scan.current().unwrap().glossary_builds();
    assert_eq!(
        glossary_builds, 1,
        "glossary must be extracted once across 3 consecutive rounds"
    );
    assert_eq!(
        writes_after_round[1], writes_after_round[0],
        "round 2 must not rewrite providers.json when the profile did not change (counts: {writes_after_round:?})"
    );
    assert_eq!(
        writes_after_round[2], writes_after_round[0],
        "round 3 must not rewrite providers.json when the profile did not change (counts: {writes_after_round:?})"
    );
}

#[test]
fn prewarm_scan_makes_first_batch_reuse_memo_with_fast_setup() {
    run_isolated_child("autofix::tests::round_work::prewarm_scan_first_batch_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn prewarm_scan_first_batch_child() {
    let mut script = Script::default();
    script.respond(|request: &Request| {
        let user = request.user();
        if user.starts_with("Reply with exactly: OK") {
            return Reply::chat("OK");
        }
        if user.contains("Hello") && user.contains("world") {
            return Reply::chat(r#"["uno","dos","tres","cuatro"]"#);
        }
        if user.contains("JSON object") || user.contains("{\"a\":") {
            return Reply::chat(r#"{"a":"ok"}"#);
        }
        if let Some(line) = user
            .lines()
            .find_map(|line| line.strip_prefix("STRING TO TRANSLATE: "))
        {
            return Reply::chat(&translate_fixture(line.trim()));
        }
        let last = user.lines().last().unwrap_or_default();
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(last) {
            let answers: Vec<Value> = items
                .iter()
                .map(|v| Value::String(translate_fixture(v.as_str().unwrap_or(""))))
                .collect();
            return Reply::chat(&Value::Array(answers).to_string());
        }
        Reply::chat("Translated.")
    });
    let server = script.start();

    let dir = crate::runtime::tests::TestHome::new();
    let lines = ["扉を開けてください。", "鍵は机の上にあります。"];
    let game = synthetic_game(dir.path(), &lines);
    let copy = crate::workdir::prepare_with_mode(
        &game,
        "English",
        "English",
        crate::workdir::CopyMode::Reuse,
        &mut |_| {},
    )
    .unwrap();

    let mut cfg = Settings::default();
    cfg.connection.api_url = Some(server.url());
    cfg.connection.model = Some("test-model".into());
    cfg.connection.api_key = Some("test-key".into());
    cfg.translation.source_language = Some("Japanese".into());
    cfg.translation.target_language = Some("English".into());

    let memo = Arc::new(pipeline::scan_memo::ScanMemo::default());
    let prewarm_reused =
        prewarm_scan(&game, &cfg, ("Japanese", "English"), &memo, &Ctl::default()).unwrap();
    assert!(!prewarm_reused, "prewarm must build the initial scan");
    assert_eq!(memo.extractions(), 1);

    let mut ctl = Ctl::default();
    ctl.live_copy = Some(copy);
    ctl.scan = Some(memo.clone());
    let mut logs = Vec::new();
    let result = run_batch(
        &game,
        &cfg,
        ("Japanese", "English"),
        &[item(lines[0])],
        &ctl,
        None,
        &mut |line| logs.push(line.to_owned()),
    )
    .unwrap();

    assert!(result.scan_reused, "first batch must reuse prewarmed scan");
    assert_eq!(
        memo.extractions(),
        1,
        "first batch must not run a second scan"
    );
    assert!(
        result.setup_seconds < 0.100,
        "warm first-batch setup must stay under 100 ms, took {:.3} s",
        result.setup_seconds
    );
    assert!(
        !logs
            .iter()
            .any(|l| l.contains("read the game for this play session")),
        "warm first batch must not log a cold scan: {logs:?}"
    );
    assert_eq!(result.fixed.len(), 1);
}

#[test]
fn existing_seen_backlog_drains_without_preemption() {
    let now = Instant::now();
    let mut queue = Queue::default();
    queue.set_shape(Shape {
        slots: 24,
        lines: 1,
        chars: 1600,
    });
    for n in 0..300 {
        queue.offer(super::item(&format!("Seen {n}"), true), now);
    }
    for expected in [96, 96, 96, 12] {
        assert!(queue.ready(Instant::now()));
        assert_eq!(queue.take_batch().len(), expected);
        assert!(!queue.should_preempt());
        queue.finish(&BatchResult::default());
    }
    assert_eq!(queue.counts().queued, 0);
}

#[test]
fn new_sighting_preempts_once_and_leads_the_next_batch() {
    let now = Instant::now();
    let mut queue = Queue::default();
    queue.set_shape(Shape {
        slots: 2,
        lines: 1,
        chars: 1600,
    });
    queue.offer(super::item("An earlier sighting", true), now);
    queue.offer(super::item("A background line", false), now);
    let batch = queue.take_batch();
    assert!(!queue.should_preempt());
    queue.offer(super::item("A new sighting", true), now);
    assert!(queue.should_preempt());
    assert!(!queue.should_preempt());
    // Unstarted items, including older seen lines if the dispatcher
    // reordered requests, must not push out the triggering line.
    queue.finish(&BatchResult {
        deferred: batch.into_iter().map(|item| item.text).collect(),
        ..Default::default()
    });
    assert!(queue.ready(Instant::now()));
    assert_eq!(queue.take_batch()[0].text, "A new sighting");
    assert!(!queue.should_preempt());
}

#[test]
fn continuous_sightings_do_not_keep_deferring_the_background() {
    let now = Instant::now();
    let mut queue = Queue::default();
    queue.set_shape(Shape {
        slots: 2,
        lines: 1,
        chars: 1600,
    });
    for n in 0..48 {
        queue.offer(super::item(&format!("Area {n}"), false), now);
    }
    for n in 0..50 {
        let batch = queue.take_batch();
        assert!(!batch.is_empty());
        queue.offer(super::item(&format!("Seen {n}"), true), now);
        let preempt = queue.should_preempt();
        assert!(!preempt || batch.iter().any(|item| !item.seen));
        let deferred = if preempt {
            // The dispatcher always sends the first wave before yielding.
            batch.into_iter().skip(2).map(|item| item.text).collect()
        } else {
            Vec::new()
        };
        queue.finish(&BatchResult {
            deferred,
            ..Default::default()
        });
    }
    assert_eq!(
        queue.take_batch().len(),
        1,
        "only the last sighting remains"
    );
    queue.finish(&BatchResult::default());
    assert_eq!(queue.counts().queued, 0);
}
