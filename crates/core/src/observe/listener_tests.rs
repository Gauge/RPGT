use super::*;

#[test]
fn a_counted_label_in_source_writing_is_queued() {
    // One source-only letter beside a number: a floor, a turn, a count.
    for text in ["1階：", "10層～", "【3】階"] {
        assert!(
            runtime_source_language(text, "japanese", "english"),
            "{text}"
        );
    }
    // Target-language writing in it, or no number: still abstained.
    for text in ["B1階・", "階", "Floor 1"] {
        assert!(
            !runtime_source_language(text, "japanese", "english"),
            "{text}"
        );
    }
}

#[test]
fn a_draw_with_no_visible_row_names_its_window() {
    let body = serde_json::json!({
        "visible": [{"t": "その他", "cls": "Window_Help"}],
        "lines": [{"t": "組み立てた行", "w": "Window_PartyLog"}],
        "drawn": [{"t": "一文字", "w": "Bitmap"}],
    });
    assert_eq!(draw_class(&body, "その他").as_deref(), Some("Window_Help"));
    assert_eq!(
        draw_class(&body, "組み立てた行").as_deref(),
        Some("Window_PartyLog")
    );
    assert_eq!(draw_class(&body, "一文字"), None);
    assert_eq!(
        window_class("Window_PartyLog at 0,0 · 20px"),
        "Window_PartyLog"
    );
    assert_eq!(window_class("drawn"), "drawn");
    assert_eq!(window_class("game text here"), "other");
}

#[test]
fn a_message_sighting_carries_the_name_box() {
    let body = serde_json::json!({
        "windows": [{"w": "Window_NameBox", "text": " Ann "}, {"w": "Window_Message", "text": "x"}],
    });
    assert_eq!(name_box(&body).as_deref(), Some("Ann"));
    let none = serde_json::json!({"windows": [{"w": "Window_Message", "text": "x"}]});
    assert_eq!(name_box(&none), None);
}

#[test]
fn a_growing_feed_is_decoded_once_per_row() {
    let dir = std::env::temp_dir().join(format!("rpgt-feed-read-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let feed = dir.join("session.jsonl");
    let row = |tick: u64, text: &str| {
        format!(
            "{}\n",
            json!({"v": 2, "tick": tick, "src": [{"k": "show_text", "t": text}]})
        )
    };
    let key = |text: &str| string_key(&sighting_key(text));
    let summary = |bytes: u64| SessionSummary {
        v: 1,
        measurement: Measurement::default(),
        diagnostic: [key("first line"), key("second line")]
            .into_iter()
            .collect(),
        bytes,
        compacted: None,
    };
    let seen = |summary: &SessionSummary| {
        let mut texts = Vec::new();
        visit_diagnostic_sightings(&feed, summary, |_, seen| texts.push(seen.text)).unwrap();
        texts
    };
    let mut body: String = (0..200).map(|tick| row(tick, "first line")).collect();
    std::fs::write(&feed, &body).unwrap();
    let before = feed_rows_decoded();
    assert_eq!(seen(&summary(body.len() as u64)), ["first line"]);
    assert_eq!(feed_rows_decoded() - before, 200);
    // The game plays on: two more rows, and only they are decoded.
    body.push_str(&row(200, "second line"));
    body.push_str(&row(201, "not diagnostic"));
    std::fs::write(&feed, &body).unwrap();
    let before = feed_rows_decoded();
    let grown = seen(&summary(body.len() as u64));
    assert_eq!(feed_rows_decoded() - before, 2);
    // The same answer as a read from the start.
    FEED_READS.lock().unwrap().remove(&feed);
    assert_eq!(seen(&summary(body.len() as u64)), grown);
    assert_eq!(grown, ["first line", "second line"]);
    let _ = std::fs::remove_dir_all(&dir);
}
use std::io::Write;
use std::time::Duration;

/// The coverage `queue.json` reads without a version and at
/// version 1, and a newer version is refused and left as it is.
#[test]
fn the_coverage_queue_reads_old_and_current_files_and_refuses_newer() {
    let dir = crate::platform::tests::TestDir::new();
    let path = dir.0.join("queue.json");
    std::fs::write(&path, r#"{"pending":["a"]}"#).unwrap();
    assert_eq!(read_queue(&path).unwrap(), BTreeSet::from(["a".to_owned()]));
    update_queue(&path, |pending| {
        pending.insert("b".into());
    })
    .unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved, json!({"v": 1, "pending": ["a", "b"]}));
    let future = r#"{"v":2,"pending":["a"]}"#;
    std::fs::write(&path, future).unwrap();
    let error = read_queue(&path).unwrap_err().to_string();
    assert!(error.contains("version 2"), "{error}");
    assert!(update_queue(&path, |pending| pending.clear()).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), future);
}

#[test]
fn a_marker_fragment_does_not_consume_a_non_ascii_sighting() {
    let rows = join_fragments(vec![
        json!({"t": "⟦EN⟧ABC", "cls": "Window_Message"}),
        json!({"t": "あ", "cls": "Window_Message"}),
    ]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["t"], "あ");
}

#[test]
fn recent_sightings_are_ordered_by_latest_frame() {
    let mut ledger = Ledger::new("English", "Spanish");
    for text in ["Earlier text", "Earlier text", "Later text"] {
        ledger.note(&json!({"v": 2, "log": [text], "playtime": 1}));
    }
    assert_eq!(ledger.recent(1)[0].0, "Later text");
}

#[test]
fn the_observer_report_does_not_claim_undecided_strings_are_translated() {
    let mut ledger = Ledger::new("English", "Spanish");
    ledger.note(&json!({"v": 2, "log": ["X"]}));
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger.judged_count(), 0);
    let report = ledger.report();
    assert!(report.contains("none judged untranslated"), "{report}");
    assert!(!report.contains("Japanese"), "{report}");
}

