use super::{one_line, Instructions, PromptProfile, RequestAnswer, RequestInput, SingleInput};
use anyhow::{ensure, Result};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CharacterExchangeProfile {
    direction: [String; 2],
    he: ExchangeTemplates,
    she: ExchangeTemplates,
    reserved_tokens: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExchangeTemplates {
    source: String,
    target: String,
}

impl CharacterExchangeProfile {
    pub(super) fn validate(&self, profile: &PromptProfile) -> Result<()> {
        let id = &profile.id;
        let layout = &profile.layout;
        ensure!(
            profile.directions.as_slice() == std::slice::from_ref(&self.direction)
                && layout.instructions == Instructions::NativeTemplate
                && layout.input == RequestInput::Text
                && layout.answer == RequestAnswer::Plain
                && layout.single_input == SingleInput::TranslateInput
                && profile.translation_only
                && profile.context_budget_chars > 0,
            "character exchange of profile {id} requires one matching direction and a native single-line translation layout"
        );
        ensure!(
            !self.reserved_tokens.is_empty()
                && self.reserved_tokens.iter().all(|token| one_line(token)),
            "character exchange of profile {id} needs non-empty reserved token markers"
        );
        for templates in [&self.he, &self.she] {
            for (text, field) in [
                (&templates.source, "{source}"),
                (&templates.target, "{target}"),
            ] {
                let literal = text.replace(field, "");
                ensure!(
                    one_line(text)
                        && text.matches(field).count() == 1
                        && !literal.contains(['{', '}'])
                        && self.safe_text(&literal),
                    "character exchange of profile {id} needs a one-line template with one {field}"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn applies(&self, (source, target): (&str, &str)) -> bool {
        self.direction
            == [
                crate::lang::canonical_lang_key(source),
                crate::lang::canonical_lang_key(target),
            ]
    }

    pub(crate) fn templates(&self, pronouns: &str) -> Option<(&str, &str)> {
        let templates = match pronouns {
            "he" => &self.he,
            "she" => &self.she,
            _ => return None,
        };
        Some((&templates.source, &templates.target))
    }

    pub(crate) fn safe_text(&self, text: &str) -> bool {
        !text.chars().any(char::is_control)
            && !self
                .reserved_tokens
                .iter()
                .any(|marker| text.contains(marker))
            && crate::codes::code_tokens(text).is_empty()
    }
}
