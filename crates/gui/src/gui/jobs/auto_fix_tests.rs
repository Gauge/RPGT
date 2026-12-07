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
        let home = crate::test_home::TestHome::new();
        let path = home.path();
        std::fs::create_dir(path.join("js")).unwrap();
        std::fs::create_dir(path.join("data")).unwrap();
        std::fs::write(path.join("js/rmmz_core.js"), "// synthetic MZ").unwrap();
        std::fs::write(path.join("data/System.json"), "{}").unwrap();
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
            .is_some_and(Session::playing)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.copy).unwrap();
    }
}

fn settle(app: &mut App) {
    let ctx = egui::Context::default();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        app.pump(&ctx);
        if app.auto_fix_io.is_none() && app.copy_work.is_empty() {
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
        app.auto_fix.as_mut().unwrap().session.running = true;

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

        app.auto_fix.as_mut().unwrap().session.running = false;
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
    app.auto_fix = Some(AutoFixState { session });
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
    app.auto_fix.as_mut().unwrap().session.running = false;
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
    app.auto_fix.as_mut().unwrap().session.running = true;

    app.stop_watch();
    second.launch(&mut app);
    app.stop_watch();
    app.running.clear();
    app.auto_fix.as_mut().unwrap().session.running = false;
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
    app.auto_fix.as_mut().unwrap().session.running = true;

    app.stop_watch();
    second.launch(&mut app);
    app.auto_fix_changed(&first.game.path, false);
    app.auto_fix.as_mut().unwrap().session.running = false;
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
