//! Localization integrity and pseudo-locale coverage tests for GUI Fluent bundles.
//!
//! Verifies message keys, plural categories, placeholder parity, glossary terms,
//! and `pseudo_locale_untranslated_texts` across shipped locales.
//! Docs: `crates/gui/locales/glossary.md`.

use super::first_run::Step;
use super::i18n;
use super::*;
use fluent_syntax::ast;
use std::collections::{BTreeMap, BTreeSet};

/// Allowed CLDR cardinal plural categories for a primary language code.
/// Exact numeric selectors (`[0]`, `[1]`, ...) are always valid in Fluent.
fn valid_plural_categories(tag: &str) -> &'static [&'static str] {
    let primary = tag.split(['-', '_']).next().unwrap_or("en");
    match primary {
        "ja" | "zh" | "ko" | "vi" | "th" | "id" | "ms" => &["other"],
        "fr" | "pt" => &["one", "many", "other"],
        "ru" | "uk" | "pl" | "cs" | "sk" => &["one", "few", "many", "other"],
        "ar" => &["zero", "one", "two", "few", "many", "other"],
        _ => &["one", "other"],
    }
}

struct ParsedMessage {
    vars: BTreeSet<String>,
    plural_keys: Vec<String>,
    missing_default: bool,
}

fn parse_ftl_messages(ftl: &str) -> Result<BTreeMap<String, ParsedMessage>, String> {
    let resource = fluent_syntax::parser::parse(ftl).map_err(|(_, errors)| {
        errors
            .iter()
            .map(|e| format!("{e:?}"))
            .collect::<Vec<_>>()
            .join("; ")
    })?;
    let mut messages = BTreeMap::new();
    for entry in resource.body {
        if let ast::Entry::Message(msg) = entry {
            let mut vars = BTreeSet::new();
            let mut plural_keys = Vec::new();
            let mut missing_default = false;
            if let Some(pattern) = &msg.value {
                collect_pattern(pattern, &mut vars, &mut plural_keys, &mut missing_default);
            }
            messages.insert(
                msg.id.name.to_owned(),
                ParsedMessage {
                    vars,
                    plural_keys,
                    missing_default,
                },
            );
        }
    }
    Ok(messages)
}

fn collect_pattern(
    pattern: &ast::Pattern<&str>,
    vars: &mut BTreeSet<String>,
    plural_keys: &mut Vec<String>,
    missing_default: &mut bool,
) {
    for elem in &pattern.elements {
        if let ast::PatternElement::Placeable { expression } = elem {
            collect_expression(expression, vars, plural_keys, missing_default);
        }
    }
}

fn collect_expression(
    expr: &ast::Expression<&str>,
    vars: &mut BTreeSet<String>,
    plural_keys: &mut Vec<String>,
    missing_default: &mut bool,
) {
    match expr {
        ast::Expression::Inline(inline) => collect_inline(inline, vars),
        ast::Expression::Select { selector, variants } => {
            collect_inline(selector, vars);
            let mut has_default = false;
            for variant in variants {
                if variant.default {
                    has_default = true;
                }
                if let ast::VariantKey::Identifier { name } = &variant.key {
                    plural_keys.push((*name).to_owned());
                }
                collect_pattern(&variant.value, vars, plural_keys, missing_default);
            }
            if !has_default {
                *missing_default = true;
            }
        }
    }
}

fn collect_inline(inline: &ast::InlineExpression<&str>, vars: &mut BTreeSet<String>) {
    match inline {
        ast::InlineExpression::VariableReference { id } => {
            vars.insert(id.name.to_owned());
        }
        ast::InlineExpression::Placeable { expression } => {
            let mut ignored_keys = Vec::new();
            let mut ignored_default = false;
            collect_expression(expression, vars, &mut ignored_keys, &mut ignored_default);
        }
        ast::InlineExpression::FunctionReference { arguments, .. } => {
            for arg in &arguments.positional {
                collect_inline(arg, vars);
            }
            for arg in &arguments.named {
                collect_inline(&arg.value, vars);
            }
        }
        _ => {}
    }
}

fn validate_locale_against_english(
    tag: &str,
    ftl: &str,
    english: &BTreeMap<String, ParsedMessage>,
) -> Vec<String> {
    let mut errors = Vec::new();
    let parsed = match parse_ftl_messages(ftl) {
        Ok(parsed) => parsed,
        Err(err) => {
            errors.push(format!("{tag}: parse error: {err}"));
            return errors;
        }
    };

    for key in english.keys() {
        if !parsed.contains_key(key) {
            errors.push(format!("{tag}: missing key `{key}`"));
        }
    }
    for key in parsed.keys() {
        if !english.contains_key(key) {
            errors.push(format!("{tag}: extra key `{key}` not in en"));
        }
    }

    let allowed_plurals = valid_plural_categories(tag);
    for (key, msg) in &parsed {
        if let Some(en_msg) = english.get(key) {
            if msg.vars != en_msg.vars {
                errors.push(format!(
                    "{tag}: `{key}` variables {:?} != en {:?}",
                    msg.vars, en_msg.vars
                ));
            }
        }
        if msg.missing_default {
            errors.push(format!(
                "{tag}: `{key}` select expression has no default variant"
            ));
        }
        for cat in &msg.plural_keys {
            if !allowed_plurals.contains(&cat.as_str()) {
                errors.push(format!(
                    "{tag}: `{key}` uses plural category `{cat}` not valid for {tag} (allowed: {allowed_plurals:?})"
                ));
            }
        }
    }
    errors
}

