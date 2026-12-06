//! The LLM client: prompts, JSON-array protocol, retries, provider knobs.
//!
//! A translation request is a JSON array in, a JSON array out. Everything
//! that can make that exchange fail — a model that wraps its answer in
//! markdown, spends its token budget on reasoning, answers the request
//! instead of translating, or returns 9 of 10 strings — has a specific
//! recovery here, and every attempt is measured (telemetry) rather than
//! assumed. Ported from the reference implementation's `llm.py`.

use crate::activity::{self, AiEvent, TranslatorSource};
use crate::codes::{display_text, is_request_wrapper};
use crate::config::Settings;
use crate::lang::canonical_lang_key;
use crate::provider::{self, EndpointBackend, Profile};
pub(crate) mod backend;
use crate::runtime::{
    request_defaults, CodeMarkers, ContextPlacement, ImproveLayout, Instructions, ManagedModel,
    NativeRequest, PromptProfile, RequestAnswer, RequestInput, RequestLayout, SingleContext,
    SingleInput,
};
use crate::telemetry::{self, log_api_call};
use anyhow::{anyhow, bail, ensure, Context, Result};
use backend::{Backend, BackendRequest, ManagedBackend};
pub use backend::{BackendCaps, StructuredOutput};
use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Wire detail: what left, what came back, and how long each took
// ---------------------------------------------------------------------------

/// How much of a raw body is handed to the caller that is watching. The whole
/// body is already kept by the debug log; the window needs enough to see what
/// the model actually said, not a megabyte of it.
const RAW_CHARS: usize = 6000;

type WireSink = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone, Default)]
struct Wire {
    sink: Option<WireSink>,
    calls: Arc<AtomicU64>,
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
    static WIRE: RefCell<Wire> = RefCell::new(Wire::default());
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

fn take_note() -> Option<String> {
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

fn wait_for_retry(delay: Duration, rate_limit: bool) -> Result<()> {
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

fn model_quantization(model: &str) -> Option<String> {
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
fn kb(n: usize) -> String {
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
fn clip(s: &str, n: usize) -> String {
    let kept: String = s.chars().take(n).collect();
    let more = s.chars().count().saturating_sub(kept.chars().count());
    if more > 0 {
        format!("{kept} … +{more} chars")
    } else {
        kept
    }
}

// ---------------------------------------------------------------------------
// Prompts
// ---------------------------------------------------------------------------

fn normalize_prompt(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Match the prose in shipped translation instructions. Keep the fingerprints
/// independent of the selected model so old cache entries are checked too.
pub(crate) fn contains_prompt_instruction(text: &str) -> bool {
    static CLAUSES: std::sync::LazyLock<aho_corasick::AhoCorasick> = std::sync::LazyLock::new(
        || {
            let layout = &request_defaults().endpoint;
            let mut templates = vec![
                layout.text("system_template"), layout.text("single_system"),
                layout.text("game_text_rule"), layout.text("batch_codes_rule"),
                layout.text("batch_context_rule"), layout.text("batch_length_rule"),
                layout.text("scene_rule"), layout.text("batch_wrapper_retry"),
                layout.text("numbered_recovery"), layout.text("numbered_format"),
                layout.text("single_output_rule"), layout.text("single_numbered_rule"),
                layout.text("single_plain_rule"),
            "Translate this JSON array of",
            "with the same numbers in the same order",
            "keep line breaks escaped inside it",
            "paired formatting around the corresponding text, and choice conditions at the start",
            "no character of the source language's writing system may survive anywhere in the output",
            "Translate every word, including names, exclamations, sound effects, fillers and counters",
            "use these renderings; a source term always maps to the same target term",
            "keep or localize each name consistently across all strings",
            "accepted translations for this game (follow their style and renderings)",
        ];
            if let Ok(models) = crate::runtime::catalogue_models() {
                templates.extend(models.filter_map(|model| {
                    crate::runtime::prompt_profile(&model.prompt_profile)
                        .ok()
                        .map(|profile| profile.system_prompt.as_str())
                }));
            }
            let normalized: Vec<_> = templates.into_iter().map(normalize_prompt).collect();
            let clauses = normalized.iter().flat_map(|template| {
                template
                    .split(['.', ';', '\n'])
                    .flat_map(|sentence| {
                        sentence.split("{src}").flat_map(|part| part.split("{tgt}"))
                    })
                    .map(|part| {
                        part.trim()
                            .trim_matches(|c: char| c == ',' || c == ':')
                            .trim()
                    })
                    .filter(|part| part.split_whitespace().count() >= 5)
            });
            aho_corasick::AhoCorasick::new(clauses).expect("translation instructions")
        },
    );
    CLAUSES.is_match(&normalize_prompt(text))
}

/// (source script, target script) -> pair-specific guidance.
fn script_note(src_script: &str, tgt_script: &str) -> &'static str {
    match (src_script, tgt_script) {
        ("japanese-script", "latin-script") => "script_japanese_latin",
        ("cjk-script", "latin-script") => "script_cjk_latin",
        ("latin-script", "cjk-script") => "script_latin_cjk",
        _ => "script_names",
    }
}

fn script_family(name: &str) -> Option<&'static str> {
    let key = canonical_lang_key(name);
    Some(match key.as_str() {
        "japanese" => "japanese-script",
        "chinese" | "chinese-simplified" | "chinese-traditional" | "korean" => "cjk-script",
        "russian" | "ukrainian" => "cyrillic-script",
        "english" | "german" | "french" | "spanish" | "italian" | "portuguese" | "polish"
        | "turkish" | "czech" | "swedish" | "dutch" => "latin-script",
        "hindi" => "devanagari-script",
        "thai" => "thai-script",
        "arabic" => "arabic-script",
        "greek" => "greek-script",
        _ => return None,
    })
}

/// Language-pair-appropriate system prompt: universal rules, plus crossed-
/// script guidance only when the pair actually crosses scripts.
pub fn build_system_prompt(source_lang: &str, target_lang: &str) -> String {
    system_prompt(&request_defaults().endpoint, source_lang, target_lang)
}

fn system_prompt(layout: &RequestLayout, source_lang: &str, target_lang: &str) -> String {
    let prompt = layout.render(
        "system_template",
        &[("src", source_lang), ("tgt", target_lang)],
    );
    let (s, t) = match (script_family(source_lang), script_family(target_lang)) {
        (Some(s), Some(t)) if s != t => (s, t),
        _ => return prompt,
    };
    let names = layout.render(script_note(s, t), &[("tgt", target_lang)]);
    let completeness = layout.render("script_completeness", &[("tgt", target_lang)]);
    format!("{prompt}\n{names}{completeness}\n")
}

const LANG_NAMES: &[(&str, &str)] = &[
    ("english", "English"),
    ("japanese", "Japanese"),
    ("chinese", "Chinese"),
    ("chinese-simplified", "Chinese Simplified"),
    ("chinese-traditional", "Chinese Traditional"),
    ("korean", "Korean"),
    ("russian", "Russian"),
    ("spanish", "Spanish"),
    ("french", "French"),
    ("german", "German"),
    ("italian", "Italian"),
    ("portuguese", "Portuguese"),
    ("polish", "Polish"),
    ("turkish", "Turkish"),
    ("arabic", "Arabic"),
    ("hindi", "Hindi"),
    ("thai", "Thai"),
    ("vietnamese", "Vietnamese"),
    ("greek", "Greek"),
    ("ukrainian", "Ukrainian"),
    ("czech", "Czech"),
    ("swedish", "Swedish"),
    ("dutch", "Dutch"),
    ("indonesian", "Indonesian"),
];

fn title(w: &str) -> String {
    w.chars()
        .enumerate()
        .map(|(i, c)| {
            if i == 0 {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect()
}

/// Canonical display name for a free-form language-detection answer.
pub fn detect_display_name(raw: &str) -> String {
    let raw = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '.' | '!'))
        .trim();
    let key = canonical_lang_key(raw);
    if let Some((_, n)) = LANG_NAMES.iter().find(|(k, _)| *k == key) {
        return n.to_string();
    }
    if key == "unknown" {
        return raw
            .split_whitespace()
            .map(title)
            .collect::<Vec<_>>()
            .join(" ");
    }
    key.replace('-', " ")
        .split(' ')
        .map(title)
        .collect::<Vec<_>>()
        .join(" ")
}
// ---------------------------------------------------------------------------
// Response parsing
// ---------------------------------------------------------------------------

/// Extract a JSON array of strings from a model response.
pub fn parse_json_array(text: &str) -> Result<Vec<String>> {
    let mut t = text.trim().to_string();
    if t.is_empty() {
        bail!("empty response");
    }
    if t.starts_with("```") {
        if let Some(nl) = t.find('\n') {
            let first = &t[..nl];
            if first.chars().all(|c| c == '`' || c.is_ascii_alphanumeric()) {
                t = t[nl + 1..].to_string();
            } else {
                t = t.trim_start_matches('`').to_string();
            }
        }
        let tt = t.trim_end();
        t = tt.trim_end_matches('`').to_string();
    }
    let mut t = t.trim().to_string();

    // A reasoning-model leak: the array is somewhere inside the noise.
    if t.contains("reasoning_content") {
        if let (Some(i), Some(j)) = (t.find('['), t.rfind(']')) {
            if j > i {
                t = t[i..=j].to_string();
            }
        }
    }

    let array_start = t.find('[');
    if t.find('{')
        .is_some_and(|object| array_start.is_none_or(|array| object < array))
        && is_request_wrapper(&t)
    {
        bail!("model echoed the translation request wrapper");
    }
    let Some(i) = array_start else {
        bail!("no JSON array in response");
    };
    if let Some(j) = t.rfind(']').filter(|&j| j > i) {
        if let Ok(v) = serde_json::from_str::<Value>(&t[i..=j]) {
            return string_array(&v);
        }
    }
    recover_array_prefix(&t[i + 1..]).ok_or_else(|| anyhow!("invalid or truncated JSON array"))
}

fn string_array(v: &Value) -> Result<Vec<String>> {
    match v.as_array() {
        Some(a) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(String::from)
                    .ok_or_else(|| anyhow!("response is not a JSON array of strings"))
            })
            .collect(),
        None => bail!("response is not a JSON array of strings"),
    }
}

fn has_generated_loop(reply: &str, sources: &[String]) -> bool {
    let source_chars = sources.iter().map(|source| source.chars().count()).sum();
    crate::codes::is_generated_loop(reply, source_chars)
}

/// Salvage only the consecutive, complete string values of a damaged array.
/// Skipping even an empty value, or resuming after malformed input, would
/// align translations to the wrong sources when the tail is retried.
fn recover_array_prefix(mut rest: &str) -> Option<Vec<String>> {
    let mut strings = Vec::new();
    loop {
        let mut next = serde_json::Deserializer::from_str(rest).into_iter::<String>();
        let Some(Ok(value)) = next.next() else { break };
        let suffix = rest[next.byte_offset()..].trim_start();
        if let Some(tail) = suffix.strip_prefix(',') {
            strings.push(value);
            rest = tail;
        } else {
            if suffix.is_empty() || suffix.starts_with(']') {
                strings.push(value);
            }
            break;
        }
    }
    (!strings.is_empty()).then_some(strings)
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) enum SingleFailure {
    Stopped,
    Refused,
    Repeated,
    StructuralGarbage,
    RequestFailed(&'static str),
}

#[derive(Debug)]
struct SingleRequestFailed(&'static str);

impl std::fmt::Display for SingleRequestFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for SingleRequestFailed {}

type SingleResult = std::result::Result<Option<String>, SingleFailure>;
type ScopedSingleResult = std::result::Result<Option<crate::codes::Restored>, SingleFailure>;
type SingleFn = fn(
    &Llm,
    &str,
    &str,
    &str,
    Option<&str>,
    ReplyFormat,
    &crate::codes::EscapeBoundaries,
) -> ScopedSingleResult;

#[derive(Debug)]
struct OutputLoop;

impl std::fmt::Display for OutputLoop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("model repeated itself")
    }
}

impl std::error::Error for OutputLoop {}

#[derive(Debug)]
struct BatchOutputLoop;

impl std::fmt::Display for BatchOutputLoop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        OutputLoop.fmt(f)
    }
}

impl std::error::Error for BatchOutputLoop {}

fn possible_refusal<T>(result: Result<T>) -> std::result::Result<Option<T>, ServiceRefusal> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.is::<ServiceRefusal>() => Err(ServiceRefusal),
        Err(_) => Ok(None),
    }
}

/// A knob value rendered small: objects collapse to `key=value` pairs, because
/// the thinking parameter is `{"chat_template_kwargs":{"enable_thinking":true}}`
/// on one server and `{"reasoning_effort":"high"}` on another.
fn knob_value(v: &Value) -> String {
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
fn knob_summary(body: &Value) -> String {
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
fn finish_reason(data: &Value) -> &str {
    data.get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c| c.get("finish_reason"))
        .and_then(|f| f.as_str())
        .unwrap_or("none")
}

#[derive(Debug)]
struct BadRequest(String);

impl std::fmt::Display for BadRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "API request failed: {}", self.0)
    }
}

impl std::error::Error for BadRequest {}

/// Opt-in counters for callers measuring translation without changing its retries.
#[derive(Default, serde::Serialize)]
pub struct TranslationMeasurements {
    pub http_attempts: usize,
    pub http_retries: usize,
    pub replies_with_completion_tokens: usize,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub prompt_tokens: u64,
    pub cached_prompt_tokens: u64,
    pub prompt_seconds: f64,
    pub completion_seconds: f64,
    pub numbered_retries: usize,
    pub tail_retries: usize,
    pub splits: usize,
    pub single_requests: usize,
    pub loop_guard_retries: usize,
    pub batch_cap_hits: usize,
    pub tokenizer_requests: usize,
    pub tokenizer_seconds: f64,
    #[serde(skip)]
    pub first_batch_reply: Option<FirstBatchReply>,
    #[serde(skip)]
    last_response_wrapped: bool,
    #[serde(skip)]
    source_counts: HashMap<String, u64>,
    #[serde(skip)]
    request_source: Option<(u64, usize)>,
    #[serde(skip)]
    last_reply_measured: bool,
    #[serde(skip)]
    pub measured_lengths: Vec<crate::harness::Attempt>,
}

impl TranslationMeasurements {
    fn add_worker(&mut self, worker: &Self) {
        self.http_attempts += worker.http_attempts;
        self.http_retries += worker.http_retries;
        self.prompt_tokens = self.prompt_tokens.saturating_add(worker.prompt_tokens);
        self.cached_prompt_tokens = self
            .cached_prompt_tokens
            .saturating_add(worker.cached_prompt_tokens);
        self.completion_tokens = self
            .completion_tokens
            .saturating_add(worker.completion_tokens);
        self.prompt_seconds += worker.prompt_seconds;
        self.completion_seconds += worker.completion_seconds;
        self.numbered_retries += worker.numbered_retries;
        self.tail_retries += worker.tail_retries;
        self.splits += worker.splits;
        self.single_requests += worker.single_requests;
        self.loop_guard_retries += worker.loop_guard_retries;
        self.batch_cap_hits += worker.batch_cap_hits;
        self.tokenizer_requests += worker.tokenizer_requests;
        self.tokenizer_seconds += worker.tokenizer_seconds;
    }
}

