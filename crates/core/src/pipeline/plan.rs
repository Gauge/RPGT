//! Select sources, separate prompt context from text, and schedule batches.

use super::scene::{Line, Scene};
use super::verify::assess_with;
use super::{assess, Ctl};
use crate::cache::TranslationCache;
use crate::characters;
use crate::codes::mask_codes;
use crate::detect::Game;
use crate::extract::Extraction;
use crate::scriptcheck::can_keep_unchanged;
use crate::telemetry;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

pub fn make_batches(strings: &[String], max_n: usize, max_chars: usize) -> Vec<Vec<String>> {
    let mut batches: Vec<Vec<String>> = Vec::new();
    let mut cur: Vec<String> = Vec::new();
    let mut cur_c = 0usize;
    for s in strings {
        let c = s.chars().count();
        if !cur.is_empty() && (cur.len() >= max_n || cur_c + c > max_chars) {
            batches.push(std::mem::take(&mut cur));
            cur_c = 0;
        }
        cur_c += c;
        cur.push(s.clone());
    }
    if !cur.is_empty() {
        batches.push(cur);
    }
    batches
}

type FirstPositions = HashMap<String, (String, usize)>;

/// Ordered per-file string lists + first-position index from an extraction, so
/// batch context reflects real in-file adjacency rather than hash order.
pub fn file_positions(ex: &Extraction) -> (HashMap<String, Vec<String>>, FirstPositions) {
    let mut file_positions: HashMap<String, Vec<String>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    type OrderedEntry<'a> = (&'a [crate::extract::Seg], Option<usize>, &'a String);
    let mut ordered_buckets: HashMap<&str, Vec<OrderedEntry<'_>>> =
        HashMap::with_capacity(ex.ordered_dialogue_files.len());
    for (relfile, path, value) in &ex.locations {
        if ex.ordered_dialogue_files.contains(relfile) {
            ordered_buckets.entry(relfile.as_str()).or_default().push((
                path.as_slice(),
                None,
                value,
            ));
            continue;
        }
        let e = file_positions.entry(relfile.clone()).or_insert_with(|| {
            order.push(relfile.clone());
            Vec::new()
        });
        if e.last().map(|x| x.as_str()) != Some(value.as_str()) {
            e.push(value.clone());
        }
    }
    if !ex.ordered_dialogue_files.is_empty() {
        for literal in &ex.script_lits {
            if ex.ordered_dialogue_files.contains(&literal.relfile) {
                ordered_buckets
                    .entry(literal.relfile.as_str())
                    .or_default()
                    .push((literal.path.as_slice(), Some(literal.start), &literal.value));
            }
        }
        for file in &ex.ordered_dialogue_files {
            let mut entries = ordered_buckets.remove(file.as_str()).unwrap_or_default();
            entries.sort_by(|a, b| a.0.cmp(b.0).then(a.1.cmp(&b.1)));
            let mut values: Vec<_> = entries
                .into_iter()
                .map(|(_, _, value)| value.clone())
                .collect();
            values.dedup();
            order.push(file.clone());
            file_positions.insert(file.clone(), values);
        }
    }
    let mut value_pos: FirstPositions = HashMap::new();
    for fname in &order {
        if let Some(lst) = file_positions.get(fname) {
            for (i, s) in lst.iter().enumerate() {
                value_pos
                    .entry(s.clone())
                    .or_insert_with(|| (fname.clone(), i));
            }
        }
    }
    (file_positions, value_pos)
}

/// "before: … / … | after: … / …" around index `idx`.
pub fn adjacency_context(lst: &[String], idx: usize) -> String {
    let mask = |x: &str| -> String {
        let m = mask_codes(x).0;
        let mut s: String = m.chars().take(60).collect();
        s = s.replace('\n', " ");
        s
    };
    let lo = idx.saturating_sub(2);
    let before: Vec<String> = lst[lo..idx]
        .iter()
        .filter(|x| !x.trim().is_empty())
        .rev()
        .take(2)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let hi = (idx + 3).min(lst.len());
    let after: Vec<String> = lst[idx + 1..hi]
        .iter()
        .filter(|x| !x.trim().is_empty())
        .take(2)
        .cloned()
        .collect();
    let mut parts: Vec<String> = Vec::new();
    if !before.is_empty() {
        parts.push(format!(
            "before: {}",
            before
                .iter()
                .map(|x| mask(x))
                .collect::<Vec<_>>()
                .join(" / ")
        ));
    }
    if !after.is_empty() {
        parts.push(format!(
            "after: {}",
            after
                .iter()
                .map(|x| mask(x))
                .collect::<Vec<_>>()
                .join(" / ")
        ));
    }
    parts.join(" | ")
}

/// Group pending strings by source file, preserving in-file order: batching
/// within one file keeps adjacent dialogue in one request.
pub fn group_pending(
    pending: &[String],
    value_pos: &HashMap<String, (String, usize)>,
) -> Vec<(String, Vec<String>)> {
    let mut groups: HashMap<String, Vec<String>> = HashMap::new();
    let mut order: Vec<String> = Vec::new();
    for s in pending {
        let fname = value_pos.get(s).map(|p| p.0.clone()).unwrap_or_default();
        let e = groups.entry(fname.clone()).or_insert_with(|| {
            order.push(fname.clone());
            Vec::new()
        });
        e.push(s.clone());
    }
    order
        .into_iter()
        .map(|f| {
            let g = groups.remove(&f).unwrap_or_default();
            (f, g)
        })
        .collect()
}

/// Which strings a run asks the endpoint about, by index into the game's unique
/// string list.
///
/// `again == false` is the gap-filling run it has always been: everything the
/// cache cannot answer. `again == true` is the mirror, and the point is the
/// already-answered half — a game whose first pass ran on a small model reads
/// differently in the next chapter, and the only way to lift it is to ask again.
/// The gaps ride along: an improvement pass over a game nobody would call
/// finished would leave whole maps in the source language while it polished the
/// lines that were already fine. A reviewed entry stays out of the
/// run so a rewrite cannot silently replace work a person signed off on.
pub(super) fn select_pending(usable: &[bool], reviewed: &[bool], again: bool) -> Vec<usize> {
    usable
        .iter()
        .zip(reviewed.iter())
        .enumerate()
        .filter(|(_, (u, r))| !**r && (again || !**u))
        .map(|(i, _)| i)
        .collect()
}