#[test]
fn locales_match_english() {
    let en = i18n::LOCALES
        .iter()
        .find(|entry| entry.tag == "en")
        .expect("en locale must exist");
    let english = parse_ftl_messages(en.ftl).expect("en/rpgt.ftl must parse cleanly");
    assert!(!english.is_empty(), "en/rpgt.ftl must define messages");

    let mut all_errors = Vec::new();
    for entry in i18n::LOCALES {
        all_errors.extend(validate_locale_against_english(
            entry.tag, entry.ftl, &english,
        ));
    }
    // Also validate the generated en-XA pseudo-locale.
    let pseudo_ftl = i18n::pseudo_localize_ftl(en.ftl);
    all_errors.extend(validate_locale_against_english("en", &pseudo_ftl, &english));

    assert!(
        all_errors.is_empty(),
        "locale validation failed:\n{}",
        all_errors.join("\n")
    );

    // Prove the validator catches missing keys, extra keys, variable mismatches,
    // and invalid plural categories.
    let broken_missing = "nav-tab-library = Library\n";
    assert!(!validate_locale_against_english("de", broken_missing, &english).is_empty());

    let broken_extra = format!("{}\nextra-stale-key = Stale\n", en.ftl);
    let extra_errs = validate_locale_against_english("de", &broken_extra, &english);
    assert!(extra_errs
        .iter()
        .any(|e| e.contains("extra key `extra-stale-key`")));

    let broken_var = en.ftl.replace("{ $step }", "{ $wrong }");
    let var_errs = validate_locale_against_english("de", &broken_var, &english);
    assert!(var_errs.iter().any(|e| e.contains("variables")));

    let broken_plural = en.ftl.replace("[one]", "[few]");
    let plural_errs = validate_locale_against_english("de", &broken_plural, &english);
    assert!(plural_errs
        .iter()
        .any(|e| e.contains("plural category `few`")));
}

