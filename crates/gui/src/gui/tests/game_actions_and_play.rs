//! Game actions, play button states, launch phases, and cache clearing tests.

use super::*;

#[test]
fn clear_cache_refuses_an_undetected_game() {
    let game = std::env::temp_dir().join(format!("rpgt-clear-source-{}", std::process::id()));
    std::fs::create_dir(&game).unwrap();
    let mut app = App::default();
    let mut row = entry("Undetected fixture", Status::NeedTranslate);
    row.path = game.clone();
    app.entries = vec![row];
    app.selected = Some(0);
    app.source = "auto".to_string();
    app.confirm_clear = true;

    app.clear_cache();
    let ctx = egui::Context::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.busy() {
        app.pump(&ctx);
        assert!(
            std::time::Instant::now() < deadline,
            "clear cache worker timed out"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    assert!(!app.busy());
    assert!(!app.confirm_clear);
    assert!(matches!(&app.error, Some((detail, JobKind::ClearCache))
        if detail == flow::SOURCE_NOT_DETECTED));
    std::fs::remove_dir(game).unwrap();
}

/// The launching panel is gone, so the Play button says which part of the
/// start it is in — and keeps its width doing it, because the row must not move
/// while a game starts.
#[test]
fn the_play_button_says_how_the_game_is_starting() {
    let mut app = App {
        entries: vec![entry("Start fixture", Status::NeedTranslate)],
        selected: Some(0),
        ..App::default()
    };
    app.read_settings();
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let draw = |app: &mut App| ctx.run(screen(), |ctx| app.draw(ctx));
    let (tx, messages) = channel();
    let path = app.entries[0].path.clone();
    app.launch_jobs.insert(
        path.clone(),
        GameJob {
            kind: JobKind::Launch,
            ctl: Ctl::default(),
            started: std::time::Instant::now(),
            progress: progress::RunProgress::default(),
            messages,
            base_translated: 0,
            base_total: 0,
        },
    );
    // The control that follows the two buttons: if the button grew with its
    // words, this one moved.
    let edge = |out: &egui::FullOutput| text_center(out, "Auto fix");
    // The job's own controller, shared with the job by reference.
    let ctl = app.launch_jobs[&path].ctl.clone();

    // A working copy to refresh, with nothing counted yet.
    ctl.stage(flow::PREPARING_COPY);
    let out = draw(&mut app);
    assert!(said(&out).contains("Copying…"), "{}", said(&out));
    let untouched = edge(&out);

    // Building it, and the pipeline is counting.
    ctl.set_progress(42, 100);
    let out = draw(&mut app);
    assert!(said(&out).contains("Copying… 42%"), "{}", said(&out));
    assert_eq!(edge(&out), untouched, "the action row moved mid-launch");
    // The widest number there is: egui paints the shortened string when the
    // label does not fit, so "100%" on screen means the whole percent fitted.
    ctl.set_progress(100, 100);
    let out = draw(&mut app);
    assert!(
        said(&out).contains("Copying… 100%"),
        "the button cut the percentage: {}",
        said(&out)
    );
    assert_eq!(edge(&out), untouched, "the action row moved mid-launch");
    // The copy is ready and the game itself is coming up.
    ctl.stage(flow::STARTING_GAME);
    let out = draw(&mut app);
    let labels = said(&out);
    assert!(labels.contains("Starting…"), "{labels}");
    assert_eq!(edge(&out), untouched, "the action row moved mid-launch");
    // The panel that used to report the launch stage and elapsed time is gone.
    // (The status bar still names the job, which is not a panel.)
    assert!(
        !labels.contains("Launching ·"),
        "the launching panel is still on the page: {labels}"
    );
    drop(tx);
}

/// The percentage is the whole point of the preparing label, so it must never
/// be the part the button cuts: "Preparing copy… 100%" measured 134.4 px in the
/// app font against the 122 px the button leaves its text, so a reviewer read
/// "Preparing copy… 4…" off the launch screenshot. Measured the way the
/// button measures — the installed theme, the button's own text style, the
/// button's own padding — over every state the label can take, including the
/// three-digit hundred.
#[test]
fn the_play_button_never_cuts_the_percentage() {
    use super::game_page::{launch_label, PLAY_WIDTH};
    let snapshot = |stage: &str, done, total| pipeline::Snapshot {
        stage: stage.into(),
        done,
        total,
        ..Default::default()
    };
    let labels = [
        launch_label(&snapshot(flow::PREPARING_COPY, 0, 0)),
        launch_label(&snapshot(flow::PREPARING_COPY, 1, 3)),
        launch_label(&snapshot("writing data", 999, 1000)),
        launch_label(&snapshot(flow::PREPARING_COPY, 100, 100)),
        launch_label(&snapshot(flow::STARTING_GAME, 100, 100)),
        launch_label(&snapshot(flow::PREPARING_GAME, 100, 100)),
    ];
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let budget = PLAY_WIDTH - 2.0 * ctx.style().spacing.button_padding.x;
    let _ = ctx.run(screen(), |ctx| {
        egui::Area::new(egui::Id::new("labels")).show(ctx, |ui| {
            for label in &labels {
                let text: egui::WidgetText = egui::RichText::new(label.as_str()).strong().into();
                let job = text.into_layout_job(
                    ui.style(),
                    egui::FontSelection::Style(egui::TextStyle::Button),
                    egui::Align::Center,
                );
                let width = ui.fonts(|f| f.layout_job(job)).size().x;
                assert!(
                    width <= budget,
                    "{label:?} needs {width:.1} px and the Play button leaves {budget:.1} px \
                     of text at its fixed {PLAY_WIDTH:.0} px"
                );
            }
        });
    });
}

/// The words themselves, including the phase names the pipeline reports under
/// their own titles on the bar a full inject uses.
#[test]
fn the_play_button_words_each_phase_of_a_launch() {
    use super::game_page::launch_label;
    let snapshot = |stage: &str, done, total| pipeline::Snapshot {
        stage: stage.into(),
        done,
        total,
        ..Default::default()
    };
    assert_eq!(
        launch_label(&snapshot(flow::PREPARING_COPY, 0, 0)),
        "Copying…"
    );
    assert_eq!(
        launch_label(&snapshot(flow::PREPARING_COPY, 31, 100)),
        "Copying… 31%"
    );
    assert_eq!(
        launch_label(&snapshot("writing data", 1, 4)),
        "Copying… 25%",
        "an inject phase is still preparing the copy"
    );
    assert_eq!(
        launch_label(&snapshot(flow::STARTING_GAME, 3, 4)),
        "Starting…"
    );
    assert_eq!(
        launch_label(&snapshot(flow::PREPARING_GAME, 3, 4)),
        "Preparing…"
    );
}

#[test]
fn an_il2cpp_game_names_its_setting_and_its_long_first_start() {
    let mut game = entry("Game", Status::NeedTranslate);
    game.engine = crate::engine::EngineKind::Unity;
    game.il2cpp = true;
    let path = game.path.clone();
    let mut app = App {
        entries: vec![game],
        selected: Some(0),
        ..Default::default()
    };
    let shown = |app: &mut App| {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let _ = ctx.run(screen(), |ctx| app.draw(ctx));
        said(&ctx.run(screen(), |ctx| app.draw(ctx)))
    };
    let reason = crate::engine::unity::IL2CPP_OFF;
    assert!(shown(&mut app).contains(reason));
    app.cfg
        .insert(crate::engine::unity::IL2CPP_KEY.into(), true.into());
    assert!(!shown(&mut app).contains(reason));

    let ctl = Ctl::default();
    ctl.stage(flow::PREPARING_GAME);
    let stopped = ctl.cancellation();
    let (tx, messages) = channel();
    app.launch_jobs.insert(
        path,
        GameJob {
            kind: JobKind::Launch,
            ctl,
            started: std::time::Instant::now(),
            progress: progress::RunProgress::default(),
            messages,
            base_translated: 0,
            base_total: 0,
        },
    );
    let text = shown(&mut app);
    assert!(text.contains("Preparing…"), "{text}");
    assert!(text.contains("Stop") && app.action_available(game_page::Action::Stop));
    app.perform_for_test(game_page::Action::Stop);
    assert!(stopped.swap(false, std::sync::atomic::Ordering::Relaxed));

    // Closing RPGT waits until the game is gone.
    let gone = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (asked, closed) = (stopped.clone(), gone.clone());
    std::thread::spawn(move || {
        while !asked.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        closed.store(true, std::sync::atomic::Ordering::Relaxed);
        drop(tx);
    });
    eframe::App::on_exit(&mut app, None);
    assert!(gone.load(std::sync::atomic::Ordering::Relaxed));

    // The name the reason sends the player to.
    app.launch_jobs.clear();
    app.tab = Tab::Settings;
    assert!(shown(&mut app).contains("Unity IL2CPP games"));
    assert!(reason.contains("Unity IL2CPP games"));
}

#[test]
fn game_tiles_and_clear_confirmation_stay_with_the_current_state() {
    let ctx = egui::Context::default();
    let a = entry("First", Status::NeedTranslate);
    let b = entry("Second", Status::NeedTranslate);
    let mut app = App {
        source: "Japanese".into(),
        target: "English".into(),
        entries: vec![a.clone(), b],
        selected: Some(1),
        scan: Some(ScanInfo {
            path: a.path.clone(),
            source: Some("Japanese".into()),
            target: "English".into(),
            unique: 98_765,
            pending: 98_765,
            ..ScanInfo::default()
        }),
        ..App::default()
    };
    let draw = |app: &mut App| {
        ctx.run(screen(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.game_tab(ui));
        })
    };
    // A distinctive count: paths drawn on the page may contain short digit runs.
    assert!(!said(&draw(&mut app)).contains("98,765"));
    app.selected = Some(0);
    assert!(said(&draw(&mut app)).contains("98,765"));
    app.confirm_clear = true;
    app.job = Some(JobKind::Scan);
    app.clear_cache();
    assert!(
        app.confirm_clear && app.scan.is_some(),
        "a busy clear changed state"
    );
}

#[test]
fn post_inject_refresh_logs_errors_and_honors_cancellation() {
    let (tx, rx) = channel();
    let cfg = config::defaults();
    let mut game = crate::detect::Game {
        path: std::env::temp_dir().join(format!("rpgt-no-fixture-{}", std::process::id())),
        engine: crate::engine::EngineKind::Unknown,
        exe: None,
        title: String::new(),
        js_base: "js".into(),
        data_base: "data".into(),
    };
    let mut messages = Vec::new();
    let ctl = Ctl::silent();
    refresh_after_translate(
        &game,
        &cfg,
        &tx,
        &mut |m| messages.push(m.to_string()),
        &ctl,
    );
    assert!(messages
        .iter()
        .any(|m| m.contains("could not refresh") && m.contains("Unsupported engine")));
    assert!(rx.try_recv().is_err());

    game.engine = crate::engine::EngineKind::Mv;
    ctl.cancel_trigger()();
    refresh_after_translate(
        &game,
        &cfg,
        &tx,
        &mut |m| messages.push(m.to_string()),
        &ctl,
    );
    assert!(messages.iter().any(|m| m.contains("scan cancelled")));
    assert!(rx.try_recv().is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn worker_results_refresh_tiles_and_failed_launch_never_starts_a_monitor() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    // The worker takes its app directory from the process environment.
    // Set it only in the subprocess so parallel tests never see this home.
    let Ok(root) = std::env::var("RPGMRT_GUI_TEST_ROOT") else {
        let root = std::env::temp_dir().join(format!("rpgt-gui-worker-{}", std::process::id()));
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::game_actions_and_play::worker_results_refresh_tiles_and_failed_launch_never_starts_a_monitor",
                "--nocapture",
            ])
            .env("RPGMRT_GUI_TEST_ROOT", &root)
            .env("RPGMRT_HOME", root.join("home"))
            .output()
            .unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        // The monitor's lines reach the log after the launch job has ended.
        let log = String::from_utf8_lossy(&out.stdout);
        assert!(log.contains("Closing line"), "{log}");
        return;
    };

    let root = PathBuf::from(root);
    let library = root.join("library");
    let game = library.join("Fixture");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::create_dir_all(game.join("js")).unwrap();
    fs::write(game.join("js/rmmz_core.js"), "// MZ").unwrap();
    fs::write(game.join("js/plugins.js"), "var $plugins = [];").unwrap();
    fs::write(
        game.join("Game.exe"),
        include_bytes!("../../../../../tests/fixtures/windows_program.bin"),
    )
    .unwrap();
    fs::write(
        game.join("data/System.json"),
        r#"{"gameTitle":"テストゲーム"}"#,
    )
    .unwrap();
    config::ensure_dirs().unwrap();
    let mut cache = cache::TranslationCache::new("Japanese", "English").unwrap();
    cache.put("テストゲーム", "Test game");
    cache.flush().unwrap();
    let proton = root.join("Proton-Harness");
    fs::create_dir_all(&proton).unwrap();
    let launcher = proton.join("proton");
    fs::write(&launcher, "#!/missing-interpreter\n").unwrap();
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();

    let mut app = App {
        // Checks the copy's own files: copy mode.
        cfg: Settings::from_iter([
            ("library_paths".into(), serde_json::json!([library])),
            ("translation_mode".into(), "copy".into()),
            ("api_url".into(), "http://127.0.0.1:8080/v1".into()),
            ("model".into(), "test-model".into()),
        ]),
        entries: library::list_dir(&library),
        selected: Some(0),
        source: "Japanese".into(),
        target: "English".into(),
        proton: proton.display().to_string(),
        monitor: true,
        ..App::default()
    };
    let ctx = egui::Context::default();
    let wait = |app: &mut App, done: &dyn Fn(&App) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            app.pump(&ctx);
            if done(app) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "GUI job timed out: {:?}",
                app.error
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };

    let source_data = game.join("data/System.json");
    let original = fs::read(&source_data).unwrap();
    let copy = workdir::copy_path_for(&game, &app.target);
    assert!(!copy.exists());
    app.play_selected();
    wait(&mut app, &|app| !app.busy());
    assert!(matches!(&app.error, Some((e, JobKind::Launch)) if e.contains("could not start")));
    assert_eq!(fs::read(copy.join("data/System.json")).unwrap(), original);
    assert_eq!(fs::read(&source_data).unwrap(), original);
    assert!(!copy.join(".rpgmrt-observe-active").exists());

    // An untranslated copy plus usable shared cache entries is still
    // untranslated until this game is recorded for the pair.
    app.entries[0].source = Some("Japanese".into());
    app.entries[0].progress = Some(library::Progress {
        total: 1,
        translated: 1,
        ..Default::default()
    });
    let has_game_button = |app: &mut App, label: &str| {
        ctx.run(screen(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.game_tab(ui));
        })
        .shapes
        .iter()
        .any(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == label))
    };
    assert!(has_game_button(&mut app, "Translate"));
    // The page reads the new copy's mode on a thread first.
    wait(&mut app, &|app| !app.busy());

    app.translate_selected();
    wait(&mut app, &|app| !app.busy());
    assert!(app.error.is_none(), "{:?}", app.error);
    let scan = app
        .scan
        .as_ref()
        .expect("Translate must refresh the selected game's scan");
    assert_eq!(
        (scan.path.as_path(), scan.cached, scan.pending),
        (game.as_path(), 1, 0)
    );
    let translated: Value =
        serde_json::from_slice(&fs::read(copy.join("data/System.json")).unwrap()).unwrap();
    assert_eq!(translated["gameTitle"], "Test game");
    assert!(has_game_button(&mut app, "▶ Play"));

    app.play_selected();
    wait(&mut app, &|app| !app.busy());
    assert!(matches!(&app.error, Some((e, JobKind::Launch)) if e.contains("could not start")));
    assert!(app.watch.is_none() && app.running.is_empty());
    let copy = workdir::copy_path_for(&game, &app.target);
    assert!(!copy.join(".rpgmrt-observe-active").exists());

    // Keep a harness alive for the UI test and let it exit on command.
    fs::write(&launcher, r#"#!/bin/sh
printf '%s\n' '{"v":2,"tick":1,"playtime":67,"src":[{"k":"show_text","t":"Test line"}]}' > rpgmrt-observe.jsonl
for unused in $(seq 50); do
    if test -f finish-game; then
        printf '%s\n' '{"v":2,"tick":2,"playtime":68,"src":[{"k":"show_text","t":"Closing line"}]}' >> rpgmrt-observe.jsonl
        exit 0
    fi
    sleep 0.2
done
"#).unwrap();
    // Everything below runs the window's frames on this thread while the
    // game plays with Auto fix on: none of them may walk the game folder.
    let walks = crate::pipeline::scan_memo::test_walks_on_this_thread();
    app.play_selected();
    wait(&mut app, &|app| {
        app.watch.as_ref().is_some_and(|w| {
            w.session
                .collector
                .events
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0
        })
    });
    assert!(app.playing_this());
    wait(&mut app, &|app| app.auto_fix_for(&game).is_some());
    // The game is recorded as running before its watch
    // starts, so Auto fix (on for a translated game) starts with the session
    // and keeps the play-events file for it.
    let events = crate::game_store::copy_path(copy.as_ref(), crate::game_store::EVENTS_FILE);
    assert!(
        app.auto_fix
            .as_ref()
            .is_some_and(|state| state.path == game),
        "Auto fix must start when the monitored game launches"
    );
    assert!(events.is_file());
    // The observer holds this ledger while persisting a snapshot. A frame
    // must leave sightings for the next poll if those writes are stalled.
    let collector = app.watch.as_ref().unwrap().session.collector.clone();
    let (holding, held) = channel();
    let (release, released) = channel();
    let holder = std::thread::spawn(move || {
        let _guard = collector.ledger.lock().unwrap();
        holding.send(()).unwrap();
        released.recv_timeout(Duration::from_secs(8)).is_ok()
    });
    held.recv_timeout(Duration::from_secs(8)).unwrap();
    app.pump(&ctx);
    release
        .send(())
        .expect("the frame returned with the monitor ledger still held");
    assert!(holder.join().unwrap());

    let out = ctx.run(screen(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| app.game_tab(ui));
    });
    let labels = said(&out);
    assert!(labels.contains("Auto fix"), "{labels}");
    assert!(
        !labels.contains("Screen monitor") && !labels.contains("Stop watching"),
        "{labels}"
    );
    // The four number tiles are gone (C12); the unified progress bar shows the
    // four sections, and the running game's button is Close game.
    assert!(
        labels.contains("Screen")
            && labels.contains("Menus")
            && labels.contains("Story")
            && labels.contains("Other"),
        "{labels}"
    );
    assert!(
        !labels.contains("Auto fixed") && !labels.contains("Lines to translate"),
        "the old tiles are still on the game page: {labels}"
    );
    assert!(has_game_button(&mut app, "■ Close game"), "{labels}");
    assert_eq!(fs::read(&source_data).unwrap(), original);
    let mut cache = cache::TranslationCache::new("Japanese", "English").unwrap();
    cache.put("テストゲーム", "Another test game");
    cache.flush().unwrap();
    app.translator.hardware = Some(crate::runtime::Hardware::preview("cpu").into());
    assert!(app.action_available(game_page::Action::Translate));
    app.translate_selected();
    wait(&mut app, &App::injection_waiting);
    assert!(app.playing_this());
    assert!(fs::read_to_string(copy.join("data/System.json"))
        .unwrap()
        .contains("\"Test game\""));
    app.invalidate_pair_disk();
    let _ = ctx.run(screen(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| app.game_tab(ui));
    });
    app.await_pair_disk();
    let out = ctx.run(screen(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| app.game_tab(ui));
    });
    let labels = said(&out);
    assert!(labels.contains(flow::LIVE_PENDING), "{labels}");

    // A game error log that is slow to read never holds a frame up: for three
    // seconds it is a pipe with nothing in it.
    let log = crate::game_store::copy_path(copy.as_ref(), crate::game_store::GAME_ERRORS);
    let (pipe, kept) = (root.join("pipe"), root.join("kept"));
    let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
    // SAFETY: the name is a valid C string for the length of the call.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let writer = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&pipe)
        .unwrap();
    fs::hard_link(&log, &kept).unwrap();
    fs::rename(&pipe, &log).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        drop(writer);
    });
    while !release.is_finished() {
        let frame = Instant::now();
        app.pump(&ctx);
        assert!(frame.elapsed() < Duration::from_secs(1), "a frame waited");
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::rename(kept, &log).unwrap();

    fs::write(copy.join("finish-game"), "").unwrap();
    wait(&mut app, &|app| app.watch.is_none());
    assert!(
        app.copy_work.contains_key(&game),
        "the monitor closes on a thread, and Inject waits for it"
    );
    wait(&mut app, &|app| {
        app.running.is_empty() && app.auto_fix.is_none() && !app.busy()
    });
    assert!(app.watch.is_none() && !app.playing_this());
    assert!(app.auto_fix.is_none() && app.auto_fix_last.contains_key(&game));
    assert_eq!(
        crate::pipeline::scan_memo::test_walks_on_this_thread(),
        walks,
        "a frame walked the game folder while it played"
    );
    assert!(
        !events.exists(),
        "the session's end removes the events file"
    );
    // The Play button is the game's own again once the game has exited.
    assert!(
        has_game_button(&mut app, "▶ Play"),
        "the game exited without the Play button coming back"
    );
    // The session's coverage measurement is still recorded for the coverage
    // report, even though no tile on the page shows it any more.
    assert!(
        crate::observe::coverage_report(&game, "Japanese", "English")
            .unwrap()
            .is_some(),
        "the coverage session left no report"
    );
    assert!(!game.join("rpgmrt-observe.jsonl").exists());
    assert!(!copy.join(".rpgmrt-observe-active").exists());
    assert!(fs::read_to_string(copy.join("data/System.json"))
        .unwrap()
        .contains("\"Another test game\""));
}

