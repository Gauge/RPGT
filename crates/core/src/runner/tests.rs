use super::*;
use crate::activity::{Category, Filter};
use serde_json::json;

#[cfg(target_os = "linux")]
#[test]
fn unity_log_watch_uses_the_copy_when_the_original_is_missing() {
    let dir = crate::runtime::tests::TestHome::new();
    let copy = dir.path().join("copy");
    let data = copy.join("Fixture_Data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("app.info"), "Example Company\nExample Product\n").unwrap();
    let game = crate::detect::Game {
        path: dir.path().join("absent"),
        engine: EngineKind::Unity,
        exe: None,
        title: String::new(),
        js_base: String::new(),
        data_base: "Fixture_Data".into(),
    };
    let info = unity_play_info(&copy, &game);
    let mut watch = unity::failures::Watch::new(&copy, &info, Default::default());
    let log = copy.join(".proton/pfx/drive_c/users/steamuser/AppData/LocalLow/Example Company/Example Product/Player.log");
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(
        &log,
        "Input System module state changed to: Initialized.\nCrash!!!\n",
    )
    .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&log)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(1)),
        )
        .unwrap();
    let failure = watch
        .check()
        .expect("the copied game's crash should be visible");
    assert!(failure.details.contains("Player.log"));
    assert_eq!(failure.sentence, "The game crashed.");
}

#[test]
fn the_gamescope_setting_without_gamescope_launches_a_normal_window() {
    let on = LaunchOptions {
        gamescope: true,
        gamescope_fullscreen: true,
        ..LaunchOptions::default()
    };
    let (opts, fell_back) = without_missing_gamescope(&on, false);
    assert!(fell_back);
    assert!(!opts.gamescope && !opts.gamescope_fullscreen);
    let (opts, fell_back) = without_missing_gamescope(&on, true);
    assert!(!fell_back && opts.gamescope && opts.gamescope_fullscreen);
    // A headless check needs gamescope; it keeps the setting and fails
    // with the plain reason instead of opening a window.
    let headless = LaunchOptions {
        headless: true,
        ..on
    };
    let (opts, fell_back) = without_missing_gamescope(&headless, false);
    assert!(!fell_back && opts.gamescope);
    let off = LaunchOptions::default();
    assert!(!without_missing_gamescope(&off, false).1);
}

#[test]
#[cfg(target_os = "linux")]
fn stop_ends_a_first_start_at_once() {
    use std::os::unix::process::CommandExt;

    let dir = crate::runtime::tests::TestHome::new();
    let copy = dir.path();
    std::fs::write(copy.join("GameAssembly.dll"), "MZ").unwrap();
    let stop = AtomicBool::new(false);
    let opts = LaunchOptions {
        stop: Some(&stop),
        ..Default::default()
    };
    let path = copy.join("errors");
    let errors = path.clone();
    append_event(&path, "first", "start", json!({})).unwrap();
    let mut pid = 0;
    let began = Instant::now();
    let ended = prepare_first_start(copy, &opts, |_| {
        let process = GameProcess::spawn(
            std::process::Command::new("sleep")
                .arg("30")
                .process_group(0),
            false,
            None,
            move |_, stopped| {
                assert!(stopped);
                append_event(&errors, "first", "exit", json!({})).unwrap();
            },
        )?;
        pid = process.pid();
        stop.store(true, Ordering::Relaxed);
        Ok(RunningGame {
            process,
            activity_game: GameRef {
                path: copy.into(),
                title: "Synthetic".into(),
            },
            errors: path,
            run: "first".into(),
            started: Instant::now(),
            emitted: HashSet::new(),
            manual_game_gpu: None,
            link_problems: None,
            unity: None,
            failures: None,
        })
    });
    assert_eq!(
        ended.unwrap_err().to_string(),
        "The game's start was stopped."
    );
    assert!(began.elapsed() < Duration::from_secs(10));
    assert!(!crate::platform::linux::process_running(pid));
}

#[test]
fn a_unity_failure_is_the_headline_of_the_report() {
    let dir = crate::runtime::tests::TestHome::new();
    let watch = unity::failures::Watch::new(dir.path(), "", Default::default());
    // The file's time may be a little behind the clock.
    std::thread::sleep(Duration::from_millis(50));
    std::fs::create_dir(dir.path().join("BepInEx")).unwrap();
    let error = "[Error  :XUnity.AutoTranslator] SPAM DETECTED: x. Shutting down plugin.\n";
    std::fs::write(dir.path().join("BepInEx/LogOutput.log"), error).unwrap();
    let mut report = BootReport {
        unwatched: true,
        ..Default::default()
    };
    report.add_failure(Some(&std::sync::Arc::new(std::sync::Mutex::new(watch))));
    let sentence = "The translation tools stopped. Start the game again.";
    assert_eq!(report.summary(), sentence);
    assert!(report.has_errors());
    assert!(report.problems[0].contains("SPAM DETECTED"));
}