pub(super) fn needs_character_refresh(
    cache: &TranslationCache,
    line: &Line,
    changed: Option<chrono::DateTime<chrono::FixedOffset>>,
    different_speaker: bool,
    terms: &[&str],
) -> bool {
    let source = line.source.as_str();
    let local = cache
        .has_overrides()
        .then(|| cache.override_at(&line.key, source))
        .flatten();
    let pair = (cache.source_lang.as_str(), cache.target_lang.as_str());
    let invalid_local_keep = local.is_some_and(|(answer, meta)| {
        meta.get("kept").and_then(Value::as_bool) == Some(true)
            && (answer != source || !can_keep_unchanged(source, pair.0, pair.1, terms))
    });
    if !invalid_local_keep && changed.is_none() && !different_speaker {
        return false;
    }
    let protected = |(_, meta): (&str, &Map<String, Value>)| {
        meta.get("reviewed").and_then(Value::as_bool) == Some(true)
            || meta.get("manual").and_then(Value::as_bool) == Some(true)
            || meta.get("pass").and_then(Value::as_str) == Some("manual")
    };
    if local.is_some_and(protected) || cache.get_with_meta(source).is_some_and(protected) {
        return false;
    }
    invalid_local_keep
        || !local.is_some_and(|(answer, meta)| {
            assess_with(
                Some((answer, meta)),
                source,
                &crate::codes::EscapeBoundaries::default(),
                pair,
                terms,
            )
            .0 && changed.is_none_or(|changed| {
                meta.get("time")
                    .and_then(Value::as_str)
                    .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
                    .is_some_and(|time| time >= changed)
            })
        })
}

pub(super) struct SceneBatch<'a> {
    pub(super) texts: Vec<String>,
    pub(super) lines: Vec<Option<&'a Line>>,
    pub(super) local: Vec<bool>,
    pub(super) contexts: Vec<String>,
    pub(super) priority: bool,
    /// Every line of the scene is a name field.
    pub(super) names: bool,
    /// The kind of scene the lines come from ("Conversation",
    /// "Items · description"); `None` for runtime and plugin text.
    pub(super) group: Option<&'a str>,
    /// Each line's file, for the play-order rank; `None` for runtime text.
    pub(super) files: Vec<Option<&'a str>>,
    /// Each line's scene index, for promotion while the game is played.
    pub(super) scenes: Vec<Option<usize>>,
}

impl<'a> SceneBatch<'a> {
    pub(super) fn unlocated(texts: Vec<String>, file: Option<&'a str>, priority: bool) -> Self {
        let count = texts.len();
        SceneBatch {
            texts,
            lines: vec![None; count],
            local: vec![false; count],
            contexts: Vec::new(),
            priority,
            names: false,
            group: None,
            files: vec![file; count],
            scenes: vec![None; count],
        }
    }

    /// The first line's file: the batch's place in play order.
    pub(super) fn file(&self) -> Option<&str> {
        self.files.first().copied().flatten()
    }

    /// The maps the batch's lines come from, in order, without repeats.
    pub(super) fn maps(&self) -> Vec<usize> {
        let mut maps = Vec::new();
        for map in self
            .files
            .iter()
            .flatten()
            .filter_map(|file| crate::engine::mvmz::play_events::map_of(file))
        {
            if !maps.contains(&map) {
                maps.push(map);
            }
        }
        maps
    }

    /// Split off the first `count` lines as their own batch.
    fn split_front(&mut self, count: usize) -> Self {
        let mut rest = self.split_off(count);
        std::mem::swap(self, &mut rest);
        rest
    }

    fn split_off(&mut self, at: usize) -> Self {
        Self {
            texts: self.texts.split_off(at),
            lines: self.lines.split_off(at),
            local: self.local.split_off(at),
            contexts: if self.contexts.is_empty() {
                Vec::new()
            } else {
                self.contexts.split_off(at)
            },
            priority: self.priority,
            names: self.names,
            group: self.group,
            files: self.files.split_off(at),
            scenes: self.scenes.split_off(at),
        }
    }

    fn append(&mut self, other: Self) {
        self.texts.extend(other.texts);
        self.lines.extend(other.lines);
        self.local.extend(other.local);
        self.contexts.extend(other.contexts);
        self.files.extend(other.files);
        self.scenes.extend(other.scenes);
    }
}

/// The unfinished shared answers and scene overrides when a switch drains.
#[derive(Clone, Default)]
pub(super) struct Resume {
    shared: HashSet<String>,
    scenes: HashMap<String, String>,
}

impl Resume {
    pub fn for_batches<'a, 'scene>(batches: impl Iterator<Item = &'a SceneBatch<'scene>>) -> Self
    where
        'scene: 'a,
    {
        let mut resume = Self::default();
        for batch in batches {
            for (index, source) in batch.texts.iter().enumerate() {
                if batch.local[index] {
                    let line = batch.lines[index].expect("scene line");
                    resume.scenes.insert(line.key.clone(), source.clone());
                } else {
                    resume.shared.insert(source.clone());
                }
            }
        }
        resume
    }
}

/// The largest batch that shares a request with its neighbours. A
/// conversation of four or more lines topped up with unrelated lines scored
/// about one MetricX point worse in the reference check; one- to
/// three-line scenes and scene tails packed together stayed within noise.
const JOIN_MAX_LINES: usize = 3;

