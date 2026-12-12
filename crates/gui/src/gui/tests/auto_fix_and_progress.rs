//! Auto-fix progress, ETA estimates, status indicators, and stop controls tests.

use super::*;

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
        app.auto_fix_preview = Some(AutoFixState {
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

#[test]
fn game_page_counts_only_unsettled_screen_keys_after_auto_fix_closes() {
    use crate::autofix::{seen::SeenList, BatchResult, Session};
    use crate::text::text_key;

    let home = crate::test_home::TestHome::new();
    let path = home.path().to_path_buf();
    let mut row = entry("Synthetic queue", Status::NeedTranslate);
    row.path = path.clone();
    let mut app = App {
        entries: vec![row],
        selected: Some(0),
        source: "Japanese".into(),
        target: "English".into(),
        ..App::default()
    };
    let pair = PairKey::new(path.clone(), "Japanese", "English");
    let queue_path = SeenList::queue_path(&pair.path, &pair.source, &pair.target).unwrap();
    std::fs::create_dir_all(queue_path.parent().unwrap()).unwrap();
    let mut session = Session::preview(path.clone(), 4, 0, 0);
    session.preview_state(true, false, (0, 0, 0), std::time::Duration::ZERO, &[]);
    let batch = session.queue.take_batch();
    assert_eq!(batch.len(), 4);
    std::fs::write(
        queue_path,
        serde_json::json!({"v": 1, "pending": batch.iter().map(|item| text_key(&item.text)).collect::<Vec<_>>()}).to_string(),
    ).unwrap();
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let draw = |app: &mut App| said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    app.refresh_pair_disk_now_for_test(&pair);
    let before = draw(&mut app);
    assert!(before.contains("4 queued"), "{before}");

    session
        .finish_batch(&BatchResult {
            fixed: vec![batch[0].text.clone(), batch[1].text.clone()],
            not_needed: vec![batch[2].text.clone()],
            failed: vec![batch[3].text.clone()],
            ..Default::default()
        })
        .unwrap();
    app.auto_fix_preview = Some(AutoFixState { session });
    app.end_auto_fix();
    await_auto_fix(&mut app);
    assert_eq!(
        crate::observe::queued(&path, &pair.source, &pair.target).unwrap(),
        [text_key(&batch[3].text)].into_iter().collect(),
    );
    app.refresh_pair_disk_now_for_test(&pair);
    let after = draw(&mut app);
    assert!(after.contains("1 queued"), "{after}");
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
    app.auto_fix_preview = Some(AutoFixState {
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
        app.auto_fix_preview = Some(AutoFixState { session });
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
        let state = app.auto_fix_preview.as_mut().unwrap();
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
        assert!(!app.auto_fix_preview.as_ref().unwrap().session.stopped);
        let continued = log.query(&crate::activity::Filter {
            category: None,
            game: Some(&game),
            text: "Auto fix continued",
        });
        assert_eq!(continued.len(), 1);

        // 3 · The game closed: the seen lines are finished without it.
        app.auto_fix_preview
            .as_mut()
            .unwrap()
            .session
            .game_closed(false);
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
        app.auto_fix_preview = None;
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
        seen.test_flush();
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
    app.auto_fix_preview = Some(AutoFixState { session });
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
        app.auto_fix_preview.as_ref().unwrap().session.stopped,
        "Auto fix stops"
    );
    assert!(app.stopped_translate.contains(&path));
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
    app.auto_fix_preview = Some(AutoFixState { session });
    app.end_auto_fix();
    let ctx = egui::Context::default();
    app.pump(&ctx);
    assert!(
        app.auto_fix_pending(),
        "the held writer still owns the session"
    );
    assert!(!app.action_available(game_page::Action::Continue));
    app.continue_auto_fix();
    assert!(app.auto_fix_pending());
    assert!(app.auto_fix_for(&g.path).is_none_or(|view| !view.running));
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
    assert_eq!(app.auto_fix_for(&g.path).unwrap().seen, 1);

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
    app.auto_fix_preview = Some(AutoFixState { session });
    let text = said(&ctx.run(screen(), |ctx| app.draw(ctx)));
    assert!(
        text.contains("Auto fix · about 2 min") && text.contains("60 lines/min"),
        "expected Auto fix total ETA across Screen + Story (2 min), got: {text}"
    );
}