/// The game page's button states: two buttons, the
/// filled one is the next step, Translate becomes Stop while translating and
/// Play becomes Close game while the game runs.
#[test]
fn play_and_translate_buttons_follow_the_states_table() {
    use super::game_page::{buttons, Action, Buttons, Filled};
    let untranslated = crate::library::Progress {
        total: 100,
        ..Default::default()
    };
    let partial = crate::library::Progress {
        total: 100,
        translated: 93,
        ..Default::default()
    };
    let complete = crate::library::Progress {
        total: 100,
        translated: 100,
        ..Default::default()
    };
    let state = |play, translate, filled| Buttons {
        play,
        translate,
        filled,
    };
    // Not translated: Play plays the game as it is; Translate is the next step.
    for progress in [None, Some(&untranslated)] {
        assert_eq!(
            buttons(progress, true, false, false, false),
            state(Action::Play, Action::Translate, Filled::Translate)
        );
    }
    // A partial count without this game's own record is not "translated".
    assert_eq!(
        buttons(Some(&partial), false, false, false, false),
        state(Action::Play, Action::Translate, Filled::Translate)
    );
    // Partly or fully translated: Play is filled, Translate continues.
    for progress in [&partial, &complete] {
        assert_eq!(
            buttons(Some(progress), true, false, false, false),
            state(Action::Play, Action::Translate, Filled::Play)
        );
    }
    // Translating: Translate becomes Stop; Play stays available and filled.
    assert_eq!(
        buttons(Some(&untranslated), false, false, true, false),
        state(Action::Play, Action::Stop, Filled::Play)
    );
    // Playing: Play becomes Close game, with Translate or Stop beside it.
    assert_eq!(
        buttons(Some(&complete), true, false, false, true),
        state(Action::CloseGame, Action::Translate, Filled::Play)
    );
    assert_eq!(
        buttons(Some(&partial), true, false, true, true),
        state(Action::CloseGame, Action::Stop, Filled::Play)
    );
    // Already in the target language: only Play makes sense.
    assert_eq!(
        buttons(None, false, true, false, false),
        state(Action::Play, Action::Translate, Filled::Play)
    );
}