/// Pack consecutive small batches of the same kind into full requests.
///
/// Scenes are batched one at a time, so a game with many one-line events,
/// small database rows or scenes a few lines past the limit sent most
/// requests with only a line or two. Here a batch of at most
/// [`JOIN_MAX_LINES`] lines moves its leading lines into the free room of
/// the request before it when that request was also opened by a small batch,
/// both are the same kind
/// (`kind`), both carry adjacency context or neither does, and the line
/// reads no name or term that request writes: its prompt must still see
/// those answers (`reads`). Lines keep their order, so the dispatch order and
/// the play order stay as they were.
pub(super) fn fill_batches<'a, K: PartialEq>(
    batches: Vec<SceneBatch<'a>>,
    limits: (usize, usize),
    kind: impl Fn(&SceneBatch<'a>) -> K,
    reads: impl Fn(&SceneBatch<'a>, usize) -> HashSet<String>,
) -> Vec<SceneBatch<'a>> {
    struct Open<'a, K> {
        batch: SceneBatch<'a>,
        kind: K,
        writes: HashSet<String>,
        chars: usize,
        /// Opened by a small piece, so other small pieces may join it.
        small: bool,
    }
    let mut packed: Vec<Open<'a, K>> = Vec::new();
    for batch in batches {
        let key = kind(&batch);
        let small = batch.texts.len() <= JOIN_MAX_LINES;
        let rows: Vec<_> = (0..batch.texts.len())
            .map(|idx| {
                let write = (!batch.local[idx]).then(|| batch.texts[idx].clone());
                (batch.texts[idx].chars().count(), write, reads(&batch, idx))
            })
            .collect();
        // How many leading lines fit the open request.
        let mut take = 0;
        if let Some(open) = packed.last().filter(|open| {
            small
                && open.small
                && open.kind == key
                && open.batch.contexts.is_empty() == batch.contexts.is_empty()
        }) {
            let mut chars = open.chars;
            let mut writes = open.writes.clone();
            for (count, write, reads) in &rows {
                if open.batch.texts.len() + take >= limits.0
                    || chars + count > limits.1
                    || !reads.is_disjoint(&writes)
                {
                    break;
                }
                chars += count;
                writes.extend(write.clone());
                take += 1;
            }
        }
        let mut rest = batch;
        let mut rows = rows.into_iter();
        if take > 0 {
            let head = rest.split_front(take);
            let open = packed.last_mut().expect("open request");
            for (count, write, _) in rows.by_ref().take(take) {
                open.chars += count;
                open.writes.extend(write);
            }
            open.batch.append(head);
        }
        if !rest.texts.is_empty() {
            let mut writes = HashSet::new();
            let mut chars = 0;
            for (count, write, _) in rows {
                chars += count;
                writes.extend(write);
            }
            packed.push(Open {
                batch: rest,
                kind: key,
                writes,
                chars,
                small,
            });
        }
    }
    packed.into_iter().map(|open| open.batch).collect()
}

/// The scene kinds whose lines may share a request. Dialogue joins dialogue;
/// a database field or menu term joins only its own field: item
/// descriptions asked beside dialogue scored worse in the reference check.
pub(super) fn join_group(kind: &str) -> &str {
    match kind {
        "Conversation" | "Common event" | "Plugin dialogue" => "dialogue",
        other => other,
    }
}

pub(super) fn scene_batches<'a>(
    scenes: &'a [Scene],
    pending: &[String],
    stale: &HashSet<&str>,
    ordinary: &HashSet<&str>,
    priority: &HashSet<&str>,
    limits: (usize, usize),
    with_adjacency: bool,
) -> Vec<SceneBatch<'a>> {
    let mut batches = Vec::new();
    let eligible: HashSet<_> = pending.iter().map(String::as_str).collect();
    let mut shared: HashSet<_> = eligible.intersection(ordinary).copied().collect();
    // Cache names before dialogue wherever the scanner offers a name field.
    // Keep the engine order within both sets and within every scene.
    let mut ordered: Vec<_> = scenes.iter().enumerate().collect();
    ordered.sort_by_key(|(_, scene)| !scene.lines.iter().all(|line| line.name));
    let mut local_sources = HashSet::new();
    for (scene_index, scene) in ordered {
        let names = scene.lines.iter().all(|line| line.name);
        let file = scene.lines.first().map(|line| line.file.as_str());
        let rows: Vec<_> = scene
            .lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| {
                let source = line.source.as_str();
                let local = stale.contains(line.key.as_str()) && eligible.contains(source);
                if local {
                    local_sources.insert(source);
                }
                (local || shared.remove(source)).then_some((index, line, local))
            })
            .collect();
        let adjacent: Vec<_> = if with_adjacency && !rows.is_empty() {
            scene.lines.iter().map(|line| line.source.clone()).collect()
        } else {
            Vec::new()
        };
        let (first, rest): (Vec<_>, Vec<_>) = rows
            .into_iter()
            .partition(|(_, line, _)| priority.contains(line.source.as_str()));
        for (rows, priority) in [(first, true), (rest, false)] {
            let text: Vec<_> = rows
                .iter()
                .map(|(_, line, _)| line.source.clone())
                .collect();
            let mut offset = 0;
            for texts in make_batches(&text, limits.0, limits.1) {
                let rows = &rows[offset..offset + texts.len()];
                offset += texts.len();
                batches.push(SceneBatch {
                    texts,
                    lines: rows.iter().map(|(_, line, _)| Some(*line)).collect(),
                    local: rows.iter().map(|(_, _, local)| *local).collect(),
                    contexts: if adjacent.is_empty() {
                        Vec::new()
                    } else {
                        rows.iter()
                            .map(|(index, _, _)| adjacency_context(&adjacent, *index))
                            .collect()
                    },
                    priority,
                    names,
                    group: Some(scene.kind.as_str()),
                    files: vec![file; rows.len()],
                    scenes: vec![Some(scene_index); rows.len()],
                });
            }
        }
    }
    // Runtime discoveries have no proven scene, so they get singleton requests.
    batches.extend(
        pending
            .iter()
            .filter(|text| shared.contains(text.as_str()) && !local_sources.contains(text.as_str()))
            .map(|text| {
                SceneBatch::unlocated(vec![text.clone()], None, priority.contains(text.as_str()))
            }),
    );
    batches.sort_by_key(|batch| !batch.priority);
    batches
}

