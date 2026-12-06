//! The lookahead pass: source-language
//! text the game draws from its own code, found before anyone plays.
//!
//! Candidates come from string literals in the enabled plugins and in Script
//! commands (codes 355 and 655), from plugin parameters, and from the text
//! files plugins load beside the data (CSV, JSON or TXT). The same JavaScript
//! reader as `rpgt literals` ([`jslex`]) finds the literals. Simple `+`
//! concatenations and template literals become patterns: the literal parts
//! are anchors and each live value is a `%N` slot.
//!
//! Nothing here edits code. A candidate is only ever a backstop row, which
//! replaces a whole drawn line whose text equals the candidate (or matches
//! its anchors), so a literal the game also uses as a key keeps working.

use super::areas::Area;
use super::layout;
use crate::detect::Game;
use crate::engine::AssetIndex;
use crate::jslex::{self, Doc};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

/// The most slots a pattern may have (the runtime table's limit).
const MAX_SLOTS: usize = 8;
/// A text file larger than this is data, not a table of display lines.
const MAX_TEXT_FILE: u64 = 4 << 20;

/// The engine's own database files. Every other file in the data folder is
/// one a plugin loads.
const DATABASE: &[&str] = &[
    "Actors",
    "Animations",
    "Armors",
    "Classes",
    "CommonEvents",
    "Enemies",
    "Items",
    "MapInfos",
    "Skills",
    "States",
    "System",
    "Tilesets",
    "Troops",
    "Weapons",
];

/// Where a candidate came from, for the log and the measurement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Source {
    Plugin,
    Script,
    Parameter,
    TextFile,
}

/// One line the lookahead pass asks the translator for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Candidate {
    /// A literal, or a pattern whose live values are `%1`, `%2`, ….
    pub text: String,
    pub pattern: bool,
    pub source: Source,
    /// The data file of the Script command that holds it, for play order.
    pub file: Option<String>,
    /// The map or scene the code ties it to, for Auto fix's lookahead.
    pub area: Option<Area>,
}

/// The game's lookahead candidates, in play order where the code gives one:
/// map Script commands by map, then common events and troops, then plugins,
/// plugin parameters and text files. `extracted` says whether a text is
/// already translated in the files.
pub(crate) fn candidates(
    game: &Game,
    (src, tgt): (&str, &str),
    extracted: &dyn Fn(&str) -> bool,
    assets: &dyn AssetIndex,
) -> Vec<Candidate> {
    let mut out = Collector {
        src,
        tgt,
        extracted,
        assets,
        list: Vec::new(),
        index: HashMap::new(),
        loaders: String::new(),
        owned: super::datafiles::loaded_files(game),
        developer: HashMap::new(),
        latin_source: crate::scriptcheck::latin_script(src),
    };
    let js = layout::js_path(game, "");
    let loaded = super::scan::load_plugins(game);
    let enabled: Vec<(&Value, Option<&super::plugins_meta::Plugin>)> = loaded
        .iter()
        .filter(|(entry, _)| entry.get("status").and_then(Value::as_bool) == Some(true))
        .filter(|(entry, _)| {
            entry
                .get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| !name.contains("..") && name != super::textfit::PLUGIN_NAME)
        })
        .map(|(entry, plugin)| (entry, plugin.as_deref()))
        .collect();
    let sources: Vec<(String, std::sync::Arc<String>)> = enabled
        .iter()
        .filter_map(|(entry, plugin)| {
            let name = entry.get("name")?.as_str()?;
            if let Some(plugin) = plugin {
                return Some((name.to_owned(), std::sync::Arc::new(plugin.source.clone())));
            }
            let relfile = format!("plugins/{name}.js");
            let source = super::plugins_meta::load_plugin_source(&js, name, &relfile)?;
            Some((name.to_owned(), source))
        })
        .collect();
    for (_, source) in &sources {
        out.loaders.push_str(source);
        out.loaders.push('\n');
    }
    for (entry, _) in &enabled {
        out.loaders.push_str(&entry.to_string());
        out.loaders.push('\n');
    }
    let mut files = layout::data_files(game);
    files.sort_by_key(|file| {
        let stem = Path::new(file)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let map = super::play_events::map_of(file);
        (map.is_none(), map, stem != "CommonEvents", stem.to_owned())
    });
    for file in &files {
        let stem = Path::new(file)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        let area = match super::play_events::map_of(file) {
            Some(id) => Some(Area::Map(id)),
            None if stem == "Troops" => Some(Area::Scene("Scene_Battle".into())),
            None => None,
        };
        let Ok(cached) = super::data::load_data_file_shared(&layout::data_path(game, file)) else {
            continue;
        };
        let value = &cached.value;
        out.scripts(value, file, area.as_ref());
        if !DATABASE.contains(&stem)
            && super::play_events::map_of(file).is_none()
            && out.plugin_file(file)
        {
            out.data_strings(value);
        }
    }
    for (_, source) in &sources {
        out.code(source, Source::Plugin, None, None, true);
    }
    for (entry, _) in &enabled {
        if let Some(parameters) = entry.get("parameters") {
            out.parameters(parameters, 0);
        }
    }
    out.text_files(&layout::data_path(game, ""));
    let developer = std::mem::take(&mut out.developer);
    out.list
        .into_iter()
        .filter(|candidate| developer.get(&candidate.text) != Some(&true))
        .collect()
}