#[test]
fn game_actions_stay_enabled_during_library_refresh() {
    use super::game_page::Action;
    let mut app = App {
        entries: vec![entry("Checking fixture", Status::NeedTranslate)],
        selected: Some(0),
        ..App::default()
    };
    app.cfg
        .insert(config::TRANSLATOR_KEY.into(), "endpoint".into());
    app.cfg
        .insert("library_paths".into(), Value::Array(Vec::new()));

    app.refresh_library();

    assert!(app.library_progress.is_some());
    for action in [Action::Translate, Action::TranslateAgain, Action::Play] {
        assert!(app.action_available(action), "{action:?} was disabled");
    }
    let ctx = egui::Context::default();
    theme::install(&ctx);
    assert!(said(&ctx.run(screen(), |ctx| app.draw(ctx))).contains("Scanning…"));
}

#[test]
fn a_unity_game_can_translate_before_play() {
    use super::game_page::Action;
    let mut unity = entry("Unity fixture", Status::NeedTranslate);
    unity.engine = crate::engine::EngineKind::Unity;
    unity.progress = None;
    let mut app = App {
        entries: vec![unity],
        selected: Some(0),
        ..App::default()
    };
    app.cfg
        .insert(config::TRANSLATOR_KEY.into(), "endpoint".into());
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let page = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(!page.contains("RPG Maker Unity"), "{page}");
    assert!(!page.contains("0 lines"), "{page}");
    assert!(app.action_available(Action::Play));
    assert!(app.action_available(Action::Translate));
}

