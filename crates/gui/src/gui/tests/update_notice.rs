//! Self-update notice banner and preference tests.

use super::*;
use crate::gui::update_notice;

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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&hits);

    let ctx = egui::Context::default();
    let mut app = App::default();
    app.cfg.insert(
        rpgt_core::update::CHECK_FOR_UPDATES_KEY.into(),
        false.into(),
    );
    app.update.set_test_checker(move || {
        hits_c.fetch_add(1, Ordering::Relaxed);
        Ok(None)
    });
    app.update.start_check(&app.cfg, &ctx);
    std::thread::sleep(std::time::Duration::from_millis(80));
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
