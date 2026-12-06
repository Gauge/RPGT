//! Check cache entries and model replies before they can reach a sink.

use super::plan::{BatchPrompt, SceneBatch};
use super::request::RequestedBatch;
use crate::activity;
use crate::cache::{location_key, TranslationCache};
use crate::characters;
use crate::codes::{looks_like_meta, BatchLiterals, PreparedLine};
use crate::detect::Game;
use crate::engine::mvmz::textfit;
use crate::extract::{self, Extraction};
use crate::llm::{self, Llm, ServiceRefusal};
use crate::scriptcheck::{
    answer_defect, can_keep_unchanged, completeness, leftover_count, repair_json_separator,
    translation_ok_with_speaker, without_kept_names,
};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Appended to the retry context when a translation came back with words of
/// the source language still in it: naming the failure is what makes a small
/// model fix it.
pub const NO_FOREIGN_NOTE: &str = "COMPLETE TRANSLATION REQUIRED: localize any words, \
    interjections and sound effects still in the source language. Keep proper names \
    unchanged when appropriate and preserve control codes.";

/// Whether a cache entry is usable and whether a person signed it off.
pub(crate) fn assess(entry: Option<(&str, &Map<String, Value>)>, s: &str) -> (bool, bool) {
    assess_with(
        entry,
        s,
        &crate::codes::EscapeBoundaries::default(),
        ("", ""),
        &[],
    )
}

pub(super) fn assess_with(
    entry: Option<(&str, &Map<String, Value>)>,
    s: &str,
    boundaries: &crate::codes::EscapeBoundaries,
    pair: (&str, &str),
    terms: &[&str],
) -> (bool, bool) {
    let Some((v, meta)) = entry else {
        return (false, false);
    };
    let reviewed = meta
        .get("reviewed")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
        || crate::cache::explicit_keep(meta);
    let partial = meta
        .get("partial")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let kept = meta.get("kept").and_then(|x| x.as_bool()).unwrap_or(false);
    let usable = !partial
        && boundaries.safe(s, v)
        && (reviewed
            || if kept {
                s == v && can_keep_unchanged(s, pair.0, pair.1, terms)
            } else {
                !is_echo(s, v)
            });
    (usable, reviewed)
}

/// Cache status per unique source whose game has overrides. When a source
/// occurs more than once, every occurrence must have a usable (or reviewed)
/// answer before the corresponding flag can be true.
pub(crate) fn assess_game_locations<'a>(
    game: &Game,
    cache: &TranslationCache,
    ex: &'a Extraction<'_>,
) -> anyhow::Result<HashMap<&'a str, (bool, bool)>> {
    let file = characters::keep_resources(game, (&cache.source_lang, &cache.target_lang))?;
    Ok(assess_locations(cache, ex, &characters::kept_names(&file)))
}

pub(crate) fn assess_locations<'a>(
    cache: &TranslationCache,
    ex: &'a Extraction<'_>,
    terms: &[&str],
) -> HashMap<&'a str, (bool, bool)> {
    assess_locations_for(cache, ex, terms, None)
}

/// Assess cached answers for extracted locations. When `only` is `Some`, only
/// sources in `only` are assessed, avoiding O(whole game) work on live rounds.
pub(crate) fn assess_locations_for<'a>(
    cache: &TranslationCache,
    ex: &'a Extraction<'_>,
    terms: &[&str],
    only: Option<&HashSet<String>>,
) -> HashMap<&'a str, (bool, bool)> {
    let assess_entry = |entry: Option<(&str, &Map<String, Value>)>, source: &str| {
        let (mut usable, reviewed) = assess_with(
            entry,
            source,
            ex.escape_scopes.for_source(source),
            (&cache.source_lang, &cache.target_lang),
            terms,
        );
        if !reviewed
            && entry.is_some_and(|(answer, meta)| {
                let answer = answer.trim();
                meta.get("batch_checked") != Some(&Value::Bool(true))
                    && source.trim() != answer
                    && ex.seen.contains(answer)
            })
        {
            usable = false;
        }
        (usable, reviewed)
    };
    let mut location_flags = HashMap::<&str, (bool, bool)>::new();
    match only {
        Some(wanted) => {
            for source in wanted {
                if let Some(source) = ex.seen.get(source) {
                    let entry = cache.get_with_meta(source);
                    if entry.is_some() {
                        location_flags.insert(source.as_str(), assess_entry(entry, source));
                    }
                }
            }
        }
        None => {
            for source in &ex.unique {
                let entry = cache.get_with_meta(source);
                if entry.is_some() {
                    location_flags.insert(source, assess_entry(entry, source));
                }
            }
        }
    }
    if cache.has_overrides() {
        let assess_at = |file: &str, path: &[extract::Seg], offset, source: &str| {
            assess_entry(
                cache
                    .override_at(&location_key(file, path, offset), source)
                    .or_else(|| cache.get_with_meta(source)),
                source,
            )
        };
        let mut overrides = HashMap::new();
        for (file, path, source) in &ex.locations {
            if only.is_some_and(|wanted| !wanted.contains(source.as_str())) {
                continue;
            }
            let flags = overrides.entry(source.as_str()).or_insert((true, true));
            let (usable, reviewed) = assess_at(file, path, None, source);
            *flags = (flags.0 && usable, flags.1 && reviewed);
        }
        for lit in &ex.script_lits {
            if only.is_some_and(|wanted| !wanted.contains(lit.value.as_str())) {
                continue;
            }
            let flags = overrides.entry(lit.value.as_str()).or_insert((true, true));
            let (usable, reviewed) =
                assess_at(&lit.relfile, &lit.path, Some(lit.start), &lit.value);
            *flags = (flags.0 && usable, flags.1 && reviewed);
        }
        location_flags.extend(overrides);
    }
    location_flags
}

