//! Versioned model metadata and request settings shipped with the app.

mod chrf;
mod pairs;

pub use chrf::score as pair_chrf;
pub use pairs::{
    ensure_supported, preflight_samples, synthetic_reference, test_connection_pair,
    test_managed_pair, LanguagePair, PairEvidence, PairMeasurement, PairMetric, PairRating,
};

use super::download::check_pin;
use super::{Download, DownloadProgress, DownloadStore, Hardware, Server, ServerConfig};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::OnceLock;
use std::time::Duration;

// CONTRIBUTING B5. The data test keeps these keys synchronized with the set.
pub const TESTED_LANGUAGES: &[&str] = &[
    "japanese",
    "chinese-simplified",
    "chinese-traditional",
    "korean",
    "english",
    "spanish",
    "portuguese",
    "french",
    "german",
    "russian",
    "vietnamese",
    "indonesian",
    "thai",
];

const MODELS: &str = include_str!("../../../../catalogue/models.json");
const PROFILES: &str = include_str!("../../../../catalogue/prompt-profiles.json");
// The fixture model and the benchmark-only prompt profiles live in `bench/`.
// Unit tests merge them in; the app never compiles them.
#[cfg(test)]
const FIXTURE_MODELS: &str = include_str!("../../../../bench/fixture-models.json");
#[cfg(test)]
const BENCH_PROFILES: &str = include_str!("../../../../bench/prompt-profiles.json");

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Models {
    version: u32,
    models: Vec<CatalogueEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profiles {
    version: u32,
    profiles: Vec<PromptProfile>,
    defaults: Option<RequestDefaults>,
    #[serde(default)]
    generic_profiles: Vec<PromptProfile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogueEntry {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub(super) endpoint_aliases: Vec<String>,
    pub tier: Tier,
    #[serde(default)]
    pub fixture: bool,
    pub download: PinnedModel,
    #[serde(default)]
    pub additional_files: Vec<PinnedModel>,
    pub licence: Licence,
    pub minimum_ram_bytes: u64,
    pub minimum_vram_bytes: u64,
    pub recommended_vram_bytes: u64,
    pub context_length: u32,
    pub prompt_profile: String,
    pub benchmarks: Vec<BenchmarkEvidence>,
    #[serde(default)]
    pub pair_evidence: Vec<PairEvidence>,
    #[serde(default)]
    pub speed: Option<super::speed::Reference>,
    /// The model that replaced this one. A replaced model is no longer
    /// downloaded or listed, but a finished download keeps working.
    #[serde(default)]
    pub replaced_by: Option<String>,
    /// Set only for a GGUF the user added; never read from the catalogue.
    #[serde(skip)]
    pub user: Option<super::user_model::UserFile>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Tier {
    AnyDevice,
    High,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PinnedModel {
    pub file_name: String,
    pub url: String,
    pub revision: String,
    pub bytes: u64,
    pub sha256: String,
}

impl PinnedModel {
    pub fn download(&'static self) -> Download {
        Download {
            file_name: &self.file_name,
            url: &self.url,
            bytes: self.bytes,
            sha256: &self.sha256,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Licence {
    pub id: String,
    pub reason: String,
    /// Conditions the user must know before downloading (registration,
    /// revenue limits), shown with the download.
    #[serde(default)]
    pub terms: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

impl Licence {
    /// The line shown with a download: the licence, its conditions and link.
    pub fn notice(&self) -> String {
        let mut line = format!("Licence: {}", self.id);
        if let Some(terms) = &self.terms {
            line.push_str(" · ");
            line.push_str(terms);
        }
        if let Some(url) = &self.url {
            line.push_str(" · ");
            line.push_str(url);
        }
        line
    }

    /// A licence with conditions (`terms`) is accepted once before the first
    /// download; a permissive licence is only shown.
    pub fn needs_acceptance(&self) -> bool {
        self.terms.is_some()
    }

    /// Whether `accepted` holds this licence with the same terms and link: a
    /// change to either asks again.
    pub fn accepted_in(&self, accepted: &[LicenceAcceptance]) -> bool {
        !self.needs_acceptance()
            || accepted.iter().any(|record| {
                record.licence == self.id && record.terms == self.terms && record.url == self.url
            })
    }

    /// The record kept when the user accepts this licence on `date`.
    pub fn acceptance(&self, date: &str) -> LicenceAcceptance {
        LicenceAcceptance {
            licence: self.id.clone(),
            terms: self.terms.clone(),
            url: self.url.clone(),
            accepted_on: date.to_owned(),
        }
    }
}

/// A licence the user accepted, with the terms and link they were shown.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct LicenceAcceptance {
    pub licence: String,
    #[serde(default)]
    pub terms: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// The local date of acceptance, YYYY-MM-DD.
    pub accepted_on: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchmarkEvidence {
    pub source: String,
    pub target: String,
    pub format_pass_rate: f64,
    pub chrf: Option<f64>,
    pub seconds_per_string: f64,
    pub host: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptProfile {
    pub id: String,
    #[serde(default)]
    pub translation_only: bool,
    #[serde(default)]
    endpoint_model_markers: Vec<String>,
    pub system_prompt: String,
    pub layout: RequestLayout,
    pub sampling: Sampling,
    pub batch_strings: usize,
    pub batch_chars: usize,
    pub context_budget_tokens: u32,
    #[serde(default)]
    pub no_context_shift: bool,
    #[serde(default)]
    pub kv_unified: bool,
    #[serde(default)]
    pub concurrency: Option<MeasuredConcurrency>,
    /// Shared cap on supplemental context, in rendered characters.
    pub context_budget_chars: usize,
    pub reasoning_used: bool,
    pub reasoning_off: ReasoningOff,
    pub context: ContextBlocks,
    pub output_constraint: OutputConstraint,
    #[serde(default)]
    pub preserve_edge_codes: bool,
    #[serde(default)]
    pub single_output_guard: bool,
    #[serde(default)]
    pub batch_output_multiplier: Option<u64>,
    #[serde(default)]
    pub native_prompt: Option<crate::harness::NativePrompt>,
    /// A dedicated model's own request shape, used by Translate instead of
    /// RPGT's instructions.
    #[serde(default)]
    pub request: Option<NativeRequest>,
    /// The language pairs (canonical keys, source then target) the profile
    /// translates; empty means any pair.
    #[serde(default)]
    pub directions: Vec<[String; 2]>,
}

/// The request a dedicated translation model was trained on: its chat template
/// builds the prompt from the text and a few named options, so RPGT sends no
/// instructions of its own (a dedicated model translates them as text).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeRequest {
    /// Where the request shape is documented.
    pub model_card: String,
    /// Sent as `chat_template_kwargs`; `{src}` and `{tgt}` become language codes.
    pub template_kwargs: std::collections::BTreeMap<String, String>,
    /// The model's code for each language, by canonical key.
    pub language_codes: std::collections::BTreeMap<String, String>,
    /// The template option that takes neighbouring lines as reference text.
    #[serde(default)]
    pub context_kwarg: Option<String>,
    /// The template option that takes the line's terms as
    /// `[{"source": …, "target": …}]`.
    #[serde(default)]
    pub glossary_kwarg: Option<String>,
    /// The user message the model card asks for, around the text: `{text}`,
    /// with `{src}` and `{tgt}` as the language codes. Without it the text is
    /// sent alone and the chat template builds the prompt.
    #[serde(default)]
    pub user_template: Option<String>,
    /// The user message for a re-ask of a line carrying numbered markers
    /// (`§1§`) after its first answer failed, when the card has a frame that
    /// keeps delimiters. The first request keeps `user_template`.
    #[serde(default)]
    pub marker_retry_template: Option<String>,
}

impl NativeRequest {
    /// Whether requests carry `chat_template_kwargs`. A profile whose frame
    /// is all in the user message works on any chat endpoint.
    pub(crate) fn needs_template_options(&self) -> bool {
        !self.template_kwargs.is_empty()
            || self.context_kwarg.is_some()
            || self.glossary_kwarg.is_some()
    }

    /// The user message for `text`: the card's frame when the profile has
    /// one, else the text alone. `retry` marks a recovery re-ask.
    pub(crate) fn user_message(
        &self,
        text: &str,
        source: &str,
        target: &str,
        retry: bool,
    ) -> Result<String> {
        let marked = retry && crate::codes::has_numbered_marker(text);
        let Some(template) = self
            .marker_retry_template
            .as_ref()
            .filter(|_| marked)
            .or(self.user_template.as_ref())
        else {
            return Ok(text.to_owned());
        };
        let (source, target) = (self.code(source)?, self.code(target)?);
        // One pass, so text that happens to contain a field is sent as is.
        let mut message = String::new();
        let mut rest = template.as_str();
        while let Some((at, field, value)) =
            [("{src}", source), ("{tgt}", target), ("{text}", text)]
                .into_iter()
                .filter_map(|(field, value)| rest.find(field).map(|at| (at, field, value)))
                .min_by_key(|(at, _, _)| *at)
        {
            message.push_str(&rest[..at]);
            message.push_str(value);
            rest = &rest[at + field.len()..];
        }
        message.push_str(rest);
        Ok(message)
    }

    fn code(&self, name: &str) -> Result<&str> {
        self.language_codes
            .get(&crate::lang::canonical_lang_key(name))
            .map(String::as_str)
            .with_context(|| format!("this model's profile does not translate {name}"))
    }

    pub(crate) fn language_kwargs(
        &self,
        source: &str,
        target: &str,
    ) -> Result<serde_json::Map<String, serde_json::Value>> {
        let (source, target) = (self.code(source)?, self.code(target)?);
        Ok(self
            .template_kwargs
            .iter()
            .map(|(key, value)| {
                (
                    key.clone(),
                    value
                        .replace("{src}", source)
                        .replace("{tgt}", target)
                        .into(),
                )
            })
            .collect())
    }
}

/// Wire format and content placement for a translation profile. The profile
/// also carries its sampling, batch limits and context budgets.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestLayout {
    /// Legacy catalogue schema label, used only to validate the source data.
    pub server: RequestServer,
    pub instructions: Instructions,
    pub input: RequestInput,
    pub answer: RequestAnswer,
    pub context: ContextPlacement,
    pub adjacent_context: ContextPlacement,
    pub glossary: ContextPlacement,
    pub code_markers: CodeMarkers,
    pub single_context: SingleContext,
    pub single_input: SingleInput,
    pub improve: ImproveLayout,
    #[serde(default)]
    templates: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    auxiliary: AuxiliaryKnobs,
}

/// The catalogue section that declares a layout. Backend capabilities select
/// the transport and output format when the layout is used.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RequestServer {
    LlamaCpp,
    Ctranslate2,
    Endpoint,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Instructions {
    Full,
    Minimal,
    None,
    NativeTemplate,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RequestInput {
    NumberedJsonArray,
    JsonArray,
    Text,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RequestAnswer {
    JsonArray,
    Plain,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ContextPlacement {
    None,
    SystemBlock,
    RowFields,
    TemplateKwarg,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SingleInput {
    InstructedText,
    TranslateInput,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum SingleContext {
    None,
    UserBlock,
    TemplateKwarg,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CodeMarkers {
    Numbered,
    NumberedWithRawRetry,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ImproveLayout {
    Conversation,
    Native,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuxiliaryKnobs {
    single_temperature: Option<f64>,
    improve_temperatures: Option<[f64; 2]>,
    judge_temperature: Option<f64>,
    character_temperature: Option<f64>,
    character_max_tokens: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RequestDefaults {
    pub endpoint: RequestLayout,
    pub endpoint_batch_chars: i64,
    pub endpoint_batch_strings: i64,
    pub endpoint_parallel_requests: i64,
    pub endpoint_context: EndpointContext,
    pub endpoint_temperature: f64,
    pub single_temperature: f64,
    pub improve_temperatures: [f64; 2],
    pub judge_temperature: f64,
    pub character_temperature: f64,
    pub character_max_tokens: i64,
    pub preflight_ping_temperature: f64,
    pub preflight_ping_max_tokens: i64,
    pub preflight_translation_temperature: f64,
    pub preflight_translation_max_tokens: i64,
    pub character_schema: serde_json::Value,
    pub judge_schema: serde_json::Value,
    pub endpoint_batch_schema: serde_json::Value,
    pub managed_batch_schema: serde_json::Value,
    pub managed_batch_slack: usize,
    pub detect_temperature: f64,
    pub detect_max_tokens: i64,
    pub templates: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EndpointContext {
    pub glossary_entries: usize,
    pub game_names: usize,
    pub accepted_translations: usize,
    pub adjacent_chars_per_string: Option<usize>,
    pub display_context: bool,
}

const REQUIRED_TEMPLATES: &[&str] = &[
    "adjacent_heading",
    "batch_codes_rule",
    "batch_context_rule",
    "batch_context_user",
    "batch_length_rule",
    "batch_loop_retry",
    "batch_user",
    "batch_wrapper_retry",
    "character_system",
    "characters_heading",
    "decisions_heading",
    "detect_system",
    "detect_user",
    "endpoint_wrapper",
    "game_text_rule",
    "heart_note",
    "improve_system",
    "judge_system",
    "names_heading",
    "numbered_batch_user",
    "numbered_format",
    "numbered_recovery",
    "preflight_ping",
    "preflight_system",
    "scene_rule",
    "script_cjk_latin",
    "script_completeness",
    "script_japanese_latin",
    "script_latin_cjk",
    "script_names",
    "shown_by_index_heading",
    "shown_heading",
    "single_context",
    "single_numbered_rule",
    "single_numbered_user",
    "single_output_rule",
    "single_plain_rule",
    "single_raw_user",
    "single_system",
    "speakers_heading",
    "system_template",
    "terminology_heading",
];

fn valid_temperature(temperature: f64) -> bool {
    temperature.is_finite() && temperature >= 0.0
}

impl RequestDefaults {
    fn validate(&self) -> Result<()> {
        for &key in REQUIRED_TEMPLATES {
            ensure!(
                self.templates
                    .get(key)
                    .is_some_and(|text| !text.trim().is_empty()),
                "request defaults need a non-empty {key} template"
            );
        }
        ensure!(
            self.endpoint.server == RequestServer::Endpoint,
            "request defaults must use the endpoint server"
        );
        ensure!(
            self.endpoint.instructions == Instructions::Full
                && self.endpoint.input == RequestInput::NumberedJsonArray
                && self.endpoint.answer == RequestAnswer::JsonArray
                && self.endpoint.improve == ImproveLayout::Conversation
                && matches!(self.endpoint.context, ContextPlacement::None | ContextPlacement::SystemBlock)
                && self.endpoint.glossary != ContextPlacement::RowFields
                && ![self.endpoint.context, self.endpoint.adjacent_context, self.endpoint.glossary]
                    .contains(&ContextPlacement::TemplateKwarg)
                && self.endpoint.single_context != SingleContext::TemplateKwarg,
            "request defaults need an instructed endpoint JSON array layout without template options"
        );
        ensure!(
            [
                self.endpoint_batch_chars,
                self.endpoint_batch_strings,
                self.endpoint_parallel_requests,
                self.character_max_tokens,
                self.preflight_ping_max_tokens,
                self.preflight_translation_max_tokens,
                self.detect_max_tokens,
            ]
            .into_iter()
            .all(|limit| limit > 0)
                && self.managed_batch_slack > 0
                && self
                    .endpoint_context
                    .adjacent_chars_per_string
                    .is_none_or(|limit| limit > 0),
            "request defaults need positive request limits"
        );
        ensure!(
            [
                self.endpoint_temperature,
                self.single_temperature,
                self.judge_temperature,
                self.character_temperature,
                self.preflight_ping_temperature,
                self.preflight_translation_temperature,
                self.detect_temperature,
            ]
            .into_iter()
            .chain(self.improve_temperatures)
            .all(valid_temperature),
            "request defaults need finite, non-negative temperatures"
        );
        self.endpoint.validate_common(self, "endpoint defaults")
    }
}

pub(crate) fn request_defaults() -> &'static RequestDefaults {
    &catalogue()
        .expect("valid shipped request defaults")
        .defaults
}

impl RequestLayout {
    pub(crate) fn text(&self, key: &str) -> &str {
        self.templates
            .get(key)
            .unwrap_or_else(|| &request_defaults().templates[key])
    }

    pub(crate) fn single_temperature(&self) -> f64 {
        self.auxiliary
            .single_temperature
            .unwrap_or(request_defaults().single_temperature)
    }

    pub(crate) fn improve_temperatures(&self) -> [f64; 2] {
        self.auxiliary
            .improve_temperatures
            .unwrap_or(request_defaults().improve_temperatures)
    }

    pub(crate) fn judge_temperature(&self) -> f64 {
        self.auxiliary
            .judge_temperature
            .unwrap_or(request_defaults().judge_temperature)
    }

    pub(crate) fn character_sampling(&self) -> (f64, i64) {
        let defaults = request_defaults();
        (
            self.auxiliary
                .character_temperature
                .unwrap_or(defaults.character_temperature),
            self.auxiliary
                .character_max_tokens
                .unwrap_or(defaults.character_max_tokens),
        )
    }

    fn validate_common(&self, defaults: &RequestDefaults, id: &str) -> Result<()> {
        ensure!(
            self.templates
                .keys()
                .all(|key| defaults.templates.contains_key(key)),
            "request layout of {id} has an unknown template key"
        );
        for (key, fields) in [
            ("system_template", &["{src}", "{tgt}"][..]),
            ("batch_user", &["{rows}"]),
            ("batch_context_user", &["{rows}"]),
            ("numbered_batch_user", &["{rows}"]),
            ("single_numbered_user", &["{src}", "{tgt}", "{text}"]),
            ("single_raw_user", &["{src}", "{tgt}", "{text}"]),
            ("single_context", &["{context}"]),
            ("detect_user", &["{sample}"]),
            ("preflight_system", &["{tgt}"]),
        ] {
            let text = self.templates.get(key).unwrap_or(&defaults.templates[key]);
            for &field in fields {
                ensure!(
                    text.contains(field),
                    "request layout of {id} needs {field} in {key}"
                );
            }
        }
        ensure!(
            (self.single_input == SingleInput::TranslateInput)
                == matches!(self.instructions, Instructions::None | Instructions::NativeTemplate),
            "request layout of {id} requires instructed-text single input with full or minimal instructions \
             and translate-input with none or native-template instructions"
        );
        let knobs = &self.auxiliary;
        ensure!(
            [
                knobs.single_temperature,
                knobs.judge_temperature,
                knobs.character_temperature
            ]
            .into_iter()
            .flatten()
            .chain(knobs.improve_temperatures.into_iter().flatten())
            .all(valid_temperature)
                && knobs.character_max_tokens.is_none_or(|limit| limit > 0),
            "invalid auxiliary request sampling for {id}"
        );
        Ok(())
    }

    pub(crate) fn render(&self, key: &str, fields: &[(&str, &str)]) -> String {
        let mut template = self.text(key);
        let mut rendered = String::with_capacity(template.len());
        while let Some((before, after)) = template.split_once('{') {
            rendered.push_str(before);
            if let Some((value, rest)) = fields.iter().find_map(|(field, value)| {
                after
                    .strip_prefix(field)
                    .and_then(|tail| tail.strip_prefix('}'))
                    .map(|tail| (value, tail))
            }) {
                rendered.push_str(value);
                template = rest;
            } else {
                rendered.push('{');
                template = after;
            }
        }
        rendered.push_str(template);
        rendered
    }
}

impl PromptProfile {
    /// Whether the profile translates `source` into `target`.
    pub fn supports(&self, source: &str, target: &str) -> bool {
        let (source, target) = (
            crate::lang::canonical_lang_key(source),
            crate::lang::canonical_lang_key(target),
        );
        if self.directions.is_empty() {
            // A native request names both languages in the model's own codes.
            return self.request.as_ref().is_none_or(|request| {
                source != target
                    && request.language_codes.contains_key(&source)
                    && request.language_codes.contains_key(&target)
            });
        }
        self.directions
            .iter()
            .any(|[from, to]| *from == source && *to == target)
    }

    /// The pairs a pair-specific profile translates, for messages:
    /// "Japanese → English". Empty when the profile translates any pair.
    pub fn pairs_label(&self) -> String {
        self.directions
            .iter()
            .map(|[from, to]| {
                format!(
                    "{} → {}",
                    crate::llm::detect_display_name(from),
                    crate::llm::detect_display_name(to)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// "Translates only Japanese → English" for a pair-specific profile.
    pub fn only_label(&self) -> Option<String> {
        (!self.directions.is_empty()).then(|| format!("Translates only {}", self.pairs_label()))
    }

    /// Why this profile cannot translate `source` into `target`, or `None`
    /// when it can. An unknown (empty) source is refused too: the model would
    /// otherwise be asked for a pair it was not made for.
    pub fn pair_refusal(&self, source: &str, target: &str) -> Option<String> {
        if !source.trim().is_empty() && self.supports(source, target) {
            return None;
        }
        if self.directions.is_empty() {
            return (!source.trim().is_empty()).then(|| {
                format!(
                    "This model does not translate {} → {}. Choose another model on the \
                     Translator page.",
                    crate::llm::detect_display_name(source),
                    crate::llm::detect_display_name(target)
                )
            });
        }
        let pairs = self.pairs_label();
        Some(if source.trim().is_empty() {
            format!(
                "This model translates only {pairs}, and this game's source language is not \
                 set. Set it to the model's source language, or choose another model on the \
                 Translator page."
            )
        } else {
            format!(
                "This model translates only {pairs}, not {} → {}. Choose another model on \
                 the Translator page.",
                crate::llm::detect_display_name(source),
                crate::llm::detect_display_name(target)
            )
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeasuredConcurrency {
    pub kv_mib_per_slot: u64,
    #[serde(default)]
    pub host_ram_mib_per_slot: Option<u64>,
    pub cuda_slots: Vec<usize>,
}

impl MeasuredConcurrency {
    pub(super) fn host_ram_bytes_per_slot(&self) -> Option<u64> {
        self.host_ram_mib_per_slot
            .and_then(|mib| mib.checked_mul(1 << 20))
    }

    fn valid(&self) -> bool {
        (1..=16384).contains(&self.kv_mib_per_slot)
            && (self.host_ram_mib_per_slot.is_none()
                || self
                    .host_ram_bytes_per_slot()
                    .is_some_and(|bytes| bytes > 0))
            && self.cuda_slots.first() == Some(&1)
            && self.cuda_slots.len() > 1
            && self.cuda_slots.windows(2).all(|pair| pair[0] < pair[1])
            && self.cuda_slots.last().is_some_and(|count| *count <= 64)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sampling {
    pub temperature: f64,
    pub top_p: f64,
    pub top_k: u32,
    pub min_p: f64,
    pub repeat_penalty: f64,
    #[serde(default)]
    pub dry: Option<DrySampling>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DrySampling {
    pub multiplier: f64,
    pub allowed_length: u32,
    pub penalty_last_n: u32,
}

impl Sampling {
    pub(crate) fn apply_dry(&self, body: &mut serde_json::Value) {
        if let Some(dry) = &self.dry {
            body["dry_multiplier"] = dry.multiplier.into();
            body["dry_allowed_length"] = dry.allowed_length.into();
            body["dry_penalty_last_n"] = dry.penalty_last_n.into();
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ReasoningOff {
    None,
    Template,
    Budget,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextBlocks {
    pub glossary_entries: usize,
    pub game_names: usize,
    pub accepted_translations: usize,
    pub adjacent_chars_per_string: usize,
    /// Send where an on-screen line was drawn ("Shown in: battle log
    /// (Scene_Battle)"). On unless a profile turns it off.
    #[serde(default = "display_context_on")]
    pub display_context: bool,
}

fn display_context_on() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum OutputConstraint {
    None,
    /// A JSON array of strings with exactly one answer per input.
    ExactArray,
    /// A JSON array of strings of free length: the model stays in format, and
    /// an answer that slipped by a row shows as a count mismatch instead of
    /// being padded or merged to fit.
    Array,
}

impl OutputConstraint {
    /// Whether answers come back as a schema-constrained JSON string array.
    pub fn array(self) -> bool {
        matches!(self, Self::ExactArray | Self::Array)
    }
}

#[derive(Debug)]
struct Catalogue {
    models: Vec<CatalogueEntry>,
    profiles: Vec<PromptProfile>,
    generic_profiles: Vec<PromptProfile>,
    defaults: RequestDefaults,
}

fn slug(text: &str) -> bool {
    !text.is_empty()
        && text.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn slug_key(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

fn one_line(text: &str) -> bool {
    !text.trim().is_empty() && !text.contains(['\n', '\r'])
}

impl Catalogue {
    fn parse(models: &str, profiles: &str) -> Result<Self> {
        let models: Models = serde_json::from_str(models).context("read model catalogue")?;
        let profiles: Profiles = serde_json::from_str(profiles).context("read prompt profiles")?;
        ensure!(
            models.version == 1,
            "unsupported catalogue version {}",
            models.version
        );
        ensure!(
            profiles.version == 1,
            "unsupported prompt profile version {}",
            profiles.version
        );
        let defaults = profiles
            .defaults
            .context("missing shipped request defaults")?;
        defaults.validate()?;
        let mut profile_ids = HashSet::new();
        for profile in profiles.profiles.iter().chain(&profiles.generic_profiles) {
            let id = &profile.id;
            ensure!(
                slug(id) && profile_ids.insert(id.as_str()),
                "invalid or duplicate prompt profile id: {id}"
            );
            validate_profile(profile, &defaults)?;
        }
        for reasoning_off in [
            ReasoningOff::None,
            ReasoningOff::Template,
            ReasoningOff::Budget,
        ] {
            ensure!(
                profiles
                    .generic_profiles
                    .iter()
                    .filter(|p| p.reasoning_off == reasoning_off)
                    .count()
                    == 1,
                "expected one generic prompt profile with reasoning mode {reasoning_off:?}"
            );
        }

        let mut model_ids = HashSet::new();
        let mut endpoint_ids = HashSet::new();
        let mut file_names = HashSet::new();
        for model in &models.models {
            let id = model.id.as_str();
            ensure!(
                slug(id) && model_ids.insert(id) && one_line(&model.display_name),
                "invalid or duplicate model identity: {id}"
            );
            for alias in
                std::iter::once(id).chain(model.endpoint_aliases.iter().map(String::as_str))
            {
                ensure!(
                    one_line(alias)
                        && alias.trim() == alias
                        && endpoint_ids.insert(alias.to_ascii_lowercase()),
                    "invalid or duplicate endpoint alias {alias} for {id}"
                );
            }
            for pin in model.files() {
                check_pin(&pin.file_name, &pin.url, pin.bytes, &pin.sha256)
                    .with_context(|| format!("invalid download for {id}"))?;
                let url: ureq::http::Uri = pin
                    .url
                    .parse()
                    .with_context(|| format!("invalid URL for {id}"))?;
                let revision = pin.revision.as_str();
                ensure!(
                    url.scheme_str() == Some("https")
                        && url
                            .authority()
                            .is_some_and(|host| !host.as_str().contains('@'))
                        && url.query().is_none()
                        && !pin.url.contains(['#', '\\'])
                        && matches!(revision.len(), 40 | 64)
                        && revision.bytes().all(|b| b.is_ascii_hexdigit())
                        && url.path().split('/').any(|segment| segment == revision)
                        && url.path().rsplit('/').next() == Some(pin.file_name.as_str())
                        && file_names.insert((model.bundle_id(), pin.file_name.as_str())),
                    "invalid pinned revision or duplicate model filename for {id}"
                );
            }
            let licence = &model.licence;
            ensure!(
                one_line(&licence.id)
                    && one_line(&licence.reason)
                    && licence.terms.as_deref().is_none_or(one_line)
                    && licence
                        .url
                        .as_deref()
                        .is_none_or(|url| one_line(url) && url.starts_with("https://")),
                "missing licence evidence for {id}"
            );
            ensure!(
                model.minimum_ram_bytes > 0
                    && model.recommended_vram_bytes >= model.minimum_vram_bytes
                    && model.context_length > 0
                    && match model.tier {
                        Tier::AnyDevice => model.minimum_vram_bytes == 0,
                        Tier::High => model.minimum_vram_bytes > 0,
                    },
                "inconsistent tier or memory requirements for {id}"
            );
            let profile = profiles
                .profiles
                .iter()
                .find(|p| p.id == model.prompt_profile)
                .with_context(|| {
                    format!("unknown prompt profile {} for {id}", model.prompt_profile)
                })?;
            ensure!(
                if profile.layout.server == RequestServer::Ctranslate2 {
                    let names: HashSet<_> =
                        model.files().map(|pin| pin.file_name.as_str()).collect();
                    model.download.file_name == "model.bin"
                        && [
                            "config.json",
                            "source_vocabulary.json",
                            "target_vocabulary.json",
                            "src.spm.model",
                            "tgt.spm.model",
                        ]
                        .iter()
                        .all(|name| names.contains(name))
                        && model
                            .files()
                            .all(|pin| pin.revision == model.download.revision)
                } else {
                    model.additional_files.is_empty()
                },
                "invalid model bundle for {id}"
            );
            ensure!(
                profile.context_budget_tokens <= model.context_length,
                "profile {} exceeds the context length of {id}",
                profile.id
            );
            ensure!(
                model.fixture
                    || profile.output_constraint.array()
                    || profile.layout.answer == RequestAnswer::Plain
                    || profile.layout.server == RequestServer::Ctranslate2,
                "release model {id} requires an array or a native prompt profile"
            );
            if let Some(speed) = &model.speed {
                speed
                    .validate(model.download.bytes, profile.concurrency.as_ref())
                    .with_context(|| format!("invalid reference speed for {id}"))?;
            }
            let mut pair_keys = HashSet::new();
            for row in &model.pair_evidence {
                ensure!(
                    pair_keys.insert(row.key()?),
                    "duplicate language-pair evidence for {id}"
                );
            }
            let mut evidence = HashSet::new();
            let mut sources = HashSet::new();
            ensure!(
                !model.benchmarks.is_empty(),
                "missing benchmark evidence for {id}"
            );
            for row in &model.benchmarks {
                sources.insert(row.source.as_str());
                ensure!(
                    TESTED_LANGUAGES.contains(&row.source.as_str())
                        && TESTED_LANGUAGES.contains(&row.target.as_str())
                        && row.source != row.target
                        && one_line(&row.host)
                        && evidence.insert((&row.source, &row.target, &row.host))
                        && (0.0..=1.0).contains(&row.format_pass_rate)
                        && row.chrf.is_none_or(|score| (0.0..=100.0).contains(&score))
                        && row.seconds_per_string.is_finite()
                        && row.seconds_per_string > 0.0,
                    "invalid or duplicate benchmark evidence for {id}"
                );
            }
            // A pair-specific model is measured on the pairs it translates.
            ensure!(
                model.fixture
                    || if profile.directions.is_empty() {
                        TESTED_LANGUAGES
                            .iter()
                            .all(|source| sources.contains(source))
                    } else {
                        profile.directions.iter().all(|[from, to]| {
                            evidence.iter().any(|(s, t, _)| s == &from && t == &to)
                        })
                    },
                "benchmark evidence for {id} is missing part of the tested source-language matrix"
            );
        }
        for model in &models.models {
            if let Some(replacement) = &model.replaced_by {
                ensure!(
                    models.models.iter().any(|other| {
                        other.id == *replacement && !other.fixture && other.replaced_by.is_none()
                    }),
                    "{} is replaced by {replacement}, which is not an offered catalogue model",
                    model.id
                );
            }
        }
        Ok(Self {
            models: models.models,
            profiles: profiles.profiles,
            generic_profiles: profiles.generic_profiles,
            defaults,
        })
    }
}

pub(super) fn validate_profile(profile: &PromptProfile, defaults: &RequestDefaults) -> Result<()> {
    let id = &profile.id;
    let layout = &profile.layout;
    ensure!(
        layout.instructions != Instructions::Minimal
            || (profile.system_prompt.contains("{src}") && profile.system_prompt.contains("{tgt}")),
        "prompt profile {id} needs source and target template fields"
    );
    layout.validate_common(defaults, id)?;
    ensure!(
        layout.server != RequestServer::Endpoint,
        "profile {id} must use a managed backend"
    );
    ensure!(
        layout.server != RequestServer::Ctranslate2
            || (profile.translation_only
                && !profile.directions.is_empty()
                && layout.instructions == Instructions::None
                && layout.input == RequestInput::JsonArray
                && layout.code_markers == CodeMarkers::Numbered
                && profile.output_constraint == OutputConstraint::None
                && !profile.reasoning_used
                && profile.reasoning_off == ReasoningOff::None),
        "profile {id} must use CTranslate2's translation-only array layout"
    );
    let native = layout.instructions == Instructions::NativeTemplate;
    ensure!(
        native == profile.request.is_some() && (layout.improve != ImproveLayout::Native || native),
        "profile {id} needs native template options for its instruction or Improve layout"
    );
    ensure!(
        match (layout.input, layout.answer) {
            (RequestInput::Text, RequestAnswer::Plain) =>
                profile.batch_strings == 1 && profile.output_constraint == OutputConstraint::None,
            (
                RequestInput::JsonArray | RequestInput::NumberedJsonArray,
                RequestAnswer::JsonArray,
            ) => !native || profile.output_constraint.array(),
            _ => false,
        },
        "profile {id} has incompatible batch input, answer format or output constraint"
    );
    ensure!(
        !matches!(
            layout.instructions,
            Instructions::None | Instructions::NativeTemplate
        ) || layout.input != RequestInput::NumberedJsonArray,
        "profile {id} cannot use instructed JSON input without instructions"
    );
    ensure!(
        (layout.adjacent_context != ContextPlacement::RowFields
            || layout.input == RequestInput::NumberedJsonArray)
            && matches!(
                layout.context,
                ContextPlacement::None | ContextPlacement::SystemBlock
            )
            && layout.glossary != ContextPlacement::RowFields,
        "profile {id} can use row fields only for adjacent context in an instructed JSON array"
    );
    ensure!(
        ![layout.context, layout.adjacent_context, layout.glossary]
            .contains(&ContextPlacement::TemplateKwarg)
            && layout.single_context != SingleContext::TemplateKwarg
            || native,
        "profile {id} cannot use a context or glossary kwarg without native template options"
    );
    ensure!(
        !matches!(
            layout.instructions,
            Instructions::None | Instructions::NativeTemplate
        ) || ![layout.context, layout.adjacent_context, layout.glossary]
            .contains(&ContextPlacement::SystemBlock),
        "profile {id} cannot place context in a system message without system instructions"
    );
    ensure!(
        layout.single_input == SingleInput::InstructedText
            || layout.single_context != SingleContext::UserBlock,
        "profile {id} cannot attach context to its single-line translation payload"
    );
    if let Some(native) = &profile.native_prompt {
        ensure!(
            native.model_card.starts_with("https://")
                && native.user.contains("{text}")
                && native.constrained_user.as_ref().is_none_or(|prompt| {
                    prompt.contains("{text}") && prompt.contains("{notes}")
                }),
            "native prompt profile {id} needs a model card and valid template fields"
        );
    }
    if let Some(request) = &profile.request {
        ensure!(
            request.model_card.starts_with("https://")
                && !request.language_codes.is_empty()
                && request.language_codes.values().all(|code| one_line(code))
                && (layout.adjacent_context == ContextPlacement::TemplateKwarg
                    || layout.single_context == SingleContext::TemplateKwarg)
                    == request.context_kwarg.is_some()
                && (layout.glossary == ContextPlacement::TemplateKwarg)
                    == request.glossary_kwarg.is_some()
                && (request.context_kwarg.is_none()
                    || request.context_kwarg != request.glossary_kwarg)
                && [&request.context_kwarg, &request.glossary_kwarg]
                    .into_iter()
                    .flatten()
                    .all(|name| slug_key(name) && !request.template_kwargs.contains_key(name))
                && [&request.user_template, &request.marker_retry_template]
                    .into_iter()
                    .flatten()
                    .all(|template| template.matches("{text}").count() == 1)
                && (request.marker_retry_template.is_none() || request.user_template.is_some()),
            "native request of profile {id} needs an HTTPS model card, non-empty language codes, \
             distinct template options matching context and glossary placement, and user \
             templates with one {{text}} each"
        );
    }
    ensure!(
        profile.directions.iter().all(|[from, to]| {
            from != to
                && crate::lang::canonical_lang_key(from) == *from
                && crate::lang::canonical_lang_key(to) == *to
                && profile.request.as_ref().is_none_or(|request| {
                    request.language_codes.contains_key(from)
                        && request.language_codes.contains_key(to)
                })
        }),
        "invalid language directions for {id}"
    );
    let sampling = &profile.sampling;
    ensure!(
        !profile.single_output_guard || !profile.reasoning_used,
        "single-line output guard requires a non-reasoning profile for {id}"
    );
    ensure!(
        sampling.temperature.is_finite()
            && sampling.temperature >= 0.0
            && (0.0..=1.0).contains(&sampling.top_p)
            && sampling.top_p > 0.0
            && (0.0..=1.0).contains(&sampling.min_p)
            && sampling.repeat_penalty.is_finite()
            && sampling.repeat_penalty > 0.0
            && sampling.dry.as_ref().is_none_or(|dry| {
                dry.multiplier.is_finite()
                    && dry.multiplier > 0.0
                    && dry.allowed_length > 0
                    && dry.penalty_last_n > dry.allowed_length
                    && dry.penalty_last_n <= profile.context_budget_tokens
            }),
        "invalid sampling settings for {id}"
    );
    ensure!(
        profile.batch_strings > 0 && profile.batch_chars > 0 && profile.context_budget_tokens > 0,
        "invalid batch or context budget for {id}"
    );
    ensure!(
        profile.concurrency.as_ref().is_none_or(|row| row.valid()),
        "invalid measured concurrency for {id}"
    );
    ensure!(
        !profile.reasoning_used || profile.reasoning_off == ReasoningOff::None,
        "profile {id} uses reasoning and requests that it be disabled"
    );
    ensure!(
        profile
            .batch_output_multiplier
            .is_none_or(|multiplier| { multiplier > 0 && !profile.reasoning_used }),
        "invalid batch output multiplier for {id}"
    );
    Ok(())
}

fn catalogue() -> Result<&'static Catalogue> {
    static CATALOGUE: OnceLock<Result<Catalogue, String>> = OnceLock::new();
    CATALOGUE
        .get_or_init(|| {
            #[cfg(not(test))]
            let parsed = Catalogue::parse(MODELS, PROFILES);
            #[cfg(test)]
            let parsed = Catalogue::parse(&tests::fixture_models(), &tests::fixture_profiles());
            parsed.map_err(|error| format!("{error:#}"))
        })
        .as_ref()
        .map_err(|error| anyhow::anyhow!("{error}"))
}

/// Models eligible for the picker. Fixtures are present only for format validation.
pub fn catalogue_models() -> Result<impl Iterator<Item = &'static CatalogueEntry>> {
    Ok(catalogue()?.models.iter().filter(|entry| !entry.fixture))
}

/// Parse prompt profiles kept outside the shipped catalogue, such as the
/// benchmark's `bench/prompt-profiles.json`, with the catalogue's checks.
pub fn parse_prompt_profiles(json: &str) -> Result<Vec<PromptProfile>> {
    let profiles: Profiles = serde_json::from_str(json).context("parse prompt profiles")?;
    ensure!(
        profiles.version == 1,
        "unsupported prompt profile version {}",
        profiles.version
    );
    if let Some(defaults) = &profiles.defaults {
        defaults.validate()?;
    }
    let defaults = &catalogue()?.defaults;
    let mut ids = HashSet::new();
    for profile in &profiles.profiles {
        ensure!(
            slug(&profile.id) && ids.insert(profile.id.as_str()),
            "invalid or duplicate prompt profile id: {}",
            profile.id
        );
        validate_profile(profile, defaults)?;
    }
    Ok(profiles.profiles)
}

pub fn prompt_profile(id: &str) -> Result<&'static PromptProfile> {
    let catalogue = catalogue()?;
    catalogue
        .profiles
        .iter()
        .chain(&catalogue.generic_profiles)
        .find(|profile| profile.id == id)
        .with_context(|| format!("unknown prompt profile: {id}"))
}

/// Generic prompt profiles for a user's GGUF that RPGT has not tested. One
/// variant per thinking switch the chat template exposes; everything else is
/// shared. Each choice follows what tuning on real Japanese → English lines
/// showed:
/// - JSON-string answers (`exact-array`) carry line breaks. Most real
///   Japanese dialogue is multi-line and one-line answers rejected 119 lines.
/// - No per-line "t"/"c" neighbour context (`adjacent_chars_per_string: 0`).
///   Neighbour objects under an exact-count schema let wrong-row
///   answers pass silently. Glossary and names stay in their own labelled
///   blocks in the system prompt, and accepted translations are left out
///   because examples hurt.
/// - The schema fixes both the array shape and the reply count. Lesson 6
///   found models that drift out of format when the schema is absent.
/// - The minimal English prompt already shipped for the small catalogue models
///   (lessons 4 and 7), with the numbered `§N§` markers (lesson 8).
/// - Thinking off (lesson 7: no gain, double the run time).
/// - A moderate batch with the existing output caps and recovery ladder, one
///   server slot (CONTRIBUTING E5: no unmeasured parallel setting).
pub const GENERIC_PROFILE: &str = "generic-untested";

pub(super) fn generic_profile_id(switch: super::gguf::ThinkingSwitch) -> &'static str {
    let reasoning_off = match switch {
        super::gguf::ThinkingSwitch::None => ReasoningOff::None,
        super::gguf::ThinkingSwitch::Template => ReasoningOff::Template,
        super::gguf::ThinkingSwitch::Tags => ReasoningOff::Budget,
    };
    catalogue()
        .expect("valid shipped prompt profiles")
        .generic_profiles
        .iter()
        .find(|profile| profile.reasoning_off == reasoning_off)
        .expect("generic profile for thinking switch")
        .id
        .as_str()
}

pub(crate) fn endpoint_prompt_profile(model: &str) -> Result<Option<&'static PromptProfile>> {
    let model = model.trim();
    let profile = catalogue_models()?
        .find(|entry| {
            entry.id.eq_ignore_ascii_case(model)
                || entry
                    .endpoint_aliases
                    .iter()
                    .any(|alias| alias.eq_ignore_ascii_case(model))
        })
        .map(|entry| prompt_profile(&entry.prompt_profile))
        .transpose()?;
    Ok(profile.filter(|profile| profile.layout.server != RequestServer::Ctranslate2))
}

/// Recognize catalogue translation-only families served by an external host,
/// including IDs with a namespace, quantization suffix, or alternate separators.
pub(crate) fn endpoint_translation_only(model: &str) -> Result<bool> {
    if let Some(profile) = endpoint_prompt_profile(model)? {
        return Ok(profile.translation_only);
    }
    let normalized = |value: &str| {
        value
            .bytes()
            .filter(u8::is_ascii_alphanumeric)
            .map(|byte| byte.to_ascii_lowercase() as char)
            .collect::<String>()
    };
    let name = normalized(model);
    Ok(catalogue()?.profiles.iter().any(|profile| {
        profile.translation_only
            && profile.endpoint_model_markers.iter().any(|marker| {
                let marker = normalized(marker);
                !marker.is_empty() && name.contains(&marker)
            })
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    Recommended,
    TightGpu,
    WillBeSlow,
    WontFit,
}

impl std::fmt::Display for Fit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Recommended => "fits",
            Self::TightGpu => "uses most of GPU memory",
            Self::WillBeSlow => "will be slow",
            Self::WontFit => "won't fit",
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct HardwareMatch {
    pub fit: Fit,
    pub reason: String,
}

impl CatalogueEntry {
    pub(super) fn bundle_id(&self) -> Option<&str> {
        (!self.additional_files.is_empty()).then_some(&self.id)
    }

    pub(super) fn files(&self) -> impl Iterator<Item = &PinnedModel> {
        std::iter::once(&self.download).chain(&self.additional_files)
    }

    pub fn cpu_only_option(&self) -> bool {
        prompt_profile(&self.prompt_profile)
            .is_ok_and(|profile| profile.layout.server == RequestServer::Ctranslate2)
    }

    pub fn download_bytes(&self) -> u64 {
        self.files().map(|file| file.bytes).sum()
    }

    pub fn match_hardware(&self, hardware: &Hardware, cpu_only: bool) -> HardwareMatch {
        let (fit, _, reason) = self.placement(hardware, cpu_only);
        HardwareMatch { fit, reason }
    }

    pub fn device_label(&self, hardware: &Hardware, cpu_only: bool) -> String {
        let (_, device, _) = self.placement(hardware, cpu_only);
        device.label(hardware)
    }

    pub(super) fn placement(
        &self,
        hardware: &Hardware,
        cpu_only: bool,
    ) -> (Fit, super::Device, String) {
        self.placement_with(hardware, cpu_only, super::ct2::installed_executable)
    }

    fn placement_with(
        &self,
        hardware: &Hardware,
        cpu_only: bool,
        sidecar: impl FnOnce() -> Result<std::path::PathBuf>,
    ) -> (Fit, super::Device, String) {
        const GIB: u64 = 1 << 30;
        let memory = |bytes| format!("{:.1} GiB", bytes as f64 / GIB as f64);
        if self.cpu_only_option() {
            let cpu = hardware.select(true);
            if let Err(error) = sidecar() {
                return (Fit::WontFit, cpu, error.to_string());
            }
            if let Some(ram) = hardware
                .ram_bytes
                .filter(|&ram| ram < self.minimum_ram_bytes)
            {
                return (
                    Fit::WontFit,
                    cpu,
                    format!(
                        "Needs {} of RAM on CPU. This PC has {}.",
                        memory(self.minimum_ram_bytes),
                        memory(ram)
                    ),
                );
            }
            return (Fit::Recommended, cpu, "Fastest CPU choice".into());
        }
        let device = hardware.select(cpu_only);
        if let Some(gpu) = device.gpu_index.map(|index| &hardware.gpus[index]) {
            let minimum = if self.minimum_vram_bytes == 0 {
                self.recommended_vram_bytes
            } else {
                self.minimum_vram_bytes
            };
            if let Some(bytes) = gpu.usable_vram().filter(|&bytes| bytes >= minimum) {
                let tight =
                    bytes < self.recommended_vram_bytes || bytes.saturating_sub(minimum) < 4 * GIB;
                let reason = if tight {
                    format!(
                        "Uses most of your GPU memory. {} has {}; this model needs about {}. Close other GPU-heavy apps while translating.",
                        gpu.name, memory(bytes), memory(minimum)
                    )
                } else {
                    format!("{} has enough GPU memory", gpu.name)
                };
                return (
                    if tight {
                        Fit::TightGpu
                    } else {
                        Fit::Recommended
                    },
                    device,
                    reason,
                );
            }
        }

        let mut cpu = hardware.select(true);
        cpu.cpu_reason = device.cpu_reason.or(Some(
            "the selected GPU did not meet the model's memory requirements",
        ));
        let gpu_reason = match device.gpu_index.map(|index| &hardware.gpus[index]) {
            Some(gpu) if gpu.usable_vram().is_none() => {
                format!("{} VRAM could not be verified", gpu.name)
            }
            Some(gpu) => format!("Insufficient GPU memory on {}", gpu.name),
            None => device.cpu_reason.unwrap_or("No GPU selected").to_owned(),
        };
        match hardware.ram_bytes {
            Some(ram) if ram < self.minimum_ram_bytes => (
                Fit::WontFit,
                cpu,
                format!(
                    "{gpu_reason}. Needs {} of RAM on CPU; this PC has {}.",
                    memory(self.minimum_ram_bytes),
                    memory(ram)
                ),
            ),
            None => (
                Fit::WillBeSlow,
                cpu,
                format!("{gpu_reason}. RAM could not be verified. Translation will run on CPU."),
            ),
            Some(_) => (
                Fit::WillBeSlow,
                cpu,
                format!("{gpu_reason}. Translation will run on CPU and take longer."),
            ),
        }
    }
}

/// Owns a verified catalogue model's supervisor and the settings used to run it.
pub(super) fn server_slots(
    entry: &CatalogueEntry,
    profile: &PromptProfile,
    hardware: &Hardware,
    device: &super::Device,
) -> (u16, Option<super::server::SlotSizing>) {
    // Fixed counts let developer builds measure candidates without adding an
    // unmeasured setting to the release catalogue.
    #[cfg(debug_assertions)]
    if let Some(width) = std::env::var("RPGMRT_BENCH_FIXED_SLOTS")
        .ok()
        .and_then(|width| width.parse::<u16>().ok())
        .filter(|width| (1..=64).contains(width))
    {
        return (width, None);
    }
    let measured = profile.concurrency.as_ref().map(|row| {
        (
            row.kv_mib_per_slot,
            row.host_ram_bytes_per_slot(),
            row.cuda_slots.clone(),
        )
    });
    let one_slot_vram_bytes = entry
        .speed
        .as_ref()
        .map(|reference| reference.one_slot_vram_mib << 20);
    #[cfg(debug_assertions)]
    let (measured, one_slot_vram_bytes) = match std::env::var("RPGMRT_BENCH_PROBE_SLOTS")
        .ok()
        .and_then(|width| width.parse::<usize>().ok())
        .filter(|width| (2..=64).contains(width))
    {
        Some(width) => (Some((192, None, vec![1, width])), None),
        None => (measured, one_slot_vram_bytes),
    };
    #[cfg(debug_assertions)]
    let simulated_vram = std::env::var("RPGMRT_BENCH_VRAM_MIB")
        .ok()
        .and_then(|mib| mib.parse::<u64>().ok())
        .and_then(|mib| mib.checked_mul(1 << 20));
    #[cfg(not(debug_assertions))]
    let simulated_vram = None;
    let Some((kv_mib, host_ram_bytes_per_slot, widths)) = measured else {
        return (1, None);
    };
    if device.backend != super::Backend::Cuda {
        return (1, None);
    }
    let total_vram = device
        .gpu_index
        .and_then(|index| hardware.gpus.get(index))
        .and_then(|gpu| gpu.vram_bytes);
    (
        1,
        Some(super::server::SlotSizing {
            ram_bytes: hardware.ram_bytes,
            kv_bytes: kv_mib << 20,
            one_slot_vram_bytes,
            host_ram_bytes_per_slot,
            widths,
            cuda_uuid: device.selector.clone(),
            vram_reserve: hardware.vram_reserve(device),
            vram_cap: simulated_vram
                .zip(total_vram)
                .map(|(cap, total)| total.saturating_sub(cap)),
            #[cfg(test)]
            test_memory: None,
        }),
    )
}

#[derive(Clone)]
pub struct ManagedModel {
    entry: &'static CatalogueEntry,
    profile: &'static PromptProfile,
    engine: ManagedEngine,
    device: crate::activity::TranslatorDevice,
}

#[derive(Clone)]
enum ManagedEngine {
    Llama(std::sync::Arc<Server>),
    Ctranslate2(std::sync::Arc<super::ct2::Sidecar>),
}

impl ManagedModel {
    pub(crate) fn capacity(&self) -> Option<&super::ManagedCapacity> {
        match &self.engine {
            ManagedEngine::Llama(server) => Some(&server.capacity),
            ManagedEngine::Ctranslate2(_) => None,
        }
    }

    pub(crate) fn backend(&self) -> Box<dyn crate::llm::backend::Backend> {
        use crate::llm::backend::{ct2::Ct2Backend, ManagedBackend};
        match &self.engine {
            ManagedEngine::Llama(_) => Box::new(ManagedBackend::running(self.clone())),
            ManagedEngine::Ctranslate2(sidecar) => {
                Box::new(Ct2Backend::new(sidecar.clone(), self.profile))
            }
        }
    }

    pub fn start(
        app_dir: &Path,
        entry: &'static CatalogueEntry,
        hardware: &Hardware,
        cpu_only: bool,
        progress: impl FnMut(DownloadProgress) -> ControlFlow<()>,
    ) -> Result<Self> {
        Self::start_cancellable(
            app_dir,
            entry,
            hardware,
            cpu_only,
            &AtomicBool::new(false),
            progress,
        )
    }

    pub(super) fn start_cancellable(
        app_dir: &Path,
        entry: &'static CatalogueEntry,
        hardware: &Hardware,
        cpu_only: bool,
        cancel: &AtomicBool,
        mut progress: impl FnMut(DownloadProgress) -> ControlFlow<()>,
    ) -> Result<Self> {
        ensure!(
            entry.user.is_some() || catalogue_models()?.any(|model| std::ptr::eq(model, entry)),
            "only release catalogue entries and added model files can start managed models"
        );
        let (fit, selected, reason) = entry.placement(hardware, cpu_only);
        let profile = prompt_profile(&entry.prompt_profile)?;
        let model = match &entry.user {
            Some(user) => {
                ensure!(
                    fit != Fit::WontFit,
                    "Can't run {} on this PC. {reason}",
                    entry.display_name
                );
                user.verify()?;
                None
            }
            None => Some(DownloadStore::new(app_dir).download_model(
                entry,
                hardware,
                cpu_only,
                &mut progress,
            )?),
        };
        let device = match selected.gpu_index {
            Some(index) => crate::activity::TranslatorDevice::Gpu {
                name: hardware.gpus[index].name.clone(),
                backend: selected.backend.to_string(),
                id: hardware.gpus[index].identity(),
            },
            None => crate::activity::TranslatorDevice::Cpu,
        };
        if profile.layout.server == RequestServer::Ctranslate2 {
            let model = model.context("CTranslate2 requires a managed model bundle")?;
            let sidecar = super::ct2::Sidecar::start(&model, cancel)?;
            return Ok(Self {
                entry,
                profile,
                engine: ManagedEngine::Ctranslate2(std::sync::Arc::new(sidecar)),
                device,
            });
        }
        let (parallel, sizing) = server_slots(entry, profile, hardware, &selected);
        let config = ServerConfig {
            context: profile.context_budget_tokens,
            no_context_shift: profile.no_context_shift,
            kv_unified: profile.kv_unified,
            parallel,
            ..ServerConfig::default()
        };
        let server = match (model, &entry.user) {
            (Some(model), _) => {
                Server::start_sized(app_dir, model, selected, config, sizing, cancel, progress)?
            }
            (None, Some(user)) => Server::start_user_sized(
                app_dir, &user.path, selected, config, sizing, cancel, progress,
            )?,
            (None, None) => unreachable!("catalogue models are downloaded above"),
        };
        Ok(Self {
            entry,
            profile,
            engine: ManagedEngine::Llama(std::sync::Arc::new(server)),
            device,
        })
    }

    #[cfg(all(any(test, feature = "gui-test-support"), target_os = "linux"))]
    pub(super) fn start_fixture(
        home: &Path,
        entry: &'static CatalogueEntry,
        executable: &Path,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        let profile = prompt_profile(&entry.prompt_profile)?;
        if profile.layout.server == RequestServer::Ctranslate2 {
            let sidecar = super::ct2::Sidecar::new(executable.to_owned(), home.to_owned());
            sidecar.start_process(cancel)?;
            return Ok(Self {
                entry,
                profile,
                engine: ManagedEngine::Ctranslate2(std::sync::Arc::new(sidecar)),
                device: crate::activity::TranslatorDevice::Cpu,
            });
        }
        let model = home.join("synthetic.gguf");
        std::fs::write(&model, b"synthetic test model")?;
        let server = Server::start_fixture(
            home,
            executable.to_owned(),
            model,
            ServerConfig {
                context: profile.context_budget_tokens,
                no_context_shift: profile.no_context_shift,
                kv_unified: profile.kv_unified,
                startup_timeout: Duration::from_secs(10),
                max_restarts: 0,
                ..ServerConfig::default()
            },
            cancel,
        )?;
        Ok(Self {
            entry,
            profile,
            engine: ManagedEngine::Llama(std::sync::Arc::new(server)),
            device: crate::activity::TranslatorDevice::Cpu,
        })
    }

    pub fn model_name(&self) -> &str {
        // llama-server uses the model filename as its default API model ID.
        match &self.engine {
            ManagedEngine::Llama(_) => &self.entry.download.file_name,
            ManagedEngine::Ctranslate2(_) => &self.entry.id,
        }
    }

    pub fn activity_identity(&self) -> (&str, &str, crate::activity::TranslatorDevice) {
        (
            &self.entry.display_name,
            self.model_name(),
            self.device.clone(),
        )
    }

    pub fn profile(&self) -> &'static PromptProfile {
        self.profile
    }

    pub(crate) fn shutdown(&self) -> Result<()> {
        match &self.engine {
            ManagedEngine::Llama(server) => server.shutdown(),
            ManagedEngine::Ctranslate2(sidecar) => sidecar.shutdown(),
        }
    }

    pub fn health(&self, timeout: Duration) -> Result<()> {
        self.backend().health(&Default::default(), timeout)
    }

    pub fn endpoint(&self, timeout: Duration) -> Result<String> {
        match &self.engine {
            ManagedEngine::Llama(server) => server.endpoint(timeout),
            ManagedEngine::Ctranslate2(_) => anyhow::bail!("CTranslate2 uses a local sidecar pipe"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shipped catalogue with the fixture entries first, as unit tests see it.
    fn with_fixtures(fixtures: &str, shipped: &str, key: &str) -> String {
        let mut merged: serde_json::Value = serde_json::from_str(shipped).unwrap();
        let mut rows: Vec<serde_json::Value> = serde_json::from_str::<serde_json::Value>(fixtures)
            .unwrap()[key]
            .as_array()
            .unwrap()
            .clone();
        rows.extend(merged[key].as_array().unwrap().iter().cloned());
        merged[key] = serde_json::Value::Array(rows);
        serde_json::to_string_pretty(&merged).unwrap()
    }

    pub(super) fn fixture_models() -> String {
        with_fixtures(FIXTURE_MODELS, MODELS, "models")
    }

    pub(super) fn fixture_profiles() -> String {
        with_fixtures(BENCH_PROFILES, PROFILES, "profiles")
    }

    #[test]
    fn endpoint_profiles_trim_aliases_and_exclude_the_ct2_sidecar() {
        assert_eq!(
            endpoint_prompt_profile("  INDEX-TRANSLATE-2B:latest  ")
                .unwrap()
                .unwrap()
                .id,
            "index-translate-2b"
        );
        assert_eq!(
            prompt_profile("quickmt-ja-en-v2").unwrap().layout.server,
            RequestServer::Ctranslate2
        );
        assert!(endpoint_prompt_profile(" quickmt-ja-en-v2 ")
            .unwrap()
            .is_none());
        assert!(!endpoint_translation_only("quickmt-ja-en-v2").unwrap());
    }

    #[test]
    fn quickmt_bundle_is_pinned_cpu_only_and_requires_licence_acceptance() {
        let entry = crate::runtime::catalogue_model("quickmt-ja-en-v2").unwrap();
        let profile = prompt_profile(&entry.prompt_profile).unwrap();
        assert_eq!(profile.layout.server, RequestServer::Ctranslate2);
        assert!(profile.translation_only);
        assert!(profile.supports("Japanese", "English"));
        assert!(!profile.supports("English", "Japanese"));
        assert!(!profile.supports("Japanese", "French"));
        assert_eq!(entry.files().count(), 7);
        assert_eq!(entry.download_bytes(), 211_308_756);
        assert_eq!(
            entry
                .placement_with(&Hardware::default(), true, || Ok("sidecar".into()))
                .0,
            Fit::Recommended
        );
        assert_eq!(entry.licence.id, "CC-BY-4.0");
        assert!(entry.licence.needs_acceptance());
        assert!(!entry.licence.accepted_in(&[]));
        assert!(entry
            .licence
            .accepted_in(&[entry.licence.acceptance("2026-12-02")]));
        let notice = entry.licence.notice();
        assert!(notice.contains("quickmt/quickmt-ja-en") && notice.contains("Yokii2"));
    }

    #[test]
    fn quickmt_placement_requires_sidecar_and_cpu_memory() {
        let home = crate::runtime::tests::TestHome::new();
        let executable = home.path().join("sidecar");
        let entry = crate::runtime::catalogue_model("quickmt-ja-en-v2").unwrap();
        let check = || super::super::ct2::check_executable(executable.clone());
        let hardware = Hardware::preview("desktop");
        let (fit, _, reason) = entry.placement_with(&hardware, false, check);
        assert_eq!(fit, Fit::WontFit);
        assert!(reason.contains("rpgt-ct2") && reason.contains("beside"));
        std::fs::write(&executable, []).unwrap();
        let (fit, device, _) = entry.placement_with(&hardware, false, check);
        assert_eq!(fit, Fit::Recommended);
        assert!(device.gpu_index.is_none());
        let mut hardware = hardware;
        hardware.ram_bytes = Some(entry.minimum_ram_bytes - 1);
        let (fit, _, reason) = entry.placement_with(&hardware, false, check);
        assert_eq!(fit, Fit::WontFit);
        assert!(reason.contains("Needs") && reason.contains("RAM on CPU"));
    }

    #[test]
    fn shipped_catalogue_has_only_release_models_and_their_profiles() {
        let shipped = Catalogue::parse(MODELS, PROFILES).unwrap();
        assert!(shipped.models.iter().all(|entry| !entry.fixture));
        let used: HashSet<_> = shipped
            .models
            .iter()
            .map(|entry| entry.prompt_profile.as_str())
            .collect();
        let listed: HashSet<_> = shipped.profiles.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(used, listed);
        let bench = parse_prompt_profiles(BENCH_PROFILES).unwrap();
        let generic: HashSet<_> = shipped
            .generic_profiles
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        assert!(bench
            .iter()
            .all(|p| !listed.contains(p.id.as_str()) && !generic.contains(p.id.as_str())));
    }
    #[test]
    fn shipped_request_defaults_are_validated_when_the_catalogue_loads() {
        assert!(Catalogue::parse(MODELS, PROFILES).is_ok());
        type Edit = fn(&mut serde_json::Value);
        let invalid: [(Edit, &str); 5] = [
            (
                |row| {
                    row["templates"]
                        .as_object_mut()
                        .unwrap()
                        .remove("batch_loop_retry");
                },
                "batch_loop_retry",
            ),
            (
                |row| row["endpoint"]["server"] = "llama-cpp".into(),
                "endpoint server",
            ),
            (
                |row| row["endpoint"]["single_input"] = "translate-input".into(),
                "instructed-text",
            ),
            (
                |row| row["detect_max_tokens"] = 0.into(),
                "positive request limits",
            ),
            (
                |row| row["preflight_ping_temperature"] = (-0.2).into(),
                "non-negative temperatures",
            ),
        ];
        for (edit, expected) in invalid {
            let mut profiles: serde_json::Value = serde_json::from_str(PROFILES).unwrap();
            edit(&mut profiles["defaults"]);
            let error = Catalogue::parse(MODELS, &profiles.to_string()).unwrap_err();
            assert!(error.to_string().contains(expected), "{error:#}");
        }
    }

    #[test]
    fn full_and_minimal_profiles_require_instructed_single_input() {
        for instructions in ["full", "minimal"] {
            let mut profiles: serde_json::Value = serde_json::from_str(PROFILES).unwrap();
            let profile = &mut profiles["profiles"][0];
            profile["layout"]["instructions"] = instructions.into();
            profile["layout"]["single_input"] = "translate-input".into();
            profile["layout"]["single_context"] = "none".into();
            let error = Catalogue::parse(MODELS, &profiles.to_string()).unwrap_err();
            assert!(error.to_string().contains("instructed-text"), "{error:#}");
        }
    }

    use crate::runtime::{DeviceKind, Gpu};

    fn plamo_profile_with(edit: impl FnOnce(&mut serde_json::Value)) -> Result<Vec<PromptProfile>> {
        let mut profiles: serde_json::Value = serde_json::from_str(PROFILES).unwrap();
        let list = profiles["profiles"].as_array_mut().unwrap();
        list.retain(|profile| profile["id"] == "plamo-3-translate-0-8b");
        edit(&mut list[0]);
        parse_prompt_profiles(&profiles.to_string())
    }

    #[test]
    fn a_malformed_native_request_or_direction_is_rejected() {
        assert!(plamo_profile_with(|_| {}).is_ok());
        let rejected: [fn(&mut serde_json::Value); 10] = [
            |p| p["layout"]["input"] = "json-array".into(),
            |p| p["layout"]["server"] = "endpoint".into(),
            |p| p["layout"]["single_context"] = "user-block".into(),
            // A one-line text layout cannot carry a batch.
            |p| p["batch_strings"] = 4.into(),
            |p| p["request"]["model_card"] = "http://example.com".into(),
            |p| p["request"]["language_codes"] = serde_json::json!({}),
            |p| p["request"]["context_kwarg"] = "source_lang".into(),
            |p| p["directions"] = serde_json::json!([["japanese", "japanese"]]),
            |p| p["directions"] = serde_json::json!([["Japanese", "english"]]),
            // A direction needs a language code for each side.
            |p| p["directions"] = serde_json::json!([["korean", "english"]]),
        ];
        for edit in rejected {
            assert!(plamo_profile_with(edit).is_err());
        }
    }

    #[test]
    fn every_pair_specific_profile_has_preflight_samples_for_its_sources() {
        let profiles = Catalogue::parse(MODELS, PROFILES).unwrap().profiles;
        assert!(profiles
            .iter()
            .any(|profile| !profile.directions.is_empty()));
        for profile in &profiles {
            for [from, _] in &profile.directions {
                assert!(
                    super::pairs::preflight_samples(from).is_some(),
                    "{} {from}",
                    profile.id
                );
            }
        }
        for language in TESTED_LANGUAGES {
            let samples = super::pairs::preflight_samples(language).unwrap();
            assert_eq!(
                crate::codes::mask_codes(samples[1]).1.len(),
                2,
                "{language}"
            );
        }
    }

    #[test]
    fn a_pair_specific_profile_refuses_other_pairs_by_name() {
        let profile = prompt_profile("plamo-3-translate-0-8b").unwrap();
        assert_eq!(profile.pairs_label(), "Japanese → English");
        assert!(profile.pair_refusal("Japanese", "English").is_none());
        let reversed = profile.pair_refusal("English", "Japanese").unwrap();
        assert!(
            reversed.contains("only Japanese → English, not English → Japanese"),
            "{reversed}"
        );
        let unset = profile.pair_refusal("", "English").unwrap();
        assert!(
            unset.contains("source language is not set") && !unset.contains(" →  "),
            "{unset}"
        );
        let any = prompt_profile("index-translate-2b").unwrap();
        assert!(any.pair_refusal("English", "Japanese").is_none());
        assert!(any.pair_refusal("", "English").is_none());
        // Any pair, but only of the languages its request can name.
        let named = prompt_profile("hunyuan-hy-mt3-1-8b").unwrap();
        assert!(named.pair_refusal("Korean", "German").is_none());
        // The check before Translate then picks samples in another language.
        assert!(!named.supports("English", "English"));
        assert!(named
            .pair_refusal("Japanese", "Swedish")
            .unwrap()
            .contains("does not translate Japanese → Swedish"));
    }

    #[test]
    fn a_licence_with_terms_is_accepted_once_per_terms_and_link() {
        let plamo = &crate::runtime::catalogue_model("plamo-3-translate-0-8b")
            .unwrap()
            .licence;
        let notice = plamo.notice();
        assert!(
            notice.starts_with("Licence: PLaMo Community License · "),
            "{notice}"
        );
        assert!(notice.ends_with(plamo.url.as_deref().unwrap()));
        assert!(plamo.needs_acceptance());
        assert!(!plamo.accepted_in(&[]));
        let record = plamo.acceptance("2026-12-01");
        assert!(plamo.accepted_in(std::slice::from_ref(&record)));
        // The two PLaMo sizes share one licence: accepting it covers both.
        let other = &crate::runtime::catalogue_model("plamo-3-translate-2b")
            .unwrap()
            .licence;
        assert!(other.accepted_in(std::slice::from_ref(&record)));
        let changed = LicenceAcceptance {
            terms: Some("other terms".into()),
            ..record.clone()
        };
        assert!(!plamo.accepted_in(&[changed]));
        let saved: LicenceAcceptance =
            serde_json::from_value(serde_json::to_value(&record).unwrap()).unwrap();
        assert_eq!(saved, record);
        let permissive = &crate::runtime::catalogue_model("index-translate-2b")
            .unwrap()
            .licence;
        assert!(!permissive.needs_acceptance() && permissive.accepted_in(&[]));
        assert_eq!(permissive.notice(), format!("Licence: {}", permissive.id));
    }

    #[test]
    fn licence_terms_and_link_are_validated() {
        let edited = |edit: fn(&mut serde_json::Value)| {
            let mut models: serde_json::Value = serde_json::from_str(MODELS).unwrap();
            let entry = models["models"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|entry| entry["id"] == "plamo-3-translate-0-8b")
                .unwrap();
            edit(&mut entry["licence"]);
            Catalogue::parse(&models.to_string(), PROFILES)
        };
        assert!(edited(|_| {}).is_ok());
        assert!(edited(|licence| licence["terms"] = "two\nlines".into()).is_err());
        assert!(edited(|licence| licence["url"] = "http://example.com/licence".into()).is_err());
    }

    #[test]
    fn measured_concurrency_accepts_optional_host_ram_per_extra_slot() {
        let mut value = serde_json::json!({"kv_mib_per_slot": 192, "cuda_slots": [1, 2, 4]});
        let original: MeasuredConcurrency = serde_json::from_value(value.clone()).unwrap();
        assert!(original.valid());
        assert_eq!(original.host_ram_bytes_per_slot(), None);

        value["host_ram_mib_per_slot"] = serde_json::json!(108);
        let measured: MeasuredConcurrency = serde_json::from_value(value.clone()).unwrap();
        assert!(measured.valid());
        assert_eq!(measured.host_ram_bytes_per_slot(), Some(108 << 20));

        for invalid in [0, u64::MAX] {
            value["host_ram_mib_per_slot"] = serde_json::json!(invalid);
            let measured: MeasuredConcurrency = serde_json::from_value(value.clone()).unwrap();
            assert!(!measured.valid());
        }
    }

    #[test]
    fn embedded_data_is_valid_and_fixture_stays_out_of_release_picker() {
        let data = catalogue().unwrap();
        let fixtures: Vec<_> = data.models.iter().filter(|entry| entry.fixture).collect();
        assert_eq!(fixtures.len(), 1);
        let fixture = fixtures[0];
        assert_eq!(fixture.id, "fixture-model");
        assert!(catalogue_models().unwrap().all(|entry| !entry.fixture));
        assert_eq!(
            prompt_profile(&fixture.prompt_profile)
                .unwrap()
                .output_constraint,
            OutputConstraint::ExactArray
        );
        assert!(prompt_profile("nonexistent-profile").is_err());
    }

    #[test]
    fn catalogue_rejects_incomplete_pins_invalid_evidence_and_inconsistent_tiers() {
        for (from, to, reason) in [
            (
                "\"version\": 1",
                "\"version\": 2",
                "unsupported catalogue version",
            ),
            ("0123456789abcdef", "z123456789abcdef", "invalid download"),
            (
                "\"revision\": \"0123456789012345678901234567890123456789\"",
                "\"revision\": \"abcdef0\"",
                "invalid pinned revision",
            ),
            (
                "\"prompt_profile\": \"fixture-schema\"",
                "\"prompt_profile\": \"missing-profile\"",
                "unknown prompt profile",
            ),
            ("any-device", "high", "inconsistent tier"),
            (
                "\"format_pass_rate\": 1.0",
                "\"format_pass_rate\": 1.1",
                "invalid or duplicate benchmark evidence",
            ),
            (
                "\"context_length\": 4096",
                "\"context_length\": 2048",
                "exceeds the context length",
            ),
        ] {
            let models = fixture_models();
            let invalid = models.replacen(from, to, 1);
            assert_ne!(invalid, models);
            let result = Catalogue::parse(&invalid, &fixture_profiles());
            assert!(
                matches!(result, Err(error) if format!("{error:#}").contains(reason)),
                "{from}"
            );
        }
        let profiles = fixture_profiles().replace("\"batch_strings\": 2", "\"batch_strings\": 0");
        assert!(matches!(
            Catalogue::parse(&fixture_models(), &profiles),
            Err(error) if error.to_string().contains("invalid batch or context budget")
        ));
    }

    #[test]
    fn every_release_model_has_evidence_for_every_tested_direction() {
        let count = TESTED_LANGUAGES.len();
        for entry in catalogue_models().unwrap() {
            let profile = prompt_profile(&entry.prompt_profile).unwrap();
            if !profile.directions.is_empty() {
                // A pair-specific model has evidence only for its own pairs.
                assert!(
                    entry
                        .pair_evidence
                        .iter()
                        .all(|row| profile.supports(&row.source, &row.target)),
                    "{}",
                    entry.id
                );
                continue;
            }
            // Parsing already requires distinct, canonical, tested language pairs.
            assert_eq!(
                entry.pair_evidence.len(),
                count * (count - 1),
                "{}",
                entry.id
            );
        }
    }

    #[test]
    fn pair_evidence_rejects_duplicate_directions_and_inconsistent_counts() {
        let mut models: serde_json::Value = serde_json::from_str(&fixture_models()).unwrap();
        let row = serde_json::json!({
            "host": "Synthetic GPU",
            "source": "japanese",
            "target": "english",
            "synthetic": {
                "strings": 30,
                "accepted": 28,
                "complete": 26,
                "code_checks": 30,
                "code_failures": 2,
                "chrf": 40.5,
                "lines_per_minute": 60.0
            }
        });
        models["models"][0]["pair_evidence"] = serde_json::json!([row]);
        assert!(Catalogue::parse(&models.to_string(), &fixture_profiles()).is_ok());
        models["models"][0]["pair_evidence"][0]["synthetic"]["complete"] = 29.into();
        assert!(Catalogue::parse(&models.to_string(), &fixture_profiles()).is_err());
        models["models"][0]["pair_evidence"] = serde_json::json!([row, row]);
        assert!(matches!(
            Catalogue::parse(&models.to_string(), &fixture_profiles()),
            Err(error) if error.to_string().contains("duplicate language-pair evidence")
        ));
    }

    #[test]
    fn only_benchmark_profiles_may_disable_the_managed_constraint() {
        let models = fixture_models().replace("\"fixture\": true", "\"fixture\": false");
        let mut profiles: serde_json::Value = serde_json::from_str(&fixture_profiles()).unwrap();
        let fixture = profiles["profiles"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|profile| profile["id"] == "fixture-schema")
            .unwrap();
        fixture["output_constraint"] = serde_json::json!("none");
        let profiles = profiles.to_string();
        assert!(Catalogue::parse(&fixture_models(), &profiles).is_ok());
        assert!(matches!(
            Catalogue::parse(&models, &profiles),
            Err(error) if error.to_string().contains("requires an array or a native prompt profile")
        ));
    }

    #[test]
    fn hardware_match_accounts_for_selected_backend_and_unknown_memory() {
        let entry = catalogue()
            .unwrap()
            .models
            .iter()
            .find(|entry| entry.fixture)
            .unwrap();
        let gpu_name = String::from("Fixture GPU");
        let gpu = Gpu {
            vendor: "Fixture".into(),
            name: gpu_name.clone(),
            kind: DeviceKind::Integrated,
            vram_bytes: Some(entry.recommended_vram_bytes),
            shared_vram_bytes: None,
            pci_bus: None,
            pci_ids: None,
            vulkan_uuid: None,
            cuda_uuid: None,
            vulkan_index: Some(0),
        };
        let mut hardware = Hardware {
            ram_bytes: Some(entry.minimum_ram_bytes),
            gpus: vec![gpu],
            ..Hardware::default()
        };
        let recommended = entry.match_hardware(&hardware, false);
        assert_eq!(recommended.fit, Fit::TightGpu);
        assert!(recommended.reason.contains(&gpu_name));

        let cpu = entry.match_hardware(&hardware, true);
        assert_eq!(cpu.fit, Fit::WillBeSlow);
        assert!(cpu.reason.contains("cpu_only"));
        hardware.gpus[0].vram_bytes = Some(entry.recommended_vram_bytes - 1);
        assert_eq!(entry.match_hardware(&hardware, false).fit, Fit::WillBeSlow);
        hardware.gpus[0].vram_bytes = None;
        assert!(entry
            .match_hardware(&hardware, false)
            .reason
            .contains("VRAM could not be verified"));
        hardware.ram_bytes = None;
        assert!(entry
            .match_hardware(&hardware, false)
            .reason
            .contains("RAM could not be verified"));
        hardware.ram_bytes = Some(entry.minimum_ram_bytes - 1);
        assert_eq!(entry.match_hardware(&hardware, false).fit, Fit::WontFit);

        let high = CatalogueEntry {
            tier: Tier::High,
            minimum_vram_bytes: entry.recommended_vram_bytes,
            ..Catalogue::parse(&fixture_models(), &fixture_profiles())
                .unwrap()
                .models
                .remove(0)
        };
        hardware.ram_bytes = Some(high.minimum_ram_bytes);
        hardware.gpus[0].vram_bytes = Some(high.minimum_vram_bytes - 1);
        assert_eq!(high.match_hardware(&hardware, false).fit, Fit::WillBeSlow);
        assert_eq!(high.match_hardware(&hardware, true).fit, Fit::WillBeSlow);
        hardware.ram_bytes = Some(high.minimum_ram_bytes - 1);
        assert_eq!(high.match_hardware(&hardware, false).fit, Fit::WontFit);
        hardware.gpus[0].vram_bytes = Some(high.minimum_vram_bytes);
        assert_eq!(high.match_hardware(&hardware, false).fit, Fit::TightGpu);
    }

    #[test]
    fn qwen_profile_uses_the_measured_cap_and_cuda_width() {
        let profile = prompt_profile("qwen3-8-27b").unwrap();
        assert_eq!((profile.batch_strings, profile.batch_chars), (16, 3200));
        assert_eq!(profile.batch_output_multiplier, Some(4));
        let sizing = profile.concurrency.as_ref().unwrap();
        assert_eq!(sizing.cuda_slots, [1, 4]);
        assert_eq!(sizing.kv_mib_per_slot, 416);
        assert!(profile.no_context_shift);
    }
}
