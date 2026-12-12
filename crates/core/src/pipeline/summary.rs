//! Translation run statistics, formatted run summaries, and post-dispatch
//! finalization (cache flush, profile persistence, and game-list recording).

use super::dispatch::DispatchOutcome;
use super::{assess_locations, note_game_checked, plan, publish, Ctl, SceneBatch};
use crate::activity::{self, ActivityKind, AppEvent, GameRef};
use crate::cache::TranslationCache;
use crate::detect::Game;
use crate::engine::EngineKind;
use crate::flow as language;
use crate::llm::Llm;
use crate::observe;
use crate::telemetry::{self, log_error, log_pipeline_event};
use serde_json::json;
use std::collections::{BTreeSet, HashSet};
use std::time::Instant;

/// Scan and lookahead results captured during Translate so the immediately
/// following Inject step reuses them instead of re-scanning the game.
pub(crate) struct ReusableScan {
    pub(crate) extraction: crate::extract::Extraction<'static>,
    pub(crate) lookahead_pair: Option<(String, String)>,
    pub(crate) lookahead: BTreeSet<String>,
}

#[derive(Default)]
pub struct Stats {
    pub positions: usize,
    pub unique: usize,
    pub cached_before: usize,
    pub pending: usize,
    pub translated: usize,
    pub passthrough: usize,
    pub failed: Vec<String>,
    pub refused: Vec<String>,
    pub partial: Vec<String>,
    pub source_lang: String,
    pub target_lang: String,
    /// Unity has too little text to translate before the game runs.
    pub translate_during_play: bool,
    pub summary: Option<TranslationSummary>,
    /// The lines a model switch stopped the run before asking, for the next
    /// model. `None` when the run was not switched.
    pub remaining: Option<Vec<String>>,
    /// Whether this run recorded (or knew it had already recorded) the game in
    /// the pair's game list.
    pub(crate) game_noted: bool,
    /// Sources and drawn rows already published live during this run.
    pub(crate) live_published: publish::LivePublished,
    /// Sources from batches not started because a newly seen screen line
    /// preempted a multi-wave Auto fix round.
    pub(crate) deferred: HashSet<String>,
    /// Prepared Unity shipped snapshot kept in memory for injection within the same run.
    pub(crate) unity_shipped: Option<std::sync::Arc<crate::engine::unity::shipped::Snapshot>>,
    /// Scan and lookahead artifacts for the immediately following inject.
    pub(crate) reusable: Option<ReusableScan>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TranslationSummary {
    pub lines: usize,
    pub failed: usize,
    pub refused: usize,
    pub partial: usize,
    pub seconds: f64,
    pub scan_seconds: f64,
    pub connect_seconds: f64,
    pub preflight_seconds: f64,
    pub injection_seconds: Option<f64>,
    pub calls: usize,
    pub preflight_calls: usize,
    pub prompt_tokens: u64,
    pub cached_prompt_tokens: u64,
    pub completion_tokens: u64,
    pub prompt_seconds: f64,
    pub completion_seconds: f64,
    pub http_retries: usize,
    pub numbered_retries: usize,
    pub tail_retries: usize,
    pub splits: usize,
    pub single_requests: usize,
    pub loop_guard_retries: usize,
    #[serde(default)]
    pub batch_cap_hits: usize,
    pub tokenizer_requests: usize,
    pub tokenizer_seconds: f64,
    #[serde(default = "one")]
    pub parallelism: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_memory_limit: Option<String>,
    #[serde(default)]
    pub first_reply_code_lines: usize,
    #[serde(default)]
    pub first_reply_code_ok: usize,
    /// Batch answers re-asked alone as a possible neighbour's translation.
    #[serde(default)]
    pub shift_reasks: usize,
    /// Of those, re-asks that gave a different answer.
    #[serde(default)]
    pub shift_reasks_changed: usize,
}

fn one() -> usize {
    1
}

impl std::fmt::Display for TranslationSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let lines_per_minute = self.lines as f64 * 60.0 / self.seconds.max(f64::EPSILON);
        let calls_per_line = self.calls as f64 / self.lines.max(1) as f64;
        let elapsed = if self.seconds >= 60.0 {
            let seconds = self.seconds.round() as u64;
            format!("{}m {}s", seconds / 60, seconds % 60)
        } else {
            format!("{:.1}s", self.seconds)
        };
        write!(
            f,
            "{} lines in {elapsed} · {lines_per_minute:.0} lines/min · peak {} at a time · {calls_per_line:.2} calls/line · {} failed · {} partial",
            activity::format_count(self.lines), self.parallelism, self.failed, self.partial
        )?;
        if let Some(limit) = &self.slot_memory_limit {
            write!(f, " · {limit}")?;
        }
        if self.refused > 0 {
            write!(f, " · {} refused", self.refused)?;
        }
        write!(
            f,
            " · scan {:.1}s · connect {:.1}s · preflight {:.1}s ({} measured calls) · {} prompt tokens ({} cached, {:.1}s processing) · {} completion tokens",
            self.scan_seconds, self.connect_seconds, self.preflight_seconds, self.preflight_calls,
            self.prompt_tokens, self.cached_prompt_tokens, self.prompt_seconds, self.completion_tokens
        )?;
        if self.completion_seconds > 0.0 {
            write!(
                f,
                " ({:.0} tokens/s)",
                self.completion_tokens as f64 / self.completion_seconds
            )?;
        }
        if let Some(seconds) = self.injection_seconds {
            write!(f, " · injection {seconds:.1}s")?;
        }
        write!(
            f,
            " · {} HTTP retries · recovery {} numbered, {} tails, {} splits, {} single requests",
            self.http_retries,
            self.numbered_retries,
            self.tail_retries,
            self.splits,
            self.single_requests
        )?;
        if self.loop_guard_retries > 0 {
            write!(f, " · {} repetition retries", self.loop_guard_retries)?;
        }
        match self.batch_cap_hits {
            0 => (),
            1 => write!(f, " · 1 batch cap hit")?,
            hits => write!(f, " · {hits} batch cap hits")?,
        }
        if self.tokenizer_requests > 0 {
            write!(
                f,
                " · {} local tokenizations in {:.1}s",
                self.tokenizer_requests, self.tokenizer_seconds
            )?;
        }
        Ok(())
    }
}