struct Collector<'a> {
    src: &'a str,
    tgt: &'a str,
    extracted: &'a dyn Fn(&str) -> bool,
    assets: &'a dyn AssetIndex,
    list: Vec<Candidate>,
    index: HashMap<String, usize>,
    /// Plugin code and parameters, to tell which data files a plugin loads.
    loaders: String,
    /// Files the extractor already reads with its own rules.
    owned: std::collections::BTreeSet<String>,
    /// Text whose every literal use so far is developer output or a comparison.
    developer: HashMap<String, bool>,
    /// Whether the source language writes its own text in Latin script.
    latin_source: bool,
}

impl Collector<'_> {
    /// A whole line worth asking: drawable, in the source language, not an
    /// asset name, not an identifier, not already extracted.
    ///
    /// A word of plain ASCII is the one exception for 1.0. It is a dispatch token in a game whose own text uses another
    /// script, and the menu or option label that makes up most of the
    /// runtime-only text in a Latin-script one. The language check cannot
    /// settle a single Latin-script word either way, so a Latin-script source
    /// asks for it on the strength of its own code, and any other source keeps
    /// the identifier skip. A row replaces a whole drawn line only, so a word
    /// the game also uses as a key keeps working wherever the code reads it.
    fn wanted(&self, text: &str) -> bool {
        !text.trim().is_empty()
            && crate::observe::runtime_display(text)
            && !self.assets.is_asset(text)
            && !(self.extracted)(text)
            && ((self.latin_source && jslex::ascii_identifier(text))
                || crate::observe::runtime_source_language(text, self.src, self.tgt))
    }

    fn push(&mut self, candidate: Candidate) {
        if let Some(&at) = self.index.get(&candidate.text) {
            // The first sighting keeps its place; a later one may add a tie.
            let known = &mut self.list[at];
            if known.area.is_none() {
                known.area = candidate.area;
            }
            if known.file.is_none() {
                known.file = candidate.file;
            }
            return;
        }
        self.index.insert(candidate.text.clone(), self.list.len());
        self.list.push(candidate);
    }

    fn line(&mut self, text: &str, source: Source, file: Option<&str>, area: Option<&Area>) {
        if self.wanted(text) {
            if matches!(source, Source::Parameter | Source::TextFile) {
                // Data is not developer output, whatever a literal does.
                self.developer.insert(text.to_owned(), false);
            }
            self.push(Candidate {
                text: text.to_owned(),
                pattern: false,
                source,
                file: file.map(str::to_owned),
                area: area.cloned(),
            });
        }
    }

    /// Every Script command (355 and its 655 lines) in a data file.
    fn scripts(&mut self, value: &Value, file: &str, area: Option<&Area>) {
        match value {
            Value::Array(items) => {
                let commands = items
                    .iter()
                    .any(|item| item.get("code").and_then(Value::as_u64).is_some());
                if commands {
                    let mut at = 0;
                    while at < items.len() {
                        if code(&items[at]) == Some(355) {
                            let mut lines = vec![first_param(&items[at])];
                            let mut next = at + 1;
                            while next < items.len() && code(&items[next]) == Some(655) {
                                lines.push(first_param(&items[next]));
                                next += 1;
                            }
                            let joined = lines.join("\n");
                            self.code(&joined, Source::Script, Some(file), area, false);
                            at = next;
                        } else {
                            at += 1;
                        }
                    }
                }
                for item in items {
                    self.scripts(item, file, area);
                }
            }
            Value::Object(map) => {
                for item in map.values() {
                    self.scripts(item, file, area);
                }
            }
            _ => {}
        }
    }

    /// The literals and concatenations of one JavaScript document.
    fn code(
        &mut self,
        source: &str,
        kind: Source,
        file: Option<&str>,
        area: Option<&Area>,
        scenes: bool,
    ) {
        let doc = jslex::lex(source);
        if doc.broken {
            return;
        }
        let owners = if scenes {
            scene_owners(source)
        } else {
            Vec::new()
        };
        let area_at = |at: usize| -> Option<Area> {
            if !scenes {
                return area.cloned();
            }
            let i = owners.partition_point(|(pos, _)| *pos < at);
            i.checked_sub(1)
                .and_then(|i| owners[i].1.as_ref())
                .map(|scene| Area::Scene(scene.clone()))
        };
        let chains = chains(source, &doc);
        let mut in_chain = HashSet::new();
        for chain in &chains {
            in_chain.extend(chain.literals.iter().copied());
            let Some(text) = self.pattern_text(&chain.pieces) else {
                continue;
            };
            let at = doc.lits[chain.literals[0]].start;
            let pattern = text.1;
            let text = text.0;
            if pattern {
                if !(self.extracted)(&text) {
                    self.push(Candidate {
                        text,
                        pattern: true,
                        source: kind,
                        file: file.map(str::to_owned),
                        area: area_at(at),
                    });
                }
            } else {
                self.line(&text, kind, file, area_at(at).as_ref());
            }
        }
        for (i, lit) in doc.lits.iter().enumerate() {
            if in_chain.contains(&i) || lit.substitution || !self.wanted(&lit.value) {
                continue;
            }
            let developer = developer_output(source, &doc, i);
            let only = self.developer.entry(lit.value.clone()).or_insert(true);
            *only &= developer;
            self.line(&lit.value, kind, file, area_at(lit.start).as_ref());
        }
    }

    /// The translator line for a concatenation: `(text, is_pattern)`, or
    /// `None` when it has no safe anchors.
    fn pattern_text(&self, pieces: &[Piece]) -> Option<(String, bool)> {
        let mut texts: Vec<String> = vec![String::new()];
        let mut slots = 0;
        for piece in pieces {
            match piece {
                Piece::Text(text) => texts.last_mut().expect("a text").push_str(text),
                Piece::Slot => {
                    // Two live values with nothing between them cannot be split.
                    if slots > 0 && texts.last().is_some_and(String::is_empty) {
                        return None;
                    }
                    slots += 1;
                    texts.push(String::new());
                }
            }
        }
        if slots == 0 {
            return Some((texts.concat(), false));
        }
        let first = texts.first().is_some_and(|t| !t.is_empty());
        let last = texts.last().is_some_and(|t| !t.is_empty());
        let anchors = texts.concat();
        if slots > MAX_SLOTS
            || !(first || last)
            || anchors.chars().filter(|ch| ch.is_alphabetic()).count() < 2
            || slot_like().is_match(&anchors)
            || !crate::observe::runtime_display(&anchors)
            || !crate::observe::runtime_source_language(&anchors, self.src, self.tgt)
        {
            return None;
        }
        let mut out = String::new();
        for (i, text) in texts.iter().enumerate() {
            if i > 0 {
                out.push_str(&format!("%{i}"));
            }
            out.push_str(text);
        }
        Some((out, true))
    }

    /// Plugin parameters: plain strings, and the JSON the editor nests in
    /// them. Fields and values the extractor knows as machine settings
    /// (code, references, key bindings, identifier lists) are left out.
    /// A short label such as a menu command is kept: the row replaces only
    /// a whole drawn line, never the parameter.
    fn parameters(&mut self, value: &Value, depth: usize) {
        if depth > 8 {
            return;
        }
        match value {
            Value::String(text) => {
                let trimmed = text.trim_start();
                if trimmed.starts_with('{') || trimmed.starts_with('[') {
                    if let Ok(inner) = serde_json::from_str::<Value>(text) {
                        self.parameters(&inner, depth + 1);
                        return;
                    }
                }
                if !super::scan::plugin_machine_shape(text)
                    && !jslex::is_plugin_code(text.trim(), false)
                    && !super::text::looks_like_code(text)
                {
                    self.line(text, Source::Parameter, None, None);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.parameters(item, depth + 1);
                }
            }
            Value::Object(map) => {
                for (key, item) in map {
                    if super::scan::plugin_program_field(key)
                        || super::plugins_meta::reference_field(key)
                        || super::plugins_meta::Field::default().is_key_binding(key)
                    {
                        continue;
                    }
                    self.parameters(item, depth + 1);
                }
            }
            _ => {}
        }
    }

    /// A file in the data folder (named relative to it) that a plugin
    /// loads and the extractor does not already read.
    fn plugin_file(&self, relative: &str) -> bool {
        if self.owned.contains(relative) || self.owned.contains(&format!("data/{relative}")) {
            return false;
        }
        let name = relative.rsplit('/').next().unwrap_or(relative);
        let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
        // The whole name, or the quoted stem a loader adds the extension to.
        self.loaders.contains(name)
            || (stem.chars().count() >= 3
                && ['"', '\'', '`']
                    .iter()
                    .any(|q| self.loaders.contains(&format!("{q}{stem}{q}"))))
    }

    /// Strings in a plugin's own JSON data file.
    fn data_strings(&mut self, value: &Value) {
        match value {
            Value::String(text) => self.line(text, Source::TextFile, None, None),
            Value::Array(items) => items.iter().for_each(|item| self.data_strings(item)),
            Value::Object(map) => map.values().for_each(|item| self.data_strings(item)),
            _ => {}
        }
    }

    /// CSV and TXT files in the data folder and the folders inside it.
    fn text_files(&mut self, data: &Path) {
        let mut paths = Vec::new();
        let mut stack = vec![(data.to_path_buf(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() && depth < 2 {
                    stack.push((path, depth + 1));
                } else if kind.is_file() {
                    let ext = path
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(str::to_ascii_lowercase);
                    let json_inside = depth > 0 && ext.as_deref() == Some("json");
                    if matches!(ext.as_deref(), Some("csv" | "txt")) || json_inside {
                        paths.push(path);
                    }
                }
            }
        }
        paths.sort();
        for path in paths {
            let Some(relative) = path
                .strip_prefix(data)
                .ok()
                .and_then(|p| p.to_str())
                .map(|p| p.replace('\\', "/"))
            else {
                continue;
            };
            if !self.plugin_file(&relative) {
                continue;
            }
            if std::fs::metadata(&path).map_or(true, |m| m.len() > MAX_TEXT_FILE) {
                continue;
            }
            let Ok(raw) = std::fs::read_to_string(&path) else {
                continue;
            };
            let raw = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
            match path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
            {
                Some(ext) if ext == "json" => {
                    if let Ok(value) = serde_json::from_str::<Value>(raw) {
                        self.data_strings(&value);
                    }
                }
                Some(ext) if ext == "csv" => {
                    for cell in csv_cells(raw) {
                        self.line(&cell, Source::TextFile, None, None);
                    }
                }
                _ => {
                    for line in raw.lines() {
                        self.line(line.trim_end_matches('\r'), Source::TextFile, None, None);
                    }
                }
            }
        }
    }
}

