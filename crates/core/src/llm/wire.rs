//! Wire detail logging, activity events, refusal/stop errors, and retry waits.
//!
//! Tracks in-flight LLM requests, formats concise wire summaries for the UI
//! and debug log, and coordinates rate-limit and cancellation-aware backoff.

use crate::activity::{self, AiEvent};
use anyhow::Result;
use serde_json::Value;
use std::cell::RefCell;
use std::sync::{atomic::AtomicU64, Arc};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Wire detail: what left, what came back, and how long each took
// ---------------------------------------------------------------------------

/// How much of a raw body is handed to the caller that is watching. The whole
/// body is already kept by the debug log; the window needs enough to see what
/// the model actually said, not a megabyte of it.
pub(super) const RAW_CHARS: usize = 6000;

type WireSink = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, Default)]
pub(super) struct Wire {
    sink: Option<WireSink>,
    pub(super) calls: Arc<AtomicU64>,
}

// Where this thread's wire detail goes.
//
// One translation call can sit inside `read_response` for minutes, and on its
// own the front end can only say that time is passing. These lines make the
// wait answerable: the shape of a request *before* it is sent (a 6 KB prompt
// at `xhigh` with `max_tokens 8192` is a different wait from a 300-byte one),
// and the ledger after it (status, seconds, tokens, why the model stopped).
//
// A thread-local sink rather than one more `&mut dyn FnMut` threaded through
// every signature: the detail belongs to the exchange, not to a particular
// caller, and the thread that owns a job installs it once at the top. Nothing
// is installed by default, so a library call made by a test stays silent.
thread_local! {
    pub(super) static WIRE: RefCell<Wire> = RefCell::new(Wire::default());
    // What the next call is for ("batch of 10"), set by the caller that knows.
    static NEXT_NOTE: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Route this thread's request/response detail to `sink` — the window sends it
/// to the log pane, the terminal prints it.
pub fn install_wire(sink: impl Fn(&str) + Send + Sync + 'static) {
    WIRE.with(|wire| wire.borrow_mut().sink = Some(Arc::new(sink)));
}

pub(crate) fn inherit_wire<T>(run: impl FnOnce() -> T) -> impl FnOnce() -> T {
    // Batch workers share the job's sink and receive distinct request numbers.
    let parent = WIRE.with(|wire| wire.borrow().clone());
    move || {
        WIRE.with(|wire| wire.replace(parent));
        run()
    }
}

/// Stop routing. Worker threads die with their sink, so this is only for a
/// caller that outlives its job and must not keep printing into a dead pane.
pub fn wire_off() {
    WIRE.with(|wire| wire.borrow_mut().sink = None);
}

/// Label the next call, from the code that knows what it is (a batch of N, a
/// single-string retry). Notes stack — the batch that knows its size and the
/// `chat` that knows the stage both get named — and are consumed by the next
/// request line.
pub fn note_next_call(note: &str) {
    NEXT_NOTE.with(|n| {
        let mut slot = n.borrow_mut();
        *slot = Some(match slot.take() {
            Some(prev) => format!("{prev} · {note}"),
            None => note.to_string(),
        });
    });
}

pub(super) fn take_note() -> Option<String> {
    NEXT_NOTE.with(|n| n.borrow_mut().take())
}

pub(crate) fn wire(msg: &str) {
    WIRE.with(|w| {
        if let Some(f) = &w.borrow().sink {
            f(msg);
        }
    });
}

pub(crate) fn activity_request(
    batch_size: usize,
    bytes: usize,
    timeout_seconds: u64,
    attempt: u32,
    label: Option<&str>,
) -> Option<u64> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    activity::session()?;
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let in_flight = IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    activity::emit_ai(|| AiEvent::Request {
        id,
        batch_size,
        bytes,
        timeout_seconds,
        attempt: attempt + 1,
        label: label.map(str::to_owned),
        in_flight: Some(in_flight),
    });
    Some(id)
}

