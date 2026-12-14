//! Prompt construction, script guidance, and scene-context assembly.
//!
//! Builds system and user messages for batch and scene translation, enforces
//! context character budgets, and detects echoed prompt instructions.

use super::{BatchRequest, Llm, NativeTurn};
use crate::lang::canonical_lang_key;
use crate::runtime::{
    request_defaults, ContextPlacement, Instructions, RequestInput, RequestLayout,
};
use anyhow::{bail, Result};
use serde_json::json;

// ---------------------------------------------------------------------------
// Prompts
// ---------------------------------------------------------------------------

pub(super) fn normalize_prompt(text: &str) -> String {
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
pub(super) fn script_note(src_script: &str, tgt_script: &str) -> &'static str {
    match (src_script, tgt_script) {
        ("japanese-script", "latin-script") => "script_japanese_latin",
        ("cjk-script", "latin-script") => "script_cjk_latin",
        ("latin-script", "cjk-script") => "script_latin_cjk",
        _ => "script_names",
    }
}

pub(super) fn script_family(name: &str) -> Option<&'static str> {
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

pub(super) fn system_prompt(
    layout: &RequestLayout,
    source_lang: &str,
    target_lang: &str,
) -> String {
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

pub(super) fn char_prefix(text: &str, limit: usize) -> &str {
    match text.char_indices().nth(limit) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

pub(super) fn append_context_block(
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

/// An earlier translation exchange in the model's native chat format.
#[derive(Clone)]
pub(crate) struct CharacterExchange {
    pub user: String,
    pub assistant: String,
}

impl CharacterExchange {
    pub(crate) fn fits(
        &self,
        profile: &crate::runtime::PromptProfile,
        context_chars: usize,
    ) -> bool {
        self.user.chars().count() + self.assistant.chars().count()
            <= profile.context_budget_chars.saturating_sub(context_chars)
    }

    pub(super) fn echoed_by(&self, answer: &str) -> bool {
        let visible = crate::codes::display_text(answer);
        let trimmed = visible.trim().trim_matches(['"', '\'']).trim();
        let matches = |reference: &str| trimmed.split_whitespace().eq(reference.split_whitespace());
        matches(&self.user)
            || matches(&self.assistant)
            || trimmed.split_whitespace().eq(self
                .user
                .split_whitespace()
                .chain(self.assistant.split_whitespace()))
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct RetryContext<'a> {
    pub adjacent: Option<&'a str>,
    pub exchange: Option<&'a CharacterExchange>,
}

/// Metadata stays outside the strings that must be translated.
#[derive(Clone, Copy, Default)]
pub struct ScenePrompt<'a> {
    pub speakers: &'a [Option<String>],
    pub characters: &'a [String],
    /// Where each on-screen line was drawn ("battle log (Scene_Battle)").
    pub shown: &'a [Option<String>],
    pub(crate) exchanges: &'a [Option<CharacterExchange>],
}

impl ScenePrompt<'_> {
    pub(super) fn rows(self, range: std::ops::Range<usize>) -> Self {
        Self {
            speakers: self.speakers.get(range.clone()).unwrap_or_default(),
            shown: self.shown.get(range.clone()).unwrap_or_default(),
            exchanges: self.exchanges.get(range).unwrap_or_default(),
            ..self
        }
    }

    /// One line saying where the strings were drawn: `Shown in: battle log
    /// (Scene_Battle)` when they share a place, otherwise by input index.
    pub(super) fn append_shown(
        self,
        layout: &RequestLayout,
        system: &mut String,
        budget: &mut usize,
    ) {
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

    pub(super) fn append(self, layout: &RequestLayout, system: &mut String, budget: &mut usize) {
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

impl Llm {
    pub(super) fn translation_input(
        &self,
        strings: &[impl AsRef<str> + serde::Serialize],
    ) -> Result<String> {
        match self.request_layout().input {
            RequestInput::Text if strings.len() == 1 => Ok(strings[0].as_ref().to_owned()),
            RequestInput::Text => bail!("a one-line request layout got {} lines", strings.len()),
            _ => Ok(serde_json::to_string(strings)?),
        }
    }

    pub(super) fn scene_native_turn<'a>(
        &self,
        batch: BatchRequest<'a>,
    ) -> Result<Option<NativeTurn<'a>>> {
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
            batch.scene.exchanges.first().and_then(Option::as_ref),
        )
    }

    pub(super) fn scene_messages(&self, batch: BatchRequest<'_>) -> Result<(String, String)> {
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
}
