use super::jobs::refresh_after_translate;
use super::library_panel::row;
use super::*;
use crate::config::Settings;
use crate::library::Status;

fn entry(name: &str, status: Status) -> Entry {
    Entry {
        path: PathBuf::from(format!("/games/{name}")),
        name: name.into(),
        engine: crate::engine::EngineKind::Mz,
        title: name.to_owned(),
        progress: None,
        source: Some("Japanese".into()),
        target: "English".into(),
        supported: true,
        note: String::new(),
        status,
        copy: None,
        is_copy: false,
        started: false,
        last_started: None,
        package_nw: false,
        native_linux: false,
        il2cpp: false,
    }
}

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

fn rows(entries: &[Entry], selected: Option<usize>) -> (egui::Context, Vec<egui::Pos2>) {
    let ctx = egui::Context::default();
    let mut pick = None;
    let out = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 800.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                for (i, e) in entries.iter().enumerate() {
                    row(ui, i, e, selected, &mut pick);
                }
            });
        },
    );
    let mut labels: Vec<egui::Pos2> = out
        .shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Text(t) if entries.iter().any(|e| e.title == t.galley.text()) => {
                Some(t.pos)
            }
            _ => None,
        })
        .collect();
    labels.sort_by(|a, b| a.y.total_cmp(&b.y));
    (ctx, labels)
}

/// Every text egui drew, in one string, for assertions about what a panel says.
fn said(out: &egui::FullOutput) -> String {
    let mut all = String::new();
    for c in &out.shapes {
        if let egui::Shape::Text(t) = &c.shape {
            all.push_str(t.galley.text());
            all.push(' ');
        }
    }
    all
}
/// The vertical line egui painted between the library and the tabs, in x
/// order — the thing the user sees as the divider.
fn divider_xs(out: &egui::FullOutput) -> Vec<i32> {
    let mut xs: Vec<i32> = out
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::LineSegment { points, .. }
                if (points[0].x - points[1].x).abs() < 0.01 && points[0].x > 50.0 =>
            {
                Some(points[0].x as i32)
            }
            _ => None,
        })
        .collect();
    xs.sort();
    xs.dedup();
    xs
}

/// A resizable `SidePanel` takes its width from its content, so a widget that
/// sizes itself from `available_width()` feeds the panel's width back into
/// itself: the panel grew (or shrank) a pixel every repaint, which on screen
/// is the divider sliding right as the mouse moves, because mouse motion is
/// what causes a repaint. Repaint the real panel with the pointer in five
/// places and require the divider to stay put, then drag it and require it to
/// stay where it was dropped.
#[test]
fn the_library_divider_stays_where_the_mouse_left_it() {
    let ctx = egui::Context::default();
    let mut app = App {
        // A long path is the case that used to run away: the field wanted
        // `available_width() - 34` and the button next to it tipped the row over.
        filter: "a long search query".into(),
        entries: vec![
            entry("TranslatedGame — 既訳", Status::Translated),
            entry("Sample Title C — サンプルC", Status::NeedTranslate),
        ],
        ..App::default()
    };

    let repaint = |app: &mut App, events: Vec<egui::Event>| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        let entries = app.entries.clone();
        let selected = app.selected;
        let out = ctx.run(input, |c| {
            egui::SidePanel::left("library")
                .default_width(330.0)
                .show(c, |ui| {
                    let _ = app.library_panel(ui, &entries, selected);
                });
            egui::CentralPanel::default().show(c, |ui| app.game_tab(ui));
        });
        divider_xs(&out)
    };
    let moved = |x: f32, y: f32| vec![egui::Event::PointerMoved(egui::pos2(x, y))];

    let first = repaint(&mut app, moved(10.0, 10.0));
    assert_eq!(first.len(), 1, "one divider, found {first:?}");
    let at = first[0];
    assert!(
        (329..=331).contains(&at),
        "the panel did not open at its default width: {at}"
    );
    for (x, y) in [
        (120.0, 200.0),
        (330.0, 400.0),
        (900.0, 400.0),
        (120.0, 205.0),
        (1270.0, 500.0),
    ] {
        let now = repaint(&mut app, moved(x, y));
        assert_eq!(
            now,
            vec![at],
            "moving the mouse to ({x}, {y}) walked the divider from {at} to {now:?}"
        );
    }

    // Dragging is still allowed — it just has to stay where it is let go.
    let press = |x: f32, pressed: bool| {
        vec![egui::Event::PointerButton {
            pos: egui::pos2(x, 400.0),
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: Default::default(),
        }]
    };
    repaint(&mut app, moved(330.0, 400.0));
    repaint(&mut app, press(330.0, true));
    for x in [350.0, 380.0, 410.0] {
        repaint(&mut app, moved(x, 400.0));
    }
    repaint(&mut app, press(410.0, false));
    let dropped = repaint(&mut app, moved(410.0, 400.0));
    assert!(
        dropped[0] > at + 30,
        "the drag did not resize the panel: {dropped:?}"
    );
    for _ in 0..3 {
        let later = repaint(&mut app, moved(410.0, 400.0));
        assert_eq!(
            later, dropped,
            "the panel crept after the drag was released"
        );
    }
}

/// With no session panel, a session's end is one Activity entry that
/// lists every line Auto fix couldn't translate.
#[test]
fn an_auto_fix_session_ends_with_its_failed_lines_in_activity() {
    crate::activity::with_test_session(|log| {
        let mut app = App {
            entries: vec![entry("Session fixture", Status::NeedTranslate)],
            selected: Some(0),
            ..App::default()
        };
        let path = app.entries[0].path.clone();
        app.auto_fix = Some(AutoFixState {
            session: crate::autofix::Session::preview(path.clone(), 0, 27, 2),
        });
        app.end_auto_fix();
        await_auto_fix(&mut app);
        let rows = log.query(&crate::activity::Filter {
            category: None,
            game: Some(&path),
            text: "Auto fix session ended",
        });
        assert_eq!(rows.len(), 1, "one entry per session");
        let text = rows[0].kind.to_string();
        assert!(
            text.contains("27 fixed · 2 couldn't")
                && text.contains("preview failed 0")
                && text.contains("preview failed 1"),
            "{text}"
        );
        assert_eq!(app.auto_fix_last[&path].couldnt.len(), 2);
    });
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
                "gui::tests::worker_results_refresh_tiles_and_failed_launch_never_starts_a_monitor",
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
        include_bytes!("../../../../tests/fixtures/windows_program.bin"),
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
    let walks = crate::pipeline::scan_memo::walks_on_this_thread();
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
    wait(&mut app, &|app| app.auto_fix.is_some());
    // The game is recorded as running before its watch
    // starts, so Auto fix (on for a translated game) starts with the session
    // and keeps the play-events file for it.
    let events = crate::game_store::copy_path(copy.as_ref(), crate::game_store::EVENTS_FILE);
    assert!(
        app.auto_fix
            .as_ref()
            .is_some_and(|state| state.session.game == game),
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
    wait(&mut app, &|app| app.running.is_empty() && !app.busy());
    assert!(app.watch.is_none() && !app.playing_this());
    assert!(app.auto_fix.is_none() && app.auto_fix_last.contains_key(&game));
    assert_eq!(
        crate::pipeline::scan_memo::walks_on_this_thread(),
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

#[test]
fn library_rows_are_left_aligned_and_clickable_across_their_width() {
    let entries = vec![
        entry("Alpha", Status::Translated),
        entry("Beta", Status::NeedTranslate),
    ];
    let (_, labels) = rows(&entries, None);
    assert_eq!(labels.len(), 2, "one label per row: {labels:?}");
    assert!(
        (labels[0].x - labels[1].x).abs() < 0.5,
        "rows start at different x: {labels:?}"
    );
    // The rows are text only. The game icon used to set the title 50 px
    // from the row's edge, so an empty icon column is still an indentation.
    assert!(
        labels[0].x < 24.0,
        "rows are indented or centred, not left-aligned: {labels:?}"
    );
    let gap = labels[1].y - labels[0].y;
    assert!(
        (36.0..70.0).contains(&gap),
        "rows overlap or drift apart: {labels:?}"
    );

    // Clicking the second row's name selects that game. egui attributes a click
    // by matching the widget under the pointer when the button went down with
    // the one under it when it came up, so both frames have to lay the rows out.
    let (ctx, labels) = rows(&entries, None);
    let target = labels[1];
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 800.0));
    let at = |pressed: bool| egui::RawInput {
        screen_rect: Some(screen),
        events: vec![egui::Event::PointerButton {
            pos: target,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        }],
        ..Default::default()
    };
    let mut press_pick = None;
    let _ = ctx.run(at(true), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            for (i, e) in entries.iter().enumerate() {
                row(ui, i, e, None, &mut press_pick);
            }
        });
    });
    assert_eq!(press_pick, None, "pressing must not select before release");
    let mut pick = None;
    let _ = ctx.run(at(false), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            for (i, e) in entries.iter().enumerate() {
                row(ui, i, e, None, &mut pick);
            }
        });
    });
    assert_eq!(
        pick,
        Some(1),
        "the second row's name must pick the second game"
    );
}

/// The library rows are text only. An icon used to be a filled square
/// with the title's first character in it at the row's left edge, and a game's
/// own picture would have been drawn there too. Neither belongs in a row now.
#[test]
fn a_library_row_paints_no_icon() {
    let entries = [entry("Alpha", Status::NeedTranslate)];
    let ctx = egui::Context::default();
    let mut pick = None;
    let out = ctx.run(screen(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            for (i, e) in entries.iter().enumerate() {
                row(ui, i, e, None, &mut pick);
            }
        });
    });
    let title = out
        .shapes
        .iter()
        .find_map(|c| match &c.shape {
            egui::Shape::Text(t) if t.galley.text() == "Alpha" => Some(t.pos),
            _ => None,
        })
        .expect("the row draws its title");
    let painted: Vec<_> = out
        .shapes
        .iter()
        .filter_map(|c| match &c.shape {
            egui::Shape::Rect(r)
                if r.fill != egui::Color32::TRANSPARENT
                    && (r.rect.width() - r.rect.height()).abs() < 2.0
                    && (24.0..=64.0).contains(&r.rect.width())
                    && r.rect.center().y > title.y - 12.0
                    && r.rect.center().y < title.y + 48.0 =>
            {
                Some(r.rect)
            }
            _ => None,
        })
        .collect();
    assert!(
        painted.is_empty(),
        "a row still paints an icon box: {painted:?}"
    );
    assert!(
        !out.shapes
            .iter()
            .any(|c| matches!(c.shape, egui::Shape::Mesh(_))),
        "a row still draws a game picture"
    );
    let initial = out.shapes.iter().any(|c| match &c.shape {
        egui::Shape::Text(t) => t.galley.text() == "A",
        _ => false,
    });
    assert!(!initial, "a row still paints an icon's initial");
}

fn menu_model(id: &str) -> provider::EndpointModel {
    provider::EndpointModel {
        id: id.into(),
        name: None,
        context_window: None,
    }
}

/// The menu shows what the endpoint serves and what was measured about it; it
/// never shows a name this build invented, and never hides a name somebody chose.
#[test]
fn the_model_menu_shows_the_endpoint_and_marks_what_is_not_on_it() {
    let served = vec![menu_model("zeta-70b"), menu_model("alpha-8b")];
    let verdicts = vec![
        ("alpha-8b".to_string(), Some(false)),
        ("zeta-70b".to_string(), Some(true)),
    ];
    let rows = model_menu("alpha-8b", &served, &verdicts);
    assert_eq!(
        rows.iter().map(|(_, l)| l.as_str()).collect::<Vec<_>>(),
        [
            "alpha-8b · answers directly",
            "zeta-70b · thinks before answering"
        ],
        "sorted, and annotated with the measured verdict rather than a guess"
    );

    // A name the endpoint does not list stays in the menu, marked: the config
    // still names it, and some servers accept names their list omits.
    let rows = model_menu("my-private-model", &served, &[]);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows.last().unwrap().0, "my-private-model");
    assert!(rows
        .last()
        .unwrap()
        .1
        .ends_with("not listed by this endpoint"));

    // Nothing listed yet, and nothing configured, is drawn by the combo's own
    // "nothing listed yet" line — not as a blank menu with no explanation.
    assert!(model_menu("", &[], &[]).is_empty());
}

#[test]
fn router_model_menu_uses_names_and_context_windows_with_the_original_id() {
    let served = [provider::EndpointModel {
        id: "router-id".into(),
        name: Some("Router Display Name".into()),
        context_window: Some(32768),
    }];
    assert_eq!(
        model_menu("", &served, &[]),
        [(
            "router-id".into(),
            "Router Display Name (router-id) · 32,768 tokens".into()
        )]
    );
}

/// A name nobody probed here carries no verdict, which is not the same thing as a
/// verdict of "does not think" — the conflation this line of work started by fixing.
#[test]
fn a_model_never_probed_carries_no_claim() {
    let served: Vec<_> = ["asked-and-told", "asked-and-unknown", "never-asked"]
        .into_iter()
        .map(menu_model)
        .collect();
    let verdicts = vec![
        ("asked-and-told".to_string(), Some(false)),
        ("asked-and-unknown".to_string(), None),
    ];
    let rows = model_menu("", &served, &verdicts);
    let label = |want: &str| rows.iter().find(|(v, _)| v == want).unwrap().1.clone();
    assert_eq!(label("asked-and-told"), "asked-and-told · answers directly");
    assert_eq!(label("asked-and-unknown"), "asked-and-unknown");
    assert_eq!(label("never-asked"), "never-asked");
}

/// The Model row is a menu of what the endpoint serves, not a box to guess in:
/// the pick is visible without opening anything, the list is refreshable, and a
/// name the endpoint does not offer is said out loud instead of waiting for a run
/// to fail on it.
#[test]
fn the_model_row_shows_the_endpoint_and_flags_a_name_it_does_not_offer() {
    let ctx = egui::Context::default();
    let screen = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1400.0, 900.0),
        )),
        ..Default::default()
    };
    let draw = |app: &mut App| {
        let out = ctx.run(screen(), |c| {
            egui::CentralPanel::default().show(c, |ui| app.translator_tab(ui));
        });
        said(&out)
    };

    let mut app = App::default();
    app.read_settings();
    app.translator.tab = translator::SourceTab::External;
    app.translator.connecting = true;
    app.api_url = "http://gw".into();
    app.model = "fast-plain".into();
    app.models = vec![menu_model("fast-plain"), menu_model("slow-thinker")];
    app.models_at = "http://gw".into();
    app.cfg.insert("api_url".into(), "http://gw".into());
    let text = draw(&mut app);
    assert!(
        text.contains("fast-plain"),
        "the configured model must be on screen without opening the menu: {text}"
    );
    assert!(
        text.contains("List models"),
        "the row lost its refresh button: {text}"
    );
    assert!(
        !text.contains("is not among"),
        "a model the endpoint does offer must not be flagged: {text}"
    );

    app.model = "qwen-quality".into();
    let text = draw(&mut app);
    assert!(
        text.contains("is not among"),
        "a name this endpoint does not serve has to be said while it can still be changed: {text}"
    );
}