/// Requests sent and not yet answered, across every translation worker, so
/// Activity shows whether requests really run in parallel.
static IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub(crate) fn has_in_flight() -> bool {
    IN_FLIGHT.load(std::sync::atomic::Ordering::Relaxed) > 0
}

pub(crate) fn activity_response(
    id: Option<u64>,
    status: Option<u16>,
    seconds: f64,
    data: Option<&Value>,
) {
    if let Some(id) = id {
        // Saturate: a response is only ever paired with its own request.
        let _ = IN_FLIGHT.fetch_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |count| count.checked_sub(1),
        );
        activity::emit_ai(|| AiEvent::Response {
            id,
            status,
            seconds,
            tokens_in: data.and_then(|v| v["usage"]["prompt_tokens"].as_u64()),
            tokens_out: data.and_then(|v| v["usage"]["completion_tokens"].as_u64()),
            finish_reason: data
                .and_then(|v| v["choices"][0]["finish_reason"].as_str())
                .map(str::to_owned),
        });
    }
}

pub(crate) fn activity_recovery(id: Option<u64>, reason: &str, next: &str, retry: bool) {
    activity::emit_ai(|| {
        if retry {
            AiEvent::Retry {
                id,
                reason: reason.into(),
                next: next.into(),
            }
        } else {
            AiEvent::Failure {
                id,
                reason: reason.into(),
                next: next.into(),
            }
        }
    });
}

#[derive(Clone, Copy, Debug)]
pub struct ServiceRefusal;

impl std::fmt::Display for ServiceRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the service refused this line")
    }
}

impl std::error::Error for ServiceRefusal {}

pub(crate) fn service_refused(data: &Value) -> bool {
    let refusal = &data["choices"][0]["message"]["refusal"];
    finish_reason(data) == "content_filter"
        || refusal.as_str().is_some_and(|text| !text.trim().is_empty())
        || refusal.is_object()
        || [&data["error"]["code"], &data["error"]["innererror"]["code"]]
            .into_iter()
            .any(|code| {
                matches!(
                    code.as_str(),
                    Some(
                        "content_filter"
                            | "content_policy_violation"
                            | "ResponsibleAIPolicyViolation"
                    )
                )
            })
}

thread_local! {
    static RATE_LIMIT_PROGRESS: RefCell<Option<crate::pipeline::Ctl>> = const { RefCell::new(None) };
}

pub(crate) struct RateLimitProgress(Option<crate::pipeline::Ctl>);

impl RateLimitProgress {
    pub(crate) fn install(ctl: &crate::pipeline::Ctl) -> Self {
        Self(RATE_LIMIT_PROGRESS.with(|slot| slot.replace(Some(ctl.clone()))))
    }
}

impl Drop for RateLimitProgress {
    fn drop(&mut self) {
        RATE_LIMIT_PROGRESS.with(|slot| slot.replace(self.0.take()));
    }
}

pub(crate) fn retry_delay(
    status: u16,
    retry_after: Option<Duration>,
    attempt: u32,
    timeout: u64,
    status_error: &mut String,
) -> Option<Duration> {
    let delay = retry_after.unwrap_or_else(|| {
        let seconds = if status == 429 {
            2u64 << attempt
        } else {
            2 * (u64::from(attempt) + 1)
        };
        Duration::from_secs(seconds)
    });
    let max_wait = timeout.min(60);
    if delay <= Duration::from_secs(max_wait) {
        Some(delay)
    } else {
        // Giving up respects the server's requested delay without holding the
        // UI indefinitely or sending an earlier retry.
        status_error.push_str(&format!(
            " (Retry-After exceeds the {max_wait} s retry limit)"
        ));
        None
    }
}

pub(crate) fn wait_for_rate_limit(delay: Duration) -> Result<()> {
    wait_for_retry(delay, true)
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TranslationStopped;

impl std::fmt::Display for TranslationStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("translation cancelled")
    }
}

