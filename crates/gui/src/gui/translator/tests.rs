use super::*;
use serde_json::json;

fn thinking_test_home(test: &str) -> bool {
    const CHILD: &str = "RPGMRT_GUI_THINKING_SUBPROCESS";
    if std::env::var_os(CHILD).is_some() {
        return true;
    }
    let home = crate::test_home::TestHome::new();
    let (_, module) = module_path!().split_once("::").unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("{module}::{test}")])
        .env(CHILD, "1")
        .env("RPGMRT_HOME", home.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    false
}

fn thinking_test_app(model: &str) -> App {
    let mut app = App::default();
    let profile = Connection {
        id: "fixture-ext".into(),
        name: "Fixture PC".into(),
        address: "http://fixture.invalid".into(),
        model: model.into(),
        price_per_million: None,
        has_key: false,
        thinking: None,
    };
    app.cfg
        .insert(TRANSLATOR_KEY.into(), Translator::Endpoint.setting());
    app.cfg
        .insert("api_url".into(), "http://fixture.invalid".into());
    app.cfg.insert("model".into(), model.into());
    app.cfg
        .insert("active_connection".into(), "fixture-ext".into());
    app.cfg
        .insert("connections".into(), serde_json::json!([profile]));
    app.cfg.translation.no_thinking = Some(true);
    app.translator.tab = SourceTab::External;
    app.translator.tested = true;
    app.translator
        .connection_models_fetched
        .insert("fixture-ext".into());
    app
}

fn save_thinking_fixture(app: &App, knob: Option<Value>) {
    let mut profile = provider::Profile {
        base: app.cfg.connection.api_url.clone().unwrap(),
        model: app.cfg.connection.model.clone().unwrap(),
        think_knob: knob,
        ..Default::default()
    };
    let version = profile.to_value()["verdict_version"].clone();
    profile.verified.insert("reason_probe".into(), version);
    provider::store_profile(&profile);
}

fn draw_external_tab(
    ctx: &egui::Context,
    app: &mut App,
    events: Vec<egui::Event>,
) -> Vec<(String, egui::Rect)> {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        events,
        ..Default::default()
    };
    ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            app.in_use_strip(ui);
            app.external_tab(ui);
        });
    })
    .shapes
    .into_iter()
    .filter_map(|shape| match shape.shape {
        egui::Shape::Text(text) => Some((
            text.galley.text().to_owned(),
            egui::Rect::from_min_size(text.pos, text.galley.size()),
        )),
        _ => None,
    })
    .collect()
}

fn thinking_text(painted: &[(String, egui::Rect)], label: &str) -> egui::Rect {
    painted
        .iter()
        .rfind(|(text, _)| text == label)
        .unwrap_or_else(|| panic!("missing {label} in {painted:?}"))
        .1
}