impl TranslationSummary {
    pub(crate) fn publish(&self, g: &Game, log: &mut dyn FnMut(&str)) {
        log(&self.to_string());
        log_pipeline_event(
            "translation_summary",
            Some(&g.path.display().to_string()),
            Some(&g.title),
            Some(EngineKind::as_str(g.engine)),
            Some(json!(self)),
            Some(self.seconds),
            true,
            None,
        );
        activity::emit(Some(&GameRef::from(g)), || {
            ActivityKind::App(AppEvent::TranslationDone(Box::new(self.clone())))
        });
    }
}

impl Stats {
    pub fn already_in_language(&self) -> bool {
        language::same_language(&self.source_lang, &self.target_lang)
    }
}

pub(super) struct FinishInput<'a> {
    pub g: &'a Game,
    pub src: &'a str,
    pub tgt: &'a str,
    pub gpath: &'a str,
    pub trace_api: bool,
    pub scope: plan::Scope<'a>,
    pub ctl: &'a Ctl,
    pub llm: &'a Llm,
    pub ex: &'a crate::extract::Extraction<'a>,
    pub display_only: &'a BTreeSet<String>,
    pub priority: &'a HashSet<&'a str>,
    pub batches: &'a [SceneBatch<'a>],
    pub kept_names: &'a [&'a str],
    pub t0: Instant,
    pub scan_seconds: f64,
    pub connect_seconds: f64,
    pub preflight_seconds: f64,
    pub preflight_calls: usize,
    pub preflight_batch_cap_hits: usize,
}

