//! `Llm` client construction, worker lifecycle, configuration, and measurements.
//!
//! Connects to managed or external backends, clones workers for concurrent
//! batches, exposes layout/batch limits, and records throughput and telemetry.

use super::backend::{self, Backend, BackendCaps, ManagedBackend, StructuredOutput};
#[cfg(debug_assertions)]
use super::bench_integer;
use super::prompt::char_prefix;
use super::wire::{is_loopback_endpoint, model_quantization};
use super::{FirstBatchReply, LabBatch, LabBatchLog, Llm, ReplyFormat, TranslationMeasurements};
use crate::activity::{self, AiEvent, TranslatorSource};
use crate::config::Settings;
use crate::provider::{self, EndpointBackend, Profile};
use crate::runtime::{request_defaults, ManagedModel, PromptProfile, RequestAnswer, RequestLayout};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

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

    pub(super) fn managed_settings(cfg: &Settings) -> Settings {
        let mut cfg = cfg.clone();
        cfg.remove("timeout");
        cfg.remove("parallel_requests");
        cfg
    }

    pub(super) fn build(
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
            #[cfg(test)]
            test_retry_backoff: None,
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
        let target = crate::flow::target_language(cfg);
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

    pub(super) fn measure_request_source<'a>(&self, rows: impl IntoIterator<Item = &'a str>) {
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

    pub(super) fn measure(&self, record: impl FnOnce(&mut TranslationMeasurements)) {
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
    pub(super) fn apply_thinking(&self, body: &mut Value, effort: &str) {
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

    pub(super) fn apply_json_mode(&self, body: &mut Value, format: ReplyFormat) -> bool {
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
}
