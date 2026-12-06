//! Chat and tokenizer requests shared by the experimental strategies.

use super::{Attempt, Backend, HarnessOptions, Strategy};
use crate::{provider, runtime::ReasoningOff};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Instant;

pub struct Harness<'a> {
    endpoint: String,
    model: &'a str,
    headers: Vec<(&'static str, String)>,
    pub(super) options: HarnessOptions<'a>,
}

#[derive(Clone, Serialize)]
pub(super) struct Message {
    pub(super) role: &'static str,
    pub(super) content: String,
}

impl Message {
    pub(super) fn new(role: &'static str, content: String) -> Self {
        Self { role, content }
    }
}

#[derive(Deserialize)]
struct Response {
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<Usage>,
    #[serde(default)]
    timings: Option<Timings>,
}

#[derive(Deserialize)]
struct Choice {
    message: ReplyMessage,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct ReplyMessage {
    content: Option<String>,
}

#[derive(Default, Deserialize)]
struct Usage {
    completion_tokens: Option<u64>,
    prompt_tokens: Option<u64>,
    #[serde(default)]
    prompt_tokens_details: Option<PromptDetails>,
}

#[derive(Default, Deserialize)]
struct PromptDetails {
    cached_tokens: Option<u64>,
}

#[derive(Default, Deserialize)]
struct Timings {
    prompt_n: Option<u64>,
    cache_n: Option<u64>,
}

pub(super) struct Call<'a> {
    pub(super) messages: Vec<Message>,
    pub(super) grammar: Option<&'a str>,
    pub(super) history: bool,
    pub(super) source_tokens: Option<u64>,
    pub(super) rows: usize,
    pub(super) retry: bool,
    pub(super) discourage_repetition: bool,
}

pub(crate) fn output_limit(source_tokens: u64) -> u64 {
    source_tokens.saturating_mul(4).saturating_add(64).max(96)
}

pub(crate) fn count_source_tokens(endpoint: &str, text: &str) -> Option<u64> {
    let timeout = if cfg!(test) { 30 } else { 5 };
    let response = provider::request_managed(
        &format!("{endpoint}/tokenize"),
        &json!({"content": text, "add_special": false}),
        timeout,
    )
    .ok()?;
    if !(200..300).contains(&response.status) {
        return None;
    }
    let value: Value = serde_json::from_str(&response.body).ok()?;
    Some(value["tokens"].as_array()?.len() as u64)
}

impl<'a> Harness<'a> {
    pub fn new(
        endpoint: &str,
        model: &'a str,
        key: &str,
        options: HarnessOptions<'a>,
    ) -> Result<Self> {
        let endpoint = provider::normalize_base(endpoint);
        ensure!(
            options.strategy != Strategy::A,
            "strategy A uses the existing pipeline"
        );
        ensure!(
            options.slots > 0 && options.ui_batch_size > 0,
            "slots and batch size must be positive"
        );
        let self_host = options.backend == Backend::SelfHost;
        let grammar = options.strategy.grammar();
        ensure!(
            self_host || (!grammar && options.slots == 1),
            "grammar and parallel scenes require Self Host"
        );
        ensure!(
            !options.loop_guard
                || (self_host
                    && !options.strategy.ui()
                    && options.profile.is_some_and(|p| !p.reasoning_used)),
            "the loop guard requires a one-line Self Host strategy and a non-reasoning profile"
        );
        if self_host {
            let uri: ureq::http::Uri = endpoint.parse().context("invalid Self Host URL")?;
            ensure!(
                uri.scheme_str() == Some("http")
                    && uri.host() == Some("127.0.0.1")
                    && uri.path() == "/"
                    && uri.query().is_none(),
                "Self Host requires an HTTP loopback endpoint"
            );
        }
        Ok(Self {
            endpoint,
            model,
            headers: provider::auth_headers(key, "bearer"),
            options,
        })
    }