#[test]
fn a_message_baseline_reads_as_one_line() {
    // The observer assembles a run of glyphs until one advances further
    // than its font size, which cuts a marker's wide glyphs apart: the page
    // reaches the feed as pieces of one line.
    let mut runs = DrawRuns::default();
    let mut body = json!({
        "v": 2, "scene": "Scene_Map", "mapId": 3, "rendered_windows": true,
        "windows": [{"w": "Window_Message", "open": 1, "message_state": false}],
        "visible": [
            {"t": "\u{27e6}EN", "window": "message window", "cls": "Window_Message",
             "raster": true, "route": "bitmap"},
            {"t": "\u{27e7}KCG", "window": "message window", "cls": "Window_Message",
             "raster": true, "route": "bitmap"},
        ],
        "lines": [
            {"w": "Window_Message", "bitmap": 793, "t": "\u{27e6}EN", "x": 168, "y": 0,
             "s": 23, "route": "bitmap"},
            {"w": "Window_Message", "bitmap": 793, "t": "\u{27e7}KCG", "x": 252, "y": 0,
             "s": 23, "route": "bitmap"},
            {"w": "Window_Message", "bitmap": 793, "t": "\u{27e6}EN", "x": 168, "y": 31,
             "s": 23, "route": "bitmap"},
            {"w": "Window_Message", "bitmap": 793, "t": "\u{27e7}LBCICABCG", "x": 252,
             "y": 31, "s": 23, "route": "bitmap"},
        ],
    });
    runs.normalize(&mut body);
    let lines: Vec<&str> = body["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["t"].as_str())
        .collect();
    let visible: Vec<&str> = body["visible"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["t"].as_str())
        .collect();
    println!("lines={lines:?} visible={visible:?}");
    assert_eq!(
        lines,
        ["\u{27e6}EN\u{27e7}KCG", "\u{27e6}EN\u{27e7}LBCICABCG"]
    );
    assert!(
        visible.is_empty(),
        "pieces of a line are not lines themselves"
    );
}

#[test]
fn activity_records_first_untranslated_sightings_and_disposition() {
    activity::with_test_session(|log| {
        let path =
            std::env::temp_dir().join(format!("rpgt-coverage-activity-{}", std::process::id()));
        let mut collector = Collector::with_languages(path.clone(), "Japanese", "English").unwrap();
        let game = GameRef {
            path: path.join("original"),
            title: "Synthetic game".into(),
        };
        let known = "北の塔へ行ってください。";
        let runtime_only = "足元に注意してください。";
        collector.activity = Some(CoverageActivity {
            game: game.clone(),
            active: AtomicBool::new(false),
            context: CoverageContext {
                extracted: [known.to_owned()].into(),
                pending: [known.to_owned()].into(),
                backstop_enabled: true,
                ..Default::default()
            },
        });
        collector.coverage_started();
        let snapshot = json!({"v": 2, "src": [
            {"t": known, "w": {"kind": "map_event", "map": 7, "event": 12, "page": 1, "cmd": 4}},
        ], "drawn": [
            {"t": runtime_only},
            {"t": "Please wait for the ferry."}
        ]});
        let body = serde_json::to_vec(&snapshot).unwrap();
        assert_eq!(collector.record(&body).unwrap().len(), 3);
        assert!(collector.record(&body).unwrap().is_empty());
        assert_eq!(
            collector.ledger.lock().unwrap().queued_changes(),
            [string_key(known), string_key(runtime_only)].into()
        );
        collector.coverage_stopped().unwrap();
        let rows = log.query(&crate::activity::Filter {
            game: Some(&game.path),
            ..Default::default()
        });
        assert_eq!(rows.len(), 4);
        assert!(matches!(
            rows[0].kind,
            ActivityKind::Gameplay(GameplayEvent::CoverageStarted)
        ));
        assert!(
            matches!(&rows[1].kind, ActivityKind::Gameplay(GameplayEvent::Untranslated {
            text, disposition: Disposition::NextTranslate, location
        }) if text == known && location.file == "data/Map007.json" && location.path.contains("events[12]"))
        );
        assert!(
            matches!(&rows[2].kind, ActivityKind::Gameplay(GameplayEvent::Untranslated {
            text, disposition: Disposition::NextTranslate, ..
        }) if text == runtime_only)
        );
        assert!(matches!(
            rows[3].kind,
            ActivityKind::Gameplay(GameplayEvent::CoverageStopped {
                distinct: 3,
                untranslated: 2
            })
        ));
        std::fs::remove_dir_all(path).unwrap();
    });
}

#[test]
fn observer_marks_untranslated_text_when_languages_share_a_script() {
    let mut ledger = Ledger::new("English", "Spanish");
    let sighting = "The guard is waiting behind the door.";
    let lines = ledger.note(&json!({"v": 2, "log": [sighting]}));
    assert_eq!(
        lines,
        [format!(
            "[battle_log] {sighting}  ← still source language\n    battle log"
        )]
    );
    assert_eq!(ledger.untranslated_count(), 1);
}

fn collector(tag: &str) -> Arc<Collector> {
    let dir = std::env::temp_dir().join(format!("rpgt-listener-{tag}-{}", std::process::id()));
    Arc::new(Collector::new(dir).unwrap())
}

#[test]
fn stopping_a_session_releases_its_status_port_before_relaunch() {
    let collector = collector("rebind");
    let (port, listener) = start_listener(&collector, 0).unwrap();
    let session = Session {
        stop: Arc::new(AtomicBool::new(false)),
        collector: collector.clone(),
        listener: Some(listener),
        tail: None,
    };

    drop(session);
    let (_, replacement) = start_listener(&collector, port).expect("the old status port is free");
    let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client.write_all(b"GET /status HTTP/1.1\r\n\r\n").unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    drop(replacement);
    std::fs::remove_dir_all(&collector.dir).unwrap();
}

#[test]
fn a_nonblocking_accepted_socket_waits_for_the_post_body() {
    let collector = collector("split");
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let (mut stream, _) = listener.accept().unwrap();
    stream.set_nonblocking(true).unwrap();

    let body = r#"{"v":2,"tick":1}"#;
    client
        .write_all(
            format!(
                "POST /feed HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .unwrap();

    let state = collector.clone();
    let (ready, begun) = std::sync::mpsc::channel();
    let (done, finished) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        ready.send(()).unwrap();
        serve_connection(&mut stream, &state);
        done.send(()).unwrap();
    });
    begun.recv().unwrap();
    assert_eq!(
        finished.recv_timeout(Duration::from_millis(75)),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
    );
    client.write_all(body.as_bytes()).unwrap();
    worker.join().unwrap();
    let mut response = String::new();
    client.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert_eq!(collector.events.load(Ordering::Relaxed), 1);
    std::fs::remove_dir_all(&collector.dir).unwrap();
}

fn write_test_session(dir: &Path, name: &str, lines: &[Value]) -> (PathBuf, PathBuf) {
    let jsonl = dir.join(format!("{name}.jsonl"));
    let summary = dir.join(format!("{name}.json"));
    let mut raw = String::new();
    for line in lines {
        raw.push_str(&line.to_string());
        raw.push('\n');
    }
    std::fs::write(&jsonl, &raw).unwrap();
    let sum = json!({
        "v": 1,
        "measurement": {"distinct": 0, "judged": 0, "untranslated": 0},
        "diagnostic": [],
        "bytes": raw.len() as u64,
    });
    std::fs::write(&summary, sum.to_string()).unwrap();
    (jsonl, summary)
}

fn synthetic_game(root: &Path) -> Game {
    std::fs::create_dir_all(root.join("js")).unwrap();
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::write(root.join("js/rmmz_core.js"), "// synthetic MZ core").unwrap();
    std::fs::write(root.join("data/Map001.json"), r#"{"events":[]}"#).unwrap();
    Game::detect(root.to_str().unwrap()).unwrap()
}

/// Gives each test its own game title so `feed_dir(&game)` and working
/// copies under the shared `app_dir()` never collide across parallel tests.
fn isolated_synthetic_game(home: &crate::runtime::tests::TestHome) -> Game {
    synthetic_game(&home.path().join(home.path().file_name().unwrap()))
}

#[test]
fn late_monitor_write_keeps_new_keys_without_reviving_settled_sightings() {
    use crate::autofix::{BatchResult, Item, Session};
    use std::time::Instant;

    let home = crate::runtime::tests::TestHome::new();
    let game = isolated_synthetic_game(&home);
    let (src, tgt) = ("Japanese", "English");
    let copy = crate::workdir::prepare_with_mode(
        &game,
        src,
        tgt,
        crate::workdir::CopyMode::Reuse,
        &mut |_| {},
    )
    .unwrap();
    let mut collector = Collector::with_languages(home.path().join("monitor"), src, tgt).unwrap();
    collector
        .track_activity(&game, &Settings::default(), src, tgt)
        .unwrap();
    let mut auto = Session::start(&game, &copy, (src, tgt), true, &collector, &mut |_| {}).unwrap();
    let history = collector.session.as_ref().unwrap();
    let done = "合成済みのテスト項目です。";
    let fresh = "新しいテスト項目が追加されました。";
    let ledger = Ledger::new(src, tgt);
    history
        .write(&ledger, BTreeSet::from([string_key(done)]))
        .unwrap();
    auto.queue.offer(
        Item {
            text: done.into(),
            source: None,
            runtime_only: true,
            seen: true,
            shown: None,
        },
        Instant::now(),
    );
    assert_eq!(auto.queue.take_batch().len(), 1);
    auto.finish_batch(&BatchResult {
        fixed: vec![done.into()],
        ..Default::default()
    })
    .unwrap();

    auto.game_closed(false);
    assert!(queued(&game.path, src, tgt).unwrap().is_empty());
    // The collector computed this set before Auto fix closed, then writes
    // it afterward using the same queue update as a regular snapshot.
    history
        .write(
            &ledger,
            BTreeSet::from([string_key(done), string_key(fresh)]),
        )
        .unwrap();
    assert_eq!(
        queued(&game.path, src, tgt).unwrap(),
        BTreeSet::from([string_key(fresh)])
    );
    std::fs::remove_dir_all(copy).unwrap();
}

#[test]
fn sightings_memo_incremental_matches_full_across_appends_truncation_and_replacement() {
    let home = crate::runtime::tests::TestHome::new();
    let game = isolated_synthetic_game(&home);
    let src = "Japanese";
    let tgt = "English";
    let cov_dir = coverage_dir(&game.path, src, tgt).unwrap();
    std::fs::create_dir_all(&cov_dir).unwrap();

    let snap_draw = |text: &str, bitmap: u64, x: i64, y: i64| {
        json!({
            "v": 3,
            "scene": "Scene_Map",
            "mapId": 1,
            "rendered_windows": true,
            "windows": [],
            "lines": [{"w": "Window_Base", "bitmap": bitmap, "x": x, "y": y, "t": text}],
            "drawn": [{"w": "Window_Base", "b": bitmap, "x": x, "y": y, "t": text}],
            "visible": []
        })
    };

    // Session 1 starts with a prefix ("Alpha") that will be superseded
    // after the first read; session 2 has two snapshots.
    let s1_initial = vec![snap_draw("Alpha", 1, 10, 20)];
    let s2_initial = vec![
        snap_draw("SecondOne", 2, 10, 20),
        snap_draw("SecondTwo", 2, 10, 50),
    ];
    let (s1_jsonl, s1_summary) = write_test_session(&cov_dir, "session-0001", &s1_initial);
    let (s2_jsonl, s2_summary) = write_test_session(&cov_dir, "session-0002", &s2_initial);

    // Also seed strings.jsonl with "Alpha" (should be filtered once
    // superseded across the boundary) and "LedgerOnly" (should survive).
    let feed = feed_dir(&game);
    std::fs::create_dir_all(&feed).unwrap();
    let ledger_path = crate::game_store::monitor_strings(&feed);
    let write_ledger = |entries: &[&str]| {
        let mut body = String::new();
        for text in entries {
            body.push_str(
                &json!({
                    "v": STRINGS_VERSION,
                    "text": text,
                    "kind": "drawn",
                    "where": "Window_Base",
                    "source_language": src,
                    "target_language": tgt,
                })
                .to_string(),
            );
            body.push('\n');
        }
        std::fs::write(&ledger_path, body).unwrap();
    };
    write_ledger(&["Alpha", "LedgerOnly"]);

    let mut memo = SightingsMemo::default();
    let first = memo.read(&game, src, tgt).unwrap();
    assert_eq!(first, drawn_sightings(&game, src, tgt).unwrap());
    assert!(first.contains("Alpha"));
    assert!(first.contains("LedgerOnly"));

    // Append a growing draw to session 1 whose prefix removal crosses the
    // earlier read boundary, and add a new session 3.
    let mut s1_appended = std::fs::read_to_string(&s1_jsonl).unwrap();
    s1_appended.push_str(&snap_draw("Alpha Beta", 1, 10, 20).to_string());
    s1_appended.push('\n');
    std::fs::write(&s1_jsonl, &s1_appended).unwrap();
    std::fs::write(
        &s1_summary,
        json!({
            "v": 1,
            "measurement": {"distinct": 0, "judged": 0, "untranslated": 0},
            "diagnostic": [],
            "bytes": s1_appended.len() as u64,
        })
        .to_string(),
    )
    .unwrap();
    let (s3_jsonl, s3_summary) = write_test_session(
        &cov_dir,
        "session-0003",
        &[snap_draw("ThirdSessionA", 3, 10, 20)],
    );

    let before_decoded = sighting_rows_decoded();
    let second = memo.read(&game, src, tgt).unwrap();
    let decoded_on_append = sighting_rows_decoded() - before_decoded;
    // Only the 1 appended row in session 1 and 1 new row in session 3.
    assert_eq!(decoded_on_append, 2);
    assert_eq!(second, drawn_sightings(&game, src, tgt).unwrap());
    assert!(
        !second.contains("Alpha"),
        "prefix superseded across read boundary must be removed from draws and ledger"
    );
    assert!(second.contains("Alpha Beta"));
    assert!(second.contains("ThirdSessionA"));
    assert!(second.contains("LedgerOnly"));

    // Truncate session 2 (shorter file and smaller summary.bytes).
    let truncated = format!("{}\n", snap_draw("TruncatedLine", 2, 10, 20));
    std::fs::write(&s2_jsonl, &truncated).unwrap();
    std::fs::write(
        &s2_summary,
        json!({
            "v": 1,
            "measurement": {"distinct": 0, "judged": 0, "untranslated": 0},
            "diagnostic": [],
            "bytes": truncated.len() as u64,
        })
        .to_string(),
    )
    .unwrap();
    let after_truncate = memo.read(&game, src, tgt).unwrap();
    assert_eq!(after_truncate, drawn_sightings(&game, src, tgt).unwrap());
    assert!(after_truncate.contains("TruncatedLine"));
    assert!(!after_truncate.contains("SecondOne"));

    // Replace session 3 with different content of the exact same byte
    // length and summary.bytes (anchor check must trigger a full re-read).
    let replaced = format!("{}\n", snap_draw("ThirdSessionB", 3, 10, 20));
    assert_eq!(
        replaced.len(),
        std::fs::metadata(&s3_jsonl).unwrap().len() as usize
    );
    std::fs::write(&s3_jsonl, &replaced).unwrap();
    std::fs::write(
        &s3_summary,
        json!({
            "v": 1,
            "measurement": {"distinct": 0, "judged": 0, "untranslated": 0},
            "diagnostic": [],
            "bytes": replaced.len() as u64,
        })
        .to_string(),
    )
    .unwrap();
    let after_replace = memo.read(&game, src, tgt).unwrap();
    assert_eq!(after_replace, drawn_sightings(&game, src, tgt).unwrap());
    assert!(after_replace.contains("ThirdSessionB"));
    assert!(!after_replace.contains("ThirdSessionA"));

    // Rewrite strings.jsonl with a different entry and size.
    write_ledger(&["LedgerRewrittenEntry"]);
    let after_ledger = memo.read(&game, src, tgt).unwrap();
    assert_eq!(after_ledger, drawn_sightings(&game, src, tgt).unwrap());
    assert!(after_ledger.contains("LedgerRewrittenEntry"));
    assert!(!after_ledger.contains("LedgerOnly"));
}

#[test]
fn sightings_memo_second_read_without_new_data_decodes_zero_snapshots() {
    let home = crate::runtime::tests::TestHome::new();
    let game = isolated_synthetic_game(&home);
    let src = "Japanese";
    let tgt = "English";
    let cov_dir = coverage_dir(&game.path, src, tgt).unwrap();
    std::fs::create_dir_all(&cov_dir).unwrap();

    let row = json!({
        "v": 3,
        "scene": "Scene_Map",
        "mapId": 1,
        "rendered_windows": true,
        "windows": [],
        "lines": [{"w": "Window_Base", "bitmap": 1, "x": 10, "y": 20, "t": "StableText"}],
        "drawn": [{"w": "Window_Base", "b": 1, "x": 10, "y": 20, "t": "StableText"}],
        "visible": []
    });
    write_test_session(&cov_dir, "session-0001", &[row.clone(), row]);

    let mut memo = SightingsMemo::default();
    let before1 = sighting_rows_decoded();
    let first = memo.read(&game, src, tgt).unwrap();
    let decoded1 = sighting_rows_decoded() - before1;
    assert_eq!(decoded1, 2);

    let before2 = sighting_rows_decoded();
    let second = memo.read(&game, src, tgt).unwrap();
    let decoded2 = sighting_rows_decoded() - before2;
    assert_eq!(
        decoded2, 0,
        "second read with no new data must decode 0 snapshots"
    );
    assert_eq!(first, second);
}

#[test]
fn collector_deduplicates_240_identical_snapshots_and_skips_latest_rewrite() {
    let home = crate::runtime::tests::TestHome::new();
    let game = synthetic_game(&home.path().join("w299-240-identical"));
    let src = "Japanese";
    let tgt = "English";
    let dir = home.path().join("observe-dir");
    let mut collector = Collector::with_languages(dir.clone(), src, tgt).unwrap();
    let cfg = Settings::default();
    collector.track_activity(&game, &cfg, src, tgt).unwrap();

    let make_snap = |tick: u64, with_drawn: bool| -> Vec<u8> {
        let drawn = if with_drawn {
            json!([{"b": 0, "bitmap": 1, "w": "Window_Base", "t": "勇者の剣", "x": 10, "y": 20, "s": 24, "route": "bitmap"}])
        } else {
            json!([])
        };
        let lines = if with_drawn {
            json!([{"bitmap": 1, "w": "Window_Base", "t": "勇者の剣", "x": 10, "y": 20, "s": 24, "route": "bitmap"}])
        } else {
            json!([])
        };
        json!({
                "v": 3,
                "tick": tick,
                "ts": 1_700_000_000_000u64 + tick * 250,
                "playtime": tick / 4,
                "engine": "MZ",
                "rendered_windows": true,
                "scene": "Scene_Map",
                "mapId": 1,
                "window_title": {"t": "テストゲーム", "route": "window-title"},
                "windows": [{"w": "Window_Base", "r": [0, 0, 400, 100], "text": "勇者の剣", "items": [], "index": -1, "open": true, "message_state": false}],
                "visible": [{"t": "勇者の剣", "window": "menu", "cls": "Window_Base", "raster": true, "route": "bitmap"}],
                "drawn": drawn,
                "lines": lines,
                "src": [],
                "scripts": [],
                "log": [],
            })
            .to_string()
            .into_bytes()
    };

    // 240 snapshots of an unchanged screen: first carries the initial draw,
    // subsequent 239 carry either identical draws or empty draws (liveness beats).
    for tick in 1..=120 {
        collector.record(&make_snap(tick, true)).unwrap();
    }
    for tick in 121..=240 {
        collector.record(&make_snap(tick, false)).unwrap();
    }

    assert_eq!(collector.events.load(Ordering::Relaxed), 240);
    assert!(collector.last_seen_ms.load(Ordering::Relaxed) > 0);
    let feed_path = collector.session.as_ref().unwrap().feed.clone();
    let feed_lines: Vec<String> = std::fs::read_to_string(&feed_path)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        feed_lines.len(),
        1,
        "240 identical snapshots must produce 1 history line, got {}",
        feed_lines.len()
    );
    // latest.json was written once (tick 1) and not rewritten on pure beats.
    let latest: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("latest.json")).unwrap()).unwrap();
    assert_eq!(latest["tick"], 1);
}

