//! Library panel, layout, viewport sizing, themes, and font rendering tests.

use super::*;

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
        let out = ctx.run(input, |c| {
            egui::SidePanel::left("library")
                .default_width(330.0)
                .show(c, |ui| {
                    let _ = app.library_panel(ui);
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
    app.auto_fix_preview = Some(AutoFixState {
        session: crate::autofix::Session::preview(game.clone(), 12, 9, 1),
    });
    assert_visible(&mut app, &["Auto fix", "Screen", "Menus", "Story", "Other"]);
    app.auto_fix_preview = None;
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
fn frame_path_avoids_is_dir_and_caches_library_view_across_frames() {
    use super::game_page::Action;
    let home = crate::test_home::TestHome::new();
    let game_dir = home.path().join("FramePathGame");
    std::fs::create_dir_all(&game_dir).unwrap();
    let copy_dir = workdir::copy_path_for(&game_dir, "English");
    std::fs::create_dir_all(&copy_dir).unwrap();

    let mut entries = Vec::new();
    let mut main = entry("FramePathGame", Status::NeedTranslate);
    main.path = game_dir.clone();
    entries.push(main);
    for i in 0..30 {
        let mut e = entry(&format!("Synthetic {i:02}"), Status::NeedTranslate);
        e.path = home.path().join(format!("Synthetic_{i:02}"));
        entries.push(e);
    }

    let mut app = App {
        entries,
        selected: Some(0),
        source: "Japanese".into(),
        target: "English".into(),
        ..App::default()
    };

    // 1. action_reason(Continue) must read PairDisk.copy_exists, never is_dir().
    let pair = PairKey::new(game_dir.clone(), "Japanese", "English");
    app.set_pair_disk_copy_exists_for_test(pair.clone(), false);
    assert!(
        !app.action_available(Action::Continue),
        "Continue must respect PairDisk.copy_exists=false even when copy exists on disk"
    );
    std::fs::remove_dir_all(&copy_dir).unwrap();
    app.set_pair_disk_copy_exists_for_test(pair.clone(), true);
    assert!(
        app.action_available(Action::Continue),
        "Continue must respect PairDisk.copy_exists=true even when copy is absent on disk"
    );

    // 2. The Auto fix loop must respect session.copy_exists,
    // never calling copy.is_dir() on the UI thread.
    std::fs::create_dir_all(&copy_dir).unwrap();
    let mut session = crate::autofix::Session::resume(
        &crate::detect::Game::detect(&{
            std::fs::create_dir_all(game_dir.join("js")).unwrap();
            std::fs::create_dir_all(game_dir.join("data")).unwrap();
            std::fs::write(game_dir.join("js/rmmz_core.js"), "// synthetic").unwrap();
            std::fs::write(game_dir.join("data/System.json"), "{}").unwrap();
            game_dir.to_string_lossy().into_owned()
        })
        .unwrap(),
        &copy_dir,
        ("Japanese", "English"),
        true,
        &mut |_| {},
    );
    session.copy_exists = false;
    session.preview_offer(1);
    app.set_pair_disk_copy_exists_for_test(pair, false);
    app.start_test_auto_fix(session);
    await_auto_fix(&mut app);
    assert!(
        !app.auto_fix_for(&game_dir).unwrap().running,
        "the loop must respect the background copy_exists check"
    );
    app.drain_auto_fix_on_exit();

    // 3. Running N frames with unchanged (entries, filter, group) rebuilds the
    // library view once and performs zero rebuilds on subsequent frames, with
    // zero scan walks on the UI thread.
    let ctx = egui::Context::default();
    theme::install(&ctx);
    let walks_before = crate::pipeline::scan_memo::test_walks_on_this_thread();
    let rebuilds_before = super::library_panel::library_view_rebuilds();

    let _ = ctx.run(screen(), |c| app.draw(c));
    let after_first = super::library_panel::library_view_rebuilds();
    assert_eq!(after_first - rebuilds_before, 1);

    for _ in 0..19 {
        let _ = ctx.run(screen(), |c| app.draw(c));
    }
    assert_eq!(
        super::library_panel::library_view_rebuilds(),
        after_first,
        "unchanged frames must reuse the cached library view without rebuilding"
    );

    // Changing filter rebuilds once; subsequent frames reuse again.
    app.filter = "synthetic 05".into();
    let _ = ctx.run(screen(), |c| app.draw(c));
    let after_filter = super::library_panel::library_view_rebuilds();
    assert_eq!(after_filter - after_first, 1);
    for _ in 0..5 {
        let _ = ctx.run(screen(), |c| app.draw(c));
    }
    assert_eq!(super::library_panel::library_view_rebuilds(), after_filter);

    // Mutating entries invalidates the entries generation and rebuilds once.
    app.entries[1].title = "Renamed Title".into();
    let _ = ctx.run(screen(), |c| app.draw(c));
    assert_eq!(
        super::library_panel::library_view_rebuilds(),
        after_filter + 1
    );

    assert_eq!(
        crate::pipeline::scan_memo::test_walks_on_this_thread(),
        walks_before,
        "UI frame path must never walk the filesystem"
    );
}

#[test]
fn library_panel_cached_order_and_filter_match_reference() {
    use std::time::{Duration, UNIX_EPOCH};

    let t = |secs: u64| Some(UNIX_EPOCH + Duration::from_secs(secs));
    let mk = |name: &str,
              title: &str,
              prog_title: Option<&str>,
              status: Status,
              started: bool,
              last_started: Option<std::time::SystemTime>,
              is_copy: bool,
              supported: bool| {
        let mut e = entry(name, status);
        e.title = title.into();
        e.started = started;
        e.last_started = last_started;
        e.is_copy = is_copy;
        if !supported {
            e.status = Status::Unsupported;
        }
        if let Some(pt) = prog_title {
            e.progress = Some(library::Progress {
                total: 10,
                translated: if started { 5 } else { 0 },
                title: Some(pt.into()),
                ..Default::default()
            });
        }
        e
    };

    let entries = vec![
        mk(
            "Alpha",
            "First Quest",
            None,
            Status::Translated,
            true,
            t(100),
            false,
            true,
        ),
        mk(
            "Beta",
            "Second Quest",
            Some("日本語タイトル"),
            Status::Translated,
            true,
            t(300),
            false,
            true,
        ),
        mk(
            "Gamma",
            "Third Quest",
            None,
            Status::Translated,
            true,
            t(300),
            false,
            true,
        ),
        mk(
            "Delta",
            "No Timestamp",
            None,
            Status::Translated,
            true,
            None,
            false,
            true,
        ),
        mk(
            "CopyEntry",
            "First Quest",
            None,
            Status::Translated,
            true,
            t(500),
            true,
            true,
        ),
        mk(
            "Epsilon",
            "Todo One",
            None,
            Status::NeedTranslate,
            false,
            None,
            false,
            true,
        ),
        mk(
            "Zeta",
            "Todo Two",
            Some("Beta Match"),
            Status::NeedTranslate,
            false,
            None,
            false,
            true,
        ),
        mk(
            "ToolDir",
            "Helper Tool",
            None,
            Status::Unsupported,
            false,
            None,
            false,
            false,
        ),
    ];

    let reference = |entries: &[Entry], filter: &str| {
        let needle = filter.trim().to_lowercase();
        let mut visible: Vec<_> = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                !e.is_copy
                    && (needle.is_empty()
                        || e.name.to_lowercase().contains(&needle)
                        || e.title.to_lowercase().contains(&needle)
                        || e.progress
                            .as_ref()
                            .and_then(|p| p.title.as_ref())
                            .is_some_and(|title| title.to_lowercase().contains(&needle)))
            })
            .collect();
        visible.sort_by_key(|(_, e)| {
            (e.is_game() && e.in_translated()).then_some(std::cmp::Reverse(e.last_started))
        });
        let translated: Vec<usize> = visible
            .iter()
            .filter(|(_, e)| e.is_game() && e.in_translated())
            .map(|(i, _)| *i)
            .collect();
        let todo: Vec<usize> = visible
            .iter()
            .filter(|(_, e)| e.is_game() && !e.in_translated())
            .map(|(i, _)| *i)
            .collect();
        let unsupported: Vec<usize> = visible
            .iter()
            .filter(|(_, e)| !e.is_game())
            .map(|(i, _)| *i)
            .collect();
        (translated, todo, unsupported)
    };

    let gen = super::library_panel::entries_generation(&entries);
    for filter in ["", "   ", "quest", "BETA", "日本語", "tool", "no-match"] {
        let expected = reference(&entries, filter);
        for group in [Group::All, Group::Translated, Group::Todo] {
            let cached =
                super::library_panel::CachedLibraryView::build(&entries, gen, filter, group);
            assert_eq!(
                (cached.translated, cached.todo, cached.unsupported),
                expected,
                "mismatch for filter={filter:?}"
            );
        }
    }
}