#[test]
fn locale_glyphs_are_covered() {
    let faces: Vec<(&str, ttf_parser::Face<'_>)> = theme::FONT_BYTES
        .iter()
        .map(|&(name, bytes)| {
            let face = ttf_parser::Face::parse(bytes, 0)
                .unwrap_or_else(|e| panic!("failed to parse font {name}: {e}"));
            (name, face)
        })
        .collect();

    let has_glyph =
        |ch: char| -> bool { faces.iter().any(|(_, face)| face.glyph_index(ch).is_some()) };

    let mut missing = Vec::new();
    let mut check_text = |context: &str, text: &str| {
        for ch in text.chars() {
            if ch.is_control() || ch == ' ' || ch == '\u{00A0}' {
                continue;
            }
            if !has_glyph(ch) {
                missing.push(format!("{context}: U+{:04X} ({ch:?})", ch as u32));
            }
        }
    };

    for entry in i18n::LOCALES {
        check_text(&format!("native_name({})", entry.tag), entry.native_name);
        let resource = fluent_syntax::parser::parse(entry.ftl)
            .unwrap_or_else(|_| panic!("{} failed to parse", entry.tag));
        for item in resource.body {
            if let ast::Entry::Message(msg) = item {
                if let Some(pattern) = msg.value {
                    check_pattern_glyphs(
                        &format!("{}:{}", entry.tag, msg.id.name),
                        &pattern,
                        &mut check_text,
                    );
                }
            }
        }
    }

    // Check en-XA pseudo-localized output and locale count separators too.
    let pseudo_ftl = i18n::pseudo_localize_ftl(i18n::LOCALES[0].ftl);
    let pseudo_res =
        fluent_syntax::parser::parse(pseudo_ftl.as_str()).expect("en-XA pseudo ftl must parse");
    for item in pseudo_res.body {
        if let ast::Entry::Message(msg) = item {
            if let Some(pattern) = msg.value {
                check_pattern_glyphs(&format!("en-XA:{}", msg.id.name), &pattern, &mut check_text);
            }
        }
    }
    check_text("pseudo_native_name", i18n::PSEUDO_NATIVE_NAME);
    for locale in ["en", "de", "fr", "ru", "ja"] {
        let formatted = i18n::format_count_for(locale, 1_234_567);
        check_text(&format!("format_count({locale})"), &formatted);
    }

    assert!(
        missing.is_empty(),
        "missing glyphs in theme.rs fonts:\n{}",
        missing.join("\n")
    );
}

fn check_pattern_glyphs(
    context: &str,
    pattern: &ast::Pattern<&str>,
    check: &mut impl FnMut(&str, &str),
) {
    for elem in &pattern.elements {
        match elem {
            ast::PatternElement::TextElement { value } => check(context, value),
            ast::PatternElement::Placeable {
                expression: ast::Expression::Select { variants, .. },
            } => {
                for variant in variants {
                    check_pattern_glyphs(context, &variant.value, check);
                }
            }
            ast::PatternElement::Placeable { .. } => {}
        }
    }
}

#[test]
fn bcp47_fallback_rules() {
    let available = ["en", "zh-Hans", "zh-Hant", "pt-BR", "fr"];
    assert_eq!(
        i18n::resolve_locale_from(Some("zh-Hans-CN"), &available),
        "zh-Hans"
    );
    assert_eq!(
        i18n::resolve_locale_from(Some("zh-CN"), &available),
        "zh-Hans"
    );
    assert_eq!(
        i18n::resolve_locale_from(Some("zh-TW"), &available),
        "zh-Hant"
    );
    assert_eq!(
        i18n::resolve_locale_from(Some("zh-HK"), &available),
        "zh-Hant"
    );
    assert_eq!(
        i18n::resolve_locale_from(Some("pt-BR"), &available),
        "pt-BR"
    );
    assert_eq!(
        i18n::resolve_locale_from(Some("pt-PT"), &available),
        "pt-BR"
    );
    assert_eq!(i18n::resolve_locale_from(Some("fr-CA"), &available), "fr");
    assert_eq!(i18n::resolve_locale_from(Some("xx-YY"), &available), "en");
    assert_eq!(i18n::resolve_locale_from(None, &available), "en");

    // When bare `pt` exists, `pt-PT` must resolve to `pt`, NOT `pt-BR`.
    let with_pt = ["en", "pt-BR", "pt"];
    assert_eq!(i18n::resolve_locale_from(Some("pt-PT"), &with_pt), "pt");
    assert_eq!(i18n::resolve_locale_from(Some("pt-BR"), &with_pt), "pt-BR");

    // Pseudo-locale resolves directly in debug/test builds.
    assert_eq!(i18n::resolve_locale(Some("en-XA")), "en-XA");
}

#[test]
fn format_count_uses_locale_separators() {
    assert_eq!(i18n::format_count_for("en", 1_234_567), "1,234,567");
    assert_eq!(i18n::format_count_for("ja", 1_234_567), "1,234,567");
    assert_eq!(i18n::format_count_for("de", 1_234_567), "1.234.567");
    assert_eq!(i18n::format_count_for("es", 1_234_567), "1.234.567");
    assert_eq!(
        i18n::format_count_for("fr", 1_234_567),
        "1\u{00A0}234\u{00A0}567"
    );
    assert_eq!(
        i18n::format_count_for("ru", 1_234_567),
        "1\u{00A0}234\u{00A0}567"
    );
    assert_eq!(i18n::format_count_for("de", -1_000), "-1.000");
}

#[test]
fn format_decimal_uses_locale_separators() {
    assert_eq!(i18n::format_decimal_for("en", 1_234.5, 1), "1,234.5");
    assert_eq!(i18n::format_decimal_for("de", 1_234.5, 1), "1.234,5");
    assert_eq!(i18n::format_decimal_for("fr", 1_234.5, 1), "1\u{00A0}234,5");
    assert_eq!(i18n::format_decimal_for("ja", 1_234.5, 1), "1,234.5");
    assert_eq!(i18n::format_decimal_for("pt-BR", 1_234.56, 2), "1.234,56");
    assert_eq!(i18n::format_decimal_for("ru", 1_234.5, 1), "1\u{00A0}234,5");

    // Rounding (including carry across a thousands boundary and zero places).
    assert_eq!(i18n::format_decimal_for("de", 2.36, 1), "2,4");
    assert_eq!(i18n::format_decimal_for("de", 999.96, 1), "1.000,0");
    assert_eq!(i18n::format_decimal_for("en", 1_234.6, 0), "1,235");

    // Negative values and negative zero never print "-0".
    assert_eq!(i18n::format_decimal_for("de", -1_234.5, 1), "-1.234,5");
    assert_eq!(i18n::format_decimal_for("en", -2.3, 1), "-2.3");
    assert_eq!(i18n::format_decimal_for("en", 0.0, 1), "0.0");
    assert_eq!(i18n::format_decimal_for("de", -0.0, 1), "0,0");
    assert_eq!(i18n::format_decimal_for("de", -0.004, 2), "0,00");
    assert_eq!(i18n::format_decimal_for("en", -0.004, 0), "0");
}

#[test]
fn translator_file_size_uses_locale_decimal_separator() {
    {
        let _guard = i18n::ScopedLocale::new("de");
        assert_eq!(translator::file_size(2_340_000_000), "2,34 GB");
        assert_eq!(translator::file_size(450_500_000), "450,5 MB");
    }
    {
        let _guard = i18n::ScopedLocale::new("en");
        assert_eq!(translator::file_size(2_340_000_000), "2.34 GB");
        assert_eq!(translator::file_size(450_500_000), "450.5 MB");
    }
}

#[test]
fn pseudo_locale_transforms_text_and_keeps_placeholders() {
    let _guard = i18n::ScopedLocale::new("en-XA");

    let library = i18n::tr("nav-tab-library");
    assert!(
        library.starts_with('[') && library.ends_with(']'),
        "{library}"
    );
    assert!(library.chars().count() > "Library".chars().count());
    assert!(library.contains("Líbrárý"), "{library}");

    let progress = i18n::tr_args(
        "first-run-step-progress",
        &[("step", 2usize.into()), ("total", 3usize.into())],
    );
    assert!(
        progress.starts_with('[') && progress.ends_with(']'),
        "{progress}"
    );
    assert!(
        progress.contains('2') && progress.contains('3'),
        "{progress}"
    );
    assert!(!progress.contains("$step"), "{progress}");

    let one = i18n::tr_args(
        "nav-activity-unseen-problems",
        &[("count", 1usize.into()), ("formatted", "1".into())],
    );
    let many = i18n::tr_args(
        "nav-activity-unseen-problems",
        &[("count", 5usize.into()), ("formatted", "5".into())],
    );
    assert!(
        one.contains("próblém ") && !one.contains("próbléms"),
        "{one}"
    );
    assert!(many.contains("próbléms"), "{many}");

    // Missing key falls back gracefully without panicking.
    assert_eq!(i18n::tr("no-such-key-xyz"), "no-such-key-xyz");
}

/// Helper for the future `pseudo_locale_leaks_no_english` test once all GUI
/// strings are extracted. Inspects every visible text shape rendered under
/// `en-XA` and returns any string that is NOT pseudo-transformed, excluding
/// game data (`extra_allowed`), numbers, paths, symbols, and brand/native names.
pub(super) fn pseudo_locale_untranslated_texts(
    out: &egui::FullOutput,
    extra_allowed: &[&str],
) -> Vec<String> {
    const BRAND_AND_NATIVE: &[&str] = &[
        "RPGT",
        "Self Host",
        "Proton",
        "Gamescope",
        "Steam",
        "Unity",
        "BepInEx",
        "English",
        "Pseudo (en-XA)",
    ];

    let mut leaks = Vec::new();
    for shape in &out.shapes {
        if let egui::Shape::Text(text) = &shape.shape {
            let raw = text.galley.text().trim();
            if raw.is_empty() || is_allowed_untransformed(raw, extra_allowed, BRAND_AND_NATIVE) {
                continue;
            }
            leaks.push(raw.to_owned());
        }
    }
    leaks
}

fn is_allowed_untransformed(text: &str, extra_allowed: &[&str], brands: &[&str]) -> bool {
    // Pseudo-localized text is bracket-wrapped `[...]` (may also have suffix like ` ▾`).
    let core = text.trim_end_matches(['▾', '▴', ' ']);
    if core.starts_with('[') && core.ends_with(']') {
        return true;
    }
    // Exact or trimmed match against game data or brand/native names.
    if extra_allowed.iter().any(|a| *a == text || *a == core)
        || brands.iter().any(|b| *b == text || *b == core)
    {
        return true;
    }
    // File system paths.
    if text.starts_with('/')
        || text.starts_with("~/")
        || text.contains(":\\")
        || (text.contains('/') && !text.contains(' '))
    {
        return true;
    }
    // Numbers, versions (`v3.1.0-rc.1`), counts, percentages, resolutions (`1280×720`), symbols.
    let has_alpha = text.chars().any(char::is_alphabetic);
    if !has_alpha {
        return true;
    }
    if text.starts_with('v')
        && text[1..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
    {
        return true;
    }
    false
}

#[test]
fn pseudo_locale_helper_checks_migrated_surfaces() {
    let _guard = i18n::ScopedLocale::new("en-XA");
    let mut app = App {
        tab: Tab::Settings,
        first_run: Some(Step::Language),
        ..Default::default()
    };
    app.read_settings();

    let ctx = egui::Context::default();
    theme::install(&ctx);
    let screen = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(window_state::MIN_SIZE.x, 1500.0),
        )),
        ..Default::default()
    };
    let _ = ctx.run(screen.clone(), |ctx| app.draw(ctx));
    let out = ctx.run(screen.clone(), |ctx| app.draw(ctx));

    let rendered: Vec<String> = out
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
            _ => None,
        })
        .collect();

    // Every migrated string is pseudo-transformed in the rendered frame.
    for key in [
        "nav-tab-library",
        "nav-tab-translator",
        "nav-tab-settings",
        "nav-activity-button",
        "settings-group-translation",
        "settings-group-games",
        "settings-group-playing",
        "settings-group-activity-and-storage",
        "settings-group-system-check",
        "settings-group-advanced",
        "first-run-step-language-heading",
    ] {
        let expected = i18n::tr(key);
        assert!(
            rendered.iter().any(|t| t == &expected),
            "expected pseudo-localized {key} ({expected:?}) in rendered frame"
        );
    }

    // The leak helper does NOT flag RPGT, versions, or migrated pseudo strings,
    // and DOES flag unmigrated English strings.
    let leaks = pseudo_locale_untranslated_texts(&out, &[]);
    assert!(
        !leaks.iter().any(|s| s == "RPGT"),
        "brand should be ignored"
    );
    assert!(
        !leaks.iter().any(|s| s.starts_with('[') && s.ends_with(']')),
        "pseudo strings should not be flagged"
    );
    // Every screen string is migrated now, so plant one English label to
    // prove the helper still flags untranslated text.
    let planted = ctx.run(egui::RawInput::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.label("Untranslated sample label");
        });
    });
    let planted_leaks = pseudo_locale_untranslated_texts(&planted, &[]);
    assert!(
        planted_leaks
            .iter()
            .any(|s| s == "Untranslated sample label"),
        "unmigrated English strings should still be detected by the helper: {planted_leaks:?}"
    );
}

