//! Per-game source language detection, picker, and session override tests.

use super::*;

#[test]
fn source_picker_removes_auto_uses_detected_language_and_prompts_when_undetected() {
    let mut undetected = entry("UnknownLang", Status::NeedTranslate);
    undetected.source = None;
    let mut app = App {
        entries: vec![undetected],
        selected: Some(0),
        scan: Some(ScanInfo {
            source: None,
            target: "English".into(),
            path: PathBuf::from("/games/UnknownLang"),
            unique: 10,
            pending: 10,
            ..Default::default()
        }),
        ..Default::default()
    };
    app.read_settings();
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let out = ctx.run(screen(), |ctx| app.draw(ctx));
    let text = said(&out);
    assert!(text.contains("Choose…"), "{text}");
    assert!(!text.contains("Auto →"), "{text}");
    let picker = text_center(&out, "Choose…");
    activate_at(picker, |events| {
        let _ = ctx.run(egui::RawInput { events, ..screen() }, |ctx| app.draw(ctx));
    });
    let open = ctx.run(screen(), |ctx| app.draw(ctx));
    assert!(
        !open.shapes.iter().any(|shape| matches!(
            &shape.shape,
            egui::Shape::Text(label) if label.galley.text() == "Auto"
        )),
        "Auto must not appear in the source language dropdown"
    );

    // When a game has a detected source, select_game defaults the picker to it.
    let mut detected = entry("KoreanGame", Status::NeedTranslate);
    detected.source = Some("korean".into());
    app.entries.push(detected);
    app.select_game(1);
    assert_eq!(app.source, "Korean");
    assert_eq!(app.target, "English");
}

