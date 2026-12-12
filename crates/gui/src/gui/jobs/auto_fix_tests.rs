use super::*;
use crate::detect::Game;
use std::time::{Duration, Instant};

struct Fixture {
    _home: crate::test_home::TestHome,
    game: Game,
    copy: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        Self::with_extracted_lines(0)
    }

    fn with_extracted_lines(count: usize) -> Self {
        let home = crate::test_home::TestHome::new();
        let path = home.path();
        std::fs::create_dir(path.join("js")).unwrap();
        std::fs::create_dir(path.join("data")).unwrap();
        std::fs::write(path.join("js/rmmz_core.js"), "// synthetic MZ").unwrap();
        std::fs::write(path.join("data/System.json"), "{}").unwrap();
        if count > 0 {
            use serde_json::json;
            let events: Vec<_> = (0..count)
                .map(|n| {
                    json!({"pages": [{"list": [
                        {"code": 401, "parameters": [fixture_line(n)]}
                    ]}]})
                })
                .collect();
            std::fs::write(
                path.join("data/Map001.json"),
                json!({"events": events}).to_string(),
            )
            .unwrap();
        }
        let game = Game::detect(&path.to_string_lossy()).unwrap();
        let copy = workdir::prepare_with_mode(
            &game,
            "English",
            "English",
            workdir::CopyMode::Reuse,
            &mut |_| {},
        )
        .unwrap();
        Self {
            _home: home,
            game,
            copy,
        }
    }

    fn launch(&self, app: &mut App) {
        let path = self.game.path.clone();
        let feed = self.copy.join(observe::FEED_FILE);
        let capture = observe::Capture::start(&self.game, &self.copy).unwrap();
        let session = observe::start_session(
            &feed,
            &self.copy.join("test-coverage"),
            &Settings::default(),
            "Japanese",
            "English",
            0,
            |_| {},
        )
        .unwrap();
        app.running.push(Running {
            game: "Synthetic".into(),
            path: path.clone(),
            process: FollowedGame {
                copy: self.copy.clone(),
                pid: 0,
                live: None,
                stop: Default::default(),
                thread: std::thread::current(),
            },
        });
        app.start_watch(
            path,
            WatchLaunch {
                auto_fix: true,
                game_key: cache::game_key(&self.game.path).ok(),
                capture,
                session: Ok(session),
                src: "Japanese".into(),
                tgt: "English".into(),
            },
        );
    }

    fn playing(&self, app: &App) -> bool {
        app.auto_fix_for(&self.game.path)
            .is_some_and(|session| session.playing)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.copy).unwrap();
    }
}

fn simulate_batch(app: &mut App, running: bool) {
    app.auto_fix
        .as_ref()
        .unwrap()
        .signal
        .send(super::auto_fix::AutoFixCommand::SimulateBatch(running));
}