impl std::error::Error for TranslationStopped {}

pub(crate) fn stopped(error: &anyhow::Error) -> bool {
    error.is::<TranslationStopped>() || error.is::<crate::runtime::ct2::Cancelled>()
}

pub(super) fn wait_for_retry(delay: Duration, rate_limit: bool) -> Result<()> {
    RATE_LIMIT_PROGRESS.with(|slot| {
        let slot = slot.borrow();
        let Some(ctl) = slot.as_ref() else {
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            return Ok(());
        };
        let _waiting = rate_limit.then(|| ctl.rate_limit_wait());
        let until = Instant::now() + delay;
        while !ctl.cancelled() {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(Duration::from_millis(100)));
        }
        if ctl.cancelled() {
            return Err(TranslationStopped.into());
        }
        Ok(())
    })
}

pub(crate) fn is_loopback_endpoint(base: &str) -> bool {
    let Ok(uri) = base.parse::<ureq::http::Uri>() else {
        return false;
    };
    uri.host().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

pub(super) fn model_quantization(model: &str) -> Option<String> {
    let model = model.to_ascii_uppercase();
    let suffix = model.strip_suffix(".GGUF").unwrap_or(&model);
    // Catalogue filenames use a dash before the GGUF quantization, as do
    // many user-supplied model IDs. Opaque aliases carry no such metadata.
    let quant = suffix.rsplit_once('-')?.1;
    let prefix = quant.split('_').next()?;
    if (prefix.starts_with('Q') || prefix.starts_with("IQ"))
        && prefix.chars().last().is_some_and(|c| c.is_ascii_digit())
        || matches!(quant, "F16" | "F32" | "BF16")
    {
        Some(quant.into())
    } else {
        None
    }
}

/// A byte count the way a person reads one.
pub(super) fn kb(n: usize) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MB", n as f64 / 1024.0 / 1024.0)
    }
}

/// Clip to `n` characters, saying how much was dropped. Raw bodies and error
/// payloads are clipped at a character boundary, never mid-multibyte.
pub(super) fn clip(s: &str, n: usize) -> String {
    let kept: String = s.chars().take(n).collect();
    let more = s.chars().count().saturating_sub(kept.chars().count());
    if more > 0 {
        format!("{kept} … +{more} chars")
    } else {
        kept
    }
}

/// A knob value rendered small: objects collapse to `key=value` pairs, because
/// the thinking parameter is `{"chat_template_kwargs":{"enable_thinking":true}}`
/// on one server and `{"reasoning_effort":"high"}` on another.
pub(super) fn knob_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| format!("{k}={}", knob_value(v)))
            .collect::<Vec<_>>()
            .join(","),
        _ => "…".into(),
    }
}

/// The thinking and JSON-grammar parameters exactly as they are being sent.
///
/// These decide the shape of the wait more than anything else in the body: a
/// reasoning pass at `xhigh` can spend most of the wall-clock time before the
/// first answer token, and an enforced grammar changes what the server does
/// with the prompt. Printing the *request's* knobs rather than the configured
/// ones is the point — a knob this endpoint never verified is not in this line.
pub(super) fn knob_summary(body: &Value) -> String {
    let mut bits = Vec::new();
    if let Some(mt) = body.get("max_tokens").and_then(|m| m.as_i64()) {
        bits.push(format!("max_tokens {mt}"));
    }
    match body
        .get("response_format")
        .and_then(|r| r.get("type"))
        .and_then(|t| t.as_str())
    {
        Some(t) => bits.push(format!("grammar {t}")),
        None => bits.push("grammar off".into()),
    }
    if let (Some(min), Some(max)) = (
        body.pointer("/json_schema/minItems")
            .and_then(Value::as_u64),
        body.pointer("/json_schema/maxItems")
            .and_then(Value::as_u64),
    ) {
        bits.retain(|part| part != "grammar off");
        bits.push(if min == max {
            format!("grammar exact array ({min} strings)")
        } else {
            format!("grammar string array (up to {max})")
        });
    }
    if body.pointer("/json_schema/type").and_then(Value::as_str) == Some("object") {
        bits.retain(|part| part != "grammar off");
        bits.push("grammar JSON object schema".into());
    }
    let think: Vec<String> = [
        "reasoning_effort",
        "thinking_budget",
        "thinking_budget_tokens",
        "think",
        "chat_template_kwargs",
        "thinking",
    ]
    .iter()
    .filter_map(|k| body.get(*k).map(|v| format!("{k}={}", knob_value(v))))
    .collect();
    bits.push(if think.is_empty() {
        "thinking not sent".into()
    } else {
        think.join(" ")
    });
    if let Some(t) = body.get("temperature").and_then(|t| t.as_f64()) {
        bits.push(format!("temp {t}"));
    }
    bits.join(" · ")
}

