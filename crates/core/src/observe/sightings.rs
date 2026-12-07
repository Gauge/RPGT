//! Screen snapshot parsing, visible/measured string extraction, and coverage
//! context attribution for the screen monitor.

use super::history::{display_kind, runtime_source_language};
use crate::activity::{GameRef, Location};
use crate::config::Settings;
use crate::detect::Game;
use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::AtomicBool;

pub(crate) fn screen_rows(body: &Value) -> impl Iterator<Item = &Value> {
    body["visible"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            row["route"] != "window-title" && !(row["route"] == "dom" && row["cls"] == "Title")
        })
}

pub(crate) fn window_titles(body: &Value) -> impl Iterator<Item = &str> {
    body["window_title"]["t"].as_str().into_iter().chain(
        body["visible"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| {
                row["route"] == "window-title" || (row["route"] == "dom" && row["cls"] == "Title")
            })
            .filter_map(|row| row["t"].as_str()),
    )
}

pub(crate) fn window_title_missed(
    text: &str,
    src: &str,
    tgt: &str,
    original: &str,
    answer: Option<&str>,
) -> bool {
    let key = sighting_key(text);
    let original = sighting_key(original);
    if let Some(answer) = answer
        .map(sighting_key)
        .filter(|answer| *answer != original)
    {
        if key == answer {
            return false;
        }
        if key == original {
            return true;
        }
    }
    runtime_source_language(text, src, tgt)
}

pub(super) fn current_screen(body: &Value) -> Vec<Seen> {
    let mut visible = Vec::<Seen>::new();
    let mut dedup = HashSet::new();
    for row in screen_rows(body) {
        let (Some(text), Some(window)) = (row["t"].as_str(), row["window"].as_str()) else {
            continue;
        };
        let hint = row.get("w").and_then(where_hint);
        if crate::codes::text_key_only(text)
            || !crate::rpgmaker::is_translatable(&visible_text(text))
            || !dedup.insert((sighting_key(text), hint.clone()))
        {
            continue;
        }
        visible.push(Seen {
            text: text.into(),
            whence: row["cls"].as_str().unwrap_or(window).into(),
            kind: if row["raster"] == true {
                "drawn"
            } else {
                "window"
            }
            .into(),
            file_hint: hint,
        });
    }
    visible
}

pub(super) struct CoverageActivity {
    pub(super) game: GameRef,
    pub(super) active: AtomicBool,
    pub(super) context: CoverageContext,
}

#[derive(Default)]
pub(super) struct CoverageContext {
    pub(super) answers: HashSet<String>,
    pub(super) extracted: HashSet<String>,
    pub(super) pending: HashSet<String>,
    pub(super) by_location: BTreeMap<String, Vec<String>>,
    pub(super) partial_answers: BTreeMap<String, BTreeSet<String>>,
    pub(super) cache: Option<crate::cache::TranslationCache>,
    pub(super) backstop_enabled: bool,
    /// Where each extracted line lives, for Auto fix's area expansion.
    pub(super) areas: crate::engine::mvmz::areas::Areas,
    /// The scan this context was built from, kept for Auto fix's batches;
    /// it also resolves drawn text with its codes resolved.
    pub(super) scan: Option<std::sync::Arc<crate::pipeline::scan_memo::Scan>>,
}