fn settle(app: &mut App) {
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.pump(&ctx);
        if !app.auto_fix_pending() && app.copy_work.is_empty() && app.auto_fix_restart.is_none() {
            return;
        }
        assert!(Instant::now() < deadline, "Auto fix work did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_start_during_a_batch_waits_for_pending_close_or_end() {
    let game = Fixture::new();
    for end in [false, true] {
        let mut app = App::default();
        game.launch(&mut app);
        settle(&mut app);
        assert!(game.playing(&app));
        simulate_batch(&mut app, true);

        if end {
            app.end_auto_fix();
            app.start_auto_fix();
        } else {
            app.stop_watch();
            app.running.clear();
            game.launch(&mut app);
        }
        assert!(
            app.auto_fix_io.is_none(),
            "the old batch still owns its session"
        );

        simulate_batch(&mut app, false);
        settle(&mut app);
        assert!(
            game.playing(&app),
            "the relaunched game must have Auto fix after pending close or end"
        );
        app.stop_watch();
        settle(&mut app);
    }
}

#[test]
fn turning_auto_fix_off_cancels_a_restart_queued_behind_a_batch() {
    let game = Fixture::new();
    let mut app = App::default();
    let mut session = Session::resume(
        &game.game,
        &game.copy,
        ("Japanese", "English"),
        false,
        &mut |_| {},
    );
    session.running = true;
    app.start_test_auto_fix(session);
    settle(&mut app);
    game.launch(&mut app);
    assert!(
        app.auto_fix_io.is_none(),
        "attaching must wait for the batch"
    );

    let key = cache::game_key(&game.game.path).unwrap();
    app.cfg
        .playing
        .games
        .get_or_insert_default()
        .entry(key)
        .or_default()
        .auto_fix = Some(false);
    app.auto_fix_changed(&game.game.path, false);
    simulate_batch(&mut app, false);
    settle(&mut app);
    assert!(app.watch.is_some());
    assert!(
        app.auto_fix.is_none(),
        "turning Auto fix off must leave the monitor running without Auto fix"
    );
    app.stop_watch();
    settle(&mut app);
}

#[test]
fn a_replacement_watch_can_close_without_losing_the_old_sessions_close() {
    let first = Fixture::new();
    let second = Fixture::new();
    let mut app = App::default();
    first.launch(&mut app);
    settle(&mut app);
    assert!(first.playing(&app));
    simulate_batch(&mut app, true);

    app.stop_watch();
    second.launch(&mut app);
    app.stop_watch();
    app.running.clear();
    simulate_batch(&mut app, false);
    settle(&mut app);

    assert!(app.auto_fix.is_none());
    assert!(!first.copy.join(crate::game_store::EVENTS_FILE).exists());
}

#[test]
fn disabling_the_old_game_leaves_the_replacement_watchs_restart_queued() {
    let first = Fixture::new();
    let second = Fixture::new();
    let mut app = App::default();
    first.launch(&mut app);
    settle(&mut app);
    assert!(first.playing(&app));
    simulate_batch(&mut app, true);

    app.stop_watch();
    second.launch(&mut app);
    app.auto_fix_changed(&first.game.path, false);
    simulate_batch(&mut app, false);
    settle(&mut app);

    assert!(second.playing(&app));
    assert!(!first.copy.join(crate::game_store::EVENTS_FILE).exists());
    app.stop_watch();
    settle(&mut app);
}

#[test]
fn closing_the_game_still_ends_watching() {
    let fixture = Fixture::new();
    let mut app = App::default();
    fixture.launch(&mut app);
    settle(&mut app);
    assert!(app.watch.is_some());
    assert_eq!(app.running.len(), 1);
    app.boot_report(
        &fixture.game.path,
        crate::runner::BootReport::default(),
        true,
    );
    assert!(app.watch.is_none());
    assert!(app.running.is_empty());
    settle(&mut app);
}

#[cfg(target_os = "linux")]
#[test]
fn closing_the_game_keeps_copy_work_until_its_reader_exits() {
    use std::os::unix::ffi::OsStrExt;
    use std::sync::mpsc::RecvTimeoutError;

    let fixture = Fixture::new();
    std::fs::write(fixture.copy.join("rpgmrt-loadtime.jsonl"), b"").unwrap();
    let marker = fixture.copy.join("rpgmrt-loadtime.reported");
    let name = std::ffi::CString::new(marker.as_os_str().as_bytes()).unwrap();
    // SAFETY: name is a NUL-terminated path to a new file in the test copy.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);

    let mut app = App::default();
    fixture.launch(&mut app);
    // Opening the FIFO for writing succeeds only once the mismatch worker
    // reaches it. That worker already owns an open handle to the log.
    let (opened, ready) = channel();
    std::thread::spawn(move || {
        let writer = std::fs::OpenOptions::new()
            .write(true)
            .open(marker)
            .unwrap();
        opened.send(writer).unwrap();
    });
    let writer = ready.recv_timeout(HEADLESS_DEADLINE).unwrap();
    app.stop_watch();
    let work = app.copy_work.remove(&fixture.game.path).unwrap();
    let (finished, done) = channel();
    let monitor = std::thread::spawn(move || {
        work.join().unwrap();
        finished.send(()).unwrap();
    });
    let while_open = done.recv_timeout(Duration::from_secs(3));
    drop(writer);
    assert_eq!(while_open, Err(RecvTimeoutError::Timeout));
    done.recv_timeout(HEADLESS_DEADLINE).unwrap();
    monitor.join().unwrap();
    app.drain_auto_fix_on_exit();
    assert!(!fixture.copy.join(crate::game_store::EVENTS_FILE).exists());
}

#[test]
fn prewarm_starts_when_play_is_pressed_and_respects_translate_turn() {
    let home = crate::test_home::TestHome::new();
    let library = home.path().join("library");
    let game = library.join("PrewarmTurnFixture");
    std::fs::create_dir_all(game.join("data")).unwrap();
    std::fs::create_dir_all(game.join("js")).unwrap();
    std::fs::write(game.join("js/rmmz_core.js"), "// synthetic MZ").unwrap();
    std::fs::write(game.join("data/System.json"), "{}").unwrap();
    let mut entries = crate::library::list_dir(&library);
    entries[0].source = Some("Japanese".into());
    entries[0].progress = Some(crate::library::Progress {
        total: 1,
        translated: 1,
        ..Default::default()
    });
    let mut app = App {
        cfg: Settings::from_iter([(
            "translator".into(),
            config::Translator::Managed("index-translate-2b").setting(),
        )]),
        entries,
        selected: Some(0),
        source: "Japanese".into(),
        target: "English".into(),
        ..App::default()
    };

    let (started_tx, started_rx) = std::sync::mpsc::channel();
    app.prewarm_hook = Some(std::sync::Arc::new(move || {
        let _ = started_tx.send(());
    }));

    // Hold the translator turn to prove prewarm waits for Translate (never two servers).
    let held = app.translate_guests.clone();
    let guard = held.lock_turn();
    app.play_selected();
    assert!(
        started_rx.recv_timeout(Duration::from_millis(80)).is_err(),
        "prewarm must wait while translate_turn is held"
    );
    drop(guard);
    assert!(
        started_rx.recv_timeout(Duration::from_secs(5)).is_ok(),
        "prewarm must start as soon as translate_turn is released"
    );
}

#[cfg(unix)]
#[test]
fn prewarm_starts_before_observe_start_session_returns() {
    use std::os::unix::fs::PermissionsExt;

    let home = crate::test_home::TestHome::new();
    let root = home.path();
    let library = root.join("library");
    let game = library.join("PrewarmFixture");
    std::fs::create_dir_all(game.join("data")).unwrap();
    std::fs::create_dir_all(game.join("js")).unwrap();
    std::fs::write(game.join("js/rmmz_core.js"), "// MZ").unwrap();
    std::fs::write(game.join("js/plugins.js"), "var $plugins = [];").unwrap();
    std::fs::write(
        game.join("Game.exe"),
        include_bytes!("../../../../../tests/fixtures/windows_program.bin"),
    )
    .unwrap();
    std::fs::write(game.join("data/System.json"), r#"{"gameTitle":"テスト"}"#).unwrap();
    let proton = root.join("Proton-Harness");
    std::fs::create_dir_all(&proton).unwrap();
    let launcher = proton.join("proton");
    std::fs::write(&launcher, "#!/bin/sh\nsleep 5\n").unwrap();
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (prewarm_tx, prewarm_rx) = std::sync::mpsc::channel();
    let prewarm_rx = std::sync::Arc::new(std::sync::Mutex::new(prewarm_rx));
    let scan_saw_prewarm = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let scan_saw_flag = scan_saw_prewarm.clone();

    let mut entries = crate::library::list_dir(&library);
    entries[0].source = Some("Japanese".into());
    entries[0].progress = Some(crate::library::Progress {
        total: 1,
        translated: 1,
        ..Default::default()
    });

    let mut app = App {
        cfg: Settings::from_iter([
            ("library_paths".into(), serde_json::json!([library])),
            (
                "translator".into(),
                config::Translator::Managed("index-translate-2b").setting(),
            ),
        ]),
        entries,
        selected: Some(0),
        source: "Japanese".into(),
        target: "English".into(),
        proton: proton.display().to_string(),
        monitor: true,
        prewarm_hook: Some(std::sync::Arc::new(move || {
            let _ = prewarm_tx.send(());
        })),
        // Blocks right before observe::start_session until prewarm has started.
        // Without overlapping prewarm with play start, prewarm only triggers
        // after start_session returns, so this wait times out and fails.
        scan_gate: Some(std::sync::Arc::new(move || {
            let ok = prewarm_rx
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .is_ok();
            scan_saw_flag.store(ok, std::sync::atomic::Ordering::SeqCst);
        })),
        ..App::default()
    };

    app.play_selected();
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(45);
    while app.watch.is_none() {
        app.pump(&ctx);
        assert!(
            Instant::now() < deadline,
            "launch did not finish: {:?}",
            app.error
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        scan_saw_prewarm.load(std::sync::atomic::Ordering::SeqCst),
        "Self Host prewarm must start before observe::start_session returns"
    );
    app.stop_watch();
    for running in app.running.drain(..) {
        running.process.stop();
    }
    settle(&mut app);
}

#[test]
fn play_start_prewarms_scan_memo_and_first_batch_reuses_it() {
    let game = Fixture::new();
    let mut cfg = Settings::default();
    cfg.translation.source_language = Some("Japanese".into());
    cfg.translation.target_language = Some("English".into());
    let mut app = App {
        cfg: cfg.clone(),
        ..App::default()
    };

    app.prewarm_auto_fix_scan(&game.game.path, &cfg, Some("Japanese".into()));
    let shared = super::auto_fix::prewarmed_scan_for(&game.game.path);
    let deadline = Instant::now() + Duration::from_secs(10);
    while shared.extractions() == 0 {
        assert!(
            Instant::now() < deadline,
            "Play scan prewarm did not finish in time"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(shared.extractions(), 1);

    game.launch(&mut app);
    settle(&mut app);
    let session = app.auto_fix_for(&game.game.path).expect("Auto fix session");
    assert!(
        std::sync::Arc::ptr_eq(&session.scan, &shared),
        "Auto fix session must reuse the Play-prewarmed ScanMemo"
    );

    let mut ctl = Ctl::default();
    ctl.live_copy = Some(game.copy.clone());
    ctl.scan = Some(session.scan.clone());
    let result = crate::autofix::run_batch(
        &game.game,
        &cfg,
        ("Japanese", "English"),
        &[],
        &ctl,
        None,
        &mut |_| {},
    )
    .unwrap();
    // Reuse is proven structurally: the first batch neither scans nor
    // extracts again. A wall-clock bound here flakes on debug Wine runs.
    assert!(result.scan_reused, "first batch must reuse prewarmed scan");
    assert_eq!(session.scan.extractions(), 1);

    app.stop_watch();
    settle(&mut app);
}

const HEADLESS_LINES: usize = 200;
const HEADLESS_DEADLINE: Duration = Duration::from_secs(90);

fn headless_child(case: &str) {
    let home = crate::test_home::TestHome::new();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "gui::jobs::auto_fix_tests::headless_autofix_child",
            "--nocapture",
        ])
        .env("RPGMRT_HOME", home.path())
        .env("RPGMRT_TEST_AUTOFIX_CASE", case)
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

#[test]
fn auto_fix_translates_and_reports_without_any_frames() {
    headless_child("drain");
}

#[test]
fn auto_fix_reclaims_unanswered_translate_lines_without_any_frames() {
    headless_child("translate");
}

#[test]
fn exiting_mid_batch_joins_loop_and_keeps_unanswered_lines() {
    headless_child("exit");
}

#[test]
fn stop_during_a_batch_waits_for_continue_before_starting_another() {
    headless_child("stop");
}

#[test]
fn auto_fix_reuses_fallback_hardware_until_gui_detection_arrives() {
    headless_child("hardware");
}

#[test]
fn auto_fix_resumes_when_a_job_restores_the_missing_copy() {
    headless_child("copy");
}

fn wait_for(reason: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + HEADLESS_DEADLINE;
    while !condition() {
        assert!(Instant::now() < deadline, "{reason}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn fixture_line(n: usize) -> String {
    let marks: Vec<_> = "山川空海森花鳥星月雪風草雲雨砂".chars().collect();
    let (first, second) = (marks[n / marks.len()], marks[n % marks.len()]);
    format!("試験用の扉に{first}{second}の印があります。")
}

fn record_sightings(collector: &observe::Collector, lines: std::ops::Range<usize>) {
    use serde_json::json;
    let snapshot = json!({
        "scene": "Scene_Map",
        "visible": lines.map(|n| json!({
            "t": fixture_line(n), "window": "message", "cls": "Window_Message"
        })).collect::<Vec<_>>(),
        "src": [], "windows": [], "log": [],
    });
    collector.record(snapshot.to_string().as_bytes()).unwrap();
}

fn check_hardware_handoff(app: &mut App, game: &Fixture) {
    use crate::runtime::Hardware;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    static DETECTIONS: AtomicUsize = AtomicUsize::new(0);
    let (used, batches) = channel();
    app.auto_fix_hardware_probe = Some(super::AutoFixHardwareProbe {
        detect: || {
            DETECTIONS.fetch_add(1, Ordering::Relaxed);
            Hardware::preview("cpu")
        },
        used,
    });
    assert!(app.translator.hardware.is_none());
    game.launch(app);
    wait_for("Auto fix did not open the play session", || {
        app.auto_fix.as_mut().unwrap().refresh();
        game.playing(app)
    });
    let collector = app.watch.as_ref().unwrap().session.collector.clone();

    record_sightings(&collector, 0..1);
    let first = batches.recv_timeout(HEADLESS_DEADLINE).unwrap();
    record_sightings(&collector, 1..2);
    let second = batches.recv_timeout(HEADLESS_DEADLINE).unwrap();
    assert_eq!(DETECTIONS.load(Ordering::Relaxed), 1);
    assert!(Arc::ptr_eq(&first, &second), "fallback hardware is reused");

    app.set_detected_hardware(Arc::new(Hardware::preview_devices()));
    record_sightings(&collector, 2..3);
    let third = batches.recv_timeout(HEADLESS_DEADLINE).unwrap();
    assert!(
        Arc::ptr_eq(&third, app.translator.hardware.as_ref().unwrap()),
        "the next batch uses the GUI's hardware and GPU preference"
    );
    wait_for("All three batches should finish", || {
        cache::autofix_fixed("Japanese", "English", &game.game.path).unwrap_or(0) == 3
    });
    app.drain_auto_fix_on_exit();
}

fn check_copy_recovery(app: &mut App, game: &Fixture, load_time: bool) {
    use crate::autofix::{seen::SeenList, Item};
    let path = &game.game.path;
    let saved_copy = game.copy.with_extension("parked");
    std::fs::rename(&game.copy, &saved_copy).unwrap();

    let mut seen = SeenList::for_game(path, "Japanese", "English", load_time).unwrap();
    seen.add(&[Item {
        text: fixture_line(0),
        source: None,
        runtime_only: true,
        seen: true,
        shown: None,
    }])
    .unwrap();
    seen.sync().unwrap();
    drop(seen);

    let session = Session::resume(
        &game.game,
        &game.copy,
        ("Japanese", "English"),
        load_time,
        &mut |_| {},
    );
    assert!(!session.copy_exists);
    app.start_test_auto_fix(session);
    wait_for("The missing copy leaves a queued line", || {
        app.auto_fix.as_mut().unwrap().refresh();
        app.auto_fix_for(path)
            .is_some_and(|state| state.queued == 1 && !state.running)
    });

    let copy = game.copy.clone();
    app.spawn_game(path.clone(), JobKind::Rebuild, move |_, _, _| {
        std::fs::rename(saved_copy, copy)
            .map_err(|error| error.to_string())
            .map(|()| "Restored the fixture copy".to_owned())
    });
    wait_for(
        "The completed job did not wake Auto fix for the restored copy",
        || cache::autofix_fixed("Japanese", "English", path).unwrap_or(0) == 1,
    );
    app.drain_auto_fix_on_exit();
}

fn reply_to_auto_fix(user: &str) -> crate::gui::test_server::Reply {
    use serde_json::Value;
    let answer = |text: &str| {
        if text.contains("試験用の扉") {
            "The test door has a mark.".to_owned()
        } else {
            // The endpoint preflight checks that its sample's control
            // codes survive. The samples are already in the test's target.
            text.to_owned()
        }
    };
    let reply = if user.starts_with("Reply with exactly: OK") {
        "OK".into()
    } else if let Some(line) = user
        .lines()
        .find_map(|row| row.strip_prefix("STRING TO TRANSLATE: "))
    {
        answer(line.trim())
    } else if let Ok(Value::Array(items)) = serde_json::from_str(user.lines().last().unwrap_or(""))
    {
        Value::Array(
            items
                .iter()
                .map(|item| {
                    Value::String(answer(
                        item.as_str().or_else(|| item["t"].as_str()).unwrap_or(""),
                    ))
                })
                .collect(),
        )
        .to_string()
    } else {
        user.lines()
            .filter_map(|line| {
                let (number, text) = line.split_once('\t')?;
                number.parse::<usize>().ok()?;
                let text: String = serde_json::from_str(text).ok()?;
                Some(format!("{number}\t{}", Value::from(answer(&text))))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    crate::gui::test_server::Reply::chat(&reply)
}

#[test]
#[ignore = "runs inside a child with an isolated app home"]
fn headless_autofix_child() {
    use crate::activity::{ActivityKind, Filter, GameplayEvent};
    use crate::gui::test_server::{Reply, Script};
    use serde_json::json;
    use std::sync::{Arc, Condvar, Mutex};

    let case = std::env::var("RPGMRT_TEST_AUTOFIX_CASE").unwrap();
    let extracted = case == "translate";
    let first_request_held = matches!(case.as_str(), "exit" | "stop");
    let (request_started, requested) = channel();
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let release_reply = release.clone();
    let mut script = Script::default();
    script.chat(Reply::chat(r#"["uno","dos","tres","cuatro"]"#));
    script.chat(Reply::chat(r#"{"a":"ok"}"#));
    let mut first = first_request_held;
    script.respond(move |request| {
        let user = request.user();
        let reply = reply_to_auto_fix(user);
        if first && user.contains("試験用の扉") {
            first = false;
            let latch = release_reply.clone();
            let request_started = request_started.clone();
            reply.wait(move || {
                let (flag, notify) = &*latch;
                request_started.send(()).unwrap();
                let _released = notify
                    .wait_timeout_while(flag.lock().unwrap(), HEADLESS_DEADLINE, |flag| !*flag)
                    .unwrap();
            })
        } else {
            reply
        }
    });
    let server = script.start();
    let unblock = move || {
        let (flag, notify) = &*release;
        *flag.lock().unwrap() = true;
        notify.notify_all();
    };
    let config = json!({
        "config_version": 4,
        "connections": [{"id":"mock", "name":"Mock", "address":server.url(), "model":"mt"}],
        "active_connection":"mock",
        "source_language":"Japanese",
        "target_language":"English",
        "batch_strings":8,
        "parallel_requests":4,
    });
    std::fs::write(config::app_dir().join("config.json"), config.to_string()).unwrap();
    let cfg = config::try_load_config().unwrap();
    let game = Fixture::with_extracted_lines(if extracted { HEADLESS_LINES } else { 0 });
    let load_time = crate::engine::load_time(&game.game, &cfg);
    crate::activity::with_test_session(|log| {
        let mut app = App {
            cfg,
            ..App::default()
        };
        if case == "hardware" {
            check_hardware_handoff(&mut app, &game);
            return;
        }
        if case == "copy" {
            check_copy_recovery(&mut app, &game, load_time);
            return;
        }
        let path = game.game.path.clone();
        let (release_translate, translate_release) = channel();
        let (enter_translate, translate_enter) = channel();
        if case == "translate" {
            app.spawn_game(path.clone(), JobKind::Translate, move |_, _, _| {
                enter_translate.send(()).unwrap();
                translate_release.recv_timeout(HEADLESS_DEADLINE).unwrap();
                Ok("The synthetic Translate worker left its lines unanswered".to_owned())
            });
            translate_enter.recv_timeout(HEADLESS_DEADLINE).unwrap();
        }
        game.launch(&mut app);
        // No frame even picks up the startup result.
        wait_for("Auto fix did not open the play session", || {
            app.auto_fix.as_mut().unwrap().refresh();
            game.playing(&app)
        });
        let collector = app.watch.as_ref().unwrap().session.collector.clone();
        std::thread::spawn(move || record_sightings(&collector, 0..HEADLESS_LINES))
            .join()
            .unwrap();

        let fixed = || cache::autofix_fixed("Japanese", "English", &path).unwrap_or(0);
        let seen = || {
            crate::autofix::seen::SeenList::peek(&path, "Japanese", "English", load_time)
                .unwrap()
                .0
        };
        let batches = || {
            log.query(&Filter {
                category: None,
                game: Some(&path),
                text: "",
            })
            .into_iter()
            .filter_map(|row| match &row.kind {
                ActivityKind::Gameplay(GameplayEvent::AutoFix { fixed, .. }) => Some(*fixed),
                _ => None,
            })
            .collect::<Vec<_>>()
        };

        if case == "translate" {
            wait_for(
                "Translate did not receive the monitor's extracted lines",
                || {
                    app.auto_fix.as_mut().unwrap().refresh();
                    app.auto_fix_for(&path)
                        .is_some_and(|state| state.handed == HEADLESS_LINES)
                },
            );
            assert_eq!(fixed(), 0);
            release_translate.send(()).unwrap();
        }
        if first_request_held {
            requested.recv_timeout(HEADLESS_DEADLINE).unwrap();
            wait_for("The sightings were not saved during the request", || {
                seen() == HEADLESS_LINES
            });
        }
        if case == "exit" {
            // Unblock the in-flight request after shutdown has asked to
            // cancel it. The independent release also bounds mock I/O.
            let release = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(100));
                unblock();
            });
            app.drain_auto_fix_on_exit();
            release.join().unwrap();
            assert!(!game.copy.join(crate::game_store::EVENTS_FILE).exists());
            assert_eq!(fixed() + seen(), HEADLESS_LINES);
            assert!(seen() > 0, "exit must leave the untranslated backlog");
            return;
        }
        if case == "stop" {
            app.stop_auto_fix(&path);
            wait_for(
                "Stop was not handled with the request still running",
                || {
                    app.auto_fix.as_mut().unwrap().refresh();
                    app.auto_fix_for(&path)
                        .is_some_and(|state| state.stopped && state.running)
                },
            );
            unblock();
            wait_for(
                "Stopped batch did not finish or another batch already started",
                || {
                    app.auto_fix.as_mut().unwrap().refresh();
                    app.auto_fix_for(&path)
                        .is_some_and(|state| state.stopped && !state.running)
                },
            );
            assert_eq!(batches().len(), 1);
            assert!(fixed() < HEADLESS_LINES);
            app.auto_fix
                .as_ref()
                .unwrap()
                .signal
                .send(super::auto_fix::AutoFixCommand::Continue);
        }
        wait_for(
            "Auto fix did not translate and report every sighting without frames",
            || {
                fixed() == HEADLESS_LINES
                    && batches().iter().sum::<usize>() == HEADLESS_LINES
                    && seen() == 0
            },
        );
        assert!(batches().len() > 1);
        app.stop_watch();
        wait_for("Auto fix did not end when monitoring stopped", || {
            app.auto_fix.as_ref().unwrap().work.is_finished()
        });
    });
}