fn is_echo(source: &str, answer: &str) -> bool {
    source == answer && crate::rpgmaker::has_letter(&crate::codes::display_text(source))
}

/// The same checked result is used by the game pipeline and benchmark.
pub enum CheckedAnswer {
    Translated(String),
    Kept(String),
    Partial(String),
    Failed(String),
    Refused,
    Stopped,
}

impl CheckedAnswer {
    /// The answer that would be shown, if any.
    pub(super) fn text(&self) -> Option<String> {
        match self {
            Self::Translated(text) | Self::Kept(text) | Self::Partial(text) => Some(text.clone()),
            Self::Failed(_) | Self::Refused | Self::Stopped => None,
        }
    }
}

pub fn check_batch_answer(
    llm: &Llm,
    line: &PreparedLine<'_>,
    reply: Option<&str>,
    other_sources: Option<(&BatchLiterals<'_>, usize)>,
    src: &str,
    tgt: &str,
    context: &str,
) -> (CheckedAnswer, bool) {
    let (answer, retried, _) = check_answer(
        llm,
        line,
        reply,
        other_sources,
        src,
        tgt,
        context,
        (None, &[], &[]),
        |_, _| (),
    );
    (answer, retried)
}

struct LocalRejection {
    leaked_metadata: bool,
    wrapped: bool,
    copied_other_source: bool,
    shifted: bool,
    garbage: bool,
    result: Option<crate::codes::Restored>,
    echo: bool,
}

/// First-stage local check for a batch row: returns `Ok` when the batch answer
/// is already acceptable without making any single-line retry request, or `Err`
/// with the local rejection evidence for the retry ladder.
fn try_accept_local(
    line: &PreparedLine<'_>,
    reply: Option<&str>,
    other_sources: Option<(&BatchLiterals<'_>, usize)>,
    src: &str,
    tgt: &str,
    metadata: (Option<&str>, &[String], &[&str]),
) -> Result<RowAnswer, LocalRejection> {
    let source = line.source();
    let boundaries = &line.boundaries;
    let translation_ok = |answer: &str| {
        boundaries.safe(source, answer)
            && translation_ok_with_speaker(
                source,
                &boundaries.separated(source, answer),
                src,
                tgt,
                metadata.2,
                metadata.0,
            )
    };
    let leaked_metadata =
        reply.is_some_and(|answer| llm::echoes_speaker(source, answer, metadata.0, metadata.1));
    let wrapped = reply.is_some_and(crate::codes::is_request_wrapper);
    let copied_other_source = other_sources.is_some_and(|(literals, index)| {
        reply.is_some_and(|answer| {
            literals.leaks(index, source, answer) || literals.spilled_into(index, answer)
        })
    });
    let shifted = other_sources.is_some_and(|(literals, index)| literals.shifted(index));
    let garbage = reply.is_some_and(|answer| crate::codes::has_structural_garbage(source, answer));
    let result = reply
        .filter(|_| !wrapped && !copied_other_source && !shifted && !leaked_metadata && !garbage)
        .and_then(|reply| {
            repair_json_separator(source, reply, src, tgt, metadata.2)
                .and_then(|tail| line.restore_recorded(tail))
                .filter(|text| translation_ok(text))
                .or_else(|| line.restore_recorded(reply))
        });
    let text = result.as_deref().unwrap_or_default();
    let echo = is_echo(source, text);
    if source == text
        && boundaries.safe(source, text)
        && can_keep_unchanged(source, src, tgt, metadata.2)
    {
        let answer = result.expect("accepted unchanged answer");
        return Ok((CheckedAnswer::Kept(answer.text), false, answer.spaces));
    }
    if !echo && translation_ok(text) {
        let result = result.expect("accepted answer has text");
        return Ok((CheckedAnswer::Translated(result.text), false, result.spaces));
    }
    Err(LocalRejection {
        leaked_metadata,
        wrapped,
        copied_other_source,
        shifted,
        garbage,
        result,
        echo,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn check_answer(
    llm: &Llm,
    line: &PreparedLine<'_>,
    reply: Option<&str>,
    other_sources: Option<(&BatchLiterals<'_>, usize)>,
    src: &str,
    tgt: &str,
    context: &str,
    metadata: (Option<&str>, &[String], &[&str]),
    rejected: impl FnOnce(&str, Option<&str>),
) -> (CheckedAnswer, bool, usize) {
    // An answer with invalid markers must never reach the cache, even if
    // stripping the markers would leave text that passed the language check.
    let LocalRejection {
        leaked_metadata,
        wrapped,
        copied_other_source,
        shifted,
        garbage,
        result,
        echo,
    } = match try_accept_local(line, reply, other_sources, src, tgt, metadata) {
        Ok(accepted) => return accepted,
        Err(rejected) => rejected,
    };
    let source = line.source();
    let boundaries = &line.boundaries;
    let language_evidence = |answer: &str| {
        without_kept_names(source, &boundaries.separated(source, answer), metadata.2)
    };
    let defect = |answer: &str| {
        answer_defect(
            source,
            &boundaries.separated(source, answer),
            src,
            tgt,
            metadata.2,
            metadata.0,
        )
    };
    let translation_ok = |answer: &str| {
        boundaries.safe(source, answer)
            && translation_ok_with_speaker(
                source,
                &boundaries.separated(source, answer),
                src,
                tgt,
                metadata.2,
                metadata.0,
            )
    };
    let leaks_metadata = |answer: &str| llm::echoes_speaker(source, answer, metadata.0, metadata.1);
    let restore_retry = |prepared: &PreparedLine<'_>, answer: crate::codes::Restored| {
        if let Some(tail) = repair_json_separator(source, &answer, src, tgt, metadata.2) {
            let cleaned = crate::codes::Restored {
                text: tail.to_owned(),
                spaces: answer.spaces,
            };
            if let Some(restored) = prepared
                .restore_result(cleaned)
                .filter(|text| translation_ok(text))
            {
                return Some(restored);
            }
        }
        prepared.restore_result(answer)
    };
    let text = result.as_deref().unwrap_or_default();
    let may_keep = || can_keep_unchanged(source, src, tgt, metadata.2);

    // Re-ask one string with its context and name any remaining source text.
    let verdict = completeness(&language_evidence(text), src, tgt);
    let reason = || {
        if wrapped {
            "model echoed the translation request wrapper".to_string()
        } else if leaked_metadata {
            "model copied speaker or character metadata".to_string()
        } else if copied_other_source {
            "model copied text from another item in the batch".to_string()
        } else if shifted {
            "the batch answer may belong to a neighbouring line".to_string()
        } else if garbage {
            "structural garbage".into()
        } else if reply.is_none() {
            "model returned no answer".to_string()
        } else if reply.is_some_and(|reply| crate::codes::display_text(reply).trim().is_empty()) {
            "model returned a blank answer".to_string()
        } else if result.is_none() {
            "numbered placeholders not preserved".to_string()
        } else if text.trim().is_empty() {
            "model returned a blank answer".to_string()
        } else if !boundaries.raw_ok(source, text) {
            "control codes not preserved after restoration".to_string()
        } else if looks_like_meta(source, text) {
            "model answered the request instead of translating".to_string()
        } else if let Some(defect) = defect(text) {
            defect.to_string()
        } else if verdict == "untranslated" {
            format!("source-language text remained (source: {src})")
        } else {
            "answer failed validation".to_string()
        }
    };
    if activity::session().is_some() {
        let initial_reason = if garbage {
            reason()
        } else if echo {
            "model returned the source unchanged".into()
        } else if verdict == "partial" {
            "some source-language text remained".into()
        } else if let Some(reply) = reply {
            let missing: Vec<_> = line
                .tokens
                .iter()
                .enumerate()
                .filter(|(index, _)| !reply.contains(&format!("§{}§", index + 1)))
                .map(|(_, code)| code.as_str())
                .collect();
            if !wrapped
                && !copied_other_source
                && !shifted
                && !leaked_metadata
                && result.is_none()
                && !missing.is_empty()
            {
                format!("missing placeholder(s): {}", missing.join(", "))
            } else {
                reason()
            }
        } else {
            "model returned no answer".into()
        };
        rejected(&initial_reason, result.as_deref().or(reply));
    }
    let mut context = if wrapped || copied_other_source {
        String::new()
    } else {
        llm.retry_context(context).to_string()
    };
    if echo || matches!(verdict, "untranslated" | "partial") {
        if !context.is_empty() {
            context.push_str("  ");
        }
        context.push_str(NO_FOREIGN_NOTE);
    }
    if !leaked_metadata {
        if let Some(speaker) = metadata.0 {
            context.push_str(&format!("\nSpeaker (context only): {speaker}"));
        }
        if !metadata.1.is_empty() {
            context.push_str(&format!(
                "\nCharacters (context only): {}",
                metadata.1.join(", ")
            ));
        }
    }
    let ctx_arg = (!context.is_empty()).then_some(context.as_str());
    let mut rechecked_echo = echo;
    let best_partial = |retry: Option<&crate::codes::Restored>, retried| {
        [result.as_ref(), retry]
            .into_iter()
            .flatten()
            .filter(|answer| answer.text != source && boundaries.safe(source, answer))
            .filter(|answer| defect(answer).is_none())
            .filter(|answer| completeness(&language_evidence(answer), src, tgt) == "partial")
            .min_by_key(|answer| leftover_count(&language_evidence(answer), src, tgt))
            .map(|best| {
                (
                    CheckedAnswer::Partial(best.text.clone()),
                    retried,
                    best.spaces,
                )
            })
    };
    let retry_failure = |error| {
        let answer = match error {
            llm::SingleFailure::Stopped => {
                return best_partial(None, false).unwrap_or((CheckedAnswer::Stopped, false, 0));
            }
            llm::SingleFailure::Refused => CheckedAnswer::Refused,
            llm::SingleFailure::Repeated => CheckedAnswer::Failed("model repeated itself".into()),
            llm::SingleFailure::StructuralGarbage => {
                CheckedAnswer::Failed("structural garbage".into())
            }
            llm::SingleFailure::RequestFailed(reason) => CheckedAnswer::Failed(reason.into()),
        };
        (answer, true, 0)
    };
    llm.take_rejected_numbered();
    let attempt = if echo {
        llm.recheck_echo(line.core(), src, tgt, ctx_arg, boundaries)
    } else {
        llm.translate_single_with_boundaries(
            line.core(),
            src,
            tgt,
            ctx_arg,
            reply.is_none(),
            boundaries,
        )
    };
    let mut interrupted = false;
    let answer = match attempt {
        Ok(answer) => answer,
        Err(llm::SingleFailure::Stopped) => {
            interrupted = true;
            None
        }
        Err(error) => return retry_failure(error),
    };
    let rejected_numbered = llm.take_rejected_numbered();
    let mut retried = answer.and_then(|answer| restore_retry(line, answer));
    // Every ladder attempt lost or broke a code: the only failure the
    // recovery steps below may handle.
    let codes_lost = retried.is_none();
    if !echo
        && retried
            .as_deref()
            .is_some_and(|answer| is_echo(source, answer))
    {
        rechecked_echo = true;
        let note = format!("{context}  {NO_FOREIGN_NOTE}");
        let answer = match llm.recheck_echo(line.core(), src, tgt, Some(&note), boundaries) {
            Ok(answer) => answer,
            Err(error) => return retry_failure(error),
        };
        retried = answer.and_then(|answer| restore_retry(line, answer));
    }
    let retried = retried.filter(|answer| {
        !leaks_metadata(answer)
            && !other_sources
                .is_some_and(|(literals, index)| literals.leaks_source(index, source, answer))
    });
    if let Some(answer) = &retried {
        if rechecked_echo && answer.text == source && boundaries.safe(source, answer) && may_keep()
        {
            llm.note_accepted_single_length();
            return (
                CheckedAnswer::Kept(answer.text.clone()),
                true,
                answer.spaces,
            );
        }
        if !is_echo(source, answer) && translation_ok(answer) {
            llm.note_accepted_single_length();
            return (
                CheckedAnswer::Translated(answer.text.clone()),
                true,
                answer.spaces,
            );
        }
    }
    // Of the safe partials, keep the one with the least source-script text.
    if let Some(best) = best_partial(retried.as_ref(), !interrupted) {
        return best;
    }
    if codes_lost {
        let acceptable = |answer: &crate::codes::Restored| {
            !crate::codes::is_request_wrapper(answer)
                && !leaks_metadata(answer)
                && !other_sources
                    .is_some_and(|(literals, index)| literals.leaks_source(index, source, answer))
                && !is_echo(source, answer)
                && translation_ok(answer)
        };
        // 1. Strict repair of one malformed marker in a reply already given.
        let batch_reply =
            reply.filter(|_| !wrapped && !copied_other_source && !shifted && !leaked_metadata);
        let repaired = batch_reply
            .into_iter()
            .chain(rejected_numbered.iter().map(String::as_str))
            .filter_map(|text| crate::codes::repair_one_marker(text, line.tokens.len()))
            .filter_map(|text| line.restore_recorded(&text))
            .find(|answer| acceptable(answer));
        // 2. One more request with adjacent wait codes behind one marker.
        // 3. Then one with non-movable edge codes kept out of the request.
        let ask = |line: &crate::codes::PreparedLine<'_>, require_groups| {
            llm.translate_single_recovery(
                line.core(),
                src,
                tgt,
                ctx_arg,
                reply.is_none(),
                boundaries,
                require_groups,
            )
            .and_then(|answer| restore_retry(line, answer))
            .filter(|answer| acceptable(answer))
        };
        let recovered = repaired.or_else(|| {
            if interrupted {
                return None;
            }
            ask(line, true).or_else(|| ask(&line.with_extended_edges()?, false))
        });
        if let Some(answer) = recovered {
            llm.note_accepted_single_length();
            return (CheckedAnswer::Translated(answer.text), true, answer.spaces);
        }
    }
    if interrupted {
        return (CheckedAnswer::Stopped, false, 0);
    }
    let final_reason = if let Some(defect) = retried.as_deref().and_then(defect) {
        defect.to_string()
    } else if retried.as_deref().is_some_and(|answer| {
        crate::codes::has_structural_garbage(source, &boundaries.separated(source, answer))
    }) {
        "structural garbage".into()
    } else if echo
        || retried
            .as_deref()
            .is_some_and(|answer| is_echo(source, answer))
    {
        "model returned translatable source unchanged".into()
    } else {
        reason()
    };
    (CheckedAnswer::Failed(final_reason), true, 0)
}

pub(super) type RowAnswer = (CheckedAnswer, bool, usize);

/// After the first checks, re-ask alone every batch answer from the first
/// near-duplicate pair on, and repeat: a row re-asked alone can reveal that
/// the batch answer before it was really its own. The marked start only moves
/// up, so each row is re-asked at most once.
pub(super) fn walk_back_shifts(
    literals: &mut BatchLiterals<'_>,
    answers: &mut [RowAnswer],
    shift: &mut ShiftCounts,
    mut recheck: impl FnMut(usize, &BatchLiterals<'_>) -> RowAnswer,
) {
    loop {
        let finals: Vec<_> = answers
            .iter()
            .map(|(answer, retried, _)| (answer.text(), !retried))
            .collect();
        if !literals.mark_shift(&finals) {
            return;
        }
        for (idx, (text, from_batch)) in finals.iter().enumerate() {
            if *from_batch && text.is_some() && literals.shifted(idx) {
                answers[idx] = recheck(idx, literals);
                shift.reasked += 1;
                shift.changed += usize::from(answers[idx].0.text() != *text);
            }
        }
    }
}

/// Batch answers re-asked alone because they may belong to a neighbouring
/// line, and how many of those re-asks gave a different answer.
#[derive(Clone, Copy, Default)]
pub(super) struct ShiftCounts {
    pub(super) reasked: usize,
    pub(super) changed: usize,
}

pub(super) struct Verify<'a> {
    pub pair: (&'a str, &'a str),
    pub kept_names: &'a [&'a str],
    pub runtime: &'a BTreeSet<String>,
}

pub(super) struct VerifiedBatch {
    pub answers: Vec<RowAnswer>,
    pub first_reply_code_lines: usize,
    pub first_reply_code_ok: usize,
    pub shift: ShiftCounts,
}

fn display_answer(source: &str, answer: CheckedAnswer) -> CheckedAnswer {
    match answer {
        CheckedAnswer::Translated(ref text) | CheckedAnswer::Partial(ref text)
            if !textfit::runtime_answer(source, text) =>
        {
            CheckedAnswer::Failed("answer changed the display format or live values".into())
        }
        // The monitor already identified this text as source language.
        CheckedAnswer::Kept(_) => {
            CheckedAnswer::Failed("model kept the observed source text".into())
        }
        answer => answer,
    }
}

impl Verify<'_> {
    #[allow(clippy::too_many_arguments)]
    fn check_row(
        &self,
        idx: usize,
        scene_batch: &SceneBatch<'_>,
        llm: &Llm,
        prompt: &BatchPrompt,
        items: &[PreparedLine<'_>],
        results: &[anyhow::Result<Option<String>>],
        other_sources: &BatchLiterals<'_>,
        rejected: &mut dyn FnMut(usize, &str, Option<&str>),
    ) -> RowAnswer {
        let line = &items[idx];
        let s = &scene_batch.texts[idx];
        let (answer, retried, spaces) = match results.get(idx) {
            Some(Err(error)) if llm::stopped(error) => (CheckedAnswer::Stopped, false, 0),
            Some(Err(error)) if error.is::<ServiceRefusal>() => (CheckedAnswer::Refused, false, 0),
            Some(Err(error)) => (CheckedAnswer::Failed(error.to_string()), false, 0),
            reply => check_answer(
                llm,
                line,
                reply
                    .and_then(|reply| reply.as_ref().ok())
                    .and_then(|reply| reply.as_deref()),
                Some((other_sources, idx)),
                self.pair.0,
                self.pair.1,
                scene_batch.contexts.get(idx).map_or("", String::as_str),
                (
                    prompt.speakers[idx].as_deref(),
                    &prompt.header,
                    self.kept_names,
                ),
                |reason, answer| rejected(idx, reason, answer),
            ),
        };
        let answer = if self.runtime.contains(s) {
            display_answer(s, answer)
        } else {
            answer
        };
        (answer, retried, spaces)
    }

    #[allow(clippy::too_many_arguments)]
    fn retry_rows_parallel(
        &self,
        pool: &std::sync::Arc<crate::harness::WorkPool>,
        indices: &[usize],
        scene_batch: &SceneBatch<'_>,
        llm: &Llm,
        prompt: &BatchPrompt,
        items: &[PreparedLine<'_>],
        results: &[anyhow::Result<Option<String>>],
        other_sources: &BatchLiterals<'_>,
        rejected: &mut dyn FnMut(usize, &str, Option<&str>),
    ) -> Vec<(usize, RowAnswer)> {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Condvar, Mutex,
        };

        type RejectedNote = (String, Option<String>);
        type RetryOutcome = std::thread::Result<(RowAnswer, Option<RejectedNote>, Option<Llm>)>;

        struct Shared {
            batch_texts: Vec<String>,
            batch_replies: Vec<Option<String>>,
            shift_start: Option<usize>,
            contexts: Vec<String>,
            speakers: Vec<Option<String>>,
            header: Vec<String>,
            kept_names: Vec<String>,
            runtime: BTreeSet<String>,
            pair: (String, String),
            boundaries: Vec<crate::codes::EscapeBoundaries>,
            indices: Vec<usize>,
            next: AtomicUsize,
            out: Mutex<Vec<Option<RetryOutcome>>>,
            remaining: (Mutex<usize>, Condvar),
        }

        let shared = Arc::new(Shared {
            batch_texts: scene_batch.texts.clone(),
            batch_replies: (0..items.len())
                .map(|i| {
                    results
                        .get(i)
                        .and_then(|r| r.as_ref().ok())
                        .and_then(|r| r.clone())
                })
                .collect(),
            shift_start: other_sources.shift_start(),
            contexts: scene_batch.contexts.clone(),
            speakers: prompt.speakers.clone(),
            header: prompt.header.clone(),
            kept_names: self.kept_names.iter().map(|&s| s.to_owned()).collect(),
            runtime: self.runtime.clone(),
            pair: (self.pair.0.to_owned(), self.pair.1.to_owned()),
            boundaries: items.iter().map(|i| i.boundaries.clone()).collect(),
            indices: indices.to_vec(),
            next: AtomicUsize::new(0),
            out: Mutex::new((0..indices.len()).map(|_| None).collect()),
            remaining: (Mutex::new(indices.len()), Condvar::new()),
        });

        let run_one =
            |shared: &Shared, pos: usize, worker: &Llm| -> (RowAnswer, Option<RejectedNote>) {
                let idx = shared.indices[pos];
                let s = &shared.batch_texts[idx];
                let line = worker.prepare_line_with_boundaries(s, shared.boundaries[idx].clone());
                let literals = BatchLiterals::new(&shared.batch_texts)
                    .with_answers(shared.batch_replies.iter().map(Option::as_deref))
                    .with_shift_start(shared.shift_start);
                let kept_refs: Vec<&str> = shared.kept_names.iter().map(String::as_str).collect();
                let mut note = None;
                let (answer, retried, spaces) = check_answer(
                    worker,
                    &line,
                    shared.batch_replies[idx].as_deref(),
                    Some((&literals, idx)),
                    &shared.pair.0,
                    &shared.pair.1,
                    shared.contexts.get(idx).map_or("", String::as_str),
                    (shared.speakers[idx].as_deref(), &shared.header, &kept_refs),
                    |reason, answer| {
                        note = Some((reason.to_owned(), answer.map(str::to_owned)));
                    },
                );
                let answer = if shared.runtime.contains(s) {
                    display_answer(s, answer)
                } else {
                    answer
                };
                ((answer, retried, spaces), note)
            };

        let finish_one = |shared: &Shared, pos: usize, outcome: RetryOutcome| {
            shared.out.lock().expect("retry out lock")[pos] = Some(outcome);
            let (lock, cvar) = &shared.remaining;
            let mut left = lock.lock().expect("retry remaining lock");
            *left = left.saturating_sub(1);
            if *left == 0 {
                cvar.notify_one();
            }
        };

        for _ in 1..indices.len() {
            let shared = Arc::clone(&shared);
            let sub_worker = llm.sub_worker();
            pool.push_subtask(Box::new(move || {
                let mut sub_worker = Some(sub_worker);
                loop {
                    let pos = shared.next.fetch_add(1, Ordering::AcqRel);
                    if pos >= shared.indices.len() {
                        break;
                    }
                    let worker = sub_worker.take().expect("sub worker");
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let (row, note) = run_one(&shared, pos, &worker);
                        (row, note, Some(worker))
                    }));
                    let has_more = shared.next.load(Ordering::Acquire) < shared.indices.len();
                    if has_more {
                        if let Ok((_, _, Some(ref w))) = outcome {
                            sub_worker = Some(w.sub_worker());
                        }
                    }
                    finish_one(&shared, pos, outcome);
                    if sub_worker.is_none() {
                        break;
                    }
                }
            }));
        }

        // Current thread always runs work inline so a full pool cannot deadlock.
        loop {
            let pos = shared.next.fetch_add(1, Ordering::AcqRel);
            if pos >= shared.indices.len() {
                break;
            }
            let (row, note) = run_one(&shared, pos, llm);
            finish_one(&shared, pos, Ok((row, note, None)));
        }

        let (lock, cvar) = &shared.remaining;
        let mut left = lock.lock().expect("retry wait lock");
        while *left > 0 {
            left = cvar.wait(left).expect("retry wait condvar");
        }
        drop(left);

        let mut outcomes = shared.out.lock().expect("retry out collect");
        let mut results_out = Vec::with_capacity(indices.len());
        for (pos, &idx) in indices.iter().enumerate() {
            let outcome = outcomes[pos].take().expect("retry outcome");
            let (row, note, sub_worker) =
                outcome.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            if let Some((reason, answer)) = note {
                rejected(idx, &reason, answer.as_deref());
            }
            if let Some(worker) = sub_worker {
                llm.absorb_worker(&worker);
            }
            results_out.push((idx, row));
        }
        results_out
    }

    pub(super) fn run(
        &self,
        scene_batch: &SceneBatch<'_>,
        llm: &Llm,
        prompt: &BatchPrompt,
        requested: RequestedBatch<'_>,
        mut rejected: impl FnMut(usize, &str, Option<&str>),
    ) -> VerifiedBatch {
        let batch = &scene_batch.texts;
        let RequestedBatch {
            items,
            results,
            first_reply_code_lines,
            first_reply_code_ok,
        } = requested;
        let mut other_sources = BatchLiterals::new(batch).with_answers(
            results
                .iter()
                .map(|reply| reply.as_ref().ok().and_then(|answer| answer.as_deref())),
        );

        let batch_answer = |idx: usize| {
            results
                .get(idx)
                .and_then(|reply| reply.as_ref().ok())
                .and_then(|reply| reply.as_deref())
                .and_then(|reply| items[idx].restore(reply))
        };
        let pool = (items.len() > 1).then(|| llm.work_pool()).flatten();
        let mut shift = ShiftCounts::default();
        let mut answers: Vec<RowAnswer> = if let Some(pool) = &pool {
            let mut slots: Vec<Option<RowAnswer>> = (0..items.len()).map(|_| None).collect();
            let mut to_retry = Vec::new();
            for idx in 0..items.len() {
                let s = &batch[idx];
                let local = match results.get(idx) {
                    Some(Err(error)) if llm::stopped(error) => {
                        Some((CheckedAnswer::Stopped, false, 0))
                    }
                    Some(Err(error)) if error.is::<ServiceRefusal>() => {
                        Some((CheckedAnswer::Refused, false, 0))
                    }
                    Some(Err(error)) => Some((CheckedAnswer::Failed(error.to_string()), false, 0)),
                    reply => try_accept_local(
                        &items[idx],
                        reply
                            .and_then(|reply| reply.as_ref().ok())
                            .and_then(|reply| reply.as_deref()),
                        Some((&other_sources, idx)),
                        self.pair.0,
                        self.pair.1,
                        (
                            prompt.speakers[idx].as_deref(),
                            &prompt.header,
                            self.kept_names,
                        ),
                    )
                    .ok(),
                };
                if let Some((answer, retried, spaces)) = local {
                    let answer = if self.runtime.contains(s) {
                        display_answer(s, answer)
                    } else {
                        answer
                    };
                    slots[idx] = Some((answer, retried, spaces));
                } else {
                    to_retry.push(idx);
                }
            }
            if to_retry.len() > 1 {
                for (idx, checked) in self.retry_rows_parallel(
                    pool,
                    &to_retry,
                    scene_batch,
                    llm,
                    prompt,
                    &items,
                    &results,
                    &other_sources,
                    &mut rejected,
                ) {
                    if other_sources.shifted(idx) {
                        if let Some(before) = batch_answer(idx) {
                            shift.reasked += 1;
                            shift.changed += usize::from(checked.0.text() != Some(before));
                        }
                    }
                    slots[idx] = Some(checked);
                }
            } else {
                for idx in to_retry {
                    let checked = self.check_row(
                        idx,
                        scene_batch,
                        llm,
                        prompt,
                        &items,
                        &results,
                        &other_sources,
                        &mut rejected,
                    );
                    if other_sources.shifted(idx) {
                        if let Some(before) = batch_answer(idx) {
                            shift.reasked += 1;
                            shift.changed += usize::from(checked.0.text() != Some(before));
                        }
                    }
                    slots[idx] = Some(checked);
                }
            }
            slots
                .into_iter()
                .map(|slot| slot.expect("row checked"))
                .collect()
        } else {
            (0..items.len())
                .map(|idx| {
                    let checked = self.check_row(
                        idx,
                        scene_batch,
                        llm,
                        prompt,
                        &items,
                        &results,
                        &other_sources,
                        &mut rejected,
                    );
                    if other_sources.shifted(idx) {
                        if let Some(before) = batch_answer(idx) {
                            shift.reasked += 1;
                            shift.changed += usize::from(checked.0.text() != Some(before));
                        }
                    }
                    checked
                })
                .collect()
        };
        // A row re-asked alone can reveal that a neighbour's accepted batch
        // answer is really this row's translation: the batch drifted by a
        // row. Re-ask the batch answers from there on, alone, and look
        // again: each re-ask can reveal the row before it. The start only
        // moves up, so every row is re-asked at most once.
        if let Some(pool) = &pool {
            loop {
                let finals: Vec<_> = answers
                    .iter()
                    .map(|(answer, retried, _)| (answer.text(), !retried))
                    .collect();
                if !other_sources.mark_shift(&finals) {
                    break;
                }
                let shifted_indices: Vec<usize> = finals
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, (text, from_batch))| {
                        (*from_batch && text.is_some() && other_sources.shifted(idx)).then_some(idx)
                    })
                    .collect();
                if shifted_indices.len() > 1 {
                    for (idx, checked) in self.retry_rows_parallel(
                        pool,
                        &shifted_indices,
                        scene_batch,
                        llm,
                        prompt,
                        &items,
                        &results,
                        &other_sources,
                        &mut rejected,
                    ) {
                        let before = &finals[idx].0;
                        shift.reasked += 1;
                        shift.changed += usize::from(checked.0.text() != *before);
                        answers[idx] = checked;
                    }
                } else {
                    for idx in shifted_indices {
                        let before = &finals[idx].0;
                        answers[idx] = self.check_row(
                            idx,
                            scene_batch,
                            llm,
                            prompt,
                            &items,
                            &results,
                            &other_sources,
                            &mut rejected,
                        );
                        shift.reasked += 1;
                        shift.changed += usize::from(answers[idx].0.text() != *before);
                    }
                }
            }
        } else {
            walk_back_shifts(&mut other_sources, &mut answers, &mut shift, |idx, lits| {
                self.check_row(
                    idx,
                    scene_batch,
                    llm,
                    prompt,
                    &items,
                    &results,
                    lits,
                    &mut rejected,
                )
            });
        }
        VerifiedBatch {
            answers,
            first_reply_code_lines,
            first_reply_code_ok,
            shift,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_a_reask_preserves_a_safe_partial() {
        let ctl = crate::pipeline::Ctl::silent();
        let mut script = crate::test_server::Script::default();
        let cancel = ctl.cancel_trigger();
        script.expect("POST", crate::test_server::CHAT, move |_| {
            cancel();
            crate::test_server::Reply::raw(503, "Unavailable")
        });
        let server = script.start();
        let llm = Llm::from_backend(
            &crate::config::defaults(),
            crate::provider::Profile {
                base: server.url(),
                model: "fixture".into(),
                ..Default::default()
            },
            None,
            Box::new(crate::provider::EndpointBackend::default()),
        )
        .unwrap();
        let _progress = llm::RateLimitProgress::install(&ctl);
        let partial = "Open the 地下室 door.";
        let line = llm.prepare_line("地下室の扉を開けてください。");
        let (answer, _) =
            check_batch_answer(&llm, &line, Some(partial), None, "Japanese", "English", "");
        assert!(matches!(answer, CheckedAnswer::Partial(text) if text == partial));
        assert_eq!(server.finish().len(), 1);
    }

    #[test]
    fn marker_repair_cannot_reuse_a_shifted_batch_answer() {
        use crate::test_server::{Reply, Script};

        let sources = vec![
            r"薬を \V[1] 個買いました。".to_owned(),
            "山の頂上に着きました。".to_owned(),
        ];
        let wrong = "We finally arrived at the summit §1!";
        let literals = BatchLiterals::new(&sources)
            .with_answers([Some(wrong), Some("We finally arrived at the summit!")]);
        assert!(literals.shifted(0));

        let mut script = Script::default();
        script.respond(|_| Reply::chat(r#"["I bought some medicine."]"#));
        let server = script.start();
        let llm = Llm::with_prompt_profile(
            &crate::config::defaults(),
            &server.url(),
            "fixture",
            crate::runtime::prompt_profile("gemma-4-12b").unwrap(),
            &mut |_| {},
        )
        .unwrap();
        let line = llm.prepare_line(&sources[0]);
        let (answer, retried) = check_batch_answer(
            &llm,
            &line,
            Some(wrong),
            Some((&literals, 0)),
            "Japanese",
            "English",
            "",
        );
        assert!(retried);
        assert!(matches!(answer, CheckedAnswer::Failed(_)));
        server.finish();
    }

    #[test]
    fn observed_rows_require_the_same_live_values() {
        let source = "体力 12/20";
        let changed = CheckedAnswer::Translated("Health 13/20".into());
        assert!(matches!(
            display_answer(source, changed),
            CheckedAnswer::Failed(_)
        ));
        let matching = CheckedAnswer::Translated("Health 12/20".into());
        assert!(matches!(
            display_answer(source, matching),
            CheckedAnswer::Translated(_)
        ));
        assert!(matches!(
            display_answer(source, CheckedAnswer::Kept(source.into())),
            CheckedAnswer::Failed(_)
        ));
    }
}