#[test]
fn deduplicated_collector_matches_unfiltered_drawn_sightings_and_coverage_report() {
    // Build a synthetic recorded stream exercising DrawRuns prefix
    // superseding, transitory single-frame draws, src provenance, window
    // title, scene changes, and repeated static frames.
    let mut stream: Vec<Value> = Vec::new();
    let mut tick = 0u64;
    let mut push = |mut snap: Value| {
        tick += 1;
        snap["v"] = json!(3);
        snap["tick"] = json!(tick);
        snap["ts"] = json!(1_700_000_000_000u64 + tick * 250);
        snap["playtime"] = json!(tick / 4);
        snap["engine"] = json!("MZ");
        snap["rendered_windows"] = json!(true);
        stream.push(snap);
    };

    // 1. Typewriter growing prefix draw on Scene_Map map 1, followed by 10 unchanged frames.
    for partial in ["勇", "勇者", "勇者の冒険"] {
        push(json!({
            "scene": "Scene_Map", "mapId": 1,
            "window_title": {"t": "物語の始まり", "route": "window-title"},
            "windows": [{"w": "Window_Custom", "r": [0, 0, 400, 120], "text": partial, "items": [], "index": -1, "open": true, "message_state": false}],
            "visible": [{"t": partial, "window": "menu", "cls": "Window_Custom", "raster": true, "route": "bitmap"}],
            "drawn": [{"b": 0, "bitmap": 1, "w": "Window_Custom", "t": partial, "x": 12, "y": 16, "s": 24, "route": "bitmap"}],
            "lines": [{"bitmap": 1, "w": "Window_Custom", "t": partial, "x": 12, "y": 16, "s": 24, "route": "bitmap"}],
            "src": [], "scripts": [], "log": [],
        }));
    }
    for _ in 0..10 {
        push(json!({
            "scene": "Scene_Map", "mapId": 1,
            "window_title": {"t": "物語の始まり", "route": "window-title"},
            "windows": [{"w": "Window_Custom", "r": [0, 0, 400, 120], "text": "勇者の冒険", "items": [], "index": -1, "open": true, "message_state": false}],
            "visible": [{"t": "勇者の冒険", "window": "menu", "cls": "Window_Custom", "raster": true, "route": "bitmap"}],
            "drawn": [], "lines": [],
            "src": [], "scripts": [], "log": [],
        }));
    }

    // 2. Transitory single-frame draw on same screen (drawn non-empty, visible unchanged), then 5 unchanged frames.
    push(json!({
        "scene": "Scene_Map", "mapId": 1,
        "window_title": {"t": "物語の始まり", "route": "window-title"},
        "windows": [{"w": "Window_Custom", "r": [0, 0, 400, 120], "text": "勇者の冒険", "items": [], "index": -1, "open": true, "message_state": false}],
        "visible": [{"t": "勇者の冒険", "window": "menu", "cls": "Window_Custom", "raster": true, "route": "bitmap"}],
        "drawn": [{"b": 1, "bitmap": 2, "w": "Sprite_Popup", "t": "一瞬の警告メッセージ", "x": 40, "y": 80, "s": 20, "route": "bitmap"}],
        "lines": [{"bitmap": 2, "w": "Sprite_Popup", "t": "一瞬の警告メッセージ", "x": 40, "y": 80, "s": 20, "route": "bitmap"}],
        "src": [], "scripts": [], "log": [],
    }));
    for _ in 0..5 {
        push(json!({
            "scene": "Scene_Map", "mapId": 1,
            "window_title": {"t": "物語の始まり", "route": "window-title"},
            "windows": [{"w": "Window_Custom", "r": [0, 0, 400, 120], "text": "勇者の冒険", "items": [], "index": -1, "open": true, "message_state": false}],
            "visible": [{"t": "勇者の冒険", "window": "menu", "cls": "Window_Custom", "raster": true, "route": "bitmap"}],
            "drawn": [], "lines": [],
            "src": [], "scripts": [], "log": [],
        }));
    }

    // 3. Scene change with src provenance + battle log + plugin attribution, then 10 unchanged frames.
    push(json!({
        "scene": "Scene_Battle", "mapId": 2,
        "window_title": {"t": "物語の始まり", "route": "window-title"},
        "windows": [{"w": "Window_BattleLog", "r": [0, 0, 600, 80], "text": "スライムが現れた", "items": [], "index": -1, "open": true, "message_state": false}],
        "visible": [{"t": "スライムが現れた", "window": "battle log", "cls": "Window_BattleLog", "plugin": "CustomHud.js", "raster": true, "route": "bitmap"}],
        "drawn": [{"b": 0, "bitmap": 3, "w": "Window_BattleLog", "t": "スライムが現れた", "x": 8, "y": 8, "s": 24, "route": "bitmap"}],
        "lines": [{"bitmap": 3, "w": "Window_BattleLog", "t": "スライムが現れた", "x": 8, "y": 8, "s": 24, "route": "bitmap"}],
        "src": [{"t": "スライムが現れた", "w": "map 2, event 3, command 401"}],
        "scripts": [],
        "log": ["スライムが現れた"],
    }));
    for _ in 0..10 {
        push(json!({
            "scene": "Scene_Battle", "mapId": 2,
            "window_title": {"t": "物語の始まり", "route": "window-title"},
            "windows": [{"w": "Window_BattleLog", "r": [0, 0, 600, 80], "text": "スライムが現れた", "items": [], "index": -1, "open": true, "message_state": false}],
            "visible": [{"t": "スライムが現れた", "window": "battle log", "cls": "Window_BattleLog", "plugin": "CustomHud.js", "raster": true, "route": "bitmap"}],
            "drawn": [], "lines": [],
            "src": [], "scripts": [], "log": [],
        }));
    }

    let src = "Japanese";
    let tgt = "English";
    let cfg = Settings::default();

    // Run through OLD (unfiltered) path in home_old.
    let (old_sightings, old_report, old_lines) = {
        let home_old = crate::runtime::tests::TestHome::new();
        let game = synthetic_game(&home_old.path().join("w299-dedup-old"));
        let cov = CoverageActivity {
            game: GameRef::from(&game),
            active: AtomicBool::new(false),
            context: CoverageContext::new(&game, &cfg, src, tgt).unwrap(),
        };
        let session = CoverageSession::new(&game.path, src, tgt).unwrap();
        let mut ledger = Ledger::new(src, tgt);
        for snap in &stream {
            let mut line = serde_json::to_string(snap).unwrap();
            line.push('\n');
            crate::game_store::append_jsonl(&session.feed, line.as_bytes()).unwrap();
            ledger.note_with_activity(snap, Some(&cov));
        }
        session.write(&ledger, ledger.queued_changes()).unwrap();
        let lines = std::fs::read_to_string(&session.feed)
            .unwrap()
            .lines()
            .count();
        let sightings = drawn_sightings(&game, src, tgt).unwrap();
        let report = coverage_report(&game.path, src, tgt).unwrap().unwrap();
        (sightings, report, lines)
    };

    // Run through NEW (deduplicated) Collector::record path in home_new.
    let (new_sightings, new_report, new_lines) = {
        let home_new = crate::runtime::tests::TestHome::new();
        let game = synthetic_game(&home_new.path().join("w299-dedup-new"));
        let mut collector =
            Collector::with_languages(home_new.path().join("observe"), src, tgt).unwrap();
        collector.track_activity(&game, &cfg, src, tgt).unwrap();
        for snap in &stream {
            let bytes = serde_json::to_vec(snap).unwrap();
            collector.record(&bytes).unwrap();
        }
        collector.coverage_stopped().unwrap();
        let feed_path = collector.session.as_ref().unwrap().feed.clone();
        let lines = std::fs::read_to_string(&feed_path).unwrap().lines().count();
        let sightings = drawn_sightings(&game, src, tgt).unwrap();
        let report = coverage_report(&game.path, src, tgt).unwrap().unwrap();
        (sightings, report, lines)
    };

    assert_eq!(old_lines, stream.len());
    assert!(
        new_lines < old_lines / 2,
        "new path should drop pure beats: old={old_lines}, new={new_lines}"
    );
    assert_eq!(
        old_sightings, new_sightings,
        "drawn_sightings must be identical between old and new paths"
    );
    assert_eq!(
        old_report, new_report,
        "coverage_report must be identical between old and new paths"
    );
    // Verify prefix superseding worked and transitory draw was kept.
    assert!(!new_sightings.contains("勇"));
    assert!(!new_sightings.contains("勇者"));
    assert!(new_sightings.contains("勇者の冒険"));
    assert!(new_sightings.contains("一瞬の警告メッセージ"));
    assert!(new_sightings.contains("スライムが現れた"));
}

