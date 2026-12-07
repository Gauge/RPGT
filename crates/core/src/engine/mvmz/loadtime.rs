//! Load-time translation: the translation file beside the game's launch
//! executable, and the plugin that applies it as each data file loads.
//!
//! The operations are not a second injector. `inject` runs the existing
//! injector with its `data/*.json` results captured in memory
//! (`data::capture_data_files`), and this module records how each captured
//! file differs from the original as `set` and `splice` operations. Labels
//! (terms, types, database names, map display names, the game title) and
//! names the game's own scripts compare are not operations: they stay
//! original in memory and the plugin swaps them when they are drawn.
//! Plugin parameters and plugin text files are in `loadtime_plugins`.
//! The file format is documented in `docs/translation-file.md`.

use super::{data, layout, loadtime_plugins, plugins, textfit};
use crate::cache::TranslationCache;
use crate::config::Settings;
use crate::detect::Game;
use anyhow::{Context, Result};
use rayon::prelude::*;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(crate) use crate::game_store::TRANSLATION_VERSION as FORMAT_VERSION;
pub(crate) const PLUGIN_NAME: &str = "RPGMrtLoadTime";
const PLUGIN_FILE: &str = "RPGMrtLoadTime.js";
/// The same script, installed first in the plugin list: it rewrites the
/// stored plugin parameters and hooks the file loaders before any other
/// plugin runs. The entry after text fit then adds the data and draw hooks.
pub(crate) const EARLY_NAME: &str = "RPGMrtLoadTimeEarly";
const EARLY_FILE: &str = "RPGMrtLoadTimeEarly.js";
pub(crate) const PLUGIN_SOURCE: &str = include_str!("../../../../../assets/RPGMrtLoadTime.js");
const PLUGIN_DESCRIPTION: &str = "RPGT load-time translation";
/// The plugin's local log in the working copy: operation mismatches and
/// per-file timing. It holds locations and hashes, never game text.
pub(crate) use crate::game_store::LOG_FILE;

pub use crate::game_mode::GameMode as TranslationMode;

// ---------------------------------------------------------------------------
// The `was` hash
// ---------------------------------------------------------------------------

/// A hash of a value's canonical form, computed identically by the plugin:
/// object keys sorted by UTF-16 code units, numbers as JavaScript prints
/// them, strings as their UTF-16 code units. Two 32-bit hashes (FNV-1a and
/// djb2-xor) side by side, as 16 hex digits.
pub(crate) fn was_hash(value: &Value) -> String {
    let mut text = String::new();
    canonical(value, &mut text);
    let (mut fnv, mut djb) = (0x811c_9dc5_u32, 5381_u32);
    for unit in text.encode_utf16() {
        fnv = (fnv ^ u32::from(unit)).wrapping_mul(0x0100_0193);
        djb = djb.wrapping_mul(33) ^ u32::from(unit);
    }
    format!("{fnv:08x}{djb:08x}")
}

fn canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                out.push_str(&int.to_string());
            } else if let Some(int) = number.as_u64() {
                out.push_str(&int.to_string());
            } else {
                let float = number.as_f64().unwrap_or(f64::NAN);
                if float == 0.0 {
                    out.push('0');
                } else if float.fract() == 0.0 && float.abs() < 1e21 {
                    out.push_str(&format!("{float:.0}"));
                } else {
                    // Matches JavaScript for ordinary fractions; a value JS
                    // prints with an exponent hashes differently, and its
                    // operation is skipped rather than misapplied.
                    out.push_str(&format!("{float}"));
                }
            }
        }
        Value::String(text) => {
            out.push('"');
            for ch in text.chars() {
                if matches!(ch, '"' | '\\') {
                    out.push('\\');
                }
                out.push(ch);
            }
            out.push('"');
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                canonical(&Value::String(key.clone()), out);
                out.push(':');
                canonical(&object[key], out);
            }
            out.push('}');
        }
    }
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Op {
    Set {
        at: Vec<String>,
        was: String,
        to: Value,
    },
    Splice {
        at: Vec<String>,
        index: usize,
        remove: usize,
        was: String,
        insert: Vec<Value>,
    },
}

pub(crate) fn pointer(segments: &[String]) -> String {
    segments
        .iter()
        .map(|segment| format!("/{}", segment.replace('~', "~0").replace('/', "~1")))
        .collect()
}

#[cfg(test)]
fn parse_pointer(text: &str) -> Option<Vec<String>> {
    if text.is_empty() {
        return Some(Vec::new());
    }
    let rest = text.strip_prefix('/')?;
    Some(
        rest.split('/')
            .map(|segment| segment.replace("~1", "/").replace("~0", "~"))
            .collect(),
    )
}

