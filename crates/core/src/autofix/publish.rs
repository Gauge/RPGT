//! Turn cache answers for queued sightings into live rows.

use super::{
    plan::{Kind, Planner},
    resolve, BatchResult, Item,
};
use crate::cache::TranslationCache;
use crate::config::Settings;
use crate::detect::Game;
use crate::engine::mvmz::textfit;
use crate::extract::Extraction;
use crate::pipeline::{
    publish::{Live, LivePublished},
    Ctl,
};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};

/// Why an answered line is not counted as fixed.
const NO_LIVE_ROW: &str = "no_live_row";
const NO_LIVE_TABLE: &str = "no_live_table";
/// The answer keeps the original on purpose (a name the glossary keeps).
const KEPT_ORIGINAL: &str = "kept_original";
/// A line handed to the translation run that it did not send. Never
/// expected: the planner and the pipeline select the same lines.
const NOT_SENT: &str = "not_sent";

#[cfg(test)]
thread_local! {
    static FINAL_LIVE_WRITES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn final_live_writes() -> usize {
    FINAL_LIVE_WRITES.with(std::cell::Cell::get)
}

pub(crate) struct Fixes<'a> {
    pub game: &'a Game,
    pub cfg: &'a Settings,
    pub ctl: &'a Ctl,
    pub extraction: &'a Extraction<'a>,
    pub planner: &'a Planner<'a>,
}

impl Fixes<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run(
        &self,
        cache: &TranslationCache,
        locations: &HashMap<&str, (bool, bool)>,
        planned: &[(&Item, Kind, String)],
        live_from: Option<crate::game_store::LiveCursor>,
        live_published: &LivePublished,
        sent: &HashSet<String>,
        deferred: &HashSet<String>,
        result: &mut BatchResult,
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<()> {
        let Self {
            game,
            cfg,
            ctl,
            extraction,
            planner,
        } = *self;
        // Rows the translation run published already are not written twice.
        let mut written = live_from.map(|cursor| cursor.rows()).unwrap_or_default();
        written.extend(live_published.rows.iter().cloned());
        let mut rows = Vec::new();
        let mut unpublished_answered = BTreeSet::new();
        for (item, kind, line) in planned {
            if let Kind::Resolved { source, .. } = kind {
                result
                    .resolved_sources
                    .insert(item.text.clone(), source.clone());
            }
            if planner.answered(kind, cache, locations) {
                let answer = cache
                    .get_with_meta(line)
                    .map(|(answer, _)| answer.to_owned())
                    .unwrap_or_default();
                let line_rows = rows_for(kind, &answer);
                let reason = if answer.trim() == line.trim() {
                    Some(KEPT_ORIGINAL)
                } else if line_rows.is_empty() {
                    Some(NO_LIVE_ROW)
                } else if ctl.live_copy.is_none() {
                    Some(NO_LIVE_TABLE)
                } else {
                    None
                };
                if let Some(reason) = reason {
                    *result.skipped.entry(reason.into()).or_default() += 1;
                    if reason != NO_LIVE_TABLE {
                        result.not_needed.push(item.text.clone());
                    }
                    continue;
                }
                for row in line_rows {
                    if written.insert(row.to_string()) {
                        rows.push(row);
                    }
                }
                if live_published
                    .sources
                    .get(line.as_str())
                    .map(String::as_str)
                    != Some(answer.as_str())
                {
                    unpublished_answered.insert(line.as_str());
                }
                result.fixed.push(item.text.clone());
            } else if sent.contains(line) {
                result.failed.push(item.text.clone());
            } else if deferred.contains(line) {
                result.deferred.push(item.text.clone());
            } else {
                *result.skipped.entry(NOT_SENT.into()).or_default() += 1;
            }
        }
        if let Some(copy) = &ctl.live_copy {
            let published = if unpublished_answered.is_empty() && rows.is_empty() {
                !live_published.paused
            } else {
                #[cfg(test)]
                FINAL_LIVE_WRITES.with(|count| count.set(count.get() + 1));
                Live {
                    game,
                    cfg,
                    copy,
                    extraction,
                }
                .run(cache, &unpublished_answered, &rows, log)?
            };
            if !published && !result.fixed.is_empty() {
                result
                    .skipped
                    .insert("live_updates_paused".into(), result.fixed.len());
                result.fixed.clear();
            }
        }
        Ok(())
    }
}

/// The live rows that show `answer` for a line on screen, or none when no
/// row can.
pub(crate) fn rows_for(kind: &Kind, answer: &str) -> Vec<Value> {
    match kind {
        Kind::Extracted(source) => textfit::live_rows(source, answer).collect(),
        Kind::Resolved { source, drawn } => {
            let mut rows: Vec<Value> = textfit::live_rows(source, answer).collect();
            // A line whose codes only colour it draws as its plain text,
            // which a draw-time row keys on.
            if resolve::formatting_only(source) {
                let shown = resolve::shown(drawn);
                let answer = resolve::shown(answer);
                if shown != answer {
                    rows.extend(textfit::live_rows(&shown, &answer));
                }
            }
            rows
        }
        Kind::Runtime(source) => textfit::runtime_rows(source, answer),
        Kind::Skip(_) => Vec::new(),
    }
}