impl Candidate {
    /// Whether a backstop row built from this candidate would replace the
    /// drawn line: the same text, or the anchors of the pattern with a live
    /// value in each slot (the runtime's `matchParts`, ambiguity included).
    pub(crate) fn covers(&self, drawn: &str) -> bool {
        if !self.pattern {
            return self.text == drawn;
        }
        let parts: Vec<&str> = slot_like_split().split(&self.text).collect();
        let Some((first, rest)) = parts.split_first() else {
            return false;
        };
        let Some(mut text) = drawn.strip_prefix(first) else {
            return false;
        };
        for (i, anchor) in rest.iter().enumerate() {
            let last = i + 1 == rest.len();
            let end = if last {
                if !text.ends_with(anchor) || text.len() < anchor.len() {
                    return false;
                }
                text.len() - anchor.len()
            } else {
                // Searches start one character on, as `indexOf(…, i + 1)` does.
                let step = |t: &str| t.chars().next().map_or(0, char::len_utf8);
                let skip = step(text);
                let Some(found) = text[skip..].find(anchor).map(|at| at + skip) else {
                    return false;
                };
                let again = found + step(&text[found..]);
                if text[again..].contains(anchor) {
                    return false;
                }
                found
            };
            let value = &text[..end];
            if value.is_empty()
                || value.encode_utf16().count() > 128
                || value != value.trim()
                || value.chars().any(|ch| ch.is_control() || ch == '\\')
            {
                return false;
            }
            text = &text[end + anchor.len()..];
        }
        text.is_empty()
    }
}