#[test]
fn draw_runs_ages_slots_by_tick_across_skipped_flushes() {
    // "AB" drawn in a slot at tick 1, 12 quiet flushes (ticks 2..=13),
    // then "ABCD" drawn in the same slot at tick 14. Both the old path
    // (with all 12 quiet snapshots present) and the new path (with quiet
    // flushes skipped by the plugin or dropped as pure beats by Collector)
    // must age the slot past 8 flushes and keep both "AB" and "ABCD".
    let snap = |tick: u64, text: &str, with_draw: bool| -> Value {
        let drawn = if with_draw {
            json!([{"b": 0, "bitmap": 1, "w": "Window_Custom", "t": text, "x": 12, "y": 16, "s": 24, "route": "bitmap"}])
        } else {
            json!([])
        };
        let lines = if with_draw {
            json!([{"bitmap": 1, "w": "Window_Custom", "t": text, "x": 12, "y": 16, "s": 24, "route": "bitmap"}])
        } else {
            json!([])
        };
        json!({
            "v": 3,
            "tick": tick,
            "ts": 1_700_000_000_000u64 + tick * 250,
            "playtime": tick / 4,
            "engine": "MZ",
            "rendered_windows": true,
            "scene": "Scene_Map",
            "mapId": 1,
            "windows": [{"w": "Window_Custom", "r": [0, 0, 400, 100], "text": text, "items": [], "index": -1, "open": true, "message_state": false}],
            "visible": [{"t": text, "window": "menu", "cls": "Window_Custom", "raster": true, "route": "bitmap"}],
            "drawn": drawn,
            "lines": lines,
            "src": [], "scripts": [], "log": [],
        })
    };

    let mut full_stream = vec![snap(1, "AB", true)];
    for tick in 2..=13 {
        full_stream.push(snap(tick, "AB", false));
    }
    full_stream.push(snap(14, "ABCD", true));
    let skipped_stream = vec![snap(1, "AB", true), snap(14, "ABCD", true)];

    let src = "English";
    let tgt = "Japanese";
    let cfg = Settings::default();

    // Old path: all 14 snapshots recorded unfiltered.
    let (old_sightings, old_report) = {
        let home = crate::runtime::tests::TestHome::new();
        let game = synthetic_game(&home.path().join("w299-tick-old"));
        let cov = CoverageActivity {
            game: GameRef::from(&game),
            active: AtomicBool::new(false),
            context: CoverageContext::new(&game, &cfg, src, tgt).unwrap(),
        };
        let session = CoverageSession::new(&game.path, src, tgt).unwrap();
        let mut ledger = Ledger::new(src, tgt);
        for s in &full_stream {
            let mut line = serde_json::to_string(s).unwrap();
            line.push('\n');
            crate::game_store::append_jsonl(&session.feed, line.as_bytes()).unwrap();
            ledger.note_with_activity(s, Some(&cov));
        }
        session.write(&ledger, ledger.queued_changes()).unwrap();
        (
            drawn_sightings(&game, src, tgt).unwrap(),
            coverage_report(&game.path, src, tgt).unwrap().unwrap(),
        )
    };

    // New path A: Collector receives the full stream and drops the 12 pure beats.
    let (dedup_sightings, dedup_report) = {
        let home = crate::runtime::tests::TestHome::new();
        let game = synthetic_game(&home.path().join("w299-tick-dedup"));
        let mut collector =
            Collector::with_languages(home.path().join("observe"), src, tgt).unwrap();
        collector.track_activity(&game, &cfg, src, tgt).unwrap();
        for s in &full_stream {
            collector.record(&serde_json::to_vec(s).unwrap()).unwrap();
        }
        collector.coverage_stopped().unwrap();
        (
            drawn_sightings(&game, src, tgt).unwrap(),
            coverage_report(&game.path, src, tgt).unwrap().unwrap(),
        )
    };

    // New path B: plugin skipped the 12 quiet flushes; Collector sees only tick 1 and tick 14.
    let (skipped_sightings, skipped_report) = {
        let home = crate::runtime::tests::TestHome::new();
        let game = synthetic_game(&home.path().join("w299-tick-skipped"));
        let mut collector =
            Collector::with_languages(home.path().join("observe"), src, tgt).unwrap();
        collector.track_activity(&game, &cfg, src, tgt).unwrap();
        for s in &skipped_stream {
            collector.record(&serde_json::to_vec(s).unwrap()).unwrap();
        }
        collector.coverage_stopped().unwrap();
        (
            drawn_sightings(&game, src, tgt).unwrap(),
            coverage_report(&game.path, src, tgt).unwrap().unwrap(),
        )
    };

    assert!(old_sightings.contains("AB") && old_sightings.contains("ABCD"));
    assert_eq!(dedup_sightings, old_sightings);
    assert_eq!(skipped_sightings, old_sightings);
    assert_eq!(dedup_report, old_report);
    assert_eq!(skipped_report, old_report);

    // Fallback: missing or backwards tick falls back to counting snapshots.
    let mut runs = DrawRuns::default();
    let mut first = snap(50, "AB", true);
    assert!(runs.normalize(&mut first).is_empty());
    let mut restart = snap(1, "ABCD", true);
    let superseded = runs.normalize(&mut restart);
    assert!(
        superseded.contains("AB"),
        "backwards tick must fall back to +1 frame and supersede prefix"
    );

    let mut no_tick_runs = DrawRuns::default();
    let mut a = snap(1, "AB", true);
    a.as_object_mut().unwrap().remove("tick");
    let mut b = snap(2, "ABCD", true);
    b.as_object_mut().unwrap().remove("tick");
    assert!(no_tick_runs.normalize(&mut a).is_empty());
    assert!(no_tick_runs.normalize(&mut b).contains("AB"));
}