fn click_external_text(ctx: &egui::Context, app: &mut App, position: egui::Pos2) {
    for pressed in [true, false] {
        draw_external_tab(
            ctx,
            app,
            vec![
                egui::Event::PointerMoved(position),
                egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
}

#[test]
fn thinking_dropdown_draws_levels_a_switch_or_nothing_per_connection() {
    if !thinking_test_home("thinking_dropdown_draws_levels_a_switch_or_nothing_per_connection") {
        return;
    }
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut app = thinking_test_app("fixture-model");

    // No probe yet: THINKING column header is present, row shows "—",
    // and the global Thinking menu is gone from IN USE.
    let painted = draw_external_tab(&ctx, &mut app, vec![]);
    thinking_text(&painted, "THINKING");
    assert!(!painted.iter().any(|(text, _)| text == "Thinking"));
    assert!(!painted.iter().any(|(text, _)| text == "Off"));

    // Probed with levels: defaults to Off and lists Off..Extra high.
    save_thinking_fixture(&app, Some(json!({"reasoning_effort": "none"})));
    let painted = draw_external_tab(&ctx, &mut app, vec![]);
    click_external_text(&ctx, &mut app, thinking_text(&painted, "Off").center());
    let popup = draw_external_tab(&ctx, &mut app, vec![]);
    for level in ["Off", "Low", "Medium", "High", "Extra high"] {
        thinking_text(&popup, level);
    }

    // Probed with On/Off switch: shows only Off and On.
    let switch_ctx = egui::Context::default();
    theme::install(&switch_ctx);
    save_thinking_fixture(&app, Some(json!({"think": false})));
    let painted = draw_external_tab(&switch_ctx, &mut app, vec![]);
    click_external_text(
        &switch_ctx,
        &mut app,
        thinking_text(&painted, "Off").center(),
    );
    let popup = draw_external_tab(&switch_ctx, &mut app, vec![]);
    thinking_text(&popup, "On");
    assert!(!popup.iter().any(|(text, _)| text == "Low"));

    // Disabled while busy.
    app.job = Some(JobKind::Probe);
    let busy_ctx = egui::Context::default();
    theme::install(&busy_ctx);
    let painted = draw_external_tab(&busy_ctx, &mut app, vec![]);
    click_external_text(&busy_ctx, &mut app, thinking_text(&painted, "Off").center());
    let after = draw_external_tab(&busy_ctx, &mut app, vec![]);
    assert!(!after.iter().any(|(text, _)| text == "On"));
}

#[test]
fn per_connection_thinking_saves_independently_and_keeps_existing_config() {
    if !thinking_test_home("per_connection_thinking_saves_independently_and_keeps_existing_config")
    {
        return;
    }
    let conn_a = Connection {
        id: "conn-a".into(),
        name: "Server A".into(),
        address: "http://server-a.example:8080".into(),
        model: "model-a".into(),
        price_per_million: None,
        has_key: false,
        thinking: None,
    };
    let conn_b = Connection {
        id: "conn-b".into(),
        name: "Server B".into(),
        address: "http://server-b.example:8080".into(),
        model: "model-b".into(),
        price_per_million: None,
        has_key: false,
        thinking: None,
    };
    // Existing config: global no_thinking=false, thinking_effort="high",
    // no per-connection thinking field yet.
    let mut init = Map::new();
    init.insert(
        "connections".into(),
        serde_json::json!([conn_a.clone(), conn_b.clone()]),
    );
    init.insert("active_connection".into(), "conn-a".into());
    init.insert(TRANSLATOR_KEY.into(), Translator::Endpoint.setting());
    init.insert("no_thinking".into(), false.into());
    init.insert("thinking_effort".into(), "high".into());
    config::save_config(&init).unwrap();

    let loaded = config::try_load_config().unwrap();
    assert_eq!(loaded.translation.no_thinking, Some(false));
    assert_eq!(loaded.translation.thinking_effort.as_deref(), Some("high"));

    // Switching to conn-b defaults conn-b to Off while preserving conn-a's "high".
    config::select_connection("conn-b").unwrap();
    let after_switch = config::try_load_config().unwrap();
    assert_eq!(after_switch.translation.no_thinking, Some(true));
    let profiles = config::connections(&after_switch).unwrap();
    assert_eq!(
        profiles
            .iter()
            .find(|p| p.id == "conn-a")
            .and_then(|p| p.thinking.as_deref()),
        Some("high")
    );

    // Setting conn-b's thinking to "low" persists per connection and updates active cfg.
    config::save_connection_thinking(conn_b, "low").unwrap();
    let after_low = config::try_load_config().unwrap();
    assert_eq!(after_low.translation.no_thinking, Some(false));
    assert_eq!(
        after_low.translation.thinking_effort.as_deref(),
        Some("low")
    );

    // Switching back to conn-a restores "high".
    config::select_connection("conn-a").unwrap();
    let back_a = config::try_load_config().unwrap();
    assert_eq!(back_a.translation.no_thinking, Some(false));
    assert_eq!(back_a.translation.thinking_effort.as_deref(), Some("high"));
}

#[test]
fn connection_model_dropdown_switches_active_model_and_keeps_selected_when_unfetched() {
    if !thinking_test_home(
        "connection_model_dropdown_switches_active_model_and_keeps_selected_when_unfetched",
    ) {
        return;
    }
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut app = thinking_test_app("model-one");
    let saved = config::connections(&app.cfg).unwrap();
    config::save_connection(saved[0].clone(), "").unwrap();

    // When no model list was fetched, the selected model stays visible in the dropdown.
    let painted = draw_external_tab(&ctx, &mut app, vec![]);
    thinking_text(&painted, "model-one");

    // When models are fetched, choosing another switches the active model.
    app.translator.connection_models.insert(
        "fixture-ext".into(),
        vec!["model-one".into(), "model-two".into()],
    );
    let painted = draw_external_tab(&ctx, &mut app, vec![]);
    click_external_text(
        &ctx,
        &mut app,
        thinking_text(&painted, "model-one").center(),
    );
    let popup = draw_external_tab(&ctx, &mut app, vec![]);
    click_external_text(&ctx, &mut app, thinking_text(&popup, "model-two").center());
    assert_eq!(app.cfg.connection.model.as_deref(), Some("model-two"));
    let disk = config::try_load_config().unwrap();
    assert_eq!(disk.connection.model.as_deref(), Some("model-two"));
}

#[test]
fn picker_availability_toggles_path_fields_and_applies_picked_paths() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let mut app = App::default();

    let render_settings_and_gguf = |app: &mut App| -> Vec<String> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 900.0),
            )),
            ..Default::default()
        };
        let hw = crate::runtime::Hardware::preview("desktop");
        ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                app.folders(ui);
                app.your_models(ui, &hw, None);
            });
        })
        .shapes
        .into_iter()
        .filter_map(|s| match s.shape {
            egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
            _ => None,
        })
        .collect()
    };

    // No picker available: manual path fields are shown.
    app.picker_available = Some(false);
    let fallback = render_settings_and_gguf(&mut app);
    assert!(fallback.iter().any(|t| t.contains("Path to a game folder")));
    assert!(fallback.iter().any(|t| t.contains("Path to a .gguf file")));

    // Picker available: manual path fields are hidden, buttons stay visible.
    app.picker_available = Some(true);
    let with_picker = render_settings_and_gguf(&mut app);
    assert!(!with_picker
        .iter()
        .any(|t| t.contains("Path to a game folder")));
    assert!(!with_picker
        .iter()
        .any(|t| t.contains("Path to a .gguf file")));
    assert!(with_picker.iter().any(|t| t.contains("Add folder")));
    assert!(with_picker.iter().any(|t| t.contains("Add GGUF file")));

    // Receiving a picked folder triggers the library folder check immediately.
    app.picking_folder = true;
    let _ = app
        .tx
        .send(Msg::FolderPicked(Some(PathBuf::from("/tmp/example-games"))));
    app.pump(&ctx);
    assert!(!app.picking_folder);
    assert!(app.checking_library_folder);

    // Receiving a picked GGUF populates the path and clears picking_gguf.
    app.picking_gguf = true;
    let _ = app.tx.send(Msg::GgufPicked(Some(PathBuf::from(
        "/tmp/example-model.gguf",
    ))));
    app.pump(&ctx);
    assert!(!app.picking_gguf);
    assert_eq!(app.translator.own.input, "/tmp/example-model.gguf");
}