#[test]
fn language_picker_persists_switches_nav_and_preserves_game_pair() {
    if std::env::var_os("RPGMRT_GUI_LANG_PICKER_SUBPROCESS").is_none() {
        let root =
            std::env::temp_dir().join(format!("rpgt-gui-lang-picker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "gui::i18n_tests::language_picker_persists_switches_nav_and_preserves_game_pair",
            ])
            .env("RPGMRT_GUI_LANG_PICKER_SUBPROCESS", "1")
            .env("RPGMRT_HOME", &root)
            .env_remove("RPGT_UI_LANGUAGE")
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

    let dir = config::app_dir();
    let _guard = i18n::ScopedLocale::new("en");

    let mut app = App {
        tab: Tab::Settings,
        ..Default::default()
    };
    app.read_settings();
    app.source = "Japanese".into();
    app.target = "French".into();
    app.cfg.translation.source_language = Some("Japanese".into());
    app.cfg.translation.target_language = Some("French".into());
    let game_path = dir.join("sample-game");
    app.pairs
        .insert(game_path.clone(), ("Japanese".into(), "French".into()));

    let ctx = egui::Context::default();
    theme::install(&ctx);
    let screen = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            window_state::MIN_SIZE,
        )),
        ..Default::default()
    };

    // Switch to en-XA: writes ui_language and updates top navigation immediately.
    assert!(app.set_ui_language(Some("en-XA")));
    assert_eq!(app.cfg.interface.ui_language.as_deref(), Some("en-XA"));
    let raw: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(config::config_path()).unwrap()).unwrap();
    assert_eq!(
        raw.get("ui_language").and_then(|v| v.as_str()),
        Some("en-XA")
    );

    let out = ctx.run(screen.clone(), |ctx| app.draw(ctx));
    let texts: Vec<String> = out
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|t| t == &i18n::tr("nav-tab-library")));
    assert!(texts.iter().any(|t| t == &i18n::tr("nav-tab-translator")));
    assert!(texts.iter().any(|t| t == &i18n::tr("nav-tab-settings")));

    // Top bar items fit inside 1280x800 under en-XA.
    let viewport = screen.screen_rect.unwrap();
    for key in [
        "nav-tab-library",
        "nav-tab-translator",
        "nav-tab-settings",
        "nav-activity-button",
    ] {
        let label = i18n::tr(key);
        let rect = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => Some(t.visual_bounding_rect()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{label:?} missing from top bar"));
        assert!(
            viewport.contains_rect(rect),
            "{label:?} outside 1280x800 viewport: {rect:?}"
        );
    }

    // Game language pair and translation config are completely untouched.
    assert_eq!(app.source, "Japanese");
    assert_eq!(app.target, "French");
    assert_eq!(
        app.cfg.translation.source_language.as_deref(),
        Some("Japanese")
    );
    assert_eq!(
        app.cfg.translation.target_language.as_deref(),
        Some("French")
    );
    assert_eq!(
        app.pairs.get(&game_path),
        Some(&("Japanese".to_owned(), "French".to_owned()))
    );

    // Choosing System removes ui_language from config.json.
    assert!(app.set_ui_language(None));
    assert_eq!(app.cfg.interface.ui_language, None);
    let raw: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(config::config_path()).unwrap()).unwrap();
    assert!(
        !raw.contains_key("ui_language"),
        "System choice must remove ui_language key from config.json"
    );
    assert_eq!(app.source, "Japanese");
    assert_eq!(app.target, "French");
}