#[test]
fn session_lookahead_does_not_recompute_after_session_scan_seeded_it() {
    let home = crate::runtime::tests::TestHome::new();
    let game = isolated_synthetic_game(&home);
    std::fs::create_dir_all(game.path.join("js/plugins")).unwrap();
    std::fs::write(
            game.path.join("js/plugins.js"),
            r#"var $plugins = [{"name":"LookaheadPlugin","status":true,"parameters":{"label":"探索開始"}}];"#,
        )
        .unwrap();
    std::fs::write(
        game.path.join("js/plugins/LookaheadPlugin.js"),
        "Window_Base.prototype.testLabel = function() { this.drawText('プラグイン表示', 0, 0); };",
    )
    .unwrap();
    let copy = crate::workdir::prepare_with_mode(
        &game,
        "Japanese",
        "English",
        crate::workdir::CopyMode::Reuse,
        &mut |_| {},
    )
    .unwrap();
    let cfg = Settings::default();
    let feed = crate::game_store::copy_path(copy.as_ref(), FEED_FILE);
    let dir = feed_dir(&game);
    let mut session = start_session(&feed, &dir, &cfg, "Japanese", "English", 0, |_| {}).unwrap();
    let memo = crate::pipeline::scan_memo::ScanMemo::default();
    session.collector.seed_scan(&memo);
    let scan = memo.current().expect("session scan must be seeded");
    let found = crate::pipeline::session_lookahead(&game, &cfg, &scan, ("Japanese", "English"));
    assert!(
        !found.is_empty(),
        "fixture plugin must produce lookahead candidates"
    );
    assert_eq!(
        scan.lookahead_runs(),
        0,
        "session_lookahead must reuse the candidates seeded by CoverageContext::new"
    );
    let _ = session.finish();
    let _ = std::fs::remove_dir_all(&copy);
}