#[test]
fn unity_unscanned_mono_vs_scanned_empty_and_il2cpp() {
    let render = |mut unity: Entry, il2cpp_on: bool| -> String {
        unity.engine = crate::engine::EngineKind::Unity;
        let mut app = App {
            entries: vec![unity],
            selected: Some(0),
            ..App::default()
        };
        app.cfg
            .insert(config::TRANSLATOR_KEY.into(), "endpoint".into());
        if il2cpp_on {
            app.cfg
                .insert(crate::engine::unity::IL2CPP_KEY.into(), true.into());
        }
        app.read_settings();
        let ctx = egui::Context::default();
        theme::install(&ctx);
        said(&ctx.run(screen(), |ctx| app.draw(ctx)))
    };

    // Unscanned Mono game with a 0-line Progress marked unscanned:
    // "0 lines" is hidden and no hint line appears.
    let mut unscanned_mono = entry("Mono unscanned", Status::NeedTranslate);
    unscanned_mono.progress = Some(library::Progress {
        total: 0,
        unscanned: true,
        ..library::Progress::default()
    });
    let page = render(unscanned_mono, false);
    assert!(
        !page.contains("Translate does the text in the game's files."),
        "{page}"
    );
    assert!(!page.contains("Play first."), "{page}");
    assert!(!page.contains("0 lines"), "{page}");

    // Scanned Mono game that genuinely found 0 lines: "0 lines" is hidden and no hint line appears.
    let mut scanned_empty_mono = entry("Mono empty", Status::NeedTranslate);
    scanned_empty_mono.progress = Some(library::Progress {
        total: 0,
        unscanned: false,
        ..library::Progress::default()
    });
    let page = render(scanned_empty_mono, false);
    assert!(!page.contains("Play first."), "{page}");
    assert!(!page.contains("0 lines"), "{page}");

    // IL2CPP game (even before scanning): "0 lines" is hidden and no hint line appears.
    let mut il2cpp = entry("IL2CPP game", Status::NeedTranslate);
    il2cpp.il2cpp = true;
    il2cpp.progress = None;
    let page = render(il2cpp, true);
    assert!(!page.contains("Play first."), "{page}");
    assert!(!page.contains("0 lines"), "{page}");
}

