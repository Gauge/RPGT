use anyhow::{ensure, Context, Result};
use regex::{Regex, RegexSet};
use serde::Deserialize;
use std::{collections::HashMap, sync::OnceLock};

const DATA: &str = include_str!("../../../../../catalogue/gender-clues.json");

#[derive(Debug)]
pub(crate) struct GenderClues {
    // Order matches Counts::record in characters/clues.rs.
    pub lines: RegexSet,
    pub line_script: Regex,
    pub call_she: Vec<String>,
    // Order is he, she.
    pub roles: RegexSet,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    line_script: String,
    self_he: String,
    self_half_he: String,
    self_she: String,
    end_he: String,
    end_she: String,
    call_she: Vec<String>,
    name_he: String,
    name_she: String,
}

fn patterns(patterns: &[String]) -> Result<RegexSet> {
    ensure!(
        patterns.iter().all(|pattern| !pattern.trim().is_empty()),
        "empty gender clue pattern"
    );
    let set = RegexSet::new(patterns)?;
    ensure!(!set.is_match(""), "gender clue pattern matches empty text");
    Ok(set)
}

fn parse(data: &str) -> Result<HashMap<String, GenderClues>> {
    let entries = serde_json::from_str::<HashMap<String, Entry>>(data)?;
    entries
        .into_iter()
        .map(|(language, entry)| {
            ensure!(
                super::TESTED_LANGUAGES.contains(&language.as_str()),
                "invalid gender clue language {language}"
            );
            ensure!(
                !entry.call_she.is_empty()
                    && entry
                        .call_she
                        .iter()
                        .all(|suffix| !suffix.trim().is_empty()),
                "empty gender clue address suffix"
            );
            Ok((
                language,
                GenderClues {
                    line_script: Regex::new(&entry.line_script)?,
                    lines: patterns(&[
                        entry.line_script,
                        entry.self_he,
                        entry.self_half_he,
                        entry.self_she,
                        entry.end_he,
                        entry.end_she,
                    ])?,
                    call_she: entry.call_she,
                    roles: patterns(&[entry.name_he, entry.name_she])?,
                },
            ))
        })
        .collect()
}

pub(crate) fn gender_clues(source: &str) -> Result<Option<&'static GenderClues>> {
    static CATALOGUE: OnceLock<Result<HashMap<String, GenderClues>, String>> = OnceLock::new();
    let entries = CATALOGUE
        .get_or_init(|| parse(DATA).map_err(|error| format!("{error:#}")))
        .as_ref()
        .map_err(|error| anyhow::anyhow!("{error}"))
        .context("loading gender clues catalogue")?;
    Ok(entries.get(&crate::lang::canonical_lang_key(source)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn shipped_clues_validate_and_are_keyed_by_canonical_source() {
        let catalogue = parse(DATA).unwrap();
        assert_eq!(catalogue.len(), 1);
        assert!(gender_clues("Japanese").unwrap().is_some());
        assert!(gender_clues("English").unwrap().is_none());
    }

    #[test]
    fn rejects_invalid_incomplete_or_empty_clue_patterns() {
        let valid: Value = serde_json::from_str(DATA).unwrap();
        for (key, replacement) in [
            ("self_she", Some(Value::from("["))),
            ("self_he", Some(Value::from(""))),
            ("end_he", Some(Value::from(".*"))),
            ("end_she", None),
            ("name_he", None),
            ("call_she", Some(serde_json::json!([]))),
        ] {
            let mut invalid = valid.clone();
            let entry = invalid["japanese"].as_object_mut().unwrap();
            match replacement {
                Some(replacement) => entry.insert(key.into(), replacement),
                None => entry.remove(key),
            };
            assert!(parse(&invalid.to_string()).is_err(), "{key}");
        }
    }
}