#[test]
fn library_detects_each_games_source_ignoring_global_source_language() {
    if std::env::var_os("RPGMRT_GUI_SOURCE_DETECT_SUBPROCESS").is_none() {
        let root =
            std::env::temp_dir().join(format!("rpgt-gui-source-detect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::source_language::library_detects_each_games_source_ignoring_global_source_language",
            ])
            .env("RPGMRT_GUI_SOURCE_DETECT_SUBPROCESS", "1")
            .env("RPGMRT_HOME", root.join("home"))
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            out.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let library = config::app_dir().join("library");
    let make_game = |name: &str, lines: &[&str]| -> PathBuf {
        let dir = library.join(name);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::create_dir_all(dir.join("js")).unwrap();
        std::fs::write(dir.join("js/rmmz_core.js"), "// synthetic MZ").unwrap();
        std::fs::write(
            dir.join("data/System.json"),
            serde_json::json!({ "gameTitle": name }).to_string(),
        )
        .unwrap();
        if !lines.is_empty() {
            let events: Vec<_> = lines
                .iter()
                .map(|line| serde_json::json!({"code": 401, "indent": 0, "parameters": [line]}))
                .collect();
            std::fs::write(
                dir.join("data/CommonEvents.json"),
                serde_json::json!([null, {"id": 1, "name": "", "list": events}]).to_string(),
            )
            .unwrap();
        }
        dir.canonicalize().unwrap()
    };

    let korean = make_game(
        "KoreanGame",
        &[
            "어젯밤 숲 속에서 이상한 빛을 보았습니다.",
            "저 문 너머에는 무엇이 기다리고 있을까요.",
            "열쇠가 없으면 이 앞길로 나아갈 수 없습니다.",
            "마을 사람들은 아무도 내 말을 믿지 않았습니다.",
        ],
    );
    let russian = make_game(
        "RussianGame",
        &[
            "Вчера вечером я видел странный свет в старом лесу.",
            "Что же скрывается за этой тяжелой железной дверью.",
            "Без серебряного ключа мы не сможем пройти дальше по тропе.",
            "Никто в деревне не поверил моему рассказу о башне.",
        ],
    );
    let japanese = make_game(
        "JapaneseGame",
        &[
            "昨日の夜、森の中で不思議な光を見ました。",
            "あの扉の向こうには何があるのだろう。",
            "鍵がないと、この先へは進めません。",
            "村の人たちは誰も信じてくれなかった。",
        ],
    );
    let silent = make_game("SilentGame", &[]);

    std::fs::write(
        config::app_dir().join("config.json"),
        serde_json::json!({
            "config_version": 4,
            "library_paths": [&library],
            "source_language": "Japanese",
            "target_language": "English",
        })
        .to_string(),
    )
    .unwrap();

    let mut cfg = config::load_config();
    let (tx, rx) = std::sync::mpsc::channel();
    jobs::refresh_entries(&cfg, &Default::default(), &tx, &Ctl::default(), &mut |_| {});

    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut app = App {
        cfg: cfg.clone(),
        rx,
        ..Default::default()
    };
    app.read_settings();
    app.pump(&ctx);

    let pick = |app: &mut App, path: &Path| {
        let index = app
            .entries
            .iter()
            .position(|entry| entry.path == path)
            .unwrap_or_else(|| panic!("missing {}", path.display()));
        app.selected = None;
        app.select_game(index);
    };

    pick(&mut app, &korean);
    assert_eq!(app.source, "Korean");
    pick(&mut app, &russian);
    assert_eq!(app.source, "Russian");
    pick(&mut app, &japanese);
    assert_eq!(app.source, "Japanese");

    // Nothing detectable shows "Choose…", never the legacy global Japanese.
    pick(&mut app, &silent);
    assert_eq!(app.source, "");
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(text.contains("Choose…"), "{text}");
    assert!(!text.contains("Japanese →"), "{text}");

    // Saved per-game choice wins over detection.
    let key = cache::game_key(&korean).unwrap();
    cfg.playing
        .games
        .get_or_insert_default()
        .entry(key)
        .or_default()
        .source_language = Some("French".into());
    let (tx, rx) = std::sync::mpsc::channel();
    jobs::refresh_entries(&cfg, &Default::default(), &tx, &Ctl::default(), &mut |_| {});
    app.cfg = cfg;
    app.rx = rx;
    app.pump(&ctx);
    pick(&mut app, &korean);
    assert_eq!(app.source, "French");
}

#[test]
fn in_session_source_override_wins_for_autofix_editor_and_mode_switch() {
    if std::env::var_os("RPGMRT_GUI_OVERRIDE_SUBPROCESS").is_none() {
        let root = std::env::temp_dir().join(format!("rpgt-gui-override-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::source_language::in_session_source_override_wins_for_autofix_editor_and_mode_switch",
            ])
            .env("RPGMRT_GUI_OVERRIDE_SUBPROCESS", "1")
            .env("RPGMRT_HOME", root.join("home"))
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert!(
            out.status.success(),
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }

    let library = config::app_dir().join("library");
    let game_dir = library.join("DetectedJapanese");
    std::fs::create_dir_all(game_dir.join("data")).unwrap();
    std::fs::create_dir_all(game_dir.join("js")).unwrap();
    std::fs::write(game_dir.join("js/rmmz_core.js"), "// synthetic MZ").unwrap();
    std::fs::write(
        game_dir.join("data/System.json"),
        serde_json::json!({ "gameTitle": "DetectedJapanese" }).to_string(),
    )
    .unwrap();
    let events: Vec<_> = [
        "昨日の夜、森の中で不思議な光を見ました。",
        "あの扉の向こうには何があるのだろう。",
        "鍵がないと、この先へは進めません。",
        "村の人たちは誰も信じてくれなかった。",
    ]
    .iter()
    .map(|line| serde_json::json!({"code": 401, "indent": 0, "parameters": [line]}))
    .collect();
    std::fs::write(
        game_dir.join("data/CommonEvents.json"),
        serde_json::json!([null, {"id": 1, "name": "", "list": events}]).to_string(),
    )
    .unwrap();
    std::fs::write(
        config::app_dir().join("config.json"),
        serde_json::json!({
            "config_version": 4,
            "library_paths": [&library],
            "target_language": "English",
        })
        .to_string(),
    )
    .unwrap();

    let cfg = config::load_config();
    let (tx, rx) = std::sync::mpsc::channel();
    jobs::refresh_entries(&cfg, &Default::default(), &tx, &Ctl::default(), &mut |_| {});

    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut app = App {
        cfg,
        rx,
        ..Default::default()
    };
    app.read_settings();
    app.pump(&ctx);
    app.select_game(0);
    assert_eq!(app.source, "Japanese");
    assert_eq!(
        flow::game_source_language(&app.cfg, None, &game_dir)
            .unwrap()
            .as_deref(),
        Some("Japanese")
    );

    // Player picks Korean in-session (before any config write).
    let entry = app.entries[0].clone();
    app.source = "Korean".into();
    app.pairs
        .insert(entry.path.clone(), ("Korean".into(), app.target.clone()));

    // Play / Auto fix and mode switch read the job cfg from cfg_form / cfg_for_game.
    let form_cfg = app.cfg_form();
    assert_eq!(
        flow::effective_source_language(&form_cfg, None, &entry.path)
            .unwrap()
            .as_deref(),
        Some("Korean")
    );
    let autofix_cfg = app.cfg_for_game(&entry.path, "Korean", &app.target);
    assert_eq!(
        flow::effective_source_language(&autofix_cfg, None, &entry.path)
            .unwrap()
            .as_deref(),
        Some("Korean")
    );

    // Mode switch / worker scan see Korean.
    let game = crate::detect::Game::detect(&entry.path.to_string_lossy()).unwrap();
    let scan = jobs::scan_on_worker(&game, &form_cfg, &mut |_| {}, &Ctl::default()).unwrap();
    assert_eq!(scan.source.as_deref(), Some("Korean"));

    // Editor open receives Korean from selected_source + cfg_form.
    assert_eq!(app.selected_source(&entry).as_deref(), Some("korean"));
    let mut open_cfg = app.cfg_form();
    open_cfg.playing.translation_mode = Some(crate::game_mode::GameMode::LoadTime);
    assert_eq!(
        flow::effective_source_language(&open_cfg, None, &entry.path)
            .unwrap()
            .as_deref(),
        Some("Korean")
    );
}