    fn post(&self, path: &str, body: &Value) -> Result<Value> {
        let url = format!("{}{path}", self.endpoint);
        let response = if self.options.backend == Backend::SelfHost {
            provider::request_managed(&url, body, 300)?
        } else {
            provider::request("POST", &url, &self.headers, Some(body), 300)?
        };
        // A server error can quote source text. Results and diagnostics stay aggregate.
        ensure!(
            (200..300).contains(&response.status),
            "HTTP {}",
            response.status
        );
        serde_json::from_str(&response.body).context("read inference response JSON")
    }

    /// Tokenize raw source text separately, so history and prompt overhead
    /// are not counted as source length and tokenizer time is reported apart.
    pub fn source_tokens(&self, text: &str) -> Option<u64> {
        if self.options.backend != Backend::SelfHost {
            return None;
        }
        count_source_tokens(&self.endpoint, text)
    }

    pub(super) fn complete(&self, call: Call<'_>, attempts: &mut Vec<Attempt>) -> Option<String> {
        let mut body = json!({"model": self.model, "messages": call.messages, "temperature": 0.0});
        let self_host = self.options.backend == Backend::SelfHost;
        if let Some(profile) = self.options.profile {
            let sampling = &profile.sampling;
            body["temperature"] = json!(sampling.temperature);
            body["top_p"] = json!(sampling.top_p);
            if self_host {
                body["top_k"] = json!(sampling.top_k);
                body["min_p"] = json!(sampling.min_p);
                body["repeat_penalty"] = json!(sampling.repeat_penalty);
                sampling.apply_dry(&mut body);
                match profile.reasoning_off {
                    ReasoningOff::Template => {
                        body["chat_template_kwargs"] = json!({"enable_thinking": false})
                    }
                    ReasoningOff::Budget => body["thinking_budget_tokens"] = json!(0),
                    ReasoningOff::None => (),
                }
            }
        }
        if self_host {
            body["cache_prompt"] = json!(call.history);
        }
        if let Some(grammar) = call.grammar {
            body["grammar"] = json!(grammar);
        }
        let limit = call
            .source_tokens
            .filter(|_| self.options.loop_guard)
            .map(output_limit);
        if let Some(limit) = limit {
            body["max_tokens"] = json!(limit);
        }
        if call.discourage_repetition {
            let existing = body["repeat_penalty"].as_f64().unwrap_or(1.0);
            body["repeat_penalty"] = json!(existing.max(1.2));
        }

        let start = Instant::now();
        let response = self
            .post("/v1/chat/completions", &body)
            .and_then(|value| serde_json::from_value::<Response>(value).context("read chat reply"));
        let mut attempt = Attempt {
            seconds: start.elapsed().as_secs_f64(),
            source_tokens: call.source_tokens,
            retry: call.retry,
            rows: call.rows,
            ..Attempt::default()
        };
        let answer = response.ok().and_then(|response| {
            let choice = response.choices.into_iter().next()?;
            let usage = response.usage.unwrap_or_default();
            let timings = response.timings.unwrap_or_default();
            attempt.completion_tokens = usage.completion_tokens;
            attempt.prompt_tokens = usage.prompt_tokens;
            attempt.prompt_tokens_processed = timings.prompt_n;
            attempt.prompt_tokens_cached = timings.cache_n.or(usage
                .prompt_tokens_details
                .and_then(|details| details.cached_tokens));
            attempt.context_truncated = choice.finish_reason.as_deref() == Some("length");
            attempt.loop_guard_hit = limit.is_some_and(|limit| {
                attempt
                    .completion_tokens
                    .map_or(attempt.context_truncated, |tokens| tokens >= limit)
            });
            choice
                .message
                .content
                .map(|content| content.trim().to_string())
        });
        attempt.request_failed = answer.is_none();
        let truncated = attempt.loop_guard_hit || attempt.context_truncated;
        attempts.push(attempt);
        answer.filter(|_| !truncated)
    }
}
