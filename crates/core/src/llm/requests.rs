//! Chat, native-template, improve, character, and language-detection requests.
//!
//! Assembles chat and native request payloads, resolves per-stage thinking
//! knobs, and executes non-batch requests (`chat`, `improve_*`, `detect_language`).

#[cfg(debug_assertions)]
use super::bench_integer;
use super::decode::plain_answer;
use super::wire::{clip, note_next_call};
use super::{Llm, NativeTurn, ReplyFormat};
use crate::lang::detect_display_name;
use crate::runtime::{request_defaults, ImproveLayout, Instructions, NativeRequest, RequestAnswer};
use crate::telemetry;
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Map, Value};

/// The reasoning tokens each named level buys, for knobs that take a budget
/// rather than a level name. `xhigh` is deliberately generous: the point of the
/// default is that a run is allowed to think as long as it needs.
pub(super) fn thinking_budget(effort: &str) -> Option<u64> {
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
pub(super) fn thinking_level_knob(knob: &Value, effort: &str) -> Option<Value> {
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
    pub(super) fn chat_request(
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
    pub(super) fn chat_body(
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

    pub(super) fn native_request(&self) -> Option<&'static NativeRequest> {
        self.prompt_profile
            .filter(|profile| profile.layout.instructions == Instructions::NativeTemplate)
            .and_then(|profile| profile.request.as_ref())
    }

    /// The request for `text` in the profile's native shape, or `None` when
    /// the profile uses RPGT's own instructions.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn native_turn<'a>(
        &self,
        text: String,
        source_lang: &str,
        target_lang: &str,
        context: Option<&str>,
        terms: &[(&str, &str)],
        retry: bool,
        exchange: Option<&'a super::CharacterExchange>,
    ) -> Result<Option<NativeTurn<'a>>> {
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
        let exchange = exchange.filter(|exchange| {
            self.prompt_profile.is_some_and(|profile| {
                profile.character_exchange.is_some()
                    && exchange.user != text
                    && exchange.fits(
                        profile,
                        context.map_or(0, |context| context.chars().count()),
                    )
            })
        });
        Ok(Some(NativeTurn {
            text,
            kwargs,
            exchange,
        }))
    }

    /// Translation requests go out in the profile's native shape when it has
    /// one; otherwise as RPGT's system and user messages.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn translation_request(
        &self,
        native: Option<&NativeTurn<'_>>,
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
    pub(super) fn native_post(
        &self,
        turn: &NativeTurn<'_>,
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
        body["messages"] = if let Some(exchange) = &turn.exchange {
            json!([
                {"role": "user", "content": exchange.user},
                {"role": "assistant", "content": exchange.assistant},
                {"role": "user", "content": turn.text},
            ])
        } else {
            json!([{"role": "user", "content": turn.text}])
        };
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
        let Some(turn) = self.native_turn(
            text,
            source_lang,
            target_lang,
            Some(context),
            &[],
            false,
            None,
        )?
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
}