pub struct FirstBatchReply {
    pub expected_envelope: bool,
    pub answers: Vec<String>,
}

fn expected_envelope(raw: &str, wrapped: bool) -> bool {
    if wrapped {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wrapper {
            #[serde(rename = "translations")]
            _translations: Vec<String>,
        }
        serde_json::from_str::<Wrapper>(raw).is_ok()
    } else {
        serde_json::from_str::<Vec<String>>(raw).is_ok()
    }
}

fn char_prefix(text: &str, limit: usize) -> &str {
    match text.char_indices().nth(limit) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

fn append_context_block(
    system: &mut String,
    remaining: &mut usize,
    heading: &str,
    entries: impl Iterator<Item = String>,
) {
    let heading_chars = heading.chars().count();
    let mut first = true;
    for entry in entries {
        let cost = entry.chars().count() + if first { heading_chars + 1 } else { 2 };
        if cost > *remaining {
            continue;
        }
        system.push_str(if first { heading } else { "; " });
        system.push_str(&entry);
        *remaining -= cost;
        first = false;
    }
    if !first {
        system.push('\n');
    }
}

#[derive(Clone, Copy)]
enum ReplyFormat {
    Plain,
    Single { after_batch_cap: bool },
    SingleArray,
    Constrained,
    GuardedSingle { cap: u64, retry: bool },
    Json,
    Batch(usize),
    RepeatBatch(usize),
    Numbered(usize),
    Character,
}

impl ReplyFormat {
    fn is_single(self) -> bool {
        matches!(
            self,
            Self::Single { .. } | Self::SingleArray | Self::GuardedSingle { .. }
        )
    }

    fn batch_rows(self) -> Option<usize> {
        match self {
            Self::Batch(rows) | Self::RepeatBatch(rows) | Self::Numbered(rows) => Some(rows),
            _ => None,
        }
    }

    fn output_loop(self, finish: &str, completion_tokens: Option<u64>) -> bool {
        matches!(self, Self::GuardedSingle { cap, .. } if
            completion_tokens.map_or(finish == "length", |tokens| tokens >= cap))
    }
}

/// Metadata stays outside the strings that must be translated.
#[derive(Clone, Copy, Default)]
pub struct ScenePrompt<'a> {
    pub speakers: &'a [Option<String>],
    pub characters: &'a [String],
    /// Where each on-screen line was drawn ("battle log (Scene_Battle)").
    pub shown: &'a [Option<String>],
}

impl ScenePrompt<'_> {
    fn rows(self, range: std::ops::Range<usize>) -> Self {
        Self {
            speakers: self.speakers.get(range.clone()).unwrap_or_default(),
            shown: self.shown.get(range).unwrap_or_default(),
            ..self
        }
    }

    /// One line saying where the strings were drawn: `Shown in: battle log
    /// (Scene_Battle)` when they share a place, otherwise by input index.
    fn append_shown(self, layout: &RequestLayout, system: &mut String, budget: &mut usize) {
        if self.shown.iter().all(Option::is_none) {
            return;
        }
        if self.shown.iter().all(|place| place == &self.shown[0]) {
            if let Some(place) = &self.shown[0] {
                append_context_block(
                    system,
                    budget,
                    layout.text("shown_heading"),
                    std::iter::once(place.clone()),
                );
            }
            return;
        }
        let mut start = 0;
        let places = self.shown.chunk_by(|a, b| a == b).filter_map(|run| {
            let first = start;
            start += run.len();
            let last = start - 1;
            let place = run[0].as_ref()?;
            Some(if first == last {
                format!("[{first}] {place}")
            } else {
                format!("[{first}-{last}] {place}")
            })
        });
        append_context_block(
            system,
            budget,
            layout.text("shown_by_index_heading"),
            places,
        );
    }

    fn append(self, layout: &RequestLayout, system: &mut String, budget: &mut usize) {
        if self.characters.is_empty() && self.speakers.iter().all(Option::is_none) {
            return;
        }
        system.push('\n');
        system.push_str(layout.text("scene_rule"));
        append_context_block(
            system,
            budget,
            layout.text("characters_heading"),
            self.characters.iter().cloned(),
        );
        let mut start = 0;
        let speakers = self.speakers.chunk_by(|a, b| a == b).filter_map(|run| {
            let first = start;
            start += run.len();
            let last = start - 1;
            let name = serde_json::to_string(run[0].as_ref()?).ok()?;
            if first == last {
                Some(format!("[speaker {first}] {name}"))
            } else {
                Some(format!("[speaker {first}-{last}] {name}"))
            }
        });
        append_context_block(system, budget, layout.text("speakers_heading"), speakers);
    }
}

#[derive(Clone, Copy)]
struct BatchRequest<'a> {
    strings: &'a [String],
    source_lang: &'a str,
    target_lang: &'a str,
    contexts: Option<&'a [String]>,
    glossary: &'a [(String, String)],
    decisions: &'a [(String, String)],
    scene: ScenePrompt<'a>,
}

impl<'a> BatchRequest<'a> {
    fn rows(self, range: std::ops::Range<usize>, keep_context: bool) -> Self {
        let contexts = self
            .contexts
            .filter(|_| keep_context)
            .map(|rows| &rows[range.start.min(rows.len())..range.end.min(rows.len())]);
        Self {
            strings: &self.strings[range.clone()],
            contexts,
            scene: self.scene.rows(range),
            ..self
        }
    }

    fn to_owned_request(self) -> OwnedBatchRequest {
        OwnedBatchRequest {
            strings: self.strings.to_vec(),
            source_lang: self.source_lang.to_owned(),
            target_lang: self.target_lang.to_owned(),
            contexts: self.contexts.map(<[String]>::to_vec),
            glossary: self.glossary.to_vec(),
            decisions: self.decisions.to_vec(),
            speakers: self.scene.speakers.to_vec(),
            characters: self.scene.characters.to_vec(),
            shown: self.scene.shown.to_vec(),
        }
    }
}

struct OwnedBatchRequest {
    strings: Vec<String>,
    source_lang: String,
    target_lang: String,
    contexts: Option<Vec<String>>,
    glossary: Vec<(String, String)>,
    decisions: Vec<(String, String)>,
    speakers: Vec<Option<String>>,
    characters: Vec<String>,
    shown: Vec<Option<String>>,
}

impl OwnedBatchRequest {
    fn as_request(&self) -> BatchRequest<'_> {
        BatchRequest {
            strings: &self.strings,
            source_lang: &self.source_lang,
            target_lang: &self.target_lang,
            contexts: self.contexts.as_deref(),
            glossary: &self.glossary,
            decisions: &self.decisions,
            scene: ScenePrompt {
                speakers: &self.speakers,
                characters: &self.characters,
                shown: &self.shown,
            },
        }
    }
}

// A missing row is reserved for a discarded cap hit. Callers use the
// single-line translation and validation path for those rows.
pub(crate) type SceneReplies = Vec<Result<Option<String>>>;

pub(crate) fn failed_rows(
    rows: usize,
    error: anyhow::Error,
) -> impl Iterator<Item = Result<Option<String>>> {
    (0..rows).map(move |_| {
        if stopped(&error) {
            Err(TranslationStopped.into())
        } else if error.is::<ServiceRefusal>() {
            Err(ServiceRefusal.into())
        } else {
            Err(anyhow!("{error}"))
        }
    })
}

pub(crate) fn echoes_speaker(
    source: &str,
    answer: &str,
    speaker: Option<&str>,
    characters: &[String],
) -> bool {
    let answer = answer.trim_start();
    let normalized = answer.to_lowercase();
    if [
        "[speaker ",
        "speaker by input index",
        "characters:",
        "shown in:",
        "shown in, by input",
    ]
    .iter()
    .any(|label| normalized.contains(label) && !source.to_lowercase().contains(label))
    {
        return true;
    }
    if characters
        .iter()
        .any(|label| answer.contains(label) && !source.contains(label))
    {
        return true;
    }
    let Some(name) = speaker.filter(|name| !name.is_empty()) else {
        return false;
    };
    let has_label = |text: &str| {
        text.strip_prefix(name)
            .is_some_and(|rest| rest.trim_start().starts_with([':', '：']))
    };
    has_label(answer) && !has_label(source.trim_start())
}

/// One translation request in a dedicated model's own shape: the text, or the
/// card's frame around it, as the user message, and the model's options as
/// chat template arguments.
struct NativeTurn {
    text: String,
    kwargs: Map<String, Value>,
}

pub struct Llm {
    pub cfg: Settings,
    pub base: String,
    pub model: String,
    pub timeout: u64,
    pub profile: RefCell<Profile>,
    prompt_profile: Option<&'static PromptProfile>,
    backend: Box<dyn Backend>,
    /// (seconds, usage) of the most recent successful call.
    pub last_call: RefCell<Option<(f64, Value)>>,
    /// Why the last completed call stopped (`stop`, `length`, …).
    last_finish: RefCell<String>,
    /// When `providers.json` was last rewritten. Throughput is recorded after
    /// every batch, but the file holds every endpoint's profile and is rewritten
    /// whole — 1 000 batches of a long run should not mean 1 000 rewrites of it.
    profile_saved: RefCell<Option<std::time::SystemTime>>,
    saved_profile_value: RefCell<Option<Value>>,
    /// Hand the whole response body to the wire sink, not only the summary
    /// line. Off by default: a body carries the game's own text.
    pub trace_raw: bool,
    measurements: RefCell<Option<TranslationMeasurements>>,
    batch_worker: bool,
    cooldown: Option<Arc<backend::RequestCooldown>>,
    pool: RefCell<Option<Arc<crate::harness::WorkPool>>>,
    pressure: Arc<AtomicBool>,
    batch_cap_rejected: Cell<bool>,
    lab_seed: Option<u32>,
    /// Lab screening only: replay without the managed preflight check.
    lab_skip_preflight: bool,
    lab_batches: Option<LabBatchLog>,
    /// Numbered single-line replies of the current ladder whose markers
    /// did not decode, kept for the recovery-only marker repair.
    rejected_numbered: RefCell<Vec<String>>,
}

/// One managed scene batch as first sent: source rows in request order and
/// the context lines shown with them. Recorded only for managed replays.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct LabBatch {
    pub sources: Vec<String>,
    pub contexts: Vec<String>,
    /// The first batch reply's answers, before any check or re-ask.
    pub first_reply: Vec<String>,
}

pub(crate) type LabBatchLog = std::sync::Arc<std::sync::Mutex<Vec<LabBatch>>>;

/// The reasoning tokens each named level buys, for knobs that take a budget
/// rather than a level name. `xhigh` is deliberately generous: the point of the
/// default is that a run is allowed to think as long as it needs.
fn thinking_budget(effort: &str) -> Option<u64> {
    match effort {
        "low" => Some(1024),
        "medium" => Some(4096),
        "high" => Some(8192),
        "xhigh" => Some(16384),
        _ => None,
    }
}

/// The thinking parameter this request should carry, or `None` to send none.
///
/// A level is not a switch: `off` sends the knob exactly as the probe found it,
/// and any other level sends the same parameter in its positive form
/// ([`thinking_level_knob`]). With no verified knob the request is left alone —
/// the server's default is a known quantity, an invented parameter name is not.
///
/// **Asking to think is never implied.** `wants_off` — `no_thinking: true`, or a
/// stage whose effort is `off` — may only ever send the measured off-shape, never
/// its opposite. Before this rule the flag was read *only* when no knob had been
/// verified, so a config of `no_thinking: true` beside the shipped
/// `thinking_effort: "xhigh"` sent the positive form and asked for reasoning at
/// the hardest level on every batch of a run whose entire complaint was slowness.
/// With no measured knob, an explicit `no_thinking` can try the legacy
/// template flag. A rejection disables it for the rest of the run.
pub(crate) fn thinking_request(
    knob: Option<&Value>,
    wants_off: bool,
    effort: &str,
    template_flag: bool,
) -> Option<Value> {
    if let Some(knob) = knob {
        let ask = if wants_off { "off" } else { effort };
        return thinking_level_knob(knob, ask);
    }
    if wants_off && template_flag {
        return Some(json!({"chat_template_kwargs": {"enable_thinking": false}}));
    }
    None
}

/// Re-express the thinking knob the provider probe verified as the same
/// parameter asking for `effort`.
///
/// The probe (`provider::think_knob_candidates`) measures which one parameter
/// name this endpoint actually parses, so that name is the only safe door for
/// the level too: a parameter nobody exercised is a 400 waiting in the middle
/// of a two-hour run. Shapes it does not recognise return `None`, which leaves
/// the request at the server's own default rather than guessing.
fn thinking_level_knob(knob: &Value, effort: &str) -> Option<Value> {
    if effort == "off" {
        return Some(knob.clone());
    }
    let obj = knob.as_object()?;
    if let Some(t) = obj.get("think") {
        // Ollama: `think` is a switch; effort levels are not universal there.
        if t.is_boolean() {
            return Some(serde_json::json!({ "think": true }));
        }
    }
    if let Some(ct) = obj.get("chat_template_kwargs").and_then(|v| v.as_object()) {
        let mut on = Map::new();
        for (k, v) in ct {
            if v.is_boolean() {
                on.insert(k.clone(), Value::Bool(true));
            }
        }
        if !on.is_empty() {
            return Some(json!({"chat_template_kwargs": on}));
        }
    }
    if obj
        .get("thinking_budget")
        .and_then(|v| v.as_u64())
        .is_some_and(|b| b == 0)
    {
        return thinking_budget(effort).map(|n| serde_json::json!({ "thinking_budget": n }));
    }
    if obj
        .get("reasoning_effort")
        .and_then(|v| v.as_str())
        .is_some()
    {
        return Some(serde_json::json!({ "reasoning_effort": effort }));
    }
    None
}

impl Llm {
    pub fn new(cfg: &Settings, log: &mut dyn FnMut(&str)) -> Result<Llm> {
        let (backend, profile) = EndpointBackend::connect(cfg, log)?;
        let prompt = crate::runtime::endpoint_prompt_profile(&profile.model)?;
        if let Some(prompt) = prompt {
            log(&format!("LLM: endpoint prompt profile={}", prompt.id));
        }
        Self::from_backend(cfg, profile, prompt, Box::new(backend))
    }

    pub fn new_managed(
        cfg: &Settings,
        model: &ManagedModel,
        log: &mut dyn FnMut(&str),
    ) -> Result<Self> {
        let backend = model.backend();
        let profile = provider::managed_profile(String::new(), model.model_name(), model.profile());
        let client = Self::from_backend(
            &Self::managed_settings(cfg),
            profile,
            Some(model.profile()),
            backend,
        )?;
        log(&format!(
            "LLM: model={} base={} prompt profile={}",
            client.model,
            client.base,
            model.profile().id
        ));
        if let Some(note) = client.managed_slot_memory_limit() {
            log(&note);
            activity::slot_memory_limit(&note);
        }
        Ok(client)
    }