/// The two ways an unlisted name can go wrong are different failures, so they do
/// not get the same sentence: one is a fallback the tool performs, the other is a
/// name sent verbatim and taken as it comes.
#[test]
fn an_unlisted_default_and_an_unlisted_choice_do_not_read_the_same() {
    let at = "http://gw";
    let chosen = unlisted_model_note("qwen-quality", at);
    assert!(chosen.contains("qwen-quality is not among what http://gw serves"));
    assert!(
        chosen.contains("exactly as written"),
        "a chosen name is sent as typed: {chosen}"
    );
    assert!(
        !chosen.contains("name one it does serve"),
        "nothing swaps a person's model out: {chosen}"
    );

    let dflt = unlisted_model_note(config::DEFAULT_MODEL, at);
    assert!(
        dflt.contains("name one it does serve"),
        "the default falls back: {dflt}"
    );
    assert!(dflt.contains("say so in the log"), "and says so: {dflt}");
}

fn screen() -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        ..Default::default()
    }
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

/// The cached title replaces the original as soon as it exists, at any
/// progress, and the original comes back when there is none (a failed title,
/// or a cleared pair).
#[test]
fn a_cached_title_replaces_the_original_at_any_progress() {
    let mut game = entry("Sample", Status::Translated);
    game.title = "새벽".into();
    game.started = true;
    game.progress = Some(library::Progress {
        total: 8,
        translated: 0,
        title: Some("Early Morning".into()),
        ..Default::default()
    });
    assert_eq!(library_panel::shown_title(&game), "Early Morning");
    game.progress.as_mut().unwrap().translated = 8;
    assert_eq!(library_panel::shown_title(&game), "Early Morning");
    game.progress.as_mut().unwrap().title = None;
    assert_eq!(library_panel::shown_title(&game), "새벽");
    game.progress = None;
    assert_eq!(library_panel::shown_title(&game), "새벽");
    game.title.clear();
    assert_eq!(
        library_panel::shown_title(&game),
        "Sample",
        "folder name last"
    );
}

#[test]
fn a_started_game_shows_its_line_counts() {
    let progress = library::Progress {
        total: 5000,
        translated: 3100,
        ..Default::default()
    };
    assert_eq!(
        library_panel::progress_line(&progress),
        "3,100 / 5,000 lines"
    );
}

#[test]
fn a_light_system_theme_keeps_the_dark_design() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    // Windows with the default light theme reports it on every frame.
    let input = || egui::RawInput {
        system_theme: Some(egui::Theme::Light),
        ..screen()
    };
    let _ = ctx.run(input(), |_| {});
    let _ = ctx.run(input(), |_| {});
    let visuals = ctx.style().visuals.clone();
    assert!(visuals.dark_mode);
    assert_eq!(visuals.text_color(), theme::INK);
    assert_eq!(visuals.window_fill, theme::POPUP_FILL);
}

#[test]
fn bundled_fonts_rasterize_every_tested_script() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let _ = ctx.run(screen(), |ctx| {
        ctx.fonts(|fonts| {
            for font in [
                egui::FontId::proportional(18.0),
                egui::FontId::monospace(18.0),
            ] {
                let replacement =
                    fonts.layout_no_wrap("�".into(), font.clone(), egui::Color32::WHITE);
                let replacement_uv = replacement.rows[0].glyphs[0].uv_rect.min;
                for text in [
                    "Tiếng Việt ă đ ễ ộ Ứ",
                    "Добрый день",
                    "简体中文，欢迎",
                    "繁體中文，歡迎",
                    "日本語の文字 カタカナ",
                    "안녕하세요 한글",
                    "สวัสดี ภาษาไทย",
                    "≋→▾⋯✓✕＋⟳⌕",
                ] {
                    let galley =
                        fonts.layout_no_wrap(text.into(), font.clone(), egui::Color32::WHITE);
                    for glyph in galley
                        .rows
                        .iter()
                        .flat_map(|row| &row.glyphs)
                        .filter(|g| !g.chr.is_whitespace())
                    {
                        assert!(fonts.has_glyph(&font, glyph.chr), "missing {}", glyph.chr);
                        assert!(!glyph.uv_rect.is_nothing(), "blank glyph {}", glyph.chr);
                        assert_ne!(
                            glyph.uv_rect.min, replacement_uv,
                            "replacement used for {}",
                            glyph.chr
                        );
                    }
                }
            }
        });
    });
}

#[test]
fn first_run_is_only_for_an_absent_config_file() {
    let dir = std::env::temp_dir().join(format!("rpgt-first-run-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let config = dir.join("config.json");
    assert!(matches!(
        first_run::initial_step(&config).unwrap(),
        Some(first_run::Step::Language)
    ));
    std::fs::write(&config, "{corrupt").unwrap();
    assert!(first_run::initial_step(&config).unwrap().is_none());
    std::fs::write(&config, "{}").unwrap();
    assert!(first_run::initial_step(&config).unwrap().is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn autosave_writes_only_the_changed_setting() {
    if std::env::var_os("RPGMRT_GUI_AUTOSAVE_SUBPROCESS").is_none() {
        let root = std::env::temp_dir().join(format!("rpgt-gui-autosave-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::autosave_writes_only_the_changed_setting",
            ])
            .env("RPGMRT_GUI_AUTOSAVE_SUBPROCESS", "1")
            .env("RPGMRT_HOME", &root)
            .output()
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        return;
    }
    config::save_config(&Map::from_iter([
        ("future_key".into(), 17.into()),
        ("library_path".into(), "/games/legacy".into()),
    ]))
    .unwrap();
    let mut app = App {
        cfg: config::try_load_config().unwrap(),
        ..Default::default()
    };
    app.read_settings();
    app.entries = vec![entry("Save fixture", Status::NeedTranslate)];
    app.selected = Some(0);
    // Active Translation Monitoring (formerly Measure coverage) lives in
    // Settings → Advanced and still writes `measure_coverage`.
    app.tab = Tab::Settings;
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let tall = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(super::window_state::MIN_SIZE.x, 1500.0),
        )),
        ..Default::default()
    };
    let render =
        |app: &mut App, events| ctx.run(egui::RawInput { events, ..tall() }, |ctx| app.draw(ctx));
    let _ = render(&mut app, vec![]);
    let adv = text_center(&render(&mut app, vec![]), "Advanced");
    activate_at(adv, |events| {
        render(&mut app, events);
    });
    let out = render(&mut app, vec![]);
    // The toggle is the first "Enabled" to the right of its caption.
    let caption = text_center(&out, "Active Translation Monitoring");
    let at = out
        .shapes
        .iter()
        .filter_map(|entry| match &entry.shape {
            egui::Shape::Text(text) if text.galley.text() == "Enabled" => {
                Some(text.pos + text.galley.rect.center().to_vec2())
            }
            _ => None,
        })
        .filter(|at| at.x > caption.x && (at.y - caption.y).abs() < 30.0)
        .min_by(|a, b| a.x.total_cmp(&b.x))
        .expect("the monitoring toggle");
    // Let egui's hover tooltip finish its one-frame sizing pass before clicking.
    let _ = render(&mut app, vec![egui::Event::PointerMoved(at)]);
    let _ = render(&mut app, vec![]);
    activate_at(at, |events| {
        render(&mut app, events);
    });
    assert!(!app.monitor);
    let disk = config::read_object(&config::config_path())
        .unwrap()
        .unwrap();
    assert_eq!(disk, serde_json::json!({
        "future_key": 17, "library_path": "/games/legacy", "measure_coverage": false, "config_version": 4
    }).as_object().unwrap().clone());
    assert_eq!(
        library::library_paths(&app.cfg),
        vec![PathBuf::from("/games/legacy")]
    );
    assert!(app.set_setting(
        "library_paths",
        serde_json::json!(["/games/one", "/games/two"])
    ));
    let disk = config::read_object(&config::config_path())
        .unwrap()
        .unwrap();
    assert!(!disk.contains_key("library_path"));
    assert_eq!(
        disk["library_paths"],
        serde_json::json!(["/games/one", "/games/two"])
    );
    assert_eq!(disk["future_key"], 17);
}

#[test]
fn the_game_page_and_status_bar_show_hosted_privacy_and_estimated_tokens() {
    let mut game = entry("Privacy fixture", Status::NeedTranslate);
    game.progress = Some(library::Progress {
        total: 4,
        tokens: crate::connections::TokenEstimate {
            input: 820,
            output: 41,
        },
        ..Default::default()
    });
    let mut app = App {
        target: game.target.clone(),
        entries: vec![game],
        selected: Some(0),
        ..Default::default()
    };
    app.cfg
        .insert("api_url".into(), "https://api.example.com".into());
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(!text.contains("Text leaves this machine"), "{text}");
    assert!(
        text.contains("Estimated tokens · 820 input · 41 output"),
        "{text}"
    );
    app.cfg.insert(
        config::TRANSLATOR_KEY.into(),
        config::Translator::Managed("gemma-4-12b").setting(),
    );
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(!text.contains("Text leaves this machine"), "{text}");
}

#[test]
fn workbench_fits_the_minimum_viewport_in_every_primary_state() {
    use super::first_run::Step;
    let mut entry = entry("試作タイトル", Status::NeedTranslate);
    entry.progress = Some(library::Progress {
        total: 42,
        ..Default::default()
    });
    let mut app = App {
        entries: vec![entry],
        selected: Some(0),
        ..Default::default()
    };
    app.read_settings();
    let assert_visible = |app: &mut App, labels: &[&str]| {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let _ = ctx.run(screen(), |ctx| app.draw(ctx));
        let out = ctx.run(screen(), |ctx| app.draw(ctx));
        for label in labels {
            let (clip, rect) = out
                .shapes
                .iter()
                .find_map(|shape| {
                    if let egui::Shape::Text(text) = &shape.shape {
                        if text.galley.text().contains(label) {
                            return Some((shape.clip_rect, text.visual_bounding_rect()));
                        }
                    }
                    None
                })
                .unwrap_or_else(|| panic!("{label:?} missing from {}", said(&out)));
            let viewport = screen().screen_rect.unwrap();
            assert!(
                viewport.contains_rect(rect),
                "{label} outside viewport: {rect:?}"
            );
            assert!(
                clip.expand(1.0).contains_rect(rect),
                "{label} clipped: {rect:?} by {clip:?}"
            );
        }
    };

    assert_visible(
        &mut app,
        &[
            "▶ Play",
            "Configure",
            "Auto fix",
            "Screen",
            "Menus",
            "Story",
            "Other",
        ],
    );
    // Playing with Auto fix, and after the session: the unified bar fits cleanly.
    let game = app.entries[0].path.clone();
    app.auto_fix = Some(AutoFixState {
        session: crate::autofix::Session::preview(game.clone(), 12, 9, 1),
    });
    assert_visible(&mut app, &["Auto fix", "Screen", "Menus", "Story", "Other"]);
    app.auto_fix = None;
    app.auto_fix_last.insert(
        game.clone(),
        crate::autofix::Summary {
            skipped: Default::default(),
            fixed: 36,
            couldnt: vec!["preview failed 0".into()],
            left: 0,
            ..Default::default()
        },
    );
    assert_visible(
        &mut app,
        &["0% translated", "Screen", "Menus", "Story", "Other"],
    );
    app.auto_fix_last.clear();
    app.source = "en".into();
    assert_visible(&mut app, &["Play", "This game is already in English."]);
    app.source = "auto".into();
    app.job = Some(JobKind::Translate);
    app.phase = JobKind::Translate;
    app.cancel = Some(Ctl::silent().cancel_trigger());
    assert_visible(
        &mut app,
        &["Stop", "Translating", "Screen", "Menus", "Story", "Other"],
    );
    app.job = None;
    app.entries[0].progress.as_mut().unwrap().translated = 42;
    app.error = Some(("Example error".into(), JobKind::Translate));
    assert_visible(&mut app, &["Play", "Details", "Retry"]);
    app.tab = Tab::Settings;
    assert_visible(
        &mut app,
        &[
            "Changes save automatically",
            "Translation",
            "Games",
            "Game folders",
            "Auto fix for new games",
            "Full copy for new games",
            "Text fitting",
            "Smallest font size",
        ],
    );
    app.tab = Tab::Translator;
    assert_visible(&mut app, &["IN USE", "Local", "External"]);
    app.source = "Japanese".into();
    app.translator.hardware = Some(crate::runtime::Hardware::preview("desktop").into());
    assert_visible(
        &mut app,
        &[
            "Language pair",
            "Japanese",
            "English",
            "RATING",
            "QUALITY",
            "best for this pair",
            "PLaMo 3 Translate 2B",
            "86.0",
            "Index-Translate 9B",
        ],
    );

    app.translator.tab = translator::SourceTab::External;
    app.translator.connecting = true;
    assert_visible(&mut app, &["API key", "List models", "Test and save"]);
    for (step, label) in [
        (Step::Language, "Choose your target language"),
        (Step::Translator, "Choose your translator"),
        (Step::Folders, "Add game folders"),
    ] {
        app.first_run = Some(step);
        assert_visible(&mut app, &[label]);
    }
    app.first_run = None;
    app.apply_system_check(system_items(&[], false));
    assert_visible(
        &mut app,
        &[
            "Missing software",
            "How to install Gamescope",
            "Don't show again",
            "Check again",
            "Close",
        ],
    );
    app.system.guide = Some("proton".into());
    assert_visible(&mut app, &["Install guide", "Open full guide", "Proton"]);
    app.system.guide = None;
    app.system.popup = None;
    app.tab = Tab::Settings;
    if cfg!(target_os = "linux") {
        assert_visible(&mut app, &["Proton isn't installed", "Text fitting"]);
    }
}

fn text_center(out: &egui::FullOutput, label: &str) -> egui::Pos2 {
    out.shapes
        .iter()
        .find_map(|entry| match &entry.shape {
            egui::Shape::Text(text) if text.galley.text() == label => {
                Some(text.pos + text.galley.rect.center().to_vec2())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("{label:?} is missing from {}", said(out)))
}

fn activate_at(at: egui::Pos2, mut frame: impl FnMut(Vec<egui::Event>)) {
    frame(vec![egui::Event::PointerMoved(at)]);
    for pressed in [true, false] {
        frame(vec![egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        }]);
    }
}

#[test]
fn the_working_copy_menu_stays_inside_the_right_edge() {
    let mut app = App {
        entries: vec![entry("Menu fixture", Status::NeedTranslate)],
        selected: Some(0),
        ..Default::default()
    };
    app.read_settings();
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let draw =
        |app: &mut App, events| ctx.run(egui::RawInput { events, ..screen() }, |ctx| app.draw(ctx));
    let at = text_center(&draw(&mut app, vec![]), "⋯");
    activate_at(at, |events| {
        draw(&mut app, events);
    });
    let out = draw(&mut app, vec![]);
    for label in [
        "Open working copy",
        "Open original folder",
        "Rebuild working copy…",
    ] {
        assert!(screen()
            .screen_rect
            .unwrap()
            .contains(text_center(&out, label)));
    }
    assert!(
        text_center(&out, "Open original folder").y > text_center(&out, "Open working copy").y,
        "Open original folder should sit below Open working copy"
    );
    let shown = said(&out);
    assert!(!shown.contains("View coverage report"), "{shown}");
    assert!(!shown.contains("Stop game"), "{shown}");
}

#[test]
fn expanded_settings_controls_fit_the_minimum_viewport() {
    let mut app = App {
        tab: Tab::Settings,
        ..Default::default()
    };
    app.read_settings();
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let tall_min = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(super::window_state::MIN_SIZE.x, 1500.0),
        )),
        ..Default::default()
    };
    let draw = |app: &mut App, events| {
        ctx.run(
            egui::RawInput {
                events,
                ..tall_min()
            },
            |ctx| app.draw(ctx),
        )
    };
    let at = text_center(&draw(&mut app, vec![]), "Advanced");
    activate_at(at, |events| {
        draw(&mut app, events);
    });
    let mut out = draw(&mut app, vec![]);
    for _ in 0..12 {
        out = draw(&mut app, vec![]);
    }
    for label in [
        "Translation",
        "Games",
        "Playing",
        "Activity and storage",
        "System check",
        "Active Translation Monitoring",
        "Request logging",
        "Gamescope",
        "Resolution",
        "Frame rate",
    ] {
        let at = text_center(&out, label);
        let visible = out.shapes.iter().any(|shape| {
            matches!(&shape.shape,
            egui::Shape::Text(text) if text.galley.text() == label && shape.clip_rect.contains(at))
        });
        assert!(visible, "{label} clipped at {at:?}");
        assert!(
            at.x < super::window_state::MIN_SIZE.x,
            "{label} overflowed minimum width at {at:?}"
        );
    }
    for removed in [
        "Batch size",
        "Reasoning",
        "Parallel requests",
        "Temperature",
        "Timeout (seconds)",
    ] {
        assert!(
            !out.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == removed)
            }),
            "{removed} should be absent"
        );
    }
}