#[test]
fn launch_and_translation_can_share_a_game_and_stop_only_cancels_translation() {
    use super::game_page::Action;
    let first = entry("First fixture", Status::NeedTranslate);
    let second = entry("Second fixture", Status::NeedTranslate);
    let mut app = App {
        entries: vec![first.clone(), second.clone()],
        selected: Some(0),
        ..App::default()
    };
    app.cfg
        .insert(config::TRANSLATOR_KEY.into(), "endpoint".into());
    let (finish, finished) = channel();
    app.spawn_game(first.path.clone(), JobKind::Translate, move |_, _, _| {
        finished.recv().map_err(|error| error.to_string())?;
        Ok("first fixture done".into())
    });
    assert!(!app.action_available(Action::Translate));
    assert!(app.action_available(Action::Play));
    assert!(app.action_available(Action::Stop));

    let (finish_launch, launched) = channel();
    app.spawn_game(first.path.clone(), JobKind::Launch, move |_, _, _| {
        launched.recv().map_err(|error| error.to_string())?;
        Ok("first fixture launched".into())
    });
    assert!(app.launch_jobs.contains_key(&first.path));
    assert!(app.game_jobs.contains_key(&first.path));
    assert!(!app.action_available(Action::Play));
    app.stop();
    assert!(app.game_jobs[&first.path].ctl.cancelled());
    assert!(!app.launch_jobs[&first.path].ctl.cancelled());

    app.spawn_game(first.path, JobKind::Rebuild, |_, _, _| {
        panic!("rebuild must wait for the same game's translation and launch");
    });
    assert_eq!(app.game_jobs.len(), 1);

    app.select_game(1);
    assert_eq!(app.selected, Some(1));
    assert!(app.action_available(Action::Translate));
    assert!(app.action_available(Action::Play));
    assert!(!app.action_available(Action::Stop));

    app.spawn_game(
        second.path,
        JobKind::Launch,
        |_, _, _| Ok("launched".into()),
    );
    assert_eq!(app.launch_jobs.len(), 2);
    finish.send(()).unwrap();
    finish_launch.send(()).unwrap();
}

