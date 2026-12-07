//! Model picker, connections, settings autosave, licences, and downloads tests.

use super::*;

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
                "gui::tests::models_and_settings::autosave_writes_only_the_changed_setting",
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

#[test]
fn choosing_a_model_while_translating_switches_the_running_job() {
    if std::env::var_os("RPGMRT_GUI_SWITCH_SUBPROCESS").is_none() {
        let root = std::env::temp_dir().join(format!("rpgt-gui-switch-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::models_and_settings::choosing_a_model_while_translating_switches_the_running_job",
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

#[test]
fn a_licence_with_conditions_is_accepted_before_its_download_and_remembered() {
    if std::env::var_os("RPGMRT_GUI_LICENCE_SUBPROCESS").is_none() {
        let root = std::env::temp_dir().join(format!("rpgt-gui-licence-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::tests::models_and_settings::a_licence_with_conditions_is_accepted_before_its_download_and_remembered",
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
