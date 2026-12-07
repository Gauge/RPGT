//! Language auto-detection, game titles, and lookahead ordering tests.

use super::*;

#[test]
fn auto_detects_each_game_and_records_each_call_once() {
    let mut script = Script::default();
    probes(&mut script, None, true);
    script.chat(Reply::completion(
        "",
        "length",
        Some(json!("private reasoning")),
    ));
    script.expect("POST", CHAT, |req| {
        assert!(req.user().contains(SOURCE));
        assert!(req.body["max_tokens"].as_i64().unwrap() > 512);
        Reply::chat("Japanese")
    });
    preflight_echo(&mut script);
    script.chat(Reply::chat(&json!([TARGET]).to_string()));
    const OTHER: &str = "Поднимите фонарь перед входом.";
    script.expect("POST", CHAT, |req| {
        assert!(req.user().contains(OTHER));
        Reply::chat("Russian")
    });
    preflight_echo(&mut script);
    script.chat(Reply::chat(r#"["Raise the lantern before entering."]"#));
    let server = script.start();
    let fixture = Fixture::new(&server, "auto", false);
    let cfg = fixture.home.join("config.json");
    let before = fs::read(&cfg).unwrap();
    let a = fixture.game("GameA", &[SOURCE]);
    let b = fixture.game("GameB", &[OTHER]);
    let inject = |game: &Path| {
        Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .arg("inject")
            .arg(game)
            .env("RPGMRT_HOME", &fixture.home)
            .output()
            .unwrap()
    };
    let unknown = inject(&a);
    assert!(!unknown.status.success());
    assert!(String::from_utf8_lossy(&unknown.stderr).contains("source language not detected yet"));
    assert!(!fixture
        .home
        .join("cache/unknown_english.json.lock")
        .exists());
    let library = || {
        let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .args(["library", "--path"])
            .arg(&fixture.root)
            .env("RPGMRT_HOME", &fixture.home)
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(library().contains("source language not detected yet"));
    let (ok, out) = fixture.translate(&a);
    assert!(ok && out.contains("Japanese -> English"), "{out}");
    let (ok, out) = fixture.translate(&b);
    assert!(ok && out.contains("Russian -> English"), "{out}");
    for game in [&a, &b] {
        let result = inject(game);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("Applied 1 string(s)"));
    }
    let (ok, out) = fixture.translate(&a);
    assert!(ok && out.contains("1 cached, 0 pending"), "{out}");
    assert_eq!(
        fs::read_dir(fixture.home.join("state"))
            .unwrap()
            .filter(|entry| entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with("source-"))
            .count(),
        2
    );
    // A state written by auto-detection carries v1, and the pre-stamp
    // representation can still be read. Future bodies must not be interpreted.
    use sha2::{Digest, Sha256};
    let key = Sha256::digest(a.canonicalize().unwrap().as_os_str().as_encoded_bytes());
    let state = fixture
        .home
        .join("state")
        .join(format!("source-{key:x}.json"));
    let saved = fs::read(&state).unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap(),
        json!({"version":1,"source":"Japanese"})
    );
    fs::write(&state, r#"{"source":"Japanese"}"#).unwrap();
    assert!(inject(&a).status.success());
    let future = r#"{"version":42,"different_layout":[]}"#;
    fs::write(&state, future).unwrap();
    let refused = inject(&a);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("unsupported source state version 42")
    );
    assert_eq!(fs::read_to_string(&state).unwrap(), future);
    fs::write(&state, saved).unwrap();
    assert_eq!(fs::read(&cfg).unwrap(), before);
    let calls = fixture.events("api_calls.jsonl");
    assert_eq!(calls.len(), 4, "{calls:?}");
    assert_eq!(calls[0]["retry_count"], 1);
    assert_eq!(fixture.working_text(&a), [TARGET]);
    assert_eq!(
        fixture.working_text(&b),
        ["Raise the lantern before entering."]
    );
    for name in ["GameA", "GameB"] {
        fs::remove_dir_all(fixture.home.join("games").join(format!("{name}.english"))).unwrap();
    }
    let list = library();
    for name in ["GameA", "GameB"] {
        assert!(
            list.lines()
                .any(|line| line.starts_with(name) && line.contains("done")),
            "{list}"
        );
    }
    server.finish();
}

#[test]
fn detection_is_counted_once_in_the_api_ledger() {
    let mut script = Script::default();
    probes(&mut script, None, true);
    script.chat(Reply::chat("Japanese"));
    preflight_echo(&mut script);
    script.chat(Reply::chat(&json!([TARGET]).to_string()));
    let server = script.start();
    let fixture = Fixture::new(&server, "auto", false);
    let game = fixture.game("DetectionLedger", &[SOURCE]);
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("API: 2 calls"), "{out}");
    assert_eq!(fixture.events("api_calls.jsonl").len(), 2);
    server.finish();
}