/// Pre-built Aho-Corasick automaton over the run's glossary terms so both
/// `fill_batches` and `BatchDependencies::new` match every overlapping and
/// nested term in O(line_len) instead of O(lines * glossary).
pub(super) struct GlossaryMatcher<'a> {
    terms: &'a [String],
    automaton: Option<aho_corasick::AhoCorasick>,
}

impl<'a> GlossaryMatcher<'a> {
    pub(super) fn new(terms: &'a [String]) -> Self {
        let automaton = (!terms.is_empty())
            .then(|| aho_corasick::AhoCorasick::new(terms).ok())
            .flatten();
        Self { terms, automaton }
    }

    /// Return all glossary terms that are proper substrings of `source`,
    /// preserving the original `terms` slice order (including overlapping and
    /// nested terms).
    pub(super) fn match_line(&self, source: &str) -> Vec<&'a str> {
        let mut indices = Vec::new();
        self.collect_line(source, &mut indices);
        indices.sort_unstable();
        indices.dedup();
        indices
            .into_iter()
            .map(|i| self.terms[i].as_str())
            .collect()
    }

    fn collect_line(&self, source: &str, out: &mut Vec<usize>) {
        if let Some(ac) = &self.automaton {
            for m in ac.find_overlapping_iter(source) {
                let idx = m.pattern().as_usize();
                if source != self.terms[idx] {
                    out.push(idx);
                }
            }
        } else {
            for (idx, term) in self.terms.iter().enumerate() {
                if source != term && source.contains(term.as_str()) {
                    out.push(idx);
                }
            }
        }
    }

    fn match_batch(&self, texts: &[String]) -> Vec<&'a str> {
        let mut indices = Vec::new();
        for source in texts {
            self.collect_line(source, &mut indices);
        }
        indices.sort_unstable();
        indices.dedup();
        indices
            .into_iter()
            .map(|i| self.terms[i].as_str())
            .collect()
    }
}

pub(super) struct BatchDependencies<'a> {
    pub(super) writes: HashSet<&'a str>,
    pub(super) reads: HashSet<&'a str>,
    pub(super) terms: Vec<&'a str>,
}

impl<'a> BatchDependencies<'a> {
    pub(super) fn new(
        batch: &'a SceneBatch<'_>,
        characters: &'a characters::Index,
        glossary: &GlossaryMatcher<'a>,
    ) -> Self {
        let terms = glossary.match_batch(&batch.texts);
        let mut reads: HashSet<_> = terms.iter().copied().collect();
        for idx in 0..batch.texts.len() {
            reads.extend(Self::line_names(batch, idx, characters));
        }
        Self {
            reads,
            terms,
            writes: batch
                .texts
                .iter()
                .zip(&batch.local)
                .filter_map(|(source, local)| (!local).then_some(source.as_str()))
                .collect(),
        }
    }

    /// The names and terms one line's prompt reads.
    fn line_reads(
        batch: &'a SceneBatch<'_>,
        idx: usize,
        characters: &'a characters::Index,
        glossary: &GlossaryMatcher<'a>,
    ) -> HashSet<&'a str> {
        let source = &batch.texts[idx];
        glossary
            .match_line(source)
            .into_iter()
            .chain(Self::line_names(batch, idx, characters))
            .collect()
    }

    fn line_names(
        batch: &'a SceneBatch<'_>,
        idx: usize,
        characters: &'a characters::Index,
    ) -> impl Iterator<Item = &'a str> {
        let line = batch.lines[idx];
        let names = line
            .into_iter()
            .flat_map(|line| characters.names(&line.key))
            .map(String::as_str);
        let speaker = line
            .filter(|line| !line.name)
            .and_then(|line| line.speaker.as_ref())
            .and_then(|speaker| speaker.name.as_deref());
        names.chain(speaker)
    }
}

#[cfg(test)]
pub(super) fn dependencies_ready<'a, 'b: 'a>(
    batch: &BatchDependencies<'_>,
    in_flight: impl IntoIterator<Item = &'a BatchDependencies<'b>>,
) -> bool {
    in_flight
        .into_iter()
        .all(|earlier| batch.reads.is_disjoint(&earlier.writes))
}

pub(super) struct BatchPrompt {
    pub(super) speakers: Vec<Option<String>>,
    /// Where each on-screen line was drawn ("battle log (Scene_Battle)").
    pub(super) shown: Vec<Option<String>>,
    pub(super) header: Vec<String>,
    pub(super) row_headers: Vec<Vec<String>>,
    pub(super) glossary: Vec<(String, String)>,
}

impl BatchPrompt {
    pub(super) fn new(
        scene_batch: &SceneBatch<'_>,
        characters: &characters::Index,
        cache: &TranslationCache,
        terms: &[&str],
        ctl: &Ctl,
    ) -> Self {
        let places: Vec<_> = scene_batch
            .texts
            .iter()
            .map(|text| ctl.shown_for(text))
            .collect();
        let speakers: Vec<_> = scene_batch
            .lines
            .iter()
            .zip(&places)
            .map(|(line, place)| {
                let extracted = line.filter(|line| !line.name).and_then(|line| {
                    let name = line.speaker.as_ref()?.name.as_deref()?;
                    Some(characters.target_name(name, cache).to_owned())
                });
                // An on-screen message with no speaker of its own: the name
                // its name box showed.
                extracted.or_else(|| {
                    let name = place.as_ref()?.speaker.as_deref()?;
                    Some(characters.target_name(name, cache).to_owned())
                })
            })
            .collect();
        let shown = places
            .iter()
            .map(|place| place.as_ref().and_then(|place| place.line()))
            .collect();
        let header = characters.header(
            scene_batch
                .lines
                .iter()
                .flatten()
                .map(|line| line.key.as_str()),
            cache,
        );
        let glossary: Vec<_> = terms
            .iter()
            .map(|&source| {
                let target = characters
                    .explicit_name(source, cache)
                    .or_else(|| cache.get(source))
                    .unwrap_or_default();
                (source.to_owned(), target.to_owned())
            })
            .collect();

        let row_headers = if scene_batch.lines.len() == 1 {
            vec![header.clone()]
        } else {
            scene_batch
                .lines
                .iter()
                .map(|line| characters.header(line.map(|line| line.key.as_str()), cache))
                .collect()
        };
        Self {
            speakers,
            shown,
            header,
            row_headers,
            glossary,
        }
    }
}