#[test]
fn app_has_no_english_under_pseudo_locale() {
    let _guard = i18n::ScopedLocale::new("en-XA");

    // Shared allow-list: brand/third-party names, model names, preview fixtures,
    // URLs, and game data.
    let mut allowed: Vec<String> = vec![
        // Third-party & hardware names
        "RPG Maker MV".into(),
        "RPG Maker MZ".into(),
        "RPG Maker VX Ace".into(),
        "RPG Maker XP".into(),
        "Ren'Py".into(),
        "MV".into(),
        "MZ".into(),
        "VXAce".into(),
        "XP".into(),
        "IL2CPP".into(),
        "Mono".into(),
        "CUDA".into(),
        "Vulkan".into(),
        "CPU".into(),
        "GPU".into(),
        "package.nw".into(),
        "Game.desktop".into(),
        "nw".into(),
        "Ollama".into(),
        "LM Studio".into(),
        "llama.cpp".into(),
        "KoboldCpp".into(),
        "vLLM".into(),
        "Jan".into(),
        "Proton 10.0".into(),
        "Proton 9.0".into(),
        "GE-Proton9-20".into(),
        // URLs and preview server fixtures
        crate::requirements::VC_REDIST_URL.into(),
        "http://127.0.0.1:11434".into(),
        "http://127.0.0.1:1234".into(),
        "http://192.168.1.50:8080".into(),
        "https://api.example.com".into(),
        "http://127.0.0.1:1234/v1".into(),
        "Qwen3.5 2B".into(),
        "fixture-model".into(),
        "qwen3-8b".into(),
        "Fixture PC".into(),
        "My Server".into(),
        "Living-room PC".into(),
        "Hosted API".into(),
        "fixture-large".into(),
        "fixture-hosted".into(),
        "fixture-quick".into(),
        "RTX 5080 (CUDA)".into(),
        "zzzz-no-match".into(),
        // Preview game titles and sample game data
        "Sample A".into(),
        "Sample B".into(),
        "Sample C".into(),
        "Sample D".into(),
        "Sample E".into(),
        "Cellar".into(),
        "Clockwork Harbor".into(),
        "SampleUnityGame".into(),
        "SampleVN".into(),
        "SampleXp".into(),
        "audacity-win-3.7.7".into(),
        "A translated sample title".into(),
        "The Forest Promise".into(),
        "Midnight Express".into(),
        "Ghost Apartment".into(),
        "Northern Light".into(),
        "Forest Promise".into(),
        "Lumière du Lac".into(),
        "Mill of Quiet Water".into(),
        "mill-of-quiet-water".into(),
        "The Extraordinary Chronicles of the Clockwork Observatory in the Northern Archipelago".into(),
        "The Extraordinary Chronicles of the Clockwork Observatory in the Northern Archipelago (Director's Cut)".into(),
        // Synthetic unsupported notes from screenshots.rs
        "Not a game".into(),
        "Ren'Py — not supported".into(),
        "RPG Maker XP — not supported".into(),
        "Unity — not supported".into(),
        // Synthetic editor preview dialogue and location strings (editor/preview.rs)
        "Ayame".into(),
        "Actors · 2 · name".into(),
        "Items · 12 · name".into(),
        "Items · 12 · description".into(),
        "QuestLog · title".into(),
        "Common event 2 · command 5".into(),
        "Show Choices".into(),
        "Script".into(),
        "Script command".into(),
        "Shop list".into(),
        "Old Cog".into(),
        "Old gear".into(),
        "Quest List".into(),
        "Yes / No".into(),
        "\"Ready?\"".into(),
        "Maybe".into(),
        "could fix it.".into(),
        "Welcome, \\C[2]traveller\\C[0].".into(),
        "The waterwheel has been still for years.".into(),
        "You'll need \\V[5] planks.".into(),
        "Beyond here, 立入禁止".into(),
        "No entry beyond this point.".into(),
        "Rusty, but it might still work.".into(),
        "There's a village across the river.".into(),
    ];
    let hw = crate::runtime::Hardware::preview_devices();
    for gpu in &hw.gpus {
        allowed.push(gpu.name.clone());
        allowed.push(gpu.choice_label());
    }
    if let Ok(models) = crate::runtime::catalogue_models() {
        for model in models {
            allowed.push(model.display_name.clone());
            allowed.push(model.device_label(&hw, false));
            allowed.push(model.device_label(&hw, true));
            allowed.push(model.licence.id.clone());
            if let Some(url) = &model.licence.url {
                allowed.push(url.clone());
            }
        }
    }
    // Every language's own name stays untranslated in the language menu.
    allowed.extend(
        i18n::LOCALES
            .iter()
            .map(|entry| entry.native_name.to_owned()),
    );
    let allowed_refs: Vec<&str> = allowed.iter().map(String::as_str).collect();

    let is_non_latin_game_text = |s: &str| {
        if s.is_empty() {
            return false;
        }
        // Ignore RPG Maker escape codes like \C[2], \N[1], \V[12], \I[176].
        let mut chars = s.chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\\' && chars.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
                chars.next();
                if chars.peek() == Some(&'[') {
                    for inner in chars.by_ref() {
                        if inner == ']' {
                            break;
                        }
                    }
                }
                continue;
            }
            if ch.is_ascii_alphabetic() {
                return false;
            }
        }
        true
    };
    let is_control_code_token = |s: &str| {
        s.starts_with('\\')
            && s.len() <= 8
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '\\' | '[' | ']'))
    };
    let is_allowed_composite = |s: &str| -> bool {
        if !s.contains(" · ") {
            return false;
        }
        s.split(" · ").all(|part| {
            let p = part.trim();
            (p.starts_with('[') && p.ends_with(']'))
                || allowed_refs.contains(&p)
                || is_non_latin_game_text(p)
                || p == "Unity"
        })
    };

    let mut all_leaks: Vec<(String, Vec<String>)> = Vec::new();
    for (scene, out) in super::screenshots::render_all_scenes_for_test() {
        // Embedded install-guide markdown body is English documentation;
        // Activity event lines are intentionally English for bug reports.
        let mut leaks = Vec::new();
        for text in pseudo_locale_untranslated_texts(&out, &allowed_refs) {
            // Category chips prepend a coloured square `▪  ` before the pseudo-localized label.
            let stripped = text.strip_prefix("▪  ").unwrap_or(&text);
            if stripped.starts_with('[') && stripped.ends_with(']') {
                continue;
            }
            if is_non_latin_game_text(&text)
                || is_control_code_token(&text)
                || is_allowed_composite(&text)
            {
                continue;
            }
            if scene == "system-guide" {
                // Only modal chrome is translated; guide markdown content is English docs.
                continue;
            }
            if scene.starts_with("activity") {
                // Activity event lines stay English.
                continue;
            }
            if scene == "error-details" && text.contains("Caused by:") {
                // Raw anyhow error chains inside error banner details stay untranslated.
                continue;
            }
            leaks.push(text);
        }
        if !leaks.is_empty() {
            all_leaks.push((scene.to_owned(), leaks));
        }
    }

    assert!(
        all_leaks.is_empty(),
        "Untranslated English leaked under en-XA across {} scene(s):\n{all_leaks:#?}",
        all_leaks.len()
    );
}