#[test]
fn quality_column_shows_only_when_pair_has_scores() {
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let render = |source: &str, target: &str| -> Vec<String> {
        let mut app = App::default();
        app.translator.hardware = Some(Arc::new(Hardware::preview("desktop")));
        app.source = source.into();
        app.target = target.into();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 1100.0),
            )),
            ..Default::default()
        };
        ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                app.self_host(ui);
            });
        })
        .shapes
        .into_iter()
        .filter_map(|s| match s.shape {
            egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
            _ => None,
        })
        .collect()
    };

    // Japanese -> English has quality scores: QUALITY column is shown.
    let ja_en = render("Japanese", "English");
    assert!(ja_en.iter().any(|t| t == "QUALITY"), "{ja_en:?}");

    // Russian -> English has no quality scores: QUALITY column is hidden.
    let ru_en = render("Russian", "English");
    assert!(!ru_en.iter().any(|t| t == "QUALITY"), "{ru_en:?}");
}

#[test]
fn default_pair_uses_the_most_common_known_source_and_counts_aliases_together() {
    let entry = |source: Option<&str>, supported| Entry {
        path: PathBuf::from("synthetic"),
        name: String::new(),
        engine: crate::engine::EngineKind::Unknown,
        title: String::new(),
        progress: None,
        source: source.map(str::to_owned),
        target: "English".into(),
        supported,
        note: String::new(),
        status: library::Status::NeedTranslate,
        copy: None,
        is_copy: false,
        started: false,
        last_started: None,
        package_nw: false,
        native_linux: false,
        il2cpp: false,
    };
    let entries = [
        entry(Some("ja"), true),
        entry(Some("日本語"), true),
        entry(Some("Korean"), true),
        entry(Some("Korean"), false),
        entry(None, true),
    ];
    assert_eq!(
        crate::lang::canonical_lang_key(&default_pair_source(&entries, "French")),
        "japanese"
    );
    assert_eq!(default_pair_source(&[], "French"), "French");
    assert_eq!(default_pair_source(&[], "auto"), "");
}