    /// Exercise a profile on a local llama-server in the benchmark without
    /// performing the probes reserved for user-configured endpoints.
    pub fn with_prompt_profile(
        cfg: &Settings,
        endpoint: &str,
        model: &str,
        prompt: &'static PromptProfile,
        log: &mut dyn FnMut(&str),
    ) -> Result<Self> {
        let base = provider::normalize_base(endpoint);
        let socket: std::net::SocketAddrV4 = base
            .strip_prefix("http://")
            .context("prompt profiles require a local llama-server over HTTP")?
            .parse()
            .context("prompt profiles require a local llama-server at 127.0.0.1:<port>")?;
        ensure!(
            socket.ip() == &std::net::Ipv4Addr::LOCALHOST && socket.port() != 0,
            "prompt profiles require a local llama-server at 127.0.0.1:<port>"
        );
        ensure!(
            !model.trim().is_empty(),
            "prompt profiles require a model ID"
        );
        let profile = provider::managed_profile(base.clone(), model, prompt);
        log(&format!(
            "LLM: model={model} base={base} prompt profile={}",
            prompt.id
        ));
        Self::from_backend(
            &Self::managed_settings(cfg),
            profile,
            Some(prompt),
            Box::new(ManagedBackend::default()),
        )
    }

    pub(crate) fn from_backend(
        cfg: &Settings,
        mut profile: Profile,
        prompt_profile: Option<&'static PromptProfile>,
        backend: Box<dyn Backend>,
    ) -> Result<Self> {
        let layout = prompt_profile.map_or(&request_defaults().endpoint, |p| &p.layout);
        backend.capabilities(&profile, cfg).validate(
            layout,
            prompt_profile,
            backend.require_array_schema(),
        )?;
        backend.ensure(&mut profile)?;
        Ok(Self::build(cfg, profile, prompt_profile, backend))
    }

    fn managed_settings(cfg: &Settings) -> Settings {
        let mut cfg = cfg.clone();
        cfg.remove("timeout");
        cfg.remove("parallel_requests");
        cfg
    }

    fn build(
        cfg: &Settings,
        profile: Profile,
        prompt_profile: Option<&'static PromptProfile>,
        backend: Box<dyn Backend>,
    ) -> Self {
        let mut cfg = cfg.clone();
        if prompt_profile.is_some() {
            for key in [
                "batch_strings",
                "batch_chars",
                "temperature",
                "no_thinking",
                "thinking_effort",
                "max_tokens",
            ] {
                cfg.remove(key);
            }
        }
        Self {
            timeout: cfg.connection.timeout.unwrap_or(600).max(30) as u64,
            trace_raw: cfg.diagnostics.trace_api.unwrap_or(false),
            cfg,
            base: profile.base.clone(),
            model: profile.model.clone(),
            profile: RefCell::new(profile),
            prompt_profile,
            backend,
            last_call: RefCell::new(None),
            last_finish: RefCell::new(String::new()),
            profile_saved: RefCell::new(None),
            saved_profile_value: RefCell::new(None),
            measurements: RefCell::new(None),
            batch_worker: false,
            cooldown: None,
            pool: RefCell::new(None),
            pressure: Arc::default(),
            lab_seed: None,
            lab_skip_preflight: false,
            lab_batches: None,
            batch_cap_rejected: Cell::new(false),
            rejected_numbered: RefCell::new(Vec::new()),
        }
    }

    pub fn capabilities(&self) -> BackendCaps {
        self.backend.capabilities(&self.profile.borrow(), &self.cfg)
    }

    pub(crate) fn preflight(&self, target: &str, log: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
        if self.lab_skips_preflight() {
            return (
                true,
                vec!["managed translation check: skipped (lab screening)".into()],
            );
        }
        self.backend.preflight(self, target, log)
    }

    pub(crate) fn endpoint_preflight(
        cfg: &Settings,
        log: &mut dyn FnMut(&str),
    ) -> (bool, Vec<String>) {
        let client = match Self::new(cfg, log) {
            Ok(client) => client,
            Err(error) => return (false, vec![error.to_string()]),
        };
        let target = crate::lang::selection::target_language(cfg);
        client.preflight(&target, log)
    }

    pub(crate) fn dispatch_width(&self) -> crate::harness::DispatchWidth {
        self.backend.dispatch_width(&self.capabilities())
    }

    pub(crate) fn set_lab_skip_preflight(&mut self, skip: bool) {
        self.lab_skip_preflight = skip;
    }

    pub(crate) fn lab_skips_preflight(&self) -> bool {
        self.lab_skip_preflight
    }

    pub(crate) fn set_lab_dispatch(&mut self, slots: usize, fixed_seed: Option<u32>) {
        let profile = self.prompt_profile.expect("managed lab profile");
        let widths = profile.concurrency.as_ref().map_or_else(
            || (1..=slots).collect(),
            |known| {
                known
                    .cuda_slots
                    .iter()
                    .copied()
                    .filter(|&width| width <= slots)
                    .collect()
            },
        );
        self.backend.set_lab_widths(widths);
        self.lab_seed = fixed_seed;
    }

    /// Record each scene batch's membership for a managed replay.
    pub(crate) fn set_lab_batch_log(&mut self, log: LabBatchLog) {
        self.lab_batches = Some(log);
    }

    pub(crate) fn record_lab_batch(
        &self,
        sources: &[String],
        contexts: &[String],
    ) -> Option<usize> {
        let log = self.lab_batches.as_ref()?;
        let mut log = log
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        log.push(LabBatch {
            sources: sources.to_vec(),
            contexts: contexts.to_vec(),
            first_reply: Vec::new(),
        });
        Some(log.len() - 1)
    }

    pub(crate) fn record_lab_first_reply(&self, batch: Option<usize>, answers: &[String]) {
        if let (Some(log), Some(index)) = (&self.lab_batches, batch) {
            if let Some(batch) = log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(index)
            {
                batch.first_reply = answers.to_vec();
            }
        }
    }

    pub(crate) fn managed_slot_limit(&self) -> Option<usize> {
        self.backend.live_parallel_limit()
    }

    pub(crate) fn managed_slot_memory_limit(&self) -> Option<String> {
        self.backend.parallel_limit_note()
    }

    pub(crate) fn resources_need_attention(&self) -> bool {
        self.backend.resources_need_attention()
    }

    pub(crate) fn check_resources(&self) -> Result<()> {
        self.backend.check_resources()
    }

    pub(crate) fn with_cancellation(mut self, ctl: &crate::pipeline::Ctl) -> Self {
        self.backend.bind_cancellation(ctl.cancellation());
        self
    }

    pub(crate) fn health(&self) -> Result<()> {
        self.backend.health(&self.profile.borrow(), Duration::ZERO)
    }

    pub(crate) fn batch_cooldown(&self) -> Option<Arc<backend::RequestCooldown>> {
        self.backend.batch_cooldown()
    }

    pub(crate) fn batch_worker(&self, cooldown: Option<Arc<backend::RequestCooldown>>) -> Self {
        let mut worker = Self::build(
            &self.cfg,
            self.profile.borrow().clone(),
            self.prompt_profile,
            self.backend.fork(),
        );
        worker.batch_worker = true;
        worker.lab_seed = self.lab_seed;
        worker.lab_batches.clone_from(&self.lab_batches);
        worker.batch_cap_rejected.set(self.batch_cap_rejected.get());
        worker.cooldown = cooldown;
        *worker.pool.borrow_mut() = self.pool.borrow().clone();
        worker.start_measurement();
        worker
    }

    pub(crate) fn set_work_pool(&self, pool: Option<Arc<crate::harness::WorkPool>>) {
        *self.pool.borrow_mut() = pool;
    }

    pub(crate) fn work_pool(&self) -> Option<Arc<crate::harness::WorkPool>> {
        self.pool.borrow().clone()
    }

    pub(crate) fn sub_worker(&self) -> Self {
        self.batch_worker(self.cooldown.clone())
    }

    pub(crate) fn pressure_signal(&self) -> Arc<AtomicBool> {
        self.pressure.clone()
    }

    pub(crate) fn absorb_worker(&self, worker: &Self) -> bool {
        if worker.batch_cap_rejected.get() {
            self.batch_cap_rejected.set(true);
        }
        if let Some(metrics) = worker.take_measurement() {
            self.measure(|total| total.add_worker(&metrics));
        }
        let previous = worker.profile.borrow();
        let mut profile = self.profile.borrow_mut();
        if previous.json_mode.is_none() {
            profile.json_mode = None;
        }
        if previous.think_knob.is_none() {
            profile.think_knob = None;
        }
        for note in &previous.notes {
            if !profile.notes.contains(note) {
                profile.note(note);
            }
        }
        let pressured = worker.pressure.load(Ordering::Relaxed);
        if pressured {
            self.pressure.store(true, Ordering::Relaxed);
        }
        pressured
    }

    pub(crate) fn emit_translator_identity(&self, managed: Option<&ManagedModel>) {
        activity::emit_ai(|| {
            let (model, id, source, device) = if let Some(managed) = managed {
                let (model, id, device) = managed.activity_identity();
                (model, id, TranslatorSource::SelfHost, Some(device))
            } else {
                let source = if is_loopback_endpoint(&self.base) {
                    TranslatorSource::Local
                } else {
                    TranslatorSource::External
                };
                (self.model.as_str(), self.model.as_str(), source, None)
            };
            AiEvent::Translator {
                model: model.into(),
                quantization: if managed.is_some_and(|model| {
                    model.profile().layout.server == crate::runtime::RequestServer::Ctranslate2
                }) {
                    Some("INT8".into())
                } else {
                    model_quantization(id)
                },
                source,
                device,
                prompt_profile: self.prompt_profile.map(|p| p.id.clone()),
                exact_count: self.prompt_profile.is_some_and(|profile| {
                    profile.output_constraint == crate::runtime::OutputConstraint::ExactArray
                }) && self.profile.borrow().json_mode.is_some(),
                free_length: self.prompt_profile.is_some_and(|profile| {
                    profile.output_constraint == crate::runtime::OutputConstraint::Array
                }) && self.profile.borrow().json_mode.is_some(),
            }
        });
    }

