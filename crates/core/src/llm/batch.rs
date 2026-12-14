//! Batch and scene translation, splitting, and line-level recovery.
//!
//! Sends scene batches, verifies array lengths and code integrity, recovers
//! length mismatches via numbered-line retries and tail re-submission, and
//! bisects batches on output caps or persistent mismatches.

use super::decode::{
    expected_envelope, failed_rows, has_generated_loop, parse_json_array, plain_answer,
};
use super::prompt::ScenePrompt;
use super::wire::{
    activity_recovery, clip, note_next_call, stopped, wire, BadRequest, ServiceRefusal,
    TranslationStopped, RAW_CHARS,
};
use super::{
    possible_refusal, BatchOutputLoop, BatchRequest, FirstBatchReply, Llm, OutputLoop, ReplyFormat,
    SceneReplies, SingleFailure,
};
use crate::activity;
use crate::codes::{display_text, is_request_wrapper};
use crate::runtime::{Instructions, RequestAnswer};
use crate::telemetry;
use anyhow::{anyhow, bail, Result};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

impl Llm {
    /// Translate a list of strings; translations come back in the same order.
    ///
    /// "contexts" holds short adjacency strings ("before: ... | after: ...")
    /// that tell the model what surrounds each line; glossary and decisions
    /// keep names and previously accepted renderings stable across thousands of
    /// lines. A length mismatch is recovered, never ignored: numbered-line
    /// protocol first, then accept-the-head-and-resubmit-the-tail, then split.
    // Keep the public batch signature, whose context inputs are independently optional or empty.
    #[allow(clippy::too_many_arguments)]
    pub fn translate_batch(
        &self,
        strings: &[String],
        source_lang: &str,
        target_lang: &str,
        contexts: Option<&[String]>,
        glossary: &[(String, String)],
        decisions: &[(String, String)],
        depth: u32,
    ) -> Result<Vec<String>> {
        self.translate_scene(
            strings,
            source_lang,
            target_lang,
            contexts,
            glossary,
            decisions,
            ScenePrompt::default(),
            depth,
        )?
        .into_iter()
        .enumerate()
        .map(|(index, answer)| {
            if let Some(answer) = answer? {
                return Ok(answer);
            }
            match self.translate_single_recovering(
                &strings[index],
                source_lang,
                target_lang,
                contexts
                    .and_then(|rows| rows.get(index))
                    .map(String::as_str),
                true,
            ) {
                Ok(Some(answer)) => Ok(answer),
                Ok(None) | Err(SingleFailure::Repeated) => Err(OutputLoop.into()),
                Err(SingleFailure::StructuralGarbage) => Err(anyhow!("structural garbage")),
                Err(SingleFailure::RequestFailed(reason)) => Err(anyhow!(reason)),
                Err(SingleFailure::Refused) => Err(ServiceRefusal.into()),
                Err(SingleFailure::Stopped) => Err(TranslationStopped.into()),
            }
        })
        .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn translate_scene(
        &self,
        strings: &[String],
        source_lang: &str,
        target_lang: &str,
        contexts: Option<&[String]>,
        glossary: &[(String, String)],
        decisions: &[(String, String)],
        scene: ScenePrompt<'_>,
        depth: u32,
    ) -> Result<SceneReplies> {
        if let Some(refusal) = self
            .prompt_profile
            .and_then(|profile| profile.pair_refusal(source_lang, target_lang))
        {
            bail!(refusal);
        }
        if depth == 0 {
            self.measure(|metrics| metrics.first_batch_reply = None);
        }
        self.translate_scene_recovering(
            BatchRequest {
                strings,
                source_lang,
                target_lang,
                contexts,
                glossary,
                decisions,
                scene,
            },
            depth,
            true,
        )
    }

    pub(super) fn translate_scene_recovering(
        &self,
        batch: BatchRequest<'_>,
        depth: u32,
        split_on_cap: bool,
    ) -> Result<SceneReplies> {
        if !self.capabilities().batch_of_lines && batch.strings.len() > 1 {
            let replies = (0..batch.strings.len()).map(|index| {
                self.translate_scene_recovering(batch.rows(index..index + 1, true), depth, false)?
                    .pop()
                    .expect("one line has one result")
            });
            return Ok(replies.collect());
        }
        let result = self.translate_scene_request(batch, depth, split_on_cap);
        let reason = match &result {
            Err(error) if error.is::<BatchOutputLoop>() => "batch output cap hit",
            Err(error) if !split_on_cap && error.is::<OutputLoop>() => "model repeated itself",
            _ => return result,
        };
        if !split_on_cap || batch.strings.len() < 2 {
            let next = "re-asking the affected lines one at a time";
            wire(&format!("  ⇢ {reason} · {next}"));
            activity_recovery(None, reason, next, true);
            return Ok(batch.strings.iter().map(|_| Ok(None)).collect());
        }
        let next = "retrying as two half-size batches";
        wire(&format!("  ⇢ {reason} · {next}"));
        activity_recovery(None, reason, next, true);
        self.translate_split(batch, depth, true, false)
    }

    pub(super) fn translate_scene_request(
        &self,
        batch: BatchRequest<'_>,
        depth: u32,
        split_on_cap: bool,
    ) -> Result<SceneReplies> {
        let BatchRequest {
            strings,
            source_lang,
            target_lang,
            ..
        } = batch;
        // Skip the API call only when EVERY masked string is pure control code.
        // Language-agnostic: an all-English batch MUST still be translated when
        // the target is another language.
        if strings.iter().all(|s| display_text(s).trim().is_empty()) {
            return Ok(strings
                .iter()
                .cloned()
                .map(|answer| Ok(Some(answer)))
                .collect());
        }

        let native = self.scene_native_turn(batch)?;
        let (system, user) = match native {
            Some(_) => (String::new(), String::new()),
            None => self.scene_messages(batch)?,
        };
        let cap = self.batch_cap(strings);
        self.measure_request_source(strings.iter().map(String::as_str));
        note_next_call(&format!("batch of {}", strings.len()));
        let mut raw = match self.translation_request(
            native.as_ref(),
            &system,
            &user,
            None,
            cap,
            ReplyFormat::Batch(strings.len()),
            (source_lang, target_lang),
        ) {
            Err(e) if depth < 6 && strings.len() > 1 && e.is::<BadRequest>() => {
                // Some servers report an oversized context with a bare 400.
                // A smaller batch can fit, with the same acceptance checks.
                wire(&format!(
                    "  ⇢ splitting the rejected batch of {} strings",
                    strings.len()
                ));
                activity_recovery(
                    None,
                    "server rejected the batch",
                    "splitting it into smaller batches",
                    true,
                );
                return self.translate_split(batch, depth, false, split_on_cap);
            }
            other => other?,
        };
        let plain_reply = self.request_layout().answer == RequestAnswer::Plain;
        let parse = |raw: &str| match plain_reply {
            true => plain_answer(raw),
            false => parse_json_array(raw),
        };
        let mut parsed = parse(&raw);
        if depth == 0 {
            self.measure(|metrics| {
                metrics.first_batch_reply = Some(FirstBatchReply {
                    expected_envelope: if plain_reply {
                        parsed.is_ok()
                    } else {
                        expected_envelope(&raw, metrics.last_response_wrapped)
                    },
                    answers: parsed.as_ref().cloned().unwrap_or_default(),
                });
            });
        }
        let looping = has_generated_loop(&raw, strings);
        let singleton_wrapper = strings.len() == 1 && parsed.is_err() && is_request_wrapper(&raw);
        if looping || singleton_wrapper {
            let (reason, instruction, format) = if looping {
                self.measure(|metrics| metrics.loop_guard_retries += 1);
                (
                    "model repeated itself",
                    self.request_layout().text("batch_loop_retry"),
                    ReplyFormat::RepeatBatch(strings.len()),
                )
            } else {
                (
                    "model echoed the translation request wrapper",
                    self.request_layout().text("batch_wrapper_retry"),
                    ReplyFormat::Batch(strings.len()),
                )
            };
            let next = "retrying the batch once";
            wire(&format!("  ⇢ {reason} · {next}"));
            activity_recovery(None, reason, next, true);
            let retry_system = format!("{system}\n{instruction}");
            note_next_call(&format!(
                "batch of {} · malformed answer retry",
                strings.len()
            ));
            raw = self.translation_request(
                native.as_ref(),
                &retry_system,
                &user,
                None,
                cap,
                format,
                (source_lang, target_lang),
            )?;
            if has_generated_loop(&raw, strings) {
                if !split_on_cap {
                    return Err(OutputLoop.into());
                }
                let reason = "model repeated itself";
                activity_recovery(
                    None,
                    reason,
                    "leaving this batch for the next Translate",
                    false,
                );
                bail!("{reason}");
            }
            parsed = parse(&raw);
        }
        let arr = match parsed {
            Ok(a) => a,
            Err(e) => {
                let wrapped = is_request_wrapper(&raw);
                let e = if wrapped {
                    anyhow!("model echoed the translation request wrapper")
                } else {
                    e
                };
                let detail = if self.trace_raw {
                    format!("{e} · answer: {}", clip(&raw, 200))
                } else {
                    e.to_string()
                };
                telemetry::log_error("ParseFailed", &detail, None, None, "translate_batch", None);
                wire(&format!(
                    "  ⇢ no array in the answer ({e}) · said: {}",
                    clip(&raw, RAW_CHARS)
                ));
                if wrapped && strings.len() == 1 {
                    activity_recovery(
                        None,
                        "model echoed the translation request wrapper",
                        "leaving this line for the next Translate",
                        false,
                    );
                    return Err(e);
                }
                Vec::new()
            }
        };
        if arr.len() == strings.len() {
            self.note_batch_time(strings.len());
            let exchange = native.as_ref().and_then(|turn| turn.exchange);
            return Ok(arr
                .into_iter()
                .map(|answer| {
                    Ok(
                        (!exchange.is_some_and(|exchange| exchange.echoed_by(&answer)))
                            .then_some(answer),
                    )
                })
                .collect());
        }
        wire(&format!(
            "  ⇢ {} answers for {} strings: {}",
            arr.len(),
            strings.len(),
            clip(&raw, RAW_CHARS),
        ));

        telemetry::log_debug(&format!(
            "translate_batch depth={depth} MISMATCH: expected {}, got {}",
            strings.len(),
            arr.len()
        ));
        let activity_mismatch = || format!("{} answers for {} strings", arr.len(), strings.len());
        // Rung 2: an explicit index protocol makes positional drift impossible.
        if strings.len() > 1 && arr.is_empty() {
            if activity::session().is_some() {
                activity_recovery(
                    None,
                    &activity_mismatch(),
                    "retrying with numbered lines",
                    true,
                );
            }
            self.measure(|metrics| metrics.numbered_retries += 1);
            if let Some(lined) =
                self.translate_via_lines(strings, source_lang, target_lang, &system, cap)?
            {
                return Ok(lined.into_iter().map(|answer| Ok(Some(answer))).collect());
            }
        }
        // Fewer answers than lines from a reply that was not cut off: a line
        // was dropped or two were merged somewhere, and every answer after it
        // sits on the wrong line. Nothing in the array says where, so ask
        // again with an index on every line, or in halves.
        let cut_off = self.last_finish.borrow().as_str() == "length";
        if !arr.is_empty() && arr.len() < strings.len() && !cut_off && strings.len() > 1 {
            if activity::session().is_some() {
                activity_recovery(
                    None,
                    &activity_mismatch(),
                    "retrying with numbered lines",
                    true,
                );
            }
            self.measure(|metrics| metrics.numbered_retries += 1);
            if let Some(lined) =
                self.translate_via_lines(strings, source_lang, target_lang, &system, cap)?
            {
                return Ok(lined.into_iter().map(|answer| Ok(Some(answer))).collect());
            }
            if depth < 6 {
                return self.translate_split(batch, depth, false, split_on_cap);
            }
            return Ok(strings.iter().map(|_| Ok(None)).collect());
        }
        // A reply cut off by the output limit stops early but in order:
        // accept the head and re-send the untouched tail as its own batch,
        // instead of silently keeping originals.
        if !arr.is_empty() && arr.len() < strings.len() {
            if depth < 6 {
                if activity::session().is_some() {
                    activity_recovery(
                        None,
                        &activity_mismatch(),
                        "accepting the head and retrying the missing tail",
                        true,
                    );
                }
                self.measure(|metrics| metrics.tail_retries += 1);
                let tail = batch.rows(arr.len()..strings.len(), false);
                let mut out: Vec<_> = arr.into_iter().map(|answer| Ok(Some(answer))).collect();
                match self.translate_scene_recovering(tail, depth + 1, split_on_cap) {
                    Ok(answers) => out.extend(answers),
                    Err(error) => out.extend(failed_rows(tail.strings.len(), error)),
                }
                return Ok(out);
            }
            let mut out = arr.clone();
            while out.len() < strings.len() {
                out.push(strings[out.len()].clone());
            }
            return Ok(out.into_iter().map(|answer| Ok(Some(answer))).collect());
        }
        if depth < 6 && strings.len() > 1 {
            if activity::session().is_some() {
                activity_recovery(
                    None,
                    &activity_mismatch(),
                    "splitting into smaller batches",
                    true,
                );
            }
            return self.translate_split(batch, depth, false, split_on_cap);
        }
        if activity::session().is_some() {
            activity_recovery(None, &activity_mismatch(), "giving up on this batch", false);
        }
        bail!(
            "bad array length {} for {} strings",
            arr.len(),
            strings.len()
        )
    }

    pub(super) fn translate_split(
        &self,
        batch: BatchRequest<'_>,
        depth: u32,
        cap_recovery: bool,
        split_on_cap: bool,
    ) -> Result<SceneReplies> {
        self.measure(|metrics| metrics.splits += 1);
        let end = batch.strings.len();
        let middle = end / 2;
        if let Some(pool) = self
            .pool
            .borrow()
            .clone()
            .filter(|_| middle > 0 && end > middle)
        {
            let right_owned = batch.rows(middle..end, cap_recovery).to_owned_request();
            let right_worker = self.sub_worker();
            let claimed = Arc::new(AtomicBool::new(false));
            let done = Arc::new((
                std::sync::Mutex::new(None::<std::thread::Result<(Result<SceneReplies>, Llm)>>),
                std::sync::Condvar::new(),
            ));
            let task_claimed = Arc::clone(&claimed);
            let task_done = Arc::clone(&done);
            pool.push_subtask(Box::new(move || {
                if task_claimed.swap(true, Ordering::AcqRel) {
                    return;
                }
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let res = right_worker.translate_scene_recovering(
                        right_owned.as_request(),
                        depth + 1,
                        split_on_cap,
                    );
                    (res, right_worker)
                }));
                let (lock, cvar) = &*task_done;
                *lock.lock().expect("split subtask result") = Some(result);
                cvar.notify_one();
            }));