impl CoverageContext {
    pub(super) fn new(game: &Game, cfg: &Settings, src: &str, tgt: &str) -> Result<Self> {
        let paired = crate::pipeline::scan_memo::paired_settings(cfg, &game.path, src, tgt);
        let scan = crate::engine::scan_cfg(&paired, game)?;
        let assets = game.assets();
        let ex = crate::extract::extract(game, scan.as_ref(), assets.as_ref())?;
        let cache = (!src.is_empty())
            .then(|| crate::cache::TranslationCache::for_game(&game.path, src, tgt))
            .transpose()?;
        let mut context = Self {
            backstop_enabled: crate::engine::mvmz::textfit::backstop_enabled(&paired),
            areas: crate::engine::mvmz::areas::Areas::new(
                game,
                ex.locations
                    .iter()
                    .map(|(file, path, text)| (file.as_str(), path.as_slice(), text.as_str())),
            ),
            ..Self::default()
        };
        // The lookahead pass's candidates join the area the code ties
        // them to, unless the cache already answers them. Keep the full list
        // for Scan::lookahead so the first Auto fix round never recomputes it.
        let mut lookahead_candidates = None;
        if context.backstop_enabled
            && !src.is_empty()
            && game.engine.caps().text_fit == crate::engine::TextFitMode::Runtime
        {
            let seen = &ex.seen;
            let candidates = crate::engine::mvmz::lookahead::candidates(
                game,
                (src, tgt),
                &|text| seen.contains(text),
                assets.as_ref(),
            );
            for candidate in &candidates {
                let answered = cache.as_ref().is_some_and(|cache| {
                    crate::engine::mvmz::textfit::assess_runtime(
                        cache.get_with_meta(&candidate.text),
                        &candidate.text,
                    )
                    .0
                });
                if let Some(area) = candidate.area.as_ref().filter(|_| !answered) {
                    context
                        .areas
                        .add_candidates(area.clone(), [candidate.text.clone()]);
                }
            }
            lookahead_candidates = Some(candidates);
        }
        let flags = if let Some(cache) = &cache {
            let resources = crate::characters::keep_resources(game, (src, tgt))?;
            let terms = crate::characters::kept_names(&resources);
            context
                .answers
                .extend(cache.observed_answers(&terms).map(sighting_key));
            Some(crate::pipeline::assess_locations(cache, &ex, &terms))
        } else {
            None
        };
        for (file, path, text, offset, script_command) in ex
            .locations
            .iter()
            .map(|(file, path, text)| (file, path, text, None, None))
            .chain(ex.script_lits.iter().map(|lit| {
                (
                    &lit.relfile,
                    &lit.path,
                    &lit.value,
                    Some(lit.start),
                    lit.command,
                )
            }))
        {
            if let Some(cache) = &cache {
                let entry = cache
                    .override_at(&crate::cache::location_key(file, path, offset), text)
                    .or_else(|| cache.get_with_meta(text));
                if let Some((answer, _)) = entry
                    .filter(|(_, meta)| meta.get("partial").and_then(Value::as_bool) == Some(true))
                {
                    context
                        .partial_answers
                        .entry(sighting_key(answer))
                        .or_default()
                        .insert(text.clone());
                }
            }
            let hint = extraction_hint(file, path, script_command);
            context
                .by_location
                .entry(hint)
                .or_default()
                .push(text.clone());
        }
        for text in &ex.unique {
            let (usable, reviewed) = flags
                .as_ref()
                .and_then(|flags| flags.get(text.as_str()).copied())
                .unwrap_or_else(|| {
                    crate::pipeline::assess(
                        cache.as_ref().and_then(|cache| cache.get_with_meta(text)),
                        text,
                    )
                });
            context.extracted.insert(text.clone());
            if !usable && !reviewed {
                context.pending.insert(text.clone());
            }
        }
        context.cache = cache;
        let scan = crate::pipeline::scan_memo::Scan::new(
            crate::pipeline::scan_memo::fingerprint(game, &paired),
            ex.detached(),
        );
        if let Some(candidates) = lookahead_candidates {
            scan.seed_lookahead(candidates);
        }
        context.scan = Some(std::sync::Arc::new(scan));
        Ok(context)
    }

    pub(super) fn source_for<'a>(&'a self, text: &str, hint: Option<&str>) -> Option<&'a str> {
        if let Some(source) = self.extracted.get(text) {
            return Some(source);
        }
        // A plain line drawn inside formatting codes.
        if text.contains(['\u{1b}', '\\']) {
            if let Some(source) = self
                .extracted
                .get(&crate::engine::mvmz::resolve::shown(text))
            {
                return Some(source);
            }
        }
        let visible = sighting_key(text);
        if let Some(sources) = hint.and_then(|hint| self.by_location.get(hint)) {
            let mut matching = sources
                .iter()
                .filter(|source| sighting_key(source) == visible);
            if let Some(source) = matching
                .next()
                .filter(|source| matching.all(|other| other == *source))
            {
                return Some(source);
            }
        }
        if let Some(sources) = self.partial_answers.get(&visible) {
            return (sources.len() == 1)
                .then(|| sources.first().expect("one matching source").as_str());
        }
        // A line drawn with its codes resolved (a name, a number, a colour).
        self.scan
            .as_ref()
            .and_then(|scan| scan.resolver.source_for(text))
    }
}

pub(crate) fn extraction_hint(
    file: &str,
    path: &[crate::extract::Seg],
    script_command: Option<(usize, usize)>,
) -> String {
    let end = path
        .iter()
        .position(|segment| matches!(segment, crate::extract::Seg::Key(key) if key == "list"))
        .map_or(path.len(), |list| (list + 2).min(path.len()));
    let file = file.rsplit('/').next().unwrap_or(file);
    format!("data/{file} → {}", json_path(&path[..end], script_command))
}