#[cfg(target_os = "linux")]
#[test]
fn test_active_accepts_a_ready_pipe_sidecar() {
    use std::os::unix::fs::PermissionsExt;

    let home = crate::test_home::TestHome::new();
    let script = home.path().join("sidecar");
    std::fs::write(&script, "#!/bin/bash\nprintf RCT1\nIFS= read -r command\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    let id = "quickmt-ja-en-v2";
    let mut app = App::default();
    let hardware = Arc::new(Hardware::default());
    app.cfg.insert(
        config::TRANSLATOR_KEY.into(),
        Translator::Managed(id).setting(),
    );
    app.translator.hardware = Some(hardware.clone());
    let session = runtime::ManagedSession::with_fixture_server(script);
    session
        .ensure(home.path(), id, &hardware, app.cpu_only(), |_| {
            ControlFlow::Continue(())
        })
        .unwrap();
    app.translator.session = Arc::new(session);
    app.test_active();
    let ctx = egui::Context::default();
    let started = Instant::now();
    while app.job.is_some() && started.elapsed() < Duration::from_secs(5) {
        app.pump(&ctx);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(app.translator.tested, "{:?}", app.settings_error);
}

#[test]
fn a_model_that_cannot_fit_disables_download() {
    let model = runtime::catalogue_model("gemma-4-12b").unwrap();
    let hardware = Hardware::preview("cpu");
    assert!(!can_download(model, &hardware, false));
    let mut app = App::default();
    app.translator.hardware = Some(hardware.into());
    app.download_model(model);
    assert!(app.job.is_none());
    assert!(app.translator.download.is_none());
    assert!(can_download(model, &Hardware::preview("laptop"), false));
}

#[test]
fn self_host_draws_the_selected_pairs_in_quality_order_and_puts_unrunnable_models_last() {
    let ctx = egui::Context::default();
    let mut app = App::default();
    // A replaced model is listed only where its download is complete.
    let store = DownloadStore::new(config::app_dir());
    let entries: Vec<_> = runtime::catalogue_models()
        .unwrap()
        .filter(|entry| store.offered(entry))
        .map(|entry| entry.display_name.as_str())
        .collect();
    let mut draw = |source: &str, target: &str, hardware: Hardware| {
        app.translator.pair_source = Some(source.into());
        app.translator.pair_target = Some(target.into());
        app.translator.hardware = Some(Arc::new(hardware));
        app.translator.speed_data = Some((
            Instant::now(),
            Resources {
                free_vram_bytes: Some(15 << 30),
                free_ram_bytes: Some(64 << 30),
                cpu_cores: 16,
            },
            Ok(History::default()),
        ));
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        };
        let out = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.self_host(ui));
        });
        out.shapes
            .into_iter()
            .filter_map(|shape| {
                let egui::Shape::Text(text) = shape.shape else {
                    return None;
                };
                entries
                    .contains(&text.galley.text())
                    .then(|| text.galley.text().to_owned())
            })
            .collect::<Vec<_>>()
    };
    // A pair-specific model stays listed for other pairs, last.
    let japanese = draw("Japanese", "English", Hardware::preview("desktop"));
    let french = draw("English", "French", Hardware::preview("desktop"));
    assert_eq!(japanese.len(), entries.len(), "{japanese:?}");
    assert_eq!(french.len(), entries.len(), "{french:?}");
    let restricted: Vec<_> = runtime::catalogue_models()
        .unwrap()
        .filter(|entry| {
            !runtime::prompt_profile(&entry.prompt_profile)
                .unwrap()
                .directions
                .is_empty()
        })
        .map(|entry| entry.display_name.clone())
        .collect();
    assert!(!restricted.is_empty());
    assert!(french[french.len() - restricted.len()..]
        .iter()
        .all(|name| restricted.contains(name)));
    assert_ne!(japanese, french);
    let index = |rows: &[String], name: &str| rows.iter().position(|entry| entry == name).unwrap();
    assert!(index(&japanese, "Index-Translate 9B") < index(&japanese, "Index-Translate 2B"));
    assert!(index(&japanese, "Index-Translate 9B") < index(&japanese, "Hunyuan Hy-MT3 1.8B"));
    assert!(index(&french, "Hunyuan Hy-MT3 1.8B") < index(&french, "Index-Translate 2B"));

    let mut low = Hardware::preview("cpu");
    low.ram_bytes = Some(6 << 30);
    let constrained = draw("Japanese", "English", low);
    assert!(index(&constrained, "Index-Translate 2B") < index(&constrained, "Index-Translate 9B"));
}

