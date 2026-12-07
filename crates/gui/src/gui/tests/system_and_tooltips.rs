//! System requirements popups, Proton/gamescope checks, boot reports, and tooltips tests.

use super::*;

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
                "gui::tests::system_and_tooltips::dismissing_the_system_popup_remembers_the_set_and_dont_show_again",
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