pub(super) fn finish_run(
    input: FinishInput<'_>,
    outcome: DispatchOutcome,
    cache: &mut TranslationCache,
    mut stats: Stats,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<Stats> {
    let FinishInput {
        g,
        src,
        tgt,
        gpath,
        trace_api,
        scope,
        ctl,
        llm,
        ex,
        display_only,
        priority,
        batches,
        kept_names,
        t0,
        scan_seconds,
        connect_seconds,
        preflight_seconds,
        preflight_calls,
        preflight_batch_cap_hits,
    } = input;
    let DispatchOutcome {
        mut section_run,
        done,
        processed,
        mut translated,
        re_asked,
        mut stopped,
        mut switching,
        peak_width,
        first_reply_code_lines,
        first_reply_code_ok,
        shift,
        translating_since,
        mut scene_edits,
        editor_outcomes,
        order,
    } = outcome;
    let finish_queue = |cache: &TranslationCache, terms: &[&str]| -> anyhow::Result<()> {
        if priority.is_empty() || scope.live() {
            return Ok(());
        }
        let location_flags = assess_locations(cache, ex, terms);
        let resolved = priority
            .iter()
            .filter(|&&text| {
                let (usable, reviewed) =
                    plan::assess_source(cache, &location_flags, text, display_only.contains(text));
                usable || reviewed
            })
            .map(|text| crate::rpgmaker::text_key(text))
            .collect();
        observe::clear_resolved(&g.path, src, tgt, &resolved)
    };
    section_run.view.current = None;
    ctl.set_sections(&section_run.view);
    if ctl.cancelled() {
        stopped = true;
        switching = false;
    }
    if !scope.live() || llm.profile.borrow().measured.get("last_call").is_none() {
        llm.note_throughput(processed, translating_since.elapsed().as_secs_f64());
    }
    if re_asked > 0 {
        log(&format!(
            "  {re_asked} string(s) had to be re-asked one at a time after their batch answer \
             failed validation"
        ));
    }
    let summarize = |stats: &Stats| {
        let metrics = llm.take_measurement().unwrap_or_default();
        TranslationSummary {
            lines: processed,
            parallelism: peak_width,
            slot_memory_limit: llm.managed_slot_memory_limit(),
            first_reply_code_lines,
            first_reply_code_ok,
            shift_reasks: shift.reasked,
            shift_reasks_changed: shift.changed,
            failed: stats.failed.len(),
            refused: stats.refused.len(),
            partial: stats.partial.len(),
            seconds: t0.elapsed().as_secs_f64(),
            scan_seconds,
            connect_seconds,
            preflight_seconds,
            injection_seconds: None,
            calls: metrics.http_attempts + preflight_calls,
            preflight_calls,
            prompt_tokens: metrics.prompt_tokens,
            cached_prompt_tokens: metrics.cached_prompt_tokens,
            completion_tokens: metrics.completion_tokens,
            prompt_seconds: metrics.prompt_seconds,
            completion_seconds: metrics.completion_seconds,
            http_retries: metrics.http_retries,
            numbered_retries: metrics.numbered_retries,
            tail_retries: metrics.tail_retries,
            splits: metrics.splits,
            single_requests: metrics.single_requests,
            loop_guard_retries: metrics.loop_guard_retries,
            batch_cap_hits: metrics.batch_cap_hits + preflight_batch_cap_hits,
            tokenizer_requests: metrics.tokenizer_requests,
            tokenizer_seconds: metrics.tokenizer_seconds,
        }
    };
    if stopped || switching {
        // Stop must never lose an answer: flush before returning, whatever the
        // periodic schedule had planned.
        if !scope.live() || ctl.live_copy.is_none() {
            translated += publish::checkpoint(g, cache, &mut scene_edits, log)?;
        }
        editor_outcomes.publish(&g.path, src, tgt)?;
        finish_queue(cache, kept_names)?;
        if switching && done < order.len() {
            let remaining = order[done..].iter().map(|&index| &batches[index]);
            ctl.set_resume(Some(plan::Resume::for_batches(remaining.clone())));
            stats.remaining = Some(
                remaining
                    .flat_map(|batch| batch.texts.iter().cloned())
                    .collect(),
            );
        }
        llm.save_profile();
        telemetry::log_cache_event(
            "flush",
            src,
            tgt,
            None,
            Some(json!({"entries": cache.len(), "reason": "stopped"})),
        );
        // The game was marked started before the first request, so a
        // stop keeps it under Translated whether or not anything was answered.
        stats.translated = translated;
        stats.summary = Some(summarize(&stats));
        return Ok(stats);
    }

    if stats.passthrough > 0 {
        log(&format!(
            "  {} string(s) deliberately kept as-is",
            stats.passthrough
        ));
    }
    if !stats.partial.is_empty() {
        log(&format!(
            "  {} string(s) still hold source-language words: kept the best attempt",
            stats.partial.len()
        ));
        let mut details = json!({"count": stats.partial.len(),
                                "source_language": src, "target_language": tgt});
        if trace_api {
            details["examples"] = json!(stats.partial.iter().take(20).collect::<Vec<_>>());
        }
        log_pipeline_event(
            "partial_translation",
            Some(gpath),
            Some(&g.title),
            Some(EngineKind::as_str(g.engine)),
            Some(details),
            None,
            true,
            None,
        );
        log_error(
            "PartialTranslation",
            &format!(
                "{} string(s) still contain source-language text",
                stats.partial.len()
            ),
            Some(gpath),
            Some(&g.title),
            "translate",
            None,
        );
    }
    if !scope.live() || ctl.live_copy.is_none() {
        translated += publish::checkpoint(g, cache, &mut scene_edits, log)?;
    }
    editor_outcomes.publish(&g.path, src, tgt)?;
    finish_queue(cache, kept_names)?;
    // The throughput the next run's estimate is built from, written once instead
    // of once per batch. Live batches skip rewriting providers.json every line.
    if !scope.live() {
        llm.save_profile();
    }
    telemetry::log_cache_event(
        "flush",
        src,
        tgt,
        None,
        Some(json!({"entries": cache.len()})),
    );
    // Both modes get here, and both earn the note: after a gap-filling run the
    // pair answers for this game's strings, and after a Translate again run it answers
    // for them better. Recorded after the flush, so the list can never name a
    // game whose answers are still only in memory.
    stats.game_noted = if ctl.game_noted {
        true
    } else {
        note_game_checked(src, tgt, g, log)
    };
    stats.translated = translated;
    stats.summary = Some(summarize(&stats));
    Ok(stats)
}