#[test]
fn every_english_key_is_used_and_every_used_key_exists() {
    use std::collections::BTreeSet;
    use std::path::Path;

    let english = parse_ftl_messages(i18n::LOCALES[0].ftl).expect("en ftl must parse");
    let defined: BTreeSet<String> = english.keys().cloned().collect();

    // Collect every .rs file under crates/gui/src, excluding test-only files.
    fn collect_rs(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read crates/gui/src") {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                collect_rs(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if matches!(name, "i18n_tests.rs" | "tests.rs") {
                    continue;
                }
                out.push(path);
            }
        }
    }

    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rs(&src_root, &mut files);

    let mut direct_calls: BTreeSet<String> = BTreeSet::new();
    let mut all_string_literals: BTreeSet<String> = BTreeSet::new();

    for path in &files {
        let src = std::fs::read_to_string(path).expect("read source");
        // Extract all string literals `"..."` (single-line, simple ASCII keys).
        let bytes = src.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'"' {
                let start = i + 1;
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                if i < bytes.len() {
                    let lit = &src[start..i];
                    if !lit.is_empty()
                        && lit
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    {
                        all_string_literals.insert(lit.to_owned());
                    }
                }
            }
            i += 1;
        }

        // Extract direct tr("key"), tr_args("key", ...), tr_static("key") calls.
        for needle in ["tr(\"", "tr_args(\"", "tr_static(\""] {
            let mut rest = src.as_str();
            while let Some(pos) = rest.find(needle) {
                let after = &rest[pos + needle.len()..];
                if let Some(end) = after.find('"') {
                    let key = &after[..end];
                    if !key.is_empty() && !key.contains('{') {
                        direct_calls.insert(key.to_owned());
                    }
                    rest = &after[end + 1..];
                } else {
                    break;
                }
            }
        }
    }

    // Dynamic keys constructed at runtime via format!().
    let mut dynamic_keys: BTreeSet<String> = BTreeSet::new();
    for &lang in crate::runtime::TESTED_LANGUAGES {
        dynamic_keys.insert(format!("language-name-{lang}"));
    }

    let missing_in_ftl: Vec<&String> = direct_calls
        .iter()
        .filter(|k| !defined.contains(*k))
        .collect();
    assert!(
        missing_in_ftl.is_empty(),
        "Keys called via tr/tr_args/tr_static but missing from en/*.ftl: {missing_in_ftl:#?}"
    );

    let unused_in_src: Vec<&String> = defined
        .iter()
        .filter(|k| !all_string_literals.contains(*k) && !dynamic_keys.contains(*k))
        .collect();
    assert!(
        unused_in_src.is_empty(),
        "Keys defined in en/*.ftl but never referenced in crates/gui/src: {unused_in_src:#?}"
    );
}

