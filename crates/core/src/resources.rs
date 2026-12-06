//! Per-game translation resources (glossary, character sheet, and legacy policy/anchors).
//!
//! Stored on disk as `HOME/state/pack-<game>-<pair>.json` for compatibility with
//! existing user files; do not rename the on-disk filename.

use crate::cache;
use crate::config;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

const VERSION: u64 = 1;

// Retained for reading and round-tripping existing resource files that carry a policy.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
struct Policy {
    #[serde(default = "one")]
    policy_version: u64,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        alias = "display_sinks"
    )]
    translate: Vec<SinkName>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", alias = "never_sinks")]
    never: Vec<SinkName>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sinks: Vec<SinkRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    plugin_commands: Vec<CommandRule>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    display_variables: Vec<i64>,
}

fn one() -> u64 {
    1
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(untagged)]
enum SinkName {
    Plain(String),
    Named { sink: String },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct SinkRule {
    sink: String,
    decision: Decision,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Decision {
    Translate,
    Never,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct CommandRule {
    command: String,
    display_args: Vec<usize>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Character {
    pub target_name: String,
    #[serde(default)]
    pub gender: String,
    #[serde(default)]
    pub speech_style: String,
    #[serde(default)]
    pub honorifics_policy: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub addresses_others: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pronouns: Option<crate::characters::Pronouns>,
}

#[derive(Default, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Resources {
    pub glossary: BTreeMap<String, String>,
    pub character_sheet: BTreeMap<String, Character>,
    policy: Option<Policy>,
}

// Keep old scene-guide anchors when reading and saving an existing resource file.
#[derive(Clone, PartialEq, Deserialize, Serialize)]
struct LegacyPreparation {
    terms: BTreeMap<String, LegacyAnchor>,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
struct LegacyAnchor {
    location: String,
    start: usize,
    end: usize,
}

#[derive(Clone, PartialEq, Deserialize, Serialize)]
pub struct ResourceFile {
    version: u64,
    pub(crate) resources: Resources,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quality: Option<LegacyPreparation>,
}

pub(crate) use crate::game_store::resource_path;

pub(crate) fn read_resource_file(path: &Path) -> Result<ResourceFile> {
    let Some(object) = config::read_object(path)? else {
        return Ok(ResourceFile {
            version: VERSION,
            resources: Resources::default(),
            quality: None,
        });
    };
    config::check_version(object.get("version"), &path.display().to_string(), VERSION)?;
    let file: ResourceFile = serde_json::from_value(Value::Object(object))
        .with_context(|| format!("could not parse resources {}", path.display()))?;
    file.resources.validate()?;
    Ok(file)
}

pub(crate) fn save_character_resources(
    path: &Path,
    previous: &ResourceFile,
    edited: &ResourceFile,
) -> Result<()> {
    if previous == edited {
        return Ok(());
    }
    fs::create_dir_all(config::state_dir())?;
    let _lock = config::lock_file(&path.with_added_extension("lock"))?;
    ensure!(
        &read_resource_file(path)? == previous,
        "Character resources changed during editing; reload Characters and try again"
    );
    edited.resources.validate()?;
    match fs::read(path) {
        Ok(bytes) => cache::backup_bytes(path, "before-character-edit", &bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("could not read {}", path.display()))
        }
    }
    config::atomic_write(path, &serde_json::to_vec_pretty(edited)?)
}

impl Resources {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.glossary
                .keys()
                .chain(self.character_sheet.keys())
                .all(|key| is_hash(key)),
            "invalid source hash in the glossary or character sheet"
        );
        if let Some(policy) = &self.policy {
            config::check_version(
                Some(&policy.policy_version.into()),
                "resource policy",
                VERSION,
            )?;
        }
        Ok(())
    }
}

fn is_hash(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
