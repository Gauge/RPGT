//! The LLM client: prompts, JSON-array protocol, retries, provider knobs.
//!
//! A translation request is a JSON array in, a JSON array out. Everything
//! that can make that exchange fail — a model that wraps its answer in
//! markdown, spends its token budget on reasoning, answers the request
//! instead of translating, or returns 9 of 10 strings — has a specific
//! recovery here, and every attempt is measured (telemetry) rather than
//! assumed. Ported from the reference implementation's `llm.py`.

pub(crate) mod backend;
mod batch;
mod client;
mod decode;
mod prompt;
mod requests;
mod single;
mod transport;
mod wire;

use crate::config::Settings;
pub use crate::lang::detect_display_name;
use crate::provider::Profile;
use crate::runtime::{ContextPlacement, Instructions, PromptProfile, RequestLayout, SingleContext};
use anyhow::Result;
use backend::Backend;
pub use backend::{BackendCaps, StructuredOutput};
pub use decode::parse_json_array;
pub(crate) use decode::{echoes_speaker, failed_rows};
pub(crate) use prompt::contains_prompt_instruction;
pub use prompt::{build_system_prompt, ScenePrompt};
pub(crate) use prompt::{CharacterExchange, RetryContext};
pub(crate) use requests::thinking_request;
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{atomic::AtomicBool, Arc};
#[cfg(test)]
use std::time::Duration;
pub(crate) use wire::{
    activity_recovery, activity_request, activity_response, has_in_flight, inherit_wire,
    is_loopback_endpoint, retry_delay, service_refused, stopped, wait_for_rate_limit, wire,
    RateLimitProgress, TranslationStopped,
};
pub use wire::{
    failure_line, install_wire, note_next_call, request_line, response_line, wire_off,
    ServiceRefusal,
};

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
    RetryContext<'_>,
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
            exchanges: self.scene.exchanges.to_vec(),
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
    exchanges: Vec<Option<CharacterExchange>>,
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
                exchanges: &self.exchanges,
            },
        }
    }
}

// A missing row is reserved for a discarded cap hit. Callers use the
// single-line translation and validation path for those rows.
pub(crate) type SceneReplies = Vec<Result<Option<String>>>;

/// One translation request in a dedicated model's own shape: the text, or the
/// card's frame around it, as the user message, and the model's options as
/// chat template arguments.
struct NativeTurn<'a> {
    text: String,
    kwargs: Map<String, Value>,
    exchange: Option<&'a CharacterExchange>,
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
    #[cfg(test)]
    test_retry_backoff: Option<Duration>,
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

#[cfg(debug_assertions)]
fn bench_integer(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()?
        .parse()
        .ok()
        .filter(|number| *number > 0)
}

#[cfg(test)]
mod tests;