#[test]
fn settings_open_gpu_menus_and_explain_the_disabled_game_picker() {
    let mut app = App {
        tab: Tab::Settings,
        ..Default::default()
    };
    app.read_settings();
    let hardware = crate::runtime::Hardware::preview("desktop");
    let gpu_label = hardware.gpus[0].choice_label();
    app.set_detected_hardware(hardware.into());

    let draw = |app: &mut App, ctx: &egui::Context, time, events| {
        ctx.run(
            egui::RawInput {
                time: Some(time),
                events,
                ..screen()
            },
            |ctx| app.draw(ctx),
        )
    };
    app.tab = Tab::Translator;
    let translation = egui::Context::default();
    theme::install(&translation);
    let out = draw(&mut app, &translation, 0.0, vec![]);
    let combo = text_center(&out, "Automatic (recommended)");
    activate_at(combo, |events| {
        draw(&mut app, &translation, 0.1, events);
    });
    let labels = said(&draw(&mut app, &translation, 0.2, vec![]));
    assert!(
        labels.contains(&gpu_label) && labels.contains("CPU only"),
        "{labels}"
    );

    app.tab = Tab::Settings;
    let game = egui::Context::default();
    theme::install(&game);
    let out = draw(&mut app, &game, 0.0, vec![]);
    let combo = text_center(&out, "Automatic");
    if cfg!(target_os = "linux") {
        activate_at(combo, |events| {
            draw(&mut app, &game, 0.1, events);
        });
        let labels = said(&draw(&mut app, &game, 0.2, vec![]));
        assert!(labels.contains(&gpu_label), "{labels}");
        app.set_detected_hardware(crate::runtime::Hardware::preview("cpu").into());
    }
    let disabled = egui::Context::default();
    theme::install(&disabled);
    let out = draw(&mut app, &disabled, 0.0, vec![]);
    let combo = text_center(&out, "Automatic");
    draw(
        &mut app,
        &disabled,
        0.1,
        vec![egui::Event::PointerMoved(combo)],
    );
    let labels = said(&draw(&mut app, &disabled, 2.0, vec![]));
    let reason = if cfg!(target_os = "windows") {
        "Choose a GPU for the game in Windows Graphics settings"
    } else {
        "No GPU could be identified"
    };
    assert!(labels.contains(reason), "{labels}");
}

#[test]
fn floating_surfaces_are_opaque_on_their_first_painted_frame() {
    fn has_opaque_popup(shape: &egui::Shape) -> bool {
        match shape {
            egui::Shape::Rect(rect) => {
                rect.fill == theme::POPUP_FILL && rect.fill.a() == 255 && rect.stroke.width > 0.0
            }
            egui::Shape::Vec(shapes) => shapes.iter().any(has_opaque_popup),
            _ => false,
        }
    }

    for surface in ["menu", "tooltip", "modal"] {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let mut checked = false;
        for frame in 0..5 {
            let output = ctx.run(
                egui::RawInput {
                    time: Some(f64::from(frame) / 1000.0),
                    ..screen()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| match surface {
                        "menu" => popup_menu(ui, egui::Button::new("Menu"), true, 284.0, |ui| {
                            ui.label("Floating content");
                        }),
                        "tooltip" => egui::show_tooltip_at(
                            ctx,
                            ui.layer_id(),
                            egui::Id::new(surface),
                            egui::pos2(200.0, 200.0),
                            |ui| {
                                ui.label("Floating content");
                            },
                        ),
                        _ => {
                            egui::Modal::new(egui::Id::new(surface))
                                .show(ctx, |ui| ui.label("Floating content"));
                        }
                    });
                },
            );
            if said(&output).contains("Floating content") {
                assert!(
                    output
                        .shapes
                        .iter()
                        .any(|shape| has_opaque_popup(&shape.shape)),
                    "{surface} painted content without an opaque fill and border"
                );
                checked = true;
                break;
            }
        }
        assert!(checked, "{surface} did not paint");
    }
}

#[test]
fn translation_estimate_waits_for_progress_and_expires_during_a_stall() {
    use std::time::{Duration, Instant};
    let mut progress = progress::RunProgress::default();
    let start = Instant::now();
    let mut snapshot = pipeline::Snapshot {
        stage: "scanning".into(),
        total: 40,
        pending: 1200,
        ..Default::default()
    };
    progress.observe(start, &snapshot);
    assert_eq!(progress.estimate(start, &snapshot), None);
    snapshot.stage = "batch 1/40".into();
    progress.observe(start, &snapshot);
    for (seconds, batches) in [(5, 1), (10, 2), (15, 3), (30, 4)] {
        let now = start + Duration::from_secs(seconds);
        snapshot.done = batches;
        snapshot.translated = 30 * batches;
        snapshot.processed = 30 * batches;
        progress.observe(now, &snapshot);
        if seconds < 20 {
            assert_eq!(progress.estimate(now, &snapshot), None);
        }
    }
    assert_eq!(
        progress.estimate(start + Duration::from_secs(30), &snapshot),
        Some(progress::Estimate {
            lines_per_minute: 240
        })
    );
    assert_eq!(
        progress.estimate(start + Duration::from_secs(120), &snapshot),
        None
    );
    snapshot.stage = "writing data".into();
    progress.observe(start + Duration::from_secs(121), &snapshot);
    assert_eq!(
        progress.estimate(start + Duration::from_secs(121), &snapshot),
        None
    );
}

#[test]
fn the_lookahead_progress_line_keeps_the_estimate_and_shows_as_written() {
    let snapshot = pipeline::Snapshot {
        stage: format!("{} 340 / 1,200", pipeline::LOOKAHEAD_STAGE),
        total: 40,
        done: 30,
        ..Default::default()
    };
    assert!(progress::is_batch(&snapshot));
    assert!(progress::is_lookahead(&snapshot));
    let batch = pipeline::Snapshot {
        stage: "batch 3/40".into(),
        ..snapshot.clone()
    };
    assert!(progress::is_batch(&batch) && !progress::is_lookahead(&batch));
}

#[test]
fn status_dot_uses_warning_ready_and_error_colours() {
    let mut app = App::default();
    assert_eq!(app.status_color(), theme::WARN);
    app.cfg
        .insert("api_url".into(), "http://127.0.0.1:8080".into());
    assert_eq!(app.status_color(), theme::ACCENT);
    app.job = Some(JobKind::Translate);
    assert_eq!(app.status_color(), theme::WARN);
    app.error = Some(("test failure".into(), JobKind::Translate));
    assert_eq!(app.status_color(), theme::ERROR);
}

