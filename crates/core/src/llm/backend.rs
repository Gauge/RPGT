//! Transport and capability negotiation for translation requests. Request
//! layouts, verification and recovery remain in the translation client.

pub(crate) mod ct2;

#[cfg(debug_assertions)]
use super::bench_integer;
use super::{wire, ContextPlacement, Instructions, RequestLayout, SingleContext};
use crate::config::Settings;
use crate::harness::DispatchWidth;
use crate::provider::{self, HttpResult, Profile};
use crate::runtime::{ManagedModel, PromptProfile};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructuredOutput {
    Plain,
    RootSchema,
    WrappedSchema,
    JsonObject,
}

impl StructuredOutput {
    pub(super) fn wraps_array(self) -> bool {
        matches!(self, Self::WrappedSchema | Self::JsonObject)
    }

    pub(super) fn apply(self, body: &mut Value, name: &str, schema: &Value, strict: bool) {
        match self {
            Self::Plain => {}
            Self::RootSchema => body["json_schema"] = schema.clone(),
            Self::JsonObject => body["response_format"] = json!({"type": "json_object"}),
            Self::WrappedSchema => {
                let mut schema = json!({"name": name, "schema": schema});
                if strict {
                    schema["strict"] = json!(true);
                }
                body["response_format"] = json!({"type": "json_schema", "json_schema": schema});
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BackendCaps {
    /// Preferred mode for normal translation. Plain text is always available.
    pub output: StructuredOutput,
    /// Improve may use a schema even when the translation profile turns it off.
    pub judgment: Option<StructuredOutput>,
    pub template_options: bool,
    /// Effective upper bound on simultaneously dispatched requests.
    pub max_parallel_requests: usize,
    pub context_window: Option<usize>,
    /// Unknown when the endpoint has not advertised it.
    pub streaming: Option<bool>,
    /// Acceptance alone does not establish that an endpoint honours sampling.
    pub sampling: Option<bool>,
    pub batch_of_lines: bool,
    pub conversation: bool,
    pub tokenizer: bool,
}

impl BackendCaps {
    pub(super) fn schema_for_judgment(self) -> Option<StructuredOutput> {
        self.judgment
    }

    pub(super) fn validate(
        self,
        layout: &RequestLayout,
        profile: Option<&PromptProfile>,
        require_array_schema: bool,
    ) -> Result<()> {
        let id = profile.map_or("endpoint", |profile| profile.id.as_str());
        let needs_template = layout.instructions == Instructions::NativeTemplate
            && profile
                .and_then(|profile| profile.request.as_ref())
                .is_none_or(crate::runtime::NativeRequest::needs_template_options)
            || [layout.context, layout.adjacent_context, layout.glossary]
                .contains(&ContextPlacement::TemplateKwarg)
            || layout.single_context == SingleContext::TemplateKwarg;
        ensure!(
            !needs_template || self.template_options,
            "Request layout {id} requires chat template options (chat_template_kwargs), which this backend does not support"
        );
        ensure!(
            !require_array_schema
                || profile.is_none_or(|profile| !profile.output_constraint.array())
                || self.output == StructuredOutput::RootSchema,
            "Request layout {id} requires a native JSON array schema, which this backend does not support"
        );
        Ok(())
    }
}

/// Input to a backend attempt. The language pair is available independently
/// of how the selected layout presents it to a chat model.
pub(crate) struct BackendRequest<'a> {
    pub body: &'a Value,
    pub languages: Option<(&'a str, &'a str)>,
}

impl BackendRequest<'_> {
    pub(super) fn validate(&self, caps: &BackendCaps) -> Result<()> {
        ensure!(
            self.languages.is_some() || caps.conversation,
            "This backend only supports translation requests"
        );
        Ok(())
    }
}

pub(crate) struct BackendResponse {
    pub status: u16,
    pub raw: String,
    pub retry_after: Option<Duration>,
    /// A native backend may provide the answer directly.
    pub answer: Option<String>,
}

impl BackendResponse {
    pub(super) fn completion(&self) -> serde_json::Result<Value> {
        match &self.answer {
            Some(answer) => {
                Ok(json!({"choices":[{"message":{"content":answer},"finish_reason":"stop"}]}))
            }
            None => serde_json::from_str(&self.raw),
        }
    }
}

impl From<HttpResult> for BackendResponse {
    fn from(wire: HttpResult) -> Self {
        Self {
            status: wire.status,
            raw: wire.body,
            retry_after: wire.retry_after,
            answer: None,
        }
    }
}

/// One attempt through the backend. The client still owns the translation
/// recovery ladder. The response carries optional transport metadata for its
/// existing Activity and retry logic.
pub(crate) trait Backend: Send {
    fn capabilities(&self, profile: &Profile, cfg: &Settings) -> BackendCaps;
    fn require_array_schema(&self) -> bool {
        true
    }

    fn fork(&self) -> Box<dyn Backend>;
    fn request_address(&self, profile: &Profile) -> String;
    fn translate(
        &self,
        profile: &Profile,
        request: BackendRequest<'_>,
        timeout: u64,
    ) -> Result<BackendResponse>;

    fn ensure(&self, _profile: &mut Profile) -> Result<()> {
        Ok(())
    }

    fn health(&self, _profile: &Profile, _timeout: Duration) -> Result<()> {
        Ok(())
    }

    fn stop(&self) -> Result<()> {
        Ok(())
    }

    fn count_source_tokens(&self, _profile: &Profile, _source: &str) -> Option<u64> {
        None
    }

    fn preflight(
        &self,
        client: &super::Llm,
        target: &str,
        _log: &mut dyn FnMut(&str),
    ) -> (bool, Vec<String>) {
        crate::pipeline::profile_preflight(client, target)
    }

    fn thinking(&self, _profile: &Profile, _cfg: &Settings, _effort: &str) -> Option<Value> {
        None
    }

    fn save_profile(&self, _profile: &Profile) {}
    fn external_single_cap_enabled(&self) -> bool {
        false
    }
    fn reject_external_single_cap(&self, _profile: &Profile) {}
    fn set_lab_widths(&mut self, _widths: Vec<usize>) {}
    fn demote_rejected_knobs(
        &self,
        _profile: &mut Profile,
        _body: &mut Value,
        _worker: bool,
    ) -> bool {
        false
    }

    fn dispatch_width(&self, caps: &BackendCaps) -> DispatchWidth {
        DispatchWidth::new((1..=caps.max_parallel_requests).collect(), false)
    }

    fn live_parallel_limit(&self) -> Option<usize> {
        None
    }

    fn parallel_limit_note(&self) -> Option<String> {
        None
    }

    fn resources_need_attention(&self) -> bool {
        false
    }

    fn check_resources(&self) -> Result<()> {
        Ok(())
    }

    fn batch_cooldown(&self) -> Option<Arc<RequestCooldown>> {
        None
    }

    fn resource_error(&self, _message: &str) -> bool {
        false
    }

    fn back_off_on_server_error(&self) -> bool {
        false
    }

    /// Bind the job's stop signal before any requests. Implementations that
    /// observe it must share the same signal with their forks. Buffered HTTP
    /// transports let their in-flight requests finish and ignore this signal.
    fn bind_cancellation(&mut self, _cancelled: Arc<std::sync::atomic::AtomicBool>) {}
}

/// A service's Retry-After applies to all workers on the connection.
#[derive(Default)]
pub(crate) struct RequestCooldown(Mutex<Option<Instant>>);

impl RequestCooldown {
    pub(super) fn defer(&self, delay: Duration) {
        let deadline = Instant::now() + delay.min(Duration::from_secs(86400));
        let mut until = self.0.lock().expect("request cooldown");
        *until = Some(until.map_or(deadline, |old| old.max(deadline)));
    }

    pub(crate) fn remaining(&self) -> Option<Duration> {
        self.0
            .lock()
            .expect("request cooldown")
            .and_then(|until| until.checked_duration_since(Instant::now()))
    }
}

#[derive(Clone, Default)]
pub(crate) struct ManagedBackend {
    model: Option<ManagedModel>,
    lab_widths: Option<Vec<usize>>,
}

impl ManagedBackend {
    pub(crate) fn running(model: ManagedModel) -> Self {
        Self {
            model: Some(model),
            lab_widths: None,
        }
    }

    fn widths(&self) -> Vec<usize> {
        self.model.as_ref().map_or_else(
            || self.lab_widths.clone().unwrap_or_else(|| vec![1]),
            |model| model.capacity().expect("llama capacity").widths(),
        )
    }
}

impl Backend for ManagedBackend {
    fn capabilities(&self, profile: &Profile, _cfg: &Settings) -> BackendCaps {
        BackendCaps {
            output: if profile.json_mode.is_some() {
                StructuredOutput::RootSchema
            } else {
                StructuredOutput::Plain
            },
            judgment: Some(StructuredOutput::RootSchema),
            template_options: true,
            max_parallel_requests: self.widths().into_iter().max().unwrap_or(1),
            context_window: profile.n_ctx.and_then(|value| usize::try_from(value).ok()),
            streaming: Some(true),
            sampling: Some(true),
            batch_of_lines: true,
            conversation: true,
            tokenizer: true,
        }
    }

    fn fork(&self) -> Box<dyn Backend> {
        Box::new(self.clone())
    }

    fn request_address(&self, profile: &Profile) -> String {
        format!("{}/v1/chat/completions", profile.base)
    }

    fn translate(
        &self,
        profile: &Profile,
        request: BackendRequest<'_>,
        timeout: u64,
    ) -> Result<BackendResponse> {
        provider::request_managed(&self.request_address(profile), request.body, timeout)
            .map(Into::into)
    }

    fn count_source_tokens(&self, profile: &Profile, source: &str) -> Option<u64> {
        crate::harness::count_source_tokens(&profile.base, source)
    }

    fn ensure(&self, profile: &mut Profile) -> Result<()> {
        if let Some(model) = &self.model {
            profile.base = model.endpoint(Duration::from_secs(120))?;
        }
        Ok(())
    }

    fn health(&self, _profile: &Profile, timeout: Duration) -> Result<()> {
        if let Some(model) = &self.model {
            model.endpoint(timeout)?;
        }
        Ok(())
    }

    fn stop(&self) -> Result<()> {
        if let Some(model) = &self.model {
            model.shutdown()?;
        }
        Ok(())
    }

    fn thinking(&self, profile: &Profile, _cfg: &Settings, _effort: &str) -> Option<Value> {
        profile.think_knob.clone()
    }

    fn set_lab_widths(&mut self, widths: Vec<usize>) {
        self.lab_widths = Some(widths);
    }

    fn demote_rejected_knobs(
        &self,
        profile: &mut Profile,
        body: &mut Value,
        _worker: bool,
    ) -> bool {
        let output = body
            .as_object_mut()
            .expect("chat request object")
            .remove("json_schema")
            .is_some();
        if output {
            profile.json_mode = None;
            profile.note(
                "managed JSON schema rejected with HTTP 400; constraint disabled for this job",
            );
            wire("  ⇢ managed JSON schema rejected; disabling the output constraint for this job");
        }
        let thinking = remove_thinking_knob(profile, body);
        if thinking {
            profile.note(
                "managed reasoning control rejected with HTTP 400; control disabled for this job",
            );
            wire("  ⇢ managed reasoning control rejected; disabling it for this job");
        }
        output || thinking
    }

    fn dispatch_width(&self, _caps: &BackendCaps) -> DispatchWidth {
        let controller = DispatchWidth::managed(self.widths());
        #[cfg(debug_assertions)]
        if let Some(width) = bench_integer("RPGMRT_BENCH_FIXED_SLOTS") {
            let mut controller = controller;
            controller.start_at(width);
            return controller;
        }
        controller
    }

    fn live_parallel_limit(&self) -> Option<usize> {
        self.model
            .as_ref()
            .and_then(ManagedModel::capacity)
            .map(crate::runtime::ManagedCapacity::max)
    }

    fn parallel_limit_note(&self) -> Option<String> {
        self.model
            .as_ref()
            .and_then(ManagedModel::capacity)
            .and_then(crate::runtime::ManagedCapacity::slot_memory_limit)
    }

    fn resources_need_attention(&self) -> bool {
        self.model
            .as_ref()
            .and_then(ManagedModel::capacity)
            .is_some_and(|capacity| capacity.memory_needs_attention())
    }

    fn check_resources(&self) -> Result<()> {
        if let Some(capacity) = self.model.as_ref().and_then(ManagedModel::capacity) {
            if let Some(note) = capacity.release_if_under_pressure()? {
                wire(&note);
            }
        }
        Ok(())
    }

    fn resource_error(&self, message: &str) -> bool {
        managed_resource_error(message)
    }

    fn back_off_on_server_error(&self) -> bool {
        true
    }
}

fn managed_resource_error(body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    [
        "out of memory",
        "insufficient memory",
        "allocation failed",
        "failed to allocate",
        "could not allocate",
        "no slot available",
        "no available slots",
    ]
    .iter()
    .any(|pattern| body.contains(pattern))
}

pub(crate) fn remove_thinking_knob(profile: &mut Profile, body: &mut Value) -> bool {
    let object = body.as_object_mut().expect("chat request object");
    let Some(keys) = profile.think_knob.as_ref().and_then(Value::as_object) else {
        return false;
    };
    let mut removed = false;
    for key in keys.keys() {
        removed |= object.remove(key).is_some();
    }
    if removed {
        profile.think_knob = None;
    }
    removed
}