/// "Play once to make a working copy first" looks for the copy in the game's
/// own target language, not the default one.
#[test]
fn continue_looks_for_the_copy_of_the_games_own_target() {
    use super::game_page::Action;
    let mut app = App {
        entries: vec![entry("Own target fixture", Status::NeedTranslate)],
        selected: Some(0),
        target: "French".into(),
        ..App::default()
    };
    let pair = PairKey::new(app.entries[0].path.clone(), "Japanese", "French");
    let copy = workdir::copy_path_for(&app.entries[0].path, "French");
    std::fs::create_dir_all(&copy).unwrap();
    app.refresh_pair_disk_now_for_test(&pair);
    let ready = app.action_available(Action::Continue);
    std::fs::remove_dir_all(&copy).unwrap();
    app.refresh_pair_disk_now_for_test(&pair);
    assert!(ready);
    assert!(!app.action_available(Action::Continue));
}

/// A refresh that read the disk before Translate recorded its start doesn't
/// take the game out of Translated while it runs.
#[test]
fn a_late_library_refresh_keeps_a_translating_game_started() {
    let stale = entry("Started fixture", Status::NeedTranslate);
    let now = std::time::SystemTime::now();
    let mut shown = stale.clone();
    (shown.started, shown.last_started) = (true, Some(now));
    let (_tx, messages) = channel();
    let mut app = App::default();
    app.game_jobs.insert(
        stale.path.clone(),
        GameJob {
            kind: JobKind::Translate,
            ctl: Ctl::default(),
            started: std::time::Instant::now(),
            progress: progress::RunProgress::default(),
            messages,
            base_translated: 0,
            base_total: 0,
        },
    );
    app.entries = vec![shown];
    for message in [
        Msg::Library(vec![stale.clone()]),
        Msg::EntryProgress(Box::new(stale)),
    ] {
        app.tx.send(message).unwrap();
        app.pump(&egui::Context::default());
        let row = &app.entries[0];
        assert!(row.started && row.last_started == Some(now));
    }
}