pub(super) fn json_path(path: &[crate::extract::Seg], script: Option<(usize, usize)>) -> String {
    let mut out = String::new();
    for (i, segment) in path.iter().enumerate() {
        if let Some((first, last)) = script {
            if i + 1 == path.len() {
                if first == last {
                    out.push_str(&format!("[{first}]"));
                } else {
                    out.push_str(&format!("[{first}..={last}]"));
                }
                break;
            }
        }
        match segment {
            crate::extract::Seg::Idx(index) => out.push_str(&format!("[{index}]")),
            crate::extract::Seg::Key(key) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(key);
            }
            crate::extract::Seg::Json => out.push_str(".(JSON)"),
            crate::extract::Seg::Word(index) => out.push_str(&format!(".word[{index}]")),
            crate::extract::Seg::CommentTag(index, _) => {
                out.push_str(&format!(".comment-tag[{index}]"))
            }
        }
    }
    out
}

pub(super) fn activity_location(seen: &Seen) -> Location {
    let (file, path) = match seen.file_hint.as_deref() {
        Some(hint) => hint
            .split_once(" → ")
            .unwrap_or((hint, seen.whence.as_str())),
        None => (
            "",
            if seen.whence.is_empty() {
                seen.kind.as_str()
            } else {
                seen.whence.as_str()
            },
        ),
    };
    Location {
        file: file.into(),
        path: path.into(),
        script_offset: None,
    }
}

/// One piece of text a snapshot reported, plus what the game said about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub text: String,
    /// How the observer came by it: `show_text`, `choices`, `script`,
    /// `battle_log`, `window` or `drawn`.
    pub kind: String,
    /// Human-readable origin, e.g. `common_event 1 · command 1 (code 355)`.
    pub whence: String,
    /// Where to open to fix it, e.g.
    /// `data/CommonEvents.json → [1].list[1]`.
    pub file_hint: Option<String>,
}

fn command_range(w: &Value) -> Option<String> {
    let first = w.get("cmd")?.as_i64()?;
    let end = w.get("cmd_end").and_then(Value::as_i64);
    Some(match end {
        Some(last) if w.get("code").and_then(Value::as_i64) == Some(355) && last > first => {
            format!("{first}..={last}")
        }
        _ => first.to_string(),
    })
}

/// Where an event command lives, as a file and a path inside it.
///
/// The engine reports ids, and in these files the id *is* the index: MV and MZ
/// both write a leading `null` so `[1]` is common event 1. Pages are the one
/// exception — `_eventInfo.page` counts from 1 while `pages` counts from 0.
pub fn where_hint(w: &Value) -> Option<String> {
    let num = |k: &str| w.get(k).and_then(|v| v.as_i64());
    let tail = match command_range(w) {
        Some(c) => format!(".list[{c}]"),
        None => String::new(),
    };
    let kind = w.get("kind").and_then(|k| k.as_str()).unwrap_or("");
    if kind == "common_event" || w.get("common").is_some() {
        let n = num("common")?;
        return Some(format!("data/CommonEvents.json → [{n}]{tail}"));
    }
    if kind == "battle_event" {
        let troop = num("troop")?;
        let page = num("page").map(|p| p.saturating_sub(1)).unwrap_or(0);
        return Some(format!("data/Troops.json → [{troop}].pages[{page}]{tail}"));
    }
    let map = num("map")?;
    match num("event") {
        Some(ev) => {
            let page = num("page").map(|p| p.saturating_sub(1)).unwrap_or(0);
            Some(format!(
                "data/Map{map:03}.json → events[{ev}].pages[{page}]{tail}"
            ))
        }
        None => Some(format!("data/Map{map:03}.json")),
    }
}

/// `common_event 1 · command 1 (code 355)` — the same fact in words.
pub fn where_text(w: &Value) -> String {
    let num = |k: &str| w.get(k).and_then(|v| v.as_i64());
    let mut parts: Vec<String> = Vec::new();
    let kind = w.get("kind").and_then(|k| k.as_str()).unwrap_or("event");
    match kind {
        "common_event" => parts.push(format!("common_event {}", num("common").unwrap_or(0))),
        "battle_event" => parts.push(format!("troop {}", num("troop").unwrap_or(0))),
        other => {
            parts.push(other.to_string());
            if let Some(m) = num("map") {
                parts.push(format!("map {m}"));
            }
            if let Some(e) = num("event") {
                parts.push(format!("event {e}"));
            }
        }
    }
    if let Some(p) = num("page") {
        parts.push(format!("page {p}"));
    }
    if let Some(c) = command_range(w) {
        parts.push(format!("command {c}"));
    }
    if let Some(code) = num("code") {
        parts.push(format!("code {code}"));
    }
    parts.join(" · ")
}

