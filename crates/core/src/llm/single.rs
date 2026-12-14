//! Single-line translation, retry strategies, and loop-guard token caps.
//!
//! Translates individual lines through numbered-marker, masked-marker, and
//! plain-text fallback strategies, and computes Self Host batch/single caps.

use super::decode::{bare, parse_json_array};
use super::wire::{activity_recovery, clip, note_next_call, stopped, wire};
use super::{
    possible_refusal, Llm, NativeTurn, OutputLoop, ReplyFormat, RetryContext, ScopedSingleResult,
    SingleFailure, SingleFn, SingleRequestFailed, SingleResult,
};
use crate::codes::{display_text, is_request_wrapper};
use crate::runtime::{CodeMarkers, PromptProfile, RequestAnswer, SingleContext, SingleInput};
use crate::telemetry;
use serde_json::json;
use std::time::Instant;

impl Llm {
    /// Retry with numbered markers or the original engine codes.
    pub fn translate_single(
        &self,
        original: &str,
        source_lang: &str,
        target_lang: &str,
        context: Option<&str>,
    ) -> Option<String> {
        self.translate_single_checked(original, source_lang, target_lang, context)
            .ok()
            .flatten()
    }

    pub(crate) fn translate_single_checked(
        &self,
        original: &str,
        source_lang: &str,
        target_lang: &str,
        context: Option<&str>,
    ) -> SingleResult {
        self.translate_single_recovering(original, source_lang, target_lang, context, false)
    }

    pub(crate) fn translate_single_recovering(
        &self,
        original: &str,
        source_lang: &str,
        target_lang: &str,
        context: Option<&str>,
        after_batch_cap: bool,
    ) -> SingleResult {
        self.translate_single_with_boundaries(
            original,
            source_lang,
            target_lang,
            RetryContext {
                adjacent: context,
                exchange: None,
            },
            after_batch_cap,
            &crate::codes::EscapeBoundaries::default(),
        )
        .map(|result| result.map(|answer| answer.text))
    }

    pub(crate) fn translate_single_with_boundaries(
        &self,
        original: &str,
        source_lang: &str,
        target_lang: &str,
        context: RetryContext<'_>,
        after_batch_cap: bool,
        boundaries: &crate::codes::EscapeBoundaries,
    ) -> ScopedSingleResult {
        let n = crate::codes::mask_with(boundaries, original).1.len();
        if crate::codes::text_key_only(original) || display_text(original).trim().is_empty() {
            return Ok(None);
        }
        self.rejected_numbered.borrow_mut().clear();
        let format = self.single_format(original, after_batch_cap);
        let mut garbage = false;
        for (name, strat) in self.strategies(n) {
            for _attempt in 0..2 {
                let tr = strat(
                    self,
                    original,
                    source_lang,
                    target_lang,
                    context,
                    format,
                    boundaries,
                )?;
                if let Some(tr) = tr {
                    let malformed = crate::codes::has_structural_garbage(
                        original,
                        &boundaries.separated(original, &tr),
                    );
                    garbage |= malformed;
                    if !tr.is_empty()
                        && !is_request_wrapper(&tr)
                        && boundaries.raw_ok(original, &tr)
                        && !malformed
                    {
                        return Ok(Some(tr));
                    }
                    if self.trace_raw {
                        telemetry::log_debug(&format!(
                            "translate_single {name} rejected: {:?}",
                            clip(&tr, 120)
                        ));
                    }
                }
            }
        }
        if garbage {
            return Err(SingleFailure::StructuralGarbage);
        }
        telemetry::log_error(
            "TranslateSingleFailed",
            &format!("could not preserve {n} code(s) in the single-string retry"),
            None,
            None,
            "translate_single",
            Some(json!({"markers": n, "string_len": original.chars().count()})),
        );
        Ok(None)
    }