fn slot_like_split() -> &'static regex::Regex {
    static SLOT: OnceLock<regex::Regex> = OnceLock::new();
    SLOT.get_or_init(|| regex::Regex::new(r"%[1-9][0-9]*").expect("slot regex"))
}

fn code(command: &Value) -> Option<u64> {
    command.get("code").and_then(Value::as_u64)
}

fn first_param(command: &Value) -> &str {
    command
        .get("parameters")
        .and_then(|p| p.get(0))
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// `%1` or an RPG Maker escape in literal text would read as a slot.
fn slot_like() -> &'static regex::Regex {
    static SLOT: OnceLock<regex::Regex> = OnceLock::new();
    SLOT.get_or_init(|| regex::Regex::new(r"%[0-9]").expect("slot regex"))
}

/// A literal handed to `console.*` or an `Error` is for the developer, and
/// one the code compares is a key: neither use draws it.
fn developer_output(source: &str, doc: &Doc, idx: usize) -> bool {
    let usage = crate::sinks::use_of(source, doc, idx);
    usage.position == crate::sinks::Position::Comparison
        || usage.callee.is_some_and(|callee| {
            callee.starts_with("console.")
                || matches!(
                    callee.as_str(),
                    "error" | "typeerror" | "rangeerror" | "referenceerror" | "syntaxerror"
                )
        })
}

