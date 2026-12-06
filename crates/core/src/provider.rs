//! LLM endpoint profile: provider (llama.cpp / Ollama / OpenAI-compatible),
//! model list and capabilities.
//!
//! One store file (`~/.rpg-translator/providers.json`): capabilities are
//! *measured*, never
//! guessed; profiles are cached per (base, model) and persisted.

use anyhow::Context;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::net::SocketAddrV4;
use std::time::{Duration, Instant};

use crate::config::app_dir;
use crate::connections::Service;
use crate::telemetry;

mod endpoint;
pub use endpoint::probe_configured;
pub(crate) use endpoint::EndpointBackend;
#[cfg(test)]
pub(crate) use endpoint::{endpoint_preflight_ping, endpoint_preflight_translation};
pub use endpoint::{probe, profile_for};

thread_local! {
    static HTTP: RefCell<std::collections::HashMap<u64, ureq::Agent>> =
        RefCell::new(std::collections::HashMap::new());
}

static MANAGED_HTTP: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();

fn managed_agent() -> &'static ureq::Agent {
    MANAGED_HTTP.get_or_init(|| {
        // Managed translation traffic must stay on loopback even if
        // the machine has a proxy or a test server returns a redirect.
        ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .proxy(None)
            .max_idle_connections_per_host(32)
            .max_idle_connections(64)
            .build()
            .new_agent()
    })
}

fn agent_for(timeout_s: u64) -> ureq::Agent {
    HTTP.with(|m| {
        let mut m = m.borrow_mut();
        m.entry(timeout_s)
            .or_insert_with(|| {
                ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(timeout_s)))
                    .http_status_as_error(false)
                    .max_redirects(0)
                    .build()
                    .new_agent()
            })
            .clone()
    })
}

#[derive(Clone)]
pub struct HttpResult {
    pub status: u16,
    pub body: String,
    pub retry_after: Option<Duration>,
}

fn retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let date = chrono::NaiveDateTime::parse_from_str(value, "%a, %d %b %Y %H:%M:%S GMT").ok()?;
    Some(
        (date.and_utc() - chrono::Utc::now())
            .to_std()
            .unwrap_or_default(),
    )
}

/// One HTTP call. Connection/timeout errors become Err; any HTTP status
/// (including 4xx/5xx) is returned so callers can *read* the error body.
pub fn request(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&Value>,
    timeout_s: u64,
) -> anyhow::Result<HttpResult> {
    request_with_agent(method, url, headers, body, timeout_s, false)
}

pub(crate) fn request_managed(
    url: &str,
    body: &Value,
    timeout_s: u64,
) -> anyhow::Result<HttpResult> {
    request_with_agent("POST", url, &[], Some(body), timeout_s, true)
}

fn request_with_agent(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&Value>,
    timeout_s: u64,
    local: bool,
) -> anyhow::Result<HttpResult> {
    let json_bytes = match body {
        Some(b) => serde_json::to_vec(b)?,
        None => Vec::new(),
    };
    let t0 = Instant::now();
    let agent = if local {
        managed_agent().clone()
    } else {
        agent_for(timeout_s)
    };
    let timeout = Some(Duration::from_secs(timeout_s));
    let out = if method == "GET" {
        let mut rb = agent.get(url);
        if local {
            rb = rb.config().timeout_global(timeout).build();
        }
        for (k, v) in headers {
            rb = rb.header(*k, v.as_str());
        }
        rb.call()
    } else {
        let mut rb = agent.post(url);
        if local {
            rb = rb.config().timeout_global(timeout).build();
        }
        if body.is_some() {
            rb = rb.header("Content-Type", "application/json");
        }
        for (k, v) in headers {
            rb = rb.header(*k, v.as_str());
        }
        rb.send(json_bytes.as_slice())
    }
    .and_then(|resp| {
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(retry_after);
        let body = resp
            .into_body()
            .with_config()
            .limit(64 * 1024 * 1024)
            .lossy_utf8(true)
            .read_to_string();
        // A failed success body can be retried as a transport failure. For
        // an HTTP error, status and Retry-After still matter without a body.
        let body = if (200..300).contains(&status) {
            body?
        } else {
            body.unwrap_or_default()
        };
        Ok(HttpResult {
            status,
            body: redact_response_key(body, headers),
            retry_after,
        })
    });
    match out {
        Ok(r) => Ok(r),
        Err(e) => {
            telemetry::log_debug(&format!(
                "http {method} {url} failed after {:.1}s: {e}",
                t0.elapsed().as_secs_f64()
            ));
            let message = format!("transport error: {e}");
            Err(anyhow::Error::new(e).context(message))
        }
    }
}

// Some services echo an invalid credential in a response. Remove the original
// key before that body can reach Activity, the wire log or trace files.
fn redact_response_key(body: String, headers: &[(&str, String)]) -> String {
    let Some(key) = headers
        .iter()
        .find_map(|(name, value)| {
            if name.eq_ignore_ascii_case("authorization") {
                value.strip_prefix("Bearer ")
            } else if name.eq_ignore_ascii_case("x-api-key") {
                Some(value.as_str())
            } else {
                None
            }
        })
        .filter(|key| !key.is_empty())
    else {
        return body;
    };
    let escaped_key = json!(key).to_string();
    let escaped_key = &escaped_key[1..escaped_key.len() - 1];
    if !body.contains(key) && !body.contains(escaped_key) && !body.contains("\\u") {
        return body;
    }
    fn redact(value: &mut Value, key: &str) -> bool {
        match value {
            Value::String(text) if text.contains(key) => {
                *text = text.replace(key, "[redacted]");
                true
            }
            Value::Array(items) => {
                let mut changed = false;
                for value in items {
                    changed |= redact(value, key);
                }
                changed
            }
            Value::Object(object) => {
                let mut changed = false;
                for value in object.values_mut() {
                    changed |= redact(value, key);
                }
                if object.keys().any(|name| name.contains(key)) {
                    *object = std::mem::take(object)
                        .into_iter()
                        .map(|(name, value)| (name.replace(key, "[redacted]"), value))
                        .collect();
                    changed = true;
                }
                changed
            }
            _ => false,
        }
    }
    match serde_json::from_str(&body) {
        Ok(mut value) => {
            if redact(&mut value, key) {
                value.to_string()
            } else {
                body
            }
        }
        Err(_) => body
            .replace(escaped_key, "[redacted]")
            .replace(key, "[redacted]"),
    }
}

pub fn auth_headers(key: &str, style: &str) -> Vec<(&'static str, String)> {
    if key.is_empty() {
        return vec![];
    }
    if style == "x-api-key" {
        vec![("x-api-key", key.to_string())]
    } else {
        vec![("Authorization", format!("Bearer {key}"))]
    }
}

/// "http://host:port/v1" and "http://host:port" name one endpoint; this
/// client appends /v1/... itself, so a stored /v1 suffix is stripped once.
pub fn normalize_base(url: &str) -> String {
    let mut b = url.trim().trim_end_matches('/').to_string();
    while b.ends_with("/v1") {
        b.truncate(b.len() - 3);
        b = b.trim_end_matches('/').to_string();
    }
    b
}

// ---------------------------------------------------------------------------
// Profile
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointModel {
    pub id: String,
    pub name: Option<String>,
    pub context_window: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelListError {
    Authentication,
    Unsupported,
    Http(u16),
    InvalidResponse,
    Unreachable,
}

impl std::fmt::Display for ModelListError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Authentication => f.write_str("The endpoint rejected the API key."),
            Self::Unsupported => f.write_str("This endpoint doesn't list models."),
            Self::Http(status) => write!(f, "The model listing returned HTTP {status}."),
            Self::InvalidResponse => f.write_str("The endpoint returned an invalid model list."),
            Self::Unreachable => f.write_str("Could not reach the endpoint to list models."),
        }
    }
}

impl std::error::Error for ModelListError {}

#[derive(Clone, Default)]
pub struct Profile {
    pub base: String,
    pub model: String,
    pub dialect: String, // ollama | llama_cpp | openai | unknown
    pub auth: String,    // bearer | x-api-key | none
    pub server_version: String,
    pub loaded: Option<bool>,
    pub n_ctx: Option<i64>,
    pub total_slots: Option<i64>,
    pub busy_slots: Option<i64>,
    pub model_names: Vec<String>,
    pub model_sizes: Map<String, Value>,
    pub project_names: Map<String, Value>,
    pub loaded_names: Vec<String>,
    pub model_caps: Map<String, Value>,
    pub model_labels: Map<String, Value>,
    pub model_contexts: Map<String, Value>,
    pub models_listed_at: f64,
    pub model_list_error: Option<ModelListError>,
    pub thinking: Option<bool>,
    pub think_knob: Option<Value>,
    pub json_mode: Option<String>, // json_schema | json_object | None
    pub verified: Map<String, Value>,
    pub measured: Map<String, Value>,
    pub notes: Vec<String>,
    pub discovered_at: f64,
    pub probed_ok: bool,
}

/// User-selectable thinking controls measured for an endpoint model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThinkingSupport {
    None,
    OnOff,
    Levels,
}

/// The pinned server uses a native root-array schema, leaving the array prompt
/// and the unconstrained retry compatible with the exact same messages.
///
/// `exact` demands one answer per input. Otherwise the schema keeps the answer
/// an array of strings but does not force its length: a model that drifted by
/// a row would otherwise pad or merge answers to fit and the drift would pass
/// every check; with a free length it shows as a count mismatch and the
/// recovery ladder handles it.
pub(crate) fn managed_array_schema(count: usize, exact: bool) -> Value {
    // A single line stays exact: a free length would let a multi-line answer
    // come back split, which fails the one-line request outright.
    let defaults = crate::runtime::request_defaults();
    let (min, max) = if exact || count <= 1 {
        (count, count)
    } else {
        (1, count + defaults.managed_batch_slack)
    };
    let mut schema = defaults.managed_batch_schema.clone();
    schema["minItems"] = min.into();
    schema["maxItems"] = max.into();
    schema
}

pub(crate) fn managed_profile(
    base: String,
    model: &str,
    prompt: &crate::runtime::PromptProfile,
) -> Profile {
    use crate::runtime::ReasoningOff;
    Profile {
        base,
        model: model.into(),
        dialect: "llama_cpp".into(),
        server_version: crate::runtime::LLAMA_CPP_TAG.into(),
        n_ctx: Some(i64::from(prompt.context_budget_tokens)),
        think_knob: match prompt.reasoning_off {
            ReasoningOff::None => None,
            ReasoningOff::Template => {
                Some(json!({"chat_template_kwargs": {"enable_thinking": false}}))
            }
            ReasoningOff::Budget => Some(json!({"thinking_budget_tokens": 0})),
        },
        json_mode: prompt
            .output_constraint
            .array()
            .then(|| "json_schema".into()),
        ..Profile::default()
    }
}

