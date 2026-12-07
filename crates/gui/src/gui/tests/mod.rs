//! Unit and widget-state tests for the RPGT desktop GUI.
//!
//! Covers library entries, game-page actions, translator selection, job state
//! transitions, disabled-control tooltips, and settings persistence.
//! Docs: `docs/editor.md`, `docs/live-translation.md`.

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

fn menu_model(id: &str) -> provider::EndpointModel {
    provider::EndpointModel {
        id: id.into(),
        name: None,
        context_window: None,
    }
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

fn entry_of(app: &App) -> library::Entry {
    app.selected_entry().unwrap().clone()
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

mod auto_fix_and_progress;
mod game_actions_and_play;
mod library_and_layout;
mod live_translation;
mod models_and_settings;
mod source_language;
mod system_and_tooltips;
mod translation_modes;
mod update_notice;
