//! TranslatorTextFit: the runtime plugin that shrinks overflowing text.
//!
//! RPG Maker draws text at a fixed size and clips whatever does not fit, and
//! English from Japanese routinely runs several times longer than the original.
//! The plugin ships verbatim from `assets/TranslatorTextFit.js` and extends
//! the drawing methods in the working copy.
//!
//! It is registered after the game's plugins so its wrappers can extend
//! theirs. It is parameterised through plugins.js, so the script can be
//! installed verbatim.
//! Unsafe destinations stop injection. After the paths pass inspection, an
//! installation failure is reported and the game keeps its original renderer.

use super::{data::dump_plugins_js, plugins::split};
use crate::config::Settings;
use crate::{cache::TranslationCache, config::DEFAULT_TEXT_FIT_MIN_FONT_SIZE, detect::Game};
use anyhow::{Context, Result};
use serde_json::{json, Map, Value};
use std::{collections::BTreeSet, fs, io, path::Path, sync::OnceLock};

pub const PLUGIN_NAME: &str = "TranslatorTextFit";
pub const PLUGIN_FILE: &str = "TranslatorTextFit.js";
/// The plugins.js entry description the editor shows. The plugin file itself
/// carries its own version and summary in `@plugindesc`; this line only has
/// to say what the entry is and that it is managed — the working copy's
/// entry and installed file are written together and always agree.
pub const PLUGIN_DESCRIPTION: &str = "Auto-shrinks translated text that would overflow its window \
                                      (single-line, drawTextEx and message draws). \
                                      Installed by RPG Translator - do not edit.";

/// The plugin source, compiled into the binary so the tool is self-contained.
pub const PLUGIN_SOURCE: &str = include_str!("../../../../../assets/TranslatorTextFit.js");

fn as_bool(v: Option<&Value>, default: bool) -> bool {
    match v {
        None => default,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(default),
        Some(Value::String(s)) => {
            matches!(
                s.trim().to_lowercase().as_str(),
                "true" | "1" | "on" | "yes"
            )
        }
        Some(_) => default,
    }
}

pub(crate) fn backstop_enabled(cfg: &Settings) -> bool {
    cfg.text_fit
        .text_backstop_enabled
        .unwrap_or_else(|| as_bool(cfg.extra("text_backstop_enabled"), true))
}

fn as_usize(v: Option<&Value>, default: usize) -> usize {
    match v {
        Some(Value::Number(n)) => n.as_u64().map(|u| u as usize).unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(default),
        _ => default,
    }
}

/// Translator config keys -> the plugin's parameters, with the reference
/// tool's defaults (fit messages off, single/multi-line on, floor 8 px).
pub fn params(cfg: &Settings) -> Value {
    let excluded: Vec<Value> = match cfg.extra("text_fit_excluded_windows") {
        Some(Value::String(s)) => s
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(Value::from)
            .collect(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| Value::String(v.as_str().unwrap_or_default().to_string()))
            .collect(),
        _ => Vec::new(),
    };
    // "Window_Class:width[:margin]" pairs (a comma-separated string or an
    // array). A cell is a layout region inside a window — a bar or column
    // drawn behind text by the game's own layout plugin — that MV's
    // widthless drawTextEx never learns. It is normally *measured* at runtime
    // from the companion value the game right-aligns in the same row; this
    // list is the override for a row that draws no companion value, and a
    // class named here is never taken from what the plugin learned. The
    // optional margin is room kept clear at the cell's right edge for that
    // value. Not in the Settings tab, empty by default.
    let cells: Vec<Value> = match cfg.extra("text_fit_cell_widths") {
        Some(Value::String(s)) => s
            .split(',')
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(Value::from)
            .collect(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| Value::String(v.as_str().unwrap_or_default().to_string()))
            .collect(),
        _ => Vec::new(),
    };
    let default_min = DEFAULT_TEXT_FIT_MIN_FONT_SIZE as usize;
    let min_font = cfg
        .text_fit
        .text_fit_min_font_size
        .and_then(|size| usize::try_from(size).ok())
        .unwrap_or_else(|| as_usize(cfg.extra("text_fit_min_font_size"), default_min))
        .clamp(default_min, 96);
    json!({
        "enabled": cfg.text_fit.text_fit_enabled.unwrap_or_else(|| as_bool(cfg.extra("text_fit_enabled"), true)),
        "minFontSize": min_font,
        "fitMessages": cfg.text_fit.text_fit_messages.unwrap_or_else(|| as_bool(cfg.extra("text_fit_messages"), false)),
        "fitSingleLine": cfg.text_fit.text_fit_single_line.unwrap_or_else(|| as_bool(cfg.extra("text_fit_single_line"), true)),
        "fitMultiLine": cfg.text_fit.text_fit_multi_line.unwrap_or_else(|| as_bool(cfg.extra("text_fit_multi_line"), true)),
        "excludedWindows": excluded,
        "cellWidths": cells,
    })
}

/// The plugins.js entry for the plugin.
pub fn build_entry(parameters: &Value) -> Value {
    json!({
        "name": PLUGIN_NAME,
        "status": true,
        "description": PLUGIN_DESCRIPTION,
        "parameters": parameters,
    })
}

/// Drop any existing entry so re-installing is idempotent.
pub fn strip_entry(entries: &[Value]) -> Vec<Value> {
    entries
        .iter()
        .filter(|e| e.get("name").and_then(|n| n.as_str()) != Some(PLUGIN_NAME))
        .cloned()
        .collect()
}

fn slot_pattern() -> &'static regex::Regex {
    static SLOTS: OnceLock<regex::Regex> = OnceLock::new();
    SLOTS.get_or_init(|| regex::Regex::new(r"(?i)%[1-9][0-9]*|\\[VNP]\[[0-9]+\]").unwrap())
}