#[test]
fn first_autofix_round_reuses_session_scan_with_same_settings() {
    let home = crate::runtime::tests::TestHome::new();
    let game = isolated_synthetic_game(&home);
    let copy = crate::workdir::prepare_with_mode(
        &game,
        "Japanese",
        "English",
        crate::workdir::CopyMode::Reuse,
        &mut |_| {},
    )
    .unwrap();
    // Use non-default scan settings that are NOT on disk (try_load_config
    // would disagree) and a per-game pinned source.
    let mut cfg = Settings::from_iter([
        ("translate_plugin_sources".into(), json!(false)),
        ("translate_script_literals".into(), json!(false)),
        ("source_language".into(), json!("Japanese")),
        ("target_language".into(), json!("English")),
    ]);
    crate::lang::selection::pin_game_source(&mut cfg, &game.path, "Japanese");
    let feed = crate::game_store::copy_path(copy.as_ref(), FEED_FILE);
    let dir = feed_dir(&game);
    let mut session = start_session(&feed, &dir, &cfg, "Japanese", "English", 0, |_| {}).unwrap();
    let memo = crate::pipeline::scan_memo::ScanMemo::default();
    session.collector.seed_scan(&memo);

    // Simulate Round 1 of autofix::run_batch with the same per-game config.
    let chosen =
        crate::pipeline::scan_memo::paired_settings(&cfg, &game.path, "Japanese", "English");
    let ctl = crate::pipeline::Ctl::default();
    let (_, reused) = crate::pipeline::session_scan(&game, &chosen, &ctl, &memo).unwrap();
    assert!(
        reused,
        "first Auto fix round must reuse the session scan seeded by start_session"
    );
    assert_eq!(
        memo.extractions(),
        0,
        "no second extraction may run when settings match"
    );
    let _ = session.finish();
    let _ = std::fs::remove_dir_all(&copy);
}