#[test]
#[cfg(target_os = "linux")]
fn manual_game_gpu_recovers_once_from_a_webgl_startup_failure() {
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    activity::with_test_session(|activity| {
        let path = std::env::temp_dir().join(format!("rpgt-play-webgl-{}", std::process::id()));
        std::fs::File::create_new(&path).unwrap();
        let game = GameRef {
            path: "/games/Synthetic".into(),
            title: "Synthetic".into(),
        };
        let unsupported = "Error\nYour browser does not support WebGL.";
        for (case, message, already_booted, diagnostic, expected) in [
            ("webgl", unsupported, false, false, 2),
            ("other", "Error\nData file is missing.", false, false, 1),
            ("after-title", unsupported, true, false, 1),
            ("diagnostic", unsupported, false, true, 1),
        ] {
            let opts = LaunchOptions {
                game_gpu: Some("selected-gpu"),
                translating_gpu: Some("translation-gpu"),
                diagnostic,
                ..Default::default()
            };
            let first_finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let mut attempts = 0;
            let mut log = Vec::new();
            let result = launch_with_gpu_recovery(
                &opts,
                &mut |line| log.push(line.to_owned()),
                |opts, _| {
                    attempts += 1;
                    let run = format!("{case}-{attempts}");
                    let is_first = attempts == 1;
                    let gpu = if !is_first {
                        assert!(first_finished.load(std::sync::atomic::Ordering::Acquire));
                        assert_eq!(opts.game_gpu, None);
                        assert_eq!(opts.translating_gpu, None);
                        append_event(&path, &run, "boot", json!({}))?;
                        None
                    } else {
                        assert_eq!(opts.game_gpu, Some("selected-gpu"));
                        append_event(&path, &run, "engine_error", json!({"message": message}))?;
                        if already_booted {
                            append_event(&path, &run, "boot", json!({}))?;
                        }
                        Some("Test Radeon".to_owned())
                    };
                    let errors = path.clone();
                    let run_id = run.clone();
                    let first_finished = first_finished.clone();
                    let seconds = if message == unsupported || attempts == 2 {
                        "5"
                    } else {
                        "0"
                    };
                    let process = GameProcess::spawn(
                        Command::new("sleep").arg(seconds).process_group(0),
                        false,
                        None,
                        move |_, _| {
                            append_event(&errors, &run_id, "exit", json!({})).unwrap();
                            if is_first {
                                first_finished.store(true, std::sync::atomic::Ordering::Release);
                            }
                        },
                    )?;
                    Ok(RunningGame {
                        process,
                        activity_game: game.clone(),
                        errors: path.clone(),
                        run,
                        started: Instant::now(),
                        emitted: HashSet::new(),
                        manual_game_gpu: gpu,
                        link_problems: None,
                        unity: None,
                        failures: None,
                    })
                },
            )
            .unwrap();
            result.stop();
            result.finish().unwrap();
            assert_eq!(attempts, expected, "{case}");
            assert_eq!(log.len(), usize::from(expected == 2), "{case}");
        }
        std::fs::remove_file(path).unwrap();
        let rows = activity.query(&Filter::default());
        let retries = rows
            .iter()
            .filter(|row| row.kind.to_string().contains("Retrying with the desktop"))
            .collect::<Vec<_>>();
        assert_eq!(retries.len(), 1);
        assert_eq!(retries[0].game.as_ref(), Some(&game));
        assert!(retries[0].kind.to_string().contains("Test Radeon"));
    });
}

