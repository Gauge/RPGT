//! Load-time translation of plugin parameters and plugin text files.
//!
//! Like the data-file operations, these are not a second injector: the
//! injector runs as in copy mode with its `plugins.js` and plugin text-file
//! results kept in memory (`data::capture_data_files`), and this module
//! records how they differ from the original:
//! - `param` operations rewrite the parameters `PluginManager` stores, before
//!   the other plugins' scripts run;
//! - `cell` operations patch a plugin text file as a plugin reads it.
//!
//! Values the injector refuses (IDs, keys, file names, code) never differ
//! from the original, so they never become operations. Short single-line
//! strings are labels: they stay original in memory and are swapped when
//! drawn.

use super::data::{self, TextCapture};
use super::loadtime::{pointer, was_hash, Labels};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;

/// The translation file's key for plugin-parameter operations.
pub(crate) const PLUGINS_KEY: &str = "js/plugins.js";

/// The widest plugin string drawn as a label, in display columns: a
/// full-width character (kana, CJK ideographs, Hangul, full-width forms)
/// counts two, any other one, so the limit means the same in every script.
/// Measured (`label_threshold_study` below, numbers in
/// `docs/translation-file.md`): one-line strings without sentence
/// punctuation are labels and prose at all lengths alike, so the limit is
/// set to keep 99% of known database labels original in memory.
pub(crate) const LABEL_MAX_WIDTH: usize = 32;

/// Punctuation that marks prose rather than a label: sentence ends, commas,
/// quotation brackets and ellipses, in full-width and ASCII forms. An ASCII
/// full stop counts only before a space or the end, so `1.5` and `Ver.2`
/// stay label-like.
pub(crate) fn has_sentence_punctuation(text: &str) -> bool {
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '。' | '．' | '！' | '？' | '!' | '?' | '…' | '‥' | '、' | '，' | ',' | '「' | '」'
            | '『' | '』' | '｡' | '､' => return true,
            '.' if chars.peek().is_none_or(|next| next.is_whitespace()) => return true,
            _ => {}
        }
    }
    false
}

/// Characters drawn two columns wide.
pub(crate) fn is_wide(ch: char) -> bool {
    matches!(ch as u32,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF | 0xA960..=0xA97F | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x3FFFD)
}

/// The drawn width: escape codes such as `\C[2]` and `\{` take no room.
pub(crate) fn display_width(text: &str) -> usize {
    static CODES: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\\(?:[A-Za-z]+(?:\[[^\]]*\])?|[{}.|!><^$\\])")
            .expect("escape code pattern")
    });
    CODES
        .replace_all(text, "")
        .chars()
        .map(|ch| if is_wide(ch) { 2 } else { 1 })
        .sum()
}

/// One line: no line break, and no `\n` a plugin turns into one.
pub(crate) fn is_one_line(text: &str) -> bool {
    !text.contains(['\n', '\r', '\u{2028}', '\u{2029}']) && !text.contains("\\n")
}

/// A plugin string drawn as a label: one line, no sentence punctuation, and
/// at most `LABEL_MAX_WIDTH` columns wide.
pub(crate) fn is_plugin_label(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && is_one_line(text)
        && !has_sentence_punctuation(text)
        && display_width(text) <= LABEL_MAX_WIDTH
}

// ---------------------------------------------------------------------------
// Plugin parameters
// ---------------------------------------------------------------------------

/// A JSON object or array serialised inside a parameter string, as the
/// editor stores structs and lists.
fn decode_container(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(|value| value.is_object() || value.is_array())
}

/// Every value differing between the two, descending through parameter
/// strings that hold JSON. A pointer continues inside such a string.
fn walk(original: &Value, translated: &Value, at: &mut Vec<String>, out: &mut Vec<Leaf>) {
    #[cfg(test)]
    super::loadtime::note_node_compared();
    match (original, translated) {
        (Value::Null, Value::Null) => return,
        (Value::Bool(a), Value::Bool(b)) if a == b => return,
        (Value::Number(a), Value::Number(b)) if a == b => return,
        (Value::String(a), Value::String(b)) => {
            if a == b {
                return;
            }
            if let (Some(a), Some(b)) = (decode_container(a), decode_container(b)) {
                walk(&a, &b, at, out);
                return;
            }
        }
        (Value::Object(a), Value::Object(b))
            if a.len() == b.len() && a.keys().all(|key| b.contains_key(key)) =>
        {
            for (key, value) in a {
                at.push(key.clone());
                walk(value, &b[key], at, out);
                at.pop();
            }
            return;
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (index, (x, y)) in a.iter().zip(b).enumerate() {
                at.push(index.to_string());
                walk(x, y, at, out);
                at.pop();
            }
            return;
        }
        _ => {}
    }
    out.push(Leaf {
        at: at.clone(),
        original: original.clone(),
        to: translated.clone(),
    });
}