    pub(crate) fn prompt_profile(&self) -> Option<&'static PromptProfile> {
        self.prompt_profile
    }

    pub(crate) fn request_layout(&self) -> &'static RequestLayout {
        self.prompt_profile
            .map_or(&request_defaults().endpoint, |profile| &profile.layout)
    }

    pub fn batch_limits(&self) -> (usize, usize) {
        if !self.capabilities().batch_of_lines {
            return (1, usize::MAX);
        }
        match self.prompt_profile {
            Some(profile) => {
                #[cfg(debug_assertions)]
                if let Some(rows) =
                    bench_integer("RPGMRT_BENCH_BATCH_STRINGS").filter(|rows| *rows <= 128)
                {
                    let chars =
                        bench_integer("RPGMRT_BENCH_BATCH_CHARS").unwrap_or(profile.batch_chars);
                    return (rows, chars);
                }
                (profile.batch_strings, profile.batch_chars)
            }
            None => (
                self.cfg
                    .translation
                    .batch_strings
                    .unwrap_or(request_defaults().endpoint_batch_strings)
                    .max(1) as usize,
                self.cfg
                    .translation
                    .batch_chars
                    .unwrap_or(request_defaults().endpoint_batch_chars)
                    .max(100) as usize,
            ),
        }
    }

    pub fn prepare_line<'a>(&self, source: &'a str) -> crate::codes::PreparedLine<'a> {
        self.prepare_line_with_boundaries(source, crate::codes::EscapeBoundaries::default())
    }

    pub(crate) fn prepare_line_with_boundaries<'a>(
        &self,
        source: &'a str,
        boundaries: crate::codes::EscapeBoundaries,
    ) -> crate::codes::PreparedLine<'a> {
        crate::codes::PreparedLine::with_boundaries(
            source,
            self.prompt_profile
                .is_some_and(|profile| profile.preserve_edge_codes),
            boundaries,
        )
    }

    pub(crate) fn retry_context<'a>(&self, context: &'a str) -> &'a str {
        match self.prompt_profile {
            Some(profile) => char_prefix(
                context,
                profile
                    .context
                    .adjacent_chars_per_string
                    .min(profile.context_budget_chars),
            ),
            None => context,
        }
    }

    /// Whether the prompt profile translates `source` into `target`; any pair
    /// without a profile or with no listed directions.
    pub fn supports_pair(&self, source: &str, target: &str) -> bool {
        self.prompt_profile
            .is_none_or(|profile| profile.supports(source, target))
    }

    pub(crate) fn translation_only(&self) -> Result<bool> {
        Ok(!self.capabilities().conversation
            || self
                .prompt_profile
                .is_some_and(|profile| profile.translation_only)
            || crate::runtime::endpoint_translation_only(&self.model)?)
    }

    pub fn start_measurement(&self) {
        *self.measurements.borrow_mut() = Some(TranslationMeasurements::default());
    }

    /// Enable exact source-token measurement for known benchmark rows.
    pub fn measure_source_counts(&self, source_counts: HashMap<String, u64>) {
        self.measure(|metrics| metrics.source_counts = source_counts);
    }

    fn measure_request_source<'a>(&self, rows: impl IntoIterator<Item = &'a str>) {
        self.measure(|metrics| {
            let mut count = 0;
            let tokens = rows.into_iter().try_fold(0u64, |sum, row| {
                count += 1;
                metrics
                    .source_counts
                    .get(row)
                    .map(|tokens| sum.saturating_add(*tokens))
            });
            metrics.request_source = tokens.map(|tokens| (tokens, count));
        });
    }

    pub fn take_measurement(&self) -> Option<TranslationMeasurements> {
        self.measurements.borrow_mut().take()
    }

    pub fn take_first_batch_reply(&self) -> Option<FirstBatchReply> {
        self.measurements
            .borrow_mut()
            .as_mut()?
            .first_batch_reply
            .take()
    }

    pub(crate) fn note_accepted_single_length(&self) {
        self.measure(|metrics| {
            if !metrics.last_reply_measured {
                return;
            }
            if let Some(attempt) = metrics
                .measured_lengths
                .last_mut()
                .filter(|attempt| attempt.rows == 1 && !attempt.context_truncated)
            {
                attempt.accepted = true;
            }
        });
    }

    fn measure(&self, record: impl FnOnce(&mut TranslationMeasurements)) {
        if let Some(metrics) = self.measurements.borrow_mut().as_mut() {
            record(metrics);
        }
    }

    /// Configured thinking effort for a pipeline stage.
    pub fn stage_effort(&self, stage: &str) -> String {
        if stage == "translate"
            && self
                .prompt_profile
                .is_some_and(|profile| profile.reasoning_off != crate::runtime::ReasoningOff::None)
        {
            return "off".into();
        }
        if stage == "detect" {
            return "off".into(); // naming a language never needs reasoning
        }
        crate::config::thinking_level(&self.cfg).into()
    }

    /// Attach only *verified* knobs: unknown parameters 400 on some servers.
    ///
    /// The decision itself is [`thinking_request`], so the rule that decides how
    /// long a run takes can be tested without an endpoint.
    fn apply_thinking(&self, body: &mut Value, effort: &str) {
        let effort = match self.prompt_profile.map(|profile| profile.reasoning_off) {
            Some(crate::runtime::ReasoningOff::None) => return,
            Some(_) => "off",
            None => effort,
        };
        let profile = self.profile.borrow();
        let send = self.backend.thinking(&profile, &self.cfg, effort);
        if let Some(Value::Object(obj)) = send {
            let b = body.as_object_mut().unwrap();
            for (k, v) in obj {
                b.insert(k, v);
            }
        }
    }

    fn apply_json_mode(&self, body: &mut Value, format: ReplyFormat) -> bool {
        let format = match format {
            ReplyFormat::SingleArray => ReplyFormat::Batch(1),
            format => format,
        };
        let caps = self.capabilities();
        let schema = match format {
            ReplyFormat::Character => ("character_pronouns", &request_defaults().character_schema),
            ReplyFormat::Batch(count) | ReplyFormat::RepeatBatch(count)
                if caps.output == StructuredOutput::RootSchema =>
            {
                if self.request_layout().answer != RequestAnswer::Plain {
                    let exact = self.prompt_profile.is_none_or(|profile| {
                        profile.output_constraint == crate::runtime::OutputConstraint::ExactArray
                    });
                    caps.output.apply(
                        body,
                        "translations",
                        &provider::managed_array_schema(count, exact),
                        false,
                    );
                }
                return false;
            }
            ReplyFormat::Json | ReplyFormat::Batch(_) | ReplyFormat::RepeatBatch(_)
                if caps.output.wraps_array() =>
            {
                ("translations", &request_defaults().endpoint_batch_schema)
            }
            _ => return false,
        };
        caps.output.apply(body, schema.0, schema.1, false);
        !matches!(format, ReplyFormat::Character) && caps.output.wraps_array()
    }

    /// Throughput of the last call feeds the profile so the next run can
    /// estimate its runtime from the previous one.
    ///
    /// The in-memory copy is updated every batch — that is what the next batch's
    /// estimate reads — but the file that holds it is rewritten at most once a
    /// minute: `providers.json` carries every endpoint's profile, and a 1 000-
    /// batch run has no business re-reading and re-writing the whole of it once
    /// per batch. `save_profile` writes the final number when the run ends.
    pub fn note_batch_time(&self, n: usize) {
        if self.batch_worker {
            return;
        }
        let Some((duration, _)) = *self.last_call.borrow() else {
            return;
        };
        self.note_throughput(n, duration);
    }

    pub(crate) fn note_throughput(&self, n: usize, duration: f64) {
        if n == 0 {
            return;
        }
        {
            let mut prof = self.profile.borrow_mut();
            prof.measured.insert(
                "last_call".into(),
                json!({"n": n, "seconds": (duration * 10.0).round() / 10.0}),
            );
        }
        let now = std::time::SystemTime::now();
        let stale = match *self.profile_saved.borrow() {
            Some(t) => now
                .duration_since(t)
                .map(|d| d.as_secs() >= 60)
                .unwrap_or(true),
            None => true,
        };
        if stale {
            self.save_profile();
        }
    }

    /// Persist the profile (throughput, demoted knobs, notes) to
    /// `providers.json`. Called on a throttle during a run and once at its end.
    pub fn save_profile(&self) {
        let profile = self.profile.borrow();
        let current = profile.to_value();
        if self.saved_profile_value.borrow().as_ref() == Some(&current) {
            return;
        }
        self.backend.save_profile(&profile);
        *self.saved_profile_value.borrow_mut() = Some(current);
        *self.profile_saved.borrow_mut() = Some(std::time::SystemTime::now());
    }

    /// Send a request with the retry ladder: a 400
    /// demotes the knob that caused it, an empty reply at a token limit raises
    /// the limit, transport errors back off and retry.
    fn post(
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
                        wait_for_retry(Duration::from_secs(2 * (u64::from(attempt) + 1)), false)?;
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

    /// One chat completion. `stage` picks the thinking budget, `want_json`
    /// opts into the endpoint's verified JSON grammar.
    // Keep the public call signature for callers that set request options individually.
    #[allow(clippy::too_many_arguments)]
    pub fn chat(
        &self,
        system: &str,
        user: &str,
        temperature: Option<f64>,
        max_tokens: Option<i64>,
        stage: &str,
        thinking: Option<&str>,
        want_json: bool,
    ) -> Result<String> {
        self.chat_request(
            system,
            user,
            temperature,
            max_tokens,
            stage,
            thinking,
            if want_json {
                ReplyFormat::Json
            } else {
                ReplyFormat::Plain
            },
        )
    }

    pub(crate) fn character_pronouns(&self, evidence: &Value) -> Result<String> {
        let (temperature, max_tokens) = self.request_layout().character_sampling();
        note_next_call("character pronouns");
        self.chat_request(
            self.request_layout().text("character_system"),
            &evidence.to_string(),
            Some(temperature),
            Some(max_tokens),
            "character",
            Some("off"),
            ReplyFormat::Character,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn chat_request(
        &self,
        system: &str,
        user: &str,
        temperature: Option<f64>,
        max_tokens: Option<i64>,
        stage: &str,
        thinking: Option<&str>,
        format: ReplyFormat,
    ) -> Result<String> {
        let body = self.chat_body(
            system,
            user,
            temperature,
            max_tokens,
            stage,
            thinking,
            format,
        );
        note_next_call(&format!("stage {stage}"));
        self.post(body, format, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn chat_body(
        &self,
        system: &str,
        user: &str,
        temperature: Option<f64>,
        max_tokens: Option<i64>,
        stage: &str,
        thinking: Option<&str>,
        format: ReplyFormat,
    ) -> Value {
        let mut body = json!({
            "model": self.model,
            "messages": [
                {"role": "system", "content": system},
                {"role": "user", "content": user},
            ],
            "temperature": temperature.unwrap_or(self.cfg.translation.temperature.unwrap_or(request_defaults().endpoint_temperature)),
        });
        #[cfg(debug_assertions)]
        if let Some(seed) = bench_integer("RPGMRT_BENCH_SEED").filter(|seed| {
            *seed <= u32::MAX as usize && self.prompt_profile.is_some() && stage == "translate"
        }) {
            body["seed"] = json!(seed);
        }
        if let Some(seed) = self.lab_seed {
            body["seed"] = json!(seed);
            body["cache_prompt"] = json!(false);
        }
        let caps = self.capabilities();
        let profile_sampling = self
            .prompt_profile
            .filter(|_| stage == "translate" && caps.sampling != Some(false));
        if let Some(prompt) = profile_sampling {
            let sampling = &prompt.sampling;
            body["temperature"] = json!(sampling.temperature);
            body["top_p"] = json!(sampling.top_p);
            body["top_k"] = json!(sampling.top_k);
            body["min_p"] = json!(sampling.min_p);
            body["repeat_penalty"] = json!(sampling.repeat_penalty);
            sampling.apply_dry(&mut body);
        } else if let Some(mt) = max_tokens
            .or(self.cfg.translation.max_tokens)
            .filter(|_| stage != "translate")
        {
            body["max_tokens"] = json!(mt);
        }
        if let ReplyFormat::GuardedSingle { cap, retry } = format {
            body["max_tokens"] = json!(cap);
            if retry && caps.sampling != Some(false) {
                let penalty = body["repeat_penalty"].as_f64().unwrap_or(1.0);
                body["repeat_penalty"] = json!(penalty.max(1.0) + 0.2);
            }
        }
        if format.batch_rows().is_some() && !self.batch_cap_rejected.get() {
            if let Some(cap) = max_tokens {
                body["max_tokens"] = json!(cap);
            }
        }
        if matches!(format, ReplyFormat::RepeatBatch(_))
            && self.prompt_profile.is_some()
            && caps.sampling != Some(false)
        {
            let penalty = body["repeat_penalty"].as_f64().unwrap_or(1.0);
            body["repeat_penalty"] = json!(penalty.max(1.0) + 0.2);
        }
        let effort = match thinking {
            Some(e) if ["off", "low", "medium", "high", "xhigh"].contains(&e) => e.to_string(),
            _ => self.stage_effort(stage),
        };
        self.apply_thinking(&mut body, &effort);
        let wrapped = self.apply_json_mode(&mut body, format);
        if caps.sampling == Some(false) {
            body.as_object_mut()
                .expect("chat request object")
                .remove("temperature");
        }
        self.measure(|metrics| metrics.last_response_wrapped = wrapped);
        if wrapped {
            // The grammar forces a wrapper object; tell the model so the prompt
            // and the enforced shape agree (parse_json_array extracts).
            let sys = format!(
                "{system}\n{}",
                self.request_layout().text("endpoint_wrapper")
            );
            body.as_object_mut().unwrap().insert(
                "messages".into(),
                json!([{"role": "system", "content": sys}, {"role": "user", "content": user}]),
            );
        }
        if stage == "translate" && self.request_layout().instructions == Instructions::None {
            body["messages"] = json!([{"role": "user", "content": user}]);
        }
        body
    }

    fn native_request(&self) -> Option<&'static NativeRequest> {
        self.prompt_profile
            .filter(|profile| profile.layout.instructions == Instructions::NativeTemplate)
            .and_then(|profile| profile.request.as_ref())
    }

    /// The request for `text` in the profile's native shape, or `None` when
    /// the profile uses RPGT's own instructions.
    fn native_turn(
        &self,
        text: String,
        source_lang: &str,
        target_lang: &str,
        context: Option<&str>,
        terms: &[(&str, &str)],
        retry: bool,
    ) -> Result<Option<NativeTurn>> {
        let Some(request) = self.native_request() else {
            return Ok(None);
        };
        if let Some(refusal) = self
            .prompt_profile
            .and_then(|profile| profile.pair_refusal(source_lang, target_lang))
        {
            bail!(refusal);
        }
        let mut kwargs = request.language_kwargs(source_lang, target_lang)?;
        let text = request.user_message(&text, source_lang, target_lang, retry)?;
        if let (Some(name), Some(context)) = (
            &request.context_kwarg,
            context.filter(|context| !context.trim().is_empty()),
        ) {
            kwargs.insert(name.clone(), context.into());
        }
        if let Some(name) = request
            .glossary_kwarg
            .as_ref()
            .filter(|_| !terms.is_empty())
        {
            let entries = terms
                .iter()
                .map(|(source, target)| json!({"source": source, "target": target}))
                .collect();
            kwargs.insert(name.clone(), Value::Array(entries));
        }
        Ok(Some(NativeTurn { text, kwargs }))
    }

    /// Translation requests go out in the profile's native shape when it has
    /// one; otherwise as RPGT's system and user messages.
    #[allow(clippy::too_many_arguments)]
    fn translation_request(
        &self,
        native: Option<&NativeTurn>,
        system: &str,
        user: &str,
        temperature: Option<f64>,
        max_tokens: Option<i64>,
        format: ReplyFormat,
        languages: (&str, &str),
    ) -> Result<String> {
        if let Some(turn) = native {
            return self.native_post(
                turn,
                temperature,
                max_tokens,
                format,
                "translate",
                languages,
            );
        }
        let body = self.chat_body(
            system,
            user,
            temperature,
            max_tokens,
            "translate",
            None,
            format,
        );
        note_next_call("stage translate");
        self.post(body, format, Some(languages))
    }

    /// Post one native turn: only the text as the user message, with the
    /// profile's template options.
    fn native_post(
        &self,
        turn: &NativeTurn,
        temperature: Option<f64>,
        max_tokens: Option<i64>,
        format: ReplyFormat,
        stage: &str,
        languages: (&str, &str),
    ) -> Result<String> {
        let mut body = self.chat_body(
            "",
            &turn.text,
            temperature,
            max_tokens,
            "translate",
            None,
            format,
        );
        body["messages"] = json!([{"role": "user", "content": turn.text}]);
        if !turn.kwargs.is_empty() {
            let kwargs = body
                .as_object_mut()
                .expect("a chat body is an object")
                .entry("chat_template_kwargs")
                .or_insert_with(|| json!({}));
            if let Some(kwargs) = kwargs.as_object_mut() {
                kwargs.extend(turn.kwargs.clone());
            }
        }
        note_next_call(&format!("stage {stage}"));
        self.post(body, format, Some(languages))
    }

    /// Improve's candidate for one masked line in the profile's native shape,
    /// with the earlier lines as its context; `None` when the profile uses
    /// RPGT's own instructions.
    pub(crate) fn improve_native(
        &self,
        masked: &str,
        source_lang: &str,
        target_lang: &str,
        context: &str,
        temperature: f64,
    ) -> Result<Option<String>> {
        if self.request_layout().improve != ImproveLayout::Native {
            return Ok(None);
        }
        let context = self.retry_context(context);
        let text = self.translation_input(&[masked])?;
        let Some(turn) =
            self.native_turn(text, source_lang, target_lang, Some(context), &[], false)?
        else {
            return Ok(None);
        };
        let format = if self.request_layout().answer == RequestAnswer::Plain {
            ReplyFormat::Plain
        } else {
            ReplyFormat::Batch(1)
        };
        let answer = self.native_post(
            &turn,
            Some(temperature),
            None,
            format,
            "improve candidates",
            (source_lang, target_lang),
        )?;
        if self.request_layout().answer == RequestAnswer::Plain {
            return Ok(plain_answer(&answer)?.pop());
        }
        let rows: Vec<String> = serde_json::from_str(answer.trim())
            .context("the model did not answer with a JSON array")?;
        ensure!(
            rows.len() == 1,
            "expected one translation, got {}",
            rows.len()
        );
        Ok(rows.into_iter().next())
    }

    /// Whether the profile has its own request shape (no instructions).
    pub(crate) fn native_improve(&self) -> bool {
        self.request_layout().improve == ImproveLayout::Native
    }

    pub(crate) fn supports_improve_judgment(&self) -> bool {
        self.capabilities().schema_for_judgment().is_some()
    }

    pub(crate) fn improve_chat(
        &self,
        messages: &[Value],
        temperature: f64,
        stage: &str,
        schema: Option<&Value>,
    ) -> Result<String> {
        let caps = self.capabilities();
        let mut body = json!({
            "model": self.model, "messages": messages,
        });
        if caps.sampling != Some(false) {
            body["temperature"] = json!(temperature);
        }
        if let Some(schema) = schema {
            let output = caps
                .schema_for_judgment()
                .context("The judge does not support a JSON schema")?;
            output.apply(&mut body, "improve", schema, true);
        }
        self.apply_thinking(&mut body, "off");
        note_next_call(stage);
        self.post(
            body,
            if schema.is_some() {
                ReplyFormat::Constrained
            } else {
                ReplyFormat::Plain
            },
            None,
        )
    }

    /// Ask the model which language a sample of strings is written in.
    /// Open-ended naming: no candidate menu, so unlisted languages stay nameable.
    pub fn detect_language(&self, samples: &[String]) -> Result<String> {
        let joined = samples
            .iter()
            .take(120)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        let sample: String = joined.chars().take(6000).collect();
        let layout = self.request_layout();
        let defaults = request_defaults();
        let user = layout.render("detect_user", &[("sample", &sample)]);
        // Reasoning models can spend tokens on the thinking pass before the answer.
        let raw = self.chat(
            layout.text("detect_system"),
            &user,
            Some(defaults.detect_temperature),
            Some(defaults.detect_max_tokens),
            "detect",
            Some("off"),
            false,
        )?;
        let out = detect_display_name(&raw);
        if out.is_empty() || out.chars().count() > 40 {
            let error = format!("language detection failed: {:?}", clip(&raw, 100));
            let detail = if self.trace_raw {
                &error
            } else {
                "language detection returned no usable language name"
            };
            telemetry::log_error(
                "LanguageDetectionError",
                detail,
                None,
                None,
                "language_detection",
                None,
            );
            bail!("{error}");
        }
        Ok(out)
    }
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

    fn translate_scene_recovering(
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

    fn translation_input(&self, strings: &[impl AsRef<str> + serde::Serialize]) -> Result<String> {
        match self.request_layout().input {
            RequestInput::Text if strings.len() == 1 => Ok(strings[0].as_ref().to_owned()),
            RequestInput::Text => bail!("a one-line request layout got {} lines", strings.len()),
            _ => Ok(serde_json::to_string(strings)?),
        }
    }

    fn scene_native_turn(&self, batch: BatchRequest<'_>) -> Result<Option<NativeTurn>> {
        if self.native_request().is_none() {
            return Ok(None);
        }
        let strings = batch.strings;
        let text = self.translation_input(strings)?;
        // Neighbouring lines go with a single line; a batch's lines are each
        // other's context already.
        let context = batch
            .contexts
            .filter(|_| {
                strings.len() == 1
                    && self.request_layout().adjacent_context == ContextPlacement::TemplateKwarg
            })
            .and_then(|rows| rows.first())
            .map(|row| self.retry_context(row));
        let cap = self
            .prompt_profile
            .filter(|profile| profile.layout.glossary == ContextPlacement::TemplateKwarg)
            .map_or(0, |profile| profile.context.glossary_entries);
        let terms: Vec<_> = batch
            .glossary
            .iter()
            .filter(|(source, target)| {
                !target.is_empty() && strings.iter().any(|text| text.contains(source.as_str()))
            })
            .take(cap)
            .map(|(source, target)| (source.as_str(), target.as_str()))
            .collect();
        self.native_turn(
            text,
            batch.source_lang,
            batch.target_lang,
            context,
            &terms,
            false,
        )
    }

    fn scene_messages(&self, batch: BatchRequest<'_>) -> Result<(String, String)> {
        let BatchRequest {
            strings,
            source_lang,
            target_lang,
            contexts,
            glossary,
            decisions,
            scene,
            ..
        } = batch;
        let prompt = self.prompt_profile;
        let layout = self.request_layout();
        let mut system = match layout.instructions {
            Instructions::Full => system_prompt(layout, source_lang, target_lang),
            Instructions::Minimal => prompt
                .expect("managed profile template")
                .system_prompt
                .replace("{src}", source_lang)
                .replace("{tgt}", target_lang),
            Instructions::None | Instructions::NativeTemplate => String::new(),
        };
        if !system.is_empty() {
            system.push('\n');
            system.push_str(layout.text("game_text_rule"));
        }
        let mut context_budget = prompt.map_or(usize::MAX, |profile| profile.context_budget_chars);
        let blocks = prompt.map(|profile| &profile.context);
        let endpoint = &request_defaults().endpoint_context;
        if layout.context == ContextPlacement::SystemBlock {
            scene.append(layout, &mut system, &mut context_budget);
            if blocks.map_or(endpoint.display_context, |caps| caps.display_context) {
                scene.append_shown(layout, &mut system, &mut context_budget);
            }
        }
        if layout.glossary == ContextPlacement::SystemBlock {
            append_context_block(
                &mut system,
                &mut context_budget,
                layout.text("terminology_heading"),
                glossary
                    .iter()
                    .filter(|(_, target)| !target.is_empty())
                    .take(blocks.map_or(endpoint.glossary_entries, |caps| caps.glossary_entries))
                    .map(|(source, target)| format!("{source} -> {target}")),
            );
            append_context_block(
                &mut system,
                &mut context_budget,
                layout.text("names_heading"),
                glossary
                    .iter()
                    .filter(|(_, target)| target.is_empty())
                    .take(blocks.map_or(endpoint.game_names, |caps| caps.game_names))
                    .map(|(source, _)| source.clone()),
            );
        }
        if layout.context == ContextPlacement::SystemBlock {
            append_context_block(
                &mut system,
                &mut context_budget,
                layout.text("decisions_heading"),
                decisions
                    .iter()
                    .take(blocks.map_or(endpoint.accepted_translations, |caps| {
                        caps.accepted_translations
                    }))
                    .map(|(source, target)| format!("{source} -> {target}")),
            );
        }
        let adjacent_cap = blocks.map_or(
            endpoint.adjacent_chars_per_string.unwrap_or(usize::MAX),
            |caps| caps.adjacent_chars_per_string,
        );
        let contexts = contexts.filter(|rows| {
            context_budget > 0 && adjacent_cap > 0 && rows.iter().any(|row| !row.is_empty())
        });
        if let (ContextPlacement::SystemBlock, Some(contexts)) = (layout.adjacent_context, contexts)
        {
            let heading = layout.text("adjacent_heading").trim_end();
            let mut started = false;
            for (index, context) in contexts.iter().take(strings.len()).enumerate() {
                let prefix = format!("[{index}] ");
                let heading_cost = if started {
                    0
                } else {
                    heading.chars().count() + 1
                };
                let overhead = heading_cost + prefix.chars().count() + 1;
                let limit = context_budget.saturating_sub(overhead).min(adjacent_cap);
                let context = char_prefix(context, limit);
                if context.is_empty() {
                    continue;
                }
                if !started {
                    system.push_str(heading);
                    started = true;
                }
                system.push('\n');
                system.push_str(&prefix);
                system.push_str(context);
                context_budget -= overhead + context.chars().count();
            }
            if started {
                system.push('\n');
            }
        }
        let row_fields =
            contexts.filter(|_| layout.adjacent_context == ContextPlacement::RowFields);
        let json_rows = if let Some(contexts) = row_fields {
            let payload: Vec<_> = strings
                .iter()
                .enumerate()
                .map(|(index, text)| {
                    let context = contexts.get(index).map_or("", String::as_str);
                    let context = char_prefix(context, context_budget.min(adjacent_cap));
                    context_budget -= context.chars().count();
                    json!({"t": text, "c": context})
                })
                .collect();
            serde_json::to_string(&payload)?
        } else {
            self.translation_input(strings)?
        };
        let user = match layout.input {
            RequestInput::JsonArray | RequestInput::Text => json_rows,
            RequestInput::NumberedJsonArray => layout.render(
                if row_fields.is_some() {
                    "batch_context_user"
                } else {
                    "batch_user"
                },
                &[
                    ("count", &strings.len().to_string()),
                    ("src", source_lang),
                    ("tgt", target_lang),
                    ("rows", &json_rows),
                    ("BATCH_CONTEXT_RULE", layout.text("batch_context_rule")),
                    ("BATCH_LENGTH_RULE", layout.text("batch_length_rule")),
                    ("BATCH_CODES_RULE", layout.text("batch_codes_rule")),
                ],
            ),
        };
        Ok((system, user))
    }

    fn translate_scene_request(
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
            return Ok(arr.into_iter().map(|answer| Ok(Some(answer))).collect());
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

    fn translate_split(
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
    fn translate_via_lines(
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
            context,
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
        context: Option<&str>,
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

    fn strategies(&self, n: usize) -> Vec<(&'static str, SingleFn)> {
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
        context: Option<&str>,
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

    fn can_guard_single(&self) -> bool {
        self.prompt_profile.is_some_and(|profile| {
            profile.single_output_guard
                && self.capabilities().tokenizer
                && self.profile_thinking_off(profile)
        })
    }

    fn profile_thinking_off(&self, profile: &PromptProfile) -> bool {
        !profile.reasoning_used
            && (profile.reasoning_off == crate::runtime::ReasoningOff::None
                || self.profile.borrow().think_knob.is_some()
                || self.profile.borrow().thinking == Some(false))
    }

    fn single_format(&self, original: &str, after_batch_cap: bool) -> ReplyFormat {
        match self.single_cap(original) {
            Some(cap) => ReplyFormat::GuardedSingle { cap, retry: false },
            None => ReplyFormat::Single { after_batch_cap },
        }
    }

    fn single_cap(&self, original: &str) -> Option<u64> {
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

    fn batch_cap(&self, strings: &[String]) -> Option<i64> {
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

    fn endpoint_batch_multiplier(&self) -> Option<u64> {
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

    fn request_single(
        &self,
        user: &str,
        native: Option<&NativeTurn>,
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

    fn single_numbered(
        &self,
        original: &str,
        source_lang: &str,
        target_lang: &str,
        context: Option<&str>,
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
        context: Option<&str>,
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

    fn single_numbered_masked(
        &self,
        original: &str,
        (masked, tokens): (&str, &[String]),
        source_lang: &str,
        target_lang: &str,
        context: Option<&str>,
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

    fn single_plain(
        &self,
        original: &str,
        source_lang: &str,
        target_lang: &str,
        context: Option<&str>,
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
    fn single_turn(
        &self,
        mut user: String,
        text: &str,
        original: &str,
        (source, target): (&str, &str),
        context: Option<&str>,
        note: &str,
        format: ReplyFormat,
    ) -> SingleResult {
        let layout = self.request_layout();
        if let (SingleContext::UserBlock, Some(context)) = (layout.single_context, context) {
            user.push_str(&layout.render("single_context", &[("context", context)]));
        }
        if layout.single_input == SingleInput::InstructedText {
            return self.request_single(&user, None, original, note, format, (source, target));
        }
        let Ok(input) = self.translation_input(&[text]) else {
            return Ok(None);
        };
        let context = context.filter(|_| layout.single_context == SingleContext::TemplateKwarg);
        // An unsupported language pair already failed the line's first request.
        let Ok(native) = self.native_turn(input.clone(), source, target, context, &[], true) else {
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

#[cfg(debug_assertions)]
fn bench_integer(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()?
        .parse()
        .ok()
        .filter(|number| *number > 0)
}

fn rejects_batch_cap(body: &str) -> bool {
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

/// A native one-line reply: the translation itself, as plain text.
fn plain_answer(raw: &str) -> Result<Vec<String>> {
    let answer = raw.trim();
    ensure!(!answer.is_empty(), "empty answer");
    Ok(vec![answer.to_string()])
}

/// Normalize a single-string response to the bare translated text.
fn bare(raw: &str) -> Option<String> {
    let mut t = raw.trim().to_string();
    if t.is_empty() {
        return None;
    }
    if t.starts_with('[') {
        if let Ok(arr) = parse_json_array(&t) {
            if let Some(first) = arr.first() {
                t = first.clone();
            }
        }
    }
    let chars: Vec<char> = t.chars().collect();
    if chars.len() >= 2 && chars.first() == chars.last() && matches!(chars[0], '"' | '\'') {
        t = chars[1..chars.len() - 1].iter().collect();
    }
    let t = t.trim().to_string();
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A local server that answers every chat request with `reply` and
    /// records the request bodies.
    fn recording_server(reply: &'static str) -> (String, Arc<std::sync::Mutex<Vec<Value>>>) {
        sequence_server(vec![reply])
    }

    /// A server that answers chat requests with `replies` in order, then
    /// repeats the last, recording every request body.
    fn sequence_server(replies: Vec<&'static str>) -> (String, Arc<std::sync::Mutex<Vec<Value>>>) {
        capture_server(replies, |body| serde_json::from_slice(body).unwrap())
    }

    fn capture_server<T: Send + 'static>(
        replies: Vec<&'static str>,
        capture: impl Fn(&[u8]) -> T + Send + 'static,
    ) -> (String, Arc<std::sync::Mutex<Vec<T>>>) {
        capture_server_with(
            replies,
            capture,
            |reply| json!({"choices": [{"message": {"content": reply}, "finish_reason": "stop"}]}),
        )
    }

    fn capture_server_with<T: Send + 'static>(
        replies: Vec<&'static str>,
        capture: impl Fn(&[u8]) -> T + Send + 'static,
        respond: impl Fn(&str) -> Value + Send + Sync + 'static,
    ) -> (String, Arc<std::sync::Mutex<Vec<T>>>) {
        capture_server_with_status(replies, capture, move |reply| (200, respond(reply)))
    }

    fn capture_server_with_status<T: Send + 'static>(
        replies: Vec<&'static str>,
        capture: impl Fn(&[u8]) -> T + Send + 'static,
        respond: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static,
    ) -> (String, Arc<std::sync::Mutex<Vec<T>>>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let respond = Arc::new(respond);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = ready_tx.send(());
            let mut reply_index = 0;
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut input = BufReader::new(&stream);
                let mut request = String::new();
                if !matches!(input.read_line(&mut request), Ok(n) if n > 0) {
                    continue;
                }
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    match input.read_line(&mut line) {
                        Ok(0) | Err(_) => break,
                        Ok(_) if line == "\r\n" => break,
                        Ok(_) => {
                            if let Some(value) =
                                line.to_ascii_lowercase().strip_prefix("content-length:")
                            {
                                length = value.trim().parse().unwrap();
                            }
                        }
                    }
                }
                let mut body = vec![0; length];
                if input.read_exact(&mut body).is_err() {
                    continue;
                }
                if request.starts_with("POST /tokenize") {
                    let response = json!({"tokens": [1, 2, 3]}).to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 Reply\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    );
                    continue;
                }
                record.lock().unwrap().push(capture(&body));
                let reply = replies[reply_index.min(replies.len() - 1)];
                reply_index += 1;
                let respond = Arc::clone(&respond);
                std::thread::spawn(move || {
                    let (status, response) = respond(reply);
                    let response = response.to_string();
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    );
                });
            }
        });
        let _ = ready_rx.recv();
        (base, seen)
    }

    #[test]
    fn stop_prevents_an_http_retry_after_an_in_flight_failure() {
        let ctl = crate::pipeline::Ctl::silent();
        let cancel = ctl.cancel_trigger();
        let (base, calls) = capture_server_with_status(
            vec!["failure", r#"["Open the door."]"#],
            |_| (),
            move |reply| {
                if reply == "failure" {
                    cancel();
                    (503, json!({"error": "Unavailable"}))
                } else {
                    (200, json!({"choices": [{"message": {"content": reply}}]}))
                }
            },
        );
        let _progress = RateLimitProgress::install(&ctl);
        let err = endpoint_fixture(base)
            .translate_batch(
                &["扉を開けて。".into()],
                "Japanese",
                "English",
                None,
                &[],
                &[],
                0,
            )
            .unwrap_err();
        assert!(err.to_string().contains("cancelled"), "{err:#}");
        assert_eq!(calls.lock().unwrap().len(), 1);
    }

    #[test]
    fn large_usage_values_saturate_request_and_worker_measurements() {
        let (base, _) = capture_server_with(
            vec![r#"["Open the door."]"#],
            |_| (),
            |reply| {
                json!({
                    "choices": [{"message": {"content": reply}, "finish_reason": "stop"}],
                    "usage": {
                        "prompt_tokens": u64::MAX,
                        "prompt_tokens_details": {"cached_tokens": u64::MAX},
                        "completion_tokens": u64::MAX,
                        "total_tokens": u64::MAX
                    }
                })
            },
        );
        let llm = endpoint_fixture(base);
        llm.start_measurement();
        for _ in 0..2 {
            let worker = llm.batch_worker(None);
            for _ in 0..2 {
                let reply = worker
                    .translate_batch(
                        &["扉を開けて。".into()],
                        "Japanese",
                        "English",
                        None,
                        &[],
                        &[],
                        0,
                    )
                    .unwrap();
                assert_eq!(reply, ["Open the door."]);
            }
            assert_eq!(
                worker.measurements.borrow().as_ref().unwrap().total_tokens,
                u64::MAX
            );
            llm.absorb_worker(&worker);
        }
        let sum = llm.take_measurement().unwrap();
        assert_eq!(sum.prompt_tokens, u64::MAX);
        assert_eq!(sum.cached_prompt_tokens, u64::MAX);
        assert_eq!(sum.completion_tokens, u64::MAX);
    }

    #[test]
    fn external_single_line_replays_rejected_limits_and_remembers_them() {
        for (status, message) in [
            (400, "Unsupported parameter: max_tokens"),
            (422, "max_tokens must be at most 4096"),
        ] {
            let (base, seen) = capture_server_with_status(
                vec!["Reject", "Answer", "Next answer"],
                |body| serde_json::from_slice::<Value>(body).unwrap(),
                move |reply| {
                    if reply == "Reject" {
                        (status, json!({"error": {"message": message}}))
                    } else {
                        (
                            200,
                            json!({"choices": [{"message": {"content": reply}, "finish_reason": "stop"}]}),
                        )
                    }
                },
            );
            let llm = Llm::from_backend(
                &crate::config::defaults(),
                Profile {
                    base,
                    model: "fixture".into(),
                    ..Profile::default()
                },
                None,
                Box::new(EndpointBackend::external_fixture()),
            )
            .unwrap();
            let worker = llm.batch_worker(None);
            assert_eq!(
                worker
                    .translate_single("Source", "English", "French", None)
                    .as_deref(),
                Some("Answer")
            );
            assert_eq!(
                llm.translate_single("Next source", "English", "French", None)
                    .as_deref(),
                Some("Next answer")
            );
            let requests = seen.lock().unwrap();
            assert_eq!(requests.len(), 3);
            let mut capped = requests[0].clone();
            assert_eq!(
                capped.as_object_mut().unwrap().remove("max_tokens"),
                Some(json!(8_000))
            );
            assert_eq!(capped, requests[1]);
            assert!(requests[2].get("max_tokens").is_none());
        }
    }

    #[test]
    fn endpoint_single_line_discards_truncated_content() {
        let (base, seen) = capture_server_with(
            vec!["Partial answer"],
            |body| serde_json::from_slice::<Value>(body).unwrap(),
            |reply| json!({"choices": [{"message": {"content": reply}, "finish_reason": "length"}]}),
        );
        let llm = endpoint_fixture(base);
        assert!(llm
            .translate_single("Source", "English", "French", None)
            .is_none());
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn external_single_line_discards_content_cut_off_at_the_cap() {
        let (base, seen) = capture_server_with(
            vec!["Partial answer"],
            |body| serde_json::from_slice::<Value>(body).unwrap(),
            |reply| {
                json!({"choices": [{"message": {"content": reply}, "finish_reason": "length"}],
                           "usage": {"completion_tokens": 8000}})
            },
        );
        let llm = Llm::from_backend(
            &crate::config::defaults(),
            Profile {
                base,
                model: "fixture".into(),
                ..Profile::default()
            },
            None,
            Box::new(EndpointBackend::external_fixture()),
        )
        .unwrap();
        assert!(llm
            .translate_single("Source", "English", "French", None)
            .is_none());
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["max_tokens"], 8_000);
    }

    #[test]
    fn endpoint_single_line_retries_a_persistent_timeout_once() {
        let (base, seen) = capture_server_with(
            vec!["Answer"],
            |body| serde_json::from_slice::<Value>(body).unwrap(),
            |reply| {
                std::thread::sleep(Duration::from_secs(10));
                json!({"choices": [{"message": {"content": reply}, "finish_reason": "stop"}]})
            },
        );
        let mut llm = endpoint_fixture(base);
        llm.timeout = 8;
        assert!(llm
            .translate_single("Source", "English", "French", None)
            .is_none());
        assert_eq!(seen.lock().unwrap().len(), 2);
    }

    #[test]
    fn endpoint_single_line_recovers_when_the_model_finishes_loading() {
        let (base, seen) = capture_server_with(
            vec!["Loading", "Answer"],
            |body| serde_json::from_slice::<Value>(body).unwrap(),
            |reply| {
                if reply == "Loading" {
                    std::thread::sleep(Duration::from_secs(10));
                }
                json!({"choices": [{"message": {"content": reply}, "finish_reason": "stop"}]})
            },
        );
        let mut llm = endpoint_fixture(base);
        llm.timeout = 8;
        assert_eq!(
            llm.translate_single("Source", "English", "French", None)
                .as_deref(),
            Some("Answer")
        );
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert!(requests
            .iter()
            .all(|request| request.get("max_tokens").is_none()));
    }

    fn endpoint_fixture(base: String) -> Llm {
        Llm::from_backend(
            &crate::config::defaults(),
            Profile {
                base,
                model: "fixture".into(),
                ..Profile::default()
            },
            None,
            Box::new(EndpointBackend::default()),
        )
        .unwrap()
    }

    #[test]
    fn endpoint_settings_apply_to_unmatched_models_and_only_transport_to_catalogue_models() {
        let mut cfg = crate::config::defaults();
        cfg.connection.timeout = Some(47);
        cfg.translation.parallel_requests = Some(7);
        cfg.translation.batch_strings = Some(91);
        cfg.translation.batch_chars = Some(9001);
        cfg.translation.temperature = Some(1.9);
        cfg.translation.max_tokens = Some(17);
        cfg.translation.no_thinking = Some(true);
        cfg.translation.thinking_effort = Some("low".into());
        let profile = Profile {
            think_knob: Some(json!({"reasoning_effort":"none"})),
            ..Profile::default()
        };
        let create = |prompt| {
            Llm::from_backend(
                &cfg,
                profile.clone(),
                prompt,
                Box::new(EndpointBackend::default()),
            )
            .unwrap()
        };
        let generic = create(None);
        let prompt = crate::runtime::prompt_profile("index-translate-2b").unwrap();
        let catalogue = create(Some(prompt));
        for client in [&generic, &catalogue] {
            assert_eq!(client.timeout, 47);
            assert_eq!(client.capabilities().max_parallel_requests, 7);
        }
        assert_eq!(generic.batch_limits(), (91, 9001));
        assert_eq!(
            catalogue.batch_limits(),
            (prompt.batch_strings, prompt.batch_chars)
        );
        let generic_body =
            generic.chat_body("", "sample", None, None, "review", None, ReplyFormat::Plain);
        assert_eq!(generic_body["temperature"], 1.9);
        assert_eq!(generic_body["max_tokens"], 17);
        assert_eq!(generic_body["reasoning_effort"], "none");
        assert_eq!(generic.stage_effort("translate"), "low");
        let catalogue_review =
            catalogue.chat_body("", "sample", None, None, "review", None, ReplyFormat::Plain);
        assert!(catalogue_review.get("max_tokens").is_none());
        assert_eq!(catalogue_review["reasoning_effort"], "none");
        let catalogue_body = catalogue.chat_body(
            "",
            "sample",
            None,
            None,
            "translate",
            Some("high"),
            ReplyFormat::Batch(1),
        );
        assert_eq!(catalogue_body["temperature"], prompt.sampling.temperature);
        assert_eq!(catalogue_body["top_p"], prompt.sampling.top_p);
        assert_eq!(catalogue_body["top_k"], prompt.sampling.top_k);
        assert_eq!(catalogue_body["reasoning_effort"], "none");
    }

    #[test]
    fn request_layout_wire_goldens() {
        let expected = include_str!("../../../tests/request-layout.golden");
        let known: std::collections::HashSet<_> = expected
            .lines()
            .filter_map(|line| line.split_once(' ').map(|(id, _)| id))
            .collect();
        let mut profiles = crate::runtime::parse_prompt_profiles(include_str!(
            "../../../catalogue/prompt-profiles.json"
        ))
        .unwrap();
        profiles.extend(
            crate::runtime::parse_prompt_profiles(include_str!(
                "../../../bench/prompt-profiles.json"
            ))
            .unwrap()
            .into_iter()
            .filter(|profile| known.contains(profile.id.as_str())),
        );
        let profiles = profiles
            .into_iter()
            .filter(|profile| profile.layout.server == crate::runtime::RequestServer::LlamaCpp)
            .map(|profile| {
                let profile: &'static PromptProfile = Box::leak(Box::new(profile));
                (profile.id.as_str(), Some(profile))
            })
            .chain(
                [
                    "generic-untested",
                    "generic-untested-template",
                    "generic-untested-budget",
                ]
                .map(|id| (id, Some(crate::runtime::prompt_profile(id).unwrap()))),
            )
            .chain([("endpoint", None), ("endpoint-json-schema", None)]);
        let cfg = crate::config::defaults();
        let mut snapshots = String::new();
        for (id, profile) in profiles {
            let plain = profile.is_some_and(|p| p.layout.answer == RequestAnswer::Plain);
            let (base, seen) = capture_server(
                if plain {
                    vec![
                        "Hello §1§",
                        "Hello §1§",
                        "A better answer §1§",
                        "A different answer §1§",
                        r#"{"best":1,"reason":"Clearer"}"#,
                        r#"{"pronouns":"they","confidence":1}"#,
                        "Do not wake the guard.",
                        "Walk past the §1§blue mark§2§.",
                    ]
                } else {
                    vec![
                        r#"["Hello §1§","Goodbye"]"#,
                        "Hello §1§",
                        "A better answer §1§",
                        "A different answer §1§",
                        r#"{"best":1,"reason":"Clearer"}"#,
                        r#"{"pronouns":"they","confidence":1}"#,
                        r#"["No despiertes al guardia.","Pasa la §1§marca azul§2§."]"#,
                    ]
                },
                |raw| String::from_utf8(raw.to_vec()).unwrap(),
            );
            let model = "fixture";
            let llm = match profile {
                Some(profile) => {
                    Llm::with_prompt_profile(&cfg, &base, model, profile, &mut |_| {}).unwrap()
                }
                None => Llm::from_backend(
                    &cfg,
                    Profile {
                        base: base.clone(),
                        model: model.into(),
                        json_mode: (id == "endpoint-json-schema").then(|| "json_schema".into()),
                        ..Profile::default()
                    },
                    None,
                    Box::new(EndpointBackend::external_fixture()),
                )
                .unwrap(),
            };
            let mut snapshot = |kind: &str| {
                use std::fmt::Write;
                for body in seen.lock().unwrap().drain(..) {
                    writeln!(snapshots, "{id} {kind} {body}").unwrap();
                }
            };
            let rows = ["こんにちは §1§".into(), "さようなら".into()];
            let width = if plain { 1 } else { 2 };
            llm.translate_scene(
                &rows[..width],
                "Japanese",
                "English",
                Some(&["before: 前の行".into(), "after: 次の行".into()]),
                &[
                    ("こんにちは".into(), "Hello".into()),
                    ("勇者".into(), String::new()),
                ],
                &[("前の行".into(), "Earlier line".into())],
                ScenePrompt {
                    speakers: &[Some("Guide".into()), None][..width],
                    characters: &["Guide (they/them)".into()],
                    shown: &[Some("battle log (Scene_Battle)".into()), None][..width],
                },
                0,
            )
            .unwrap();
            snapshot("translate");
            assert!(
                llm.translate_single(
                    r"こんにちは \N[1]",
                    "Japanese",
                    "English",
                    Some("before: 前の行")
                )
                .is_some(),
                "{id}"
            );
            snapshot("single");
            for temperature in llm.request_layout().improve_temperatures() {
                if llm.native_improve() {
                    llm.improve_native(
                        "こんにちは §1§",
                        "Japanese",
                        "English",
                        "before: 前の行",
                        temperature,
                    )
                    .unwrap();
                } else {
                    llm.improve_chat(
                        &crate::improve::golden_candidate_messages(
                            llm.request_layout(),
                            "こんにちは §1§",
                        ),
                        temperature,
                        "stage improve candidates",
                        None,
                    )
                    .unwrap();
                }
            }
            snapshot("improve");
            if llm.supports_improve_judgment() {
                crate::improve::judge_request(
                    &llm,
                    "こんにちは",
                    "Hi",
                    &["Hello"],
                    &json!({"speaker":{"target_name":"Guide"}}),
                )
                .unwrap();
                snapshot("judge");
            }
            capture_character_request(&llm);
            snapshot("character");
            if profile.is_some() {
                let (passed, details) =
                    llm.preflight(if plain { "English" } else { "Spanish" }, &mut |_| {});
                assert!(passed, "{id}: {details:?}");
                snapshot("preflight");
            } else {
                let samples = crate::runtime::preflight_samples("english").unwrap();
                let masked: Vec<_> = samples
                    .iter()
                    .map(|sample| crate::codes::mask_codes(sample).0)
                    .collect();
                use std::fmt::Write;
                writeln!(
                    snapshots,
                    "{id} preflight-ping {}",
                    provider::endpoint_preflight_ping(model)
                )
                .unwrap();
                writeln!(
                    snapshots,
                    "{id} preflight {}",
                    provider::endpoint_preflight_translation(model, "English", &masked)
                )
                .unwrap();
            }
        }
        assert_eq!(snapshots.lines().count(), expected.lines().count());
        for (actual, expected) in snapshots.lines().zip(expected.lines()) {
            assert_eq!(actual, expected);
        }
    }

    include!("llm/request_recovery_goldens.rs");

    fn capture_character_request(llm: &Llm) {
        llm.character_pronouns(&json!({"character":"Guide"}))
            .unwrap();
    }

    #[test]
    fn recovery_and_language_wire_goldens() {
        let actual = capture_recovery_requests();
        let expected = include_str!("../../../tests/request-recovery.golden");
        assert_eq!(actual.lines().count(), expected.lines().count());
        for (actual, expected) in actual.lines().zip(expected.lines()) {
            assert_eq!(actual, expected);
        }
        assert_eq!(actual, expected);
    }

    #[test]
    fn native_template_profile_requires_backend_support_at_construction() {
        let prompt = crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap();
        let result = Llm::from_backend(
            &crate::config::defaults(),
            Profile::default(),
            Some(prompt),
            Box::new(EndpointBackend::default()),
        );
        let error = result.err().expect("capability mismatch");
        assert!(error.to_string().contains(&prompt.id));
        assert!(error.to_string().contains("requires chat template options"));
    }

    #[derive(Clone, Default)]
    struct LineBackend {
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        cancellation: Option<Arc<AtomicBool>>,
        started: Option<std::sync::mpsc::Sender<()>>,
    }

    impl Backend for LineBackend {
        fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
            BackendCaps {
                output: StructuredOutput::Plain,
                judgment: None,
                template_options: false,
                max_parallel_requests: 1,
                context_window: Some(512),
                streaming: Some(false),
                sampling: Some(false),
                batch_of_lines: false,
                conversation: false,
                tokenizer: false,
            }
        }

        fn fork(&self) -> Box<dyn Backend> {
            Box::new(self.clone())
        }

        fn bind_cancellation(&mut self, token: Arc<AtomicBool>) {
            self.cancellation = Some(token);
        }

        fn request_address(&self, _: &Profile) -> String {
            "in-process translator".into()
        }

        fn translate(
            &self,
            _: &Profile,
            request: BackendRequest<'_>,
            _: u64,
        ) -> Result<backend::BackendResponse> {
            if let Some(started) = &self.started {
                let cancellation = self.cancellation.as_ref().expect("shared stop signal");
                assert!(!cancellation.load(Ordering::Relaxed));
                started.send(()).unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                while !cancellation.load(Ordering::Relaxed) {
                    assert!(Instant::now() < deadline, "no stop signal during inference");
                    std::thread::park_timeout(Duration::from_millis(1));
                }
            }
            assert_eq!(request.languages, Some(("Japanese", "English")));
            assert!(request.body.get("temperature").is_none());
            let messages = request.body["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 1);
            let input = messages[0]["content"].as_str().unwrap();
            self.requests.lock().unwrap().push(input.into());
            let answer = match input {
                "最初" => "First",
                "次" => "Second",
                _ => panic!("unexpected input {input}"),
            };
            Ok(backend::BackendResponse {
                status: 200,
                raw: String::new(),
                retry_after: None,
                answer: Some(answer.into()),
            })
        }
    }

    fn line_backend_profile() -> &'static PromptProfile {
        leaked_profile(|p| {
            p["layout"]["instructions"] = json!("none");
            p["layout"]["adjacent_context"] = json!("none");
            p["layout"]["single_context"] = json!("none");
            p["layout"]["improve"] = json!("conversation");
            p.as_object_mut().unwrap().remove("request");
            p.as_object_mut().unwrap().remove("batch_output_multiplier");
            p["single_output_guard"] = json!(false);
        })
    }

    #[test]
    fn a_translation_only_backend_uses_existing_batch_and_single_entry_points() {
        let profile = line_backend_profile();
        let backend = LineBackend::default();
        let llm = Llm::from_backend(
            &crate::config::defaults(),
            Profile {
                model: "fixture".into(),
                ..Profile::default()
            },
            Some(profile),
            Box::new(backend.clone()),
        )
        .unwrap();
        assert_eq!(llm.batch_limits().0, 1);
        assert_eq!(llm.dispatch_width().width(), 1);
        assert!(llm.translation_only().unwrap());
        assert!(!llm.supports_improve_judgment());
        let worker = llm.batch_worker(llm.batch_cooldown());
        assert_eq!(
            worker
                .translate_batch(
                    &["最初".into(), "次".into()],
                    "Japanese",
                    "English",
                    None,
                    &[],
                    &[],
                    0
                )
                .unwrap(),
            ["First", "Second"],
        );
        assert_eq!(
            llm.translate_single("最初", "Japanese", "English", None)
                .as_deref(),
            Some("First")
        );
        assert!(llm
            .character_pronouns(&json!({}))
            .unwrap_err()
            .to_string()
            .contains("only supports translation"));
        assert_eq!(*backend.requests.lock().unwrap(), ["最初", "次", "最初"]);
    }

    #[test]
    fn stop_reaches_a_backend_while_its_fork_is_translating() {
        let ctl = crate::pipeline::Ctl::silent();
        let (started, running) = std::sync::mpsc::channel();
        let llm = Llm::from_backend(
            &crate::config::defaults(),
            Profile::default(),
            Some(line_backend_profile()),
            Box::new(LineBackend {
                started: Some(started),
                ..LineBackend::default()
            }),
        )
        .unwrap()
        .with_cancellation(&ctl);
        let worker = llm.batch_worker(llm.batch_cooldown());
        let round = std::thread::spawn(move || {
            worker.translate_batch(&["最初".into()], "Japanese", "English", None, &[], &[], 0)
        });
        running.recv_timeout(Duration::from_secs(5)).unwrap();
        ctl.cancel_trigger()();
        assert_eq!(round.join().unwrap().unwrap(), ["First"]);
    }

    #[test]
    fn one_line_backend_can_attach_a_json_array_layout() {
        let llm = Llm::from_backend(
            &crate::config::defaults(),
            Profile::default(),
            None,
            Box::new(LineBackend::default()),
        )
        .unwrap();
        assert_eq!(llm.request_layout().answer, RequestAnswer::JsonArray);
        assert_eq!(llm.batch_limits().0, 1);
    }

    #[test]
    fn profile_variant_places_adjacent_text_in_the_system_message() {
        let profile = edited_profile("gemma-4-12b", |profile| {
            profile["id"] = json!("separate-context");
            profile["layout"]["adjacent_context"] = json!("system-block");
            profile["context"]["adjacent_chars_per_string"] = json!(15);
            profile["context_budget_chars"] = json!(79);
            profile["layout"]["templates"]["batch_user"] =
                json!("Translate {count} lines from {src} to {tgt}:\n{rows}");
        });
        let (base, seen) = recording_server(r#"["First","Second"]"#);
        let llm = Llm::with_prompt_profile(
            &crate::config::defaults(),
            &base,
            "fixture",
            profile,
            &mut |_| {},
        )
        .unwrap();
        llm.translate_batch(
            &["最初".into(), "次".into()],
            "Japanese",
            "English",
            Some(&["Reference only here".into(), "Second reference here".into()]),
            &[],
            &[],
            0,
        )
        .unwrap();
        let requests = seen.lock().unwrap();
        let messages = &requests[0]["messages"];
        let system = messages[0]["content"].as_str().unwrap();
        let heading = "ADJACENT GAME TEXT (style reference only):";
        assert_eq!(system.matches(heading).count(), 1);
        let context = system.split_once(heading).unwrap().1;
        assert_eq!(context, "\n[0] Reference only \n[1] Second ref\n");
        assert_eq!(
            messages[1]["content"],
            r#"Translate 2 lines from Japanese to English:
["最初","次"]"#
        );
    }

    fn leaked_profile(edit: impl FnOnce(&mut Value)) -> &'static PromptProfile {
        edited_profile("plamo-3-translate-0-8b", edit)
    }

    fn edited_profile(id: &str, edit: impl FnOnce(&mut Value)) -> &'static PromptProfile {
        let mut profiles: Value =
            serde_json::from_str(include_str!("../../../catalogue/prompt-profiles.json")).unwrap();
        let list = profiles["profiles"].as_array_mut().unwrap();
        list.retain(|profile| profile["id"] == id);
        edit(&mut list[0]);
        let parsed = crate::runtime::parse_prompt_profiles(&profiles.to_string()).unwrap();
        Box::leak(Box::new(parsed.into_iter().next().unwrap()))
    }

    #[test]
    fn a_native_profile_sends_only_the_text_and_its_options() {
        let cfg = crate::config::defaults();
        let (base, seen) = recording_server("  Hello, §1§!\n");
        let llm = Llm::with_prompt_profile(
            &cfg,
            &base,
            "fixture",
            crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap(),
            &mut |_| {},
        )
        .unwrap();
        let answers = llm
            .translate_batch(
                &["こんにちは、§1§！".into()],
                "Japanese",
                "English",
                Some(&["before: 前の行".into()]),
                &[],
                &[],
                0,
            )
            .unwrap();
        assert_eq!(answers, ["Hello, §1§!"]);
        let seen = seen.lock().unwrap();
        let body = &seen[0];
        // No system prompt, no instructions, no answer grammar.
        assert_eq!(
            body["messages"],
            json!([{"role": "user", "content": "こんにちは、§1§！"}])
        );
        assert_eq!(
            body["chat_template_kwargs"],
            json!({"source_lang": "ja", "target_lang": "en", "context": "before: 前の行"})
        );
        assert!(body.get("json_schema").is_none());
        assert!(llm.supports_pair("Japanese", "English"));
        assert!(!llm.supports_pair("English", "Japanese"));
        assert!(llm
            .native_turn("x".into(), "Korean", "English", None, &[], false)
            .is_err());
    }

    #[test]
    fn native_context_and_glossary_options_carry_the_neighbours_and_the_line_terms() {
        let cfg = crate::config::defaults();
        let (base, seen) = recording_server("The hero arrives.");
        let profile = leaked_profile(|profile| {
            profile["context"]["adjacent_chars_per_string"] = json!(40);
            profile["request"]["context_kwarg"] = json!("context");
            profile["request"]["glossary_kwarg"] = json!("glossary");
            profile["layout"]["glossary"] = json!("template-kwarg");
        });
        let llm = Llm::with_prompt_profile(&cfg, &base, "fixture", profile, &mut |_| {}).unwrap();
        llm.translate_batch(
            &["勇者が来た。".into()],
            "Japanese",
            "English",
            Some(&["before: 村は静かだった。".into()]),
            &[
                ("勇者".into(), "Hero".into()),
                ("魔王".into(), "Demon King".into()),
                ("村".into(), String::new()),
            ],
            &[],
            0,
        )
        .unwrap();
        let body = &seen.lock().unwrap()[0];
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        let kwargs = &body["chat_template_kwargs"];
        assert_eq!(kwargs["context"], "before: 村は静かだった。");
        // Only terms of this line that have a translation.
        assert_eq!(
            kwargs["glossary"],
            json!([{"source": "勇者", "target": "Hero"}])
        );
    }

    #[test]
    fn a_user_frame_profile_sends_the_card_message_and_needs_no_template_options() {
        let cfg = crate::config::defaults();
        let (base, seen) = sequence_server(vec!["Goodbye", "§1§, hello!"]);
        let prompt = crate::runtime::prompt_profile("hunyuan-hy-mt3-1-8b").unwrap();
        // An endpoint without chat_template_kwargs takes it: the frame is data.
        let llm = Llm::from_backend(
            &cfg,
            Profile {
                base,
                model: "fixture".into(),
                ..Profile::default()
            },
            Some(prompt),
            Box::new(EndpointBackend::default()),
        )
        .unwrap();
        let rows = llm
            .translate_batch(
                &["さようなら".into()],
                "Japanese",
                "English",
                None,
                &[],
                &[],
                0,
            )
            .unwrap();
        assert_eq!(rows, ["Goodbye"]);
        // A re-ask of a coded line uses the card's delimiter frame.
        let answer = llm
            .translate_single_recovering(r"\N[1]、こんにちは！", "Japanese", "English", None, false)
            .ok()
            .flatten()
            .unwrap();
        assert_eq!(answer, r"\N[1], hello!");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        let message = |index: usize| {
            let body: &Value = &seen[index];
            assert!(body.get("chat_template_kwargs").is_none());
            assert_eq!(body["messages"].as_array().unwrap().len(), 1);
            body["messages"][0]["content"].as_str().unwrap().to_owned()
        };
        assert_eq!(
            message(0),
            "Translate the following text into English. Note that you should only output the \
             translated result without any additional explanation:\n\nさようなら"
        );
        let retry = message(1);
        assert!(retry.starts_with("Please accurately translate the following text into English.\n"));
        assert!(retry.ends_with("\n\n§1§、こんにちは！"), "{retry}");
    }

    #[test]
    fn a_native_reply_keeps_its_line_breaks_and_an_empty_one_fails() {
        assert_eq!(
            plain_answer("  First line\nSecond line \n").unwrap(),
            ["First line\nSecond line"]
        );
        assert!(plain_answer(" \n ").is_err());
    }

    #[test]
    fn single_line_recovery_with_a_native_profile_keeps_the_native_shape() {
        let cfg = crate::config::defaults();
        // The first answer drops the code; the retry keeps it.
        let (base, seen) = sequence_server(vec!["Hello!", "§1§, hello!"]);
        let llm = Llm::with_prompt_profile(
            &cfg,
            &base,
            "fixture",
            crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap(),
            &mut |_| {},
        )
        .unwrap();
        let answer = llm
            .translate_single_recovering(r"\N[1]、こんにちは！", "Japanese", "English", None, false)
            .ok()
            .flatten()
            .unwrap();
        assert_eq!(answer, r"\N[1], hello!");
        let seen = seen.lock().unwrap();
        assert!(seen.len() >= 2, "{seen:?}");
        for body in seen.iter() {
            let messages = body["messages"].as_array().unwrap();
            assert_eq!(messages.len(), 1, "{body}");
            assert_eq!(messages[0]["role"], "user");
            assert!(!messages[0]["content"]
                .as_str()
                .unwrap()
                .contains("Translate"));
            assert_eq!(body["chat_template_kwargs"]["source_lang"], "ja");
            assert_eq!(body["chat_template_kwargs"]["target_lang"], "en");
        }
    }

    #[test]
    fn improve_follows_the_translation_input_layout() {
        let cfg = crate::config::defaults();
        let (base, seen) = recording_server("Hello there");
        let llm = Llm::with_prompt_profile(
            &cfg,
            &base,
            "fixture",
            crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap(),
            &mut |_| {},
        )
        .unwrap();
        let answer = llm
            .improve_native("こんにちは", "Japanese", "English", "before: 前", 0.5)
            .unwrap();
        assert_eq!(answer.as_deref(), Some("Hello there"));
        assert_eq!(
            seen.lock().unwrap()[0]["messages"][0]["content"],
            "こんにちは"
        );

        let json_profile = leaked_profile(|profile| {
            profile["layout"]["input"] = "json-array".into();
            profile["layout"]["answer"] = "json-array".into();
            profile["output_constraint"] = "exact-array".into();
        });
        let (base, seen) = recording_server(r#"["Hello there"]"#);
        let llm =
            Llm::with_prompt_profile(&cfg, &base, "fixture", json_profile, &mut |_| {}).unwrap();
        let answer = llm
            .improve_native("こんにちは", "Japanese", "English", "", 0.5)
            .unwrap();
        assert_eq!(answer.as_deref(), Some("Hello there"));
        assert_eq!(
            seen.lock().unwrap()[0]["messages"][0]["content"],
            r#"["こんにちは"]"#
        );
    }

    #[test]
    fn a_native_request_refuses_a_reversed_pair_before_sending() {
        let cfg = crate::config::defaults();
        let (base, seen) = recording_server("こんにちは");
        let llm = Llm::with_prompt_profile(
            &cfg,
            &base,
            "fixture",
            crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap(),
            &mut |_| {},
        )
        .unwrap();
        let error = llm
            .native_turn("Hello".into(), "English", "Japanese", None, &[], false)
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains("translates only Japanese → English"),
            "{error}"
        );
        assert!(llm
            .improve_native("Hello", "English", "Japanese", "", 0.1)
            .is_err());
        assert!(seen.lock().unwrap().is_empty());
    }

    #[test]
    fn batch_schemas_follow_the_profile_constraint() {
        let cfg = crate::config::defaults();
        let schema = |id: &str| {
            let llm = Llm::with_prompt_profile(
                &cfg,
                "http://127.0.0.1:12345",
                "fixture",
                crate::runtime::prompt_profile(id).unwrap(),
                &mut |_| {},
            )
            .unwrap();
            let mut body = json!({});
            llm.apply_json_mode(&mut body, ReplyFormat::Batch(8));
            let one = {
                let mut body = json!({});
                llm.apply_json_mode(&mut body, ReplyFormat::Batch(1));
                body
            };
            let bounds = |body: &Value| {
                (
                    body["json_schema"]["minItems"].as_u64(),
                    body["json_schema"]["maxItems"].as_u64(),
                )
            };
            (bounds(&body), bounds(&one))
        };
        // Exact-array profiles: one answer per line.
        assert_eq!(
            schema("fixture-schema"),
            ((Some(8), Some(8)), (Some(1), Some(1)))
        );
        // A free-length profile: any length up to two over, but one line exact.
        assert_eq!(
            schema("index-translate-2b"),
            ((Some(1), Some(10)), (Some(1), Some(1)))
        );
        // Endpoint (unmanaged) clients never reach the array schema: their
        // batches use the endpoint profile's wrapper object instead.
    }

    #[test]
    fn managed_client_ignores_endpoint_overrides_and_keeps_request_logging() {
        let mut cfg = crate::config::defaults();
        let overrides = json!({
            "batch_strings": 1, "batch_chars": 500, "timeout": 90,
            "temperature": 1.5, "no_thinking": true, "thinking_effort": "off",
            "parallel_requests": 12, "max_tokens": 900, "trace_api": true
        });
        cfg.extend(overrides.as_object().unwrap().clone());
        let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
        let managed = Llm::with_prompt_profile(
            &cfg,
            "http://127.0.0.1:12345",
            "fixture",
            profile,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            managed.batch_limits(),
            (profile.batch_strings, profile.batch_chars)
        );
        assert_eq!(managed.timeout, 600);
        assert_eq!(managed.dispatch_width().width(), 1);
        assert!(managed.trace_raw);
        assert!(!managed.cfg.contains_key("temperature"));
        assert!(!managed.cfg.contains_key("no_thinking"));
    }

    fn shown_system(profile: &str, shown: &[Option<String>]) -> String {
        let cfg = crate::config::defaults();
        let profile = crate::runtime::prompt_profile(profile).unwrap();
        let llm = Llm::with_prompt_profile(
            &cfg,
            "http://127.0.0.1:12345",
            "fixture",
            profile,
            &mut |_| {},
        )
        .unwrap();
        let strings: Vec<String> = shown.iter().map(|_| "x".to_owned()).collect();
        let speakers = vec![None; shown.len()];
        let batch = BatchRequest {
            strings: &strings,
            source_lang: "Japanese",
            target_lang: "English",
            contexts: None,
            glossary: &[],
            decisions: &[],
            scene: ScenePrompt {
                speakers: &speakers,
                characters: &[],
                shown,
            },
        };
        llm.scene_messages(batch).unwrap().0
    }

    #[test]
    fn on_screen_lines_say_where_they_were_shown() {
        let log = Some("battle log (Scene_Battle)".to_owned());
        let system = shown_system("index-translate-9b", &[log.clone(), log.clone()]);
        assert!(
            system.contains("\nShown in: battle log (Scene_Battle)\n"),
            "{system}"
        );
        assert_eq!(system.matches("Shown in").count(), 1);
        let menu = Some("menu item (Scene_Item)".to_owned());
        let system = shown_system("index-translate-9b", &[log.clone(), log, menu, None]);
        assert!(
            system.contains(
                "Shown in, by input index: [0-1] battle log (Scene_Battle); [2] menu item (Scene_Item)\n"
            ),
            "{system}"
        );
        // Lines from the game files carry no such line.
        let system = shown_system("index-translate-9b", &[None, None]);
        assert!(!system.contains("Shown in"), "{system}");
        // A leaked label is an echo, not a translation.
        assert!(echoes_speaker(
            "x",
            "Shown in: battle log. Fire!",
            None,
            &[]
        ));
        assert!(!echoes_speaker("x", "Fire!", None, &[]));
    }

    #[test]
    fn rate_wait_is_visible_and_cancel_restores_the_translation_stage() {
        let ctl = crate::pipeline::Ctl::silent();
        ctl.stage("batch 1/3");
        let worker = ctl.clone();
        let wait = std::thread::spawn(move || {
            let _progress = RateLimitProgress::install(&worker);
            wait_for_rate_limit(Duration::from_secs(3))
        });
        let until = Instant::now() + Duration::from_secs(2);
        while ctl.snapshot().stage != "Waiting for rate limit" && Instant::now() < until {
            std::thread::yield_now();
        }
        assert_eq!(ctl.snapshot().stage, "Waiting for rate limit");
        ctl.cancel_trigger()();
        assert!(wait.join().unwrap().is_err());
        assert_eq!(ctl.snapshot().stage, "batch 1/3");
    }

    /// The wire lines are the whole answer to “why is this call taking so
    /// long”, so they have to name the things that decide the wait — and each
    /// one has to stay a single line, or the log stops being a ledger.
    #[test]
    fn the_wire_lines_name_the_wait() {
        let body = json!({
            "model": "qwen2.5",
            "temperature": 0.3,
            "max_tokens": 2048,
            "response_format": {"type": "json_object"},
            "reasoning_effort": "xhigh",
        });
        let out = request_line(3, "qwen2.5", &body, 4200, 0, 600, Some("batch of 10"));
        assert_eq!(out.lines().count(), 1, "{out}");
        assert!(out.contains("#3"), "{out}");
        assert!(out.contains("4.1 KB request"), "{out}");
        assert!(out.contains("max_tokens 2048"), "{out}");
        assert!(out.contains("grammar json_object"), "{out}");
        assert!(out.contains("reasoning_effort=xhigh"), "{out}");
        assert!(out.contains("up to 600 s"), "{out}");
        assert!(out.contains("batch of 10"), "{out}");

        // A retry says which attempt it is, and a knob that was never sent is
        // not claimed — the line describes the request, not the settings.
        let again = request_line(4, "qwen2.5", &json!({"temperature": 0.2}), 80, 1, 30, None);
        assert!(again.contains("retry 2"), "{again}");
        assert!(again.contains("thinking not sent"), "{again}");
        assert!(again.contains("grammar off"), "{again}");
        assert!(again.contains("80 B request"), "{again}");
        // A nested thinking knob still reads small.
        let tmpl = request_line(
            5,
            "m",
            &json!({"chat_template_kwargs": {"enable_thinking": true}}),
            10,
            0,
            60,
            None,
        );
        assert!(
            tmpl.contains("chat_template_kwargs=enable_thinking=true"),
            "{tmpl}"
        );

        let resp = response_line(
            200,
            41.68,
            1900,
            Some(&json!({
                "prompt_tokens": 1180,
                "completion_tokens": 390,
                "completion_tokens_details": {"reasoning_tokens": 210}
            })),
            "stop",
        );
        assert!(resp.contains("200 in 41.7s"), "{resp}");
        assert!(resp.contains("tokens 1180→390"), "{resp}");
        assert!(resp.contains("(210 thinking)"), "{resp}");
        assert!(resp.contains("finished stop"), "{resp}");
        // A server that reports no usage at all still gets a ledger line.
        assert_eq!(
            response_line(502, 1.0, 12, None, ""),
            "← api 502 in 1.0s · 12 B"
        );
        let f = failure_line(2.0, "http 429", "retrying");
        assert!(f.contains("failed after 2.0s"), "{f}");
        assert!(f.contains("http 429"), "{f}");
        assert!(f.ends_with("retrying"), "{f}");
    }

    /// Raw bodies are clipped at a character boundary, with the size of what
    /// was left off — a 6 KB answer of Japanese must not cut mid-glyph.
    #[test]
    fn a_raw_body_is_clipped_at_a_character_boundary() {
        let body = "あ".repeat(50);
        assert_eq!(clip(&body, 10), format!("{} … +40 chars", "あ".repeat(10)));
        assert_eq!(clip("short", 10), "short");
    }

    /// Nothing is printed until a front end asks for it, the note that labels a
    /// call is spent by the call it labels, and switching off is final.
    #[test]
    fn a_listening_front_end_gets_every_line() {
        use std::sync::{Arc, Mutex};
        let lines = Arc::new(Mutex::new(Vec::new()));
        // Nothing installed yet: a wire line goes nowhere and does not panic.
        wire("unheard");
        let sink = lines.clone();
        install_wire(move |l| sink.lock().unwrap().push(l.to_string()));
        note_next_call("batch of 2");
        note_next_call("stage translate");
        wire(&request_line(
            1,
            "m",
            &json!({"temperature": 0.3}),
            10,
            0,
            60,
            take_note().as_deref(),
        ));
        wire_off();
        wire("after the window stopped listening");
        let got = lines.lock().unwrap();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("batch of 2 · stage translate"), "{got:?}");
    }

    /// A level nobody can transmit is a level nobody picked. The probe measured
    /// which one parameter this endpoint parses, so that parameter — and only it —
    /// carries the level; a shape the probe did not exercise returns `None`, which
    /// leaves the request at the server's own default instead of risking a 400 in
    /// the middle of a two-hour run.
    #[test]
    fn the_thinking_level_rides_the_verified_knob() {
        // Ollama: `think` is a switch, so the level means "think", by any name.
        assert_eq!(
            thinking_level_knob(&json!({"think": false}), "xhigh"),
            Some(json!({"think": true}))
        );
        // llama.cpp: whichever boolean template flag the probe found, switched on.
        // A non-boolean sibling is not a thinking switch and must not be sent.
        assert_eq!(
            thinking_level_knob(
                &json!({"chat_template_kwargs": {"enable_thinking": false, "n": 3}}),
                "high"
            ),
            Some(json!({"chat_template_kwargs": {"enable_thinking": true}}))
        );
        // A budget knob takes tokens, and the level decides how many.
        assert_eq!(
            thinking_level_knob(&json!({"thinking_budget": 0}), "medium"),
            Some(json!({"thinking_budget": 4096}))
        );
        assert_eq!(
            thinking_level_knob(&json!({"thinking_budget": 0}), "xhigh"),
            Some(json!({"thinking_budget": 16384}))
        );
        // An endpoint that names levels takes the name verbatim.
        assert_eq!(
            thinking_level_knob(&json!({"reasoning_effort": "low"}), "xhigh"),
            Some(json!({"reasoning_effort": "xhigh"}))
        );
        // `off` is the one case the measured knob is already right.
        assert_eq!(
            thinking_level_knob(&json!({"thinking_budget": 0}), "off"),
            Some(json!({"thinking_budget": 0}))
        );
        // Nothing recognised: no knob at all, rather than a guessed one.
        assert_eq!(
            thinking_level_knob(&json!({"temperature": 0.3}), "high"),
            None
        );
        assert_eq!(thinking_level_knob(&Value::Bool(true), "high"), None);
        // A budget that is not zero was set by the server, so it is not the
        // "thinking is switched off" shape this maps onto; leave it alone.
        assert_eq!(
            thinking_level_knob(&json!({"thinking_budget": 512}), "high"),
            None
        );
    }

    /// Refusing reasoning is not the same request as asking for it, and the two
    /// used to be indistinguishable on the wire: with a verified knob, the flag
    /// was never consulted, so `no_thinking: true` sent the *positive* form and
    /// paid for a thinking pass on every batch of a slow run.
    #[test]
    fn refusing_thinking_never_buys_the_positive_form() {
        let ctk = json!({"chat_template_kwargs": {"enable_thinking": false}});
        // The measured off-shape, refused config, hardest level configured: the
        // knob goes out exactly as measured, and `enable_thinking: true` never does.
        assert_eq!(
            thinking_request(Some(&ctk), true, "xhigh", false),
            Some(ctk.clone())
        );
        // Same knob, config actually asking for reasoning: the same parameter,
        // switched on.
        assert_eq!(
            thinking_request(Some(&ctk), false, "xhigh", false),
            Some(json!({"chat_template_kwargs": {"enable_thinking": true}}))
        );
        // An endpoint that names levels takes the refusal as its off-shape and the
        // level as its name.
        let effort_knob = json!({"reasoning_effort": "low"});
        assert_eq!(
            thinking_request(Some(&effort_knob), true, "xhigh", false),
            Some(effort_knob.clone())
        );
        assert_eq!(
            thinking_request(Some(&effort_knob), false, "xhigh", false),
            Some(json!({"reasoning_effort": "xhigh"}))
        );
        // No verified knob: the llama.cpp flag only for a config that refused,
        // and only when the flag is what the config asked for.
        assert_eq!(
            thinking_request(None, true, "off", true),
            Some(json!({"chat_template_kwargs": {"enable_thinking": false}}))
        );
        assert_eq!(thinking_request(None, true, "off", false), None);
        // Nothing asked, nothing sent: the server default is a known quantity,
        // an invented parameter name is not.
        assert_eq!(thinking_request(None, false, "xhigh", true), None);
    }

    #[test]
    fn parses_plain_array() {
        assert_eq!(parse_json_array(r#"["a","b"]"#).unwrap(), vec!["a", "b"]);
    }

    #[test]
    fn strips_code_fences() {
        let got = parse_json_array("```json\n[\"村\", \"町\"]\n```").unwrap();
        assert_eq!(got, vec!["村", "町"]);
    }

    #[test]
    fn recovers_truncated_array() {
        let got = parse_json_array("[\"hello world\", \"second line\", \"cut").unwrap();
        assert_eq!(got, vec!["hello world", "second line"]);
    }

    #[test]
    fn array_recovery_keeps_positions_and_stops_at_the_first_invalid_value() {
        assert_eq!(
            parse_json_array(r#"["","a","\"", broken, "not part of the prefix"]"#).unwrap(),
            ["", "a", "\""]
        );
        assert!(parse_json_array(r#"[broken, "this never belonged to the first input"]"#).is_err());
    }

    #[test]
    fn finds_array_inside_noise() {
        let got = parse_json_array("Sure! Here: [\"one\"] trailing words").unwrap();
        assert_eq!(got, vec!["one"]);
    }

    #[test]
    fn refuses_non_string_array() {
        assert!(parse_json_array("[1, 2]").is_err());
        assert!(parse_json_array("no array here").is_err());
    }

    #[test]
    fn system_prompt_is_pair_specific() {
        let ja = build_system_prompt("Japanese", "English");
        assert!(ja.contains("romanize Japanese person names"));
        assert!(ja.contains("COMPLETENESS"));
        let en = build_system_prompt("English", "French");
        assert!(!en.contains("COMPLETENESS")); // same script: nothing to warn about
        assert!(en.contains("translating English game text into French"));
    }

    #[test]
    fn language_names_resolve() {
        assert_eq!(detect_display_name("日本語"), "Japanese");
        assert_eq!(detect_display_name("japanese"), "Japanese");
        assert_eq!(detect_display_name("  \"Japanese\"!"), "Japanese");
        assert_eq!(detect_display_name("Klingon"), "Klingon");
    }
}