    pub(super) fn strategies(&self, n: usize) -> Vec<(&'static str, SingleFn)> {
        let mut v: Vec<(&'static str, SingleFn)> = vec![("numbered", Llm::single_numbered)];
        if n > 0 && self.request_layout().code_markers == CodeMarkers::NumberedWithRawRetry {
            v.push(("plain", Llm::single_plain));
        }
        v
    }

    pub(crate) fn recheck_echo(
        &self,
        original: &str,
        source_lang: &str,
        target_lang: &str,
        context: RetryContext<'_>,
        boundaries: &crate::codes::EscapeBoundaries,
    ) -> ScopedSingleResult {
        self.single_numbered(
            original,
            source_lang,
            target_lang,
            context,
            self.single_format(original, false),
            boundaries,
        )
    }

    pub(super) fn can_guard_single(&self) -> bool {
        self.prompt_profile.is_some_and(|profile| {
            profile.single_output_guard
                && self.capabilities().tokenizer
                && self.profile_thinking_off(profile)
        })
    }

    pub(super) fn profile_thinking_off(&self, profile: &PromptProfile) -> bool {
        !profile.reasoning_used
            && (profile.reasoning_off == crate::runtime::ReasoningOff::None
                || self.profile.borrow().think_knob.is_some()
                || self.profile.borrow().thinking == Some(false))
    }

    pub(super) fn single_format(&self, original: &str, after_batch_cap: bool) -> ReplyFormat {
        match self.single_cap(original) {
            Some(cap) => ReplyFormat::GuardedSingle { cap, retry: false },
            None => ReplyFormat::Single { after_batch_cap },
        }
    }

    pub(super) fn single_cap(&self, original: &str) -> Option<u64> {
        if !self.can_guard_single() {
            return None;
        }
        let start = Instant::now();
        let cap = self
            .backend
            .count_source_tokens(&self.profile.borrow(), original)
            .map(crate::harness::output_limit);
        self.measure(|metrics| {
            metrics.tokenizer_requests += 1;
            metrics.tokenizer_seconds += start.elapsed().as_secs_f64();
        });
        if cap.is_none() {
            wire("  ⇢ could not tokenize the source line; asking without a length guard");
            activity_recovery(
                None,
                "could not tokenize the source line",
                "asking without a length guard",
                true,
            );
        }
        cap
    }

    pub(super) fn batch_cap(&self, strings: &[String]) -> Option<i64> {
        if self.batch_cap_rejected.get()
            || self
                .prompt_profile
                .is_some_and(|profile| !self.profile_thinking_off(profile))
        {
            return None;
        }
        let multiplier = match self.prompt_profile {
            Some(profile) => profile.batch_output_multiplier,
            None => self.endpoint_batch_multiplier(),
        };
        #[cfg(debug_assertions)]
        let multiplier = match std::env::var("RPGMRT_BENCH_BATCH_CAP").as_deref() {
            Ok("0") => None,
            Ok("4") => Some(4),
            _ => multiplier,
        };
        let multiplier = multiplier?;
        let source = serde_json::to_string(strings).expect("serializing text is infallible");
        let tokens = if self.capabilities().tokenizer {
            let start = Instant::now();
            let tokens = self
                .backend
                .count_source_tokens(&self.profile.borrow(), &source);
            self.measure(|metrics| {
                metrics.tokenizer_requests += 1;
                metrics.tokenizer_seconds += start.elapsed().as_secs_f64();
            });
            if tokens.is_none() {
                let reason = "could not tokenize the batch source";
                let next = "estimating the cap from UTF-8 bytes";
                wire(&format!("  ⇢ {reason} · {next}"));
                activity_recovery(None, reason, next, true);
            }
            tokens
        } else {
            None
        };
        let source_tokens = tokens.unwrap_or(source.len() as u64);
        let cap = source_tokens
            .saturating_mul(multiplier)
            .saturating_add((strings.len() as u64).saturating_mul(8))
            .saturating_add(64)
            .max(128);
        Some(i64::try_from(cap).unwrap_or(i64::MAX))
    }

    pub(super) fn endpoint_batch_multiplier(&self) -> Option<u64> {
        if self.profile.borrow().thinking != Some(false) {
            return None;
        }
        // A provider can advertise a pinned file, a canonical catalogue ID,
        // or the same name prefixed by its namespace and followed by a tag.
        let model = self.model.rsplit('/').next()?.split(':').next()?;
        let entry = crate::runtime::catalogue_models().ok()?.find(|entry| {
            model.eq_ignore_ascii_case(&entry.id)
                || model.eq_ignore_ascii_case(&entry.display_name)
                || model.eq_ignore_ascii_case(&entry.download.file_name)
        })?;
        crate::runtime::prompt_profile(&entry.prompt_profile)
            .ok()?
            .batch_output_multiplier
    }

    pub(super) fn request_single(
        &self,
        user: &str,
        native: Option<&NativeTurn<'_>>,
        original: &str,
        note: &str,
        format: ReplyFormat,
        languages: (&str, &str),
    ) -> SingleResult {
        let ask = |format| {
            self.measure(|metrics| metrics.single_requests += 1);
            self.measure_request_source([original]);
            note_next_call(note);
            self.translation_request(
                native,
                self.request_layout().text("single_system"),
                user,
                Some(self.request_layout().single_temperature()),
                None,
                format,
                languages,
            )
        };
        let mut result = ask(format);
        if let (ReplyFormat::GuardedSingle { cap, .. }, true) = (
            format,
            result.as_ref().is_err_and(|err| err.is::<OutputLoop>()),
        ) {
            let reason = "model repeated itself";
            let next = "retrying once with a higher repetition penalty";
            self.measure(|metrics| metrics.loop_guard_retries += 1);
            wire(&format!("  ⇢ {reason} · {next}"));
            activity_recovery(None, reason, next, true);
            result = ask(ReplyFormat::GuardedSingle { cap, retry: true });
        }
        match result {
            Err(error) if stopped(&error) => Err(SingleFailure::Stopped),
            Err(error) if error.is::<OutputLoop>() => Err(SingleFailure::Repeated),
            Err(error) if error.is::<SingleRequestFailed>() => Err(SingleFailure::RequestFailed(
                error.downcast_ref::<SingleRequestFailed>().unwrap().0,
            )),
            Ok(answer)
                if native
                    .and_then(|turn| turn.exchange)
                    .is_some_and(|exchange| {
                        bare(&answer).is_some_and(|answer| exchange.echoed_by(&answer))
                    }) =>
            {
                Ok(None)
            }
            Ok(answer)
                if matches!(
                    format,
                    ReplyFormat::Single {
                        after_batch_cap: true
                    }
                ) && crate::codes::is_generated_loop(&answer, original.chars().count()) =>
            {
                Err(SingleFailure::Repeated)
            }
            result => possible_refusal(result).map_err(|_| SingleFailure::Refused),
        }
    }

    pub(super) fn single_numbered(
        &self,
        original: &str,
        source_lang: &str,
        target_lang: &str,
        context: RetryContext<'_>,
        format: ReplyFormat,
        boundaries: &crate::codes::EscapeBoundaries,
    ) -> ScopedSingleResult {
        let (masked, tokens) = crate::codes::mask_with(boundaries, original);
        let text = self.single_numbered_masked(
            original,
            (&masked, &tokens),
            source_lang,
            target_lang,
            context,
            format,
        )?;
        Ok(text.and_then(|text| {
            let restored = crate::codes::unmask_with(boundaries, &text, &tokens);
            if restored.is_none() {
                self.rejected_numbered.borrow_mut().push(text);
            }
            restored
        }))
    }

    /// The ladder's numbered replies whose markers did not decode.
    pub(crate) fn take_rejected_numbered(&self) -> Vec<String> {
        std::mem::take(&mut self.rejected_numbered.borrow_mut())
    }

    /// Recovery only, after the ladder lost a line's codes: ask once more,
    /// with each run of adjacent timing codes behind a single marker. The
    /// grouped markers restore every original code in place, and a reply
    /// with one malformed marker gets the same strict repair as the ladder.
    /// With `require_groups`, ask only when the line has such a run.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn translate_single_recovery(
        &self,
        original: &str,
        source_lang: &str,
        target_lang: &str,
        context: RetryContext<'_>,
        after_batch_cap: bool,
        boundaries: &crate::codes::EscapeBoundaries,
        require_groups: bool,
    ) -> Option<crate::codes::Restored> {
        if display_text(original).trim().is_empty() {
            return None;
        }
        let (masked, tokens) = crate::codes::mask_with(boundaries, original);
        let (grouped, groups) = match crate::codes::group_timing_runs(&masked, &tokens) {
            Some(grouped) => grouped,
            None if require_groups => return None,
            None => (masked, tokens),
        };
        wire("  ⇢ codes lost on every ladder attempt · one recovery request");
        let format = self.single_format(original, after_batch_cap);
        let text = self
            .single_numbered_masked(
                original,
                (&grouped, &groups),
                source_lang,
                target_lang,
                context,
                format,
            )
            .ok()
            .flatten()?;
        let tr = crate::codes::unmask_with(boundaries, &text, &groups).or_else(|| {
            crate::codes::repair_one_marker(&text, groups.len())
                .and_then(|text| crate::codes::unmask_with(boundaries, &text, &groups))
        })?;
        let malformed =
            crate::codes::has_structural_garbage(original, &boundaries.separated(original, &tr));
        (!tr.is_empty()
            && !is_request_wrapper(&tr)
            && boundaries.raw_ok(original, &tr)
            && !malformed)
            .then_some(tr)
    }

