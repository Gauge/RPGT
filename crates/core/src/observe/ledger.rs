//! Per-session string ledger, translation coverage measurement, and Auto fix
//! sighting collection.

use super::draw_runs::DrawRuns;
use super::history::{bounded_display, draw_texts, runtime_display, runtime_source_language};
use super::sightings::{
    activity_location, feed_strings, measured_strings, screen_rows, sighting_key, CoverageActivity,
    CoverageContext,
};
use super::{string_key, REPORT_PREFIX, REPORT_VERSION, STRINGS_VERSION};
use crate::activity::{self, ActivityKind, Disposition, GameplayEvent};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::atomic::Ordering;

/// What the observer learned about one distinct string.
#[derive(Clone, Debug)]
pub struct Record {
    pub kind: String,
    pub whence: String,
    pub file_hint: Option<String>,
    pub seen: u64,
    pub first_playtime: u64,
    pub last_playtime: u64,
    last_frame: u64,
    /// Language evidence marks the text as untranslated or partial.
    pub untranslated: bool,
    pub judged: bool,
    pub(super) queue_key: Option<String>,
    pub(super) diagnostic: bool,
    provisional: bool,
}

/// Every distinct string the game has shown, kept for the whole session.
///
/// The feed is a timeline; this is the answer to "what still needs fixing", and
/// the reason it exists at all is transitory text. A battle-log line that
/// scrolled past in one second stays here with the event that produced it,
/// whether or not anyone was watching the console when it appeared.
#[derive(Debug)]
pub struct Ledger {
    order: Vec<String>,
    pub(super) entries: BTreeMap<String, Record>,
    src_lang: String,
    tgt_lang: String,
    pub(super) dirty: bool,
    identities: BTreeMap<String, String>,
    checked_draws: HashSet<String>,
    pub(super) runtime_queue: BTreeSet<String>,
    pub(super) superseded_draws: BTreeSet<String>,
    draw_runs: DrawRuns,
    /// Untranslated sightings for Auto fix, while it is on.
    pub(super) fixes: Option<Vec<FixSighting>>,
    /// Untranslated runtime text Auto fix did not take, by window class and
    /// reason, while it is on. Counts only, for `autofix-explain`.
    pub(super) fix_drops: BTreeMap<(String, &'static str), usize>,
    /// Content digest of the last written screen snapshot (without `tick`,
    /// `ts`, `playtime`, `drawn`, `lines`) and its last non-empty `drawn`/`lines`
    /// digest, used by `Collector::record` to skip pure liveness beats.
    pub(super) last_screen: Option<[u8; 32]>,
    pub(super) last_drawn: Option<[u8; 32]>,
}

/// One untranslated sighting Auto fix can act on: an extracted line shown
/// without its translation, or source-language text drawn that matches no
/// extracted line (runtime-only).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FixSighting {
    /// The extracted source, or the drawn text when runtime-only.
    pub text: String,
    /// The drawn text, when it differs from its extracted source.
    pub drawn: Option<String>,
    pub runtime_only: bool,
    /// The plugin file that drew it, when the monitor could tell.
    pub plugin: Option<String>,
    pub scene: Option<String>,
    pub map: Option<usize>,
    /// The window or draw call, for the issue log.
    pub whence: String,
    /// The name a visible name box shows, for a message's speaker.
    pub speaker: Option<String>,
}