struct Leaf {
    at: Vec<String>,
    original: Value,
    to: Value,
}

/// Set the value at `at` the way the plugin does: a string met with segments
/// left is parsed as JSON, changed, and serialised again. The value must
/// still hash to `was`.
fn set_deep(value: &mut Value, at: &[String], was: &str, to: &Value) -> bool {
    let Some((head, rest)) = at.split_first() else {
        if was_hash(value) != was {
            return false;
        }
        *value = to.clone();
        return true;
    };
    match value {
        Value::String(text) => {
            let Some(mut decoded) = decode_container(text) else {
                return false;
            };
            if !set_deep(&mut decoded, at, was, to) {
                return false;
            }
            let mut encoded = String::new();
            data::write_value_compact(&decoded, &mut encoded);
            *value = Value::String(encoded);
            true
        }
        Value::Object(object) => object
            .get_mut(head)
            .is_some_and(|child| set_deep(child, rest, was, to)),
        Value::Array(items) => {
            if head.is_empty() || (head.len() > 1 && head.starts_with('0')) {
                return false;
            }
            head.parse::<usize>()
                .ok()
                .and_then(|index| items.get_mut(index))
                .is_some_and(|child| set_deep(child, rest, was, to))
        }
        _ => false,
    }
}

/// Parameter strings holding JSON, decoded all the way down: the plugin
/// serialises a changed string with `JSON.stringify`, the injector with the
/// engine's spacing, and both read back the same.
pub(crate) fn decoded(value: &Value) -> Value {
    match value {
        Value::String(text) => {
            decode_container(text).map_or_else(|| value.clone(), |v| decoded(&v))
        }
        Value::Array(items) => Value::Array(items.iter().map(decoded).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, item)| (key.clone(), decoded(item)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn enabled(entry: &Value) -> bool {
    match &entry["status"] {
        Value::Bool(flag) => *flag,
        Value::Null => false,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        _ => true,
    }
}

/// The `param` operations that turn the original plugin list's stored
/// parameters into the injected ones, with labels moved out. Only the first
/// enabled entry of each name counts: it is the one `PluginManager.setup`
/// stores, in MV and MZ alike.
pub(crate) fn param_ops(
    original: &[Value],
    translated: &[Value],
    labels: &mut Labels,
) -> Result<Vec<Value>> {
    let mut stored = BTreeSet::new();
    let mut ops = Vec::new();
    for (index, entry) in original.iter().enumerate() {
        let Some(name) = entry["name"].as_str() else {
            continue;
        };
        if !enabled(entry) || !stored.insert(name.to_owned()) {
            continue;
        }
        let Some(after) = translated.get(index) else {
            continue;
        };
        ensure!(
            after["name"] == entry["name"],
            "the injected plugin list does not match the original at entry {index}"
        );
        let (before, after) = (&entry["parameters"], &after["parameters"]);
        let mut leaves = Vec::new();
        walk(before, after, &mut Vec::new(), &mut leaves);
        let mut replayed = before.clone();
        let mut expected = before.clone();
        for leaf in leaves {
            let was = was_hash(&leaf.original);
            ensure!(
                !leaf.at.is_empty() && set_deep(&mut expected, &leaf.at, &was, &leaf.to),
                "the parameters of plugin {index} cannot be replayed"
            );
            if let (Value::String(source), Value::String(answer)) = (&leaf.original, &leaf.to) {
                if is_plugin_label(source) && is_one_line(answer) {
                    labels.add(
                        source,
                        answer,
                        format!("{PLUGINS_KEY}:{name}{}", pointer(&leaf.at)),
                    );
                    continue;
                }
            }
            set_deep(&mut replayed, &leaf.at, &was, &leaf.to);
            ops.push(json!({
                "op": "param", "plugin": name, "at": pointer(&leaf.at), "was": was, "to": leaf.to
            }));
        }
        ensure!(
            decoded(&expected) == decoded(after),
            "the parameter operations for plugin {index} do not reproduce the injected list"
        );
    }
    Ok(ops)
}

/// The value at `at` in stored parameters, reading through parameter
/// strings that hold JSON, as the plugin does.
fn value_at(value: &Value, at: &[String]) -> Option<Value> {
    let Some((head, rest)) = at.split_first() else {
        return Some(value.clone());
    };
    match value {
        Value::String(text) => value_at(&decode_container(text)?, at),
        Value::Object(object) => value_at(object.get(head)?, rest),
        Value::Array(items) => value_at(items.get(head.parse::<usize>().ok()?)?, rest),
        _ => None,
    }
}

/// The (original, answer) a `param` operation states, when its original is
/// still what the game stores.
pub(crate) fn recover_param(original: &[Value], op: &Value) -> Option<(String, String)> {
    let plugin = op["plugin"].as_str()?;
    let entry = original
        .iter()
        .find(|entry| entry["name"] == plugin && enabled(entry))?;
    let at: Vec<String> = op["at"]
        .as_str()?
        .strip_prefix('/')?
        .split('/')
        .map(|segment| segment.replace("~1", "/").replace("~0", "~"))
        .collect();
    let now = value_at(&entry["parameters"], &at)?;
    let (Value::String(line), Some(to)) = (&now, op["to"].as_str()) else {
        return None;
    };
    (was_hash(&now) == op["was"].as_str()?).then(|| (line.clone(), to.to_owned()))
}

// ---------------------------------------------------------------------------
// Plugin text files
// ---------------------------------------------------------------------------

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) type LabelRow = (String, String, String);

/// The `cell` operations for one edited plugin text file, returning any
/// extracted label rows `(source, translated, location)` separately so callers
/// can compute files in parallel and merge labels deterministically.
pub(crate) fn text_ops_collected(
    file: &str,
    capture: &TextCapture,
) -> Result<(Vec<Value>, Vec<LabelRow>)> {
    let source = &capture.source;
    let bom = usize::from(source.starts_with('\u{feff}'));
    let units = |at: usize| source[..at].encode_utf16().count() - bom;
    let utf8 = matches!(capture.charset, "utf-8" | "us-ascii");
    let mut ops = Vec::new();
    let mut found_labels = Vec::new();
    let mut cells: Vec<_> = capture.cells.iter().collect();
    cells.sort_by_key(|cell| cell.bytes.start);
    let mut expected = capture.original.clone();
    for cell in cells.iter().rev() {
        expected.splice(cell.bytes.clone(), cell.raw.iter().copied());
    }
    ensure!(
        expected == capture.bytes,
        "the cell operations for {file} do not reproduce the injected file"
    );
    for cell in cells {
        if is_plugin_label(&cell.value) && is_one_line(&cell.translated) {
            found_labels.push((
                cell.value.clone(),
                cell.translated.clone(),
                format!("data/{file}:/{}/{}", cell.row, cell.col),
            ));
            continue;
        }
        let original = source
            .get(cell.span.clone())
            .with_context(|| format!("a cell of {file} is outside the file"))?;
        let mut op = json!({
            "op": "cell", "row": cell.row, "col": cell.col,
            "start": units(cell.span.start), "end": units(cell.span.end),
            "bstart": cell.bytes.start, "bend": cell.bytes.end,
            "was": was_hash(&Value::String(original.to_owned())), "to": cell.to,
        });
        if !utf8 {
            op["charset"] = json!(capture.charset);
            op["raw"] = json!(hex(&cell.raw));
        }
        ops.push(op);
    }
    Ok((ops, found_labels))
}

#[cfg(test)]
pub(crate) fn text_ops(
    file: &str,
    capture: &TextCapture,
    labels: &mut Labels,
) -> Result<Vec<Value>> {
    let (ops, found_labels) = text_ops_collected(file, capture)?;
    for (source, answer, location) in found_labels {
        labels.add(&source, &answer, location);
    }
    Ok(ops)
}

// ---------------------------------------------------------------------------
// The working copy
// ---------------------------------------------------------------------------

/// Keep the copy's plugin parameters and plugin text files identical to the
/// original: load-time mode applies their translations in memory, and a copy
/// made in copy mode may hold them. RPGT's own plugin entries are kept.
/// Returns how many files were restored.
pub(crate) fn restore_copy(game: &crate::detect::Game, copy: &Path) -> Result<usize> {
    let mut restored = usize::from(restore_parameters(game, copy)?);
    for file in super::datafiles::loaded_files(game) {
        let original = super::layout::data_path(game, &file);
        let relative = format!("{}/{file}", game.data_base);
        let (Ok(bytes), Ok(current)) = (
            std::fs::read(&original),
            std::fs::read(copy.join(&relative)),
        ) else {
            continue;
        };
        if bytes != current {
            data::write_bytes(copy, &relative, &bytes)?;
            restored += 1;
        }
    }
    Ok(restored)
}

fn restore_parameters(game: &crate::detect::Game, copy: &Path) -> Result<bool> {
    let Some(original) = super::plugins::read(game) else {
        return Ok(false);
    };
    let relative = format!("{}/plugins.js", game.js_base);
    let Ok(current) = std::fs::read_to_string(copy.join(&relative)) else {
        return Ok(false);
    };
    let (header, body, tail) =
        super::plugins::split(&current).context("unrecognized working copy plugins.js format")?;
    let mut entries: Vec<Value> = serde_json::from_str(&body)?;
    let mut used = vec![false; entries.len()];
    let mut changed = false;
    for entry in &original {
        let Some(slot) = entries
            .iter()
            .enumerate()
            .position(|(index, copy)| !used[index] && copy["name"] == entry["name"])
        else {
            continue;
        };
        used[slot] = true;
        let target = &mut entries[slot];
        match entry.get("parameters") {
            Some(parameters) if target.get("parameters") != Some(parameters) => {
                target["parameters"] = parameters.clone();
                changed = true;
            }
            None => {
                if let Some(object) = target.as_object_mut() {
                    changed |= object.remove("parameters").is_some();
                }
            }
            _ => {}
        }
    }
    if changed {
        data::write_file(
            copy,
            &relative,
            &format!("{header}{}{tail}", data::dump_plugins_js(&entries)),
        )?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::mvmz::data::TextCell;

    #[test]
    fn labels_are_short_single_lines_without_sentence_punctuation() {
        assert!(is_plugin_label("アイテム"));
        assert!(is_plugin_label("  セーブ  "));
        assert!(is_plugin_label("Ver.2"));
        assert!(is_plugin_label("\\C[2]はじめから\\C[0]"));
        assert!(is_plugin_label(&"あ".repeat(LABEL_MAX_WIDTH / 2)));
        assert!(!is_plugin_label(&"あ".repeat(LABEL_MAX_WIDTH / 2 + 1)));
        assert!(is_plugin_label(&"a".repeat(LABEL_MAX_WIDTH)));
        assert!(!is_plugin_label(&"a".repeat(LABEL_MAX_WIDTH + 1)));
        assert_eq!(display_width("Lv.5 ポーション"), 15);
        assert_eq!(display_width("\\C[2]はじめから\\C[0]\\{"), 10);
        assert!(!is_plugin_label("ゲームを終了します。"));
        assert!(!is_plugin_label("本当に？"));
        assert!(!is_plugin_label("Quit."));
        assert!(!is_plugin_label("はい、いいえ"));
        assert!(!is_plugin_label("一行目\n二行目"));
        assert!(!is_plugin_label("一行目\\n二行目"));
        assert!(!is_plugin_label(""));
    }

    fn plugin(name: &str, status: bool, parameters: Value) -> Value {
        json!({"name": name, "status": status, "description": "", "parameters": parameters})
    }

    #[test]
    fn parameter_operations_descend_into_json_strings_and_move_labels_out() {
        let help = "メニューを開きます。説明が長い文になります。";
        let original = vec![
            plugin(
                "Menu",
                true,
                json!({
                    "Command": "アイテム",
                    "Help": help,
                    "Icon": "12",
                    "List": "[\"{\\\"Name\\\":\\\"装備\\\",\\\"Help\\\":\\\"装備を変更します。\\\",\\\"Symbol\\\":\\\"equip\\\"}\"]",
                }),
            ),
            plugin("Menu", true, json!({"Command": "二番目"})),
            plugin("Off", false, json!({"Text": "使わない文です。"})),
        ];
        let mut translated = original.clone();
        translated[0]["parameters"]["Command"] = json!("Items");
        translated[0]["parameters"]["Help"] = json!("Opens the menu. A long sentence.");
        translated[0]["parameters"]["List"] = json!(
            "[\"{\\\"Name\\\": \\\"Equip\\\", \\\"Help\\\": \\\"Change equipment.\\\", \\\"Symbol\\\": \\\"equip\\\"}\"]"
        );
        translated[1]["parameters"]["Command"] = json!("Second");
        translated[2]["parameters"]["Text"] = json!("Unused.");
        let mut labels = Labels::default();
        let ops = param_ops(&original, &translated, &mut labels).unwrap();
        let at: Vec<_> = ops.iter().map(|op| op["at"].as_str().unwrap()).collect();
        assert_eq!(at, ["/Help", "/List/0/Help"]);
        assert!(ops
            .iter()
            .all(|op| op["op"] == "param" && op["plugin"] == "Menu"));
        assert_eq!(ops[1]["was"], was_hash(&json!("装備を変更します。")));
        assert_eq!(ops[1]["to"], "Change equipment.");
        // Labels: drawn translated, original in memory.
        assert_eq!(labels.rows["アイテム"].0, "Items");
        assert_eq!(labels.rows["装備"].1, ["js/plugins.js:Menu/List/0/Name"]);
        // The second entry of a name and a disabled entry are never stored.
        assert!(!labels.rows.contains_key("二番目"));
        assert_eq!(ops.len(), 2);
    }

    #[test]
    fn a_refused_parameter_is_never_an_operation() {
        // The injector leaves refused values (IDs, symbols, file names,
        // code) as they are, so they never differ and never become operations.
        let original = vec![plugin(
            "Menu",
            true,
            json!({"Symbol": "item", "Image": "Title1", "Script": "$gameSwitches.value(1)", "Help": "説明の文です。"}),
        )];
        let mut translated = original.clone();
        translated[0]["parameters"]["Help"] = json!("A description.");
        let mut labels = Labels::default();
        let ops = param_ops(&original, &translated, &mut labels).unwrap();
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0]["at"], "/Help");
        assert!(labels.rows.is_empty());
    }

    #[test]
    fn a_parameter_answer_is_recovered_while_its_original_is_unchanged() {
        let original = vec![plugin(
            "Menu",
            true,
            json!({"List": "[\"{\\\"Help\\\":\\\"説明の文です。\\\"}\"]"}),
        )];
        let op = json!({"op": "param", "plugin": "Menu", "at": "/List/0/Help",
                        "was": was_hash(&json!("説明の文です。")), "to": "A description."});
        assert_eq!(
            recover_param(&original, &op),
            Some(("説明の文です。".to_owned(), "A description.".to_owned()))
        );
        let stale = json!({"op": "param", "plugin": "Menu", "at": "/List/0/Help",
                           "was": was_hash(&json!("別の文です。")), "to": "Stale."});
        assert_eq!(recover_param(&original, &stale), None);
    }

    #[test]
    fn a_changed_original_parameter_is_skipped_on_replay() {
        let mut value = json!({"Help": "古い文です。"});
        assert!(!set_deep(
            &mut value,
            &["Help".to_owned()],
            &was_hash(&json!("別の文です。")),
            &json!("New.")
        ));
        assert_eq!(value["Help"], "古い文です。");
    }

    #[test]
    fn cell_operations_carry_text_and_byte_positions() {
        let source = "\u{feff}id,本文\r\nhello,\"長い文章です。ここに続きます。\"\r\nmenu,はい\r\n"
            .to_owned();
        let original = source.as_bytes().to_vec();
        let sentence = "\"長い文章です。ここに続きます。\"";
        let start = source.find(sentence).unwrap();
        let short = source.rfind("はい").unwrap();
        let to = "\"A long sentence. It goes on.\"".to_owned();
        let mut bytes = original.clone();
        bytes.splice(short..short + "はい".len(), b"Yes".iter().copied());
        bytes.splice(start..start + sentence.len(), to.bytes());
        let capture = TextCapture {
            source: source.clone(),
            original,
            bytes,
            charset: "utf-8",
            cells: vec![
                TextCell {
                    row: 1,
                    col: 1,
                    span: start..start + sentence.len(),
                    bytes: start..start + sentence.len(),
                    value: "長い文章です。ここに続きます。".into(),
                    translated: "A long sentence. It goes on.".into(),
                    raw: to.clone().into_bytes(),
                    to: to.clone(),
                },
                TextCell {
                    row: 2,
                    col: 1,
                    span: short..short + "はい".len(),
                    bytes: short..short + "はい".len(),
                    value: "はい".into(),
                    translated: "Yes".into(),
                    raw: b"Yes".to_vec(),
                    to: "Yes".into(),
                },
            ],
        };
        let mut labels = Labels::default();
        let ops = text_ops("scene.csv", &capture, &mut labels).unwrap();
        assert_eq!(ops.len(), 1);
        let op = &ops[0];
        let text: Vec<u16> = source
            .trim_start_matches('\u{feff}')
            .encode_utf16()
            .collect();
        let slice = String::from_utf16(
            &text[op["start"].as_u64().unwrap() as usize..op["end"].as_u64().unwrap() as usize],
        )
        .unwrap();
        assert_eq!(slice, sentence);
        assert_eq!(op["was"], was_hash(&json!(sentence)));
        assert_eq!(op["bstart"], start);
        assert!(op.get("raw").is_none());
        assert_eq!(labels.rows["はい"].1, ["data/scene.csv:/2/1"]);
    }

    fn reference_walk(
        original: &Value,
        translated: &Value,
        at: &mut Vec<String>,
        out: &mut Vec<Leaf>,
    ) {
        if original == translated {
            return;
        }
        match (original, translated) {
            (Value::String(a), Value::String(b)) => {
                if let (Some(a), Some(b)) = (decode_container(a), decode_container(b)) {
                    reference_walk(&a, &b, at, out);
                    return;
                }
            }
            (Value::Object(a), Value::Object(b))
                if a.len() == b.len() && a.keys().all(|key| b.contains_key(key)) =>
            {
                for (key, value) in a {
                    at.push(key.clone());
                    reference_walk(value, &b[key], at, out);
                    at.pop();
                }
                return;
            }
            (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
                for (index, (x, y)) in a.iter().zip(b).enumerate() {
                    at.push(index.to_string());
                    reference_walk(x, y, at, out);
                    at.pop();
                }
                return;
            }
            _ => {}
        }
        out.push(Leaf {
            at: at.clone(),
            original: original.clone(),
            to: translated.clone(),
        });
    }

    #[test]
    fn plugin_params_nested_json_and_csv_cells_match_reference() {
        let inner_orig = json!({
            "Name": "装備",
            "Help": "装備を変更します。",
            "Nested": json!({"Caption": "詳細を表示します。", "Keep": "same"}).to_string(),
            "Unchanged": json!({"A": "1", "B": "2"}).to_string(),
            "Spaces": "{\"k\":\"v\"}",
            "Resized": json!(["a", "b"]).to_string(),
        })
        .to_string();
        let inner_trans = json!({
            "Name": "Equip",
            "Help": "Change equipment.",
            "Nested": json!({"Caption": "Show details.", "Keep": "same"}).to_string(),
            "Unchanged": json!({"A": "1", "B": "2"}).to_string(),
            "Spaces": "{ \"k\" : \"v\" }",
            "Resized": json!(["a", "b", "c"]).to_string(),
        })
        .to_string();

        let original_params = json!({
            "Command": "アイテム",
            "Help": "メニューを開きます。",
            "List": serde_json::to_string(&vec![inner_orig]).unwrap(),
            "Keep": {"x": [1, 2, 3]},
        });
        let translated_params = json!({
            "Command": "Items",
            "Help": "Opens the menu.",
            "List": serde_json::to_string(&vec![inner_trans]).unwrap(),
            "Keep": {"x": [1, 2, 3]},
        });

        let (got_leaves, compared) = super::super::loadtime::count_diff_nodes(|| {
            let mut leaves = Vec::new();
            walk(
                &original_params,
                &translated_params,
                &mut Vec::new(),
                &mut leaves,
            );
            leaves
        });
        let mut ref_leaves = Vec::new();
        reference_walk(
            &original_params,
            &translated_params,
            &mut Vec::new(),
            &mut ref_leaves,
        );
        let serialize_leaves = |leaves: &[Leaf]| {
            serde_json::to_vec(
                &leaves
                    .iter()
                    .map(
                        |l| json!({"at": pointer(&l.at), "was": was_hash(&l.original), "to": l.to}),
                    )
                    .collect::<Vec<_>>(),
            )
            .unwrap()
        };
        assert_eq!(serialize_leaves(&got_leaves), serialize_leaves(&ref_leaves));
        assert!(
            compared < 60,
            "expected linear walk, compared {compared} nodes"
        );

        // Also verify full param_ops (where the injector only translates leaf strings)
        // and ExternMessage-style CSV text_ops_collected.
        let inner_orig_param = json!({
            "Name": "装備",
            "Help": "装備を変更します。",
            "Nested": json!({"Caption": "詳細を表示します。", "Keep": "same"}).to_string(),
            "Unchanged": json!({"A": "1", "B": "2"}).to_string(),
            "Spaces": "{\"k\":\"v\"}",
        })
        .to_string();
        let inner_trans_param = json!({
            "Name": "Equip",
            "Help": "Change equipment.",
            "Nested": json!({"Caption": "Show details.", "Keep": "same"}).to_string(),
            "Unchanged": json!({"A": "1", "B": "2"}).to_string(),
            "Spaces": "{ \"k\" : \"v\" }",
        })
        .to_string();
        let orig_plugins = vec![plugin(
            "Menu",
            true,
            json!({
                "Command": "アイテム",
                "Help": "メニューを開きます。",
                "List": serde_json::to_string(&vec![inner_orig_param]).unwrap(),
            }),
        )];
        let trans_plugins = vec![plugin(
            "Menu",
            true,
            json!({
                "Command": "Items",
                "Help": "Opens the menu.",
                "List": serde_json::to_string(&vec![inner_trans_param]).unwrap(),
            }),
        )];
        let mut labels = Labels::default();
        let ops = param_ops(&orig_plugins, &trans_plugins, &mut labels).unwrap();
        assert_eq!(ops.len(), 3);

        let csv_src = "id,text\r\n1,\"こんにちは。\"\r\n2,剣\r\n".to_owned();
        let csv_orig = csv_src.as_bytes().to_vec();
        let span1_start = csv_src.find("\"こんにちは。\"").unwrap();
        let span1_end = span1_start + "\"こんにちは。\"".len();
        let span2_start = csv_src.find("剣").unwrap();
        let span2_end = span2_start + "剣".len();
        let mut csv_bytes = csv_orig.clone();
        csv_bytes.splice(span2_start..span2_end, b"Sword".iter().copied());
        csv_bytes.splice(span1_start..span1_end, b"\"Hello.\"".iter().copied());
        let capture = TextCapture {
            source: csv_src,
            original: csv_orig,
            bytes: csv_bytes,
            charset: "utf-8",
            cells: vec![
                TextCell {
                    row: 1,
                    col: 1,
                    span: span1_start..span1_end,
                    bytes: span1_start..span1_end,
                    value: "こんにちは。".into(),
                    translated: "Hello.".into(),
                    raw: b"\"Hello.\"".to_vec(),
                    to: "\"Hello.\"".into(),
                },
                TextCell {
                    row: 2,
                    col: 1,
                    span: span2_start..span2_end,
                    bytes: span2_start..span2_end,
                    value: "剣".into(),
                    translated: "Sword".into(),
                    raw: b"Sword".to_vec(),
                    to: "Sword".into(),
                },
            ],
        };
        let mut labels_a = Labels::default();
        let ops_a = text_ops("ExternMessage.csv", &capture, &mut labels_a).unwrap();
        let (ops_b, rows_b) = text_ops_collected("ExternMessage.csv", &capture).unwrap();
        let mut labels_b = Labels::default();
        for (src, dst, loc) in rows_b {
            labels_b.add(&src, &dst, loc);
        }
        assert_eq!(
            serde_json::to_vec(&ops_a).unwrap(),
            serde_json::to_vec(&ops_b).unwrap()
        );
        assert_eq!(
            serde_json::to_vec(&labels_a.to_json()).unwrap(),
            serde_json::to_vec(&labels_b.to_json()).unwrap()
        );
    }

    /// Measures the label threshold. Reads only lengths and classes, never
    /// prints or keeps text. Run with
    /// `RPGMRT_LABEL_STUDY=<game or library folder>[:…] cargo test --
    /// --ignored label_threshold_study --nocapture`.
    #[test]
    #[ignore = "measurement over local games"]
    fn label_threshold_study() {
        use crate::extract::Seg;
        let roots = std::env::var("RPGMRT_LABEL_STUDY").expect("RPGMRT_LABEL_STUDY");
        let mut games = Vec::new();
        for root in roots.split(':').filter(|root| !root.is_empty()) {
            let root = Path::new(root);
            if crate::detect::Game::detect(&root.to_string_lossy()).is_ok() {
                games.push(root.to_path_buf());
                continue;
            }
            for entry in crate::library::list_dir(root) {
                if entry.is_game() {
                    games.push(entry.path.clone());
                }
            }
        }
        // Per class: the one-line strings without sentence punctuation (the
        // candidates the threshold decides), as (display width, wide script),
        // and the total seen.
        #[derive(Default)]
        struct Class {
            total: usize,
            candidates: Vec<(usize, bool)>,
        }
        let mut classes: std::collections::BTreeMap<&str, Class> = Default::default();
        let cfg = crate::config::defaults();
        let mut scanned = 0;
        for path in &games {
            let Ok(game) = crate::detect::Game::detect(&path.to_string_lossy()) else {
                continue;
            };
            if !game.engine.is_mv_mz() {
                continue;
            }
            let Ok(scan) = crate::engine::scan_cfg(&cfg, &game) else {
                continue;
            };
            let assets = game.assets();
            let Ok(ex) = crate::extract::extract(&game, scan.as_ref(), assets.as_ref()) else {
                continue;
            };
            scanned += 1;
            for (file, at, text) in &ex.locations {
                let keys: Option<Vec<String>> = at
                    .iter()
                    .map(|seg| match seg {
                        Seg::Key(key) => Some(key.clone()),
                        Seg::Idx(index) => Some(index.to_string()),
                        _ => None,
                    })
                    .collect();
                let class = if file == "plugins.js" {
                    "plugin_parameters"
                } else if super::super::datafiles::is_data_file(file) {
                    "plugin_text_files"
                } else if !file.ends_with(".json") || file.contains('/') {
                    continue;
                } else if keys
                    .as_deref()
                    .is_some_and(|keys| super::super::loadtime::is_label_field(file, keys))
                {
                    "database_labels"
                } else if file.starts_with("Map")
                    || file == "CommonEvents.json"
                    || file == "Troops.json"
                {
                    // Event text: dialogue lines, choices, scrolling text.
                    "event_text"
                } else {
                    // Descriptions, profiles, messages and other prose fields.
                    "database_prose"
                };
                let entry = classes.entry(class).or_default();
                entry.total += 1;
                let text = text.trim();
                let width = display_width(text);
                if width > 0 && is_one_line(text) && !has_sentence_punctuation(text) {
                    entry.candidates.push((width, text.chars().any(is_wide)));
                }
            }
        }
        let quantile = |lengths: &[usize], q: f64| -> usize {
            let mut sorted = lengths.to_vec();
            sorted.sort_unstable();
            sorted
                .get(((sorted.len() as f64 - 1.0) * q).round() as usize)
                .copied()
                .unwrap_or(0)
        };
        let widths = |names: &[&str], wide: Option<bool>| -> Vec<usize> {
            names
                .iter()
                .filter_map(|name| classes.get(name))
                .flat_map(|class| class.candidates.iter())
                .filter(|(_, w)| wide.is_none_or(|wanted| *w == wanted))
                .map(|(n, _)| *n)
                .collect()
        };
        let mut groups = serde_json::Map::new();
        for (group, wide) in [
            ("all", None),
            ("wide_script", Some(true)),
            ("narrow_script", Some(false)),
        ] {
            let labels = widths(&["database_labels"], wide);
            let prose = widths(&["database_prose", "event_text"], wide);
            let rates = |t: usize| {
                let over =
                    labels.iter().filter(|&&n| n > t).count() as f64 / labels.len().max(1) as f64;
                let under =
                    prose.iter().filter(|&&n| n <= t).count() as f64 / prose.len().max(1) as f64;
                (over, under)
            };
            let covering = |share: f64| (1..=400).find(|&t| rates(t).0 <= 1.0 - share);
            let best = (1..=120).min_by_key(|&t| {
                let (over, under) = rates(t);
                (((over + under) * 1e6) as u64, t)
            });
            let sweep: Vec<Value> = [6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 40]
                .iter()
                .map(|&t| {
                    let (over, under) = rates(t);
                    json!({"t": t, "labels_over_pct": (over * 1000.0).round() / 10.0,
                           "prose_under_pct": (under * 1000.0).round() / 10.0})
                })
                .collect();
            let per_class: serde_json::Map<String, Value> = classes
                .keys()
                .map(|name| {
                    let c = widths(&[name], wide);
                    let under = c.iter().filter(|&&n| n <= LABEL_MAX_WIDTH).count();
                    (
                        (*name).to_owned(),
                        json!({
                            "candidates": c.len(),
                            "p50": quantile(&c, 0.5), "p90": quantile(&c, 0.9),
                            "p99": quantile(&c, 0.99), "max": c.iter().max(),
                            "labels_at_threshold": under,
                        }),
                    )
                })
                .collect();
            groups.insert(
                group.to_owned(),
                json!({
                    "balanced_best": best,
                    "keeping_99pct_of_labels": covering(0.99),
                    "keeping_995pct_of_labels": covering(0.995),
                    "classes": per_class,
                    "sweep": sweep,
                }),
            );
        }
        let totals: serde_json::Map<String, Value> = classes
            .iter()
            .map(|(name, class)| ((*name).to_owned(), json!(class.total)))
            .collect();
        println!(
            "LABEL_STUDY {}",
            json!({
                "games_scanned": scanned,
                "games_found": games.len(),
                "threshold_width": LABEL_MAX_WIDTH,
                "strings": totals,
                "groups": groups,
            })
        );
    }
}