#[test]
fn game_counts_are_grouped_and_library_heading_starts_at_the_left_edge() {
    assert_eq!(format_count(9), "9");
    assert_eq!(format_count(1_000), "1,000");
    assert_eq!(format_count(76_543_210), "76,543,210");
    let mut row = entry("Count fixture", Status::NeedTranslate);
    row.progress = Some(library::Progress {
        total: 2_190,
        translated: 443,
        ..Default::default()
    });
    let mut app = App {
        entries: vec![row],
        selected: Some(0),
        ..Default::default()
    };
    app.read_settings();
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let output = ctx.run(screen(), |ctx| app.draw(ctx));
    let text = said(&output);
    assert!(
        text.contains("RPG Maker MZ · Count fixture") && text.contains("443 / 2,190"),
        "{text}"
    );
    assert!(
        !output.shapes.iter().any(|shape| matches!(
            &shape.shape,
            egui::Shape::Text(label) if label.galley.text() == "Library" && label.pos.y > 50.0
        )),
        "Library heading row should be removed"
    );
    assert!(
        !output.shapes.iter().any(|shape| matches!(
            &shape.shape,
            egui::Shape::Text(label) if label.galley.text() == "＋"
        )),
        "Library + button should be removed"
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
fn game_page_shows_no_hint_line_in_any_state() {
    const HINTS: &[&str] = &[
        "Play first.",
        "Play runs the translated working copy.",
        "choose Translate to continue",
        "Translate does the text in the game's files.",
        "Turn on Auto fix to translate",
        "Preparing the game for its first start.",
        "script literals left unchanged",
        "Choose the game's source language above.",
    ];
    let check = |label: &str, app: &mut App| {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let page = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
        for hint in HINTS {
            assert!(
                !page.contains(hint),
                "{label} unexpectedly showed hint {hint:?} in:\n{page}"
            );
        }
    };
    let make_app = |item: Entry| {
        let mut app = App {
            entries: vec![item],
            selected: Some(0),
            ..App::default()
        };
        app.cfg
            .insert(config::TRANSLATOR_KEY.into(), "endpoint".into());
        app.read_settings();
        app
    };

    // Untranslated (with refused script literals and missing source scan).
    let mut untranslated = entry("Untranslated game", Status::NeedTranslate);
    untranslated.progress = Some(library::Progress {
        total: 100,
        translated: 0,
        refused: 4,
        ..Default::default()
    });
    let mut app = make_app(untranslated);
    app.scan = Some(ScanInfo {
        source: None,
        target: "English".into(),
        path: app.entries[0].path.clone(),
        unique: 100,
        pending: 100,
        refused: 4,
        ..Default::default()
    });
    check("untranslated", &mut app);

    // Translated (partial and complete).
    for (name, translated) in [("translated-partial", 50), ("translated-complete", 100)] {
        let mut game = entry("Translated game", Status::Translated);
        game.started = true;
        game.source = Some("japanese".into());
        game.target = "English".into();
        game.progress = Some(library::Progress {
            total: 100,
            translated,
            ..Default::default()
        });
        let mut app = make_app(game);
        check(name, &mut app);
    }

    // Translating.
    let mut translating = entry("Translating game", Status::NeedTranslate);
    translating.progress = Some(library::Progress {
        total: 100,
        translated: 20,
        ..Default::default()
    });
    let mut app = make_app(translating);
    app.job = Some(JobKind::Translate);
    app.phase = JobKind::Translate;
    check("translating", &mut app);

    // Unity (Mono and IL2CPP).
    let mut unity = entry("Unity game", Status::NeedTranslate);
    unity.engine = crate::engine::EngineKind::Unity;
    unity.progress = None;
    let mut app = make_app(unity);
    check("unity-mono", &mut app);

    let mut il2cpp = entry("Unity IL2CPP game", Status::NeedTranslate);
    il2cpp.engine = crate::engine::EngineKind::Unity;
    il2cpp.il2cpp = true;
    il2cpp.progress = None;
    let mut app = make_app(il2cpp);
    app.cfg
        .insert(crate::engine::unity::IL2CPP_KEY.into(), true.into());
    app.read_settings();
    check("unity-il2cpp", &mut app);
}

#[test]
fn old_config_keeps_warn_visible_diagnostics_key() {
    let raw = serde_json::json!({
        "config_version": 4,
        "warn_visible_diagnostics": false
    });
    let cfg: Settings = serde_json::from_value(raw).unwrap();
    assert_eq!(cfg.diagnostics.warn_visible_diagnostics, Some(false));
    let roundtrip = serde_json::to_value(&cfg).unwrap();
    assert_eq!(roundtrip["warn_visible_diagnostics"], false);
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

#[test]
fn disabled_controls_go_through_the_reason_helpers() {
    fn audit(dir: &Path, helper: &Path) {
        for item in std::fs::read_dir(dir).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                audit(&path, helper);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let raw = std::fs::read_to_string(&path).unwrap();
                let compact: String = raw.chars().filter(|ch| !ch.is_whitespace()).collect();
                for name in [
                    "add_enabled",
                    "add_enabled_ui",
                    "set_enabled",
                    "disable",
                    "interactive",
                ] {
                    // Build the forbidden call spelling so this audit also scans itself.
                    let allowed = usize::from(
                        path == helper && matches!(name, "add_enabled" | "add_enabled_ui"),
                    );
                    assert_eq!(
                        compact.matches(&format!("{name}(")).count(),
                        allowed,
                        "use the disabled reason helper in {}",
                        path.display()
                    );
                }
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/gui");
    audit(&root, &root.join("widgets.rs"));
}

#[test]
fn control_tooltips_explain_mouse_hover_and_touch_hold() {
    const REASON: &str = "Nothing to undo.";
    const ACTION: &str = "Runs the translated working copy.";
    let draw = |ctx: &egui::Context, time, events| {
        ctx.run(
            egui::RawInput {
                time: Some(time),
                events,
                ..screen()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let response = available(ui, Some(REASON), egui::Button::new("Undo fixture"));
                    assert!(!response.enabled());
                    assert!(!response.clicked());
                    let play = ui.button("Play fixture");
                    assert!(play.enabled());
                    super::widgets::explain_control(play, ACTION);
                });
            },
        )
    };
    let mouse = egui::Context::default();
    let point = text_center(&draw(&mouse, 0.0, vec![]), "Undo fixture");
    draw(&mouse, 0.1, vec![egui::Event::PointerMoved(point)]);
    assert!(said(&draw(&mouse, 2.0, vec![])).contains(REASON));

    for (label, explanation) in [("Undo fixture", REASON), ("Play fixture", ACTION)] {
        let touch = egui::Context::default();
        let point = text_center(&draw(&touch, 0.0, vec![]), label);
        let press = vec![
            egui::Event::PointerMoved(point),
            egui::Event::PointerButton {
                pos: point,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Touch {
                device_id: egui::TouchDeviceId(1),
                id: egui::TouchId(1),
                phase: egui::TouchPhase::Start,
                pos: point,
                force: None,
            },
        ];
        assert!(!said(&draw(&touch, 0.1, press)).contains(explanation));
        draw(&touch, 1.0, vec![]);
        assert!(said(&draw(&touch, 2.0, vec![])).contains(explanation));
    }
}

/// The outer reason reaches a control nested in a disabled group, whether the
/// control has no reason of its own or a different one, by mouse and by touch.
#[test]
fn nested_disabled_controls_explain_themselves() {
    const GROUP: &str = "Wait for Improve to finish.";
    const OWN: &str = "Nothing to undo.";
    let draw = |ctx: &egui::Context, time, events| {
        ctx.run(
            egui::RawInput {
                time: Some(time),
                events,
                ..screen()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    available_ui(ui, Some(GROUP), |ui| {
                        assert!(!ui.button("Plain fixture").enabled());
                        assert!(!available(ui, None, egui::Button::new("Ready fixture")).enabled());
                        assert!(
                            !available(ui, Some(OWN), egui::Button::new("Own fixture")).enabled()
                        );
                    });
                });
            },
        )
    };
    for (label, reason) in [
        ("Plain fixture", GROUP),
        ("Ready fixture", GROUP),
        ("Own fixture", OWN),
    ] {
        let mouse = egui::Context::default();
        let point = text_center(&draw(&mouse, 0.0, vec![]), label);
        draw(&mouse, 0.1, vec![egui::Event::PointerMoved(point)]);
        draw(&mouse, 1.0, vec![]);
        let text = said(&draw(&mouse, 2.0, vec![]));
        assert!(text.contains(reason), "mouse over {label}: {text}");

        let touch = egui::Context::default();
        let point = text_center(&draw(&touch, 0.0, vec![]), label);
        let press = vec![
            egui::Event::PointerMoved(point),
            egui::Event::PointerButton {
                pos: point,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::Touch {
                device_id: egui::TouchDeviceId(1),
                id: egui::TouchId(1),
                phase: egui::TouchPhase::Start,
                pos: point,
                force: None,
            },
        ];
        draw(&touch, 0.1, press);
        draw(&touch, 1.0, vec![]);
        let text = said(&draw(&touch, 2.0, vec![]));
        assert!(text.contains(reason), "touch on {label}: {text}");
    }
}

/// Work on one game uses that game's mode, not the selected game's.
#[test]
fn ending_auto_fix_keeps_its_own_games_mode_when_another_is_selected() {
    use crate::game_mode::GameMode;
    let root = std::env::temp_dir().join(format!("rpgt-own-mode-{}", std::process::id()));
    let mut app = App::default();
    for (name, mode) in [
        ("Playing", GameMode::GameCopy),
        ("Selected", GameMode::ScreenOnly),
    ] {
        let mut game = entry(name, Status::NeedTranslate);
        game.path = root.join(name);
        std::fs::create_dir_all(&game.path).unwrap();
        crate::game_mode::record_fixture(&mut app.cfg, &game.path, mode);
        app.entries.push(game);
    }
    app.selected = Some(1);
    let playing = app.entries[0].path.clone();
    app.auto_fix = Some(AutoFixState {
        session: crate::autofix::Session::preview(playing.clone(), 0, 3, 0),
    });
    // No library refresh: this game's folder is not a real game.
    app.library_ctl = Some(Ctl::silent());
    app.end_auto_fix();
    await_auto_fix(&mut app);
    assert_eq!(
        app.pending_injections[&playing]
            .cfg
            .playing
            .translation_mode,
        Some(GameMode::GameCopy)
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// A switch that can't start goes back to the exact mode before it.
#[test]
fn a_failed_switch_keeps_translate_on_screen_only() {
    use crate::game_mode::{recorded, GameMode};
    if std::env::var_os("RPGMRT_GUI_FAILED_SWITCH").is_none() {
        let root =
            std::env::temp_dir().join(format!("rpgt-gui-failed-switch-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::a_failed_switch_keeps_translate_on_screen_only",
            ])
            .env("RPGMRT_GUI_FAILED_SWITCH", "1")
            .env("RPGMRT_HOME", &root)
            .output()
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        return;
    }
    config::ensure_dirs().unwrap();
    let path = config::app_dir().join("Switch fixture");
    std::fs::create_dir(&path).unwrap();
    let mut game = entry("Switch fixture", Status::NeedTranslate);
    game.path = path.clone();
    let mut app = App {
        entries: vec![game],
        selected: Some(0),
        ..App::default()
    };
    assert!(app.save_mode(&path, GameMode::ScreenOnly));
    // Other work is running, so the switch job can't start.
    app.job = Some(JobKind::Probe);
    app.start_switch(path.clone(), true, true);
    assert!(app.switching.is_empty() && app.game_jobs.is_empty());
    assert_eq!(recorded(&app.cfg, &path), Some(GameMode::ScreenOnly));
}

/// "Play once to make a working copy first" looks for the copy in the game's
/// own target language, not the default one.
#[test]
fn continue_looks_for_the_copy_of_the_games_own_target() {
    use super::game_page::Action;
    let app = App {
        entries: vec![entry("Own target fixture", Status::NeedTranslate)],
        selected: Some(0),
        target: "French".into(),
        ..App::default()
    };
    let copy = workdir::copy_path_for(&app.entries[0].path, "French");
    std::fs::create_dir_all(&copy).unwrap();
    let ready = app.action_available(Action::Continue);
    std::fs::remove_dir_all(&copy).unwrap();
    assert!(ready);
    assert!(!app.action_available(Action::Continue));
}

/// Retry after a failed download fetches that model, not the selected one, and
/// a retry that needs every game idle doesn't start beside another game's job.
#[test]
fn retry_repeats_the_failed_download_and_waits_for_other_games() {
    let failed = crate::runtime::catalogue_model("plamo-3-translate-0-8b").unwrap();
    let mut app = App::default();
    app.translator.hardware = Some(crate::runtime::Hardware::preview("desktop").into());
    app.translator.download = Some(failed);
    app.job = Some(JobKind::Download);
    app.tx
        .send(Msg::Done(JobKind::Download, Err("connection lost".into())))
        .unwrap();
    app.pump(&egui::Context::default());
    // The licence question comes before any download: it names the model.
    app.retry(JobKind::Download);
    assert_eq!(
        app.licence_prompt.map(|request| request.model.id.as_str()),
        Some(failed.id.as_str())
    );

    let (_tx, messages) = channel();
    app.game_jobs.insert(
        PathBuf::from("/games/Other"),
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
    app.translator.last_speed = Some(12);
    app.retry(JobKind::AddModel);
    assert_eq!(app.translator.last_speed, Some(12), "the session was reset");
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

/// The default target is also the selected game's until it has its own pair,
/// so Settings waits for that game and says why.
#[test]
fn settings_keeps_a_busy_games_target() {
    let mut app = App {
        tab: Tab::Settings,
        entries: vec![entry("Busy fixture", Status::NeedTranslate)],
        selected: Some(0),
        ..App::default()
    };
    let path = app.entries[0].path.clone();
    let reason = "Wait for the current operation to finish.";
    let hover = |app: &mut App| {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let draw = |app: &mut App, time, events| {
            ctx.run(
                egui::RawInput {
                    time: Some(time),
                    events,
                    ..screen()
                },
                |ctx| app.draw(ctx),
            )
        };
        let at = text_center(&draw(app, 0.0, vec![]), "English");
        draw(app, 0.1, vec![egui::Event::PointerMoved(at)]);
        said(&draw(app, 2.0, vec![]))
    };
    assert!(!hover(&mut app).contains(reason));
    app.copy_work
        .insert(path.clone(), std::thread::spawn(|| ()));
    assert!(hover(&mut app).contains(reason));
    // A game with its own pair doesn't follow the default.
    app.pairs.insert(path, ("Japanese".into(), "French".into()));
    assert!(!hover(&mut app).contains(reason));
}

/// A connection test that fails keeps the typed key, and saving clears it.
#[test]
fn a_failed_connection_test_keeps_the_typed_key() {
    let mut app = App::default();
    app.translator.connecting = true;
    app.translator.draft_name = "Closed port".into();
    app.api_url = "http://127.0.0.1:9".into();
    app.api_key = "typed".into();
    app.test_and_save();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while app.busy() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
        app.pump(&egui::Context::default());
    }
    assert!(matches!(&app.error, Some((_, JobKind::Probe))));
    assert_eq!(app.api_key, "typed");
    app.tx.send(Msg::ConnectionSaved(Map::new())).unwrap();
    app.pump(&egui::Context::default());
    assert!(app.api_key.is_empty());
}

mod live_translation {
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
        })).unwrap();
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
            translate_drafts_with_session(&game, &mut cfg, None, false, &mut log, &ctl, None)
                .unwrap();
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
                log.contains("  Playing: entered map 3, 1 untranslated line on screen; 4 batches moved forward"),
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
        })).unwrap();
        let game = Game::detect(folder.to_str().unwrap()).unwrap();
        let mut log = |line: &str| println!("{line}");
        let mut ctl = Ctl::silent();
        prepare_for_play(&game, &cfg, Some("Japanese"), false, false, &ctl, &mut log).unwrap();
        enable_live_translation(&game, &cfg, &mut ctl, &mut log).unwrap();
        assert_eq!(fs::read(&events).unwrap(), b"", "the session starts empty");
        let stats =
            translate_drafts_with_session(&game, &mut cfg, None, false, &mut log, &ctl, None)
                .unwrap();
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
}

/// Translated holds started games (latest first) and complete ones;
/// a game partly covered by other games' shared lines stays under Not
/// translated. Rows show the translated title and a started game's counts.
#[test]
fn translated_lists_started_games_latest_first() {
    let at = |seconds| Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds));
    let progress = |translated, title: Option<&str>| {
        Some(library::Progress {
            total: 10,
            translated,
            title: title.map(str::to_owned),
            ..Default::default()
        })
    };
    let mut older = entry("Older", Status::Translated);
    (older.started, older.last_started, older.progress) = (true, at(100), progress(5, None));
    let mut newer = entry("Newer", Status::Translated);
    (newer.started, newer.last_started, newer.progress) =
        (true, at(200), progress(0, Some("Newer Title")));
    let mut whole = entry("Whole", Status::NeedTranslate);
    whole.progress = progress(10, None);
    let mut shared = entry("Shared", Status::NeedTranslate);
    shared.progress = progress(3, None);
    let mut app = App {
        entries: vec![older, newer, whole, shared],
        ..Default::default()
    };
    app.read_settings();
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let _ = ctx.run(screen(), |ctx| app.draw(ctx));
    let out = ctx.run(screen(), |ctx| app.draw(ctx));
    let text = said(&out);
    for label in ["Translated 3", "Not translated 1", "5 / 10 lines", "✓ 100%"] {
        assert!(text.contains(label), "{label:?} missing from {text}");
    }
    assert!(
        !text.contains("In progress") && !text.contains("IN PROGRESS"),
        "{text}"
    );
    let y = |label| text_center(&out, label).y;
    assert!(
        y("Newer Title") < y("Older"),
        "latest started first: {text}"
    );
    assert!(y("Older") < y("Whole"), "never-started complete game last");
    assert!(
        y("Whole") < y("Shared"),
        "shared partial coverage stays below"
    );
    assert!(y("NOT TRANSLATED  1") < y("Shared"));
}

fn system_items(protons: &[&str], gamescope: bool) -> Vec<crate::requirements::Item> {
    use crate::requirements::{evaluate, Facts};
    evaluate(&Facts {
        protons: Some(protons.iter().map(|name| (*name).to_owned()).collect()),
        gamescope: Some(gamescope),
        vc_runtime: None,
        gpu_backends: None,
        free_space: Ok(100 << 30),
    })
}