fn as_str_vec(v: Option<&Value>) -> Vec<String> {
    v.and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|m| m.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn as_map(v: Option<&Value>) -> Map<String, Value> {
    v.and_then(|x| x.as_object()).cloned().unwrap_or_default()
}

impl Profile {
    pub fn key(&self) -> String {
        format!("{}|{}", self.base, self.model)
    }

    pub fn note(&mut self, msg: &str) {
        if !self.notes.iter().any(|n| n == msg) {
            self.notes.push(msg.to_string());
        }
    }

    pub fn to_value(&self) -> Value {
        json!({
            "base": self.base, "model": self.model, "dialect": self.dialect,
            "auth": self.auth, "server_version": self.server_version,
            "loaded": self.loaded, "n_ctx": self.n_ctx,
            "total_slots": self.total_slots, "busy_slots": self.busy_slots,
            "model_names": self.model_names, "model_sizes": self.model_sizes,
            "project_names": self.project_names, "loaded_names": self.loaded_names,
            "model_caps": self.model_caps, "thinking": self.thinking,
            "model_labels": self.model_labels, "model_contexts": self.model_contexts,
            "models_listed_at": self.models_listed_at,
            "think_knob": self.think_knob, "json_mode": self.json_mode,
            "verified": self.verified, "measured": self.measured,
            "notes": self.notes, "discovered_at": self.discovered_at,
            "probed_ok": self.probed_ok,
            "verdict_version": VERDICT_VERSION,
        })
    }

    /// Whether the reasoning probe has ever measured this model under the current
    /// definition. What it prevents is the opposite error to trusting a stale
    /// verdict: a model that was measured and came back inconclusive must not be
    /// asked again on every run, or a slow alias never gets a batch translated.
    pub fn measured_reasoning(&self) -> bool {
        self.verified.get("reason_probe").and_then(|x| x.as_i64()) == Some(VERDICT_VERSION)
    }

    /// The controls available to the user. Tuned models manage thinking themselves.
    pub fn thinking_support(&self) -> ThinkingSupport {
        if !self.measured_reasoning()
            || crate::runtime::endpoint_prompt_profile(&self.model)
                .ok()
                .flatten()
                .is_some()
        {
            return ThinkingSupport::None;
        }
        match crate::llm::thinking_request(self.think_knob.as_ref(), false, "medium", false) {
            Some(body)
                if body.get("reasoning_effort").is_some()
                    || body.get("thinking_budget").is_some() =>
            {
                ThinkingSupport::Levels
            }
            Some(_) => ThinkingSupport::OnOff,
            None => ThinkingSupport::None,
        }
    }

    pub fn from_value(v: &Value) -> Profile {
        let g = |k: &str| v.get(k);
        let s = |k: &str| g(k).and_then(|x| x.as_str()).unwrap_or("").to_string();
        // What a stored `thinking` *means* depends on how it was measured, so the
        // record says which measurement wrote it. Verdicts from before the reasoning
        // probe asked a translation-shaped question are dropped rather than read
        // under the new meaning: the first one asked for "exactly: OK", which aliases
        // that spend most of their tokens on private reasoning answered promptly, so
        // every verdict stored under it claims "does not think" about models that do
        // — including in the Settings menu, which would advertise it as a fact.
        let version = g("verdict_version").and_then(|x| x.as_i64()).unwrap_or(1);
        let mut prof = Profile {
            base: s("base"),
            model: s("model"),
            dialect: {
                let d = s("dialect");
                if d.is_empty() {
                    "unknown".into()
                } else {
                    d
                }
            },
            auth: {
                let a = s("auth");
                if a.is_empty() {
                    "none".into()
                } else {
                    a
                }
            },
            server_version: s("server_version"),
            loaded: g("loaded").and_then(|x| x.as_bool()),
            n_ctx: g("n_ctx").and_then(|x| x.as_i64()),
            total_slots: g("total_slots").and_then(|x| x.as_i64()),
            busy_slots: g("busy_slots").and_then(|x| x.as_i64()),
            model_names: as_str_vec(g("model_names")),
            model_sizes: as_map(g("model_sizes")),
            project_names: as_map(g("project_names")),
            loaded_names: as_str_vec(g("loaded_names")),
            model_caps: as_map(g("model_caps")),
            model_labels: as_map(g("model_labels")),
            model_contexts: as_map(g("model_contexts")),
            models_listed_at: g("models_listed_at").and_then(Value::as_f64).unwrap_or(0.0),
            model_list_error: None,
            thinking: g("thinking").and_then(|x| x.as_bool()),
            think_knob: g("think_knob").filter(|v| !v.is_null()).cloned(),
            json_mode: g("json_mode").and_then(|x| x.as_str()).map(String::from),
            verified: as_map(g("verified")),
            measured: as_map(g("measured")),
            notes: as_str_vec(g("notes")),
            discovered_at: g("discovered_at").and_then(|x| x.as_f64()).unwrap_or(0.0),
            probed_ok: g("probed_ok").and_then(|x| x.as_bool()).unwrap_or(false),
        };
        if version != VERDICT_VERSION {
            prof.thinking = None;
            prof.think_knob = None;
            // Only the thinking verdicts go. Which grammar mode a server accepts was
            // measured the same way then as now, and re-asking costs a generation
            // call each.
            prof.verified
                .retain(|k, _| k != "reason_probe" && !k.starts_with("think_off:"));
        }
        prof
    }

    pub fn models(&self) -> Vec<EndpointModel> {
        self.model_names
            .iter()
            .map(|id| EndpointModel {
                id: id.clone(),
                name: self
                    .model_labels
                    .get(id)
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                context_window: self.model_contexts.get(id).and_then(Value::as_i64),
            })
            .collect()
    }

    fn copy_model_list(&mut self, fresh: &Self) {
        self.model_names.clone_from(&fresh.model_names);
        self.model_labels.clone_from(&fresh.model_labels);
        self.model_contexts.clone_from(&fresh.model_contexts);
        self.model_sizes.clone_from(&fresh.model_sizes);
        self.project_names.clone_from(&fresh.project_names);
        self.model_caps
            .retain(|model, _| self.model_names.contains(model));
        self.model_caps.extend(fresh.model_caps.clone());
        self.loaded_names
            .retain(|model| self.model_names.contains(model));
        self.models_listed_at = fresh.models_listed_at;
    }

    pub fn ctx_per_slot(&self) -> Option<i64> {
        self.context_for_model(&self.model)
    }

    fn context_for_model(&self, model: &str) -> Option<i64> {
        if let Some(context) = self.model_contexts.get(model).and_then(Value::as_i64) {
            return Some(context);
        }
        match (self.n_ctx, self.total_slots) {
            (Some(n), Some(t)) if t > 0 => Some(n / t.max(1)),
            (n, _) => n,
        }
    }
}

// ---------------------------------------------------------------------------
// Store (~/.rpg-translator/providers.json)
// ---------------------------------------------------------------------------

pub fn providers_path() -> std::path::PathBuf {
    app_dir().join("providers.json")
}

const PROVIDERS_VERSION: u64 = 1;
const EXTERNAL_SINGLE_CAP_VERDICT: &str = "external_single_max_tokens";

fn load_store_at(path: &std::path::Path) -> anyhow::Result<Map<String, Value>> {
    let mut store = crate::config::read_object(path)?.unwrap_or_default();
    crate::config::check_version(
        store.get("providers_version"),
        &path.display().to_string(),
        PROVIDERS_VERSION,
    )?;
    store.shift_remove("providers_version");
    Ok(store)
}

fn load_store(log: &mut dyn FnMut(&str)) -> Map<String, Value> {
    match load_store_at(&providers_path()) {
        Ok(store) => store,
        Err(e) => {
            log(&format!("could not use the saved provider profiles: {e:#}"));
            Map::new()
        }
    }
}

#[cfg(test)]
static PROVIDERS_WRITES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn providers_writes() -> usize {
    PROVIDERS_WRITES.load(std::sync::atomic::Ordering::SeqCst)
}

fn store_profile_at(path: &std::path::Path, prof: &Profile) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _lock = crate::config::lock_file(&path.with_extension("json.lock"))?;
    let mut store = load_store_at(path)?;
    store.insert("providers_version".into(), PROVIDERS_VERSION.into());
    let mut prof = prof.clone();
    let key = prof.key();
    if store
        .get(&key)
        .is_some_and(|saved| saved["verified"][EXTERNAL_SINGLE_CAP_VERDICT] == Value::Bool(false))
    {
        prof.verified
            .insert(EXTERNAL_SINGLE_CAP_VERDICT.into(), Value::Bool(false));
    }
    if let Some(discovery) = profile_in(&store, &prof.base, "").filter(|p| p.models_listed_at > 0.0)
    {
        if prof.model_names.contains(&prof.model) && !discovery.model_names.contains(&prof.model) {
            return Ok(());
        }
        if discovery.models_listed_at > prof.models_listed_at {
            prof.copy_model_list(&discovery);
        }
    }
    let value = prof.to_value();
    let version = Value::from(PROVIDERS_VERSION);
    if store.get(&key) == Some(&value) && store.get("providers_version") == Some(&version) {
        return Ok(());
    }
    store.insert(key, value);
    #[cfg(test)]
    PROVIDERS_WRITES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    crate::config::atomic_write(path, &serde_json::to_vec_pretty(&store)?)
}

/// Publish the latest list, removing verdicts for models that disappeared.
fn store_discovery_at(
    path: &std::path::Path,
    fresh: &Profile,
    full_probe: bool,
) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _lock = crate::config::lock_file(&path.with_extension("json.lock"))?;
    let mut store = load_store_at(path)?;
    let mut discovery = profile_in(&store, &fresh.base, "").unwrap_or_else(|| Profile {
        base: fresh.base.clone(),
        ..Profile::default()
    });
    let newer_list =
        fresh.models_listed_at > 0.0 && fresh.models_listed_at >= discovery.models_listed_at;
    let newer_probe = full_probe && fresh.discovered_at >= discovery.discovered_at;
    if !newer_list && !newer_probe {
        return Ok(());
    }
    if newer_list {
        let prefix = format!("{}|", fresh.base);
        store.retain(|key, value| {
            let Some(model) = key.strip_prefix(&prefix) else {
                return true;
            };
            if model.is_empty() {
                return false;
            }
            let mut profile = Profile::from_value(value);
            if profile.model_names.iter().any(|name| name == model)
                && !fresh.model_names.iter().any(|name| name == model)
            {
                return false;
            }
            profile.copy_model_list(fresh);
            *value = profile.to_value();
            true
        });
        discovery.copy_model_list(fresh);
        discovery.auth.clone_from(&fresh.auth);
    }
    if newer_probe {
        if discovery.models_listed_at == 0.0 {
            discovery.auth.clone_from(&fresh.auth);
        }
        discovery.dialect.clone_from(&fresh.dialect);
        discovery.server_version.clone_from(&fresh.server_version);
        discovery.loaded = fresh.loaded;
        discovery.loaded_names.clone_from(&fresh.loaded_names);
        if discovery.models_listed_at > 0.0 {
            discovery
                .loaded_names
                .retain(|id| discovery.model_names.contains(id));
        }
        discovery.n_ctx = fresh.n_ctx;
        discovery.total_slots = fresh.total_slots;
        discovery.busy_slots = fresh.busy_slots;
        discovery.discovered_at = fresh.discovered_at;
        discovery.probed_ok = fresh.probed_ok;
    }
    store.insert(discovery.key(), discovery.to_value());
    store.insert("providers_version".into(), PROVIDERS_VERSION.into());
    crate::config::atomic_write(path, &serde_json::to_vec_pretty(&store)?)
}

