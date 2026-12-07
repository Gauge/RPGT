//! Drive the same backend entry points the drawer will use against W2's server.
use rpgt::{
    activity::{
        self, ActivityKind, AiEvent, AppEvent, Category, Cursor, Filter, TranslationResult,
    },
    detect::Game,
    flow, library,
    pipeline::Ctl,
};
use rpgt_test_support::{Reply, Script, CHAT, MODEL};
use serde_json::json;
use std::{collections::HashSet, fs};

#[test]
fn activity_records_line_outcomes_requests_and_app_actions() {
    const ACCEPTED: &str = "地下室の扉を開けてください。";
    const KEPT: &str = "ドンドン！";
    const FIXED: &str = "宝箱から%1を取り出します。";
    const PARTIAL: &str = "北の塔へ行ってください。";
    const FAILED: &str = "足元に注意してください。";
    const WRONG: &str = "戻ってから扉を閉めてください。";
    const PARTIAL_ANSWER: &str = "Go to the 北の塔.";
    const FIXED_ANSWER: &str = "Take §1§ from the chest.";
    const ACCEPTED_ANSWER: &str = "Please open the cellar door.";
    let root = std::env::temp_dir().join(format!("rpgt-activity-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let _cleanup = Cleanup(root.clone());
    let home = root.join("home");
    let _env = rpgt_test_support::env::EnvGuard::set(&[
        ("RPGMRT_HOME", home.as_os_str()),
        ("NO_PROXY", std::ffi::OsStr::new("127.0.0.1")),
        ("no_proxy", std::ffi::OsStr::new("127.0.0.1")),
    ]);

    let original = root.join("library/cellar");
    fs::create_dir_all(original.join("js")).unwrap();
    fs::create_dir_all(original.join("data")).unwrap();
    fs::create_dir(root.join("library/unsupported")).unwrap();
    fs::write(original.join("js/rmmz_core.js"), "// engine stub").unwrap();
    fs::write(original.join("js/plugins.js"), "var $plugins = [];\n").unwrap();
    fs::create_dir_all(original.join("img/pictures")).unwrap();
    fs::write(original.join("img/pictures/\u{3058}.png"), "picture").unwrap();
    let list: Vec<_> = [ACCEPTED, KEPT, FIXED, PARTIAL, FAILED, ACCEPTED]
        .iter()
        .map(|s| json!({"code": 401, "parameters": [s]}))
        .collect();
    fs::write(
        original.join("data/Map001.json"),
        json!({"events": [null, {"pages": [{"list": list}]}]}).to_string(),
    )
    .unwrap();

    let mut script = Script::default();
    script.chat(Reply::chat(r#"["uno","dos","tres","cuatro"]"#));
    script.chat(Reply::chat(r#"{"a":"ok"}"#));
    script.chat(Reply::chat("OK"));
    script.expect("POST", CHAT, |req| Reply::chat(req.user()));
    script.chat(Reply::raw(429, "try again").retry_after(0));
    script.expect("POST", CHAT, |_| {
        Reply::json(
            200,
            json!({
                "choices": [{
                    "message": {"content": json!([ACCEPTED_ANSWER, KEPT, "Take it from the chest.", PARTIAL_ANSWER, WRONG]).to_string()},
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 42, "completion_tokens": 18},
                "timings": {"cache_n": 20, "prompt_ms": 80, "predicted_ms": 400}
            }),
        )
    });
    script.chat(Reply::chat(FIXED_ANSWER));
    script.chat(Reply::chat(PARTIAL_ANSWER));
    script.chat(Reply::raw(401, "private server detail"));
    script.chat(Reply::raw(401, "private server detail"));
    let server = script.start();
    let mut cfg = serde_json::from_value(json!({
        "api_url": server.url(),
        "model": MODEL,
        "source_language": "Japanese",
        "target_language": "English",
        "trace_api": false,
        "batch_strings": 40,
    }))
    .unwrap();
    let guard = activity::start_session(&cfg).unwrap();
    let log = activity::session().unwrap();
    let mut cli = Vec::new();
    let mut print = |m: &str| cli.push(m.to_owned());
    let ctl = Ctl::silent();
    assert_eq!(
        library::list_dir_with_config(&root.join("library"), &cfg).len(),
        2
    );
    let game = Game::detect(original.to_str().unwrap()).unwrap();
    let (stats, _) =
        flow::translate_and_inject(&game, &mut cfg, None, false, false, &mut print, &ctl, || ())
            .unwrap();
    assert_eq!(
        (stats.translated, stats.partial.len(), stats.failed.len()),
        (3, 1, 1)
    );

    flow::inject_game_with_mode(
        &game,
        &cfg,
        "Japanese",
        "English",
        rpgt::workdir::CopyMode::Rebuild,
        &mut print,
        &ctl,
    )
    .unwrap();
    server.finish();

    let translations = log.query(&Filter {
        category: Some(Category::Translation),
        game: Some(&game.path),
        text: "",
    });
    assert_eq!(translations.len(), 6);
    let mut locations = HashSet::new();
    for row in translations {
        let ActivityKind::Translation(translation) = &row.kind else {
            unreachable!()
        };
        assert!(translation.location.file.ends_with("Map001.json"));
        assert!(locations.insert(translation.location.path.as_str().to_owned()));
        match translation.source.as_str() {
            ACCEPTED => assert_eq!(translation.result, TranslationResult::Accepted),
            KEPT => assert!(matches!(
                translation.result,
                TranslationResult::KeptUnchanged { .. }
            )),
            FIXED => {
                assert_eq!(translation.result, TranslationResult::FixedOnRetry);
                assert_eq!(
                    translation.translation.as_deref(),
                    Some("Take %1 from the chest.")
                );
            }
            PARTIAL => assert_eq!(translation.result, TranslationResult::Partial),
            FAILED => assert!(matches!(
                translation.result,
                TranslationResult::Failed { .. }
            )),
            other => panic!("unexpected source {other}"),
        }
    }

    let all = log.poll(Cursor::default(), 1_000);
    assert!(log.poll(all.next, 100).events.is_empty());
    let kinds: Vec<_> = all.events.iter().map(|e| &e.kind).collect();
    let has = |check: fn(&ActivityKind) -> bool| kinds.iter().any(|k| check(k));
    assert!(has(|k| matches!(
        k,
        ActivityKind::App(AppEvent::LibraryLoaded {
            games: 1,
            unsupported: 1
        })
    )));
    assert!(has(|k| matches!(
        k,
        ActivityKind::App(AppEvent::ScanDone {
            unique: 5,
            pending: Some(5),
            ..
        })
    )));
    assert!(has(|k| matches!(
        k,
        ActivityKind::App(AppEvent::WorkingCopyCreated { .. })
    )));
    let summary = kinds
        .iter()
        .find_map(|kind| match kind {
            ActivityKind::App(AppEvent::TranslationDone(summary)) => Some(summary),
            _ => None,
        })
        .expect("Activity should show the translation speed summary");
    assert_eq!((summary.lines, summary.failed, summary.partial), (5, 1, 1));
    assert_eq!(
        (summary.prompt_tokens, summary.cached_prompt_tokens),
        (42, 20)
    );
    assert_eq!(summary.http_retries, 1);
    assert!(summary.injection_seconds.is_some());
    assert!(cli.iter().any(|line| line == &summary.to_string()));
    assert!(has(|k| matches!(
        k,
        ActivityKind::App(AppEvent::WorkingCopyRebuilt { .. })
    )));
    // Recorded when the copy is created and again when the rebuild restores
    // the alias, never on a prepare that adds nothing.
    let aliased: Vec<_> = all
        .events
        .iter()
        .filter(|e| {
            matches!(
                e.kind,
                ActivityKind::App(AppEvent::UnicodeNamesAliased { .. })
            )
        })
        .map(|e| e.kind.to_string())
        .collect();
    assert!(!aliased.is_empty());
    assert!(aliased
        .iter()
        .all(|text| text
            == "Made 1 file name available in both Unicode forms so the game can find it"));
    assert!(has(
        |k| matches!(k, ActivityKind::Ai(AiEvent::Translator { model, source: activity::TranslatorSource::Local, .. }) if model == MODEL)
    ));
    let requests: HashSet<_> = kinds
        .iter()
        .filter_map(|k| match k {
            ActivityKind::Ai(AiEvent::Request { id, .. }) => Some(*id),
            _ => None,
        })
        .collect();
    let responses: HashSet<_> = kinds
        .iter()
        .filter_map(|k| match k {
            ActivityKind::Ai(AiEvent::Response { id, .. }) => Some(*id),
            _ => None,
        })
        .collect();
    assert_eq!(requests, responses);
    assert!(has(
        |k| matches!(k, ActivityKind::Ai(AiEvent::Request { batch_size: 5, attempt: 2, bytes, timeout_seconds: 600, .. }) if *bytes > 0)
    ));
    assert!(has(
        |k| matches!(k, ActivityKind::Ai(AiEvent::Response { status: Some(200), tokens_in: Some(42), tokens_out: Some(18), finish_reason: Some(reason), .. }) if reason == "stop")
    ));
    assert!(has(
        |k| matches!(k, ActivityKind::Ai(AiEvent::Retry { id: Some(_), reason, next, .. }) if reason.contains("429") && next.contains("waiting for rate limit"))
    ));
    assert!(has(
        |k| matches!(k, ActivityKind::Ai(AiEvent::Failure { id: Some(_), reason, .. }) if reason.contains("401"))
    ));
    assert!(has(
        |k| matches!(k, ActivityKind::Problem(p) if p.line.as_ref().is_some_and(|line| line.source == FIXED && line.answer.as_deref() == Some("Take it from the chest.")))
    ));
    assert!(all
        .events
        .iter()
        .filter(|row| matches!(row.kind, ActivityKind::Ai(_)))
        .all(|row| row.game.as_ref().is_some_and(|g| g.path == game.path)));

    drop(guard);
    let archive = activity::Store::new(&home);
    let mut warnings = activity::Warnings::default();
    let sessions = archive.list(&mut warnings).unwrap();
    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].clean);
    assert_eq!(sessions[0].games[0].path, game.path);
    assert_eq!(sessions[0].counts[&Category::Translation], 6);
    let mut reloaded = Vec::new();
    archive
        .read_events(&sessions[0].id, &mut warnings, |event| {
            reloaded.push(event);
            Ok(())
        })
        .unwrap();
    assert_eq!(warnings.message(), None);
    assert!(reloaded.iter().eq(all.events.iter().map(|row| &**row)));

    let run = |args: &[&str]| {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .args(["activity"])
            .args(args)
            .env("RPGMRT_HOME", &home)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    };
    let listed = run(&["--list"]);
    assert_eq!(listed.lines().count(), 1);
    assert!(listed.starts_with(&sessions[0].id));
    assert!(listed.contains(&game.title));
    let shown = run(&[
        "--show",
        "last",
        "--type",
        "translation",
        "--game",
        &game.title,
        "--search",
        "CELLAR",
    ]);
    assert_eq!(
        shown,
        log.copy_text(&Filter {
            category: Some(Category::Translation),
            game: Some(&game.path),
            text: "CELLAR",
        })
    );
    assert!(shown.contains(ACCEPTED_ANSWER));
    assert_eq!(
        run(&["--show", &sessions[0].id]),
        log.copy_text(&Filter::default())
    );
    assert_eq!(archive.list(&mut warnings).unwrap().len(), 1);

    let telemetry = fs::read_dir(home.join("telemetry")).unwrap();
    for file in telemetry {
        let text = fs::read_to_string(file.unwrap().path()).unwrap();
        assert!(!text.contains(ACCEPTED_ANSWER));
        assert!(!text.contains("private server detail"));
    }
}

#[test]
fn cli_activity_is_enabled_by_default_and_honors_the_saved_switch() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target/activity-fixtures")
        .join(format!("activity-cli-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let _cleanup = Cleanup(root.clone());
    fs::create_dir(root.join("library")).unwrap();
    let cli = |args: &[&str]| {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .args(args)
            .env("RPGMRT_HOME", &root)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    };
    let library = root.join("library");
    let scan = ["library", "--path", library.to_str().unwrap()];
    cli(&scan);
    let listing = String::from_utf8(cli(&["activity", "--list"]).stdout).unwrap();
    let id = listing.split_whitespace().next().unwrap();
    fs::write(
        root.join("config.json"),
        r#"{"config_version":2,"keep_activity_log":false}"#,
    )
    .unwrap();
    let shown = cli(&["activity", "--show", "last", "--type", "app"]);
    assert!(String::from_utf8_lossy(&shown.stdout).contains("Library loaded: 0 games"));

    let archive = root.join("activity");
    let index = fs::read(archive.join("index.json")).unwrap();
    cli(&scan);
    assert_eq!(cli(&["activity", "--list"]).stdout, listing.as_bytes());
    assert_eq!(fs::read(archive.join("index.json")).unwrap(), index);

    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(archive.join(format!("{id}.jsonl")))
        .unwrap();
    writeln!(file, r#"{{"v":2,"unknown":true}}"#).unwrap();
    writeln!(file, r#"{{"v":3,"event":null}}"#).unwrap();
    drop(file);
    let with_future = cli(&["activity", "--show", "last"]);
    assert_eq!(with_future.stdout, shown.stdout);
    assert_eq!(
        String::from_utf8_lossy(&with_future.stderr)
            .lines()
            .collect::<Vec<_>>(),
        ["Skipped saved Activity with an unsupported version."]
    );
}

#[test]
fn activity_ring_reports_eviction_filters_and_export_round_trip() {
    let log = activity::ActivityLog::new(2);
    let game = activity::GameRef {
        path: "/synthetic/original".into(),
        title: "Cellar".into(),
    };
    let app = ActivityKind::App(AppEvent::LibraryLoaded {
        games: 1,
        unsupported: 0,
    });
    log.push(None, app.clone());
    let first = log.poll(Cursor::default(), 1);
    assert_eq!(first.events.len(), 1);
    assert_eq!(first.dropped_total, 0);
    for _ in 0..2 {
        log.push(None, app.clone());
    }
    log.push(
        Some(game.clone()),
        ActivityKind::Translation(activity::Translation {
            source: "Une cloche".into(),
            translation: Some("A bell".into()),
            location: activity::Location {
                file: "Map002.json".into(),
                path: "/events/1".into(),
                script_offset: None,
            },
            result: TranslationResult::Accepted,
        }),
    );
    let page = log.poll(first.next, 1);
    assert_eq!((page.missed, page.dropped_total), (1, 2));
    assert_eq!(page.events[0].kind, app);
    let latest = log.poll(page.next, 10);
    assert_eq!(latest.events.len(), 1);
    assert!(log.poll(latest.next, 10).events.is_empty());
    let filter = Filter {
        category: Some(Category::Translation),
        game: Some(&game.path),
        text: "MAP002.JSON",
    };
    let result = log.query(&filter);
    assert_eq!(result, latest.events);
    assert!(log.copy_text(&filter).contains("Une cloche → A bell"));
    assert!(log
        .query(&Filter {
            text: "missing",
            ..filter
        })
        .is_empty());
    assert!(log
        .query(&Filter {
            game: Some(std::path::Path::new("/somewhere/else")),
            ..filter
        })
        .is_empty());

    let path =
        std::env::temp_dir().join(format!("rpgt-activity-export-{}.jsonl", std::process::id()));
    log.save_to_file(&path).unwrap();
    let exported = fs::read_to_string(&path).unwrap();
    assert!(log.save_to_file(&path).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), exported);
    fs::remove_file(path).unwrap();
    let mut rows = exported
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap());
    assert_eq!(rows.next().unwrap(), json!({"v": 1, "dropped": 2}));
    let exported_events = rows
        .map(|row| {
            assert_eq!(row["v"], 1);
            let event: activity::ActivityEvent =
                serde_json::from_value(row["event"].clone()).unwrap();
            assert_eq!(row["text"].as_str().unwrap(), event.to_string());
            event
        })
        .collect::<Vec<_>>();
    assert_eq!(
        exported_events,
        [(*page.events[0]).clone(), (*result[0]).clone()]
    );
}
