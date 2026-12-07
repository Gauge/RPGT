//! HTTP request execution and the retry/fallback ladder (`Llm::post`).
//!
//! Handles transport retries, rate limits, reasoning empty-reply ladders,
//! batch/single-line token cap rejections, service refusals, and loop guards.

use super::backend::BackendRequest;
use super::wire::{
    activity_recovery, activity_request, activity_response, clip, failure_line, finish_reason,
    request_line, response_line, retry_delay, service_refused, take_note, wait_for_rate_limit,
    wait_for_retry, wire, BadRequest, ServiceRefusal, RAW_CHARS, WIRE,
};
use super::{BatchOutputLoop, Llm, OutputLoop, ReplyFormat, SingleRequestFailed};
use crate::telemetry::{self, log_api_call};
use anyhow::{anyhow, ensure, Result};
use serde_json::{json, Map, Value};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

impl Llm {
    /// Send a request with the retry ladder: a 400
    /// demotes the knob that caused it, an empty reply at a token limit raises
    /// the limit, transport errors back off and retry.
    pub(super) fn post(
        &self,
        mut body: Value,
        format: ReplyFormat,
        languages: Option<(&str, &str)>,
    ) -> Result<String> {
        let caps = self.capabilities();
        BackendRequest {
            body: &body,
            languages,
        }
        .validate(&caps)?;
        let profile = self.profile.borrow();
        let url = self.backend.request_address(&profile);
        drop(profile);
        let mut retries = 0u32;
        let mut last_err = String::new();
        let mut status: Option<u16> = None;
        let mut bad_request = false;
        let mut single_timed_out = false;
        let mut retried_without_single_cap = false;
        let mut request_bytes = 0usize;
        // The wall clock of the *whole* logical call, retries included. The
        // per-attempt clock is what a successful call reports, which meant a
        // batch that timed out three times at ten minutes each entered the ledger
        // as `duration_seconds: 0.0` — half an hour of a run that no report could
        // account for. Failures now report what the wait actually cost.
        let t_all = Instant::now();
        // Named by whoever asked for this call ("batch of 10 · stage batch");
        // taken once so every attempt of the same call carries the label.
        let note = take_note();
        // A rejected optional cap gets an uncapped replay even after the
        // regular transport retry budget has been used.
        for attempt in 0..=4u32 {
            let last_attempt = 3 + u32::from(retried_without_single_cap);
            if attempt > last_attempt {
                break;
            }
            // Recovery calls also enter on attempt zero. A stopped request
            // leaves its rows pending while earlier replies can still be saved.
            wait_for_retry(Duration::ZERO, false)?;
            let can_retry = attempt < last_attempt && !single_timed_out;
            if let Some(cooldown) = &self.cooldown {
                while let Some(delay) = cooldown.remaining() {
                    ensure!(
                        delay <= Duration::from_secs(self.timeout.min(60)),
                        "rate limit: Retry-After exceeds the retry limit"
                    );
                    wait_for_rate_limit(delay.min(Duration::from_secs(1)))?;
                }
            }
            let format = if matches!(format, ReplyFormat::GuardedSingle { .. })
                && !self.can_guard_single()
            {
                // A previous HTTP attempt may have demoted the thinking-off knob.
                body.as_object_mut()
                    .expect("chat request object")
                    .remove("max_tokens");
                ReplyFormat::Single {
                    after_batch_cap: false,
                }
            } else {
                format
            };
            if format.batch_rows().is_some()
                && self
                    .prompt_profile
                    .is_some_and(|profile| !self.profile_thinking_off(profile))
            {
                body.as_object_mut()
                    .expect("chat request object")
                    .remove("max_tokens");
            }
            let external_single_cap = format.is_single()
                && !retried_without_single_cap
                && body.get("max_tokens").is_none()
                && self.backend.external_single_cap_enabled();
            if external_single_cap {
                body["max_tokens"] = json!(8_000);
            }
            self.measure(|metrics| {
                metrics.http_attempts += 1;
                metrics.http_retries += usize::from(attempt > 0);
                metrics.last_reply_measured = false;
            });
            let t0 = Instant::now();
            request_bytes = serde_json::to_string(&body).map(|s| s.len()).unwrap_or(0);
            let nth = WIRE.with(|wire| wire.borrow().calls.fetch_add(1, Ordering::Relaxed) + 1);
            // Out before the request: when a call is sitting there at ninety
            // seconds, this is the only line that says what it is waiting for.
            wire(&request_line(
                nth,
                &self.model,
                &body,
                request_bytes,
                attempt,
                self.timeout,
                note.as_deref(),
            ));
            let batch_size = format.batch_rows().unwrap_or(1);
            let batch_cap = format
                .batch_rows()
                .and_then(|_| body["max_tokens"].as_u64());
            let id = activity_request(
                batch_size,
                request_bytes,
                self.timeout,
                attempt,
                note.as_deref(),
            );
            let request = BackendRequest {
                body: &body,
                languages,
            };
            let response = self
                .backend
                .translate(&self.profile.borrow(), request, self.timeout);
            if external_single_cap {
                body.as_object_mut()
                    .expect("chat request object")
                    .remove("max_tokens");
            }
            if let Ok(response) = &response {
                if external_single_cap
                    && matches!(response.status, 400 | 422)
                    && response
                        .raw
                        .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                        .any(|word| word.eq_ignore_ascii_case("max_tokens"))
                {
                    activity_response(id, Some(response.status), t0.elapsed().as_secs_f64(), None);
                    self.backend
                        .reject_external_single_cap(&self.profile.borrow());
                    let reason = "server rejected the single-line max_tokens limit";
                    activity_recovery(id, reason, "retrying without the limit", true);
                    wire(&format!("  ⇢ {reason}; retrying without the limit"));
                    retried_without_single_cap = true;
                    retries += 1;
                    continue;
                }
                if let Some(delay) = response.retry_after {
                    self.pressure.store(true, Ordering::Relaxed);
                    if let Some(cooldown) = &self.cooldown {
                        cooldown.defer(delay);
                    }
                }
            }
            match response {
                Ok(r) if (200..300).contains(&r.status) => {
                    status = Some(r.status);
                    let data = match r.completion() {
                        Ok(v) => v,
                        Err(e) => {
                            activity_response(id, status, t0.elapsed().as_secs_f64(), None);
                            last_err = format!("bad JSON from API: {e}");
                            let then = if can_retry { "retrying" } else { "giving up" };
                            activity_recovery(id, &last_err, then, can_retry);
                            wire(&failure_line(t0.elapsed().as_secs_f64(), &last_err, then));
                            wire(&format!("  ⇢ body: {}", clip(&r.raw, RAW_CHARS)));
                            if can_retry {
                                retries += 1;
                                continue;
                            }
                            break;
                        }
                    };
                    activity_response(id, status, t0.elapsed().as_secs_f64(), Some(&data));
                    let usage = &data["usage"];
                    let timings = &data["timings"];
                    let cached = timings["cache_n"]
                        .as_u64()
                        .or_else(|| usage["prompt_tokens_details"]["cached_tokens"].as_u64());
                    let prompt_ms = timings["prompt_ms"].as_f64();
                    let completion_ms = timings["predicted_ms"].as_f64();
                    let finish = finish_reason(&data);
                    let output_loop =
                        format.output_loop(finish, usage["completion_tokens"].as_u64());
                    let batch_cap_hit = batch_cap.is_some_and(|cap| {
                        finish == "length"
                            || usage["completion_tokens"]
                                .as_u64()
                                .is_some_and(|n| n >= cap)
                    });
                    let single_truncated = finish == "length" && format.is_single();
                    self.measure(|metrics| {
                        metrics.prompt_tokens = metrics
                            .prompt_tokens
                            .saturating_add(usage["prompt_tokens"].as_u64().unwrap_or(0));
                        metrics.cached_prompt_tokens = metrics
                            .cached_prompt_tokens
                            .saturating_add(cached.unwrap_or(0));
                        metrics.prompt_seconds += prompt_ms.unwrap_or(0.0) / 1000.0;
                        metrics.completion_seconds += completion_ms.unwrap_or(0.0) / 1000.0;
                        if let Some(tokens) = usage["completion_tokens"].as_u64() {
                            metrics.replies_with_completion_tokens += 1;
                            metrics.completion_tokens =
                                metrics.completion_tokens.saturating_add(tokens);
                            if let Some((source_tokens, rows)) = metrics.request_source {
                                metrics.last_reply_measured = true;
                                metrics.measured_lengths.push(crate::harness::Attempt {
                                    seconds: t0.elapsed().as_secs_f64(),
                                    source_tokens: Some(source_tokens),
                                    completion_tokens: Some(tokens),
                                    prompt_tokens: usage["prompt_tokens"].as_u64(),
                                    prompt_tokens_processed: timings["prompt_n"].as_u64(),
                                    prompt_tokens_cached: cached,
                                    context_truncated: finish == "length",
                                    loop_guard_hit: output_loop || batch_cap_hit,
                                    rows,
                                    ..Default::default()
                                });
                            }
                        }
                        metrics.total_tokens = metrics
                            .total_tokens
                            .saturating_add(usage["total_tokens"].as_u64().unwrap_or(0));
                    });
                    if service_refused(&data) {
                        activity_recovery(
                            id,
                            &ServiceRefusal.to_string(),
                            "leaving it for the next Translate",
                            false,
                        );
                        wire(&ServiceRefusal.to_string());
                        return Err(ServiceRefusal.into());
                    }
                    let choice = data.get("choices").and_then(|c| c.get(0));
                    let content = choice
                        .and_then(|c| c.get("message"))
                        .and_then(|m| m.get("content"))
                        .and_then(|c| c.as_str())
                        .unwrap_or("")
                        .to_string();
                    if content.is_empty() && !output_loop && !batch_cap_hit && !single_truncated {
                        let mt = body.get("max_tokens").and_then(|m| m.as_i64());
                        // A reasoning model can spend the whole token budget on
                        // its thinking pass and stop with empty content: give it
                        // room rather than dropping the call.
                        if let Some(mt) = mt.filter(|_| finish == "length" && can_retry) {
                            let new_mt = (mt * 8).max(1024);
                            telemetry::log_debug(&format!(
                                "empty content at max_tokens={} (reasoning model), retrying with {new_mt}",
                                mt
                            ));
                            wire(&format!(
                                "  ⇢ empty content at max_tokens {} with finish_reason length — \
                                 the thinking pass took the whole budget, raising it to {new_mt}",
                                mt
                            ));
                            wire(&format!("  ⇢ body: {}", clip(&r.raw, RAW_CHARS)));
                            activity_recovery(
                                id,
                                "reasoning used the entire token budget",
                                "raising the budget and retrying",
                                true,
                            );
                            body.as_object_mut()
                                .unwrap()
                                .insert("max_tokens".into(), json!(new_mt));
                            retries += 1;
                            continue;
                        }
                        last_err = format!("empty content from API (finish_reason {finish})");
                        activity_recovery(id, &last_err, "giving up on this call", false);
                        wire(&failure_line(
                            t0.elapsed().as_secs_f64(),
                            &last_err,
                            "giving up",
                        ));
                        wire(&format!("  ⇢ body: {}", clip(&r.raw, RAW_CHARS)));
                        break;
                    }
                    let duration = t0.elapsed().as_secs_f64();
                    let usage = data.get("usage").cloned().unwrap_or(Value::Null);
                    *self.last_call.borrow_mut() = Some((duration, usage.clone()));
                    *self.last_finish.borrow_mut() = finish.to_owned();
                    // The ledger line: what the wait cost, and why the model
                    // stopped. `length` here means the answer was cut short.
                    wire(&response_line(
                        r.status,
                        duration,
                        r.raw.len(),
                        Some(&usage),
                        finish,
                    ));
                    if self.trace_raw {
                        wire(&format!("  ⇢ raw response: {}", clip(&r.raw, RAW_CHARS)));
                    }
                    let mut timing_fields = Map::new();
                    if matches!(finish, "stop" | "length" | "content_filter" | "tool_calls") {
                        timing_fields.insert("finish_reason".into(), json!(finish));
                    }
                    if let Some(label) = &note {
                        timing_fields.insert("purpose".into(), json!(label));
                    }
                    if let Some(tokens) = cached {
                        timing_fields.insert("cached_prompt_tokens".into(), json!(tokens));
                    }
                    if let Some(ms) = prompt_ms {
                        timing_fields.insert("prompt_ms".into(), json!(ms));
                    }
                    if let Some(ms) = completion_ms {
                        timing_fields.insert("completion_ms".into(), json!(ms));
                    }
                    if let Some(cap) = batch_cap {
                        timing_fields.insert("batch_output_cap".into(), json!(cap));
                        timing_fields.insert("batch_cap_hit".into(), json!(batch_cap_hit));
                    }
                    log_api_call(
                        &url,
                        "POST",
                        Some(r.status),
                        request_bytes,
                        r.raw.len(),
                        duration,
                        true,
                        None,
                        &self.model,
                        Some(&usage),
                        retries,
                        Some(timing_fields),
                    );
                    if batch_cap_hit {
                        self.measure(|metrics| metrics.batch_cap_hits += 1);
                        let reason = format!(
                            "batch output cap hit ({batch_size} strings, max_tokens {})",
                            batch_cap.expect("cap hit")
                        );
                        wire(&format!("  ⇢ {reason}; discarding the reply"));
                        activity_recovery(id, &reason, "discarding the reply", true);
                        return Err(BatchOutputLoop.into());
                    }
                    if output_loop {
                        return Err(OutputLoop.into());
                    }
                    if single_truncated {
                        let reason = "single-line answer exceeded the model context";
                        activity_recovery(id, reason, "discarding the reply", false);
                        return Err(SingleRequestFailed(reason).into());
                    }
                    return Ok(content);
                }
                Ok(r) => {
                    status = Some(r.status);
                    activity_response(id, status, t0.elapsed().as_secs_f64(), None);
                    if (400..500).contains(&r.status)
                        && serde_json::from_str::<Value>(&r.raw)
                            .is_ok_and(|data| service_refused(&data))
                    {
                        activity_recovery(
                            id,
                            &ServiceRefusal.to_string(),
                            "leaving it for the next Translate",
                            false,
                        );
                        wire(&ServiceRefusal.to_string());
                        return Err(ServiceRefusal.into());
                    }
                    let mut status_error = format!("http {}", r.status);
                    let timeout = format.is_single() && matches!(r.status, 408 | 504);
                    single_timed_out |= timeout;
                    let resource_error = self.backend.resource_error(&r.raw);
                    if matches!(r.status, 400 | 422)
                        && batch_cap.is_some()
                        && rejects_batch_cap(&r.raw)
                    {
                        self.batch_cap_rejected.set(true);
                        body.as_object_mut()
                            .expect("chat request object")
                            .remove("max_tokens");
                        let reason = "server does not accept max_tokens";
                        activity_recovery(id, reason, "retrying without a batch cap", true);
                        wire(&format!("  ⇢ {reason}; retrying without a batch cap"));
                        retries += 1;
                        continue;
                    }
                    let demoted = r.status == 400
                        && !resource_error
                        && !matches!(format, ReplyFormat::Constrained)
                        && self.backend.demote_rejected_knobs(
                            &mut self.profile.borrow_mut(),
                            &mut body,
                            self.batch_worker,
                        );
                    let rate_limited = r.status == 429;
                    let retry_delay = (timeout
                        || rate_limited
                        || resource_error
                        || (500..600).contains(&r.status))
                    .then(|| {
                        retry_delay(
                            r.status,
                            r.retry_after,
                            attempt,
                            self.timeout,
                            &mut status_error,
                        )
                    })
                    .flatten();
                    if rate_limited
                        || resource_error
                        || (r.status >= 500 && self.backend.back_off_on_server_error())
                    {
                        self.pressure.store(true, Ordering::Relaxed);
                        if let Some(cooldown) = &self.cooldown {
                            cooldown.defer(retry_delay.unwrap_or_default());
                        }
                    }
                    let then = match (can_retry, demoted, retry_delay) {
                        (true, true, _) => "dropping the parameter the server rejected".into(),
                        (true, false, Some(delay)) => {
                            let seconds = delay.as_secs() + u64::from(delay.subsec_nanos() != 0);
                            if rate_limited {
                                format!("waiting for rate limit, retrying in {seconds} s")
                            } else {
                                format!("retrying in {seconds} s")
                            }
                        }
                        _ => "giving up".into(),
                    };
                    activity_recovery(
                        id,
                        &status_error,
                        &then,
                        can_retry && (demoted || retry_delay.is_some()),
                    );
                    wire(&failure_line(
                        t0.elapsed().as_secs_f64(),
                        &status_error,
                        &then,
                    ));
                    if !r.raw.is_empty() {
                        wire(&format!("  ⇢ server said: {}", clip(&r.raw, 1200)));
                    }
                    if can_retry && demoted {
                        retries += 1;
                        continue;
                    }
                    if let Some(delay) = retry_delay.filter(|_| can_retry) {
                        wait_for_retry(delay, rate_limited)?;
                        retries += 1;
                        continue;
                    }
                    last_err = if self.trace_raw && !r.raw.is_empty() {
                        format!("{status_error}: {}", clip(&r.raw, 300))
                    } else {
                        status_error
                    };
                    bad_request = r.status == 400 && !demoted;
                    break;
                }
                Err(error) if error.is::<crate::runtime::ct2::Cancelled>() => {
                    activity_response(id, None, t0.elapsed().as_secs_f64(), None);
                    activity_recovery(id, &error.to_string(), "stopping", false);
                    return Err(error);
                }
                Err(e) => {
                    self.pressure.store(true, Ordering::Relaxed);
                    last_err = e.to_string();
                    status = None;
                    single_timed_out |= format.is_single()
                        && matches!(
                            e.downcast_ref::<ureq::Error>(),
                            Some(ureq::Error::Timeout(_))
                        );
                    activity_response(id, None, t0.elapsed().as_secs_f64(), None);
                    activity_recovery(
                        id,
                        &last_err,
                        if can_retry {
                            "retrying after backoff"
                        } else {
                            "giving up on this call"
                        },
                        can_retry,
                    );
                    wire(&failure_line(
                        t0.elapsed().as_secs_f64(),
                        &last_err,
                        if can_retry { "retrying" } else { "giving up" },
                    ));
                    if can_retry {
                        #[cfg(test)]
                        let delay = self
                            .test_retry_backoff
                            .unwrap_or_else(|| Duration::from_secs(2 * (u64::from(attempt) + 1)));
                        #[cfg(not(test))]
                        let delay = Duration::from_secs(2 * (u64::from(attempt) + 1));
                        wait_for_retry(delay, false)?;
                        retries += 1;
                        continue;
                    }
                    break;
                }
            }
        }
        log_api_call(
            &url,
            "POST",
            status,
            request_bytes,
            0,
            t_all.elapsed().as_secs_f64(),
            false,
            Some(&last_err),
            &self.model,
            None,
            retries,
            None,
        );
        telemetry::log_error("LLMError", &last_err, None, None, "chat", None);
        if single_timed_out {
            return Err(SingleRequestFailed("single-line request timed out").into());
        }
        if bad_request {
            return Err(BadRequest(last_err).into());
        }
        Err(anyhow!("API request failed: {last_err}"))
    }
}

pub(super) fn rejects_batch_cap(body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    body.contains("max_tokens")
        && [
            "unsupported",
            "not supported",
            "not allowed",
            "unrecognized",
            "unknown",
            "extra_forbidden",
            "unexpected",
        ]
        .iter()
        .any(|reason| body.contains(reason))
}