impl Op {
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Op::Set { at, was, to } => {
                json!({"op": "set", "at": pointer(at), "was": was, "to": to})
            }
            Op::Splice {
                at,
                index,
                remove,
                was,
                insert,
            } => json!({
                "op": "splice", "at": pointer(at), "index": index, "remove": remove,
                "was": was, "insert": insert
            }),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_json(value: &Value) -> Option<Self> {
        let at = parse_pointer(value["at"].as_str()?)?;
        let was = value["was"].as_str()?.to_owned();
        match value["op"].as_str()? {
            "set" => Some(Op::Set {
                at,
                was,
                to: value.get("to")?.clone(),
            }),
            "splice" => Some(Op::Splice {
                at,
                was,
                index: usize::try_from(value["index"].as_u64()?).ok()?,
                remove: usize::try_from(value["remove"].as_u64()?).ok()?,
                insert: value["insert"].as_array()?.clone(),
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
thread_local! {
    static DIFF_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static DIFF_NODES_COMPARED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn note_node_compared() {
    DIFF_NODES_COMPARED.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
pub(super) fn count_diff_nodes<T>(run: impl FnOnce() -> T) -> (T, usize) {
    let before = DIFF_NODES_COMPARED.with(std::cell::Cell::get);
    let out = run();
    let after = DIFF_NODES_COMPARED.with(std::cell::Cell::get);
    (out, after - before)
}

#[derive(Clone, Copy)]
enum PathSeg<'a> {
    Key(&'a str),
    Idx(usize),
}

fn materialize_path(at: &[PathSeg<'_>]) -> Vec<String> {
    at.iter()
        .map(|seg| match seg {
            PathSeg::Key(k) => (*k).to_owned(),
            PathSeg::Idx(i) => i.to_string(),
        })
        .collect()
}

fn values_equal(a: &Value, b: &Value) -> bool {
    #[cfg(test)]
    note_node_compared();
    match (a, b) {
        (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(u, v)| values_equal(u, v))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, u)| y.get(k).is_some_and(|v| values_equal(u, v)))
        }
        _ => false,
    }
}

/// The operations that turn `original` into `translated`. A same-length
/// array or same-keyed object is compared member by member; a list whose
/// length changed (a message block that gained or lost `401` lines) becomes
/// one splice over the span between its first and last differing command,
/// guarded by the hash of the whole original list.
pub(crate) fn diff(original: &Value, translated: &Value) -> Vec<Op> {
    #[cfg(test)]
    DIFF_CALLS.with(|c| c.set(c.get() + 1));
    let mut ops = Vec::new();
    walk(original, translated, &mut Vec::new(), &mut ops);
    ops
}

fn walk<'a>(original: &'a Value, translated: &Value, at: &mut Vec<PathSeg<'a>>, ops: &mut Vec<Op>) {
    #[cfg(test)]
    note_node_compared();
    match (original, translated) {
        (Value::Null, Value::Null) => {}
        (Value::Bool(a), Value::Bool(b)) if a == b => {}
        (Value::Number(a), Value::Number(b)) if a == b => {}
        (Value::String(a), Value::String(b)) if a == b => {}
        (Value::Object(a), Value::Object(b))
            if a.len() == b.len() && a.keys().all(|key| b.contains_key(key)) =>
        {
            for (key, value) in a {
                at.push(PathSeg::Key(key));
                walk(value, &b[key], at, ops);
                at.pop();
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (index, (x, y)) in a.iter().zip(b).enumerate() {
                at.push(PathSeg::Idx(index));
                walk(x, y, at, ops);
                at.pop();
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            let prefix = a
                .iter()
                .zip(b)
                .take_while(|(x, y)| values_equal(x, y))
                .count();
            let room = a.len().min(b.len()) - prefix;
            let suffix = a
                .iter()
                .rev()
                .zip(b.iter().rev())
                .take(room)
                .take_while(|(x, y)| values_equal(x, y))
                .count();
            let remove = a.len() - prefix - suffix;
            ops.push(Op::Splice {
                at: materialize_path(at),
                index: prefix,
                remove,
                // The whole list: an insertion has no removed items to
                // vouch for its position.
                was: was_hash(original),
                insert: b[prefix..b.len() - suffix].to_vec(),
            });
        }
        _ => ops.push(Op::Set {
            at: materialize_path(at),
            was: was_hash(original),
            to: translated.clone(),
        }),
    }
}

fn resolve_mut<'a>(root: &'a mut Value, at: &[String]) -> Option<&'a mut Value> {
    let mut current = root;
    for segment in at {
        current = match current {
            Value::Object(object) => object.get_mut(segment)?,
            Value::Array(items) => {
                if segment.is_empty() || (segment.len() > 1 && segment.starts_with('0')) {
                    return None;
                }
                items.get_mut(segment.parse::<usize>().ok()?)?
            }
            _ => return None,
        };
    }
    Some(current)
}

/// Apply operations the way the plugin does: an operation whose original no
/// longer matches its `was` hash is skipped. Returns (applied, skipped).
pub(crate) fn apply_ops(root: &mut Value, ops: &[Op]) -> (usize, Vec<usize>) {
    let mut applied = 0;
    let mut skipped = Vec::new();
    for (number, op) in ops.iter().enumerate() {
        let done = match op {
            Op::Set { at, was, to } => match resolve_mut(root, at) {
                Some(target) if was_hash(target) == *was => {
                    *target = to.clone();
                    true
                }
                _ => false,
            },
            Op::Splice {
                at,
                index,
                remove,
                was,
                insert,
            } => match resolve_mut(root, at) {
                Some(target)
                    if was_hash(target) == *was
                        && target
                            .as_array()
                            .is_some_and(|items| index + remove <= items.len()) =>
                {
                    let items = target.as_array_mut().expect("checked array");
                    items.splice(*index..index + remove, insert.iter().cloned());
                    true
                }
                _ => false,
            },
        };
        if done {
            applied += 1;
        } else {
            skipped.push(number);
        }
    }
    (applied, skipped)
}

// ---------------------------------------------------------------------------
// Labels
// ---------------------------------------------------------------------------

const DATABASE_NAMES: &[&str] = &[
    "Actors.json",
    "Classes.json",
    "Skills.json",
    "Items.json",
    "Weapons.json",
    "Armors.json",
    "Enemies.json",
    "States.json",
];

fn is_map_file(file: &str) -> bool {
    file.strip_prefix("Map")
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// A field drawn as a label: it stays original in memory and is swapped
/// when drawn (see "Labels" in `docs/translation-file.md`).
pub(crate) fn is_label_field(file: &str, at: &[String]) -> bool {
    let at: Vec<&str> = at.iter().map(String::as_str).collect();
    match (file, at.as_slice()) {
        ("System.json", ["gameTitle" | "currencyUnit"]) => true,
        (
            "System.json",
            ["elements" | "skillTypes" | "weaponTypes" | "armorTypes" | "equipTypes", _],
        ) => true,
        ("System.json", ["terms", "basic" | "commands" | "params", _]) => true,
        ("Actors.json", [_, "name" | "nickname"]) => true,
        (file, [_, "name"]) if DATABASE_NAMES.contains(&file) => true,
        (file, ["displayName"]) if is_map_file(file) => true,
        _ => false,
    }
}

#[derive(Default, Debug)]
pub(crate) struct Labels {
    pub rows: BTreeMap<String, (String, Vec<String>)>,
    /// The same original label with different answers at two locations:
    /// the first answer is drawn everywhere.
    pub conflicts: usize,
}

impl Labels {
    pub(super) fn add(&mut self, original: &str, to: &str, location: String) {
        let row = self
            .rows
            .entry(original.to_owned())
            .or_insert_with(|| (to.to_owned(), Vec::new()));
        if row.0 != to {
            self.conflicts += 1;
        }
        if !row.1.contains(&location) {
            row.1.push(location);
        }
    }

    /// Merge another `Labels` (for example from a parallel per-file worker)
    /// into `self` using [`Self::add`]'s first-wins and conflict rules.
    pub(crate) fn merge(&mut self, other: Self) {
        for (original, (to, locations)) in other.rows {
            for location in locations {
                self.add(&original, &to, location);
            }
        }
        self.conflicts += other.conflicts;
    }

    pub(crate) fn to_json(&self) -> Value {
        Value::Object(
            self.rows
                .iter()
                .map(|(original, (to, locations))| {
                    (original.clone(), json!({"to": to, "where": locations}))
                })
                .collect(),
        )
    }
}

fn value_at<'a>(root: &'a Value, at: &[String]) -> Option<&'a Value> {
    let mut current = root;
    for segment in at {
        current = match current {
            Value::Object(object) => object.get(segment)?,
            Value::Array(items) => items.get(segment.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

/// The operations for one file and the labels moved out of them.
#[cfg(test)]
pub(crate) fn file_ops(
    file: &str,
    original: &Value,
    translated: &Value,
    labels: &mut Labels,
) -> Vec<Op> {
    diff(original, translated)
        .into_iter()
        .filter(|op| {
            let Op::Set { at, to, .. } = op else {
                return true;
            };
            if !is_label_field(file, at) {
                return true;
            }
            if let (Some(Value::String(source)), Value::String(answer)) =
                (value_at(original, at), to)
            {
                labels.add(source, answer, format!("{file}:{}", pointer(at)));
            }
            false
        })
        .collect()
}

/// Database names and terms the game's scripts compare: never written, so
/// never an operation, and drawn translated like any other label.
pub(crate) fn compared_names(
    game: &Game,
    ex: &crate::extract::Extraction<'_>,
    cache: &TranslationCache,
    labels: &mut Labels,
) {
    if ex.backstop_names.is_empty() {
        return;
    }
    let mut files = DATABASE_NAMES.to_vec();
    files.push("System.json");
    for file in files {
        let Ok(cached) = data::load_data_file_shared(&layout::data_path(game, file)) else {
            continue;
        };
        if cached.var_name.is_some() {
            continue;
        }
        let data = &cached.value;
        let mut found = Vec::new();
        find_strings(data, &mut Vec::new(), &mut |at, text| {
            if ex.backstop_names.contains(text) {
                found.push((at.to_vec(), text.to_owned()));
            }
        });
        for (at, source) in found {
            let Some(answer) = cache.get(&source) else {
                continue;
            };
            if answer != source && crate::scriptcheck::safe_to_inject(&source, answer) {
                labels.add(&source, answer, format!("{file}:{}", pointer(&at)));
            }
        }
    }
}

fn find_strings(value: &Value, at: &mut Vec<String>, found: &mut dyn FnMut(&[String], &str)) {
    match value {
        Value::String(text) => found(at, text),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                at.push(index.to_string());
                find_strings(item, at, found);
                at.pop();
            }
        }
        Value::Object(object) => {
            for (key, item) in object {
                at.push(key.clone());
                find_strings(item, at, found);
                at.pop();
            }
        }
        _ => {}
    }
}

/// Whether the current thread has an active data-file capture (`Some(true)` in
/// load-time mode where disk writes are suppressed, `Some(false)` in copy-mode
/// capture, or `None` when no capture is active).
pub(crate) fn capture_mode() -> Option<bool> {
    let mut active = false;
    let suppress = data::capture(|_| {
        active = true;
    });
    active.then_some(suppress)
}

/// Merge a worker thread's captured results into the calling thread's active
/// capture.
pub(crate) fn merge_captured(shard: data::Captured) {
    data::capture(|files| {
        files.data.extend(shard.data);
        if let Some(plugins) = shard.plugins {
            files.plugins = Some(plugins);
        }
        files.texts.extend(shard.texts);
    });
}

fn collect_choices(original: &Value) -> Vec<(String, String)> {
    let mut choices = Vec::new();
    find_choices(original, &mut Vec::new(), &mut |at, choice| {
        choices.push((pointer(at), choice.to_owned()));
    });
    choices
}

fn choice_notes_from(
    file: &str,
    choices: &[(String, String)],
    ex: &crate::extract::Extraction<'_>,
    labels: &Labels,
) -> Vec<String> {
    let mut notes = Vec::new();
    for (ptr, choice) in choices {
        let reason = if ex.script_literals.contains(choice.as_str()) {
            Some("matches a string a Script command uses")
        } else if labels.rows.contains_key(choice.as_str()) {
            Some("is also a label")
        } else {
            None
        };
        if let Some(reason) = reason {
            notes.push(format!("{file}:{ptr} {reason}"));
        }
    }
    notes
}

fn find_choices(value: &Value, at: &mut Vec<String>, found: &mut dyn FnMut(&[String], &str)) {
    match value {
        Value::Object(object) => {
            if object.get("code").and_then(Value::as_i64) == Some(102) {
                if let Some(Value::Array(choices)) =
                    object.get("parameters").and_then(|params| params.get(0))
                {
                    for (index, choice) in choices.iter().enumerate() {
                        if let Value::String(text) = choice {
                            at.extend(["parameters".into(), "0".into(), index.to_string()]);
                            found(at, text);
                            at.truncate(at.len() - 3);
                        }
                    }
                }
                return;
            }
            for (key, item) in object {
                at.push(key.clone());
                find_choices(item, at, found);
                at.pop();
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                at.push(index.to_string());
                find_choices(item, at, found);
                at.pop();
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// The translation file
// ---------------------------------------------------------------------------

pub(crate) use crate::game_store::{file_name, translation_dir};

pub(crate) struct Built {
    pub json: Value,
    pub operations: usize,
    pub labels: usize,
    pub label_conflicts: usize,
    pub choice_notes: Vec<String>,
}

type LabelRow = (String, String, String);

fn file_entry_collected(
    game: &Game,
    file: &str,
    translated: &Value,
) -> Result<(
    std::sync::Arc<crate::engine::snapshot::CachedDataFile>,
    Vec<Op>,
    Vec<LabelRow>,
)> {
    let original = data::load_data_file_shared(&layout::data_path(game, file))
        .with_context(|| format!("reading the original {file}"))?;
    let all_ops = diff(&original.value, translated);
    let mut ops = Vec::with_capacity(all_ops.len());
    let mut label_paths: Vec<Vec<String>> = Vec::new();
    let mut found_labels: Vec<LabelRow> = Vec::new();
    for op in all_ops {
        if let Op::Set { at, to, .. } = &op {
            if is_label_field(file, at) {
                if let (Some(Value::String(source)), Value::String(answer)) =
                    (value_at(&original.value, at), to)
                {
                    found_labels.push((
                        source.clone(),
                        answer.clone(),
                        format!("{file}:{}", pointer(at)),
                    ));
                }
                label_paths.push(at.clone());
                continue;
            }
        }
        ops.push(op);
    }
    let mut expected_owned;
    let expected: &Value = if label_paths.is_empty() {
        translated
    } else {
        expected_owned = translated.clone();
        for at in &label_paths {
            if let (Some(target), Some(source)) = (
                resolve_mut(&mut expected_owned, at),
                value_at(&original.value, at),
            ) {
                *target = source.clone();
            }
        }
        &expected_owned
    };
    let mut replayed = original.value.clone();
    let (_, skipped) = apply_ops(&mut replayed, &ops);
    anyhow::ensure!(
        skipped.is_empty() && replayed == *expected,
        "the operations for {file} do not reproduce the injected file"
    );
    Ok((original, ops, found_labels))
}

/// One captured file's operations, checked: replayed on the original they
/// must reproduce the injected file, labels aside. Labels found join `labels`.
pub(crate) fn file_entry(
    game: &Game,
    file: &str,
    translated: &Value,
    labels: &mut Labels,
) -> Result<(
    std::sync::Arc<crate::engine::snapshot::CachedDataFile>,
    Vec<Op>,
)> {
    let (original, ops, found_labels) = file_entry_collected(game, file, translated)?;
    for (source, answer, location) in found_labels {
        labels.add(&source, &answer, location);
    }
    Ok((original, ops))
}

/// The first 16 hex digits of the SHA-256 of the original `System.json`.
pub(crate) fn fingerprint(game: &Game) -> String {
    let path = layout::data_path(game, "System.json");
    let digest = crate::engine::snapshot::for_path(&path)
        .and_then(|snap| snap.data_file_sha256(&path))
        .or_else(|| {
            data::read_data_bytes(&path).ok().map(|bytes| {
                use sha2::Digest;
                sha2::Sha256::digest(&bytes).into()
            })
        });
    digest
        .map(|digest| {
            digest[..8]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        })
        .unwrap_or_default()
}

/// Build the translation file from the injector's captured data files.
pub(crate) fn build(
    game: &Game,
    ex: &crate::extract::Extraction<'_>,
    cache: &TranslationCache,
    captured: &data::Captured,
    seen: Vec<Value>,
) -> Result<Built> {
    let mut labels = Labels::default();
    let mut files = Map::new();
    let mut operations = 0;
    let mut choice_notes_all = Vec::new();
    let snapshot = crate::engine::snapshot::for_path(&game.path);
    let data_entries: Vec<(&str, &Value)> =
        captured.data.iter().map(|(k, v)| (k.as_str(), v)).collect();
    let process_data = |&(file, translated): &(&str, &Value)| -> Result<_> {
        let _snap = snapshot
            .as_ref()
            .map(|s| crate::engine::snapshot::enter(std::sync::Arc::clone(s)));
        let (original, ops, found_labels) = file_entry_collected(game, file, translated)?;
        let choices = collect_choices(&original.value);
        let json_ops: Vec<Value> = ops.iter().map(Op::to_json).collect();
        Ok((json_ops, found_labels, choices))
    };
    let data_results: Vec<_> = if data_entries.len() > 1 {
        data_entries
            .par_iter()
            .map(process_data)
            .collect::<Result<Vec<_>>>()?
    } else {
        data_entries
            .iter()
            .map(process_data)
            .collect::<Result<Vec<_>>>()?
    };
    for ((file, _), (json_ops, found_labels, choices)) in data_entries.into_iter().zip(data_results)
    {
        for (source, answer, location) in found_labels {
            labels.add(&source, &answer, location);
        }
        choice_notes_all.extend(choice_notes_from(file, &choices, ex, &labels));
        if !json_ops.is_empty() {
            operations += json_ops.len();
            files.insert(format!("data/{file}"), Value::Array(json_ops));
        }
    }
    if let Some(translated) = &captured.plugins {
        let original = plugins::read_shared(game).context("reading the original plugin list")?;
        let ops = loadtime_plugins::param_ops(&original, translated, &mut labels)?;
        if !ops.is_empty() {
            operations += ops.len();
            files.insert(loadtime_plugins::PLUGINS_KEY.to_owned(), Value::Array(ops));
        }
    }
    let text_entries: Vec<(&String, &data::TextCapture)> = captured.texts.iter().collect();
    let text_results: Vec<_> = if text_entries.len() > 1 {
        text_entries
            .par_iter()
            .map(|(file, capture)| {
                let (ops, found_labels) = loadtime_plugins::text_ops_collected(file, capture)?;
                Ok((file.as_str(), ops, found_labels))
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        text_entries
            .iter()
            .map(|(file, capture)| {
                let (ops, found_labels) = loadtime_plugins::text_ops_collected(file, capture)?;
                Ok((file.as_str(), ops, found_labels))
            })
            .collect::<Result<Vec<_>>>()?
    };
    for (file, ops, found_labels) in text_results {
        for (source, answer, location) in found_labels {
            labels.add(&source, &answer, location);
        }
        if !ops.is_empty() {
            operations += ops.len();
            files.insert(format!("data/{file}"), Value::Array(ops));
        }
    }
    compared_names(game, ex, cache, &mut labels);
    let json = json!({
        "v": FORMAT_VERSION,
        "game": {"engine": game.engine, "fingerprint": fingerprint(game)},
        "pair": {"source": cache.source_lang, "target": cache.target_lang},
        "files": files,
        "labels": labels.to_json(),
        "drawn": [],
        "seen": seen,
    });
    Ok(Built {
        json,
        operations,
        labels: labels.rows.len(),
        label_conflicts: labels.conflicts,
        choice_notes: choice_notes_all,
    })
}

pub(crate) struct Written {
    pub path: PathBuf,
    /// Set when the game folder could not be written and the file went to
    /// the working copy instead: one line for the game page.
    pub notice: Option<String>,
    pub bytes: usize,
}

pub(crate) use crate::game_store::write_with_backup;

/// The one file RPGT writes into the original game folder, beside its
/// launch executable. When that folder is not writable, the working copy's
/// root holds it instead.
pub(crate) fn write(game: &Game, copy: &Path, name: &str, bytes: &[u8]) -> Result<Written> {
    let dir = translation_dir(game);
    match write_with_backup(&dir, name, bytes) {
        Ok(path) => Ok(Written {
            path,
            notice: None,
            bytes: bytes.len(),
        }),
        Err(error) if error.is::<crate::game_store::PortableSize>() => Err(error),
        Err(error) => {
            crate::workdir::guard_copy(copy, &game.path)?;
            crate::platform::verify_write(copy, Path::new(name))?;
            let path = write_with_backup(copy, name, bytes)?;
            Ok(Written {
                notice: Some(format!(
                    "The game folder can't be written ({}), so the translation file is kept in the working copy",
                    error.root_cause()
                )),
                path,
                bytes: bytes.len(),
            })
        }
    }
}

/// Translate and Inject in load-time mode: build the translation file from
/// the captured data files, write it beside the game's launch executable and
/// install the plugin that reads it. Returns the game-page notice, if any.
pub(crate) fn publish(
    game: &Game,
    copy: &Path,
    ex: &crate::extract::Extraction<'_>,
    cache: &TranslationCache,
    captured: &data::Captured,
    mode: TranslationMode,
    log: &mut dyn FnMut(&str),
) -> Result<Option<String>> {
    write_file(game, copy, ex, cache, captured, Some(mode), log)
}

/// Write the translation file beside the launch executable, and in
/// load-time or draw-time mode (`install_plugin`) install the plugin that
/// applies it. A game copy gets the file too: it is the shareable
/// translation in every mode.
pub(crate) fn write_file(
    game: &Game,
    copy: &Path,
    ex: &crate::extract::Extraction<'_>,
    cache: &TranslationCache,
    captured: &data::Captured,
    install_plugin: Option<TranslationMode>,
    log: &mut dyn FnMut(&str),
) -> Result<Option<String>> {
    let started = std::time::Instant::now();
    let tag = match install_plugin {
        Some(TranslationMode::ScreenOnly) => "draw-time",
        Some(_) => "load-time",
        None => "translation file",
    };
    if let Err(error) = super::translation_file::report_mismatches(&game.path, copy) {
        log(&format!(
            "  {tag}: could not write the issue log: {error:#}"
        ));
    }
    let seen = take_mismatches(copy);
    let queued = seen.len();
    let built = build(game, ex, cache, captured, seen)?;
    let written = super::translation_file::rebuild(
        game,
        copy,
        &cache.source_lang,
        &cache.target_lang,
        built.json.clone(),
    )?;
    if queued > 0 {
        // Kept in `seen`; this Translate regenerated their operations.
        let _ = std::fs::remove_file(crate::game_store::copy_path(copy, LOG_FILE));
        super::translation_file::forget_reported(copy);
    }
    if let Some(mode) = install_plugin {
        install(
            game,
            copy,
            &written.path,
            &source_ranges(&cache.source_lang, &cache.target_lang),
            mode,
        )?;
    }
    log(&format!(
        "  {tag}: {} operation(s) in {} file(s), {} label(s), {} KB, {:.0} ms: {}",
        built.operations,
        built.json["files"].as_object().map_or(0, Map::len),
        built.labels,
        written.bytes.div_ceil(1024),
        started.elapsed().as_secs_f64() * 1000.0,
        written.path.display()
    ));
    if built.label_conflicts > 0 {
        log(&format!(
            "  {tag}: {} label(s) have different answers at different locations; the first is drawn",
            built.label_conflicts
        ));
    }
    if queued > 0 {
        log(&format!(
            "  {tag}: {queued} operation(s) no longer matched the game last session and were regenerated"
        ));
    }
    for note in &built.choice_notes {
        log(&format!("  {tag}: review choice {note}"));
    }
    if let Some(notice) = &written.notice {
        log(&format!("  {tag}: {notice}"));
    }
    Ok(written.notice)
}

/// Mismatches the plugin logged in earlier sessions, as `seen` entries
/// queued for this Translate. The caller clears the log once they are kept.
pub(crate) fn take_mismatches(copy: &Path) -> Vec<Value> {
    let log = crate::game_store::copy_path(copy, LOG_FILE);
    let Ok(raw) = std::fs::read_to_string(&log) else {
        return Vec::new();
    };
    let mut seen: Vec<Value> = Vec::new();
    for line in raw.lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if row["kind"] != "mismatch" {
            continue;
        }
        let (Some(file), Some(at)) = (row["file"].as_str(), row["at"].as_str()) else {
            continue;
        };
        let location = format!("{file}:{at}");
        if !seen.iter().any(|entry| entry["where"] == location.as_str()) {
            seen.push(json!({"where": location, "state": "queued", "tries": 1}));
        }
    }
    seen
}

/// Code points of the source language's own scripts that the target does
/// not use: where a drawn label may be a source-language span.
pub(crate) fn source_ranges(source: &str, target: &str) -> Vec<[u32; 2]> {
    let Some(src) = crate::scriptcheck::primary_scripts(source) else {
        return Vec::new();
    };
    let tgt = crate::scriptcheck::lang_scripts(target).unwrap_or(&[]);
    let wanted: Vec<&str> = src.iter().copied().filter(|s| !tgt.contains(s)).collect();
    let mut ranges: Vec<[u32; 2]> = Vec::new();
    for code in 0..=0x3_FFFF_u32 {
        let Some(ch) = char::from_u32(code) else {
            continue;
        };
        if crate::scriptcheck::char_script(ch).is_some_and(|script| wanted.contains(&script)) {
            match ranges.last_mut() {
                Some(last) if last[1] + 1 == code => last[1] = code,
                _ => ranges.push([code, code]),
            }
        }
    }
    ranges
}

// ---------------------------------------------------------------------------
// The plugin
// ---------------------------------------------------------------------------

fn strip(entries: &[Value]) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| entry["name"] != PLUGIN_NAME && entry["name"] != EARLY_NAME)
        .cloned()
        .collect()
}

/// Install the plugin right after text fit (and the screen observer, when
/// present), so its draw-time label swap wraps their hooks: text fit
/// measures, and the observer records, the translated label. The same
/// script goes first in the list too (after the boot guard), so plugin
/// parameters are translated before any other plugin reads them.
///
/// `mode` is the plugin's `mode` parameter: in draw-time mode it changes
/// nothing in memory and applies every translation where text is drawn.
pub(crate) fn install(
    game: &Game,
    copy: &Path,
    file: &Path,
    ranges: &[[u32; 2]],
    mode: TranslationMode,
) -> Result<()> {
    crate::workdir::guard_copy(copy, &game.path)?;
    let js = Path::new(&game.js_base);
    let list = js.join("plugins.js");
    let script = js.join("plugins").join(PLUGIN_FILE);
    let early = js.join("plugins").join(EARLY_FILE);
    crate::platform::verify_write(copy, &list)?;
    crate::platform::verify_write(copy, &script)?;
    crate::platform::verify_write(copy, &early)?;
    let raw = std::fs::read_to_string(copy.join(&list)).context("reading the plugin list")?;
    let (header, body, tail) = plugins::split(&raw).context("unrecognized plugins.js format")?;
    let entries: Vec<Value> = serde_json::from_str(&body)?;
    let mut updated = strip(&entries);
    let position = updated
        .iter()
        .rposition(|entry| {
            entry["name"] == textfit::PLUGIN_NAME || entry["name"] == super::observer::PLUGIN_NAME
        })
        .map_or(updated.len(), |index| index + 1);
    let file_name = file
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let parameters = json!({
        "file": file.to_string_lossy(),
        "name": file_name,
        "ranges": serde_json::to_string(ranges)?,
        "mode": mode.name(),
    });
    updated.insert(
        position,
        json!({
            "name": PLUGIN_NAME, "status": true, "description": PLUGIN_DESCRIPTION,
            "parameters": parameters,
        }),
    );
    let first = updated
        .iter()
        .position(|entry| entry["name"] == super::boot_guard::NAME)
        .map_or(0, |index| index + 1);
    updated.insert(
        first,
        json!({
            "name": EARLY_NAME, "status": true, "description": PLUGIN_DESCRIPTION,
            "parameters": parameters,
        }),
    );
    std::fs::create_dir_all(copy.join(js).join("plugins"))?;
    for script in [&script, &early] {
        if crate::config::read_regular(&copy.join(script))?.as_deref()
            != Some(PLUGIN_SOURCE.as_bytes())
        {
            crate::config::atomic_write(&copy.join(script), PLUGIN_SOURCE.as_bytes())?;
        }
    }
    if updated != entries {
        let output = format!("{header}{}{tail}", data::dump_plugins_js(&updated));
        crate::config::atomic_write(&copy.join(&list), output.as_bytes())?;
    }
    Ok(())
}

/// Copy mode: remove a load-time install left by an earlier run.
pub(crate) fn uninstall(game: &Game, copy: &Path) -> Result<()> {
    crate::workdir::guard_copy(copy, &game.path)?;
    let js = Path::new(&game.js_base);
    let list = copy.join(js.join("plugins.js"));
    if let Ok(raw) = std::fs::read_to_string(&list) {
        if let Some((header, body, tail)) = plugins::split(&raw) {
            let entries: Vec<Value> = serde_json::from_str(&body)?;
            let kept = strip(&entries);
            if kept.len() != entries.len() {
                let output = format!("{header}{}{tail}", data::dump_plugins_js(&kept));
                crate::config::atomic_write(&list, output.as_bytes())?;
            }
        }
    }
    for file in [PLUGIN_FILE, EARLY_FILE] {
        match std::fs::remove_file(copy.join(js.join("plugins").join(file))) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Keep the copy's `data/*.json`, plugin parameters and plugin text files
/// identical to the original: load-time mode never edits them, and a copy
/// made in copy mode may hold translations. Returns how many files were
/// restored.
pub(crate) fn restore_data_files(game: &Game, copy: &Path) -> Result<usize> {
    crate::workdir::guard_copy(copy, &game.path)?;
    let original_dir = layout::data_path(game, "");
    let Ok(entries) = std::fs::read_dir(&original_dir) else {
        return Ok(0);
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.ends_with(".json") || !entry.file_type()?.is_file() {
            continue;
        }
        files.push((name.to_owned(), entry.path()));
    }
    let snapshot = crate::engine::snapshot::for_path(&original_dir);
    let restore_one = |(name, orig_path): &(String, PathBuf)| -> Result<usize> {
        let _snap = snapshot
            .as_ref()
            .map(|s| crate::engine::snapshot::enter(std::sync::Arc::clone(s)));
        let relative = format!("{}/{name}", game.data_base);
        let target = copy.join(&relative);
        if let Some(orig_sha) =
            crate::engine::snapshot::for_path(orig_path).and_then(|s| s.data_file_sha256(orig_path))
        {
            if let Ok(copy_bytes) = data::read_data_bytes(&target) {
                use sha2::Digest;
                let copy_sha: [u8; 32] = sha2::Sha256::digest(&copy_bytes).into();
                if copy_sha == orig_sha {
                    return Ok(0);
                }
            }
        }
        let original = data::read_data_bytes(orig_path)?;
        if data::read_data_bytes(&target).ok().as_deref() != Some(original.as_slice()) {
            data::write_bytes(copy, &relative, &original)?;
            return Ok(1);
        }
        Ok(0)
    };
    let restored: usize = if files.len() > 1 {
        files
            .par_iter()
            .map(restore_one)
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .sum()
    } else {
        files
            .iter()
            .map(restore_one)
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .sum()
    };
    Ok(restored + loadtime_plugins::restore_copy(game, copy)?)
}

/// Play without a fresh inject: reinstall after text fit was reinstalled,
/// pointing at the translation file an earlier Translate wrote.
pub(crate) fn install_for_play(
    game: &Game,
    copy: &Path,
    cfg: &Settings,
    source: Option<&str>,
    target: &str,
) -> Result<Option<String>> {
    TranslationMode::explicit(cfg)?;
    let mode = crate::game_mode::mode(cfg, game);
    if !mode.uses_file() {
        return Ok(None);
    }
    let Some(source) = source else {
        return Ok(None);
    };
    let name = file_name(source, target);
    let file = [translation_dir(game).join(&name), copy.join(&name)]
        .into_iter()
        .find(|path| path.is_file());
    let file = match file {
        Some(file) => file,
        // Live answers need a file to arrive in before the first Inject.
        None => {
            let empty = super::translation_file::skeleton(
                game.engine.as_str(),
                &fingerprint(game),
                source,
                target,
            );
            write(game, copy, &name, &serde_json::to_vec(&empty)?)?.path
        }
    };
    install(game, copy, &file, &source_ranges(source, target), mode)?;
    let tag = if mode == TranslationMode::ScreenOnly {
        "draw-time"
    } else {
        "load-time"
    };
    Ok(Some(format!("{tag}: installed for {}", file.display())))
}

#[cfg(test)]
#[path = "loadtime_tests.rs"]
mod tests;