#[test]
fn start_session_leaves_saved_sightings_for_an_explicit_read() {
    let home = crate::runtime::tests::TestHome::new();
    let game = isolated_synthetic_game(&home);
    let copy = crate::workdir::prepare_with_mode(
        &game,
        "Japanese",
        "English",
        crate::workdir::CopyMode::Reuse,
        &mut |_| {},
    )
    .unwrap();
    let src = "Japanese";
    let tgt = "English";
    let cov_dir = coverage_dir(&game.path, src, tgt).unwrap();
    std::fs::create_dir_all(&cov_dir).unwrap();
    let row = json!({
        "v": 3,
        "scene": "Scene_Map",
        "mapId": 1,
        "rendered_windows": true,
        "windows": [],
        "lines": [{"w": "Window_Base", "bitmap": 1, "x": 10, "y": 20, "t": "WarmHistoryLine"}],
        "drawn": [{"w": "Window_Base", "b": 1, "x": 10, "y": 20, "t": "WarmHistoryLine"}],
        "visible": []
    });
    write_test_session(&cov_dir, "session-0001", &[row]);

    let expected = drawn_sightings(&game, src, tgt).unwrap();
    assert!(expected.contains("WarmHistoryLine"));

    let cfg = Settings::default();
    let feed = crate::game_store::copy_path(copy.as_ref(), FEED_FILE);
    let dir = feed_dir(&game);
    let mut session = start_session(&feed, &dir, &cfg, src, tgt, 0, |_| {}).unwrap();
    // The one saved snapshot must still need decoding on first access.
    let scan = session.collector.scan().expect("session scan");
    let before = sighting_rows_decoded();
    let actual = scan.drawn_sightings(&game, src, tgt).unwrap();
    assert_eq!(
        sighting_rows_decoded() - before,
        1,
        "the first explicit read must decode the saved snapshot"
    );
    assert_eq!(actual, expected);
    let _ = session.finish();
    let _ = std::fs::remove_dir_all(&copy);
}