pub(crate) fn plain_display(text: &str) -> bool {
    !text.contains('\\') && display_characters(text)
}

fn display_characters(text: &str) -> bool {
    !text.chars().any(|ch| ch.is_control() && ch != '\n')
}

/// The plain spans that SubstituteRich can match after MV/MZ has converted
/// message escapes. Neither an escape's payload nor prose on the other side
/// of a formatting boundary is part of that backstop key.
pub(crate) fn rich_display_spans(text: &str) -> impl Iterator<Item = &str> {
    static DELIMITER: OnceLock<regex::Regex> = OnceLock::new();
    DELIMITER
        .get_or_init(|| {
            regex::Regex::new(
                r"(?i)[\n\x0c]|\x1btr\{[^{}\r\n]+\}|\x1b!|\x1b(?:[a-z]+|[$.|^><{}\\])(?:\[[^\]\n\x0c]*\])?",
            )
            .expect("converted display delimiters")
        })
        .split(text)
}

fn template_parts(text: &str, slots: &mut Vec<String>) -> Option<Vec<Value>> {
    let mut parts = Vec::new();
    let mut offset = 0;
    for token in slot_pattern().find_iter(text) {
        let literal = &text[offset..token.start()];
        if !plain_display(literal) || (!parts.is_empty() && literal.is_empty()) {
            return None;
        }
        let key = token.as_str().to_ascii_uppercase();
        let id = slots
            .iter()
            .position(|slot| *slot == key)
            .unwrap_or_else(|| {
                let id = slots.len();
                slots.push(key);
                id
            });
        parts.extend([json!(literal), json!(id)]);
        offset = token.end();
    }
    let suffix = &text[offset..];
    if parts.is_empty() || !plain_display(suffix) {
        return None;
    }
    parts.push(json!(suffix));
    Some(parts)
}

fn pattern(source: &str, answer: &str) -> Option<Value> {
    let mut slots = Vec::new();
    let from = template_parts(source, &mut slots)?;
    // A bare placeholder could match every display line. Keep an anchored
    // literal and cap the number of slots for a cheap test on each draw.
    if slots.len() > 8
        || !from
            .iter()
            .filter_map(Value::as_str)
            .any(|part| part.chars().any(char::is_alphabetic))
    {
        return None;
    }
    let count = slots.len();
    let to = template_parts(answer, &mut slots)?;
    (slots.len() == count).then(|| json!([from, to]))
}

/// A translated actor name can already be present in the observed source
/// (the game resolved the actor before it passed the line to the renderer).
/// Only use a corroborated name appearing once and unchanged in both strings.
fn named_pattern(source: &str, answer: &str, names: &BTreeSet<&str>) -> Option<Value> {
    if !plain_display(source) || !plain_display(answer) || source.contains('\n') {
        return None;
    }
    let mut candidates = names.iter().filter_map(|&name| {
        let (before, after) = source.split_once(name)?;
        let (prefix, suffix) = answer.split_once(name)?;
        if before.contains(name)
            || after.contains(name)
            || prefix.contains(name)
            || suffix.contains(name)
            || before
                .chars()
                .chain(after.chars())
                .filter(|ch| ch.is_alphabetic())
                .count()
                < 4
            || [before.chars().next_back(), after.chars().next()]
                .into_iter()
                .flatten()
                .any(|ch| {
                    ch.is_alphanumeric()
                        && crate::scriptcheck::char_script(ch)
                            == name.chars().find_map(crate::scriptcheck::char_script)
                })
        {
            return None;
        }
        Some(json!([[before, 0, after], [prefix, 0, suffix]]))
    });
    let candidate = candidates.next()?;
    candidates.next().is_none().then_some(candidate)
}

fn number_runs(text: &str) -> impl Iterator<Item = regex::Match<'_>> {
    static NUMBERS: OnceLock<regex::Regex> = OnceLock::new();
    NUMBERS
        .get_or_init(|| regex::Regex::new(r"[0-9]+").unwrap())
        .find_iter(text)
}

/// Recognize the observed gallery count shape. An ordinary number in a
/// title or name is not evidence of a counter.
fn ratio(text: &str) -> Option<[regex::Match<'_>; 2]> {
    if !plain_display(text) || text.contains('\n') || slot_pattern().is_match(text) {
        return None;
    }
    let mut numbers = number_runs(text);
    let (first, second) = (numbers.next()?, numbers.next()?);
    (numbers.next().is_none()
        && matches!(text[first.end()..second.start()].trim(), "/" | "／")
        && [first, second].iter().all(|m| m.len() <= 9)
        && text.chars().any(char::is_alphabetic))
    .then_some([first, second])
}

/// A single observed count is only generalized when its immediate
/// delimiter is a label colon. The numeric runtime matcher checks the slot.
pub(crate) fn single_count(text: &str) -> Option<regex::Match<'_>> {
    if !plain_display(text) || text.contains('\n') {
        return None;
    }
    let mut numbers = number_runs(text);
    let number = numbers.next()?;
    (number.len() <= 9
        && numbers.next().is_none()
        && text[..number.start()].trim_end().ends_with([':', '：'])
        && text.chars().any(char::is_alphabetic))
    .then_some(number)
}