#[test]
fn confident_local_detection_skips_the_chat_detection_request() {
    let mut script = Script::default();
    probes(&mut script, None, true);
    preflight_echo(&mut script);
    script.expect("POST", CHAT, |req| {
        assert!(!req.user().contains("Identify the primary language"));
        let answers = batch_inputs(req)
            .iter()
            .map(|line| {
                if line.starts_with('明') {
                    "The road should reopen tomorrow morning."
                } else {
                    "We should return to the village before sunset."
                }
            })
            .collect::<Vec<_>>();
        Reply::chat(&json!(answers).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "auto", false);
    let game = fixture.game(
        "LocalDetection",
        &[
            "明日になったらこの道が開通するので、朝早くここに戻ってきてください。",
            "日が暮れる前に村まで戻って、荷物をもう一度確認したほうがいいと思います。",
        ],
    );
    let (ok, out) = fixture.translate(&game);
    assert!(
        ok && out.contains("Source: Japanese (detected locally)"),
        "{out}"
    );
    assert!(
        out.contains("Translated: 2") && out.contains("API: 1 calls"),
        "{out}"
    );
    assert!(server
        .finish()
        .iter()
        .all(|req| req.method == "GET" || !req.user().contains("Identify the primary language")));
}

#[test]
fn uncertain_local_detection_rejects_an_unrecognized_chat_answer_without_saving_it() {
    let mut script = Script::default();
    probes(&mut script, None, true);
    script.expect("POST", CHAT, |req| {
        assert!(req.user().contains("Identify the primary language"));
        assert!(req.body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("confidently, return Unknown"));
        Reply::chat("Rune")
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "auto", false);
    let game = fixture.game("UnsureSource", &["Continue"]);
    let (ok, out) = fixture.translate(&game);
    assert!(
        !ok && out.contains("Pick it in the game page or pass --lang"),
        "{out}"
    );
    assert!(!fixture.home.join("games").exists());
    assert!(fs::read_dir(fixture.home.join("state")).is_err());
    server.finish();
}

#[test]
fn a_translation_only_endpoint_is_never_asked_to_detect_an_uncertain_source() {
    let server = Script::default().start();
    let fixture = Fixture::new(&server, "auto", false);
    let cfg_path = fixture.home.join("config.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&cfg_path).unwrap()).unwrap();
    cfg["connections"][0]["model"] = "managed-by-me/Hy-MT2-1.8B-Q4_K_M.gguf".into();
    fs::write(cfg_path, cfg.to_string()).unwrap();
    let game = fixture.game("TranslationOnly", &["Continue"]);
    let (ok, out) = fixture.translate(&game);
    assert!(
        !ok && out.contains("Pick it in the game page or pass --lang"),
        "{out}"
    );
    assert!(server.finish().is_empty());
}

#[test]
fn source_matching_target_skips_translation_and_injection_for_auto_and_explicit_choices() {
    let server = Script::default().start();
    for source in ["auto", "en"] {
        let fixture = Fixture::new(&server, source, false);
        let game = fixture.game(
            "AlreadyEnglish",
            &[
                "After you reach the bridge, wait there until the others catch up.",
                "There should be a little money left in the account by the end of this week.",
            ],
        );
        let (ok, out) = fixture.translate(&game);
        assert!(
            ok && out.contains("This game is already in English."),
            "{out}"
        );
        assert!(!fixture.home.join("games").exists());
        assert!(!fixture.home.join("cache/english_english.json").exists());
    }
    assert!(server.finish().is_empty());
}

const TITLE: &str = "森の約束";
const TITLE_EN: &str = "The Forest Promise";

fn titled_game(fixture: &Fixture, name: &str, title: &str) -> PathBuf {
    let game = fixture.game(name, &[SOURCE]);
    fs::write(
        game.join("data/System.json"),
        json!({"gameTitle": title}).to_string(),
    )
    .unwrap();
    game
}

/// The pair's game names, after the list's version line.
fn games_list(fixture: &Fixture) -> String {
    let text = fs::read_to_string(fixture.home.join("cache/japanese_english.games.txt"))
        .unwrap_or_default();
    match text.split_once('\n') {
        Some(("#rpgmrt-games 1", names)) => names.to_owned(),
        _ => text,
    }
}

/// Translate asks for the game title alone, before any other line, and
/// caches it like any line. The game is in the pair's game list from the start.
#[test]
fn the_title_is_the_first_request_and_the_game_is_started() {
    let mut script = standard_script();
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [TITLE], "the title goes first, alone");
        Reply::chat(&json!([TITLE_EN]).to_string())
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE]);
        Reply::chat(&json!([TARGET]).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = titled_game(&fixture, "Forest", TITLE);
    let (ok, out) = fixture.translate(&game);
    assert!(ok, "{out}");
    assert_eq!(
        games_list(&fixture).trim(),
        format!(
            "/{hash}/Forest\nForest",
            hash = rpgt::cache::game_key(&game).unwrap()
        )
    );
    let started = fs::read_dir(fixture.home.join("scan-summaries/started"))
        .unwrap()
        .count();
    assert_eq!(started, 1, "the start time orders the Translated section");
    let cache = fs::read_to_string(fixture.home.join("cache/japanese_english.json")).unwrap();
    assert!(
        cache.contains(TITLE_EN),
        "the title is cached like any line"
    );
    // Nothing is left: the title is not asked again.
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("2 cached, 0 pending"), "{out}");
    server.finish();
}

/// A failed title keeps the original and is asked first again next time, and
/// the game stays started although its title never came back.
#[test]
fn a_failed_title_is_retried_first_and_the_game_stays_started() {
    let mut script = standard_script();
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = asked.clone();
    script.respond(move |req| {
        let payload = req.user().lines().last().unwrap_or_default().to_owned();
        seen.lock().unwrap().push(payload.clone());
        if payload.contains(TITLE) {
            // The same text back fails the language check every time.
            Reply::chat(&json!([TITLE]).to_string())
        } else if payload.contains(SOURCE) {
            Reply::chat(&json!([TARGET]).to_string())
        } else {
            Reply::chat(req.user())
        }
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = titled_game(&fixture, "Forest", TITLE);
    let (ok, out) = fixture.translate(&game);
    assert!(ok, "{out}");
    let first = asked.lock().unwrap().first().cloned().unwrap();
    assert!(first.contains(TITLE) && !first.contains(SOURCE), "{first}");
    assert_eq!(
        games_list(&fixture).trim(),
        format!(
            "/{hash}/Forest\nForest",
            hash = rpgt::cache::game_key(&game).unwrap()
        )
    );
    let cache = fs::read_to_string(fixture.home.join("cache/japanese_english.json")).unwrap();
    assert!(cache.contains(TARGET) && !cache.contains(TITLE_EN));
    asked.lock().unwrap().clear();
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("1 cached, 1 pending"), "{out}");
    let again = asked.lock().unwrap().clone();
    // Only the title is left, and it is asked again.
    assert!(
        again.iter().any(|payload| payload.contains(TITLE))
            && !again.iter().any(|payload| payload.contains(SOURCE)),
        "{again:?}"
    );
    server.finish();
}

/// A title that is only codes, and the folder-name fallback, are not asked.
#[test]
fn code_only_titles_are_not_asked() {
    let mut script = standard_script();
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE]);
        Reply::chat(&json!([TARGET]).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = titled_game(&fixture, "Codes", "\\C[2]\\I[5]");
    let (ok, out) = fixture.translate(&game);
    assert!(ok, "{out}");
    server.finish();
}

/// A `package.json` title, which the Library shows before `gameTitle`, is the
/// one asked first, and only until it has an answer.
#[test]
fn a_package_title_is_asked_first_once() {
    let mut script = standard_script();
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [TITLE], "the title goes first, alone");
        Reply::chat(&json!([TITLE_EN]).to_string())
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE]);
        Reply::chat(&json!([TARGET]).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("Packaged", &[SOURCE]);
    fs::write(
        game.join("package.json"),
        json!({"name": "packaged", "title": TITLE}).to_string(),
    )
    .unwrap();
    let (ok, out) = fixture.translate(&game);
    assert!(ok, "{out}");
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("2 cached, 0 pending"), "{out}");
    server.finish();
}