#[test]
fn english_output_is_unchanged() {
    let _guard = i18n::ScopedLocale::new("en");

    // 45 representative messages across all 5 areas compared against exact
    // English strings from before the move to Fluent.
    let static_cases: &[(&str, &str)] = &[
        // Navigation & shared (rpgt.ftl)
        ("nav-tab-library", "Library"),
        ("nav-tab-translator", "Translator"),
        ("nav-tab-settings", "Settings"),
        ("nav-activity-button", "≋ Activity"),
        ("settings-group-translation", "Translation"),
        ("settings-group-games", "Games"),
        ("settings-group-playing", "Playing"),
        (
            "settings-group-activity-and-storage",
            "Activity and storage",
        ),
        ("settings-group-system-check", "System check"),
        ("settings-group-advanced", "Advanced"),
        (
            "first-run-step-language-heading",
            "Choose your target language",
        ),
        (
            "first-run-step-translator-heading",
            "Choose your translator",
        ),
        ("first-run-step-folders-heading", "Add game folders"),
        ("language-name-japanese", "Japanese"),
        ("language-name-chinese-simplified", "Chinese Simplified"),
        // Shell, library, first-run, system check, widgets, sections (shell.ftl)
        ("shell-window-title", "RPGT (Role Playing Game Translator)"),
        ("shell-translator-not-configured", "Not configured"),
        (
            "shell-status-return-to-library",
            "Return to Library to view progress.",
        ),
        ("picker-game-folder-title", "Choose a game folder"),
        ("picker-gguf-file-title", "Choose a GGUF model file"),
        ("library-search-placeholder", "⌕ Search"),
        ("library-refresh-tooltip", "Refresh library"),
        ("library-empty-no-matches", "No matching games"),
        ("library-empty-add-folder", "Add a game folder"),
        ("first-run-language-note", "You can change this per game."),
        ("first-run-action-continue", "Continue"),
        ("first-run-action-finish", "Finish"),
        ("system-check-popup-heading", "Missing software"),
        ("system-check-guide-proton", "How to install Proton"),
        ("system-check-action-check-again", "Check again"),
        ("widgets-language-choose", "Choose…"),
        ("widgets-state-enabled", "Enabled"),
        ("widgets-state-disabled", "Disabled"),
        ("game-sections-screen", "Screen"),
        ("game-sections-story", "Story"),
        // Game page (game.ftl)
        (
            "game-more-open-copy-disabled",
            "Translate or play to create a working copy.",
        ),
        // Translator & Settings (translator.ftl)
        (
            "translator-keychain-session-only",
            "The OS keychain is unavailable. The API key is kept for this session only.",
        ),
        (
            "translator-keychain-read-failed",
            "The API key could not be read from the OS keychain. Re-enter it in Translator.",
        ),
        ("settings-playing-game-gpu", "Game display GPU"),
        ("settings-advanced-request-logging", "Request logging"),
    ];

    for &(key, expected) in static_cases {
        assert_eq!(
            i18n::tr(key),
            expected,
            "English output changed for static key `{key}`"
        );
    }

    // Parameterized & plural messages across all areas.
    assert_eq!(
        i18n::tr_args(
            "first-run-step-progress",
            &[("step", 2usize.into()), ("total", 3usize.into())]
        ),
        "Step 2 of 3"
    );
    assert_eq!(
        i18n::tr_args(
            "nav-activity-unseen-problems",
            &[("count", 3usize.into()), ("formatted", "3".into())],
        ),
        "3 unseen problems"
    );
    assert_eq!(
        i18n::tr_args(
            "library-row-progress-lines",
            &[
                ("translated", "3,100".into()),
                ("total", 5000usize.into()),
                ("total_formatted", "5,000".into()),
            ],
        ),
        "3,100 / 5,000 lines"
    );
    assert_eq!(
        i18n::tr_args(
            "game-sections-eta-minutes",
            &[("count", 6usize.into()), ("formatted", "6".into())],
        ),
        "about 6 min"
    );
    assert_eq!(
        i18n::tr_args(
            "game-sections-eta-hours",
            &[("count", 3usize.into()), ("formatted", "3".into())],
        ),
        "about 3 h"
    );
    assert_eq!(
        i18n::tr_args(
            "game-autofix-finished",
            &[("count", 12usize.into()), ("formatted", "12".into())],
        ),
        "Auto fix finished 12 lines from the last session."
    );
    assert_eq!(
        i18n::tr_args(
            "widgets-model-menu-item-context",
            &[
                ("model", "alpha-8b".into()),
                ("count", 32768usize.into()),
                ("tokens", "32,768".into()),
            ],
        ),
        "alpha-8b · 32,768 tokens"
    );
    assert_eq!(
        i18n::tr_args(
            "translator-own-error-context-too-small",
            &[
                ("count", 4096u64.into()),
                ("context", "4096".into()),
                ("minimum", "8192".into()),
            ],
        ),
        "This model has a context of 4096 tokens. RPGT needs at least 8192."
    );
}