/// Clear translations takes the report on untranslated lines and the editor's
/// undo steps of every game with that pair, and no other pair's.
#[test]
fn clearing_a_pair_drops_its_untranslated_lines_and_undo_steps() {
    let game = std::env::temp_dir().join(format!("rpgt-clear-stale-{}", std::process::id()));
    std::fs::create_dir(&game).unwrap();
    let mut row = entry("Clear fixture", Status::NeedTranslate);
    row.path = game.clone();
    let mut app = App {
        entries: vec![row],
        selected: Some(0),
        // No other test uses this pair.
        source: "Icelandic".into(),
        target: "Welsh".into(),
        ..App::default()
    };
    let cleared = PairKey::new(game.clone(), "Icelandic", "Welsh");
    let other = PairKey::new(game.clone(), "Icelandic", "French");
    for key in [&cleared, &other] {
        app.untranslated.insert(key.clone(), vec!["line".into()]);
        app.editor_undo.insert(key.clone(), Default::default());
    }
    // No library refresh: this game's folder is not a real game.
    app.library_ctl = Some(Ctl::silent());
    app.clear_cache();
    let ctx = egui::Context::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while app.busy() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.pump(&ctx);
    }
    std::fs::remove_dir(game).unwrap();
    assert!(app.error.is_none(), "{:?}", app.error);
    assert!(!app.untranslated.contains_key(&cleared) && !app.editor_undo.contains_key(&cleared));
    assert!(app.untranslated.contains_key(&other) && app.editor_undo.contains_key(&other));
}

/// Sharing is the translation file beside Game.exe: the ⋯ menu has no pack
/// export or import, in either mode.
#[test]
fn the_more_menu_has_no_pack_export_or_import() {
    for copy_mode in [false, true] {
        let mut app = App {
            entries: vec![entry("Menu fixture", Status::NeedTranslate)],
            selected: Some(0),
            ..Default::default()
        };
        app.cfg.insert(
            "translation_mode".into(),
            if copy_mode { "copy" } else { "load_time" }.into(),
        );
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let draw = |app: &mut App, events| {
            ctx.run(egui::RawInput { events, ..screen() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.game_tab(ui));
            })
        };
        let at = text_center(&draw(&mut app, vec![]), "⋯");
        activate_at(at, |events| {
            draw(&mut app, events);
        });
        let text = said(&draw(&mut app, vec![]));
        assert!(
            text.contains("Rebuild working copy…"),
            "the menu is open: {text}"
        );
        assert!(text.contains("Full copy"), "{text}");
        for gone in [
            "translation pack",
            "Export translation",
            "Import translation",
        ] {
            assert!(!text.contains(gone), "{gone} in {text}");
        }
    }
}