/// Normal runs and live fixes share cache validation and batch planning.
#[derive(Clone, Copy)]
pub(super) enum Scope<'a> {
    Translate { again: bool, limit: Option<usize> },
    Live(&'a HashSet<String>),
}

impl<'a> Scope<'a> {
    pub(super) fn selected(self) -> Option<&'a HashSet<String>> {
        match self {
            Self::Translate { .. } => None,
            Self::Live(lines) => Some(lines),
        }
    }

    pub(super) fn again(self) -> bool {
        matches!(self, Self::Translate { again: true, .. })
    }

    pub(super) fn live(self) -> bool {
        matches!(self, Self::Live(_))
    }
}

pub(crate) fn assess_source(
    cache: &TranslationCache,
    locations: &HashMap<&str, (bool, bool)>,
    text: &str,
    display_only: bool,
) -> (bool, bool) {
    let entry = cache.get_with_meta(text);
    if display_only {
        crate::engine::mvmz::textfit::assess_runtime(entry, text)
    } else {
        locations
            .get(text)
            .copied()
            .unwrap_or_else(|| assess(entry, text))
    }
}

pub(super) struct BatchPlan<'a> {
    pub batches: Vec<SceneBatch<'a>>,
    pub lookahead_total: usize,
    pub joined: Option<(usize, usize)>,
}

pub(super) struct BatchInput<'a, 'scene> {
    pub game: &'a Game,
    pub scenes: &'scene [Scene],
    pub pending: &'a [String],
    pub stale: &'a HashSet<&'a str>,
    pub ordinary: &'a HashSet<&'a str>,
    pub lookahead_files: &'scene HashMap<String, String>,
    pub characters: &'a characters::Index,
    pub glossary: &'a GlossaryMatcher<'a>,
    pub play_order: Option<&'a crate::engine::mvmz::play_order::PlayOrder>,
    pub title: Option<&'a str>,
    pub limits: (usize, usize),
    pub with_context: bool,
}

pub(super) struct BatchPlanner<'a> {
    pub priority: &'a HashSet<&'a str>,
    pub lookahead: &'a BTreeSet<String>,
    pub labels: &'a BTreeSet<String>,
}

impl BatchPlanner<'_> {
    fn is_lookahead(&self, text: &str) -> bool {
        self.lookahead.contains(text) && !self.priority.contains(text)
    }

    pub(super) fn lookahead_batch(&self, batch: &SceneBatch<'_>) -> bool {
        batch.texts.iter().all(|text| self.is_lookahead(text))
    }

    pub(super) fn labels(&self, batch: &SceneBatch<'_>) -> bool {
        batch.texts.iter().any(|text| self.labels.contains(text))
    }

    pub(super) fn run<'scene>(&self, input: BatchInput<'_, 'scene>) -> BatchPlan<'scene> {
        let BatchInput {
            game,
            scenes,
            pending,
            stale,
            ordinary,
            lookahead_files,
            characters,
            glossary,
            play_order,
            title,
            limits,
            with_context,
        } = input;
        if game.engine == crate::engine::EngineKind::Unity {
            // Unity already ordered its candidates by source priority and
            // file position. The map and name ranking below is for RPG Maker.
            return BatchPlan {
                batches: make_batches(pending, limits.0, limits.1)
                    .into_iter()
                    .map(|texts| SceneBatch::unlocated(texts, None, false))
                    .collect(),
                lookahead_total: 0,
                joined: None,
            };
        }
        let priority = self.priority;
        let labels = |batch: &SceneBatch<'_>| self.labels(batch);
        // Plugin text has no scene: it is asked in plain batches after the
        // data, unless the screen queue already asked for a line.
        let (lookahead_pending, scene_pending): (Vec<String>, Vec<String>) = pending
            [usize::from(title.is_some())..]
            .iter()
            .cloned()
            .partition(|text| self.is_lookahead(text));
        let mut batches = scene_batches(
            scenes,
            &scene_pending,
            stale,
            ordinary,
            priority,
            limits,
            with_context,
        );
        let lookahead_total = lookahead_pending.len();
        // One run of batches per file the code ties its text to, so play order
        // and map entry can move them like data batches.
        let mut groups: Vec<(Option<&str>, Vec<String>)> = Vec::new();
        for text in lookahead_pending {
            let file = lookahead_files.get(&text).map(String::as_str);
            match groups.iter_mut().find(|(known, _)| *known == file) {
                Some((_, texts)) => texts.push(text),
                None => groups.push((file, vec![text])),
            }
        }
        for (file, texts) in groups {
            batches.extend(
                make_batches(&texts, limits.0, limits.1)
                    .into_iter()
                    .map(|texts| SceneBatch::unlocated(texts, file, false)),
            );
        }
        // Offer standalone labels before dialogue whose prompt can use them, then
        // queued and name batches as before; rough play order breaks the ties so a
        // player can start early. Only the order changes, never a batch's content.
        let _ = game;
        batches.sort_by_key(|batch| {
            (
                !labels(batch),
                !batch.priority,
                !batch.names,
                self.lookahead_batch(batch),
                play_order.map(|order| batch.file().map_or((u8::MAX, 0), |file| order.rank(file))),
            )
        });
        let pieces = batches.len();
        let mut batches = fill_batches(
            batches,
            limits,
            |batch| {
                (
                    labels(batch),
                    batch.priority,
                    batch.names,
                    self.lookahead_batch(batch),
                    batch.group.map(join_group),
                    // A batch of only control codes is answered without a call;
                    // joined to text it would be sent.
                    batch
                        .texts
                        .iter()
                        .all(|text| crate::codes::display_text(text).trim().is_empty()),
                )
            },
            |batch, idx| {
                BatchDependencies::line_reads(batch, idx, characters, glossary)
                    .into_iter()
                    .map(str::to_owned)
                    .collect()
            },
        );
        let joined = (batches.len() < pieces).then_some((pieces, batches.len()));
        if let Some(title) = title {
            let line = scenes
                .iter()
                .enumerate()
                .flat_map(|(index, scene)| scene.lines.iter().map(move |line| (index, line)))
                .find(|(_, line)| line.source == title && !line.name);
            batches.insert(
                0,
                SceneBatch {
                    texts: vec![title.to_owned()],
                    lines: vec![line.map(|(_, line)| line)],
                    local: vec![false],
                    contexts: Vec::new(),
                    priority: true,
                    names: false,
                    group: None,
                    files: vec![line.map(|(_, line)| line.file.as_str())],
                    scenes: vec![line.map(|(index, _)| index)],
                },
            );
        }
        BatchPlan {
            batches,
            lookahead_total,
            joined,
        }
    }
}