#[test]
fn a_pair_specific_model_is_listed_disabled_for_another_pair_and_warned_in_use() {
    let ctx = egui::Context::default();
    let mut app = App::default();
    app.translator.hardware = Some(Arc::new(Hardware::preview("desktop")));
    app.translator.speed_data = Some((
        Instant::now(),
        Resources {
            free_vram_bytes: Some(15 << 30),
            free_ram_bytes: Some(64 << 30),
            cpu_cores: 16,
        },
        Ok(History::default()),
    ));
    let plamo = runtime::catalogue_model("plamo-3-translate-0-8b").unwrap();
    let hy = runtime::catalogue_model("hunyuan-hy-mt3-1-8b").unwrap();
    app.cfg.insert(
        TRANSLATOR_KEY.into(),
        Translator::Managed(&plamo.id).setting(),
    );
    // Downloaded, so the rows offer Use; Hy-MT3 too, for an enabled Use.
    app.translator.preview_downloaded = Some(&plamo.id);
    let input = || egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 2000.0),
        )),
        ..Default::default()
    };
    // (text, row y, colours) of every painted text. A disabled widget
    // is painted faded, so its colours differ from an enabled button's.
    type Painted = (String, f32, String);
    let draw = |app: &mut App, target: &str| -> Vec<Painted> {
        app.translator.pair_source = Some("Japanese".into());
        app.translator.pair_target = Some(target.into());
        let out = ctx.run(input(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                app.in_use_strip(ui);
                app.self_host(ui);
            });
        });
        out.shapes
            .into_iter()
            .filter_map(|shape| match shape.shape {
                egui::Shape::Text(text) => Some((
                    text.galley.text().to_owned(),
                    text.pos.y,
                    format!(
                        "{:?} {:?} {:?} {}",
                        text.fallback_color,
                        text.override_text_color,
                        text.galley
                            .job
                            .sections
                            .iter()
                            .map(|section| section.format.color)
                            .collect::<Vec<_>>(),
                        text.opacity_factor
                    ),
                )),
                _ => None,
            })
            .collect()
    };
    let row_of = |texts: &[Painted], name: &str| {
        // The last match: the in-use strip above the table names it too.
        let y = texts
            .iter()
            .rev()
            .find(|(text, ..)| text == name)
            .unwrap()
            .1;
        texts
            .iter()
            .filter(|(_, row, _)| (row - y).abs() < 20.0)
            .cloned()
            .collect::<Vec<_>>()
    };
    // The row's Download or Use button, whichever this PC's files offer.
    let paint = |row: &[Painted], label: &str| {
        row.iter()
            .find(|(text, ..)| {
                text == label || (label == "action" && (text == "Download" || text == "Use"))
            })
            .map(|(.., colours)| colours.clone())
            .unwrap_or_else(|| panic!("{label} missing from {row:?}"))
    };

    let french = draw(&mut app, "French");
    let all: Vec<_> = french.iter().map(|(text, ..)| text.as_str()).collect();
    assert!(
        all.iter().any(|text| text
            .contains("This model translates only Japanese → English, not Japanese → French")),
        "{all:?}"
    );
    // Hy-MT3 translates any pair: its button is the enabled reference.
    let enabled = paint(&row_of(&french, &hy.display_name), "action");
    let plamo_row = row_of(&french, &plamo.display_name);
    assert!(
        plamo_row.iter().any(|(text, ..)| text == "Other pair"),
        "{plamo_row:?}"
    );
    // The 2B's Download (or Use) is disabled.
    let other = runtime::catalogue_model("plamo-3-translate-2b").unwrap();
    let other_row = row_of(&french, &other.display_name);
    assert!(other_row.iter().any(|(text, ..)| text == "Other pair"));
    assert_ne!(paint(&other_row, "action"), enabled, "{other_row:?}");

    // Another model in use, the 0.8B downloaded: its Use is disabled.
    app.cfg
        .insert(TRANSLATOR_KEY.into(), Translator::Managed(&hy.id).setting());
    let french = draw(&mut app, "French");
    assert_ne!(paint(&row_of(&french, &plamo.display_name), "Use"), enabled);
    assert!(!french
        .iter()
        .any(|(text, ..)| text.contains("translates only")));

    // Its own pair: enabled, no warning.
    let english = draw(&mut app, "English");
    let plamo_row = row_of(&english, &plamo.display_name);
    assert_eq!(paint(&plamo_row, "Use"), enabled, "{plamo_row:?}");
    assert!(!plamo_row.iter().any(|(text, ..)| text == "Other pair"));
}