/// The text of a visible name box in a snapshot: the speaker of the message
/// on screen. Only a window whose class names a name box counts.
pub(super) fn name_box(body: &Value) -> Option<String> {
    let name_box = |class: &str| {
        let class = class.to_ascii_lowercase();
        ["namebox", "namewindow", "nameplate"]
            .iter()
            .any(|part| class.contains(part))
    };
    body["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|window| window["w"].as_str().is_some_and(name_box))
        .filter_map(|window| window["text"].as_str())
        .chain(
            screen_rows(body)
                .filter(|row| row["cls"].as_str().is_some_and(name_box))
                .filter_map(|row| row["t"].as_str()),
        )
        .map(str::trim)
        .find(|text| !text.is_empty() && !text.contains('\n'))
        .map(str::to_owned)
}

pub(super) fn snapshot_place(body: &Value) -> (Option<String>, Option<usize>) {
    (
        body["scene"].as_str().map(str::to_owned),
        body["mapId"]
            .as_u64()
            .and_then(|id| usize::try_from(id).ok())
            .filter(|id| *id > 0),
    )
}

/// The window class in a sighting's `whence`: a class name is code, not game
/// text; anything else is counted as `other`.
pub(crate) fn window_class(whence: &str) -> String {
    let owner = whence.split(" at ").next().unwrap_or_default();
    let identifier = owner
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
    let class = identifier
        && ["Window_", "Scene_", "Sprite_"]
            .iter()
            .any(|prefix| owner.starts_with(prefix));
    if class || matches!(owner, "drawn" | "battle log" | "menu" | "Bitmap") {
        owner.to_owned()
    } else {
        "other".to_owned()
    }
}

/// The window class that drew a text, when the snapshot names one.
/// A draw that no visible row matches (a line assembled from its glyphs, a
/// step of a growing line) is attributed to the window that owns its bitmap.
pub(super) fn draw_class(body: &Value, text: &str) -> Option<String> {
    screen_rows(body)
        .filter(|row| row["t"].as_str() == Some(text))
        .find_map(|row| row["cls"].as_str())
        .or_else(|| {
            ["lines", "drawn"]
                .iter()
                .flat_map(|field| body[*field].as_array().into_iter().flatten())
                .filter(|row| row["t"].as_str() == Some(text))
                .filter_map(|row| row["w"].as_str())
                .find(|owner| *owner != "Bitmap")
        })
        .map(str::to_owned)
}

/// The plugin the monitor attributed a drawn text to.
pub(super) fn draw_plugin(body: &Value, text: &str) -> Option<String> {
    ["visible", "drawn", "lines"]
        .iter()
        .flat_map(|field| body[*field].as_array().into_iter().flatten())
        .filter(|row| row["t"].as_str() == Some(text))
        .find_map(|row| row["plugin"].as_str())
        .map(str::to_owned)
}

impl Ledger {
    pub(super) fn take_fixes(&mut self) -> Vec<FixSighting> {
        self.fixes.as_mut().map(std::mem::take).unwrap_or_default()
    }

    pub fn new(src: &str, tgt: &str) -> Self {
        Self {
            order: Vec::new(),
            entries: BTreeMap::new(),
            src_lang: src.to_string(),
            tgt_lang: tgt.to_string(),
            dirty: false,
            identities: BTreeMap::new(),
            checked_draws: HashSet::new(),
            runtime_queue: BTreeSet::new(),
            superseded_draws: BTreeSet::new(),
            draw_runs: DrawRuns::default(),
            fixes: None,
            fix_drops: BTreeMap::new(),
            last_screen: None,
            last_drawn: None,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn judged_count(&self) -> usize {
        self.entries.values().filter(|r| r.judged).count()
    }

    pub fn untranslated_count(&self) -> usize {
        self.entries.values().filter(|r| r.untranslated).count()
    }

    /// The strings the game showed most recently, newest first, for the handful
    /// of rows a live panel has room for. The ledger keeps everything; this is
    /// only the part a person can read while the game is running.
    pub fn recent(&self, n: usize) -> Vec<(&str, &Record)> {
        let mut all: Vec<(&String, &Record)> = self.entries.iter().collect();
        all.sort_by(|a, b| {
            b.1.last_frame
                .cmp(&a.1.last_frame)
                .then_with(|| a.0.cmp(b.0))
        });
        all.into_iter()
            .take(n)
            .map(|(k, r)| (k.as_str(), r))
            .collect()
    }

    /// Is this worth a reader's attention? Control codes are masked first, so a
    /// line that is only `\C[3]` or an icon name, a damage number or a heart
    /// glyph cannot fill the report that a human has to scan.
    fn worth_reading(masked: &str) -> bool {
        crate::rpgmaker::is_translatable(masked)
    }

    /// How one string is shown to a human, in the console and in the report.
    pub fn line(
        text: &str,
        kind: &str,
        whence: &str,
        hint: Option<&str>,
        untranslated: bool,
    ) -> String {
        let flat: String = text
            .chars()
            .take(120)
            .collect::<String>()
            .replace('\n', " / ");
        let mark = if untranslated {
            "  ← still source language"
        } else {
            ""
        };
        let mut out = format!("[{kind}] {flat}{mark}");
        if !whence.is_empty() {
            out.push_str(&format!("\n    {whence}"));
        }
        if let Some(h) = hint {
            out.push_str(&format!("\n    {h}"));
        }
        out
    }

    /// Add every string in one snapshot; return one line per string never seen
    /// before, which is what makes a flash of text impossible to miss.
    pub fn note(&mut self, body: &Value) -> Vec<String> {
        self.note_with_activity(body, None)
    }

    pub(super) fn note_with_activity(
        &mut self,
        body: &Value,
        coverage: Option<&CoverageActivity>,
    ) -> Vec<String> {
        let mut snapshot = body.clone();
        for prefix in self.draw_runs.normalize(&mut snapshot) {
            let identity = sighting_key(&prefix);
            let key = string_key(&prefix);
            if self
                .entries
                .get(self.identities.get(&identity).unwrap_or(&prefix))
                .is_some_and(|rec| rec.kind != "drawn" && !rec.provisional)
            {
                continue;
            }
            self.checked_draws.remove(&prefix);
            self.runtime_queue.remove(&key);
            self.superseded_draws.insert(key);
            if let Some(text) = self.identities.get(&identity) {
                if self
                    .entries
                    .get(text)
                    .is_some_and(|rec| rec.kind == "drawn" || rec.provisional)
                {
                    self.entries.remove(text);
                    self.order.retain(|entry| entry != text);
                    self.identities.remove(&identity);
                }
            }
            self.dirty = true;
        }
        let body = &snapshot;
        let playtime = body.get("playtime").and_then(|p| p.as_u64()).unwrap_or(0);
        let mut fresh = Vec::new();
        let sightings = if let Some(coverage) = coverage {
            self.queue_draws(body, &coverage.context);
            measured_strings(body)
        } else if body["rendered_windows"] == true {
            measured_strings(body)
        } else {
            feed_strings(body)
        };
        for s in sightings {
            let text = s.text.trim().to_string();
            if text.is_empty() || crate::codes::text_key_only(&text) {
                continue;
            }
            if coverage.is_none() && !Self::worth_reading(&crate::codes::mask_codes(&text).0) {
                continue;
            }
            let provisional = s.kind == "window" && s.whence == "menu" && s.file_hint.is_none();
            let context = coverage.map(|coverage| &coverage.context);
            let identity = if context.is_some() {
                sighting_key(&text)
            } else {
                text.clone()
            };
            let source =
                context.and_then(|context| context.source_for(&text, s.file_hint.as_deref()));
            let previous = self
                .identities
                .entry(identity.clone())
                .or_insert_with(|| text.clone());
            match self.entries.get_mut(previous) {
                Some(rec) => {
                    rec.seen += 1;
                    rec.provisional &= provisional;
                    rec.last_playtime = playtime;
                    rec.last_frame = self.draw_runs.frame;
                    // A better-attributed sighting wins: "drawn by a bitmap" is
                    // strictly less useful than "common event 1, command 1".
                    if (rec.whence.is_empty() && !s.whence.is_empty())
                        || (rec.file_hint.is_none() && s.file_hint.is_some())
                    {
                        self.dirty = true;
                        rec.whence = s.whence;
                    }
                    if rec.file_hint.is_none() {
                        rec.file_hint = s.file_hint;
                    }
                    if rec.diagnostic && source.is_some() {
                        rec.diagnostic = false;
                        rec.queue_key = source
                            .filter(|source| {
                                context.is_some_and(|context| context.pending.contains(*source))
                            })
                            .map(string_key);
                        self.dirty = true;
                    }
                    if rec.file_hint.is_some() || (rec.kind == "drawn" && s.kind != "drawn") {
                        rec.kind = s.kind;
                    }
                }
                None => {
                    let verdict =
                        if context.is_some_and(|context| context.answers.contains(&identity)) {
                            "complete"
                        } else if context
                            .is_some_and(|context| context.partial_answers.contains_key(&identity))
                        {
                            "partial"
                        } else {
                            crate::scriptcheck::observed_completeness(
                                &text,
                                &self.src_lang,
                                &self.tgt_lang,
                            )
                        };
                    let untranslated = matches!(verdict, "untranslated" | "partial");
                    let queue_key = source
                        .filter(|source| {
                            verdict != "complete"
                                && context.is_some_and(|context| context.pending.contains(*source))
                        })
                        .map(string_key);
                    let diagnostic = untranslated && source.is_none();
                    // Auto fix takes every extracted line drawn untranslated:
                    // one with no answer is asked, one answered gets its
                    // live row.
                    if let (Some(fixes), Some(source)) = (
                        &mut self.fixes,
                        source.filter(|_| queue_key.is_some() || untranslated),
                    ) {
                        let (scene, map) = snapshot_place(body);
                        fixes.push(FixSighting {
                            text: source.to_owned(),
                            drawn: (source != text).then(|| text.clone()),
                            runtime_only: false,
                            plugin: None,
                            scene,
                            map,
                            whence: s.whence.clone(),
                            speaker: name_box(body),
                        });
                    }
                    if diagnostic {
                        if let Some(context) = context {
                            self.queue_runtime_line(body, &text, &s.whence, context);
                        }
                    }
                    if let Some(coverage) = coverage.filter(|coverage| {
                        (diagnostic || queue_key.is_some())
                            && coverage.active.load(Ordering::Relaxed)
                    }) {
                        let disposition = if queue_key.is_some()
                            || self.runtime_queue.contains(&string_key(&text))
                        {
                            Disposition::NextTranslate
                        } else {
                            Disposition::CoverageReport
                        };
                        activity::emit(Some(&coverage.game), || {
                            ActivityKind::Gameplay(GameplayEvent::Untranslated {
                                text: text.clone(),
                                location: activity_location(&s),
                                disposition,
                            })
                        });
                    }
                    fresh.push(Ledger::line(
                        &text,
                        &s.kind,
                        &s.whence,
                        s.file_hint.as_deref(),
                        untranslated,
                    ));
                    self.entries.insert(
                        text.clone(),
                        Record {
                            kind: s.kind,
                            whence: s.whence,
                            file_hint: s.file_hint,
                            seen: 1,
                            first_playtime: playtime,
                            last_playtime: playtime,
                            last_frame: self.draw_runs.frame,
                            untranslated,
                            judged: verdict != "unknown",
                            queue_key,
                            diagnostic,
                            provisional,
                        },
                    );
                    self.order.push(text);
                }
            }
        }
        fresh
    }
}

impl Ledger {
    /// Untranslated window text that matches no extracted line: the text a
    /// plugin assembles (a log entry, a custom list) is a runtime-only line
    /// too, the same as a drawn one.
    fn queue_runtime_line(
        &mut self,
        body: &Value,
        text: &str,
        whence: &str,
        context: &CoverageContext,
    ) {
        let shown = crate::engine::mvmz::resolve::shown(text);
        if !self.checked_draws.insert(shown.clone()) {
            return;
        }
        let dropped = if !context.backstop_enabled {
            Some("backstop_off")
        } else if !bounded_display(&shown) {
            Some("too_long_or_no_letters")
        } else if !crate::engine::mvmz::textfit::plain_display(&shown) {
            Some("codes_in_text")
        } else if context.extracted.contains(&shown) {
            Some("extracted_line")
        } else if context.answers.contains(&sighting_key(&shown)) {
            Some("answered")
        } else if !runtime_source_language(&shown, &self.src_lang, &self.tgt_lang) {
            Some("language_unsure")
        } else {
            None
        };
        if let Some(reason) = dropped {
            if self.fixes.is_some() {
                *self
                    .fix_drops
                    .entry((window_class(whence), reason))
                    .or_default() += 1;
            }
            return;
        }
        let (usable, reviewed) = crate::engine::mvmz::textfit::assess_runtime(
            context
                .cache
                .as_ref()
                .and_then(|cache| cache.get_with_meta(&shown)),
            &shown,
        );
        if !usable && !reviewed {
            self.runtime_queue.insert(string_key(&shown));
            self.dirty = true;
        }
        if let Some(fixes) = &mut self.fixes {
            let (scene, map) = snapshot_place(body);
            fixes.push(FixSighting {
                plugin: draw_plugin(body, text),
                text: shown,
                drawn: None,
                runtime_only: true,
                scene,
                map,
                whence: whence.to_owned(),
                speaker: name_box(body),
            });
        }
    }

    fn queue_draws(&mut self, body: &Value, context: &CoverageContext) {
        if !context.backstop_enabled {
            return;
        }
        for text in draw_texts(body) {
            if !runtime_display(&text)
                || !self.checked_draws.insert(text.clone())
                || context.extracted.contains(&text)
                // An extracted line drawn with its codes resolved is asked
                // as that line.
                || context.source_for(&text, None).is_some()
                || context.answers.contains(&sighting_key(&text))
                || !runtime_source_language(&text, &self.src_lang, &self.tgt_lang)
            {
                continue;
            }
            let (usable, reviewed) = crate::engine::mvmz::textfit::assess_runtime(
                context
                    .cache
                    .as_ref()
                    .and_then(|cache| cache.get_with_meta(&text)),
                &text,
            );
            if !usable && !reviewed {
                self.runtime_queue.insert(string_key(&text));
                self.dirty = true;
            }
            // Drawn in the source language with an answer: its live row is
            // missing, and Auto fix writes it.
            if let Some(fixes) = &mut self.fixes {
                let (scene, map) = snapshot_place(body);
                fixes.push(FixSighting {
                    plugin: draw_plugin(body, &text),
                    whence: draw_class(body, &text).unwrap_or_else(|| "drawn".into()),
                    text,
                    drawn: None,
                    runtime_only: true,
                    scene,
                    map,
                    speaker: name_box(body),
                });
            }
        }
    }

    pub(super) fn queued_changes(&self) -> BTreeSet<String> {
        self.entries
            .values()
            .filter_map(|record| record.queue_key.clone())
            .chain(self.runtime_queue.iter().cloned())
            .collect()
    }

    /// The whole session, one JSON object per line, for scripts and diffing.
    pub fn jsonl(&self) -> String {
        let mut out = String::new();
        for text in &self.order {
            let Some(r) = self.entries.get(text) else {
                continue;
            };
            let line = json!({
                "v": STRINGS_VERSION,
                "text": text,
                "kind": r.kind,
                "where": r.whence,
                "file": r.file_hint,
                "seen": r.seen,
                "first_playtime": r.first_playtime,
                "last_playtime": r.last_playtime,
                "untranslated": r.untranslated,
                "source_language": self.src_lang,
                "target_language": self.tgt_lang,
            });
            out.push_str(&line.to_string());
            out.push('\n');
        }
        out
    }

    /// The report a person reads: what the player is still shown in the source
    /// language, and where to go and change it. Newest first, because the line
    /// that started this session is the one they are looking for.
    pub fn report(&self) -> String {
        let mut out = format!(
            "{REPORT_PREFIX}{REPORT_VERSION}\n# Still in {} → {} for this game ({} of {} strings seen)\n",
            self.src_lang,
            self.tgt_lang,
            self.untranslated_count(),
            self.entries.len()
        );
        out.push_str("# Newest first. A [script] entry came from a Script event command.\n");
        let mut found = 0usize;
        for text in self.order.iter().rev() {
            let Some(r) = self.entries.get(text) else {
                continue;
            };
            if !r.untranslated {
                continue;
            }
            found += 1;
            out.push_str(&format!("\n[{kind}] {text}\n", kind = r.kind));
            out.push_str(&format!(
                "    seen {n}x · playtime {pt}s\n",
                n = r.seen,
                pt = r.last_playtime
            ));
            if !r.whence.is_empty() {
                out.push_str(&format!("    {w}\n", w = r.whence));
            }
            if let Some(h) = &r.file_hint {
                out.push_str(&format!("    {h}\n"));
            }
        }
        if found == 0 {
            out.push_str("\n(none judged untranslated)\n");
        }
        out
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Measurement {
    pub distinct: usize,
    pub judged: usize,
    pub untranslated: usize,
}

impl Measurement {
    pub fn percent(self) -> Option<String> {
        (self.judged > 0).then(|| {
            let translated = self.judged.saturating_sub(self.untranslated);
            // Truncate the displayed percentage so 98.99% cannot meet the 99% bar.
            let tenths = translated as u128 * 1_000 / self.judged as u128;
            format!("{}.{:01}%", tenths / 10, tenths % 10)
        })
    }

    pub fn summary(self) -> String {
        self.percent().map_or_else(
            || "On-screen coverage unavailable (no judged strings)".into(),
            |percent| {
                format!(
                    "{percent} of on-screen text translated ({} of {} judged)",
                    self.judged.saturating_sub(self.untranslated),
                    self.judged
                )
            },
        )
    }
}

impl Ledger {
    pub(crate) fn measurement(&self) -> Measurement {
        Measurement {
            distinct: self.len(),
            judged: self.judged_count(),
            untranslated: self.untranslated_count(),
        }
    }
}