#[test]
fn plural_fixes_use_singular_for_one() {
    let _guard = i18n::ScopedLocale::new("en");

    assert_eq!(
        i18n::tr_args(
            "game-autofix-finished",
            &[("count", 1usize.into()), ("formatted", "1".into())],
        ),
        "Auto fix finished 1 line from the last session."
    );
    assert_eq!(
        i18n::tr_args(
            "game-autofix-finished-with-failed",
            &[
                ("count", 1usize.into()),
                ("formatted", "1".into()),
                ("failed", 1usize.into()),
                ("failed_formatted", "1".into()),
            ],
        ),
        "Auto fix finished 1 line from the last session. Activity lists the 1 it couldn't do."
    );
    assert_eq!(
        i18n::tr_args(
            "widgets-model-menu-item-context",
            &[
                ("model", "m".into()),
                ("count", 1usize.into()),
                ("tokens", "1".into()),
            ],
        ),
        "m · 1 token"
    );
    assert_eq!(
        i18n::tr_args(
            "widgets-model-menu-item-context-thinks",
            &[
                ("model", "m".into()),
                ("count", 1usize.into()),
                ("tokens", "1".into()),
            ],
        ),
        "m · 1 token · thinks before answering"
    );
    assert_eq!(
        i18n::tr_args(
            "widgets-model-menu-item-context-direct",
            &[
                ("model", "m".into()),
                ("count", 1usize.into()),
                ("tokens", "1".into()),
            ],
        ),
        "m · 1 token · answers directly"
    );
    assert_eq!(
        i18n::tr_args(
            "translator-own-error-context-too-small",
            &[
                ("count", 1u64.into()),
                ("context", "1".into()),
                ("minimum", "8192".into()),
            ],
        ),
        "This model has a context of 1 token. RPGT needs at least 8192."
    );
    assert_eq!(
        i18n::tr_args(
            "library-row-progress-lines",
            &[
                ("translated", "1".into()),
                ("total", 1usize.into()),
                ("total_formatted", "1".into()),
            ],
        ),
        "1 / 1 line"
    );
}

/// Every ✓ row in `locales/glossary.md` names the message that shows the term
/// on its own; each shipped translation must use the glossary's exact form there.
#[test]
fn locales_follow_glossary() {
    const GLOSSARY: &str = include_str!("../../locales/glossary.md");
    const ANCHORS: &[(&str, &str)] = &[
        ("Library", "nav-tab-library"),
        ("Translator", "nav-tab-translator"),
        ("Settings", "nav-tab-settings"),
        ("Activity", "activity-header-title"),
        ("Auto fix", "game-autofix-toggle"),
        ("Self Host", "translator-source-self-host"),
        ("Local", "translator-source-local"),
        ("External", "translator-source-external"),
        ("Full copy", "game-more-full-copy"),
        ("Change text on draw", "game-more-draw-time"),
        ("Translate", "game-action-translate"),
        ("Play", "game-action-play"),
        ("Close game", "game-action-close-game"),
        ("Improve", "editor-action-improve"),
        ("Text fitting", "settings-translation-text-fitting"),
        ("Translation Editor", "editor-header-title"),
        ("Thinking", "translator-col-thinking"),
        ("Your models", "translator-own-heading"),
        ("Translation device", "translator-hardware-device"),
        ("System check", "settings-group-system-check"),
    ];

    let rows: Vec<Vec<&str>> = GLOSSARY
        .lines()
        .filter(|line| line.starts_with("| ") && !line.starts_with("|---"))
        .map(|line| {
            line.trim()
                .trim_matches('|')
                .split('|')
                .map(str::trim)
                .collect()
        })
        .collect();
    let header = rows.first().expect("glossary has a table");
    assert_eq!(header.first(), Some(&"English"), "glossary table header");
    let columns: Vec<&str> = header[1..header.len() - 1].to_vec();

    let mut checked = 0;
    let mut problems = Vec::new();
    for row in rows.iter().skip(1).filter(|row| row.last() == Some(&"✓")) {
        let label = row[0].split(" (").next().unwrap_or(row[0]);
        let Some(&(_, key)) = ANCHORS.iter().find(|(name, _)| *name == label) else {
            problems.push(format!("✓ row `{}` has no anchor message", row[0]));
            continue;
        };
        for entry in i18n::LOCALES.iter().skip(1) {
            let Some(column) = columns.iter().position(|tag| *tag == entry.tag) else {
                problems.push(format!("glossary has no column for `{}`", entry.tag));
                continue;
            };
            let term = row[column + 1];
            let _guard = i18n::ScopedLocale::new(entry.tag);
            let shown = i18n::tr(key);
            if !shown.to_lowercase().contains(&term.to_lowercase()) {
                problems.push(format!(
                    "{}: `{key}` is {shown:?}, glossary says {term:?}",
                    entry.tag
                ));
            }
            checked += 1;
        }
    }
    assert!(
        problems.is_empty(),
        "glossary mismatches:\n{}",
        problems.join("\n")
    );
    assert!(
        checked >= ANCHORS.len() * (i18n::LOCALES.len() - 1),
        "only {checked} glossary terms were checked"
    );
}