    pub(super) fn single_numbered_masked(
        &self,
        original: &str,
        (masked, tokens): (&str, &[String]),
        source_lang: &str,
        target_lang: &str,
        context: RetryContext<'_>,
        format: ReplyFormat,
    ) -> std::result::Result<Option<String>, SingleFailure> {
        let layout = self.request_layout();
        let user = layout.render(
            "single_numbered_user",
            &[
                ("src", source_lang),
                ("tgt", target_lang),
                ("count", &tokens.len().to_string()),
                ("SINGLE_NUMBERED_RULE", layout.text("single_numbered_rule")),
                ("SINGLE_OUTPUT_RULE", layout.text("single_output_rule")),
                ("text", masked),
            ],
        );
        let raw = self.single_turn(
            user,
            masked,
            original,
            (source_lang, target_lang),
            context,
            "one string · numbered placeholders",
            format,
        )?;
        Ok(raw.as_deref().and_then(bare))
    }

    pub(super) fn single_plain(
        &self,
        original: &str,
        source_lang: &str,
        target_lang: &str,
        context: RetryContext<'_>,
        format: ReplyFormat,
        boundaries: &crate::codes::EscapeBoundaries,
    ) -> ScopedSingleResult {
        let tokens = crate::codes::mask_with(boundaries, original).1;
        let code_list = if tokens.is_empty() {
            "(none)".to_string()
        } else {
            tokens.join(", then ")
        };
        let layout = self.request_layout();
        let heart = if original.contains('♥') {
            layout.text("heart_note")
        } else {
            ""
        };
        let user = layout.render(
            "single_raw_user",
            &[
                ("src", source_lang),
                ("tgt", target_lang),
                ("codes", &code_list),
                ("heart", heart),
                ("SINGLE_PLAIN_RULE", layout.text("single_plain_rule")),
                ("SINGLE_OUTPUT_RULE", layout.text("single_output_rule")),
                ("text", original),
            ],
        );
        let raw = self.single_turn(
            user,
            original,
            original,
            (source_lang, target_lang),
            context,
            "one string · the codes themselves",
            format,
        )?;
        Ok(raw
            .as_deref()
            .and_then(bare)
            .map(|text| boundaries.restore_raw(text)))
    }
    #[allow(clippy::too_many_arguments)]
    pub(super) fn single_turn(
        &self,
        mut user: String,
        text: &str,
        original: &str,
        (source, target): (&str, &str),
        context: RetryContext<'_>,
        note: &str,
        format: ReplyFormat,
    ) -> SingleResult {
        let layout = self.request_layout();
        if let (SingleContext::UserBlock, Some(context)) = (layout.single_context, context.adjacent)
        {
            user.push_str(&layout.render("single_context", &[("context", context)]));
        }
        if layout.single_input == SingleInput::InstructedText {
            return self.request_single(&user, None, original, note, format, (source, target));
        }
        let Ok(input) = self.translation_input(&[text]) else {
            return Ok(None);
        };
        let adjacent = context
            .adjacent
            .filter(|_| layout.single_context == SingleContext::TemplateKwarg);
        // An unsupported language pair already failed the line's first request.
        let Ok(native) = self.native_turn(
            input.clone(),
            source,
            target,
            adjacent,
            &[],
            true,
            context.exchange,
        ) else {
            return Ok(None);
        };
        if layout.answer == RequestAnswer::JsonArray {
            let answer = self.request_single(
                &input,
                native.as_ref(),
                original,
                note,
                ReplyFormat::SingleArray,
                (source, target),
            )?;
            return Ok(answer.and_then(|raw| {
                let mut rows = parse_json_array(&raw).ok()?;
                (rows.len() == 1).then(|| rows.remove(0))
            }));
        }
        self.request_single(
            &input,
            native.as_ref(),
            original,
            note,
            format,
            (source, target),
        )
    }
}