#[test]
fn play_display_filters_presets_and_normalizes_saved_modes() {
    let native = Some(crate::platform::DisplayMode {
        size: (1700, 1000),
        refresh: 143,
    });
    let defaults = PlayDisplay::new(native, &crate::config::defaults());
    assert_eq!(
        defaults.resolutions,
        [
            (1280, 720),
            (1280, 800),
            (1366, 768),
            (1600, 900),
            (1700, 1000)
        ]
    );
    assert_eq!(defaults.size, (1280, 720));
    assert_eq!(defaults.refresh, 144);

    let old =
        serde_json::json!({"launch_width": 1610, "launch_height": 900, "launch_refresh": 158});
    let normalized = PlayDisplay::new(native, &serde_json::from_value(old).unwrap());
    assert_eq!(normalized.size, (1600, 900));
    assert_eq!(normalized.refresh, 165);
    let exact =
        serde_json::json!({"launch_width": 1700, "launch_height": 1000, "launch_refresh": 90});
    let selected = PlayDisplay::new(native, &serde_json::from_value(exact).unwrap());
    assert_eq!(selected.size, (1700, 1000));
    assert_eq!(selected.refresh, 90);

    let fallback = PlayDisplay::new(None, &crate::config::defaults());
    assert_eq!(fallback.resolutions, PlayDisplay::RESOLUTIONS);
    assert_eq!(fallback.size, (1280, 720));
    assert_eq!(fallback.refresh, 60);
    let small = PlayDisplay::new(
        Some(crate::platform::DisplayMode {
            size: (1024, 600),
            refresh: 75,
        }),
        &crate::config::defaults(),
    );
    assert_eq!(small.resolutions, [(1024, 600)]);
    assert_eq!(small.size, (1024, 600));
}

#[test]
fn a_new_run_survives_an_interrupted_game_log_record() {
    let path =
        std::env::temp_dir().join(format!("rpgt-interrupted-game-log-{}", std::process::id()));
    let torn = b"{\"v\":1,\"run\":\"older\",\"message\":\"\xe3";
    std::fs::write(&path, torn).unwrap();
    append_event(&path, "test", "start", json!({})).unwrap();
    append_event(&path, "test", "boot", json!({})).unwrap();
    append_event(&path, "test", "exit", json!({})).unwrap();
    let boot = report(&path, "test", true);
    let bytes = std::fs::read(&path).unwrap();
    std::fs::remove_file(path).unwrap();

    assert_eq!(&bytes[..torn.len()], torn);
    assert_eq!(bytes[torn.len()], b'\n');
    let boot = boot.unwrap();
    assert!(boot.title_started && !boot.has_errors());
    let rows = explore::read_log_records(bytes.as_slice(), "test").unwrap();
    assert_eq!(rows.len(), 3);
}

#[test]
fn wine_exception_and_game_prompt_flow_through_typed_activity() {
    activity::with_test_session(|activity| {
        let path =
            std::env::temp_dir().join(format!("rpgt-wine-diagnostics-{}", std::process::id()));
        std::fs::File::create_new(&path).unwrap();
        append_event(
            &path,
            "test",
            "prompt",
            json!({
                "message": "Choose a name", "scene": "Scene_Title",
                "path": "js/plugins/Test.js", "dialog": "test-dialog"
            }),
        )
        .unwrap();
        let pending = report(&path, "test", false).unwrap();
        assert!(pending.blocked_on_popup());
        assert!(!pending.has_errors());

        append_event(
            &path,
            "test",
            "dialog_closed",
            json!({"dialog": "test-dialog", "answer": null}),
        )
        .unwrap();
        append_event(&path, "test", "boot", json!({})).unwrap();
        let stderr = [
            "not a diagnostic",
            "wine: Unhandled exception: access fault",
            "1024.160:009e:0030:trace: irrelevant",
            "1024.160:009e:0030:wine: Unhandled exception: access fault",
        ]
        .join("\n");
        record_wine_errors(stderr.as_bytes(), &path, "test", &mut HashSet::new()).unwrap();
        append_event(&path, "test", "exit", json!({})).unwrap();
        let report = report(&path, "test", true).unwrap();
        std::fs::remove_file(path).unwrap();
        assert!(report.title_started);
        assert!(!report.blocked_on_popup());
        assert!(report.has_errors());
        assert_eq!(report.notices.len(), 2);

        let game = GameRef {
            path: "/games/Game".into(),
            title: "Synthetic".into(),
        };
        let copy = Path::new("/games/WorkingCopy");
        let mut emitted = HashSet::new();
        report.record_activity(&game, copy, &mut emitted, true);
        report.record_activity(&game, copy, &mut emitted, true);
        let rows = activity.query(&Filter::default());
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row.game.as_ref(), Some(&game));
            assert_eq!(row.working_copy.as_deref(), Some(copy));
            let text = row.kind.to_string();
            match row.kind.category() {
                Category::Gameplay => {
                    assert!(text.contains(
                        "Choose a name · Answer: cancelled · Scene_Title · js/plugins/Test.js"
                    ));
                    let encoded = serde_json::to_string(&*row).unwrap();
                    let decoded: activity::ActivityEvent = serde_json::from_str(&encoded).unwrap();
                    assert_eq!(decoded, *row);
                }
                Category::Problem => {
                    assert!(text.contains("wine: Unhandled exception: access fault"))
                }
                category => panic!("unexpected category: {category:?}"),
            }
        }
    });
}