pub fn store_profile(prof: &Profile) {
    if let Err(e) = store_profile_at(&providers_path(), prof) {
        eprintln!("could not save provider profiles: {e:#}");
    }
}

fn profile_in(store: &Map<String, Value>, base: &str, model: &str) -> Option<Profile> {
    store
        .get(&format!("{}|{}", base.trim_end_matches('/'), model))
        .map(Profile::from_value)
}

/// Every model name recorded for one endpoint, gathered from the profiles earlier
/// probes wrote. Split from [`cached_models`] so it can be tested without writing a
/// providers.json into whoever's home directory the tests happen to run in.
#[cfg(test)]
fn models_in(store: &Map<String, Value>, base: &str) -> Vec<String> {
    let base = base.trim_end_matches('/');
    let mut out: Vec<String> = store
        .iter()
        .filter_map(|(k, v)| {
            k.split_once('|')
                .filter(|(b, _)| *b == base)
                .map(|_| Profile::from_value(v))
        })
        .flat_map(|p| p.model_names)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// What earlier probes measured about each model on one endpoint: `Some(true)`
/// reasons before it answers, `Some(false)` answers straight away, `None` was asked
/// and could not tell. Keyed per endpoint because the same alias name on a different
/// server is a different answer — which is the whole reason the picker annotates
/// rather than shipping a table of model names it has never met.
fn verdicts_in(store: &Map<String, Value>, base: &str) -> Vec<(String, Option<bool>)> {
    let base = base.trim_end_matches('/');
    let mut out: Vec<(String, Option<bool>)> = store
        .iter()
        .filter_map(|(k, v)| {
            let (b, model) = k.split_once('|')?;
            (b == base && !model.is_empty())
                .then(|| (model.to_string(), Profile::from_value(v).thinking))
        })
        .collect();
    out.sort();
    out
}

/// The model names already known for this endpoint, no network involved: the
/// Settings menu fills from these the moment it opens, so the list is there with the
/// server switched off and on a machine that has never been able to reach it.
pub fn cached_models(base: &str) -> Vec<EndpointModel> {
    let store = load_store(&mut |message| eprintln!("{message}"));
    if let Some(profile) = profile_in(&store, base, "").filter(|p| p.models_listed_at > 0.0) {
        return profile.models();
    }
    let prefix = format!("{}|", base.trim_end_matches('/'));
    let mut models: Vec<_> = store
        .iter()
        .filter(|(key, _)| key.starts_with(&prefix))
        .flat_map(|(_, value)| Profile::from_value(value).models())
        .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    models
}

/// The thinking verdicts already measured for this endpoint's models. See
/// [`verdicts_in`] for what the three states mean.
pub fn thinking_verdicts(base: &str) -> Vec<(String, Option<bool>)> {
    verdicts_in(&load_store(&mut |message| eprintln!("{message}")), base)
}

/// Read the saved thinking controls for a connection without contacting its server.
pub fn cached_thinking_support(base: &str, model: &str) -> anyhow::Result<ThinkingSupport> {
    let store = load_store_at(&providers_path())?;
    let base = normalize_base(base);
    let mut model = model.trim().to_owned();
    if let Some(mut discovery) = profile_in(&store, &base, "")
        .filter(|_| model.is_empty() || model == crate::config::DEFAULT_MODEL)
    {
        model = resolve_model(&mut discovery, &model, &mut |_| {});
    }
    Ok(profile_in(&store, &base, &model)
        .map_or(ThinkingSupport::None, |profile| profile.thinking_support()))
}

// ---------------------------------------------------------------------------
// Discovery: dialect, model list, capacity
// ---------------------------------------------------------------------------

fn deep_find_int(v: &Value, names: &[&str]) -> Option<i64> {
    match v {
        Value::Object(o) => {
            for (k, val) in o {
                if let Some(i) = val.as_i64() {
                    let kl = k.to_lowercase();
                    if names.iter().any(|n| kl.contains(n)) {
                        return Some(i);
                    }
                }
            }
            o.values().find_map(|val| deep_find_int(val, names))
        }
        Value::Array(a) => a.iter().find_map(|x| deep_find_int(x, names)),
        _ => None,
    }
}

fn contains_any(name: &str, parts: &[&str]) -> bool {
    let l = name.to_lowercase();
    parts.iter().any(|p| l.contains(p))
}

/// Auth-aware GET that remembers which header style worked.
fn ep_get(
    base: &str,
    path: &str,
    key: &str,
    style: &mut String,
    timeout_s: u64,
    reachable: &mut bool,
) -> Result<Value, ModelListError> {
    use ModelListError::*;
    let mut styles = vec![style.as_str()];
    if !key.is_empty() {
        styles.push(if style == "bearer" {
            "x-api-key"
        } else {
            "bearer"
        });
    }
    let mut error = Unreachable;
    for candidate in styles {
        let hdrs = auth_headers(key, candidate);
        let Ok(res) = request("GET", &format!("{base}{path}"), &hdrs, None, timeout_s) else {
            continue;
        };
        *reachable = true;
        match res.status {
            401 | 403 => error = Authentication,
            404 | 405 => return Err(Unsupported),
            200..=299 => {
                let data = serde_json::from_str(&res.body).map_err(|_| InvalidResponse)?;
                if !key.is_empty() && candidate != style {
                    *style = candidate.to_owned();
                }
                return Ok(data);
            }
            status => return Err(Http(status)),
        }
    }
    Err(error)
}

fn read_model_list(
    profile: &mut Profile,
    data: &Value,
    ollama: bool,
) -> Result<(), ModelListError> {
    let entries = data
        .get("data")
        .or_else(|| data.get("models"))
        .and_then(Value::as_array)
        .ok_or(ModelListError::InvalidResponse)?;
    for model in entries {
        let text = |field| {
            model
                .get(field)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let Some(id) = text("id")
            .or_else(|| text("model"))
            .or_else(|| text("name"))
        else {
            continue;
        };
        if profile.model_names.iter().any(|name| name == id) {
            continue;
        }
        profile.model_names.push(id.into());
        if let Some(name) = text("name") {
            profile.model_labels.insert(id.into(), json!(name));
        }
        if let Some(window) = model
            .get("context_window")
            .and_then(Value::as_i64)
            .filter(|&n| n > 0)
        {
            profile.model_contexts.insert(id.into(), json!(window));
        }
        if let Some(caps) = model
            .get("capabilities")
            .filter(|c| c.is_object() || c.is_array())
        {
            profile.model_caps.insert(id.into(), caps.clone());
        }
        if let Some(size) = model.get("size") {
            profile.model_sizes.insert(id.into(), size.clone());
        }
        let project = if ollama {
            model["details"]["family"]
                .as_str()
                .unwrap_or_else(|| id.split(':').next().unwrap_or(id))
        } else {
            text("owned_by").unwrap_or_else(|| id.split('/').next().unwrap_or(id))
        };
        profile.project_names.insert(id.into(), json!(project));
        if model["loaded"] == true {
            profile.loaded = Some(true);
        }
    }
    if !entries.is_empty() && profile.model_names.is_empty() {
        return Err(ModelListError::InvalidResponse);
    }
    profile.models_listed_at = now_epoch();
    Ok(())
}

fn fetch_model_list(base: &str, key: &str) -> Result<Profile, ModelListError> {
    let base = normalize_base(base);
    let mut style = "bearer".into();
    let mut reachable = false;
    let mut first_error = None;
    for (path, ollama) in [("/v1/models", false), ("/api/tags", true)] {
        let result = ep_get(&base, path, key, &mut style, 8, &mut reachable).and_then(|data| {
            let mut profile = Profile {
                base: base.clone(),
                auth: if key.is_empty() {
                    "none".into()
                } else {
                    style.clone()
                },
                ..Profile::default()
            };
            read_model_list(&mut profile, &data, ollama)?;
            Ok(profile)
        });
        match result {
            Ok(profile) => return Ok(profile),
            Err(ModelListError::Authentication) => {
                first_error = Some(ModelListError::Authentication)
            }
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    Err(first_error.unwrap_or(ModelListError::Unreachable))
}

/// List models without running generation or writing the provider cache.
pub fn list_models(base: &str, key: &str) -> Result<Vec<EndpointModel>, ModelListError> {
    Ok(fetch_model_list(base, key)?.models())
}

/// Refresh model discovery for a configured endpoint without generating any text.
pub fn refresh_models(cfg: &crate::config::Settings) -> anyhow::Result<Vec<EndpointModel>> {
    let base = normalize_base(cfg.connection.api_url.as_deref().unwrap_or(""));
    anyhow::ensure!(!base.is_empty(), "{}", crate::config::NO_ENDPOINT);
    let key = crate::config::endpoint_key(cfg)?;
    let profile = fetch_model_list(&base, &key)?;
    if let Err(error) = store_discovery_at(&providers_path(), &profile, false) {
        eprintln!("could not save provider profiles: {error:#}");
    }
    Ok(profile.models())
}

/// The menu probes only numeric addresses chosen by the caller, independent
/// of environment proxies and redirects. An open port is not service evidence.
pub(crate) fn discover_service(target: SocketAddrV4) -> Option<Service> {
    discover_service_at(target, target.port())
}

fn discover_service_at(target: SocketAddrV4, standard_port: u16) -> Option<Service> {
    discover_service_at_with_timeout(target, standard_port, Duration::from_millis(350))
}

fn discover_service_at_with_timeout(
    target: SocketAddrV4,
    standard_port: u16,
    timeout: Duration,
) -> Option<Service> {
    let deadline = Instant::now() + timeout;
    let address = format!("http://{target}");
    let get = |path: &str| -> Option<Value> {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(remaining))
            .build()
            .new_agent();
        let mut response = agent.get(format!("{address}{path}")).call().ok()?;
        if !response.status().is_success() {
            return None;
        }
        response
            .body_mut()
            .with_config()
            .limit(256 * 1024)
            .read_json()
            .ok()
    };
    let service = |name, models| {
        Some(Service {
            name,
            address: address.clone(),
            models,
        })
    };
    let models = |data: &Value, field: &str| {
        let mut found = data
            .get(field)?
            .as_array()?
            .iter()
            .filter_map(|model| {
                model
                    .get("id")
                    .or_else(|| model.get("model"))
                    .or_else(|| model.get("name"))
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>();
        found.sort();
        found.dedup();
        Some(found)
    };
    if standard_port == 11434 {
        if let Some(names) = get("/api/tags").and_then(|data| models(&data, "models")) {
            return service("Ollama", names);
        }
    }
    if let Some((data, names)) =
        get("/v1/models").and_then(|data| models(&data, "data").map(|names| (data, names)))
    {
        let entries = data["data"].as_array()?;
        if names.is_empty() && (!entries.is_empty() || data["object"] != "list") {
            return None;
        }
        let owner = |product: &str| {
            entries.iter().any(|m| {
                m["owned_by"]
                    .as_str()
                    .is_some_and(|s| s.to_ascii_lowercase().contains(product))
            })
        };
        let name = if owner("vllm") {
            "vLLM"
        } else if owner("llama.cpp") || owner("llamacpp") {
            "llama.cpp"
        } else if owner("lmstudio") || owner("lm studio") {
            "LM Studio"
        } else if owner("koboldcpp") {
            "KoboldCpp"
        } else if owner("ollama") {
            "Ollama"
        } else if entries.iter().any(|m| {
            m["owned_by"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("jan"))
        }) {
            "Jan"
        } else {
            match standard_port {
                1234 if get("/api/v0/models").is_some_and(|v| v["data"].is_array()) => "LM Studio",
                8080 if get("/props").is_some_and(|v| {
                    v["default_generation_settings"].is_object() || v["build_commit"].is_string()
                }) =>
                {
                    "llama.cpp"
                }
                5001 if get("/api/extra/version").is_some_and(|v| {
                    v["result"]
                        .as_str()
                        .is_some_and(|s| s.to_ascii_lowercase().contains("koboldcpp"))
                }) =>
                {
                    "KoboldCpp"
                }
                8000 if get("/version").is_some_and(|v| v["version"].is_string()) => "vLLM",
                _ => "OpenAI-compatible",
            }
        };
        return service(name, names);
    }
    if standard_port != 11434 {
        if let Some(names) = get("/api/tags").and_then(|data| models(&data, "models")) {
            return service("Ollama", names);
        }
    }
    if standard_port == 5001 {
        let version = get("/api/extra/version")?;
        if version["result"]
            .as_str()
            .is_some_and(|s| s.to_ascii_lowercase().contains("koboldcpp"))
        {
            let model = get("/api/v1/model")?;
            let name = model["result"].as_str()?.to_owned();
            return service("KoboldCpp", vec![name]);
        }
    }
    None
}

/// Check a fresh connection, even if the previous provider verdict is cached.
/// Verify with a synthetic completion, since some services expose a public
/// model list but require authorization to translate. No game text is sent.
pub fn test_connection(base: &str, model: &str, key: &str) -> anyhow::Result<String> {
    let model = model.trim();
    let mut profile = match fetch_model_list(base, key) {
        Ok(profile) => profile,
        Err(error)
            if !model.is_empty()
                && !matches!(
                    error,
                    ModelListError::Authentication | ModelListError::Unreachable
                ) =>
        {
            Profile {
                base: normalize_base(base),
                auth: "bearer".into(),
                ..Profile::default()
            }
        }
        Err(error) => return Err(error.into()),
    };
    let model = if model.is_empty() {
        profile
            .model_names
            .iter()
            .find(|name| *name == crate::config::DEFAULT_MODEL)
            .or_else(|| profile.model_names.first())
            .map(String::as_str)
            .context("The endpoint listed no models. Enter a model name to test it.")?
    } else {
        model
    }
    .to_owned();
    if let Some(prompt) = crate::runtime::endpoint_prompt_profile(&model)? {
        profile.model.clone_from(&model);
        profile.probed_ok = true;
        endpoint::test_catalogue_connection(&crate::config::defaults(), profile, prompt, key)?;
        return Ok(model);
    }
    let body = call_body(&model, "Reply with exactly: OK", 16, None);
    for style in if key.is_empty() {
        &["none"][..]
    } else {
        &["bearer", "x-api-key"][..]
    } {
        let response = request(
            "POST",
            &format!("{}/v1/chat/completions", profile.base),
            &auth_headers(key, style),
            Some(&body),
            20,
        )?;
        if response.status == 401 || response.status == 403 {
            continue;
        }
        anyhow::ensure!(
            (200..300).contains(&response.status),
            "The connection test returned HTTP {}.",
            response.status
        );
        let data: Value = serde_json::from_str(&response.body)
            .context("The service did not return a chat response.")?;
        anyhow::ensure!(
            data["choices"][0]["message"].is_object(),
            "The service did not return a chat response."
        );
        return Ok(model);
    }
    Err(ModelListError::Authentication.into())
}

fn now_epoch() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

// ---------------------------------------------------------------------------
// Knob verification by measurement (measure, do not guess)
// ---------------------------------------------------------------------------

fn think_knob_candidates(dialect: &str, prefer_levels: bool) -> Vec<Value> {
    match dialect {
        "ollama" => vec![
            json!({"think": false}),
            json!({"chat_template_kwargs": {"thinking": false}}),
            json!({"chat_template_kwargs": {"enable_thinking": false}}),
        ],
        "llama_cpp" => {
            let mut knobs = vec![
                json!({"chat_template_kwargs": {"enable_thinking": false}}),
                json!({"chat_template_kwargs": {"thinking": false}}),
                json!({"thinking_budget": 0}),
            ];
            if prefer_levels {
                // A router can expose llama.cpp routes and accept named levels.
                // Tuned models keep the probe order used for their off request.
                knobs.insert(0, json!({"reasoning_effort": "none"}));
            }
            knobs
        }
        _ => vec![
            // Prefer a level-aware API when the measured off setting works.
            json!({"reasoning_effort": "none"}),
            json!({"chat_template_kwargs": {"enable_thinking": false}}),
            json!({"thinking_budget": 0}),
            json!({"reasoning_effort": "minimal"}),
        ],
    }
}

/// What one capability probe measured about a model's thinking pass.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reasoning {
    pub completion_tokens: i64,
    pub content_chars: usize,
    /// The server handed back a non-null `reasoning` / `reasoning_content` field.
    pub reasoning_field: bool,
    /// The reply stopped because it ran out of budget.
    pub truncated: bool,
    /// No text the user would ever read came back.
    pub empty: bool,
}

impl Reasoning {
    /// Did this reply spend its budget thinking?
    ///
    /// The test this replaced asked whether the content was empty, or whether a
    /// reasoning field was present *and* the reply had been truncated — a shape a
    /// reasoning model dodges by answering a trivial prompt in 28 tokens after 93
    /// characters of deliberation. That measurement is what let a profile record
    /// `"thinking": false` about an endpoint measured writing 14 213 completion
    /// tokens for a 10-string batch, nine-tenths of them private reasoning, so
    /// the answer has to be a ratio: reasoning is whatever the tokens went on
    /// when the visible answer was not that long.
    pub fn thinks(&self) -> bool {
        self.reasoning_field
            || (self.truncated && self.empty)
            || (self.completion_tokens > 24
                && self.completion_tokens as f64 > self.content_chars as f64 / 3.0 + 24.0)
    }

    /// Roughly how many generated tokens per token of visible answer — the
    /// multiplier every batch pays. `/ 3.0` is the usual chars-per-token for game
    /// text in either direction, which is close enough to call 40x or 1x.
    pub fn tokens_per_visible(&self) -> f64 {
        let visible = (self.content_chars as f64 / 3.0).max(1.0);
        self.completion_tokens as f64 / visible
    }

    pub fn to_value(&self) -> Value {
        json!({
            "completion_tokens": self.completion_tokens,
            "content_chars": self.content_chars,
            "reasoning_field": self.reasoning_field,
            "tokens_per_visible": (self.tokens_per_visible() * 10.0).round() / 10.0,
            "thinking": self.thinks(),
        })
    }

    /// A sentence a person can act on, quoted straight into the run log.
    pub fn describe(&self) -> String {
        format!(
            "{} tokens for a {}-character answer (~{}x the answer's length)",
            self.completion_tokens,
            self.content_chars,
            self.tokens_per_visible().round() as i64
        )
    }
}

/// Read the thinking numbers out of a completion response.
pub fn measure_reasoning(data: &Value) -> Reasoning {
    let Some(choice) = data.get("choices").and_then(|c| c.get(0)) else {
        // No choice at all: the probe cannot say, and "cannot say" must not be
        // recorded as "does not think" — that is the mistake being repaired.
        return Reasoning {
            completion_tokens: 0,
            content_chars: 0,
            reasoning_field: true,
            truncated: false,
            empty: true,
        };
    };
    let msg = choice.get("message").cloned().unwrap_or(Value::Null);
    let content = msg.get("content").and_then(|c| c.as_str()).unwrap_or("");
    let finish = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .unwrap_or("");
    Reasoning {
        completion_tokens: data
            .get("usage")
            .and_then(|u| u.get("completion_tokens"))
            .and_then(|x| x.as_i64())
            .unwrap_or(0),
        content_chars: content.chars().count(),
        reasoning_field: ["reasoning", "reasoning_content"].iter().any(|key| {
            let field = &msg[*key];
            !field.is_null() && field.as_str().is_none_or(|text| !text.trim().is_empty())
        }),
        truncated: finish == "length",
        empty: content.trim().is_empty(),
    }
}

/// A probe prompt holding a real translation job.
///
/// The thinking pass scales with how hard the request is, so the capability
/// probe has to look like the work it is judging. "Reply with exactly: OK" asks
/// for nothing to think about and measures the wrong answer about any model that
/// is going to be handed dialogue.
const REASONING_PROBE: &str = "Translate this JSON array of 4 English strings to Spanish. \
     Return a JSON array of exactly 4 translated strings, nothing else.\n\
     [\"The old mill is not safe at night.\", \"Do you still have the key?\", \
     \"Wait for me there!\", \"This weapon cannot be used anymore.\"]";

/// Which measurement wrote a capability verdict.
///
/// Bumped whenever what a stored field *means* changes, because a verdict is only as
/// good as the question that produced it: the first reasoning probe asked a model to
/// "reply with exactly: OK", which reasoning aliases answered promptly after thinking
/// at length, so everything written under it records "does not think" about models
/// that spend most of their output thinking. [`Profile::from_value`] drops those;
/// reading them under a new meaning is how a wrong answer outlives its bug.
// v5 checks for named levels on generic llama.cpp connections.
const VERDICT_VERSION: i64 = 5;

enum ProbeFailure {
    Authentication,
    Rejected,
    Transient,
}

/// One warm-up call, distinguishing rejected credentials from other failures.
fn probe_call(
    base: &str,
    api_key: &str,
    style: &str,
    model: &str,
    body: &Value,
    timeout_s: u64,
    trace_api: bool,
) -> Result<Value, ProbeFailure> {
    let t0 = Instant::now();
    let hdrs = auth_headers(api_key, style);
    let req = request(
        "POST",
        &format!("{base}/v1/chat/completions"),
        &hdrs,
        Some(body),
        timeout_s,
    );
    match req {
        Ok(r) if (200..300).contains(&r.status) => {
            let reply: Value =
                serde_json::from_str(&r.body).map_err(|_| ProbeFailure::Transient)?;
            if !reply["choices"][0]["message"].is_object() {
                return Err(ProbeFailure::Transient);
            }
            Ok(reply)
        }
        Ok(r) => {
            let error = if trace_api {
                format!(
                    "http {}: {}",
                    r.status,
                    r.body.chars().take(300).collect::<String>()
                )
            } else {
                format!("http {}", r.status)
            };
            telemetry::log_api_call(
                "/v1/chat/completions",
                "POST",
                Some(r.status),
                0,
                r.body.len(),
                t0.elapsed().as_secs_f64(),
                false,
                Some(&error),
                model,
                None,
                0,
                Some(Map::from_iter([(
                    "detail".to_string(),
                    json!("knob_verify"),
                )])),
            );
            Err(match r.status {
                401 | 403 => ProbeFailure::Authentication,
                408 | 429 => ProbeFailure::Transient,
                400..=499 => ProbeFailure::Rejected,
                _ => ProbeFailure::Transient,
            })
        }
        Err(e) => {
            telemetry::log_api_call(
                "/v1/chat/completions",
                "POST",
                None,
                0,
                0,
                t0.elapsed().as_secs_f64(),
                false,
                Some(&e.to_string()),
                model,
                None,
                0,
                Some(Map::from_iter([(
                    "detail".to_string(),
                    json!("knob_verify"),
                )])),
            );
            Err(ProbeFailure::Transient)
        }
    }
}

fn call_body(model: &str, user_msg: &str, max_tokens: u64, extra: Option<&Value>) -> Value {
    let mut body = json!({
        "model": model,
        "messages": [{"role": "user", "content": user_msg}],
        "temperature": 0.0,
        "max_tokens": max_tokens,
    });
    if let Some(e) = extra.and_then(|e| e.as_object()) {
        let m = body.as_object_mut().unwrap();
        for (k, v) in e {
            m.insert(k.clone(), v.clone());
        }
    }
    body
}

// ---------------------------------------------------------------------------
// Model selection + profile resolution
// ---------------------------------------------------------------------------

/// Deterministic translation-worker choice from a probed profile.
pub fn pick_model(prof: &Profile, want: &str) -> String {
    let names = &prof.model_names;
    if names.is_empty() {
        return prof.model.clone();
    }
    if names.len() == 1 {
        return names[0].clone();
    }
    if !want.is_empty() && names.iter().any(|n| n == want) {
        return want.to_string();
    }
    // The shipped default outranks the score when this endpoint actually serves
    // it. The score weighs sizes and slots, and it cannot weigh the one thing
    // that decides how long a run takes: whether a model spends nine-tenths of
    // the tokens it generates on a private thinking pass. That is why this alias
    // is the default (config::DEFAULT_MODEL), measured 39x faster batch for
    // batch on the same server.
    if names.iter().any(|n| n == crate::config::DEFAULT_MODEL) {
        return crate::config::DEFAULT_MODEL.to_string();
    }
    let measured = prof
        .measured
        .get("quality_per_sec")
        .and_then(|m| m.as_object())
        .cloned()
        .unwrap_or_default();
    let loaded: std::collections::HashSet<&String> = prof.loaded_names.iter().collect();
    let mut best: Option<(String, f64)> = None;
    for n in names {
        let mut s = 0.0f64;
        let fam = prof
            .project_names
            .get(n)
            .and_then(|v| v.as_str())
            .map(String::from)
            .unwrap_or_else(|| n.split(':').next().unwrap_or(n).to_string());
        if !loaded.is_empty() {
            if loaded.contains(n) {
                s += 35.0;
            }
        } else if prof.loaded == Some(true) {
            s += 20.0;
        }
        let size = prof
            .model_sizes
            .get(n)
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        if (3e9..=15e9).contains(&size) {
            s += 40.0;
        } else if size > 15e9 && size <= 30e9 {
            s += 20.0;
        } else if (1.5e9..3e9).contains(&size) {
            s += 25.0;
        } else if size > 30e9 {
            s -= 10.0;
        }
        let ctx_slot = prof.context_for_model(n).unwrap_or(0);
        if ctx_slot >= 4096 {
            s += 20.0;
        } else if ctx_slot >= 2048 {
            s += 10.0;
        }
        if let Some(total) = prof.total_slots {
            let idle = total - prof.busy_slots.unwrap_or(0);
            s += if idle > 0 { 10.0 } else { -30.0 };
        }
        if contains_any(n, &["embed", "whisper", "clip", "bge", "rerank"])
            || contains_any(&fam, &["embed", "whisper", "clip", "bge", "rerank"])
        {
            s -= 100.0;
        }
        if contains_any(n, &["vision", "audio", "whisper", "clip", "guard", "embed"]) {
            s -= 40.0;
        }
        let caps: Vec<String> = prof
            .model_caps
            .get(n)
            .and_then(|c| c.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        if !caps.is_empty() {
            if !caps.iter().any(|c| c == "completion") {
                s -= 150.0;
            }
            if caps.iter().any(|c| c == "vision") && !caps.iter().any(|c| c == "thinking") {
                s -= 60.0;
            }
            if caps.iter().any(|c| c == "thinking") {
                s += 15.0;
            }
        }
        if contains_any(
            &format!("{n} {fam}"),
            &["coder", "code-model", "code_model"],
        ) {
            s -= 30.0;
        }
        if contains_any(n, &["reap", "mod-"]) {
            s -= 15.0;
        }
        s += measured.get(n).and_then(|v| v.as_f64()).unwrap_or(0.0);
        if best.as_ref().map(|(_, bs)| s > *bs).unwrap_or(true) {
            best = Some((n.clone(), s));
        }
    }
    best.map(|(n, _)| n).unwrap_or_else(|| names[0].clone())
}

/// The model a request should name.
///
/// A name a person typed wins verbatim — some servers resolve a model their own
/// list does not mention, and second-guessing that silently translates with
/// something other than what preflight tested. The shipped default is the one
/// name that is *not* a person's choice, so it is only sent when the endpoint's
/// own list proves it is served; anywhere else the probed pick takes over,
/// visibly, rather than buying a "model not found" before the first string.
pub fn resolve_model(prof: &mut Profile, want: &str, log: &mut dyn FnMut(&str)) -> String {
    let is_default = want == crate::config::DEFAULT_MODEL;
    if !want.is_empty() && !is_default {
        return want.to_string();
    }
    if is_default
        && (prof.model_names.is_empty()
            || prof
                .model_names
                .iter()
                .any(|n| n == crate::config::DEFAULT_MODEL))
    {
        return want.to_string();
    }
    let picked = pick_model(prof, "");
    if is_default && !picked.is_empty() && picked != want {
        log(&format!(
            "model: {} is not served at {} - using {picked} instead (Settings → model names one \
             this endpoint offers)",
            crate::config::DEFAULT_MODEL,
            prof.base
        ));
        prof.note(&format!("default model not offered; fell back to {picked}"));
    }
    picked
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::endpoint::verify_knobs;
    use super::*;
    use crate::config::DEFAULT_MODEL;

    #[test]
    fn array_schemas_fix_the_shape_and_only_an_exact_one_the_length() {
        let bounds = |schema: Value| (schema["minItems"].clone(), schema["maxItems"].clone());
        assert_eq!(bounds(managed_array_schema(8, true)), (json!(8), json!(8)));
        assert_eq!(
            bounds(managed_array_schema(8, false)),
            (json!(1), json!(10))
        );
        // One line stays exact: a split answer would fail it outright.
        assert_eq!(bounds(managed_array_schema(1, false)), (json!(1), json!(1)));
        assert_eq!(
            managed_array_schema(2, false)["items"],
            json!({"type": "string"})
        );
        let catalogue = |id| {
            crate::runtime::prompt_profile(id)
                .unwrap()
                .output_constraint
        };
        assert_eq!(
            catalogue("index-translate-2b"),
            crate::runtime::OutputConstraint::Array
        );
        assert_eq!(
            catalogue("index-translate-9b"),
            crate::runtime::OutputConstraint::ExactArray
        );
    }

    fn fake_http(
        responses: Vec<(&'static str, &'static str, Value)>,
        use_server: impl FnOnce(SocketAddrV4),
    ) {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::{Ipv4Addr, TcpListener};
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let std::net::SocketAddr::V4(address) = listener.local_addr().unwrap() else {
            unreachable!();
        };
        let task = std::thread::spawn(move || {
            for (path, status, body) in responses {
                let until = Instant::now() + Duration::from_secs(15);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < until =>
                        {
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        Err(error) => panic!("while accepting {path}: {error}"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(15)))
                    .unwrap();
                let mut reader = BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.contains(&format!(" {path} ")), "{line}");
                let mut content_length = 0;
                loop {
                    line.clear();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            content_length = value.trim().parse().unwrap();
                        }
                    }
                }
                // Closing a socket with unread POST data can reset it before
                // Wine's client receives the scripted response.
                reader.read_exact(&mut vec![0; content_length]).unwrap();
                let body = body.to_string();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ).unwrap();
            }
        });
        use_server(address);
        task.join().unwrap();
    }

    #[test]
    fn standard_local_discovery_checks_api_response_shapes_and_model_lists() {
        let models = |owner| json!({"object":"list","data":[{"id":"beta","owned_by":owner},{"id":"alpha"},{"id":"beta"}]});
        let chats = || ("/v1/models", "200 OK", models("user"));
        for (name, port, responses, expected) in [
            (
                "Ollama",
                11434,
                vec![("/api/tags", "200 OK", json!({"models":[{"name":"alpha"}]}))],
                vec!["alpha"],
            ),
            (
                "LM Studio",
                1234,
                vec![chats(), ("/api/v0/models", "200 OK", json!({"data":[]}))],
                vec!["alpha", "beta"],
            ),
            (
                "llama.cpp",
                8080,
                vec![
                    chats(),
                    ("/props", "200 OK", json!({"build_commit":"fixture"})),
                ],
                vec!["alpha", "beta"],
            ),
            (
                "KoboldCpp",
                5001,
                vec![
                    chats(),
                    (
                        "/api/extra/version",
                        "200 OK",
                        json!({"result":"KoboldCpp"}),
                    ),
                ],
                vec!["alpha", "beta"],
            ),
            (
                "vLLM",
                8000,
                vec![("/v1/models", "200 OK", models("vllm"))],
                vec!["alpha", "beta"],
            ),
            (
                "Jan",
                1337,
                vec![("/v1/models", "200 OK", models("Jan"))],
                vec!["alpha", "beta"],
            ),
            (
                "OpenAI-compatible",
                1337,
                vec![chats()],
                vec!["alpha", "beta"],
            ),
        ] {
            fake_http(responses, |target| {
                let server =
                    discover_service_at_with_timeout(target, port, Duration::from_secs(10))
                        .unwrap();
                assert_eq!(server.name, name);
                assert_eq!(server.models, expected);
                assert_eq!(server.address, format!("http://{target}"));
            });
        }
    }

    #[test]
    fn discovery_does_not_follow_a_models_redirect() {
        fake_http(
            vec![
                ("/v1/models", "302 Found\r\nLocation: /forbidden", json!({})),
                ("/api/tags", "404 Not Found", json!({})),
            ],
            |target| {
                assert!(
                    discover_service_at_with_timeout(target, 1234, Duration::from_secs(10))
                        .is_none()
                )
            },
        );
    }

    #[test]
    fn redacts_credentials_in_json_property_names_and_unicode_escapes() {
        for style in ["bearer", "x-api-key"] {
            let headers = auth_headers("fixture-key", style);
            let response = r#"{"details":{"fixture-key":"invalid","hint":"\u0066ixture-key"}}"#;
            let redacted = redact_response_key(response.into(), &headers);
            assert_eq!(
                serde_json::from_str::<Value>(&redacted).unwrap(),
                json!({"details":{"[redacted]":"invalid","hint":"[redacted]"}}),
            );
            let escaped_only = r#"{"error":"bad \u0066ixture-key"}"#;
            assert_eq!(
                redact_response_key(escaped_only.into(), &headers),
                r#"{"error":"bad [redacted]"}"#,
            );
        }
    }

    #[test]
    fn refuses_to_save_an_endpoint_on_http_auth_failure_and_redacts_its_key() {
        let error = || json!({"error":"invalid fixture-key"});
        fake_http(
            vec![
                ("/v1/models", "200 OK", json!({"data":[{"id":"alpha"}]})),
                ("/v1/chat/completions", "401 Unauthorized", error()),
                ("/v1/chat/completions", "403 Forbidden", error()),
            ],
            |target| {
                let error = test_connection(&format!("http://{target}"), "alpha", "fixture-key")
                    .unwrap_err()
                    .to_string();
                assert!(error.contains("rejected the API key"), "{error}");
                assert!(!error.contains("fixture-key"), "{error}");
            },
        );
        fake_http(
            vec![("/v1/models", "401 Unauthorized", error())],
            |target| {
                let response = request(
                    "GET",
                    &format!("http://{target}/v1/models"),
                    &auth_headers("fixture-key", "bearer"),
                    None,
                    15,
                )
                .unwrap();
                assert!(response.body.contains("[redacted]"));
                assert!(!response.body.contains("fixture-key"));
            },
        );
        fake_http(
            vec![
                ("/v1/models", "200 OK", json!({"data":[{"id":"alpha"}]})),
                (
                    "/v1/chat/completions",
                    "200 OK",
                    json!({"choices":[{"message":{"content":"OK"}}]}),
                ),
            ],
            |target| {
                assert_eq!(
                    test_connection(&format!("http://{target}"), "", "").unwrap(),
                    "alpha"
                )
            },
        );
    }

    fn completion(tokens: i64, content: &str, reasoning: Option<&str>, finish: &str) -> Value {
        let mut msg = json!({"role": "assistant", "content": content});
        if let Some(r) = reasoning {
            msg.as_object_mut()
                .unwrap()
                .insert("reasoning_content".into(), json!(r));
        }
        json!({"choices": [{"message": msg, "finish_reason": finish}],
               "usage": {"completion_tokens": tokens}})
    }

    #[test]
    fn openai_probe_prefers_the_level_aware_reasoning_off_setting() {
        assert_eq!(
            think_knob_candidates("openai", true)[0],
            json!({"reasoning_effort": "none"})
        );
    }

    #[test]
    fn a_success_response_without_a_completion_choice_is_inconclusive() {
        for body in [json!({"error": "warming up"}), json!({"choices": []})] {
            fake_http(
                vec![
                    ("/v1/chat/completions", "200 OK", body),
                    (
                        "/v1/chat/completions",
                        "200 OK",
                        completion(8, r#"{"a":"ok"}"#, None, "stop"),
                    ),
                ],
                |target| {
                    let mut profile = Profile {
                        base: format!("http://{target}"),
                        model: "fixture".into(),
                        ..Default::default()
                    };
                    verify_knobs(&mut profile, "", 15, false, true, &mut |_| {});
                    assert_eq!(profile.thinking, None);
                    assert!(profile.think_knob.is_none());
                    assert!(!profile.verified.contains_key("baseline"));
                    assert_eq!(profile.json_mode.as_deref(), Some("json_schema"));
                },
            );
        }
    }

    #[test]
    fn reasoning_probe_reports_auth_rejection_without_caching_a_verdict() {
        fake_http(
            vec![(
                "/v1/chat/completions",
                "401 Unauthorized",
                json!({"error":"invalid fixture-key"}),
            )],
            |target| {
                let mut profile = Profile {
                    base: format!("http://{target}"),
                    model: "alpha".into(),
                    ..Default::default()
                };
                let mut messages = Vec::new();
                verify_knobs(
                    &mut profile,
                    "fixture-key",
                    15,
                    false,
                    true,
                    &mut |message| {
                        messages.push(message.to_owned());
                    },
                );
                assert_eq!(messages.len(), 1);
                assert!(messages[0].contains("rejected the API key"));
                assert!(!messages[0].contains("fixture-key"));
                assert!(profile.verified.is_empty());
            },
        );
    }

    #[test]
    fn model_listing_reports_authentication_and_unsupported_routes() {
        for status in ["401 Unauthorized", "403 Forbidden"] {
            fake_http(
                vec![
                    (
                        "/v1/models",
                        status,
                        json!({"error": {"message": "Invalid API key"}}),
                    ),
                    ("/api/tags", "404 Not Found", json!({})),
                ],
                |target| {
                    let error = list_models(&format!("http://{target}"), "").unwrap_err();
                    assert_eq!(error, ModelListError::Authentication);
                    assert_eq!(error.to_string(), "The endpoint rejected the API key.");
                },
            );
        }
        fake_http(
            vec![
                ("/v1/models", "405 Method Not Allowed", json!({})),
                ("/api/tags", "404 Not Found", json!({})),
            ],
            |target| {
                assert_eq!(
                    list_models(&format!("http://{target}"), "")
                        .unwrap_err()
                        .to_string(),
                    "This endpoint doesn't list models."
                )
            },
        );
    }

    #[test]
    fn stale_or_missing_model_refreshes_discovery_and_preserves_retained_verdicts() {
        let run = |missing| {
            let root = std::env::temp_dir()
                .join(format!("rpgt-discovery-{}-{missing}", std::process::id()));
            let path = root.join("providers.json");
            fake_http(
                vec![
                    ("/api/version", "404 Not Found", json!({})),
                    ("/props", "200 OK", json!({"n_ctx": 16384})),
                    (
                        "/v1/models",
                        "200 OK",
                        json!({"data": [
                            {"id": "current", "name": "Current model", "context_window": 32768},
                            {"id": "id-only"}
                        ]}),
                    ),
                    (
                        "/slots",
                        "200 OK",
                        json!([{"id":0,"is_processing":false}, {"id":1,"is_processing":false}]),
                    ),
                ],
                |target| {
                    let base = format!("http://{target}");
                    let discovered_at = now_epoch() - if missing { 120.0 } else { 7200.0 };
                    let cached = Profile {
                        base: base.clone(),
                        model: "current".into(),
                        models_listed_at: discovered_at,
                        model_names: if missing {
                            vec!["old".into()]
                        } else {
                            vec!["old".into(), "current".into()]
                        },
                        discovered_at,
                        probed_ok: true,
                        thinking: Some(false),
                        verified: Map::from_iter([("reason_probe".into(), json!(VERDICT_VERSION))]),
                        model_caps: Map::from_iter([
                            ("current".into(), json!({"streaming":true})),
                            ("old".into(), json!({"streaming":false})),
                        ]),
                        ..Profile::default()
                    };
                    store_profile_at(&path, &cached).unwrap();
                    store_profile_at(
                        &path,
                        &Profile {
                            model: "old".into(),
                            ..cached.clone()
                        },
                    )
                    .unwrap();
                    let mut cfg = crate::config::defaults();
                    cfg.connection.api_url = Some(base.clone());
                    cfg.connection.model = Some("current".into());

                    let profile =
                        endpoint::profile_for_key(&cfg, "", true, false, &path, &mut |_| {});
                    assert_eq!(profile.model_names, ["current", "id-only"]);
                    assert_eq!(profile.models()[0].name.as_deref(), Some("Current model"));
                    assert_eq!(profile.models()[1].name, None);
                    assert_eq!(profile.ctx_per_slot(), Some(32768));
                    assert_eq!(profile.total_slots, Some(2));
                    assert_eq!(profile.thinking, Some(false));
                    assert!(profile.measured_reasoning());
                    assert_eq!(profile.model_caps["current"]["streaming"], true);
                    assert!(!profile.model_caps.contains_key("old"));

                    let store = load_store_at(&path).unwrap();
                    assert_eq!(models_in(&store, &base), ["current", "id-only"]);
                    assert!(profile_in(&store, &base, "old").is_none());
                    store_profile_at(
                        &path,
                        &Profile {
                            model: "old".into(),
                            ..cached
                        },
                    )
                    .unwrap();
                    assert!(profile_in(&load_store_at(&path).unwrap(), &base, "old").is_none());
                    let again =
                        endpoint::profile_for_key(&cfg, "", true, false, &path, &mut |_| {});
                    assert_eq!(again.thinking, Some(false));
                    assert_eq!(again.ctx_per_slot(), Some(32768));
                },
            );
            std::fs::remove_dir_all(root).unwrap();
        };
        run(false);
        run(true);
    }

    #[test]
    fn manual_tests_can_translate_with_an_explicit_model_when_listing_is_unavailable() {
        fake_http(
            vec![
                ("/api/version", "404 Not Found", json!({})),
                ("/props", "404 Not Found", json!({})),
                ("/v1/models", "405 Method Not Allowed", json!({})),
                ("/server_info", "404 Not Found", json!({})),
                (
                    "/v1/chat/completions",
                    "200 OK",
                    completion(8, "Direct", None, "stop"),
                ),
                (
                    "/v1/chat/completions",
                    "200 OK",
                    completion(8, r#"{"a":"ok"}"#, None, "stop"),
                ),
            ],
            |target| {
                let home = crate::runtime::tests::TestHome::new();
                let path = home.path().join("providers.json");
                let mut cfg = crate::config::defaults();
                cfg.connection.api_url = Some(format!("http://{target}"));
                cfg.connection.model = Some("explicit".into());

                let profile = endpoint::probe_configured_at(&cfg, &path, &mut |_| {}).unwrap();
                assert!(profile.measured_reasoning());
                assert_eq!(profile.json_mode.as_deref(), Some("json_schema"));
                assert_eq!(profile.model, "explicit");
                for _ in 0..2 {
                    let cached =
                        endpoint::profile_for_key(&cfg, "", true, false, &path, &mut |_| {});
                    assert_eq!(cached.discovered_at, profile.discovered_at);
                }
            },
        );

        for (status, body) in [
            ("500 Internal Server Error", json!({})),
            ("200 OK", json!({"unexpected": true})),
        ] {
            fake_http(
                vec![
                    ("/v1/models", status, body),
                    ("/api/tags", "404 Not Found", json!({})),
                    (
                        "/v1/chat/completions",
                        "200 OK",
                        completion(8, "OK", None, "stop"),
                    ),
                ],
                |target| {
                    assert_eq!(
                        test_connection(&format!("http://{target}"), "explicit", "").unwrap(),
                        "explicit"
                    )
                },
            );
        }
    }

    #[test]
    fn a_recent_list_and_the_shipped_default_do_not_trigger_missing_model_probes() {
        let home = crate::runtime::tests::TestHome::new();
        let path = home.path().join("providers.json");
        fake_http(vec![("/only-expected", "200 OK", json!({}))], |target| {
            let mut cfg = crate::config::defaults();
            let recent = now_epoch();
            for (want, discovered_at, expected) in [
                ("custom", recent, "custom"),
                (DEFAULT_MODEL, recent - 120.0, "other"),
            ] {
                let base = format!("http://{target}/{want}");
                cfg.connection.api_url = Some(base.clone());
                let profile = Profile {
                    base,
                    model_names: vec!["other".into()],
                    models_listed_at: discovered_at,
                    discovered_at,
                    probed_ok: true,
                    ..Profile::default()
                };
                store_discovery_at(&path, &profile, true).unwrap();
                cfg.connection.model = Some(want.into());
                let cached = endpoint::profile_for_key(&cfg, "", false, false, &path, &mut |_| {});
                assert_eq!(cached.model, expected);
                assert_eq!(cached.discovered_at, discovered_at);
            }
            request(
                "GET",
                &format!("http://{target}/only-expected"),
                &[],
                None,
                15,
            )
            .unwrap();
        });
    }

    #[test]
    fn a_late_full_probe_keeps_its_fields_and_the_newer_listing() {
        let home = crate::runtime::tests::TestHome::new();
        let path = home.path().join("providers.json");
        let base = "http://example.invalid";
        let listing = Profile {
            base: base.into(),
            model_names: vec!["new".into()],
            models_listed_at: 30.0,
            auth: "bearer".into(),
            ..Profile::default()
        };
        let probe = Profile {
            base: base.into(),
            model_names: vec!["old".into()],
            loaded_names: vec!["old".into()],
            models_listed_at: 20.0,
            discovered_at: 40.0,
            auth: "x-api-key".into(),
            dialect: "llama_cpp".into(),
            n_ctx: Some(8192),
            total_slots: Some(2),
            busy_slots: Some(1),
            probed_ok: true,
            ..Profile::default()
        };

        store_discovery_at(&path, &listing, false).unwrap();
        store_discovery_at(&path, &probe, true).unwrap();
        let stored = profile_in(&load_store_at(&path).unwrap(), base, "").unwrap();
        assert_eq!(stored.model_names, ["new"]);
        assert_eq!(stored.models_listed_at, 30.0);
        assert_eq!(stored.auth, "bearer");
        assert!(stored.loaded_names.is_empty());
        assert!(stored.probed_ok);
        assert_eq!(stored.dialect, "llama_cpp");
        assert_eq!(stored.n_ctx, Some(8192));
        assert_eq!(stored.total_slots, Some(2));
        assert_eq!(stored.busy_slots, Some(1));
        assert_eq!(stored.discovered_at, 40.0);
    }

    #[test]
    fn root_schema_retries_transient_failures_without_reasoning_probes_for_hy_mt2() {
        let model = "hunyuan-hy-mt2-1-8b";
        let cfg = crate::config::defaults();
        fake_http(
            vec![
                ("/v1/chat/completions", "429 Too Many Requests", json!({})),
                ("/v1/chat/completions", "503 Service Unavailable", json!({})),
                (
                    "/v1/chat/completions",
                    "200 OK",
                    completion(8, r#"["OK"]"#, None, "stop"),
                ),
                ("/v1/chat/completions", "400 Bad Request", json!({})),
                ("/v1/chat/completions", "400 Bad Request", json!({})),
                (
                    "/v1/chat/completions",
                    "200 OK",
                    completion(8, r#"{"a":"ok"}"#, None, "stop"),
                ),
            ],
            |target| {
                let sample = Profile {
                    base: format!("http://{target}"),
                    model: model.into(),
                    // Recover a legacy verdict which may have come from a timeout.
                    verified: Map::from_iter([("root_schema".into(), json!(false))]),
                    ..Profile::default()
                };
                let mut profile = sample.clone();
                for _ in 0..2 {
                    endpoint::verify_profile(&mut profile, "", &cfg, &mut |_| {});
                    assert_eq!(profile.verified, sample.verified);
                    assert!(profile.json_mode.is_none());
                }
                for _ in 0..2 {
                    endpoint::verify_profile(&mut profile, "", &cfg, &mut |_| {});
                }
                assert_eq!(profile.json_mode.as_deref(), Some("root_schema"));
                assert!(!profile.measured_reasoning());

                let mut rejected = sample;
                for _ in 0..2 {
                    endpoint::verify_profile(&mut rejected, "", &cfg, &mut |_| {});
                }
                assert_eq!(rejected.json_mode.as_deref(), Some("json_object"));
                assert_eq!(rejected.verified["root_schema_checked"], false);
                assert_eq!(rejected.verified["response_format:json_schema"], false);
                assert_eq!(rejected.verified["response_format:json_object"], true);
                assert!(!rejected.measured_reasoning());
            },
        );
    }

    #[test]
    fn endpoint_negotiates_and_reloads_capabilities() {
        use crate::llm::backend::Backend;
        use crate::llm::StructuredOutput;

        fake_http(
            vec![
                ("/api/version", "404 Not Found", json!({})),
                ("/props", "200 OK", json!({"n_ctx": 16384})),
                (
                    "/v1/models",
                    "200 OK",
                    json!({"data": [{
                        "id": "alpha", "capabilities": {
                            "streaming": true, "chat_template_kwargs": true, "honours_sampling": false
                        }
                    }]}),
                ),
                (
                    "/slots",
                    "200 OK",
                    json!([{"id":0, "is_processing":false}, {"id":1, "status":"busy"}]),
                ),
                (
                    "/v1/chat/completions",
                    "200 OK",
                    completion(8, "Direct", None, "stop"),
                ),
                (
                    "/v1/chat/completions",
                    "400 Bad Request",
                    json!({"error": "schema unsupported"}),
                ),
                (
                    "/v1/chat/completions",
                    "200 OK",
                    completion(8, r#"{"a":"ok"}"#, None, "stop"),
                ),
            ],
            |target| {
                let mut profile = probe(&format!("http://{target}"), "", &mut |_| {});
                profile.model = "alpha".into();
                verify_knobs(&mut profile, "", 15, false, true, &mut |_| {});
                let json = profile.to_value();
                let mut cached = Profile::from_value(&json);
                let backend = EndpointBackend::default();
                let mut cfg = crate::config::defaults();
                cfg.insert("parallel_requests".into(), json!(5));
                let caps = backend.capabilities(&cached, &cfg);
                assert_eq!(caps.output, StructuredOutput::JsonObject);
                assert_eq!(caps.judgment, None);
                assert!(caps.template_options && caps.batch_of_lines);
                assert_eq!(cached.total_slots, Some(2));
                assert_eq!(cached.busy_slots, Some(1));
                assert_eq!(caps.max_parallel_requests, 5);
                assert_eq!(caps.context_window, Some(8192));
                assert_eq!(caps.streaming, Some(true));
                assert_eq!(caps.sampling, Some(false));
                assert_eq!(cached.verified["response_format:json_schema"], false);
                assert_eq!(cached.verified["response_format:json_object"], true);

                let mut body = json!({"response_format": {"type":"json_object"}});
                assert!(backend.demote_rejected_knobs(&mut cached, &mut body, true));
                assert_eq!(body, json!({}));
                assert_eq!(
                    backend.capabilities(&cached, &cfg).output,
                    StructuredOutput::Plain
                );
            },
        );
    }

    #[test]
    fn slot_probe_requires_llama_slot_objects() {
        assert_eq!(endpoint::slot_usage(&json!([{}, {}])), None);
        assert_eq!(
            endpoint::slot_usage(&json!([{"id":0,"status":"unrelated"}])),
            None
        );
        assert_eq!(
            endpoint::slot_usage(&json!([
                {"id":0, "is_processing":false}, {"id":0, "is_processing":true}
            ])),
            None
        );
        fake_http(
            vec![
                ("/api/version", "404 Not Found", json!({})),
                ("/props", "404 Not Found", json!({})),
                ("/v1/models", "200 OK", json!({"data":[{"id":"alpha"}]})),
                ("/server_info", "200 OK", json!({"max_model_len":8192})),
            ],
            |target| {
                let profile = probe(&format!("http://{target}"), "", &mut |_| {});
                assert_eq!(profile.dialect, "openai");
                assert_eq!(profile.n_ctx, Some(8192));
                assert_eq!(profile.total_slots, None);
            },
        );
    }

    /// The number that decides how long a run takes: nine-tenths of a reasoning
    /// model's tokens never reach the screen. Measured on one gateway — `OK` after
    /// 93 characters of deliberation for the trivial prompt the old probe used,
    /// and the same model writing thousands of reasoning tokens for a real batch.
    #[test]
    fn reasoning_is_measured_as_a_ratio_not_a_shape() {
        // The shape that fooled the old probe: a trivial prompt answered in 28
        // tokens, of which 93 characters were private reasoning.
        let ok_probe = completion(28, "OK", Some("We need reply with exactly OK then"), "stop");
        assert!(
            measure_reasoning(&ok_probe).thinks(),
            "a reasoning field is the server admitting it"
        );
        // The same model on a translation prompt: 1 333 tokens for 334 characters
        // of answer.
        let real = completion(1333, &"x".repeat(334), None, "stop");
        assert!(measure_reasoning(&real).thinks());
        // A direct answer: 111 tokens, 334 characters — the tokens went on the
        // answer, so nothing is being paid for twice.
        let direct = completion(111, &"x".repeat(334), None, "stop");
        assert!(
            !measure_reasoning(&direct).thinks(),
            "{:?}",
            measure_reasoning(&direct)
        );
        // The default model's real probe numbers: 18 tokens for 51 characters.
        let fast = completion(18, &"x".repeat(51), None, "stop");
        assert!(!measure_reasoning(&fast).thinks());
        // A short answer that is genuinely short, not a model that thinks.
        assert!(!measure_reasoning(&completion(6, "OK", None, "stop")).thinks());
        assert!(!measure_reasoning(&completion(6, "OK", Some(""), "stop")).thinks());
        // Out of budget with nothing visible: thinking ate it.
        assert!(measure_reasoning(&completion(512, "", None, "length")).thinks());
        // No choice at all is "cannot tell", and must never read as "does not think".
        assert!(measure_reasoning(&json!({"error": "boom"})).thinks());
    }

    /// The shipped default outranks the heuristic score, because the score weighs
    /// sizes and slots and cannot weigh whether a model pays to deliberate.
    #[test]
    fn the_default_model_wins_where_it_is_served() {
        let mut prof = Profile {
            base: "http://h:1".into(),
            // The other name is the one the score would pick: right in the sweet
            // spot on size, and loaded.
            model_names: vec!["sweet-spot-model".into(), DEFAULT_MODEL.into()],
            model_sizes: Map::from_iter([
                ("sweet-spot-model".to_string(), json!(8e9)),
                (DEFAULT_MODEL.to_string(), json!(60e9)),
            ]),
            loaded_names: vec!["sweet-spot-model".into()],
            ..Default::default()
        };
        assert_eq!(pick_model(&prof, ""), DEFAULT_MODEL);
        // A name a person typed still wins where the endpoint serves it.
        assert_eq!(pick_model(&prof, "sweet-spot-model"), "sweet-spot-model");
        prof.model_names = vec!["sweet-spot-model".into()];
        assert_eq!(
            pick_model(&prof, ""),
            "sweet-spot-model",
            "no default offered: score decides"
        );
    }

    /// A default is not a promise about somebody else's server: on an endpoint
    /// that does not serve it, the tool falls back out loud rather than sending a
    /// name that buys a 404 before the first string.
    #[test]
    fn a_default_that_is_not_served_falls_back_visibly() {
        let mut prof = Profile {
            base: "http://h:1".into(),
            model_names: vec!["only-model".into(), "other".into()],
            ..Default::default()
        };
        let mut said: Vec<String> = Vec::new();
        let got = resolve_model(&mut prof, DEFAULT_MODEL, &mut |m| said.push(m.to_string()));
        assert_ne!(got, DEFAULT_MODEL);
        assert_eq!(
            said.len(),
            1,
            "the fallback has to be said, not swallowed: {said:?}"
        );
        assert!(said[0].contains("is not served"), "{said:?}");
        assert!(
            prof.notes.iter().any(|n| n.contains("fell back")),
            "{:?}",
            prof.notes
        );
        // A name of a person's own is never second-guessed, even when the probe
        // did not see it: some servers resolve what their own list omits.
        let said = resolve_model(&mut prof, "qwen-quality", &mut |_| {});
        assert_eq!(said, "qwen-quality");
        // Nothing configured: the plain pick, with no note about a default.
        assert!(!pick_model(&prof, "").is_empty());
    }

    #[test]
    fn saving_a_stale_profile_keeps_the_single_line_cap_rejection() {
        let dir = crate::platform::tests::TestDir::new();
        let path = dir.0.join("providers.json");
        let stale = Profile {
            base: "http://endpoint".into(),
            model: "m".into(),
            ..Profile::default()
        };
        let mut rejected = stale.clone();
        rejected
            .verified
            .insert(EXTERNAL_SINGLE_CAP_VERDICT.into(), Value::Bool(false));
        store_profile_at(&path, &rejected).unwrap();
        store_profile_at(&path, &stale).unwrap();
        let saved = profile_in(&load_store_at(&path).unwrap(), &stale.base, &stale.model).unwrap();
        assert_eq!(saved.verified[EXTERNAL_SINGLE_CAP_VERDICT], false);
    }

    #[test]
    fn provider_registry_stamps_legacy_profiles_and_rejects_future_files() {
        let dir =
            std::env::temp_dir().join(format!("rpgt-providers-version-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("providers.json");
        let legacy_key = "http://legacy|m";
        let legacy_profile = json!({"base": "http://legacy", "model": "m", "thinking": true});
        std::fs::write(&path, json!({legacy_key: legacy_profile}).to_string()).unwrap();
        let legacy = load_store_at(&path).unwrap();
        assert_eq!(
            profile_in(&legacy, "http://legacy", "m").unwrap().model,
            "m"
        );
        assert_eq!(verdicts_in(&legacy, "http://legacy"), [("m".into(), None)]);

        let current = Profile {
            base: "http://current".into(),
            model: "m".into(),
            thinking: Some(true),
            ..Profile::default()
        };
        store_profile_at(&path, &current).unwrap();
        let mut disk = crate::config::read_object(&path).unwrap().unwrap();
        assert_eq!(disk["providers_version"], 1);
        assert_eq!(disk[legacy_key], legacy_profile);
        let loaded = load_store_at(&path).unwrap();
        assert_eq!(
            profile_in(&loaded, "http://current", "m").unwrap().thinking,
            Some(true)
        );

        disk.insert("providers_version".into(), 2.into());
        let future = serde_json::to_vec(&disk).unwrap();
        std::fs::write(&path, &future).unwrap();
        assert!(load_store_at(&path)
            .unwrap_err()
            .to_string()
            .contains("version 2 (supports 1 through 1)"));
        assert!(store_profile_at(&path, &current)
            .unwrap_err()
            .to_string()
            .contains("version 2"));
        assert_eq!(std::fs::read(&path).unwrap(), future);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The picker's list is what was measured at one address, so it must not leak to
    /// another: `gemma-4-26b-translate` on a gateway says nothing about the same
    /// alias name on someone's laptop box.
    #[test]
    fn the_menu_reads_one_endpoint_only() {
        let mut store = Map::new();
        store.insert(
            "http://gw|slow-thinker".into(),
            json!({"model_names": ["slow-thinker", "fast-plain"], "thinking": true, "verdict_version": VERDICT_VERSION}),
        );
        store.insert(
            "http://gw|fast-plain".into(),
            json!({"model_names": ["fast-plain"], "thinking": false, "verdict_version": VERDICT_VERSION}),
        );
        store.insert(
            "http://other|elsewhere".into(),
            json!({"model_names": ["elsewhere"]}),
        );

        // Sorted and deduped: two profiles of one endpoint both carry `fast-plain`.
        assert_eq!(
            models_in(&store, "http://gw/"),
            ["fast-plain", "slow-thinker"]
        );
        assert_eq!(
            verdicts_in(&store, "http://gw"),
            vec![
                ("fast-plain".to_string(), Some(false)),
                ("slow-thinker".to_string(), Some(true)),
            ]
        );
        // Probed but inconclusive is recorded as `None`; never probed is no entry at
        // all. The menu has to be able to tell those apart.
        assert_eq!(
            verdicts_in(&store, "http://other"),
            vec![("elsewhere".to_string(), None)]
        );
        assert!(models_in(&store, "http://nowhere").is_empty());
    }

    /// A verdict is only as good as the question that produced it. The first reasoning
    /// probe asked for "exactly: OK" and so recorded "does not think" about aliases
    /// that spend most of their output thinking — and the Settings menu would have
    /// gone on advertising that as a measured fact.
    #[test]
    fn an_old_reasoning_verdict_is_not_a_verdict() {
        let old = Profile::from_value(&json!({
            "base": "http://gw", "model": "m", "thinking": false,
            "think_knob": {"thinking_effort": "off"},
            "verified": {"think_off:{\"thinking_effort\":\"off\"}": true, "json_object": true},
        }));
        assert_eq!(
            old.thinking, None,
            "the stale claim is dropped, not trusted"
        );
        assert!(
            old.think_knob.is_none(),
            "and so is the knob 'verified' alongside it"
        );
        assert!(!old
            .verified
            .contains_key("think_off:{\"thinking_effort\":\"off\"}"));
        assert_eq!(
            old.verified.get("json_object"),
            Some(&json!(true)),
            "which grammar a server accepts was measured the same way then as now"
        );
        assert!(
            !old.measured_reasoning(),
            "so the reasoning probe gets to run once more"
        );

        // Measured, and inconclusive, is a different thing from never measured: it
        // must not be re-asked on every run, or a slow alias never translates a batch.
        let fresh = Profile::from_value(&json!({
            "base": "http://gw", "model": "m", "thinking": null,
            "verdict_version": VERDICT_VERSION,
            "verified": {"reason_probe": VERDICT_VERSION, "json_object": true},
            "notes": ["could not measure thinking: the probe did not answer within 90 s"],
        }));
        assert_eq!(fresh.thinking, None);
        assert!(fresh.measured_reasoning());
    }

    #[test]
    fn version_two_reasoning_verdict_is_remeasured() {
        let old = Profile::from_value(&json!({
            "verdict_version": 2,
            "thinking": true,
            "verified": {"reason_probe": 2},
        }));
        assert_eq!(old.thinking, None);
        assert!(!old.measured_reasoning());
    }

    #[test]
    fn managed_requests_reuse_loopback_tcp_connections() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Arc,
        };

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let server_accepted = Arc::clone(&accepted);
        let server_stop = Arc::clone(&stop);
        let server = std::thread::spawn(move || {
            let mut handlers = Vec::new();
            while !server_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        server_accepted.fetch_add(1, Ordering::SeqCst);
                        stream.set_nonblocking(false).unwrap();
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        handlers.push(std::thread::spawn(move || {
                            let mut reader = BufReader::new(stream.try_clone().unwrap());
                            let mut writer = stream;
                            loop {
                                let mut line = String::new();
                                match reader.read_line(&mut line) {
                                    Ok(0) | Err(_) => break,
                                    Ok(_) => {}
                                }
                                let mut content_length = 0usize;
                                loop {
                                    let mut header = String::new();
                                    match reader.read_line(&mut header) {
                                        Ok(0) | Err(_) => return,
                                        Ok(_) => {}
                                    }
                                    if header == "\r\n" || header == "\n" {
                                        break;
                                    }
                                    if let Some((k, v)) = header.split_once(':') {
                                        if k.eq_ignore_ascii_case("content-length") {
                                            content_length = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                                let mut body = vec![0u8; content_length];
                                if reader.read_exact(&mut body).is_err() {
                                    break;
                                }
                                let resp_body = r#"{"ok":true}"#;
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                                    resp_body.len(),
                                    resp_body
                                );
                                if writer.write_all(resp.as_bytes()).is_err() {
                                    break;
                                }
                                let _ = writer.flush();
                            }
                        }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
            for h in handlers {
                let _ = h.join();
            }
        });

        let url = format!("http://{addr}/v1/chat/completions");
        for i in 0..20 {
            // Alternate two distinct per-call timeouts (like /tokenize vs /v1/chat/completions).
            let timeout = if i % 2 == 0 { 30 } else { 300 };
            let res = request_managed(&url, &json!({"n": i}), timeout).unwrap();
            assert_eq!(res.status, 200);
        }
        stop.store(true, Ordering::Release);
        let _ = server.join();
        let conns = accepted.load(Ordering::SeqCst);
        assert!(
            conns <= 2,
            "20 sequential managed requests opened {conns} TCP connections (expected <= 2)"
        );
    }
}