/// Who owns each stretch of a plugin file: positions of `X.prototype.m =`
/// and `class X`, with `Some(X)` when X is a scene.
fn scene_owners(source: &str) -> Vec<(usize, Option<String>)> {
    static OWNER: OnceLock<regex::Regex> = OnceLock::new();
    let owner = OWNER.get_or_init(|| {
        regex::Regex::new(
            r"(?:\b([A-Za-z_$][\w$]*)\.prototype\.[\w$]+\s*=[^=]|\bclass\s+([A-Za-z_$][\w$]*))",
        )
        .expect("owner regex")
    });
    owner
        .captures_iter(source)
        .map(|caps| {
            let at = caps.get(0).map_or(0, |m| m.start());
            let name = caps.get(1).or_else(|| caps.get(2)).map(|m| m.as_str());
            (
                at,
                name.filter(|n| n.starts_with("Scene_")).map(str::to_owned),
            )
        })
        .collect()
}

/// CSV cells; a quoted cell may span lines.
fn csv_cells(raw: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' | '\n' if !quoted => cells.push(std::mem::take(&mut cell)),
            '\r' if !quoted || chars.peek() == Some(&'\n') => {}
            _ => cell.push(ch),
        }
    }
    cells.push(cell);
    cells
}

/// One operand of a concatenation: literal text, or a live value.
#[derive(Clone, Debug, PartialEq)]
enum Piece {
    Text(String),
    Slot,
}

/// A `+` chain or template literal with at least one literal in it.
#[derive(Debug)]
struct Chain {
    pieces: Vec<Piece>,
    /// The literal indices the chain consumed.
    literals: Vec<usize>,
}

const BEFORE: &[&str] = &[
    "(", ",", "=", "[", "{", ":", "?", "return", ";", "=>", "||", "&&", "??",
];
const AFTER: &[&str] = &[")", ",", ";", "]", "}", ":"];
const KEYWORDS: &[&str] = &[
    "return",
    "typeof",
    "new",
    "void",
    "delete",
    "in",
    "instanceof",
    "case",
    "var",
    "let",
    "const",
    "function",
    "if",
    "else",
    "for",
    "while",
    "do",
    "switch",
    "throw",
    "try",
    "catch",
    "yield",
    "await",
];