#[test]
fn no_proton_disables_play_for_windows_builds_only() {
    use super::game_page::Action;
    let mut app = App {
        entries: vec![
            entry("Windows build", Status::NeedTranslate),
            entry("Native build", Status::NeedTranslate),
        ],
        selected: Some(0),
        ..App::default()
    };
    app.read_settings();
    app.system.items = system_items(&[], true);
    let system = &app.system.proton_needed;
    system
        .borrow_mut()
        .insert(PathBuf::from("/games/Windows build"), true);
    system
        .borrow_mut()
        .insert(PathBuf::from("/games/Native build"), false);
    assert!(!app.action_available(Action::Play), "Play stayed enabled");
    assert_eq!(
        app.proton_reason(&PathBuf::from("/games/Windows build")),
        Some(crate::requirements::NO_PROTON)
    );
    assert!(app.action_available(Action::Translate));
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(text.contains("Proton isn't installed"), "{text}");
    assert!(!text.contains("Translate still works"), "{text}");
    assert!(text.contains("How to install Proton"), "{text}");
    assert!(!text.contains("--proton"), "{text}");

    app.selected = Some(1);
    assert!(app.action_available(Action::Play), "a native build plays");
    app.selected = Some(0);
    app.system.items = system_items(&["Proton 10.0"], true);
    assert!(app.action_available(Action::Play));
}

#[test]
fn missing_gamescope_disables_the_toggle_and_launch_falls_back_once() {
    let mut app = App {
        tab: Tab::Settings,
        gamescope: true,
        ..App::default()
    };
    app.read_settings();
    app.gamescope = true;
    // Before a check has run nothing is assumed missing.
    assert_eq!(app.gamescope_installed(), cfg!(target_os = "linux"));
    app.system.items = system_items(&["Proton 10.0"], false);
    assert!(!app.gamescope_installed());
    assert!(!app.gamescope_for_launch(), "launches without gamescope");
    assert_eq!(app.system.gamescope_notice, Some(true));
    app.system.gamescope_notice = Some(false);
    assert!(!app.gamescope_for_launch());
    assert_eq!(
        app.system.gamescope_notice,
        Some(false),
        "the notice shows once per session"
    );
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    if cfg!(target_os = "linux") {
        assert!(text.contains(crate::requirements::NO_GAMESCOPE), "{text}");
    }

    app.system.items = system_items(&["Proton 10.0"], true);
    assert_eq!(app.gamescope_for_launch(), cfg!(target_os = "linux"));
}

#[test]
fn the_system_popup_opens_for_a_new_missing_set_and_lists_what_it_affects() {
    let mut app = App::default();
    app.read_settings();
    app.apply_system_check(system_items(&[], false));
    let popup = app
        .system
        .popup
        .clone()
        .expect("missing Proton opens the popup");
    assert_eq!(popup.len(), 2, "Proton and the optional gamescope");
    let ctx = egui::Context::default();
    theme::install(&ctx);
    // A modal appears from the second frame.
    let _ = ctx.run(screen(), |ctx| app.draw(ctx));
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    for label in [
        "Missing software",
        "Proton isn't installed",
        "How to install Proton",
        "Don't show again",
        "Check again",
    ] {
        assert!(text.contains(label), "{label:?} missing from {text}");
    }

    // A set the user already dismissed stays closed.
    app.cfg.insert(
        crate::requirements::SEEN_KEY.into(),
        serde_json::json!(["proton"]),
    );
    app.apply_system_check(system_items(&[], false));
    assert!(app.system.popup.is_none());
    // A new problem is a new set; the first-run wizard still comes first.
    app.cfg.remove(crate::requirements::SEEN_KEY);
    app.apply_system_check(system_items(&[], true));
    assert!(app.system.popup.is_some());
    app.first_run = Some(super::first_run::Step::Language);
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(!text.contains("Missing software"));
}

#[test]
fn dismissing_the_system_popup_remembers_the_set_and_dont_show_again() {
    if std::env::var_os("RPGMRT_GUI_SYSTEM_SUBPROCESS").is_none() {
        let root = std::env::temp_dir().join(format!("rpgt-gui-system-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::dismissing_the_system_popup_remembers_the_set_and_dont_show_again",
            ])
            .env("RPGMRT_GUI_SYSTEM_SUBPROCESS", "1")
            .env("RPGMRT_HOME", &root)
            .output()
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        return;
    }
    let mut app = App::default();
    app.read_settings();
    app.apply_system_check(system_items(&[], false));
    assert!(app.system.popup.is_some());
    app.dismiss_system_popup();
    let disk = config::read_object(&config::config_path())
        .unwrap()
        .unwrap();
    assert_eq!(
        disk[crate::requirements::SEEN_KEY],
        serde_json::json!(["proton"])
    );
    app.apply_system_check(system_items(&[], false));
    assert!(app.system.popup.is_none(), "the same set never repeats");

    // Fixed, then broken again: shown again.
    app.apply_system_check(system_items(&["Proton 10.0"], false));
    app.apply_system_check(system_items(&[], false));
    assert!(app.system.popup.is_some());
    app.system.suppress = true;
    app.dismiss_system_popup();
    let disk = config::read_object(&config::config_path())
        .unwrap()
        .unwrap();
    assert_eq!(disk[crate::requirements::POPUP_KEY], false);
    app.apply_system_check(system_items(&[], true));
    assert!(app.system.popup.is_none(), "Don't show again");
}

#[test]
fn choosing_a_model_while_translating_switches_the_running_job() {
    if std::env::var_os("RPGMRT_GUI_SWITCH_SUBPROCESS").is_none() {
        let root = std::env::temp_dir().join(format!("rpgt-gui-switch-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::choosing_a_model_while_translating_switches_the_running_job",
            ])
            .env("RPGMRT_GUI_SWITCH_SUBPROCESS", "1")
            .env("RPGMRT_HOME", &root)
            .output()
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        return;
    }
    let first = entry("First fixture", Status::NeedTranslate);
    let mut app = App {
        entries: vec![first.clone()],
        selected: Some(0),
        ..App::default()
    };
    app.cfg.insert(
        config::TRANSLATOR_KEY.into(),
        config::Translator::Managed("index-translate-2b").setting(),
    );
    // One model: the strip says so, and there is no Improve model row.
    app.tab = Tab::Translator;
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(!text.contains("IMPROVE MODEL"), "{text}");

    let (finish, finished) = channel();
    app.spawn_game(first.path.clone(), JobKind::Translate, move |_, _, _| {
        finished.recv().map_err(|error| error.to_string())?;
        Ok("translated".into())
    });
    // Translate blocks other work, but never a model switch.
    assert!(app.busy_reason().is_some());
    assert_eq!(app.switch_reason(), None);
    let nine = crate::runtime::catalogue_model("index-translate-9b").unwrap();
    assert!(app.select_managed(nine));
    assert_eq!(
        config::translator(&app.cfg).unwrap(),
        config::Translator::Managed("index-translate-9b")
    );
    // The running job takes the switch after its batch; the game page and
    // its bar say so meanwhile.
    let ctl = app.game_jobs[&first.path].ctl.clone();
    assert_eq!(ctl.snapshot().stage, "Switching to Index-Translate 9B…");
    app.tab = Tab::Library;
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(text.contains("Switching to Index-Translate 9B…"), "{text}");
    // Other jobs still block a switch.
    app.job = Some(JobKind::Download);
    assert!(app.switch_reason().is_some());
    app.job = None;
    finish.send(()).unwrap();
}

/// Auto fix's card, the Translate slot and the Queued tile through the
/// states of the approved mockup: working, stopped, finishing with the game
/// closed, lines left from before (read off disk), and forgotten.
#[test]
fn auto_fix_progress_states_drive_the_card_the_slot_and_the_tiles() {
    crate::activity::with_test_session(|log| {
        let game = std::env::temp_dir().join(format!("rpgt-autofix-states-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&game);
        std::fs::create_dir_all(&game).unwrap();
        let mut row = entry("States fixture", Status::NeedTranslate);
        row.path = game.clone();
        let mut app = App {
            entries: vec![row],
            selected: Some(0),
            ..App::default()
        };
        app.read_settings();
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let draw = |app: &mut App| ctx.run(screen(), |ctx| app.draw(ctx));
        // Warm font rasterization before starting the wall-clock preview timer.
        let _ = draw(&mut app);
        let pair = PairKey::new(
            game.clone(),
            "Japanese",
            &flow::target_language(&app.cfg_form()),
        );
        let seen =
            crate::autofix::seen::SeenList::for_game(&pair.path, &pair.source, &pair.target, false);
        seen.unwrap().clear().unwrap();

        // 1 · Working: unified four-section bar with ETA and speed, Stop in the slot.
        let mut session = crate::autofix::Session::preview(game.clone(), 28, 12, 0);
        session.preview_state(
            false,
            false,
            (0, 0, 0),
            std::time::Duration::from_secs(48),
            &[crate::engine::Area::Map(2)],
        );
        app.auto_fix = Some(AutoFixState { session });
        let out = draw(&mut app);
        let labels = said(&out);
        assert!(
            labels.contains("Auto fix · about 2 min")
                && labels.contains("15 lines/min")
                && labels.contains("Screen")
                && labels.contains("12 / 40")
                && labels.contains("28 queued")
                && !labels.contains("Ready"),
            "{labels}"
        );
        assert!(
            labels.contains("Stop") && !labels.contains("Continue"),
            "{labels}"
        );
        assert!(app.action_available(game_page::Action::Stop));

        // 2 · Stopped: Continue takes Stop's place; the card stays still while
        // the monitor keeps adding lines.
        app.stop();
        let state = app.auto_fix.as_mut().unwrap();
        assert!(state.session.stopped);
        state.session.preview_offer(3);
        let out = draw(&mut app);
        let labels = said(&out);
        assert!(
            labels.contains("Auto fix stopped")
                && labels.contains("12 / 40")
                && labels.contains("28 queued"),
            "{labels}"
        );
        assert!(!labels.contains("lines/min"), "{labels}");
        assert!(
            labels.contains("Continue") && !labels.contains("Stop "),
            "{labels}"
        );
        assert!(app.action_available(game_page::Action::Continue));
        let stopped = log.query(&crate::activity::Filter {
            category: None,
            game: Some(&game),
            text: "Auto fix stopped (28 left)",
        });
        assert_eq!(stopped.len(), 1);

        // Continue picks it up again.
        app.continue_auto_fix();
        assert!(!app.auto_fix.as_ref().unwrap().session.stopped);
        let continued = log.query(&crate::activity::Filter {
            category: None,
            game: Some(&game),
            text: "Auto fix continued",
        });
        assert_eq!(continued.len(), 1);

        // 3 · The game closed: the seen lines are finished without it.
        app.auto_fix.as_mut().unwrap().session.game_closed(false);
        let out = draw(&mut app);
        let labels = said(&out);
        assert!(
            labels.contains("Auto fix")
                && labels.contains("12 / 43")
                && labels.contains("31 queued"),
            "{labels}"
        );
        assert!(app.auto_fix_finishing(&game));

        // 4 · Later, even after a restart: the seen list on disk keeps the
        // count, and the slot offers Continue.
        app.auto_fix = None;
        let mut seen =
            crate::autofix::seen::SeenList::for_game(&pair.path, &pair.source, &pair.target, false)
                .unwrap();
        seen.add(&[
            crate::autofix::Item {
                text: "left one".into(),
                source: None,
                runtime_only: false,
                seen: true,
                shown: None,
            },
            crate::autofix::Item {
                text: "left two".into(),
                source: None,
                runtime_only: false,
                seen: false,
                shown: None,
            },
        ])
        .unwrap();
        seen.flush();
        drop(seen);
        app.invalidate_pair_disk();
        draw(&mut app);
        app.await_pair_disk();
        let out = draw(&mut app);
        let labels = said(&out);
        assert!(labels.contains("Continue"), "{labels}");
        assert!(
            labels.contains("Auto fix stopped")
                && labels.contains("0 / 2")
                && labels.contains("2 queued"),
            "{labels}"
        );

        // "Forget these lines" asks first, then empties the list.
        assert!(app.action_available(game_page::Action::ForgetSeen));
        app.perform_for_test(game_page::Action::ForgetSeen);
        assert!(app.confirm_forget);
        draw(&mut app);
        let labels = said(&draw(&mut app));
        assert!(
            labels.contains("Forget the lines Auto fix still has to do?"),
            "{labels}"
        );
        app.forget_seen_lines();
        assert!(!app.confirm_forget);
        await_auto_fix(&mut app);
        draw(&mut app);
        app.await_pair_disk();
        let out = draw(&mut app);
        let labels = said(&out);
        assert!(
            !labels.contains("queued")
                && !labels.contains("Continue")
                && labels.contains("Translate"),
            "{labels}"
        );
        std::fs::remove_dir_all(&game).unwrap();
    });
}

/// Stop stops Translate and Auto fix together, and Queued excludes answers.
#[test]
fn stop_stops_translate_and_auto_fix_together() {
    let mut app = App {
        entries: vec![entry("Joint fixture", Status::NeedTranslate)],
        selected: Some(0),
        ..App::default()
    };
    let path = app.entries[0].path.clone();
    let (_tx, messages) = channel();
    let ctl = Ctl::default();
    app.game_jobs.insert(
        path.clone(),
        GameJob {
            kind: JobKind::Translate,
            ctl: ctl.clone(),
            started: std::time::Instant::now(),
            progress: progress::RunProgress::default(),
            messages,
            base_translated: 0,
            base_total: 0,
        },
    );
    let mut session = crate::autofix::Session::preview(path.clone(), 14, 0, 0);
    session.preview_handed();
    app.auto_fix = Some(AutoFixState { session });
    app.handed_done = Some((path.clone(), 6));
    let pair = PairKey::new(path.clone(), "Japanese", "English");
    let ctx = egui::Context::default();
    let mut queued = 0;
    let _ = ctx.run(screen(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            queued = app.auto_fix_view(ui, &pair).queued;
        });
    });
    assert_eq!(queued, 8, "Queued is 14 handed less the 6 answered");
    assert!(app.action_available(game_page::Action::Stop));
    app.stop();
    assert!(ctl.cancelled(), "Translate stops");
    assert!(
        app.auto_fix.as_ref().unwrap().session.stopped,
        "Auto fix stops"
    );
    assert!(app.stopped_translate.contains(&path));
}