#[test]
fn self_host_draws_one_speed_value_per_runnable_model() {
    let ctx = egui::Context::default();
    let mut app = App::default();
    let hardware = Hardware::preview("desktop");
    let model = runtime::catalogue_model("index-translate-9b").unwrap();
    let history = serde_json::from_value(serde_json::json!({
        "version": 1,
        "measurements": [{
            "identity": {
                "model": model.id, "sha256": model.download.sha256,
                "backend": "CUDA", "processor": hardware.gpus[0].name,
                "device_id": hardware.gpus[0].identity(),
            },
            "lines_per_minute": 380.0,
        }],
    }))
    .unwrap();
    let store = DownloadStore::new(config::app_dir());
    let models = runtime::catalogue_models()
        .unwrap()
        .filter(|model| {
            store.offered(model) && model.match_hardware(&hardware, false).fit != Fit::WontFit
        })
        .count();
    app.translator.hardware = Some(hardware.into());
    app.translator.pair_source = Some("Japanese".into());
    app.translator.pair_target = Some("English".into());
    app.translator.speed_data = Some((
        Instant::now(),
        Resources {
            free_vram_bytes: Some(15 << 30),
            free_ram_bytes: Some(64 << 30),
            cpu_cores: 16,
        },
        Ok(history),
    ));
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1280.0, 800.0),
        )),
        ..Default::default()
    };
    let out = ctx.run(input, |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| app.self_host(ui));
    });
    let labels: Vec<_> = out
        .shapes
        .iter()
        .filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.text()),
            _ => None,
        })
        .collect();
    let speeds: Vec<_> = labels
        .iter()
        .copied()
        .filter(|label| label.ends_with("/min"))
        .collect();
    assert_eq!(speeds.len(), models, "{labels:?}");
    assert_eq!(
        speeds
            .into_iter()
            .filter(|label| !label.starts_with('~'))
            .collect::<Vec<_>>(),
        ["380/min"]
    );
    assert!(labels.iter().all(|label| !label.contains("estimate")
        && !label.contains("Speed compared with")
        && !label.contains('×')));
}