/// The game title as the Library shows it, if it is worth asking for: empty
/// titles, titles made only of codes, and the folder name detection falls
/// back to when a game names no title are skipped.
pub(super) fn askable_title(g: &Game) -> Option<&str> {
    let title = g.title.trim();
    (g.engine != crate::engine::EngineKind::Unity
        && !title.is_empty()
        && g.title != super::folder_name(g)
        && !crate::codes::text_key_only(title)
        && crate::rpgmaker::has_letter(&crate::codes::display_text(title)))
    .then_some(g.title.as_str())
}

pub(super) struct CachePlan<'a> {
    pub stale: HashSet<&'a str>,
    pub stale_sources: HashSet<&'a str>,
    pub location_flags: HashMap<&'a str, (bool, bool)>,
    pub flags: Vec<(bool, bool)>,
}

impl<'a> CachePlan<'a> {
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn read_with_threads(
        cache: &TranslationCache,
        ex: &'a Extraction<'_>,
        unique: &[&String],
        scenes: &'a [Scene],
        characters: &characters::Index,
        display_only: &BTreeSet<String>,
        resume: Option<&Resume>,
        only: Option<&HashSet<String>>,
        threads: usize,
    ) -> Self {
        Self::read_with_options(
            cache,
            ex,
            unique,
            scenes,
            characters,
            display_only,
            resume,
            only,
            threads,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn read_with_options(
        cache: &TranslationCache,
        ex: &'a Extraction<'_>,
        unique: &[&String],
        scenes: &'a [Scene],
        characters: &characters::Index,
        display_only: &BTreeSet<String>,
        resume: Option<&Resume>,
        only: Option<&HashSet<String>>,
        threads: usize,
        precomputed_locations: Option<HashMap<&'a str, (bool, bool)>>,
    ) -> Self {
        let workers = threads.clamp(1, 16);
        let initial_keep_terms = characters.kept_names();
        let mut first_speakers = HashMap::new();
        let candidates: Vec<(&'a Line, bool)> = scenes
            .iter()
            .flat_map(|scene| &scene.lines)
            .filter_map(|line| {
                if only.is_some_and(|wanted| !wanted.contains(line.source.as_str())) {
                    return None;
                }
                let speaker = line
                    .speaker
                    .as_ref()
                    .and_then(|speaker| speaker.name.as_deref());
                let different_speaker = !line.name
                    && speaker.is_some_and(|name| {
                        *first_speakers.entry(line.source.as_str()).or_insert(name) != name
                    });
                if resume.is_some_and(|resume| {
                    resume
                        .scenes
                        .get(&line.key)
                        .is_none_or(|source| source != &line.source)
                }) {
                    return None;
                }
                Some((line, different_speaker))
            })
            .collect();

        let stale: HashSet<&'a str> = if workers <= 1 || candidates.len() < 512 {
            candidates
                .iter()
                .filter(|&&(line, different_speaker)| {
                    needs_character_refresh(
                        cache,
                        line,
                        characters.changed(&line.key),
                        different_speaker,
                        &initial_keep_terms,
                    )
                })
                .map(|&(line, _)| line.key.as_str())
                .collect()
        } else {
            let chunk_size = candidates.len().div_ceil(workers);
            let chunks: Vec<Vec<&'a str>> = std::thread::scope(|scope| {
                let handles: Vec<_> = candidates
                    .chunks(chunk_size)
                    .map(|chunk| {
                        let terms = &initial_keep_terms;
                        scope.spawn(move || {
                            chunk
                                .iter()
                                .filter(|&&(line, different_speaker)| {
                                    needs_character_refresh(
                                        cache,
                                        line,
                                        characters.changed(&line.key),
                                        different_speaker,
                                        terms,
                                    )
                                })
                                .map(|&(line, _)| line.key.as_str())
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("cache plan stale worker"))
                    .collect()
            });
            chunks.into_iter().flatten().collect()
        };
        let stale_sources: HashSet<_> = scenes
            .iter()
            .flat_map(|scene| &scene.lines)
            .filter(|line| stale.contains(line.key.as_str()))
            .map(|line| line.source.as_str())
            .collect();

        let pair = cache.pair_label();
        let location_flags = precomputed_locations.unwrap_or_else(|| {
            super::verify::assess_locations_for_with_threads(
                cache,
                ex,
                &initial_keep_terms,
                only,
                workers,
            )
        });
        let eval_flag = |s: &String| -> ((bool, bool), Option<bool>) {
            if only.is_some_and(|wanted| !wanted.contains(s.as_str())) {
                return ((false, false), None);
            }
            let flags = if ex.name_box_names.contains(s.as_str())
                && characters
                    .explicit_name(s, cache)
                    .is_some_and(crate::engine::mvmz::text_codes::is_name_box_label)
            {
                (true, true)
            } else {
                assess_source(cache, &location_flags, s, display_only.contains(s.as_str()))
            };
            let hit = cache.get_with_meta(s).is_some() || flags.0;
            (flags, Some(hit))
        };
        let (flags, hits, misses) = if workers <= 1 || unique.len() < 512 {
            let mut flags = Vec::with_capacity(unique.len());
            let mut hits = 0usize;
            let mut misses = 0usize;
            for s in unique {
                let (f, hit) = eval_flag(s);
                flags.push(f);
                match hit {
                    Some(true) => hits += 1,
                    Some(false) => misses += 1,
                    None => {}
                }
            }
            (flags, hits, misses)
        } else {
            let chunk_size = unique.len().div_ceil(workers);
            let eval_ref = &eval_flag;
            let parts: Vec<_> = std::thread::scope(|scope| {
                let handles: Vec<_> = unique
                    .chunks(chunk_size)
                    .map(|chunk| {
                        scope.spawn(move || {
                            let mut out = Vec::with_capacity(chunk.len());
                            let mut h = 0usize;
                            let mut m = 0usize;
                            for s in chunk {
                                let (f, hit) = eval_ref(s);
                                out.push(f);
                                match hit {
                                    Some(true) => h += 1,
                                    Some(false) => m += 1,
                                    None => {}
                                }
                            }
                            (out, h, m)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("cache plan flags worker"))
                    .collect()
            });
            let mut flags = Vec::with_capacity(unique.len());
            let mut hits = 0usize;
            let mut misses = 0usize;
            for (part, h, m) in parts {
                flags.extend(part);
                hits += h;
                misses += m;
            }
            (flags, hits, misses)
        };
        for _ in 0..hits {
            telemetry::cache_hit(&pair);
        }
        for _ in 0..misses {
            telemetry::cache_miss(&pair);
        }
        Self {
            stale,
            stale_sources,
            location_flags,
            flags,
        }
    }
}

pub(super) struct Priority<'a> {
    pub sources: HashSet<&'a str>,
    pub resolved: BTreeSet<String>,
    pub runtime_pending: BTreeSet<String>,
}

impl<'a> Priority<'a> {
    pub(super) fn from_queue(
        unique: &[&'a String],
        flags: &[(bool, bool)],
        runtime: &BTreeSet<String>,
        queued: &BTreeSet<String>,
        replayed_draws: bool,
        only: Option<&HashSet<String>>,
    ) -> Self {
        let mut resolved = if replayed_draws && only.is_none() {
            queued.clone()
        } else {
            BTreeSet::new()
        };
        let mut runtime_pending = BTreeSet::new();
        let mut priority = HashSet::new();
        for (text, &(usable, reviewed)) in unique.iter().zip(flags) {
            if only.is_some_and(|wanted| !wanted.contains(text.as_str())) {
                continue;
            }
            let runtime_only = runtime.contains(text.as_str());
            if !runtime_only && queued.is_empty() {
                continue;
            }
            let key = crate::rpgmaker::text_key(text);
            if usable || reviewed {
                if queued.contains(&key) {
                    resolved.insert(key);
                }
            } else if queued.contains(&key) || runtime_only {
                resolved.remove(&key);
                priority.insert(text.as_str());
                if runtime_only {
                    runtime_pending.insert(key);
                }
            }
        }
        Self {
            sources: priority,
            resolved,
            runtime_pending,
        }
    }
}

pub(super) struct Selection<'a, 'src> {
    pub scope: Scope<'a>,
    pub unique: &'a [&'src String],
    pub usable_flags: &'a [bool],
    pub reviewed_flags: &'a [bool],
    pub stale_sources: &'a HashSet<&'src str>,
    pub priority: &'a HashSet<&'src str>,
    pub resume: Option<&'a Resume>,
}

pub(super) struct Selected<'a> {
    pub pending: Vec<String>,
    pub title: Option<String>,
    pub ordinary: HashSet<&'a str>,
    pub re_ask: usize,
    pub left_alone: usize,
}

impl<'a, 'src> Selection<'a, 'src> {
    pub(super) fn run(&self, title: Option<&str>, cache: &TranslationCache) -> Selected<'src> {
        let Self {
            scope,
            unique,
            usable_flags,
            reviewed_flags,
            stale_sources,
            priority,
            resume,
        } = *self;
        let only = scope.selected();
        let again = scope.again();
        let mut chosen = select_pending(usable_flags, reviewed_flags, again);
        if let Some(resume) = resume {
            // A scene override can still be pending after the shared answer
            // for identical text has finished on the old model.
            chosen.retain(|i| resume.shared.contains(unique[*i].as_str()));
        }
        let ordinary: HashSet<_> = chosen.iter().map(|i| unique[*i].as_str()).collect();
        chosen.extend(unique.iter().enumerate().filter_map(|(i, text)| {
            (stale_sources.contains(text.as_str()) && !reviewed_flags[i]).then_some(i)
        }));
        chosen.sort_unstable();
        chosen.dedup();
        if let Some(only) = only {
            // Auto fix asks only lines that still have no usable answer. Stale
            // character lines and the screen queue wait for the next normal run.
            chosen.retain(|i| {
                !usable_flags[*i] && !reviewed_flags[*i] && only.contains(unique[*i].as_str())
            });
        }
        let mut pending: Vec<String> = chosen.iter().map(|i| unique[*i].clone()).collect();
        pending.sort_by_key(|text| !priority.contains(text.as_str()));
        // The game title is the first request of a run, so the
        // Library can show it while the rest is translated. It goes through the
        // same checks and is cached like any line. A title that is not extracted
        // (a `package.json` title) is asked only while it has no usable answer.
        let mut title = title
            .filter(|title| resume.is_none_or(|resume| resume.shared.contains(*title)))
            .and_then(|title| {
                if let Some(at) = pending.iter().position(|text| text == title) {
                    let text = pending.remove(at);
                    pending.insert(0, text);
                    return Some(title.to_owned());
                }
                let extra = !again
                    && only.is_none()
                    && !unique.iter().any(|text| text.as_str() == title)
                    && !assess(cache.get_with_meta(title), title).0;
                extra.then(|| {
                    pending.insert(0, title.to_owned());
                    title.to_owned()
                })
            });
        // The again numbers are read off the flags, before `limit` trims the run:
        // they describe what the cache holds, and a trial run must not look like a
        // cache that is nearly empty.
        let re_ask = chosen
            .iter()
            .filter(|i| usable_flags[**i] && !reviewed_flags[**i])
            .count();
        let left_alone = usable_flags
            .iter()
            .zip(reviewed_flags.iter())
            .filter(|(_, r)| **r)
            .count();
        if let Scope::Translate { limit: Some(n), .. } = scope {
            pending.truncate(n);
        }
        if pending.first() != title.as_ref() {
            title = None;
        }
        Selected {
            pending,
            title,
            ordinary,
            re_ask,
            left_alone,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::tests::TestHome;

    #[test]
    fn live_selection_honors_cache_flags_and_resume() {
        let home = TestHome::new();
        let cache =
            TranslationCache::at(home.path().join("pair.json"), "Japanese", "English").unwrap();
        let sources = [
            "available",
            "reviewed",
            "already answered",
            "outside scope",
            "completed in prior round",
        ]
        .map(String::from);
        let unique: Vec<_> = sources.iter().collect();
        let offered = sources
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 3)
            .map(|(_, s)| s.clone())
            .collect();
        let resume = Resume {
            shared: sources[..4].iter().cloned().collect(),
            ..Resume::default()
        };
        let picked = Selection {
            scope: Scope::Live(&offered),
            unique: &unique,
            usable_flags: &[false, false, true, false, false],
            reviewed_flags: &[false, true, false, false, false],
            stale_sources: &HashSet::from(["already answered"]),
            priority: &HashSet::new(),
            resume: Some(&resume),
        }
        .run(Some("standalone title"), &cache);
        assert_eq!(picked.pending, ["available"]);
        assert_eq!(picked.title, None);
    }

    #[test]
    fn switching_with_a_pending_scene_does_not_reask_its_finished_shared_answer() {
        let home = TestHome::new();
        let mut cache =
            TranslationCache::at(home.path().join("pair.json"), "Japanese", "English").unwrap();
        let source = "見つけた。".to_owned();
        cache.put(&source, "I found it.");
        let line = |key: &str| Line {
            source: source.clone(),
            file: "Map001.json".into(),
            path: Vec::new(),
            offset: None,
            key: key.into(),
            command: None,
            speaker: None,
            name: false,
            page: None,
        };
        let scenes = [Scene {
            kind: "Conversation".into(),
            context: Default::default(),
            lines: vec![line("shared"), line("scene")],
        }];
        let unique = [&source];
        let stale = HashSet::from(["scene"]);
        let priority = HashSet::new();
        let scope = Scope::Translate {
            again: true,
            limit: None,
        };
        let selection = Selection {
            scope,
            unique: &unique,
            usable_flags: &[true],
            reviewed_flags: &[false],
            stale_sources: &HashSet::from([source.as_str()]),
            priority: &priority,
            resume: None,
        };
        let requests = |picked: &Selected<'_>| {
            scene_batches(
                &scenes,
                &picked.pending,
                &stale,
                &picked.ordinary,
                &priority,
                (1, 100),
                false,
            )
        };
        let initial = requests(&selection.run(None, &cache));
        assert_eq!(initial.len(), 2);
        assert_eq!(initial[0].local, [false]);
        assert_eq!(initial[1].local, [true]);
        let resume = Resume::for_batches(initial[1..].iter());
        assert_eq!(resume.scenes["scene"], source);
        let selected_again = Selection {
            resume: Some(&resume),
            ..selection
        }
        .run(None, &cache);
        let resumed = requests(&selected_again);
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].lines[0].unwrap().key, "scene");
        assert_eq!(resumed[0].local, [true]);
    }

    #[test]
    fn aho_corasick_matches_naive_contains_on_2000_terms_by_5000_lines() {
        let mut terms: Vec<String> = vec![
            "魔".into(),
            "魔剣".into(),
            "魔剣士".into(),
            "剣".into(),
            "剣士".into(),
            "fire".into(),
            "ball".into(),
            "fireball".into(),
            "sword".into(),
            "longsword".into(),
            "blade".into(),
            "starblade".into(),
        ];
        while terms.len() < 2_000 {
            let i = terms.len();
            if i.is_multiple_of(5) {
                terms.push(format!("属性{i}"));
            } else if i % 5 == 1 {
                terms.push(format!("属性{}の指輪", i - 1));
            } else {
                terms.push(format!("用語_{i:04}"));
            }
        }
        let lines: Vec<String> = (0..5_000)
            .map(|i| match i % 6 {
                // Exact match with a term must be excluded (source != term).
                0 => terms[i % terms.len()].clone(),
                1 => format!(
                    "伝説の魔剣士が{}とfireballを放った。",
                    terms[i % terms.len()]
                ),
                2 => format!(
                    "longsword and starblade plus {} and {}",
                    terms[(i * 7) % terms.len()],
                    terms[(i * 13) % terms.len()]
                ),
                3 => format!("装備：属性{}の指輪を装備した。", ((i % 390) * 5) + 15),
                4 => "ここは用語を含まない普通のセリフです。".into(),
                _ => format!(
                    "{}を使う前に{}を確認しよう。",
                    terms[(i * 3) % terms.len()],
                    terms[(i * 11) % terms.len()]
                ),
            })
            .collect();

        let matcher = GlossaryMatcher::new(&terms);
        for (idx, line) in lines.iter().enumerate() {
            let expected: Vec<&str> = terms
                .iter()
                .filter(|term| line != *term && line.contains(term.as_str()))
                .map(String::as_str)
                .collect();
            let actual = matcher.match_line(line);
            assert_eq!(actual, expected, "mismatch on line {idx}: {line}");
        }
    }
}