/// Load-time translation is the default, "Write translations into a game
/// copy" in the ⋯ menu switches a translated game both ways keeping saves,
/// an older full copy is recorded as copy mode, and data files changed
/// outside RPGT are asked about once and backed up.
#[cfg(target_os = "linux")]
#[test]
fn the_game_copy_toggle_switches_both_ways_and_asks_once_for_outside_changes() {
    use std::fs;
    use std::time::{Duration, Instant};

    let Ok(root) = std::env::var("RPGMRT_GUI_TEST_ROOT") else {
        let root = std::env::temp_dir().join(format!("rpgt-gui-mode-{}", std::process::id()));
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::the_game_copy_toggle_switches_both_ways_and_asks_once_for_outside_changes",
            ])
            .env("RPGMRT_GUI_TEST_ROOT", &root)
            .env("RPGMRT_HOME", root.join("home"))
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&root);
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && said.contains("1 passed"),
            "{said}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    };
    let root = PathBuf::from(root);
    let library = root.join("library");
    let make = |name: &str| {
        let game = library.join(name);
        fs::create_dir_all(game.join("data")).unwrap();
        fs::create_dir_all(game.join("js")).unwrap();
        fs::create_dir_all(game.join("save")).unwrap();
        fs::write(game.join("js/rmmz_core.js"), "// MZ").unwrap();
        fs::write(game.join("js/plugins.js"), "var $plugins =\n[\n];\n").unwrap();
        fs::write(
            game.join("Game.exe"),
            include_bytes!("../../../../tests/fixtures/windows_program.bin"),
        )
        .unwrap();
        fs::write(
            game.join("data/System.json"),
            r#"{"gameTitle":"テストゲーム"}"#,
        )
        .unwrap();
        fs::write(game.join("data/Map001.json"), r#"{"events":[]}"#).unwrap();
        game
    };
    let game = make("Fixture");
    let older = make("Older");
    config::ensure_dirs().unwrap();
    let mut cache = cache::TranslationCache::new("Japanese", "English").unwrap();
    cache.put("テストゲーム", "Test game");
    cache.flush().unwrap();

    // An earlier version's full copy with written data files.
    let older_game = crate::detect::Game::detect(older.to_str().unwrap()).unwrap();
    let mut copy_cfg = config::defaults();
    copy_cfg.insert("translation_mode".into(), "copy".into());
    copy_cfg.insert("working_copy".into(), "full".into());
    copy_cfg.insert("target_language".into(), "English".into());
    flow::inject_game_with_mode(
        &older_game,
        &copy_cfg,
        "Japanese",
        "English",
        workdir::CopyMode::Reuse,
        &mut |_| {},
        &Ctl::silent(),
    )
    .unwrap();

    let mut app = App {
        cfg: Settings::from_iter([("library_paths".into(), serde_json::json!([library]))]),
        entries: library::list_dir(&library),
        source: "Japanese".into(),
        target: "English".into(),
        ..App::default()
    };
    let at = |app: &App, path: &Path| app.entries.iter().position(|e| e.path == path).unwrap();
    for entry in &mut app.entries {
        entry.source = Some("Japanese".into());
        entry.progress = Some(library::Progress {
            total: 1,
            translated: 1,
            ..Default::default()
        });
    }
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let page = |app: &mut App| {
        let draw = |app: &mut App| {
            ctx.run(screen(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.game_tab(ui));
            })
        };
        let _ = draw(app);
        app.await_pair_disk();
        said(&draw(app))
    };
    // Generous: these jobs take about a second, but a loaded test machine
    // can stretch them several times over.
    let wait = |app: &mut App, step: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while app.busy() || !app.game_jobs.is_empty() || !app.pending_injections.is_empty() {
            app.pump(&ctx);
            assert!(Instant::now() < deadline, "{}", job_state(app, step));
            std::thread::sleep(Duration::from_millis(10));
        }
        app.pump(&ctx);
    };

    // The older copy is recorded as copy mode the first time it is seen.
    app.selected = Some(at(&app, &older));
    assert_eq!(crate::game_mode::recorded(&app.cfg, &older), None);
    page(&mut app);
    // Its data files are read on a thread, and nothing can start on the copy
    // until its mode is known.
    assert!(app.copy_work.contains_key(&older));
    assert!(app.game_busy_reason().is_some());
    app.translate_selected();
    assert!(app.game_jobs.is_empty());
    wait(&mut app, "read the older copy's mode");
    assert_eq!(
        crate::game_mode::recorded(&app.cfg, &older),
        Some(crate::game_mode::GameMode::GameCopy)
    );

    // A new game: load-time translation with a thin copy.
    app.selected = Some(at(&app, &game));
    let entry = app.selected_entry().unwrap().clone();
    assert!(!app.game_copy(&entry));
    app.translate_selected();
    wait(&mut app, "translate");
    assert!(app.error.is_none(), "{:?}", app.error);
    let copy = workdir::copy_path_for(&game, "English");
    let plugins = || fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    assert!(plugins().contains("RPGMrtLoadTime"), "{}", plugins());
    assert!(game
        .join("rpgmrt-translation.japanese-english.json")
        .is_file());
    page(&mut app);
    wait(&mut app, "read the new copy's mode");
    assert_eq!(
        crate::game_mode::recorded(&app.cfg, &game),
        Some(crate::game_mode::GameMode::LoadTime)
    );
    assert_eq!(workdir::recorded_layout(&copy), Some(workdir::Layout::Thin));
    fs::write(copy.join("save/file1.rmmzsave"), "a save").unwrap();

    // Tick: a full copy with the translations written into its files.
    app.set_game_copy(&entry, true, true);
    assert_eq!(
        crate::game_mode::recorded(&app.cfg, &game),
        Some(crate::game_mode::GameMode::GameCopy)
    );
    assert!(app.switching.contains_key(&game));
    let text = page(&mut app);
    assert!(text.contains("Copying…"), "{text}");
    assert!(
        text.contains("Writing translations into the game copy…"),
        "{text}"
    );
    wait(&mut app, "switch to the game copy");
    assert!(app.error.is_none(), "{:?}", app.error);
    assert!(app.switching.is_empty());
    assert!(fs::read_to_string(copy.join("data/System.json"))
        .unwrap()
        .contains("Test game"));
    assert!(!plugins().contains("RPGMrtLoadTime"));
    assert_eq!(workdir::recorded_layout(&copy), Some(workdir::Layout::Full));
    let text = page(&mut app);
    assert!(
        !text.contains("Translation file") && !text.contains("(thin)"),
        "{text}"
    );

    // A data file changed outside RPGT: unticking asks once, starts nothing.
    let by_hand = r#"{"gameTitle":"Changed by hand"}"#;
    fs::write(copy.join("data/System.json"), by_hand).unwrap();
    app.set_game_copy(&entry, false, true);
    // The data files are compared on a thread, and the copy is left alone.
    assert!(app.copy_work.contains_key(&game));
    assert!(app.game_busy_reason().is_some());
    wait(&mut app, "compare the data files");
    assert_eq!(
        app.confirm_switch,
        Some((game.clone(), vec!["data/System.json".to_owned()]))
    );
    assert!(app.game_jobs.is_empty());
    assert_eq!(
        crate::game_mode::recorded(&app.cfg, &game),
        Some(crate::game_mode::GameMode::GameCopy)
    );
    let text = page(&mut app);
    assert!(text.contains("Switch to load-time translation?"), "{text}");
    assert!(text.contains(".rpgmrt-backup/"), "{text}");
    // The dialog's Switch.
    app.confirm_switch = None;
    app.start_switch(game.clone(), false, true);
    wait(&mut app, "switch after the dialog");
    assert!(app.error.is_none(), "{:?}", app.error);
    assert_eq!(
        crate::game_mode::recorded(&app.cfg, &game),
        Some(crate::game_mode::GameMode::LoadTime)
    );
    assert!(plugins().contains("RPGMrtLoadTime"));
    assert_eq!(
        fs::read(copy.join("data/System.json")).unwrap(),
        fs::read(game.join("data/System.json")).unwrap()
    );
    let backups: Vec<_> = fs::read_dir(copy.join(".rpgmrt-backup"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("data-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(
        fs::read_to_string(backups[0].join("data/System.json")).unwrap(),
        by_hand
    );
    assert_eq!(
        fs::read_to_string(copy.join("save/file1.rmmzsave")).unwrap(),
        "a save"
    );
    assert_eq!(workdir::recorded_layout(&copy), Some(workdir::Layout::Thin));

    // The Settings default only reaches games without a choice.
    let mut fresh = entry.clone();
    fresh.path = library.join("Unseen");
    fs::create_dir_all(&fresh.path).unwrap();
    assert!(!app.game_copy(&fresh));
    app.cfg
        .insert(crate::game_mode::DEFAULT_KEY.into(), true.into());
    assert!(app.game_copy(&fresh));
    assert!(!app.game_copy(&entry), "a game with a choice keeps it");
}

/// The word beside each Settings switch says its state, never a fixed
/// "Enabled" beside a switch that is off.
#[test]
fn settings_switches_say_their_own_state() {
    let word_beside = |app: &mut App, caption: &str| {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let out = ctx.run(screen(), |ctx| app.draw(ctx));
        let at = text_center(&out, caption);
        out.shapes
            .iter()
            .filter_map(|entry| match &entry.shape {
                egui::Shape::Text(text) if matches!(text.galley.text(), "Enabled" | "Disabled") => {
                    let center = text.pos + text.galley.rect.center().to_vec2();
                    (center.x > at.x && (center.y - at.y).abs() < 30.0)
                        .then(|| (center.x, text.galley.text().to_owned()))
                }
                _ => None,
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, word)| word)
            .unwrap_or_else(|| panic!("no state word beside {caption:?}"))
    };
    for on in [false, true] {
        let mut app = App {
            tab: Tab::Settings,
            ..Default::default()
        };
        app.cfg
            .insert(crate::game_mode::DEFAULT_KEY.into(), on.into());
        app.cfg
            .insert(crate::autofix::DEFAULT_KEY.into(), on.into());
        app.read_settings();
        let want = if on { "Enabled" } else { "Disabled" };
        for caption in ["Full copy for new games", "Auto fix for new games"] {
            assert_eq!(word_beside(&mut app, caption), want, "{caption}, on = {on}");
        }
    }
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

/// "Translate on screen only" and "Write translations into a game copy"
/// can't both be on, and say why when they can't change.
#[test]
fn the_on_screen_toggle_excludes_the_game_copy_and_says_why_it_cannot_change() {
    let menu_text = |app: &mut App| {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let draw = |app: &mut App, events| {
            ctx.run(egui::RawInput { events, ..screen() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.game_tab(ui));
            })
        };
        let at = text_center(&draw(app, vec![]), "⋯");
        activate_at(at, |events| {
            draw(app, events);
        });
        said(&draw(app, vec![]))
    };
    // A real folder: a game's choice is recorded by its key.
    let folder = std::env::temp_dir().join(format!("rpgt-on-screen-menu-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let fixture = || {
        let mut shown = entry("Menu fixture", Status::NeedTranslate);
        shown.path = folder.clone();
        App {
            entries: vec![shown],
            selected: Some(0),
            ..Default::default()
        }
    };
    // Load-time: both unticked, the new toggle first in the group.
    let mut app = fixture();
    let shown = entry_of(&app);
    let text = menu_text(&mut app);
    let on_screen = text.find("Change text on draw").expect(&text);
    let game_copy = text.find("Full copy").expect(&text);
    assert!(on_screen < game_copy, "{text}");
    assert!(
        text.contains("Can fix some translation related problems"),
        "{text}"
    );
    assert!(
        text.contains("Writes translations into the copied files"),
        "{text}"
    );
    assert!(!app.draw_time(&shown) && !app.game_copy(&shown));
    assert_eq!(app.draw_time_reason(&shown), None);

    // Screen-only: the game copy toggle remains off, even if new games use it.
    let mut app = fixture();
    app.cfg.playing.copy_mode_default = Some(true);
    crate::game_mode::record_fixture(
        &mut app.cfg,
        &shown.path,
        crate::game_mode::GameMode::ScreenOnly,
    );
    assert!(app.draw_time(&shown) && !app.game_copy(&shown));
    assert_eq!(app.draw_time_reason(&shown), None);
    assert!(menu_text(&mut app).contains("Change text on draw"));

    // A game copy: the on-screen toggle is greyed out.
    let mut app = fixture();
    crate::game_mode::record_fixture(
        &mut app.cfg,
        &shown.path,
        crate::game_mode::GameMode::GameCopy,
    );
    assert!(app.game_copy(&shown) && !app.draw_time(&shown));
    assert_eq!(
        app.draw_time_reason(&shown),
        Some("Not used in a game copy.")
    );
    app.set_draw_time(&shown, true, false);
    assert!(
        !app.draw_time(&shown),
        "a game copy is never on screen only"
    );

    // Set by hand for every game: neither toggle changes.
    for mode in ["load_time", "draw_time", "copy"] {
        let mut app = fixture();
        app.cfg.insert("translation_mode".into(), mode.into());
        let reason = Some("translation_mode is set in the settings file for every game.");
        assert_eq!(app.draw_time_reason(&shown), reason, "{mode}");
        assert_eq!(app.draw_time(&shown), mode == "draw_time", "{mode}");
    }

    // Other engines are always a game copy.
    let mut other = fixture();
    other.entries[0].engine = crate::engine::EngineKind::VxAce;
    let vx = entry_of(&other);
    assert_eq!(
        other.draw_time_reason(&vx),
        Some("This engine is always translated in a game copy.")
    );

    // Busy: the game's job reason, as for the game copy toggle.
    let mut app = fixture();
    app.switching
        .insert(shown.path.clone(), crate::game_mode::GameMode::LoadTime);
    assert!(menu_text(&mut app).contains("Change text on draw"));
    let _ = std::fs::remove_dir_all(&folder);
}

fn entry_of(app: &App) -> library::Entry {
    app.selected_entry().unwrap().clone()
}

/// Between "as it loads" and "on screen only" only the plugin's mode in the
/// working copy's plugin list changes: no job, nothing rebuilt, saves kept.
/// Ticking the game copy unticks "on screen only"; unticking it is load-time.
#[test]
fn the_on_screen_toggle_switches_only_the_plugin_mode_and_keeps_saves() {
    use std::fs;
    use std::time::{Duration, Instant};

    let Ok(root) = std::env::var("RPGMRT_GUI_TEST_ROOT") else {
        let root = std::env::temp_dir().join(format!("rpgt-gui-draw-{}", std::process::id()));
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::the_on_screen_toggle_switches_only_the_plugin_mode_and_keeps_saves",
            ])
            .env("RPGMRT_GUI_TEST_ROOT", &root)
            .env("RPGMRT_HOME", root.join("home"))
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&root);
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && said.contains("1 passed"),
            "{said}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    };
    let root = PathBuf::from(root);
    let library = root.join("library");
    let game = library.join("Fixture");
    fs::create_dir_all(game.join("data")).unwrap();
    fs::create_dir_all(game.join("js")).unwrap();
    fs::create_dir_all(game.join("save")).unwrap();
    fs::write(game.join("js/rmmz_core.js"), "// MZ").unwrap();
    fs::write(game.join("js/plugins.js"), "var $plugins =\n[\n];\n").unwrap();
    fs::write(
        game.join("Game.exe"),
        include_bytes!("../../../../tests/fixtures/windows_program.bin"),
    )
    .unwrap();
    fs::write(
        game.join("data/System.json"),
        r#"{"gameTitle":"テストゲーム"}"#,
    )
    .unwrap();
    fs::write(game.join("data/Map001.json"), r#"{"events":[]}"#).unwrap();
    config::ensure_dirs().unwrap();
    let mut cache = cache::TranslationCache::new("Japanese", "English").unwrap();
    cache.put("テストゲーム", "Test game");
    cache.flush().unwrap();

    let mut app = App {
        cfg: Settings::from_iter([("library_paths".into(), serde_json::json!([library]))]),
        entries: library::list_dir(&library),
        source: "Japanese".into(),
        target: "English".into(),
        selected: Some(0),
        ..App::default()
    };
    for entry in &mut app.entries {
        entry.source = Some("Japanese".into());
        entry.progress = Some(library::Progress {
            total: 1,
            translated: 1,
            ..Default::default()
        });
    }
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let page = |app: &mut App| {
        let draw = |app: &mut App| {
            ctx.run(screen(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.game_tab(ui));
            })
        };
        let _ = draw(app);
        app.await_pair_disk();
        said(&draw(app))
    };
    // Generous: these jobs take about a second, but a loaded test machine
    // can stretch them several times over.
    let wait = |app: &mut App, step: &str| {
        let deadline = Instant::now() + Duration::from_secs(30);
        while app.busy() || !app.game_jobs.is_empty() || !app.pending_injections.is_empty() {
            app.pump(&ctx);
            assert!(Instant::now() < deadline, "{}", job_state(app, step));
            std::thread::sleep(Duration::from_millis(10));
        }
        app.pump(&ctx);
    };
    let entry = app.selected_entry().unwrap().clone();
    app.translate_selected();
    wait(&mut app, "translate");
    assert!(app.error.is_none(), "{:?}", app.error);
    let copy = workdir::copy_path_for(&game, "English");
    let plugins = || fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    let detected = crate::detect::Game::detect(game.to_str().unwrap()).unwrap();
    let mode = |app: &App| crate::game_mode::mode(&app.cfg, &detected);
    assert_eq!(mode(&app), crate::game_mode::GameMode::LoadTime);
    page(&mut app);
    fs::write(copy.join("save/file1.rmmzsave"), "a save").unwrap();
    // Every file in the copy but the plugin list, with its time and size.
    let files = || {
        let mut found = Vec::new();
        let mut stack = vec![copy.clone()];
        while let Some(dir) = stack.pop() {
            for item in fs::read_dir(&dir).unwrap() {
                let path = item.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else if !path.ends_with("js/plugins.js") {
                    let meta = fs::metadata(&path).unwrap();
                    found.push((path, meta.modified().unwrap(), meta.len()));
                }
            }
        }
        found.sort();
        found
    };
    let before = files();

    wait(&mut app, "read the copy's mode");
    for on in [true, false, true] {
        app.set_draw_time(&entry, on, true);
        assert!(app.error.is_none(), "{:?}", app.error);
        assert!(
            app.game_jobs.is_empty() && app.switching.is_empty(),
            "no job, no rebuild"
        );
        assert!(app.launching().is_none(), "Play shows no copying");
        // The plugin list is written on a thread, and the copy is left alone.
        assert!(app.copy_work.contains_key(&entry.path));
        assert!(app.game_busy_reason().is_some());
        wait(&mut app, "write the plugin list");
        assert!(app.error.is_none(), "{:?}", app.error);
        assert_eq!(app.draw_time(&entry), on);
        assert_eq!(plugins().contains("\"draw_time\""), on, "{}", plugins());
        assert!(plugins().contains("RPGMrtLoadTime"));
        let want = if on {
            crate::game_mode::GameMode::ScreenOnly
        } else {
            crate::game_mode::GameMode::LoadTime
        };
        assert_eq!(mode(&app), want);
        page(&mut app);
        assert_eq!(workdir::recorded_layout(&copy), Some(workdir::Layout::Thin));
        assert_eq!(files(), before, "nothing but the plugin list changed");
    }

    // Ticking the game copy unticks "on screen only".
    app.set_game_copy(&entry, true, true);
    assert!(!app.draw_time(&entry));
    assert_ne!(
        crate::game_mode::recorded(&app.cfg, &game),
        Some(crate::game_mode::GameMode::ScreenOnly)
    );
    wait(&mut app, "tick the on-screen option");
    assert!(app.error.is_none(), "{:?}", app.error);
    assert!(!plugins().contains("RPGMrtLoadTime"));
    assert_eq!(
        app.draw_time_reason(&entry),
        Some("Not used in a game copy.")
    );
    // Unticking it: both unticked is load-time.
    app.set_game_copy(&entry, false, true);
    wait(&mut app, "untick the game copy");
    assert!(app.error.is_none(), "{:?}", app.error);
    assert_eq!(mode(&app), crate::game_mode::GameMode::LoadTime);
    assert!(plugins().contains("RPGMrtLoadTime") && !plugins().contains("\"draw_time\""));
    assert_eq!(
        fs::read_to_string(copy.join("save/file1.rmmzsave")).unwrap(),
        "a save"
    );
}