/// Simple concatenations: a run of operands joined by `+`, between tokens
/// that cannot bind tighter than `+` (so `a * "x" + b` is never read as one),
/// and template literals with `${…}` holes.
fn chains(source: &str, doc: &Doc) -> Vec<Chain> {
    let tokens = doc.tokens(source);
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let boundary = i == 0 || BEFORE.contains(&tokens[i - 1].text);
        if !boundary {
            i += 1;
            continue;
        }
        let mut pieces = Vec::new();
        let mut literals = Vec::new();
        let mut at = i;
        let mut joins = 0;
        let mut ok = false;
        while let Some((piece, lit, next)) = operand(source, doc, &tokens, at) {
            pieces.extend(piece);
            literals.extend(lit);
            at = next;
            if tokens.get(at).is_some_and(|t| t.text == "+") {
                joins += 1;
                at += 1;
                continue;
            }
            ok = tokens.get(at).is_none_or(|t| AFTER.contains(&t.text));
            break;
        }
        let template = literals
            .iter()
            .any(|&l| doc.lits.get(l).is_some_and(|lit| lit.substitution));
        if ok && !literals.is_empty() && (joins > 0 || template) {
            out.push(Chain { pieces, literals });
            i = at;
        } else {
            i += 1;
        }
    }
    out
}

/// One operand starting at token `at`: its pieces, the literal it is (if
/// any) and the token after it.
fn operand(
    source: &str,
    doc: &Doc,
    tokens: &[jslex::Token<'_>],
    at: usize,
) -> Option<(Vec<Piece>, Option<usize>, usize)> {
    let token = tokens.get(at)?;
    if let Some(index) = token.literal {
        let lit = &doc.lits[index];
        // `"abc".length`, `"a"[0]`: the literal is not the value drawn.
        if tokens
            .get(at + 1)
            .is_some_and(|t| matches!(t.text, "." | "[" | "?."))
        {
            return None;
        }
        let pieces = if lit.substitution {
            template_pieces(&source[lit.start..lit.end])?
        } else {
            vec![Piece::Text(lit.value.clone())]
        };
        return Some((pieces, Some(index), at + 1));
    }
    let text = token.text;
    let first = text.chars().next()?;
    let mut next = at + 1;
    if text == "(" {
        next = close(tokens, at)? + 1;
    } else if first.is_ascii_digit() {
        return Some((vec![Piece::Slot], None, next));
    } else if first.is_alphabetic() || first == '_' || first == '$' {
        if KEYWORDS.contains(&text) {
            return None;
        }
    } else {
        return None;
    }
    // Member access, calls and indexing belong to the value.
    loop {
        match tokens.get(next).map(|t| t.text) {
            Some("." | "?.") => {
                let name = tokens.get(next + 1)?;
                if name.literal.is_some() {
                    return None;
                }
                next += 2;
            }
            Some("(" | "[") => next = close(tokens, next)? + 1,
            _ => break,
        }
    }
    Some((vec![Piece::Slot], None, next))
}

/// The token closing the bracket opened at `open`.
fn close(tokens: &[jslex::Token<'_>], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, token) in tokens.iter().enumerate().skip(open) {
        match token.text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// A template literal's content split into decoded text and `${…}` holes.
fn template_pieces(raw: &str) -> Option<Vec<Piece>> {
    let bytes = raw.as_bytes();
    let mut pieces = Vec::new();
    let mut text_start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                pieces.push(Piece::Text(jslex::decode(&raw[text_start..i], '`').0));
                let mut depth = 0usize;
                let mut j = i + 1;
                let mut quote = None;
                loop {
                    let b = *bytes.get(j)?;
                    match (quote, b) {
                        (Some(_), b'\\') => j += 1,
                        (Some(q), b) if b == q => quote = None,
                        (Some(_), _) => {}
                        (None, b'"' | b'\'' | b'`') => quote = Some(b),
                        (None, b'{') => depth += 1,
                        (None, b'}') => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    j += 1;
                }
                pieces.push(Piece::Slot);
                i = j + 1;
                text_start = i;
            }
            _ => i += 1,
        }
    }
    pieces.push(Piece::Text(jslex::decode(&raw[text_start..], '`').0));
    pieces.retain(|piece| !matches!(piece, Piece::Text(text) if text.is_empty()));
    Some(pieces)
}

#[cfg(test)]
mod tests;
