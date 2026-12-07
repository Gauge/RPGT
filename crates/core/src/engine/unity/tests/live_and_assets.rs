//! Unity shipped asset preparation and live translation pipeline tests.

use super::*;

#[test]
fn shipped_unity_text_is_prepared_on_translate_and_shared_with_play() {
    child("live_and_assets::shipped_translate_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn shipped_translate_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), None);
    let original = home.join("library/Shipped");
    game(&original);
    let asset = original.join("Game_Data/resources.assets");
    let escaped = r"扉を開けてください。\n先に進んでください。";
    let dialogue = json!([
        "Start",
        DOOR,
        escaped.replace(r"\n", "\n"),
        "ここで少し待ってください。",
        "一緒に村へ帰りましょう。"
    ])
    .to_string()
    .replacen('[', "[NaN,", 1);
    fs::write(
        &asset,
        text_assets(&[
            ("scene.json", &dialogue),
            (
                "table.csv",
                "key,en,ja\na,Hidden English,あなたの出番です。",
            ),
        ]),
    )
    .unwrap();
    let game = detect(&original).unwrap();
    let cfg = crate::config::load_config();
    assert!(crate::extract::extract(
        &game,
        crate::engine::scan_cfg(&cfg, &game).unwrap().as_ref(),
        game.assets().as_ref()
    )
    .unwrap()
    .unique
    .is_empty());
    assert!(!shipped_file(&game).unwrap().exists());
    let copy =
        workdir::prepare_with_mode(&game, "English", "English", CopyMode::Reuse, &mut |_| {})
            .unwrap();
    let guard = |path: &Path| crate::platform::verify_write(&copy, path);
    rpgt_unity::install::install(
        &rpgt_unity::GameCopy::new(&copy, &guard),
        &Default::default(),
    )
    .unwrap();
    let mut run_cfg = cfg.clone();
    let ctl = crate::pipeline::Ctl::silent();
    let normal = crate::engine::scan_cfg(&run_cfg, &game).unwrap();
    let stats = crate::pipeline::translate_game_ctl(
        &game,
        &mut run_cfg,
        normal.as_ref(),
        Some(1),
        false,
        &mut |_| {},
        &ctl,
    )
    .unwrap();
    assert_eq!(stats.source_lang, "Japanese");
    assert_eq!(stats.translated, 1);
    assert_eq!(
        super::session::known(&original, "Japanese", "English").unwrap(),
        [(DOOR.into(), "Please open the door.".into())]
    );

    let record = shipped::read(&original).unwrap().unwrap();
    assert!(record.lines.iter().any(|line| line == "あなたの出番です。"));
    assert!(!record
        .lines
        .iter()
        .any(|line| line.contains("Hidden English")));
    let cache_path = shipped_file(&game).unwrap();
    let before = fs::read(&cache_path).unwrap();
    let fields: serde_json::Value = serde_json::from_slice(&before).unwrap();
    assert!(fields.get("neutral").is_none() && fields.get("localized").is_none());
    shipped::prepare(&game, &cfg, &ctl, &mut |_| {}).unwrap();
    assert_eq!(before, fs::read(&cache_path).unwrap());

    lines::add(&original, [DOOR].into_iter()).unwrap();
    let scope = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let assets = game.assets();
    let extracted = crate::extract::extract(&game, scope.as_ref(), assets.as_ref()).unwrap();
    assert_eq!(
        extracted
            .locations
            .iter()
            .filter(|(_, _, text)| text == DOOR)
            .count(),
        1
    );

    let canonical = Coded::new(&lines::display(escaped)).text;
    let mut cache = TranslationCache::for_game(&original, "Japanese", "English").unwrap();
    cache.put(&canonical, "Please open the door.\nThen walk ahead.");
    cache.flush().unwrap();
    let injected =
        crate::flow::inject_game(&game, &cfg, "Japanese", "English", false, &mut |_| {}, &ctl)
            .unwrap();
    assert_eq!(injected.applied, 2);
    let seeded = fs::read_to_string(copy.join("BepInEx/Translation/en/Text/rpgt.txt")).unwrap();
    assert_eq!(seeded.lines().count(), 3);
    assert!(seeded.contains(r"=Please open the door.\\nThen walk ahead."));
    assert!(seeded.contains(r"=Please open the door.\nThen walk ahead."));
    let session = Session::listen(
        &game,
        &copy,
        Translator {
            source: Some("Japanese".into()),
            target: Some("English".into()),
            ..Translator::default()
        },
    )
    .unwrap();
    assert_eq!(
        ask(&session, &[DOOR, escaped]),
        [
            (0, "Please open the door.".into()),
            (1, r"Please open the door.\nThen walk ahead.".into()),
        ]
    );
    let hash = crate::rpgmaker::text_key(DOOR);
    let old_location = crate::cache::location_key(lines::FILE, &[Seg::Idx(0)], None);
    let before_edit = cache.edit_snapshot(&hash, &old_location);
    let mut after_edit = before_edit.clone();
    after_edit.replace(
        &hash,
        true,
        crate::cache::Entry::new(
            "Open the door, please.",
            crate::cache::Provenance::new(crate::cache::Pass::Manual, None, true),
        ),
    );
    crate::cache::edit_update(
        &original,
        ("Japanese", "English"),
        (&hash, &old_location),
        &before_edit,
        &after_edit,
        true,
    )
    .unwrap();
    let scope = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let extracted = crate::extract::extract(&game, scope.as_ref(), assets.as_ref()).unwrap();
    assert!(extracted.locations.iter().any(|(file, path, text)| {
        file == lines::FILE && *path == [Seg::Idx(0)] && text == DOOR
    }));
    assert!(super::session::known(&original, "Japanese", "English")
        .unwrap()
        .contains(&(DOOR.into(), "Open the door, please.".into())));

    fs::write(
        &asset,
        text_assets(&[("scene.txt", "お茶を飲みましょう。")]),
    )
    .unwrap();
    shipped::prepare(&game, &cfg, &ctl, &mut |_| {}).unwrap();
    assert_ne!(before, fs::read(cache_path).unwrap());
    assert_eq!(
        shipped::read(&original).unwrap().unwrap().lines,
        ["お茶を飲みましょう。"]
    );

    let long_line = "長い文章が続きます。".repeat(2000);
    fs::write(
        &asset,
        text_assets(&[("scene.txt", &format!("明日また会いましょう。\n{long_line}"))]),
    )
    .unwrap();
    for _ in 0..2 {
        let mut warned = false;
        shipped::prepare(&game, &cfg, &ctl, &mut |line| {
            warned |= line.contains("safety limit");
        })
        .unwrap();
        assert!(warned);
        assert_eq!(
            shipped::read(&original).unwrap().unwrap().lines,
            ["明日また会いましょう。"]
        );
    }
}

#[test]
fn unity_live_scan_keeps_seen_locations_without_opening_shipped_text() {
    child("live_and_assets::unity_live_scan_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_live_scan_child() {
    let original = crate::config::app_dir().join("library/Live");
    game(&original);
    let game = detect(&original).unwrap();
    let path = shipped_file(&game).unwrap();
    // A live request can still work when the large shipped list is unreadable.
    fs::create_dir_all(path).unwrap();
    lines::add(&original, ["先に行きます。", DOOR].into_iter()).unwrap();
    let only = [DOOR.to_owned()].into_iter().collect();
    let scan = Scan::live(&game, &only).unwrap();
    let assets = game.assets();
    let ex = crate::extract::extract(&game, &scan, assets.as_ref()).unwrap();
    assert_eq!(ex.unique, [DOOR]);
    assert_eq!(
        ex.locations,
        [(lines::FILE.to_owned(), vec![Seg::Idx(1)], DOOR.to_owned())]
    );
}

#[test]
fn unity_live_cache_reuses_answers_until_the_pair_changes_on_disk() {
    child("live_and_assets::unity_live_cache_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_live_cache_child() {
    let original = crate::config::app_dir().join("library/LiveCache");
    game(&original);
    let mut persisted = TranslationCache::for_game(&original, "Japanese", "English").unwrap();
    persisted.put(DOOR, "Please open the door.");
    persisted.flush().unwrap();
    let mut live = super::live_cache::LiveCache::default();
    let mut read = || {
        live.read(&original, "Japanese", "English")
            .unwrap()
            .get(DOOR)
            .unwrap()
            .as_ptr()
    };
    let first = read();
    assert_eq!(first, read(), "unchanged requests reuse the same cache");
    persisted.put(DOOR, "Open the door, please.");
    persisted.flush().unwrap();
    assert_eq!(
        live.read(&original, "Japanese", "English")
            .unwrap()
            .get(DOOR),
        Some("Open the door, please.")
    );
    assert_eq!(
        crate::cache::body_parse_count(&persisted.path),
        0,
        "LiveCache refresh after a same-process flush must reuse the in-memory pair"
    );
}

#[test]
fn unity_prepare_scans_assets_once_and_reuses_snapshot_for_inject() {
    child("live_and_assets::unity_prepare_once_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_prepare_once_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), None);
    let original = home.join("library/ShippedOnce");
    game(&original);
    let asset = original.join("Game_Data/resources.assets");
    let dialogue = json!([
        "Start",
        DOOR,
        "ここで少し待ってください。",
        "一緒に村へ帰りましょう。",
        "共通の台詞です。"
    ])
    .to_string();
    let csv = "key,en,ja\na,Hidden English,あなたの出番です。\nb,Shared line.,共通の台詞です。";
    let loc_json = r#"{"en":"English table line.","ja":"表の日本語テキストです。"}"#;
    fs::write(
        &asset,
        text_assets(&[
            ("scene.json", &dialogue),
            ("table.csv", csv),
            ("loc.json", loc_json),
        ]),
    )
    .unwrap();
    let game = detect(&original).unwrap();
    let cfg = crate::config::load_config();
    let ctl = crate::pipeline::Ctl::silent();

    // 1. Cold shipped::prepare with two-locale tables walks assets once and
    // produces the exact same lines and catalog as a direct locale scan.
    shipped::reset_test_counters();
    let snapshot = shipped::prepare(&game, &cfg, &ctl, &mut |_| {}).unwrap();
    assert_eq!(
        shipped::test_scan_runs(),
        1,
        "prepare must walk Unity assets once when localization tables match the detected source"
    );
    assert_eq!(shipped::test_read_calls(), 0);
    assert_eq!(snapshot.source.as_deref(), Some("Japanese"));
    assert_eq!(snapshot.target, "English");
    assert!(snapshot.lines.iter().any(|l| l == "あなたの出番です。"));
    assert!(snapshot
        .lines
        .iter()
        .any(|l| l == "表の日本語テキストです。"));
    assert!(!snapshot
        .lines
        .iter()
        .any(|l| l.contains("Hidden English") || l.contains("English table line")));

    // Compare against the old direct two-pass read_game_until result.
    let direct = rpgt_unity::assets::read_game_until(
        &game.path,
        rpgt_unity::assets::Options {
            source_locale: Some("ja"),
            locale_key: Some(&|label| {
                let key = crate::lang::canonical_lang_key(label);
                (key != "unknown" && crate::lang::code(&key).is_some()).then_some(key)
            }),
            is_translatable: &|text| {
                let text = Coded::new(text).text;
                crate::engine::is_translatable(&text)
                    && crate::scriptcheck::may_be_source(&text, "Japanese", "English")
            },
        },
        &|| false,
    );
    let expected_lines: Vec<String> = direct.lines.iter().map(|l| l.text.clone()).collect();
    let expected_catalog = super::catalog::describe(&direct);
    assert_eq!(snapshot.lines, expected_lines);
    let snapshot_json = serde_json::to_value(snapshot.as_ref()).unwrap();
    assert_eq!(snapshot_json["version"], 2);
    assert_eq!(
        snapshot_json["catalog"],
        serde_json::to_value(&expected_catalog).unwrap()
    );
    // Snapshot file is still persisted on disk for Play/Library/Editor/later runs.
    let cache_path = shipped_file(&game).unwrap();
    assert!(cache_path.exists());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(&cache_path).unwrap()).unwrap(),
        snapshot_json
    );

    // 2. Full cold translate_and_inject walks assets once and never re-parses
    // the snapshot file during translate or inject.
    let copy =
        workdir::prepare_with_mode(&game, "English", "English", CopyMode::Reuse, &mut |_| {})
            .unwrap();
    let guard = |path: &Path| crate::platform::verify_write(&copy, path);
    rpgt_unity::install::install(
        &rpgt_unity::GameCopy::new(&copy, &guard),
        &Default::default(),
    )
    .unwrap();
    fs::remove_file(&cache_path).unwrap();
    shipped::reset_test_counters();
    let mut run_cfg = cfg.clone();
    let (stats, injected) = crate::flow::translate_and_inject(
        &game,
        &mut run_cfg,
        Some(1),
        false,
        false,
        &mut |_| {},
        &ctl,
        || {},
    )
    .unwrap();
    assert_eq!(stats.source_lang, "Japanese");
    assert_eq!(stats.translated, 1);
    assert!(injected.is_some());
    assert_eq!(
        shipped::test_scan_runs(),
        1,
        "cold translate_and_inject must walk Unity assets once"
    );
    assert_eq!(
        shipped::test_read_calls(),
        0,
        "cold translate_and_inject must hand the in-memory snapshot to translate and inject without re-parsing it"
    );

    // 3. GUI PendingInjection path also reuses the in-memory snapshot.
    fs::remove_file(&cache_path).unwrap();
    shipped::reset_test_counters();
    let mut run_cfg = cfg.clone();
    let stats = crate::flow::translate_drafts_with_session(
        &game,
        &mut run_cfg,
        Some(1),
        false,
        &mut |_| {},
        &ctl,
        None,
    )
    .unwrap();
    let pending = crate::flow::PendingInjection::for_translation(&game, run_cfg, &stats).unwrap();
    assert!(pending
        .when_closed(&game, false, &mut |_| {}, &ctl)
        .unwrap()
        .is_some());
    assert_eq!(shipped::test_scan_runs(), 1);
    assert_eq!(
        shipped::test_read_calls(),
        0,
        "PendingInjection::when_closed must not re-parse the snapshot file"
    );

    // 4. Warm run reads the cached snapshot once in prepare, walks 0 times,
    // and never re-parses it in translate or inject.
    shipped::reset_test_counters();
    let mut run_cfg = cfg.clone();
    let (_, injected) = crate::flow::translate_and_inject(
        &game,
        &mut run_cfg,
        Some(1),
        false,
        false,
        &mut |_| {},
        &ctl,
        || {},
    )
    .unwrap();
    assert!(injected.is_some());
    assert_eq!(shipped::test_scan_runs(), 0);
    assert_eq!(
        shipped::test_read_calls(),
        1,
        "warm translate_and_inject must parse the cached snapshot only once"
    );
}

#[test]
fn unity_live_does_not_reread_lines_json_and_preserves_indexes_after_restart() {
    child("live_and_assets::unity_live_lines_store_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_live_lines_store_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), Some("Japanese"));
    let original = home.join("library/LinesStore");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    // Seed existing seen lines before the session starts.
    lines::add(&original, [DOOR, KEY].into_iter()).unwrap();
    let translator = || Translator {
        target: Some("English".into()),
        ..Translator::default()
    };

    let session = Session::listen(&detected, &home, translator()).unwrap();
    let line1 = "1番の家の前を通った。";
    let line2 = "2番の家の前を通った。";
    let ans1 = ask(&session, &[line1]);
    assert_eq!(ans1.len(), 1);
    let reads_after_batch1 = lines::read_count(&original);
    assert!(
        reads_after_batch1 >= 1,
        "initial load should have read lines.json once"
    );

    let ans2 = ask(&session, &[line2]);
    assert_eq!(ans2.len(), 1);
    assert_eq!(
        lines::read_count(&original),
        reads_after_batch1,
        "second batch must not re-read lines.json"
    );
    drop(session);

    // After restart, existing indexes must be unchanged and new lines appended in order.
    let persisted = lines::read(&original).unwrap();
    assert_eq!(persisted, [DOOR, KEY, line1, line2]);

    let restarted = Session::listen(&detected, &home, translator()).unwrap();
    let line3 = "3番の家の前を通った。";
    let ans3 = ask(&restarted, &[line3]);
    assert_eq!(ans3.len(), 1);
    drop(restarted);
    assert_eq!(
        lines::read(&original).unwrap(),
        [DOOR, KEY, line1, line2, line3]
    );
}

#[test]
fn unity_live_notes_game_once_for_two_batches() {
    child("live_and_assets::unity_live_note_game_once_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_live_note_game_once_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), Some("Japanese"));
    let original = home.join("library/NoteOnce");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    let session = Session::listen(
        &detected,
        &home,
        Translator {
            target: Some("English".into()),
            ..Translator::default()
        },
    )
    .unwrap();

    assert_eq!(ask(&session, &["1番の家の前を通った。"]).len(), 1);
    assert_eq!(ask(&session, &["2番の家の前を通った。"]).len(), 1);
    // Drop joins the worker thread so post-reply bookkeeping for batch 2 is complete.
    drop(session);

    assert_eq!(
        crate::cache::note_game_count(&original),
        1,
        "note_game must run once across two live batches"
    );
}

#[test]
fn unity_live_requests_match_standard_scan_pipeline() {
    child("live_and_assets::unity_live_requests_identity_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_live_requests_identity_child() {
    let home = crate::config::app_dir();
    let original = home.join("library/RequestIdentity");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    let inputs = [DOOR, KEY];

    // 1. Capture requests sent by the standard Scan::live + pipeline::translate_only path.
    let before_server = model();
    settings(&before_server.url(), Some("Japanese"));
    lines::add(&original, inputs.into_iter()).unwrap();
    let mut cfg = crate::config::try_load_config().unwrap();
    cfg.insert("source_language".into(), "Japanese".into());
    cfg.insert("target_language".into(), "English".into());
    let only: std::collections::HashSet<String> = inputs
        .iter()
        .map(|raw| Coded::new(&lines::display(raw)).text)
        .collect();
    let scan = Scan::live(&detected, &only).unwrap();
    let ctl = crate::pipeline::Ctl::silent();
    crate::pipeline::translate_only(
        &detected,
        &mut cfg,
        &scan,
        &only,
        &mut |_| {},
        &ctl,
        None,
        None,
    )
    .unwrap();
    let before_requests: Vec<Value> = before_server
        .finish()
        .into_iter()
        .map(|req| req.body)
        .collect();
    let before_cache = TranslationCache::for_game(&original, "Japanese", "English").unwrap();
    let before_answers: Vec<Option<String>> = inputs
        .iter()
        .enumerate()
        .map(|(i, raw)| {
            let coded = Coded::new(&lines::display(raw));
            lines::answer(&before_cache, Some(i), &coded.text).map(|ans| coded.restore(&ans))
        })
        .collect();

    // 2. Clear cache and lines.json, then run the exact same lines through the live Session.
    let _ = fs::remove_dir_all(crate::config::cache_dir());
    let _ = fs::remove_file(crate::game_store::unity_lines(&original).unwrap());
    let after_server = model();
    settings(&after_server.url(), Some("Japanese"));
    let session = Session::listen(
        &detected,
        &home,
        Translator {
            target: Some("English".into()),
            ..Translator::default()
        },
    )
    .unwrap();
    let live_answers = ask(&session, &inputs);
    drop(session);
    let after_requests: Vec<Value> = after_server
        .finish()
        .into_iter()
        .map(|req| req.body)
        .collect();

    assert_eq!(
        before_requests, after_requests,
        "live Unity worker must send identical requests to the standard pipeline"
    );
    let after_answers: Vec<Option<String>> =
        live_answers.into_iter().map(|(_, t)| Some(t)).collect();
    assert_eq!(before_answers, after_answers);
}