/// What a GUI test was waiting for when its job timed out.
fn job_state(app: &App, step: &str) -> String {
    format!(
        "GUI job timed out at step '{step}': job {:?}, game jobs {:?}, {} pending injections, \
         busy {}, error {:?}",
        app.job,
        app.game_jobs
            .values()
            .map(|job| job.kind)
            .collect::<Vec<_>>(),
        app.pending_injections.len(),
        app.busy(),
        app.error
    )
}

#[test]
fn a_licence_with_conditions_is_accepted_before_its_download_and_remembered() {
    if std::env::var_os("RPGMRT_GUI_LICENCE_SUBPROCESS").is_none() {
        let root = std::env::temp_dir().join(format!("rpgt-gui-licence-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::a_licence_with_conditions_is_accepted_before_its_download_and_remembered",
            ])
            .env("RPGMRT_GUI_LICENCE_SUBPROCESS", "1")
            .env("RPGMRT_HOME", &root)
            .output()
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        return;
    }
    let plamo = crate::runtime::catalogue_model("plamo-3-translate-0-8b").unwrap();
    let mut app = App::default();
    app.read_settings();
    app.translator.hardware = Some(std::sync::Arc::new(crate::runtime::Hardware::preview(
        "desktop",
    )));
    first_run_recommendation_waits_for_the_licence(&mut app, plamo);

    // Busy, so no real download can start in a test; the gate comes first.
    app.job = Some(JobKind::Probe);

    // Every entry point goes through download_model: the prompt opens and
    // nothing downloads.
    app.download_model(plamo);
    assert_eq!(
        app.licence_prompt.map(|request| &request.model.id),
        Some(&plamo.id)
    );
    assert!(app.translator.download.is_none());
    let ctx = egui::Context::default();
    theme::install(&ctx);
    // A new modal sizes itself on its first frame and paints on the next.
    let _ = ctx.run(screen(), |ctx| app.licence_overlay(ctx));
    let text = said(&ctx.run(screen(), |ctx| app.licence_overlay(ctx)));
    assert!(
        text.contains("Licence Agreement") && text.contains("PLaMo 3 Translate 0.8B"),
        "{text}"
    );
    assert!(!text.contains("RPGT remembers"), "{text}");
    assert!(
        text.contains(plamo.licence.terms.as_deref().unwrap()),
        "{text}"
    );
    assert!(
        text.contains("Licence terms") && text.contains("Accept and download"),
        "{text}"
    );

    // Cancel: nothing recorded, and the next download asks again.
    app.licence_prompt = None;
    assert!(!config::licence_accepted(&app.cfg, &plamo.licence));
    app.download_model(plamo);
    assert!(app.licence_prompt.is_some());

    // Accept: recorded on disk with the terms, link and date.
    app.accept_licence();
    assert!(app.licence_prompt.is_none());
    let disk = config::read_object(&config::config_path())
        .unwrap()
        .unwrap();
    let records = disk[config::ACCEPTED_LICENCES_KEY].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["licence"], plamo.licence.id.as_str());
    assert_eq!(records[0]["url"], plamo.licence.url.as_deref().unwrap());
    assert_eq!(records[0]["accepted_on"].as_str().unwrap().len(), 10);

    // Respected: the other size shares the licence, and a restart reads it.
    let other = crate::runtime::catalogue_model("plamo-3-translate-2b").unwrap();
    app.download_model(other);
    assert!(app.licence_prompt.is_none());
    let mut restarted = App {
        cfg: config::try_load_config().unwrap(),
        ..App::default()
    };
    assert!(config::licence_accepted(&restarted.cfg, &plamo.licence));
    // A permissive licence never asks.
    restarted.translator.hardware = app.translator.hardware.clone();
    restarted.job = Some(JobKind::Probe);
    restarted.download_model(crate::runtime::catalogue_model("index-translate-2b").unwrap());
    assert!(restarted.licence_prompt.is_none());
}

fn first_run_recommendation_waits_for_the_licence(
    app: &mut App,
    plamo: &'static crate::runtime::CatalogueEntry,
) {
    use super::first_run::Step;

    let ctx = egui::Context::default();
    theme::install(&ctx);
    app.first_run = Some(Step::Translator);
    app.source = "Japanese".into();
    app.target = "English".into();
    app.translator.hardware = Some(crate::runtime::Hardware::preview("cpu").into());
    let selected = app.cfg.value(config::TRANSLATOR_KEY);

    let mut frame = |events| {
        ctx.run(egui::RawInput { events, ..screen() }, |ctx| {
            app.setup_overlay(ctx);
            app.licence_overlay(ctx);
        })
    };
    let _ = frame(vec![]);
    let output = frame(vec![]);
    assert!(said(&output).contains(&plamo.display_name));
    activate_at(
        text_center(&output, "Download a model for this PC"),
        |events| {
            let _ = frame(events);
        },
    );
    let _ = frame(vec![]);
    let output = frame(vec![]);
    assert!(said(&output).contains("Licence Agreement"));
    assert!(said(&output).contains("PLaMo 3 Translate 0.8B"));
    assert_eq!(
        app.licence_prompt
            .map(|request| (request.model.id.as_str(), request.finish_setup)),
        Some((plamo.id.as_str(), true))
    );
    assert!(matches!(app.first_run, Some(Step::Translator)));
    assert_eq!(app.cfg.value(config::TRANSLATOR_KEY), selected);
    assert!(app.translator.download.is_none());

    let mut frame = |events| {
        ctx.run(egui::RawInput { events, ..screen() }, |ctx| {
            app.setup_overlay(ctx);
            app.licence_overlay(ctx);
        })
    };
    activate_at(text_center(&output, "Cancel"), |events| {
        let _ = frame(events);
    });
    let output = frame(vec![]);
    activate_at(text_center(&output, "Continue"), |events| {
        let _ = frame(events);
    });
    assert!(app.licence_prompt.is_none());
    assert!(matches!(app.first_run, Some(Step::Folders)));
    assert_eq!(app.cfg.value(config::TRANSLATOR_KEY), selected);
    assert!(!config::licence_accepted(&app.cfg, &plamo.licence));
    assert!(app.translator.download.is_none());
    app.first_run = None;
}

fn await_auto_fix(app: &mut App) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    while app.auto_fix_io.is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "Auto fix worker timed out"
        );
        app.finish_auto_fix_io();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn a_held_seen_writer_does_not_hold_the_frame_or_let_continue_overtake_it() {
    use crate::autofix::{seen::SeenList, Item, Session};
    use crate::game_mode::GameMode;
    use std::time::Duration;

    let root = crate::test_home::TestHome::new();
    let path = root.path().join("Synthetic");
    std::fs::create_dir_all(path.join("js")).unwrap();
    std::fs::create_dir(path.join("data")).unwrap();
    std::fs::write(path.join("js/rmmz_core.js"), "// RPG Maker MZ").unwrap();
    std::fs::write(path.join("data/System.json"), "{}").unwrap();
    let g = crate::detect::Game::detect(&path.to_string_lossy()).unwrap();
    let copy = root.path().join("copy");
    let mut row = entry("Synthetic", Status::NeedTranslate);
    row.path = g.path.clone();
    let mut app = App {
        entries: vec![row],
        selected: Some(0),
        ..App::default()
    };
    app.source = "Japanese".into();
    app.target = "English".into();
    crate::game_mode::record_fixture(&mut app.cfg, &g.path, GameMode::LoadTime);
    let mut session = Session::resume(&g, &copy, ("Japanese", "English"), true, &mut |_| {});
    let locks = config::state_dir().join("locks");
    std::fs::create_dir_all(&locks).unwrap();
    let lock_path = locks.join(format!(
        "translation-{}.lock",
        cache::game_key(&g.path).unwrap()
    ));
    let hold = || {
        let (ready, held) = channel();
        let (release, released) = channel();
        let lock_path = lock_path.clone();
        let locker = std::thread::spawn(move || {
            let lock = std::fs::File::create(lock_path).unwrap();
            lock.lock().unwrap();
            ready.send(()).unwrap();
            // Release on timeout so a regression fails the test instead of
            // hanging the gate.
            released.recv_timeout(Duration::from_secs(8)).is_ok()
        });
        held.recv_timeout(Duration::from_secs(8)).unwrap();
        (release, locker)
    };
    let (release, locker) = hold();
    session
        .seen
        .add(&[Item {
            text: "Synthetic queued line".into(),
            source: None,
            runtime_only: false,
            seen: true,
            shown: None,
        }])
        .unwrap();
    app.auto_fix = Some(AutoFixState { session });
    app.end_auto_fix();
    let ctx = egui::Context::default();
    app.pump(&ctx);
    assert!(
        app.auto_fix_io.is_some(),
        "the held writer still owns the session"
    );
    assert!(!app.action_available(game_page::Action::Continue));
    app.continue_auto_fix();
    assert!(app.auto_fix.is_none());
    release
        .send(())
        .expect("the frame returned before the lock timed out");
    assert!(locker.join().unwrap());
    await_auto_fix(&mut app);
    assert_eq!(
        SeenList::peek(&g.path, "Japanese", "English", true)
            .unwrap()
            .0,
        1
    );
    app.continue_auto_fix();
    await_auto_fix(&mut app);
    assert_eq!(app.auto_fix.as_ref().unwrap().session.seen.len(), 1);

    // Forget works on the persisted list with no session in the window.
    app.end_auto_fix();
    await_auto_fix(&mut app);
    let (release, locker) = hold();
    app.forget_seen_lines();
    app.pump(&ctx);
    assert!(
        app.auto_fix_io.is_some(),
        "Forget still waits for the file lock on its worker"
    );
    assert!(!app.action_available(game_page::Action::ForgetSeen));
    release.send(()).expect("Forget did not wait in the frame");
    assert!(locker.join().unwrap());
    await_auto_fix(&mut app);
    assert_eq!(
        SeenList::peek(&g.path, "Japanese", "English", true)
            .unwrap()
            .0,
        0
    );
}