fn numeric_pattern(source: &str, answer: &str) -> Option<Value> {
    let from: Vec<_> = ratio(source).map_or_else(
        || single_count(source).into_iter().collect(),
        |numbers| numbers.to_vec(),
    );
    let to: Vec<_> = number_runs(answer).collect();
    if from.is_empty()
        || !plain_display(answer)
        || answer.contains('\n')
        || from.len() != to.len()
        || !from.iter().zip(&to).all(|(a, b)| a.as_str() == b.as_str())
    {
        return None;
    }
    let parts = |text: &str, numbers: &[regex::Match<'_>]| {
        let mut parts = Vec::new();
        let mut start = 0;
        for (i, number) in numbers.iter().enumerate() {
            parts.extend([json!(&text[start..number.start()]), json!(i)]);
            start = number.end();
        }
        parts.push(json!(&text[start..]));
        parts
    };
    Some(json!([parts(source, &from), parts(answer, &to)]))
}

pub(crate) fn runtime_answer(source: &str, answer: &str) -> bool {
    display_pair(source, answer)
        && plain_display(answer)
        && (ratio(source).is_none() || numeric_pattern(source, answer).is_some())
}

pub(crate) fn assess_runtime(
    entry: Option<(&str, &Map<String, Value>)>,
    source: &str,
) -> (bool, bool) {
    let (usable, reviewed) = crate::pipeline::assess(entry, source);
    (
        usable && entry.is_some_and(|(answer, _)| runtime_answer(source, answer)),
        reviewed,
    )
}

fn display_pair(source: &str, answer: &str) -> bool {
    source != answer
        && !crate::codes::text_key_only(source)
        && source.matches('\n').count() == answer.matches('\n').count()
        && source
            .split('\n')
            .zip(answer.split('\n'))
            .all(|(from, to)| from.trim().is_empty() == to.trim().is_empty())
}

pub(crate) fn live_rows(source: &str, answer: &str) -> impl Iterator<Item = Value> {
    let safe = display_pair(source, answer);
    let exact = (plain_display(source) && runtime_answer(source, answer))
        .then(|| json!({"v": 1, "exact": [source, answer]}));
    let rich = (safe
        && source.contains('\\')
        && display_characters(source)
        && display_characters(answer)
        && crate::codes::raw_codes_ok(source, answer))
    .then(|| json!({"v": 1, "rich": [source, answer]}));
    let pattern = safe
        .then(|| pattern(source, answer))
        .flatten()
        .map(|row| json!({"v": 1, "pattern": row}));
    let numeric = safe
        .then(|| numeric_pattern(source, answer))
        .flatten()
        .map(|row| json!({"v": 1, "numeric": row}));
    exact.into_iter().chain(rich).chain(pattern).chain(numeric)
}

/// The rows for a line only seen on screen (Auto fix). Such a line is often
/// built from a template, a log entry or a counter, and shows other numbers
/// the next time. Where the answer keeps each number of the source exactly
/// once, the numbers become numeric slots, anchored by the literal text.
pub(crate) fn runtime_rows(source: &str, answer: &str) -> Vec<Value> {
    let mut rows: Vec<Value> = live_rows(source, answer).collect();
    if let Some(row) = template_numbers(source, answer) {
        let row = json!({"v": 1, "numeric": row});
        if !rows.contains(&row) {
            rows.push(row);
        }
    }
    rows
}

fn template_numbers(source: &str, answer: &str) -> Option<Value> {
    if !runtime_answer(source, answer) || source.contains('\n') || answer.contains('\n') {
        return None;
    }
    let from: Vec<_> = number_runs(source).collect();
    let to: Vec<_> = number_runs(answer).collect();
    // The plugin's numeric rows hold one or two slots.
    if from.is_empty() || from.len() > 2 || from.len() != to.len() {
        return None;
    }
    if from.iter().any(|number| number.len() > 9)
        || (from.len() == 2 && from[0].as_str() == from[1].as_str())
    {
        return None;
    }
    let slot = |number: &regex::Match<'_>| {
        from.iter()
            .position(|source| source.as_str() == number.as_str())
    };
    let slots: Vec<usize> = to.iter().map(slot).collect::<Option<_>>()?;
    if slots.len() == 2 && slots[0] == slots[1] {
        return None;
    }
    let parts = |text: &str, numbers: &[regex::Match<'_>], ids: &[usize]| {
        let mut parts = Vec::new();
        let mut start = 0;
        for (number, id) in numbers.iter().zip(ids) {
            parts.extend([json!(&text[start..number.start()]), json!(id)]);
            start = number.end();
        }
        parts.push(json!(&text[start..]));
        parts
    };
    let from_parts = parts(source, &from, &[0, 1][..from.len()]);
    // An anchor of real text keeps the row to this template.
    let anchored = from_parts
        .iter()
        .filter_map(Value::as_str)
        .any(|part| part.chars().any(char::is_alphabetic));
    anchored.then(|| json!([from_parts, parts(answer, &to, &slots)]))
}

pub(crate) use crate::game_store::append_live;

pub(crate) fn seen_for_backstop(game: &Game, cache: &TranslationCache) -> Result<BTreeSet<String>> {
    let (src, tgt) = (&cache.source_lang, &cache.target_lang);
    let mut seen = crate::observe::drawn_sightings(game, src, tgt)?;
    retain_backstop_sources(&mut seen, cache);
    Ok(seen)
}

pub(crate) fn retain_backstop_sources(seen: &mut BTreeSet<String>, cache: &TranslationCache) {
    let (src, tgt) = (&cache.source_lang, &cache.target_lang);
    // A cache hit corroborates a short label that the coverage measurement
    // abstains on. Draws with substantial mixed-language residue can be
    // composed around an already translated actor name.
    seen.retain(|text| {
        cache.get_with_meta(text).is_some()
            && (crate::observe::runtime_source_language(text, src, tgt)
                || matches!(
                    crate::scriptcheck::completeness(text, src, tgt),
                    "untranslated" | "unknown"
                ))
    });
}

