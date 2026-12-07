//! Live translation session and deferred injection flow tests.

use crate::config::Settings;
use crate::detect::Game;
use crate::flow::{
    enable_live_translation, prepare_for_play, translate_drafts_with_session, PendingInjection,
};
use crate::game_store::LIVE_TABLE;
use crate::pipeline::Ctl;
use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn accepted_answers_are_live_before_injection_and_data_waits_for_exit() {
    const SUBPROCESS: &str = "RPGMRT_W34_FLOW_FIXTURE";
    let Some(root) = std::env::var_os(SUBPROCESS) else {
        let root = crate::test_dir::TestDir::new();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "gui::tests::live_translation::accepted_answers_are_live_before_injection_and_data_waits_for_exit", "--nocapture"])
            .env(SUBPROCESS, &root.0)
            .env("RPGMRT_HOME", root.0.join("home"))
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
        return;
    };
    use crate::gui::test_server::{Reply, Script, CHAT, MODEL};
    const ORIGINAL: &str = "地下室の扉を開けてください。";
    const ANSWER: &str = "Please open the cellar door.";
    const NEXT: &str = "階段に気をつけて。";
    const NEXT_ANSWER: &str = "Watch your step on the stairs.";
    let folder = std::path::PathBuf::from(root).join("Synthetic cellar");
    fs::create_dir_all(folder.join("data")).unwrap();
    fs::create_dir_all(folder.join("js")).unwrap();
    fs::write(folder.join("js/rmmz_core.js"), "// MZ").unwrap();
    fs::write(folder.join("js/plugins.js"), "var $plugins = [];").unwrap();
    let map = "data/Map001.json";
    let original_bytes = json!({"events":[null, {"pages":[{"list":[
        {"code": 401, "parameters": [ORIGINAL]},
        {"code": 401, "parameters": [NEXT]}
    ]}]}]})
    .to_string();
    fs::write(folder.join(map), &original_bytes).unwrap();

    let mut script = Script::default();
    script.chat(Reply::chat(r#"["uno","dos","tres","cuatro"]"#));
    script.chat(Reply::chat(r#"{"a":"ok"}"#));
    script.chat(Reply::chat("OK"));
    script.expect("POST", CHAT, |req| Reply::chat(req.user()));
    script.chat(Reply::chat(&json!([ANSWER]).to_string()));
    let expected_copy = crate::workdir::copy_path_for(&folder, "English");
    let expected_data = original_bytes.clone();
    script.expect("POST", CHAT, move |_| {
        let live = fs::read_to_string(expected_copy.join(LIVE_TABLE)).unwrap();
        assert!(live.contains(ANSWER));
        assert_eq!(live.lines().count(), 1);
        assert_eq!(
            fs::read_to_string(expected_copy.join(map)).unwrap(),
            expected_data
        );
        Reply::chat(&json!([NEXT_ANSWER]).to_string())
    });
    let server = script.start();
    let mut cfg: Settings = serde_json::from_value(json!({
        "api_url": server.url(),
        "model": MODEL,
        "batch_strings": 1,
        "connections":[{"id":"fixture", "name":"Fixture", "address":server.url(), "model":MODEL}],
        "active_connection":"fixture",
        "source_language":"Japanese",
        "target_language":"English",
        "translation_mode":"copy"
    }))
    .unwrap();
    let game = Game::detect(folder.to_str().unwrap()).unwrap();
    let mut log = |line: &str| println!("{line}");
    let mut ctl = Ctl::silent();
    let copy =
        prepare_for_play(&game, &cfg, Some("Japanese"), false, false, &ctl, &mut log).unwrap();
    assert!(fs::read_to_string(copy.join("js/plugins.js"))
        .unwrap()
        .contains("TranslatorTextFit"));
    enable_live_translation(&game, &cfg, &mut ctl, &mut log).unwrap();
    let stats =
        translate_drafts_with_session(&game, &mut cfg, None, false, &mut log, &ctl, None).unwrap();
    assert_eq!(stats.translated, 2);
    let pending = PendingInjection::for_translation(&game, cfg, &stats).unwrap();
    let report = pending.when_closed(&game, true, &mut log, &ctl).unwrap();
    assert!(report.is_none(), "the game has yet to exit");
    assert_eq!(fs::read_to_string(copy.join(map)).unwrap(), original_bytes);
    let lines =
        fs::read_to_string(crate::game_store::copy_path(copy.as_ref(), LIVE_TABLE)).unwrap();
    assert_eq!(
        lines
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>(),
        vec![
            json!({"v": 1, "exact": [ORIGINAL, ANSWER]}),
            json!({"v": 1, "exact": [NEXT, NEXT_ANSWER]})
        ]
    );

    let copy_map = copy.join(map);
    let preserved = copy_map.with_extension("saved");
    fs::rename(&copy_map, &preserved).unwrap();
    fs::create_dir(&copy_map).unwrap();
    assert!(pending.when_closed(&game, false, &mut log, &ctl).is_err());
    assert_eq!(
        fs::read_to_string(crate::game_store::copy_path(copy.as_ref(), LIVE_TABLE)).unwrap(),
        lines
    );
    fs::remove_dir(&copy_map).unwrap();
    fs::rename(preserved, &copy_map).unwrap();
    assert!(pending
        .when_closed(&game, false, &mut log, &ctl)
        .unwrap()
        .is_some());
    let baked = fs::read_to_string(copy_map).unwrap();
    assert!(baked.contains(ANSWER) && baked.contains(NEXT_ANSWER));
    assert!(!crate::game_store::copy_path(copy.as_ref(), LIVE_TABLE).exists());
    assert_eq!(
        fs::read_to_string(folder.join(map)).unwrap(),
        original_bytes
    );
    server.finish();
}

/// The game's events reorder dispatch and nothing else: the same game
/// sends a byte-identical set of request bodies with and without them.
#[test]
fn game_events_move_batches_forward_without_changing_any_request() {
    const SUBPROCESS: &str = "RPGMRT_W98_EVENTS_FIXTURE";
    const LINES: [(&str, &str); 6] = [
        ("村の入り口に着いた。", "We reached the village gate."),
        ("井戸の水は冷たい。", "The well water is cold."),
        ("古い塔が見える。", "An old tower is in view."),
        ("塔の扉は重い。", "The tower door is heavy."),
        ("森は静かだ。", "The forest is quiet."),
        ("塔の上に鐘がある。", "There is a bell atop the tower."),
    ];
    let Some(mode) = std::env::var_os(SUBPROCESS) else {
        let order = |mode: &str| {
            let root = crate::test_dir::TestDir::new();
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "gui::tests::live_translation::game_events_move_batches_forward_without_changing_any_request", "--nocapture"])
                .env(SUBPROCESS, mode)
                .env("RPGMRT_W98_ROOT", &root.0)
                .env("RPGMRT_HOME", root.0.join("home"))
                .env("NO_PROXY", "127.0.0.1")
                .env("no_proxy", "127.0.0.1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            assert!(
                output.status.success(),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let bodies: Vec<(String, Vec<u8>)> =
                serde_json::from_slice(&fs::read(root.0.join("bodies.json")).unwrap()).unwrap();
            (bodies, stdout)
        };
        let (played, log) = order("events");
        let (today, quiet) = order("none");
        let firsts = |run: &[(String, Vec<u8>)]| -> Vec<String> {
            run.iter().map(|(first, _)| first.clone()).collect()
        };
        let ja = |indices: &[usize]| -> Vec<String> {
            indices.iter().map(|i| LINES[*i].0.to_owned()).collect()
        };
        // Play order: map 1, its transfer to map 2, then 3, 4 and 5 by ID.
        assert_eq!(firsts(&today), ja(&[0, 1, 2, 3, 4, 5]));
        // After the first batch the player enters map 3 (two lines), whose
        // transfer leads to map 5; a map 4 line is on screen. Map 2 last.
        assert_eq!(firsts(&played), ja(&[0, 2, 3, 5, 4, 1]));
        assert!(
            log.contains(
                "  Playing: entered map 3, 1 untranslated line on screen; 4 batches moved forward"
            ),
            "{log}"
        );
        assert!(!quiet.contains("Playing:"), "{quiet}");
        let bodies = |run: Vec<(String, Vec<u8>)>| {
            let mut bodies: Vec<_> = run.into_iter().map(|(_, raw)| raw).collect();
            bodies.sort();
            bodies
        };
        assert_eq!(bodies(played), bodies(today));
        return;
    };
    use crate::gui::test_server::{Reply, Script, CHAT, MODEL};
    let root = std::path::PathBuf::from(std::env::var_os("RPGMRT_W98_ROOT").unwrap());
    let folder = root.join("Synthetic tower");
    fs::create_dir_all(folder.join("data")).unwrap();
    fs::create_dir_all(folder.join("js")).unwrap();
    fs::write(folder.join("js/rmmz_core.js"), "// MZ").unwrap();
    fs::write(folder.join("js/plugins.js"), "var $plugins = [];").unwrap();
    let transfer = |id: u64| json!({"code": 201, "parameters": [0, id, 1, 1, 2, 0]});
    let say = |lines: &[usize], mut commands: Vec<Value>| {
        for line in lines {
            commands.push(json!({"code": 401, "parameters": [LINES[*line].0]}));
        }
        json!({"events": [null, {"pages": [{"list": commands}]}]}).to_string()
    };
    let data = folder.join("data");
    fs::write(
        data.join("System.json"),
        json!({"startMapId": 1}).to_string(),
    )
    .unwrap();
    fs::write(data.join("Map001.json"), say(&[0], vec![transfer(2)])).unwrap();
    fs::write(data.join("Map002.json"), say(&[1], vec![])).unwrap();
    fs::write(data.join("Map003.json"), say(&[2, 3], vec![transfer(5)])).unwrap();
    fs::write(data.join("Map004.json"), say(&[4], vec![])).unwrap();
    fs::write(data.join("Map005.json"), say(&[5], vec![])).unwrap();

    let events =
        crate::workdir::copy_path_for(&folder, "English").join(crate::game_store::EVENTS_FILE);
    let mut script = Script::default();
    script.chat(Reply::chat(r#"["uno","dos","tres","cuatro"]"#));
    script.chat(Reply::chat(r#"{"a":"ok"}"#));
    script.chat(Reply::chat("OK"));
    script.expect("POST", CHAT, |req| Reply::chat(req.user()));
    let answer = |req: &crate::gui::test_server::Request| {
        let payload = req.user().lines().last().unwrap();
        let inputs: Vec<Value> = serde_json::from_str(payload).unwrap();
        let answers: Vec<_> = inputs
            .iter()
            .map(|input| {
                let input = input.as_str().or_else(|| input["t"].as_str()).unwrap();
                LINES.iter().find(|(ja, _)| *ja == input).unwrap().1
            })
            .collect();
        Reply::chat(&json!(answers).to_string())
    };
    let played = mode == "events";
    let first_events = events.clone();
    script.expect("POST", CHAT, move |req| {
        if played {
            // The player walks into map 3 and a map 4 line is drawn. The
            // junk rows, an unknown map and an unknown line are ignored,
            // and the half-written last row waits for its newline.
            let rows = [
                "not json".to_owned(),
                json!({"v": 1, "map": 77}).to_string(),
                json!({"v": 1, "line": "知らない行"}).to_string(),
                json!({"v": 1, "map": 3}).to_string(),
                json!({"v": 1, "line": LINES[4].0}).to_string(),
                r#"{"v":1,"map":"#.to_owned(),
            ];
            fs::write(&first_events, rows.join("\n")).unwrap();
        }
        answer(req)
    });
    for _ in 1..LINES.len() {
        script.expect("POST", CHAT, answer);
    }
    let server = script.start();
    let mut cfg: Settings = serde_json::from_value(json!({
        "api_url": server.url(),
        "model": MODEL,
        "batch_strings": 1,
        "parallel_requests": 1,
        "connections":[{"id":"fixture", "name":"Fixture", "address":server.url(), "model":MODEL}],
        "active_connection":"fixture",
        "source_language":"Japanese",
        "target_language":"English",
        "translation_mode":"copy"
    }))
    .unwrap();
    let game = Game::detect(folder.to_str().unwrap()).unwrap();
    let mut log = |line: &str| println!("{line}");
    let mut ctl = Ctl::silent();
    prepare_for_play(&game, &cfg, Some("Japanese"), false, false, &ctl, &mut log).unwrap();
    enable_live_translation(&game, &cfg, &mut ctl, &mut log).unwrap();
    assert_eq!(fs::read(&events).unwrap(), b"", "the session starts empty");
    let stats =
        translate_drafts_with_session(&game, &mut cfg, None, false, &mut log, &ctl, None).unwrap();
    assert_eq!(stats.translated, LINES.len());
    crate::flow::end_live_translation(&ctl);
    assert!(!events.exists(), "the plugin stops reporting");
    let bodies: Vec<_> = server
        .finish()
        .into_iter()
        .filter(|request| request.path == CHAT)
        .skip(4)
        .map(|request| {
            let payload = request.user().lines().last().unwrap().to_owned();
            let inputs: Vec<Value> = serde_json::from_str(&payload).unwrap();
            let first = inputs[0]
                .as_str()
                .or_else(|| inputs[0]["t"].as_str())
                .unwrap();
            (first.to_owned(), request.raw)
        })
        .collect();
    fs::write(
        root.join("bodies.json"),
        serde_json::to_vec(&bodies).unwrap(),
    )
    .unwrap();
}
