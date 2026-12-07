//! Copy mode and on-screen translation mode switching tests.

use super::*;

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
                "gui::tests::translation_modes::a_failed_switch_keeps_translate_on_screen_only",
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
                "gui::tests::translation_modes::the_game_copy_toggle_switches_both_ways_and_asks_once_for_outside_changes",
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
            include_bytes!("../../../../../tests/fixtures/windows_program.bin"),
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
                "gui::tests::translation_modes::the_on_screen_toggle_switches_only_the_plugin_mode_and_keeps_saves",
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
        include_bytes!("../../../../../tests/fixtures/windows_program.bin"),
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