fn backstop(
    seen: &BTreeSet<String>,
    lookahead: &BTreeSet<String>,
    extracted: &BTreeSet<&str>,
    cache: &TranslationCache,
    actor_names: &BTreeSet<&str>,
) -> Value {
    let mut exact = Vec::new();
    let mut patterns = Vec::new();
    let mut numeric = Vec::new();
    let candidates: BTreeSet<_> = seen
        .iter()
        .map(String::as_str)
        .chain(lookahead.iter().map(String::as_str))
        .chain(
            extracted
                .iter()
                .copied()
                .filter(|text| slot_pattern().is_match(text)),
        )
        .collect();
    for source in candidates {
        let entry = cache.get_with_meta(source);
        if let Some((answer, _)) = entry.filter(|_| crate::pipeline::assess(entry, source).0) {
            if !display_pair(source, answer) {
                continue;
            }
            // A lookahead pattern's `%N` text is never drawn as it stands.
            let whole = seen.contains(source)
                || (lookahead.contains(source) && !slot_pattern().is_match(source));
            if whole && plain_display(source) && runtime_answer(source, answer) {
                exact.push([source, answer]);
                if let Some(row) = numeric_pattern(source, answer) {
                    if !numeric.contains(&row) {
                        numeric.push(row);
                    }
                }
            }
            if let Some(pattern) = pattern(source, answer).or_else(|| {
                seen.contains(source)
                    .then(|| named_pattern(source, answer, actor_names))
                    .flatten()
            }) {
                if !patterns.contains(&pattern) {
                    patterns.push(pattern);
                }
            }
        }
    }
    let mut table = json!({"version": 1, "exact": exact, "patterns": patterns});
    if !numeric.is_empty() {
        table["numeric"] = json!(numeric);
    }
    table
}

/// Engine terms: the command words `Window_NameInput` draws from the
/// core's own tables — the same in MV 1.6.x and MZ — as (language, page
/// labels, OK). The Japanese pages label their page button with the page it
/// leads to; the Latin pages label it `Page`.
const NAME_INPUT_WORDS: &[(&str, &[&str], &[&str])] = &[
    ("Japanese", &["カナ", "英数", "かな"], &["決定"]),
    ("English", &["Page"], &["OK"]),
];

/// Window-scoped rows that draw the name-entry commands in the core's own
/// words for the target language. The character tables and the system
/// locale are not touched. A role becomes a row only where the target has a
/// single word for it.
pub(crate) fn engine_terms(source: &str, target: &str) -> Option<Value> {
    let words = |language: &str| {
        let key = crate::lang::canonical_lang_key(language);
        NAME_INPUT_WORDS
            .iter()
            .find(|(name, _, _)| crate::lang::canonical_lang_key(name) == key)
    };
    let ((_, src_page, src_ok), (_, tgt_page, tgt_ok)) = (words(source)?, words(target)?);
    let mut rows = Vec::new();
    for (from, to) in [(src_page, tgt_page), (src_ok, tgt_ok)] {
        if let [answer] = to {
            rows.extend(
                from.iter()
                    .filter(|word| *word != answer)
                    .map(|word| [*word, *answer]),
            );
        }
    }
    (!rows.is_empty()).then(|| json!({ "Window_NameInput": rows }))
}

struct Font {
    file: &'static str,
    bytes: &'static [u8],
    scripts: &'static [&'static str],
}

const FONTS: &[Font] = &[
    Font {
        file: "RPGMrtLatin.ttf",
        bytes: include_bytes!("../../../../../assets/fonts/RPGMrtLatin.ttf"),
        scripts: &["Latin", "Cyrillic"],
    },
    Font {
        file: "RPGMrtCJK.ttf",
        bytes: include_bytes!("../../../../../assets/fonts/RPGMrtCJK.ttf"),
        scripts: &["Han", "Hangul"],
    },
    Font {
        file: "RPGMrtThai.ttf",
        bytes: include_bytes!("../../../../../assets/fonts/RPGMrtThai.ttf"),
        scripts: &["Thai"],
    },
    Font {
        file: "RPGMrtArabic.ttf",
        bytes: include_bytes!("../../../../../assets/fonts/RPGMrtArabic.ttf"),
        scripts: &["Arabic"],
    },
    Font {
        file: "RPGMrtHebrew.ttf",
        bytes: include_bytes!("../../../../../assets/fonts/RPGMrtHebrew.ttf"),
        scripts: &["Hebrew"],
    },
];

fn primary_display_script(language: &str) -> Option<&'static str> {
    // Aliases for RTL targets outside the language-identification matrix.
    const ADDITIONAL_SCRIPTS: &[(&str, &[&str])] = &[
        ("Arabic", &["persian", "fa", "fas", "farsi", "فارسی"]),
        ("Hebrew", &["hebrew", "he", "heb", "עברית"]),
    ];
    let name = crate::lang::lang_normalize(language);
    ADDITIONAL_SCRIPTS
        .iter()
        .find_map(|(script, aliases)| aliases.contains(&name.as_str()).then_some(*script))
        .or_else(|| {
            crate::scriptcheck::primary_scripts(language)?
                .first()
                .copied()
        })
}

/// A font with the language's letters, and its licence.
pub(crate) fn display_font(language: &str) -> Option<(&'static [u8], &'static [u8])> {
    let script = primary_display_script(language)?;
    let font = FONTS.iter().find(|font| font.scripts.contains(&script))?;
    Some((font.bytes, FONT_LICENSE))
}

const FONT_LICENSE: &[u8] = include_bytes!("../../../../../assets/fonts/OFL.txt");
const FONT_DIR: &str = "rpgmrt-fonts";