/// Every string in one snapshot, and where each came from.
///
/// Ordered by how much the observer trusts it: a string read off the command
/// that produced it beats one reassembled from draw calls, because the first
/// still carries its escape codes and its event id and the second has neither.
pub fn feed_strings(body: &Value) -> Vec<Seen> {
    let mut out: Vec<Seen> = Vec::new();
    if let Some(srcs) = body.get("src").and_then(|s| s.as_array()) {
        for s in srcs {
            let Some(t) = s.get("t").and_then(|t| t.as_str()) else {
                continue;
            };
            let kind = s
                .get("k")
                .and_then(|k| k.as_str())
                .unwrap_or("source")
                .to_string();
            let (whence, hint) = match s.get("w") {
                Some(w) => (where_text(w), where_hint(w)),
                None => (String::new(), None),
            };
            out.push(Seen {
                text: t.to_string(),
                kind,
                whence,
                file_hint: hint,
            });
        }
    }
    out.extend(display_strings(body));
    out
}

pub(super) fn window_strings(body: &Value) -> Vec<Seen> {
    if body["rendered_windows"] == true {
        // New snapshots put rendered window rows in `visible`. The window
        // model and the battle-log queue can still carry undrawn source text.
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(logs) = body.get("log").and_then(|l| l.as_array()) {
        for l in logs {
            if let Some(t) = l.as_str() {
                out.push(Seen {
                    text: t.to_string(),
                    kind: "battle_log".into(),
                    whence: "battle log".into(),
                    file_hint: None,
                });
            }
        }
    }
    if let Some(ws) = body.get("windows").and_then(|w| w.as_array()) {
        for w in ws {
            let cls = w
                .get("w")
                .and_then(|c| c.as_str())
                .unwrap_or("Window")
                .to_string();
            if let Some(t) = w.get("text").and_then(|t| t.as_str()) {
                out.push(Seen {
                    text: t.to_string(),
                    kind: "window".into(),
                    whence: cls.clone(),
                    file_hint: None,
                });
            }
            if let Some(items) = w.get("items").and_then(|i| i.as_array()) {
                for i in items {
                    if let Some(t) = i.as_str() {
                        out.push(Seen {
                            text: t.to_string(),
                            kind: "choice".into(),
                            whence: cls.clone(),
                            file_hint: None,
                        });
                    }
                }
            }
        }
    }
    out
}

pub(super) fn display_strings(body: &Value) -> Vec<Seen> {
    let mut out = if body["rendered_windows"] == true {
        current_screen(body)
    } else {
        window_strings(body)
    };
    // Assembled runs when the plugin sent them; raw draws from an older plugin.
    let rendered = body["lines"]
        .as_array()
        .or_else(|| body["drawn"].as_array());
    for d in rendered.into_iter().flatten() {
        let Some(t) = d.get("t").and_then(|t| t.as_str()) else {
            continue;
        };
        let owner = d.get("w").and_then(|w| w.as_str()).unwrap_or("Bitmap");
        let x = d.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
        let y = d.get("y").and_then(|v| v.as_i64()).unwrap_or(0);
        let s = d.get("s").and_then(|v| v.as_i64()).unwrap_or(0);
        out.push(Seen {
            text: t.to_string(),
            kind: "drawn".into(),
            whence: format!("{owner} at {x},{y} · {s}px"),
            file_hint: None,
        });
    }
    out
}

pub(super) fn visible_text(text: &str) -> String {
    crate::codes::display_text(&text.replace('\u{1b}', "\\"))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn sighting_key(text: &str) -> String {
    let visible = visible_text(text);
    if visible.is_empty() {
        text.trim().to_owned()
    } else {
        visible
    }
}

pub(super) fn measured_strings(body: &Value) -> Vec<Seen> {
    let rendered_windows = body["rendered_windows"] == true;
    let sightings: Vec<_> = current_screen(body)
        .into_iter()
        .chain(feed_strings(body))
        .flat_map(|seen| {
            if seen.kind == "window" && seen.text.contains('\n') {
                return seen
                    .text
                    .lines()
                    .map(|line| Seen {
                        text: line.to_owned(),
                        ..seen.clone()
                    })
                    .collect::<Vec<_>>();
            }
            vec![seen]
        })
        .collect();
    let rendered: HashSet<_> = sightings
        .iter()
        .filter(|seen| {
            matches!(
                seen.kind.as_str(),
                "drawn" | "window" | "choice" | "battle_log"
            )
        })
        .map(|seen| sighting_key(&seen.text))
        .collect();
    let mut attributed = HashSet::new();
    sightings
        .into_iter()
        .filter(|seen| {
            let text = sighting_key(&seen.text);
            if (rendered_windows && !display_kind(&seen.kind)
                || matches!(seen.kind.as_str(), "script" | "plugin_command"))
                && !rendered.contains(&text)
            {
                return false;
            }
            // A proven event occurrence retains its raw codes and attribution.
            // Window and bitmap sightings of the same visible text count once.
            attributed.insert(text)
        })
        .collect()
}