#[test]
fn lookahead_asks_plugin_text_after_the_data_and_never_edits_code() {
    let plain = "宝の地図を広げた";
    let pattern = "鍵を%1個見つけた";
    let mut script = standard_script();
    script.expect("POST", CHAT, |request| {
        assert_eq!(batch_inputs(request), [SOURCE], "the data goes first");
        Reply::chat(&json!([TARGET]).to_string())
    });
    script.expect("POST", CHAT, move |request| {
        let mut inputs = batch_inputs(request);
        inputs.sort();
        // Requests carry the slot masked, as for any `%1` line.
        let mut want = vec![plain.to_owned(), pattern.replace("%1", "§1§")];
        want.sort();
        assert_eq!(inputs, want);
        let answers: Vec<_> = batch_inputs(request)
            .iter()
            .map(|text| {
                if text == plain {
                    "Unfolded the treasure map"
                } else {
                    "Found §1§ keys"
                }
            })
            .collect();
        Reply::chat(&json!(answers).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("Lookahead", &[SOURCE]);
    let plugins = game.join("js/plugins");
    fs::create_dir(&plugins).unwrap();
    let plugin_source = format!(
        r#"
        Window_Treasure.prototype.refresh = function () {{
            this.drawText({plain:?}, 0, 0, 300);
            this.drawText("鍵を" + this._count + "個見つけた", 0, 36, 300);
            console.log("デバッグ用の出力です");
            if (this._mode === "隠しモード") {{ return; }}
        }};
    "#
    );
    fs::write(plugins.join("Treasure.js"), &plugin_source).unwrap();
    fs::write(
        game.join("js/plugins.js"),
        r#"var $plugins = [{"name":"Treasure","status":true,"parameters":{}}];"#,
    )
    .unwrap();

    let (ok, out) = fixture.translate(&game);
    assert!(ok, "{out}");
    assert!(
        out.contains("Plugin text: 2 lookahead candidates (1 patterns)"),
        "{out}"
    );
    let copy = Path::new(
        out.lines()
            .find_map(|line| line.strip_prefix("Working copy: "))
            .unwrap(),
    );
    // No code file in the copy changes: the pass only adds backstop rows.
    assert_eq!(
        fs::read(copy.join("js/plugins/Treasure.js")).unwrap(),
        plugin_source.as_bytes()
    );
    let config = fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    let entries: Value = serde_json::from_str(
        config
            .split_once('=')
            .unwrap()
            .1
            .trim()
            .trim_end_matches(';'),
    )
    .unwrap();
    let treasure = entries
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "Treasure")
        .unwrap();
    assert_eq!(treasure["parameters"], json!({}));
    let table: Value = serde_json::from_str(
        entries.as_array().unwrap().last().unwrap()["parameters"]["backstop"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(table["exact"]
        .as_array()
        .unwrap()
        .contains(&json!([plain, "Unfolded the treasure map"])));
    assert!(!table["exact"].to_string().contains("%1"));
    assert_eq!(
        table["patterns"],
        json!([[["鍵を", 0, "個見つけた"], ["Found ", 0, " keys"]]])
    );
    assert_eq!(fixture.working_text(&game), [TARGET]);
    // Cached like any line: a second Translate asks nothing.
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("0 pending"), "{out}");
    server.finish();
}