#[test]
fn finished_translate_refreshes_only_that_game_without_discover() {
    let dir = std::env::temp_dir().join(format!("rpgt-gui-single-refresh-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (name, title) in [("GameA", "Title A"), ("GameB", "Title B")] {
        let g = dir.join(name);
        std::fs::create_dir_all(g.join("data")).unwrap();
        std::fs::create_dir_all(g.join("js")).unwrap();
        std::fs::write(g.join("js/rmmz_core.js"), "//").unwrap();
        std::fs::write(
            g.join("data/System.json"),
            format!(r#"{{"gameTitle":"{title}","currencyUnit":"G"}}"#),
        )
        .unwrap();
        std::fs::write(
            g.join("data/CommonEvents.json"),
            r#"[null,{"id":1,"name":"CE","list":[{"code":401,"indent":0,"parameters":["Hello world"]},{"code":0,"indent":0,"parameters":[]}]}]"#,
        )
        .unwrap();
    }

    let mut cfg = Settings::default();
    cfg.paths.library_paths = Some(vec![serde_json::json!(dir.to_string_lossy())]);
    let discovered = library::discover(&cfg);
    let entries: Vec<Entry> = discovered.into_iter().map(|(e, _)| e).collect();
    assert_eq!(entries.len(), 2);
    let target_path = entries
        .iter()
        .find(|e| e.name == "GameA")
        .unwrap()
        .path
        .clone();

    let mut app = App {
        cfg,
        entries,
        selected: Some(0),
        ..App::default()
    };

    let before = library::discover_calls_for_root(&dir);
    app.spawn_game(target_path.clone(), JobKind::Translate, |_, _, _| {
        Ok("translated 1 line".into())
    });

    let ctx = egui::Context::default();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        app.pump(&ctx);
        let a_done = app
            .entries
            .iter()
            .find(|e| e.path == target_path)
            .and_then(|e| e.progress.as_ref())
            .is_some_and(|p| p.total > 0);
        if a_done && !app.game_jobs.contains_key(&target_path) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for single-game refresh"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    assert_eq!(
        library::discover_calls_for_root(&dir),
        before,
        "finished Translate must not trigger a full library::discover"
    );
    let other = app.entries.iter().find(|e| e.name == "GameB").unwrap();
    assert!(
        other.progress.is_none(),
        "unrelated game must not be rescanned by a single-game post-job refresh"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn pair_disk_persistent_poller_reuses_one_thread_and_skips_parse_when_mtime_unchanged() {
    let home = crate::test_home::TestHome::new();
    let game_dir = home.path().join("PollerGame");
    std::fs::create_dir_all(game_dir.join("js")).unwrap();
    std::fs::create_dir_all(game_dir.join("data")).unwrap();
    std::fs::write(game_dir.join("js/rmmz_core.js"), "// synthetic").unwrap();
    std::fs::write(game_dir.join("data/System.json"), "{}").unwrap();

    let mut game_entry = entry("PollerGame", Status::NeedTranslate);
    game_entry.path = game_dir.clone();
    let mut app = App {
        entries: vec![game_entry],
        selected: Some(0),
        source: "Japanese".into(),
        target: "English".into(),
        ..App::default()
    };
    let pair = PairKey::new(game_dir.clone(), "Japanese", "English");

    let before = App::pair_disk_parses_for(&game_dir);
    app.refresh_pair_disk_now_for_test(&pair);
    assert_eq!(
        App::pair_disk_poller_spawns(),
        1,
        "pair-disk poller must spawn exactly one persistent thread"
    );
    assert_eq!(
        App::pair_disk_parses_for(&game_dir),
        before + 1,
        "first poll must parse sidecars once"
    );

    for _ in 0..4 {
        app.refresh_pair_disk_now_for_test(&pair);
    }
    assert_eq!(
        App::pair_disk_poller_spawns(),
        1,
        "repeated polls must reuse the single persistent thread"
    );
    assert_eq!(
        App::pair_disk_parses_for(&game_dir),
        before + 1,
        "unchanged sidecar mtimes must skip re-parsing"
    );

    // Modify seen.json so its size/mtime changes: next poll must re-parse.
    let seen_path =
        crate::autofix::seen::SeenList::file_path(&game_dir, "Japanese", "English").unwrap();
    if let Some(parent) = seen_path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&seen_path, r#"{"entries":[]}"#).unwrap();
    app.refresh_pair_disk_now_for_test(&pair);
    assert_eq!(
        App::pair_disk_parses_for(&game_dir),
        before + 2,
        "changing a sidecar file must trigger a fresh parse"
    );
    assert_eq!(App::pair_disk_poller_spawns(), 1);
}