            let left_half = batch.rows(0..middle, cap_recovery);
            let left_res = self.translate_scene_recovering(left_half, depth + 1, split_on_cap);
            let wait_right = || {
                let (lock, cvar) = &*done;
                let mut guard = lock.lock().expect("split subtask wait");
                let result = loop {
                    if let Some(res) = guard.take() {
                        break res;
                    }
                    guard = cvar.wait(guard).expect("split subtask condvar");
                };
                let (res, worker) = result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                self.absorb_worker(&worker);
                res
            };

            let mut out = Vec::with_capacity(end);
            match left_res {
                Ok(answers) => out.extend(answers),
                Err(error) if cap_recovery || stopped(&error) => {
                    out.extend(failed_rows(left_half.strings.len(), error));
                }
                Err(error) => {
                    if claimed.swap(true, Ordering::AcqRel) {
                        let _ = wait_right();
                    }
                    return Err(error);
                }
            }
            let right_res = if !claimed.swap(true, Ordering::AcqRel) {
                self.translate_scene_recovering(
                    batch.rows(middle..end, cap_recovery),
                    depth + 1,
                    split_on_cap,
                )
            } else {
                wait_right()
            };
            match right_res {
                Ok(answers) => out.extend(answers),
                Err(error) => {
                    // Keep complete replies from the first half in their slots.
                    out.extend(failed_rows(end - middle, error));
                }
            }
            return Ok(out);
        }
        let mut out = Vec::with_capacity(end);
        for range in [0..middle, middle..end] {
            let half = batch.rows(range, cap_recovery);
            match self.translate_scene_recovering(half, depth + 1, split_on_cap) {
                Ok(answers) => out.extend(answers),
                Err(error) if cap_recovery || !out.is_empty() || stopped(&error) => {
                    // Keep complete replies from earlier halves in their slots.
                    out.extend(failed_rows(half.strings.len(), error));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(out)
    }

    /// Each row carries a JSON string so tabs and newlines cannot end a row.
    pub(super) fn translate_via_lines(
        &self,
        strings: &[String],
        source_lang: &str,
        target_lang: &str,
        system: &str,
        cap: Option<i64>,
    ) -> Result<Option<Vec<String>>> {
        if matches!(
            self.request_layout().instructions,
            Instructions::None | Instructions::NativeTemplate
        ) {
            // This recovery needs instructions. The
            // caller splits the batch instead.
            return Ok(None);
        }
        let numbered = strings
            .iter()
            .enumerate()
            .map(|(i, s)| Some(format!("{i}\t{}", serde_json::to_string(s).ok()?)))
            .collect::<Option<Vec<_>>>()
            .expect("serializing a string is infallible")
            .join("\n");
        let layout = self.request_layout();
        let user = layout.render(
            "numbered_batch_user",
            &[
                ("src", source_lang),
                ("tgt", target_lang),
                ("NUMBERED_FORMAT", layout.text("numbered_format")),
                ("count", &strings.len().to_string()),
                ("rows", &numbered),
            ],
        );
        let system = format!("{system}\n{}", layout.text("numbered_recovery"));
        self.measure_request_source(strings.iter().map(String::as_str));
        note_next_call(&format!(
            "batch of {} · numbered-line recovery",
            strings.len()
        ));
        let result = self.chat_request(
            &system,
            &user,
            None,
            cap,
            "translate",
            None,
            ReplyFormat::Numbered(strings.len()),
        );
        if result
            .as_ref()
            .is_err_and(|error| error.is::<BatchOutputLoop>() || stopped(error))
        {
            return result.map(|_| None);
        }
        let Some(raw) = possible_refusal(result)? else {
            return Ok(None);
        };
        let mut out = Vec::with_capacity(strings.len());
        for line in raw.lines() {
            let Some((num, text)) = line.split_once('\t') else {
                continue;
            };
            if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let index = out.len();
            let Some(source) = strings
                .get(index)
                .filter(|_| num.parse::<usize>() == Ok(index))
            else {
                return Ok(None);
            };
            let translated = if text.trim_start().starts_with('"') || source.contains(['\n', '\r'])
            {
                let Ok(translated) = serde_json::from_str::<String>(text) else {
                    return Ok(None);
                };
                translated
            } else {
                text.to_string()
            };
            out.push(translated);
        }
        if out.len() != strings.len() {
            return Ok(None);
        }
        self.note_batch_time(strings.len());
        Ok(Some(out))
    }
}