/// What a call asked for, printed before it is sent — the only line that can
/// explain a request that has not come back yet. `note` names what the call is
/// for, and repeats on every attempt of the same call so a retry is still
/// readable as "batch of 10".
pub fn request_line(
    nth: u64,
    model: &str,
    body: &Value,
    bytes: usize,
    attempt: u32,
    timeout_s: u64,
    note: Option<&str>,
) -> String {
    let mut line = format!(
        "→ api #{nth} {} · {} request · {} · up to {timeout_s} s",
        if model.is_empty() { "?" } else { model },
        kb(bytes),
        knob_summary(body),
    );
    if attempt > 0 {
        line.push_str(&format!(" · retry {}", attempt + 1));
    }
    if let Some(n) = note {
        line.push_str(&format!(" · {n}"));
    }
    line
}

/// What a call cost and what it returned. `usage` is the server's own token
/// report; reasoning models bill their thinking pass separately, which is
/// usually the answer to "why did that take a minute".
pub fn response_line(
    status: u16,
    seconds: f64,
    resp_bytes: usize,
    usage: Option<&Value>,
    finish: &str,
) -> String {
    let mut line = format!("← api {status} in {seconds:.1}s · {}", kb(resp_bytes));
    if let Some(u) = usage.filter(|u| !u.is_null()) {
        let tok = |k: &str| u.get(k).and_then(|v| v.as_u64());
        if let (Some(p), Some(c)) = (tok("prompt_tokens"), tok("completion_tokens")) {
            line.push_str(&format!(" · tokens {p}→{c}"));
            let reasoning = u
                .get("completion_tokens_details")
                .and_then(|d| d.get("reasoning_tokens"))
                .and_then(|v| v.as_u64())
                .or_else(|| u.get("reasoning_tokens").and_then(|v| v.as_u64()));
            if let Some(r) = reasoning.filter(|r| *r > 0) {
                line.push_str(&format!(" ({r} thinking)"));
            }
        }
    }
    if !finish.is_empty() {
        line.push_str(&format!(" · finished {finish}"));
    }
    line
}

/// Why a call did not come back, and what is being done about it.
pub fn failure_line(seconds: f64, detail: &str, then: &str) -> String {
    format!("← api failed after {seconds:.1}s: {detail} · {then}")
}

/// The server's `finish_reason`: `stop` (done), `length` (out of tokens),
/// `content_filter` (refused). The difference between those three is the
/// difference between a retry that can help and one that never will.
pub(super) fn finish_reason(data: &Value) -> &str {
    data.get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("finish_reason"))
        .and_then(|f| f.as_str())
        .unwrap_or("none")
}

#[derive(Debug)]
pub(super) struct BadRequest(pub(super) String);

impl std::fmt::Display for BadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "API request failed: {}", self.0)
    }
}

impl std::error::Error for BadRequest {}