#[test]
fn empty_library_shows_loading_nothing_here_link_and_no_matching_games() {
    let ctx = egui::Context::default();
    theme::install(&ctx);

    // 1. Scanning with game folders set shows a loading indicator instead of "Nothing here".
    let mut app = App::default();
    app.cfg
        .insert("library_paths".into(), serde_json::json!(["/games"]));
    app.library_ctl = Some(Ctl::default());
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(text.contains("Loading games…"), "{text}");
    assert!(!text.contains("Nothing here"), "{text}");

    // 2. Idle with nothing found shows "Nothing here" + "Add a game folder" link opening Settings.
    app.library_ctl = None;
    let out = ctx.run(screen(), |ctx| app.draw(ctx));
    let text = said(&out);
    assert!(text.contains("Nothing here"), "{text}");
    assert!(text.contains("Add a game folder"), "{text}");
    let link = text_center(&out, "Add a game folder");
    activate_at(link, |events| {
        let _ = ctx.run(egui::RawInput { events, ..screen() }, |ctx| app.draw(ctx));
    });
    assert!(matches!(app.tab, Tab::Settings));
    assert!(app.focus_game_folders);

    // 3. Filter with no matches shows "No matching games".
    app.tab = Tab::Library;
    app.filter = "zz-not-a-game".into();
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(text.contains("No matching games"), "{text}");
}

#[test]
fn library_rows_show_translated_title_and_engine_source_original() {
    let mut game = entry("FolderAlpha", Status::Translated);
    game.title = "原題タイトル".into();
    game.source = Some("Japanese".into());
    game.progress = Some(library::Progress {
        total: 100,
        translated: 100,
        title: Some("Translated Title".into()),
        ..Default::default()
    });
    let mut app = App {
        entries: vec![game],
        selected: Some(0),
        ..Default::default()
    };
    app.read_settings();
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(text.contains("Translated Title"), "{text}");
    assert!(text.contains("MZ · Japanese · 原題タイトル"), "{text}");
    assert!(text.contains("RPG Maker MZ · FolderAlpha"), "{text}");
    assert!(!text.contains("100 lines"), "{text}");
}

#[test]
fn library_row_progress_updates_live_while_translating() {
    let mut game = entry("LiveRow", Status::NeedTranslate);
    game.started = true;
    game.progress = Some(library::Progress {
        total: 100,
        translated: 20,
        ..Default::default()
    });
    let path = game.path.clone();
    let ctl = Ctl::default();
    ctl.set_progress(0, 80);
    let (_tx, messages) = std::sync::mpsc::channel();
    let mut app = App {
        entries: vec![game],
        selected: Some(0),
        ..Default::default()
    };
    app.game_jobs.insert(
        path.clone(),
        GameJob {
            kind: JobKind::Translate,
            ctl: ctl.clone(),
            started: std::time::Instant::now(),
            progress: progress::RunProgress::default(),
            messages,
            base_translated: 20,
            base_total: 100,
        },
    );
    ctl.bump(30, 30, 0);
    let ctx = egui::Context::default();
    app.pump(&ctx);
    let p = app.entries[0].progress.as_ref().unwrap();
    assert_eq!((p.translated, p.total, p.percent()), (50, 100, 50));
    theme::install(&ctx);
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(text.contains("50%"), "{text}");
}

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
fn translate_button_reads_configure_without_usable_model_and_opens_translator() {
    let mut app = App {
        entries: vec![entry("ConfigFixture", Status::NeedTranslate)],
        selected: Some(0),
        ..Default::default()
    };
    app.read_settings();
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let draw =
        |app: &mut App, events| ctx.run(egui::RawInput { events, ..screen() }, |ctx| app.draw(ctx));
    let out = draw(&mut app, vec![]);
    let text = said(&out);
    assert!(text.contains("Configure"), "{text}");
    let btn = text_center(&out, "Configure");
    activate_at(btn, |events| {
        draw(&mut app, events);
    });
    assert!(matches!(app.tab, Tab::Translator));
}

#[test]
fn boot_report_uses_error_banner_with_details_button() {
    let game = entry("BootErr", Status::Translated);
    let copy = workdir::copy_path_for(&game.path, "English");
    let mut report = runner::BootReport::default();
    report.problems.push("ReferenceError: boom".into());
    report.problems.push("TypeError: missing".into());
    let mut app = App {
        entries: vec![game],
        selected: Some(0),
        target: "English".into(),
        ..Default::default()
    };
    app.boot_reports.insert(copy, report);
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let draw =
        |app: &mut App, events| ctx.run(egui::RawInput { events, ..screen() }, |ctx| app.draw(ctx));
    let out = draw(&mut app, vec![]);
    let text = said(&out);
    assert!(
        text.contains("The game reported 2 errors during play."),
        "{text}"
    );
    assert!(text.contains("Details"), "{text}");
    assert!(!text.contains("ReferenceError: boom"), "{text}");
    let details = text_center(&out, "Details");
    activate_at(details, |events| {
        draw(&mut app, events);
    });
    let expanded = said(&draw(&mut app, vec![]));
    assert!(expanded.contains("ReferenceError: boom"), "{expanded}");
}

#[test]
fn header_eta_uses_total_remaining_across_all_sections() {
    use crate::pipeline::{CurrentWork, Section, SectionProgress, Sections};
    use std::time::Duration;

    let mut game = entry("MultiSec", Status::NeedTranslate);
    game.started = true;
    let path = game.path.clone();

    // Two sections have remaining lines: Story (300 left) and Other (600 left) = 900 total.
    // The current section's time_left says 5 min (only Story), while at 60 lines/min
    // the total remaining across both sections is 15 min.
    let mut sections = Sections::standard();
    *sections.count(Section::Story) = SectionProgress {
        section: Section::Story,
        done: 100,
        total: 400,
        queued: 0,
        failed: 0,
    };
    *sections.count(Section::Other) = SectionProgress {
        section: Section::Other,
        done: 0,
        total: 600,
        queued: 0,
        failed: 0,
    };
    sections.current = Some(CurrentWork {
        section: Section::Story,
        place: None,
        time_left: Some(Duration::from_secs(300)),
    });

    let ctl = Ctl::default();
    ctl.stage("batch 4/10");
    ctl.set_progress(4, 10);
    ctl.bump(4, 60, 0);
    ctl.preview_progress(&sections, 60, 960);

    let (_tx, messages) = std::sync::mpsc::channel();
    let mut app = App {
        entries: vec![game],
        selected: Some(0),
        ..Default::default()
    };
    let ctx = egui::Context::default();
    theme::install(&ctx);
    // Warm font rasterization before starting the wall-clock preview timers.
    let _ = ctx.run(screen(), |ctx| app.draw(ctx));
    app.game_jobs.insert(
        path.clone(),
        GameJob {
            kind: JobKind::Translate,
            ctl,
            started: std::time::Instant::now(),
            progress: progress::RunProgress::preview(60, 4),
            messages,
            base_translated: 100,
            base_total: 1000,
        },
    );
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(
        text.contains("Translating · about 15 min") && text.contains("60 lines/min"),
        "expected total ETA across Story + Other (15 min), got: {text}"
    );
    assert!(!text.contains("about 5 min"), "{text}");

    // Same for Auto fix: Screen (30 left) + Story (90 left) = 120 left at 60 lines/min = 2 min.
    app.game_jobs.clear();
    let mut idle_sections = Sections::standard();
    *idle_sections.count(Section::Story) = SectionProgress {
        section: Section::Story,
        done: 10,
        total: 100,
        queued: 0,
        failed: 0,
    };
    app.target = app.entries[0].target.clone();
    app.entries[0].progress = Some(library::Progress {
        total: 100,
        translated: 10,
        sections: idle_sections,
        ..Default::default()
    });
    let mut session = crate::autofix::Session::preview(path.clone(), 30, 60, 0);
    session.preview_state(false, false, (0, 0, 0), Duration::from_secs(60), &[]);
    app.auto_fix = Some(AutoFixState { session });
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(
        text.contains("Auto fix · about 2 min") && text.contains("60 lines/min"),
        "expected Auto fix total ETA across Screen + Story (2 min), got: {text}"
    );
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
                "gui::tests::library_detects_each_games_source_ignoring_global_source_language",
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
                "gui::tests::in_session_source_override_wins_for_autofix_editor_and_mode_switch",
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

#[test]
fn update_notice_busy_disables_restart_now_with_tooltip() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut app = App {
        job: Some(JobKind::Translate),
        ..Default::default()
    };
    app.update.state = update_notice::UpdateNotice::Ready {
        update: rpgt_core::update::AvailableUpdate {
            version: "5.0.0".into(),
            html_url: "https://github.com/Gauge/RPGT/releases/tag/v5.0.0".into(),
            archive: None,
            checksums_url: None,
            can_self_update: true,
        },
        staged_dir: PathBuf::from("/tmp/staged"),
    };

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0));
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ctx| app.draw(ctx),
    );
    let first = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ctx| app.draw(ctx),
    );
    let text = said(&first);
    assert!(text.contains("RPGT 5.0.0 is ready"), "got: {text}");
    assert!(text.contains("Restart now"), "got: {text}");
    assert!(text.contains("On next start"), "got: {text}");

    let btn_pos = first
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Restart now" => {
                Some(t.pos + t.galley.size() * 0.5)
            }
            _ => None,
        })
        .expect("Restart now button should be painted");

    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::PointerMoved(btn_pos)],
            time: Some(1.0),
            ..Default::default()
        },
        |ctx| app.draw(ctx),
    );
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            time: Some(2.0),
            ..Default::default()
        },
        |ctx| app.draw(ctx),
    );
    let hovered = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            time: Some(3.0),
            ..Default::default()
        },
        |ctx| app.draw(ctx),
    );
    let hover_text = said(&hovered);
    assert!(
        hover_text.contains("Finish or stop the running game and translation first"),
        "expected busy tooltip when hovering disabled Restart now, got: {hover_text}"
    );
}

#[test]
fn update_notice_later_hides_for_this_session_only() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut app = App::default();
    let cfg_before = app.cfg.clone();
    app.update.state = update_notice::UpdateNotice::Available(rpgt_core::update::AvailableUpdate {
        version: "5.0.0".into(),
        html_url: "https://github.com/Gauge/RPGT/releases/tag/v5.0.0".into(),
        archive: None,
        checksums_url: None,
        can_self_update: true,
    });

    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0));
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ctx| app.draw(ctx),
    );
    let first = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ctx| app.draw(ctx),
    );
    let text = said(&first);
    assert!(text.contains("RPGT 5.0.0 is available"), "got: {text}");
    assert!(text.contains("Install"), "got: {text}");
    assert!(text.contains("Later"), "got: {text}");
    assert!(text.contains("What's new"), "got: {text}");

    let later_pos = first
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "Later" => {
                Some(t.pos + t.galley.size() * 0.5)
            }
            _ => None,
        })
        .expect("Later button should be painted");

    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            events: vec![
                egui::Event::PointerMoved(later_pos),
                egui::Event::PointerButton {
                    pos: later_pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: later_pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        },
        |ctx| app.draw(ctx),
    );

    assert!(matches!(
        app.update.state,
        update_notice::UpdateNotice::Hidden
    ));
    assert_eq!(app.cfg, cfg_before, "Later must not persist anything");
}

#[test]
fn update_notice_toggle_off_makes_zero_requests() {
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let hits_c = Arc::clone(&hits);
    let stop_c = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        while !stop_c.load(Ordering::Relaxed) {
            if listener.accept().is_ok() {
                hits_c.fetch_add(1, Ordering::Relaxed);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    });

    let ctx = egui::Context::default();
    let mut app = App::default();
    app.cfg.insert(
        rpgt_core::update::CHECK_FOR_UPDATES_KEY.into(),
        false.into(),
    );
    app.update
        .set_test_endpoints(&format!("http://127.0.0.1:{port}"));
    app.update.start_check(&app.cfg, &ctx);
    std::thread::sleep(std::time::Duration::from_millis(80));
    stop.store(true, Ordering::Relaxed);
    let _ = server.join();
    assert_eq!(
        hits.load(Ordering::Relaxed),
        0,
        "check_for_updates=false must make zero network requests"
    );
}

#[test]
fn update_notice_cant_self_update_renders_download_page_action() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut app = App::default();
    app.update.state = update_notice::UpdateNotice::CantSelfUpdate {
        version: "5.0.0".into(),
        html_url: "https://github.com/Gauge/RPGT/releases/tag/v5.0.0".into(),
    };
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280.0, 800.0));
    let _ = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ctx| app.draw(ctx),
    );
    let out = ctx.run(
        egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        },
        |ctx| app.draw(ctx),
    );
    let text = said(&out);
    assert!(text.contains("RPGT 5.0.0 is available"), "got: {text}");
    assert!(
        text.contains("RPGT can't update its own folder here."),
        "got: {text}"
    );
    assert!(text.contains("Open download page"), "got: {text}");
    assert!(text.contains("Later"), "got: {text}");
}