/// All install paths are checked here, including the nested asset directory.
pub(super) fn install_display(
    game: &Game,
    copy: &Path,
    cfg: &Settings,
    target: &str,
    injected: Option<crate::engine::TextFitInput<'_>>,
) -> Result<String> {
    crate::workdir::guard_copy(copy, &game.path)?;
    let js = Path::new(&game.js_base);
    let plugins = js.join("plugins");
    for path in [js.join("plugins.js"), plugins.join(PLUGIN_FILE)] {
        crate::platform::verify_write(copy, &path)?;
    }

    let mut parameters = params(cfg);
    let fit = parameters["enabled"] == true;
    let substitute = backstop_enabled(cfg);
    let mut notes = Vec::new();
    let mut active = fit || injected.is_none();
    if let Some(crate::engine::TextFitInput {
        cache: Some(cache),
        extraction,
        lookahead: reused_lookahead,
    }) = injected.as_ref().filter(|_| substitute)
    {
        match seen_for_backstop(game, cache) {
            Ok(seen) => {
                let extracted = extraction
                    .locations
                    .iter()
                    .map(|(_, _, text)| text.as_str())
                    .chain(extraction.script_lits.iter().map(|lit| lit.value.as_str()))
                    .collect();
                let actors_cached = super::data::load_data_file_shared(&super::layout::data_path(
                    game,
                    "Actors.json",
                ))
                .ok();
                let actors = actors_cached
                    .as_ref()
                    .and_then(|cached| cached.value.as_array())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let names = actors
                    .iter()
                    .filter_map(|actor| actor["name"].as_str())
                    .filter_map(|source| cache.get(source))
                    .filter(|name| name.chars().filter(|ch| ch.is_alphabetic()).count() >= 2)
                    .collect();
                // The lookahead pass's answers become rows here too.
                let lookahead: BTreeSet<String> = match reused_lookahead {
                    Some(reused) => reused
                        .iter()
                        .cloned()
                        // Names a script compares stay in the source language on
                        // disk; the backstop draws them translated.
                        .chain(extraction.backstop_names.iter().cloned())
                        .collect(),
                    None => {
                        let assets = game.assets();
                        super::lookahead::candidates(
                            game,
                            (&cache.source_lang, &cache.target_lang),
                            &|text| extraction.seen.contains(text),
                            assets.as_ref(),
                        )
                        .into_iter()
                        .map(|candidate| candidate.text)
                        // Names a script compares stay in the source language on
                        // disk; the backstop draws them translated.
                        .chain(extraction.backstop_names.iter().cloned())
                        .collect()
                    }
                };
                let mut table = backstop(&seen, &lookahead, &extracted, cache, &names);
                let terms = engine_terms(&cache.source_lang, &cache.target_lang);
                let engine = terms.as_ref().map_or(0, |terms| {
                    terms.as_object().map_or(0, |windows| {
                        windows
                            .values()
                            .filter_map(Value::as_array)
                            .map(Vec::len)
                            .sum()
                    })
                });
                if let Some(terms) = terms {
                    table["windows"] = terms;
                }
                let exact = table["exact"].as_array().unwrap().len();
                let patterns = table["patterns"].as_array().unwrap().len()
                    + table["numeric"].as_array().map_or(0, Vec::len);
                if exact + patterns + engine > 0 {
                    // A JSON string keeps the plugin parameter compatible with
                    // the engine's string-valued plugin-parameter convention.
                    parameters["backstop"] = table
                        .to_string()
                        .replace('\u{2028}', "\\u2028")
                        .replace('\u{2029}', "\\u2029")
                        .into();
                    active = true;
                    notes.push(format!(
                        "backstop: {exact} exact, {patterns} patterns, {engine} engine terms"
                    ));
                }
            }
            Err(error) => notes.push(format!(
                "backstop: could not read observer ledger ({error})"
            )),
        }
    } else if injected.is_none() && substitute {
        // Play may start before injection. Keep any static backstop that was
        // built on an earlier run, and install the polling hook for live rows.
        match fs::read_to_string(copy.join(js.join("plugins.js"))) {
            Ok(raw) => {
                if let Some((_, body, _)) = split(&raw) {
                    if let Ok(entries) = serde_json::from_str::<Vec<Value>>(&body) {
                        if let Some(entry) =
                            entries.iter().find(|entry| entry["name"] == PLUGIN_NAME)
                        {
                            parameters["backstop"] = entry["parameters"]["backstop"].clone();
                        }
                    }
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok("text-fit: no plugins.js found - live translations unavailable".into())
            }
            Err(error) => return Err(error).context("reading plugin list for live translations"),
        }
    }

    let script = primary_display_script(target);
    parameters["rtl"] = matches!(script, Some("Arabic" | "Hebrew")).into();
    if let Some(font) = FONTS
        .iter()
        .find(|font| active && script.is_some_and(|script| font.scripts.contains(&script)))
    {
        let dir = plugins.join(FONT_DIR);
        for file in [font.file, "OFL.txt"] {
            crate::platform::verify_write(copy, &dir.join(file))?;
        }
        let write_font = (|| -> Result<()> {
            fs::create_dir_all(copy.join(&dir))?;
            crate::config::atomic_write(&copy.join(dir.join("OFL.txt")), FONT_LICENSE)?;
            crate::config::atomic_write(&copy.join(dir.join(font.file)), font.bytes)?;
            Ok(())
        })();
        match write_font {
            Ok(()) => {
                parameters["font"] = font.file.into();
                active = true;
            }
            Err(error) => notes.push(format!(
                "text-fit: fallback font could not be installed ({error})"
            )),
        }
    }
    notes.push(install(
        &copy.join(plugins),
        &copy.join(js.join("plugins.js")),
        &parameters,
        active,
    ));
    Ok(notes.join("; "))
}

/// Install (or, when disabled, remove) the plugin in a working copy.
/// Returns a log line; nothing here may abort an injection, so every failure
/// degrades to a message. A game with clipped text is still a translated game.
fn install(js_dir: &Path, plugins_js: &Path, parameters: &Value, active: bool) -> String {
    if !active {
        return match uninstall(js_dir, plugins_js) {
            Ok(true) => "text-fit: disabled - removed previously installed plugin".into(),
            Ok(false) => "text-fit: disabled in config".into(),
            Err(_) => "text-fit: could not remove the previous install".into(),
        };
    }
    let Ok(raw) = std::fs::read_to_string(plugins_js) else {
        return "text-fit: no plugins.js found - plugin not installed".into();
    };
    let Some((header, body, tail)) = split(&raw) else {
        return "text-fit: plugins.js not parseable - plugin not installed".into();
    };
    let Ok(entries) = serde_json::from_str::<Vec<Value>>(&body) else {
        return "text-fit: plugins.js not parseable - plugin not installed".into();
    };

    let mut updated = strip_entry(&entries);
    updated.push(build_entry(parameters));
    let written = (|| -> Result<()> {
        std::fs::create_dir_all(js_dir)?;
        let script = js_dir.join(PLUGIN_FILE);
        if crate::config::read_regular(&script)?.as_deref() != Some(PLUGIN_SOURCE.as_bytes()) {
            crate::config::atomic_write(&script, PLUGIN_SOURCE.as_bytes())?;
        }
        if updated != entries {
            let output = format!("{header}{}{tail}", dump_plugins_js(&updated));
            crate::config::atomic_write(plugins_js, output.as_bytes())?;
        }
        Ok(())
    })();
    match written {
        Ok(()) => format!("text-fit: installed {PLUGIN_FILE}"),
        Err(e) => format!("text-fit: install failed ({e})"),
    }
}

/// Remove the plugin file and its entry. Safe when nothing is installed.
pub fn uninstall(js_dir: &Path, plugins_js: &Path) -> Result<bool> {
    let mut changed = false;
    match fs::read_to_string(plugins_js) {
        Ok(raw) => {
            let (header, body, tail) =
                split(&raw).ok_or_else(|| anyhow::anyhow!("plugins.js not parseable"))?;
            let entries = serde_json::from_str::<Vec<Value>>(&body)?;
            let kept = strip_entry(&entries);
            if kept.len() != entries.len() {
                let output = format!("{header}{}{tail}", dump_plugins_js(&kept));
                crate::config::atomic_write(plugins_js, output.as_bytes())?;
                changed = true;
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    match fs::remove_file(js_dir.join(PLUGIN_FILE)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(changed),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_runtime_spans_keep_exact_text_and_skip_converted_codes() {
        assert_eq!(
            rich_display_spans("Left \x1bC[3]take the lantern\x1bC[0] now\x0cNext page")
                .filter(|span| !span.is_empty())
                .collect::<Vec<_>>(),
            ["Left ", "take the lantern", " now", "Next page"]
        );
        assert_eq!(
            rich_display_spans("\x1b![Please wait.]").collect::<Vec<_>>(),
            ["", "[Please wait.]"]
        );
    }

    #[test]
    fn live_rows_keep_live_counts_and_blank_line_positions() {
        let source = "Found paintings 0 / 25";
        let answer = "Peintures trouvées 0 sur 25";
        assert_eq!(
            live_rows(source, answer).collect::<Vec<_>>(),
            [
                json!({"v": 1, "exact": [source, answer]}),
                json!({"v": 1, "numeric": [["Found paintings ", 0, " / ", 1, ""],
                    ["Peintures trouvées ", 0, " sur ", 1, ""]]}),
            ],
        );
        assert_eq!(live_rows(source, "Peintures trouvées 25 sur 0").count(), 0);
        assert_eq!(live_rows("First\n\nLast", "Premier\nDernier\n").count(), 0);
    }

    #[test]
    fn live_rows_preserve_backstop_slots_and_reject_unsafe_pairs() {
        let source = r"Gained \V[3] gold";
        let answer = r"Obtenido: \V[3] de oro";
        assert_eq!(
            live_rows(source, answer).collect::<Vec<_>>(),
            [
                json!({"v": 1, "rich": [source, answer]}),
                json!({"v": 1, "pattern": [["Gained ", 0, " gold"], ["Obtenido: ", 0, " de oro"]]}),
            ]
        );
        assert_eq!(
            live_rows("Hello\nthere", "Bonjour").count(),
            0,
            "a change in line count could change the message's presentation"
        );
    }

    #[test]
    fn rich_live_rows_use_exact_source_and_unchanged_control_codes() {
        let source = r"\C[2]\N[1]はここにいる。";
        let answer = r"\C[2]\N[1] is here.";
        assert_eq!(
            live_rows(source, answer).collect::<Vec<_>>(),
            [json!({"v": 1, "rich": [source, answer]})]
        );
        assert_eq!(live_rows(source, r"\C[3]\N[1] is here.").count(), 0);
        let source = r"\C[2]\FS[28]\PX[10]\PY[5]\Custom[flag]Wait.\!\C[0]";
        let answer = r"\C[2]\FS[28]\PX[10]\PY[5]\Custom[flag]Attendez.\!\C[0]";
        assert_eq!(
            live_rows(source, answer).collect::<Vec<_>>(),
            [json!({"v": 1, "rich": [source, answer]})]
        );
        assert_eq!(
            live_rows(source, &answer.replace(r"\!\C[0]", r"\C[0]\!")).count(),
            0
        );
    }
    use serde_json::json;

    fn cfg(pairs: &[(&str, Value)]) -> Settings {
        let mut m = Settings::default();
        for (k, v) in pairs {
            m.insert((*k).to_string(), v.clone());
        }
        m
    }

    #[test]
    fn target_scripts_select_the_bundled_display_fonts() {
        for (language, expected) in [
            ("Japanese", "CJK"),
            ("zh-Hans", "CJK"),
            ("zh-Hant", "CJK"),
            ("Korean", "CJK"),
            ("English", "Latin"),
            ("Spanish", "Latin"),
            ("Portuguese (Brazil)", "Latin"),
            ("French", "Latin"),
            ("German", "Latin"),
            ("Russian", "Latin"),
            ("Vietnamese", "Latin"),
            ("Indonesian", "Latin"),
            ("Thai", "Thai"),
            ("Arabic", "Arabic"),
            ("he", "Hebrew"),
            ("fa", "Arabic"),
        ] {
            let script = primary_display_script(language).unwrap();
            let matching = FONTS
                .iter()
                .filter(|font| font.scripts.contains(&script))
                .map(|font| font.file)
                .collect::<Vec<_>>();
            assert_eq!(matching, [format!("RPGMrt{expected}.ttf")], "{language}");
        }
    }

    #[test]
    fn parameters_default_like_the_reference() {
        let p = params(&cfg(&[]));
        assert_eq!(p["enabled"], json!(true));
        assert_eq!(p["minFontSize"], json!(8));
        assert_eq!(p["fitMessages"], json!(false));
        assert_eq!(p["fitSingleLine"], json!(true));
        assert_eq!(p["fitMultiLine"], json!(true));
        assert_eq!(p["excludedWindows"], json!([]));
        assert_eq!(p["cellWidths"], json!([]));
    }

    #[test]
    fn parameters_follow_the_config() {
        let p = params(&cfg(&[
            ("text_fit_enabled", json!(false)),
            ("text_fit_min_font_size", json!(8)),
            ("text_fit_messages", json!("true")),
            (
                "text_fit_excluded_windows",
                json!("Window_Name, Window_help "),
            ),
        ]));
        assert_eq!(p["enabled"], json!(false));
        assert_eq!(p["minFontSize"], json!(8));
        assert_eq!(p["fitMessages"], json!(true));
        assert_eq!(p["excludedWindows"], json!(["Window_Name", "Window_help"]));
    }

    /// Cell widths (`Window_Status:260` pairs) arrive either as one
    /// comma-separated string or as a JSON array — same shapes as the
    /// excluded-window list, because they are the same kind of setting.
    #[test]
    fn cell_widths_accept_a_string_and_an_array() {
        let p = params(&cfg(&[(
            "text_fit_cell_widths",
            json!("Window_Status:260, Window_Help:300"),
        )]));
        assert_eq!(
            p["cellWidths"],
            json!(["Window_Status:260", "Window_Help:300"])
        );
        let p = params(&cfg(&[(
            "text_fit_cell_widths",
            json!(["Window_Status:260"]),
        )]));
        assert_eq!(p["cellWidths"], json!(["Window_Status:260"]));
    }

    #[test]
    fn min_font_size_has_a_floor() {
        let p = params(&cfg(&[("text_fit_min_font_size", json!(0))]));
        assert_eq!(p["minFontSize"], json!(8));
        assert_eq!(params(&cfg(&[]))["minFontSize"], json!(8));
    }

    #[test]
    fn plugins_js_is_split_and_rewritten() {
        let raw = "// plugintools\nvar $plugins =\n[{\"name\":\"A\",\"status\":true,\"description\":\"\",\"parameters\":{}}\n];\n";
        let (header, body, tail) = split(raw).expect("parseable");
        assert_eq!(header, "// plugintools\nvar $plugins =\n");
        assert_eq!(tail, ";\n");
        let entries: Vec<Value> = serde_json::from_str(&body).unwrap();
        assert_eq!(entries.len(), 1);

        let mut updated = strip_entry(&entries);
        updated.push(build_entry(&params(&cfg(&[]))));
        let out = format!("{}{}{}", header, dump_plugins_js(&updated), tail);
        assert!(
            out.contains(&format!("\"name\": \"{PLUGIN_NAME}\"")),
            "{out}"
        );
        // One entry per line — the engine's own layout, byte-for-byte:
        // `[{"name": ...},\n{"name": ...}];`
        assert!(
            out.starts_with("// plugintools\nvar $plugins =\n[{\"name\": \"A\""),
            "{out}"
        );
        assert_eq!(out.matches("\n{\"name\": ").count(), 1, "{out}");
        assert!(out.ends_with("}];\n"), "{out}");

        // re-installing must never stack a second entry
        let again: Vec<Value> = serde_json::from_str(&split(&out).unwrap().1).unwrap();
        assert_eq!(strip_entry(&again).len(), 1, "leftovers in {again:?}");
    }

    /// The asset *is* the plugin: an empty or truncated extraction would ship
    /// broken JavaScript to every game silently.
    #[test]
    fn bundled_plugin_looks_like_the_real_thing() {
        assert!(
            PLUGIN_SOURCE.len() > 10_000,
            "{} bytes",
            PLUGIN_SOURCE.len()
        );
        assert!(PLUGIN_SOURCE.starts_with("/*:"), "unexpected head");
        assert!(
            PLUGIN_SOURCE.trim_end().ends_with("}());"),
            "unexpected tail"
        );
        for needle in [
            "Bitmap.prototype.drawText",
            "drawTextEx",
            "startMessage",
            "minFontSize",
            "cellWidths",
        ] {
            assert!(PLUGIN_SOURCE.contains(needle), "missing {needle}");
        }
    }

    /// This plugin is bundled JavaScript, and a
    /// syntax error in it is silent: the engine drops the file, every text-fit
    /// hook disappears, and the game just looks badly translated. The engine
    /// only ever sees these bytes, so they are compiled here.
    #[test]
    fn the_bundled_plugin_parses_as_ecmascript() {
        use boa_ast::scope::Scope;
        use boa_interner::Interner;
        use boa_parser::{Parser, Source};
        let mut interner = Interner::new();
        if let Err(e) = Parser::new(Source::from_bytes(PLUGIN_SOURCE))
            .parse_script(&Scope::default(), &mut interner)
        {
            panic!("the bundled plugin no longer parses: {e:?}");
        }
    }

    /// Cells are measured off the window at runtime rather than typed into a
    /// config: the game right-aligns a row's companion value into the box
    /// `[x, x + maxWidth]`, and that box's right edge *is* the cell's right
    /// edge. The config keys survive only as overrides. A rewrite that quietly
    /// dropped the learner would pass every other test in this file while
    /// sending every status screen back to overflowing labels, so the wiring
    /// itself is what is asserted - and in what order.
    #[test]
    fn cells_are_learned_at_runtime_and_config_still_wins() {
        assert!(
            PLUGIN_SOURCE.contains("noteCellEdge(owner, y, x + (maxWidth < 0 ? maxWidth : limit)"),
            "the bitmap draw tap stopped recording companion edges"
        );
        assert!(
            PLUGIN_SOURCE.contains("learnedCellOf(this, x || 0, y || 0, std)"),
            "a widthless drawTextEx no longer consults the learned edge"
        );
        // Config first, learned second: a cell someone measured by hand is a
        // fact, and the learner must never second-guess it.
        let configured = PLUGIN_SOURCE.find("var cap = cellWidthOf(this);");
        let learned = PLUGIN_SOURCE.find("var cell = learnedCellOf(");
        assert!(
            configured.is_some() && learned.is_some() && configured < learned,
            "the configured cell must be consulted before the learned one: \
             configured={configured:?} learned={learned:?}"
        );
    }

    #[test]
    fn install_and_uninstall_round_trip() {
        let dir = std::env::temp_dir().join(format!("rpgt-ttf-{}", std::process::id()));
        let js = dir.join("js");
        std::fs::create_dir_all(&js).unwrap();
        let plugins = js.join("plugins.js");
        std::fs::write(
            &plugins,
            "// plugintools\nvar $plugins =\n[{\"name\":\"A\",\"status\":true,\"description\":\"\",\"parameters\":{}}\n];\n",
        )
        .unwrap();

        let msg = install(&js, &plugins, &params(&cfg(&[])), true);
        assert!(msg.contains("installed"), "{msg}");
        assert!(js.join(PLUGIN_FILE).is_file());
        let body = split(&std::fs::read_to_string(&plugins).unwrap())
            .unwrap()
            .1;
        let entries: Vec<Value> = serde_json::from_str(&body).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1]["name"], json!(PLUGIN_NAME));
        assert_eq!(entries[1]["status"], json!(true));

        // install again: still exactly one entry
        install(&js, &plugins, &params(&cfg(&[])), true);
        let body = split(&std::fs::read_to_string(&plugins).unwrap())
            .unwrap()
            .1;
        let entries: Vec<Value> = serde_json::from_str(&body).unwrap();
        assert_eq!(
            entries
                .iter()
                .filter(|e| e["name"] == json!(PLUGIN_NAME))
                .count(),
            1
        );

        // disabling removes both file and entry
        let msg = install(&js, &plugins, &params(&cfg(&[])), false);
        assert!(msg.contains("removed"), "{msg}");
        assert!(!js.join(PLUGIN_FILE).exists());
        let body = split(&std::fs::read_to_string(&plugins).unwrap())
            .unwrap()
            .1;
        let entries: Vec<Value> = serde_json::from_str(&body).unwrap();
        assert_eq!(entries.len(), 1);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod backstop_tests {
    use super::*;

    #[test]
    fn name_entry_engine_terms_follow_the_core_words() {
        let rows = engine_terms("Japanese", "en").unwrap();
        assert_eq!(
            rows,
            json!({"Window_NameInput": [
                ["カナ", "Page"], ["英数", "Page"], ["かな", "Page"], ["決定", "OK"]
            ]})
        );
        // English into Japanese: the Japanese pages have three page labels,
        // so only OK has a single core word to draw.
        assert_eq!(
            engine_terms("English", "Japanese").unwrap(),
            json!({"Window_NameInput": [["OK", "決定"]]})
        );
        assert!(engine_terms("Japanese", "Spanish").is_none());
        assert!(engine_terms("English", "English").is_none());
    }

    #[test]
    fn runtime_line_can_hold_an_already_translated_actor_name() {
        let source = "Adaの灯台が見えた。";
        let answer = "Ada could see the lighthouse.";
        assert!(crate::observe::runtime_source_language(source, "ja", "en"));
        assert_eq!(
            named_pattern(source, answer, &BTreeSet::from(["Ada"])),
            Some(json!([
                ["", 0, "の灯台が見えた。"],
                ["", 0, " could see the lighthouse."]
            ]))
        );
        assert!(named_pattern(
            source,
            "The lighthouse came into view.",
            &BTreeSet::from(["Ada"])
        )
        .is_none());
    }

    #[test]
    fn colon_label_can_hold_a_live_counter() {
        assert_eq!(
            numeric_pattern("灯台：10階", "Lighthouse: floor 10"),
            Some(json!([["灯台：", 0, "階"], ["Lighthouse: floor ", 0, ""]]))
        );
        assert!(numeric_pattern("灯台10号", "Lighthouse 10").is_none());
    }
}
