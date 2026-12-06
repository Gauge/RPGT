//! Persistent, reusable translation cache (stable on-disk format).
//!
//! One file per language pair under `~/.rpg-translator/cache/`. Keys are
//! SHA-256 hex of the exact source string, so translations are reusable
//! across runs and across games; shared strings never hit the API twice.
//! See docs/cache-format.md for the persistent format.

use crate::config;
use crate::lang;
use crate::rpgmaker::text_key;
use anyhow::{Context, Result};
use serde::de::Deserializer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

const PAIR_VERSION: u64 = 2;
const BODY_VERSION: &str = "$version";
const DISPLACED_BACKUP_LIMIT: usize = 20;
const DISPLACED_BACKUP_KIND: &str = "before-update";
const BACKUP_TIMESTAMP_FORMAT: &str = "%Y%m%dT%H%M%S%.9fZ";

fn version_path(pair: &Path) -> PathBuf {
    pair.with_extension("version.json")
}

#[derive(Default, Deserialize)]
struct Stamp {
    version: u64,
    #[serde(default)]
    migrating: bool,
}

fn pair_stamp(pair: &Path) -> Result<Option<Stamp>> {
    let path = version_path(pair);
    let Some(stamp) = config::read_object(&path)? else {
        return Ok(None);
    };
    anyhow::ensure!(
        stamp.contains_key("version"),
        "missing version in {}",
        path.display()
    );
    config::check_version(
        stamp.get("version"),
        &path.display().to_string(),
        PAIR_VERSION,
    )?;
    Ok(Some(
        serde_json::from_value(Value::Object(stamp))
            .with_context(|| format!("could not parse {}", path.display()))?,
    ))
}

fn stamp_pair(pair: &Path, version: u64) -> Result<()> {
    if pair_stamp(pair)?.unwrap_or_default().version < version {
        write_stamp(pair, version, false)?;
    }
    Ok(())
}

fn write_stamp(pair: &Path, version: u64, migrating: bool) -> Result<()> {
    let mut stamp = serde_json::json!({"version": version});
    if migrating {
        stamp["migrating"] = true.into();
    }
    config::atomic_write(&version_path(pair), &serde_json::to_vec(&stamp)?)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Pass {
    #[default]
    Fast,
    Quality,
    Improved,
    Manual,
    Imported,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Provenance {
    pub pass: Pass,
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub judge: Option<String>,
    #[serde(default, deserialize_with = "parse_time")]
    pub time: Option<String>,
    pub reviewed: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub partial: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub kept: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub escape_spaces: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn parse_time<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let time = Option::<String>::deserialize(d)?;
    if let Some(time) = &time {
        chrono::DateTime::parse_from_rfc3339(time).map_err(serde::de::Error::custom)?;
    }
    Ok(time)
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
}

fn is_false(value: &bool) -> bool {
    !value
}

impl Provenance {
    pub fn new(pass: Pass, model: Option<&str>, reviewed: bool) -> Self {
        Self {
            pass,
            model: model.map(str::to_owned),
            judge: None,
            time: Some(now()),
            reviewed,
            partial: false,
            kept: false,
            escape_spaces: 0,
        }
    }

    fn from_meta(meta: &Map<String, Value>) -> Self {
        let pass = meta.get("pass").and_then(Value::as_str);
        let manual = pass == Some("manual") || meta.get("manual") == Some(&Value::Bool(true));
        Self {
            pass: if manual {
                Pass::Manual
            } else {
                match pass {
                    Some("quality") => Pass::Quality,
                    Some("improved") => Pass::Improved,
                    Some("imported") => Pass::Imported,
                    _ => Pass::Fast,
                }
            },
            model: meta.get("model").and_then(Value::as_str).map(str::to_owned),
            judge: meta.get("judge").and_then(Value::as_str).map(str::to_owned),
            time: meta
                .get("time")
                .and_then(Value::as_str)
                .filter(|time| chrono::DateTime::parse_from_rfc3339(time).is_ok())
                .map(str::to_owned),
            reviewed: meta
                .get("reviewed")
                .and_then(Value::as_bool)
                .unwrap_or(manual),
            partial: meta.get("partial") == Some(&Value::Bool(true)),
            kept: meta.get("kept") == Some(&Value::Bool(true)),
            escape_spaces: meta
                .get("escape_spaces")
                .and_then(Value::as_u64)
                .and_then(|count| usize::try_from(count).ok())
                .unwrap_or(0),
        }
    }

    fn rank(&self) -> u8 {
        precedence(
            match self.pass {
                Pass::Quality | Pass::Improved => Some("improved"),
                Pass::Manual => Some("manual"),
                Pass::Fast | Pass::Imported => None,
            },
            self.reviewed,
        )
    }

    fn write_to(&self, meta: &mut Map<String, Value>) {
        let Value::Object(fields) = serde_json::to_value(self).expect("serializable provenance")
        else {
            unreachable!();
        };
        meta.extend(fields);
    }
}

/// The portable subset of a cache entry. Local extension fields stay local.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub t: String,
    pub meta: Provenance,
}

impl Entry {
    pub fn new(translated: &str, provenance: Provenance) -> Self {
        Self {
            t: translated.into(),
            meta: provenance,
        }
    }

    fn cache_value(self) -> CacheVal {
        let mut meta = Map::new();
        self.meta.write_to(&mut meta);
        CacheVal::Meta { t: self.t, meta }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Override {
    pub source: String,
    pub entry: Entry,
}

#[derive(Default)]
pub(crate) struct MergeCounts {
    pub new: usize,
    pub replaced: usize,
    pub kept: usize,
}

impl MergeCounts {
    fn add(&mut self, other: Self) {
        self.new += other.new;
        self.replaced += other.replaced;
        self.kept += other.kept;
    }
}

/// One cache entry as stored on disk.
#[derive(Clone, Debug, PartialEq)]
pub enum CacheVal {
    Plain(String),
    Meta { t: String, meta: Map<String, Value> },
    Raw(Value),
}

impl CacheVal {
    fn from_value(v: Value) -> CacheVal {
        match v {
            Value::String(s) => CacheVal::Plain(s),
            Value::Object(o) => match o.get("t").and_then(|t| t.as_str()) {
                Some(t) => CacheVal::Meta {
                    t: t.to_string(),
                    meta: o
                        .get("meta")
                        .and_then(|m| m.as_object())
                        .cloned()
                        .unwrap_or_default(),
                },
                None => CacheVal::Raw(Value::Object(o)),
            },
            other => CacheVal::Raw(other),
        }
    }

    fn from_value_ref(v: &Value) -> CacheVal {
        match v {
            Value::String(s) => CacheVal::Plain(s.clone()),
            Value::Object(o) => match o.get("t").and_then(|t| t.as_str()) {
                Some(t) => CacheVal::Meta {
                    t: t.to_string(),
                    meta: o
                        .get("meta")
                        .and_then(|m| m.as_object())
                        .cloned()
                        .unwrap_or_default(),
                },
                None => CacheVal::Raw(v.clone()),
            },
            other => CacheVal::Raw(other.clone()),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            CacheVal::Plain(s) => Value::String(s.clone()),
            CacheVal::Meta { t, meta } => {
                let mut o = Map::new();
                o.insert("t".into(), Value::String(t.clone()));
                o.insert("meta".into(), Value::Object(meta.clone()));
                Value::Object(o)
            }
            CacheVal::Raw(v) => v.clone(),
        }
    }

    fn with_meta(&self) -> Option<(&str, &Map<String, Value>)> {
        match self {
            Self::Plain(text) => Some((text, empty_meta())),
            Self::Meta { t, meta } => Some((t, meta)),
            Self::Raw(_) => None,
        }
    }

    fn rank(&self) -> u8 {
        self.with_meta().map_or(0, |(_, meta)| meta_rank(meta))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            CacheVal::Plain(s) => Some(s),
            CacheVal::Meta { t, .. } => Some(t),
            CacheVal::Raw(_) => None,
        }
    }
}

impl<'de> Deserialize<'de> for CacheVal {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(CacheVal::from_value(Value::deserialize(d)?))
    }
}

impl Serialize for CacheVal {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(s)
    }
}

fn empty_meta() -> &'static Map<String, Value> {
    static E: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    E.get_or_init(Map::new)
}

pub struct TranslationCache {
    pub source_lang: String,
    pub target_lang: String,
    pub path: PathBuf,
    /// Shared immutable snapshot of the last-known on-disk pair entries.
    base: Arc<HashMap<String, CacheVal>>,
    /// Unflushed local mutations (`Some` = put, `None` = drop) layered over `base`.
    overlay: HashMap<String, Option<CacheVal>>,
    dirty: HashMap<String, Option<CacheVal>>,
    displaced_backup: Option<DisplacedBackup>,
    overrides: HashMap<String, LocalOverride>,
}

pub(crate) use crate::platform::FileRevision;

pub(crate) fn file_revision(path: &Path) -> Result<Option<FileRevision>> {
    Ok(crate::platform::file_revision(path)?)
}

/// Single in-process owner of parsed v2 pair files, keyed by canonical pair
/// path. Every lookup verifies the current `FileRevision` and version stamp
/// while holding `lock_pair`, so concurrent processes or external edits always
/// trigger a fresh read from disk.
struct CachedPair {
    revision: FileRevision,
    /// Exact on-disk v2 JSON entries (without `$version`), preserving key order
    /// and unknown/extension fields.
    entries: Arc<Map<String, Value>>,
    decoded: Arc<HashMap<String, CacheVal>>,
}

static PAIR_STORE: OnceLock<Mutex<HashMap<PathBuf, CachedPair>>> = OnceLock::new();

fn pair_store_key(path: &Path) -> PathBuf {
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if let Ok(canon) = parent.canonicalize() {
            return canon.join(name);
        }
    }
    path.to_path_buf()
}

fn store_cached_pair(
    path: &Path,
    entries: Arc<Map<String, Value>>,
    decoded: Arc<HashMap<String, CacheVal>>,
) -> Result<()> {
    if let Some(revision) = file_revision(path)?.filter(|rev| rev.is_reliable()) {
        let key = pair_store_key(path);
        PAIR_STORE
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(
                key,
                CachedPair {
                    revision,
                    entries,
                    decoded,
                },
            );
    }
    Ok(())
}

fn restore_cached_pair(path: &Path, cached: CachedPair) {
    let key = pair_store_key(path);
    PAIR_STORE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, cached);
}

fn lookup_cached_pair(path: &Path, revision: FileRevision) -> Option<CachedPair> {
    if !revision.is_reliable() {
        return None;
    }
    let key = pair_store_key(path);
    let guard = PAIR_STORE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let cached = guard.get(&key)?;
    (cached.revision == revision).then(|| CachedPair {
        revision: cached.revision,
        entries: Arc::clone(&cached.entries),
        decoded: Arc::clone(&cached.decoded),
    })
}

fn take_cached_pair(path: &Path, revision: FileRevision) -> Option<CachedPair> {
    if !revision.is_reliable() {
        return None;
    }
    let key = pair_store_key(path);
    let mut guard = PAIR_STORE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let matches = guard
        .get(&key)
        .is_some_and(|cached| cached.revision == revision);
    matches.then(|| guard.remove(&key)).flatten()
}

fn invalidate_cached_pair(path: &Path) {
    let key = pair_store_key(path);
    PAIR_STORE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
}

#[cfg(test)]
static PARSE_COUNTS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();

#[cfg(test)]
fn note_body_parse(path: &Path) {
    let key = pair_store_key(path);
    *PARSE_COUNTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key)
        .or_default() += 1;
}

#[cfg(test)]
pub(crate) fn body_parse_count(path: &Path) -> usize {
    let key = pair_store_key(path);
    PARSE_COUNTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .copied()
        .unwrap_or(0)
}

#[cfg(test)]
static WRITE_COUNTS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();

#[cfg(test)]
fn note_body_write(path: &Path) {
    let key = pair_store_key(path);
    *WRITE_COUNTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key)
        .or_default() += 1;
}

#[cfg(test)]
pub(crate) fn body_write_count(path: &Path) -> usize {
    let key = pair_store_key(path);
    WRITE_COUNTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .copied()
        .unwrap_or(0)
}

/// Serializes `entries` followed by `"$version": 2` without cloning the map.
struct VersionedBody<'a>(&'a Map<String, Value>);

impl Serialize for VersionedBody<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len() + 1))?;
        for (key, value) in self.0 {
            map.serialize_entry(key, value)?;
        }
        map.serialize_entry(BODY_VERSION, &PAIR_VERSION)?;
        map.end()
    }
}

pub(crate) fn game_cache_files(game: &Path, source: &str, target: &str) -> Result<Vec<PathBuf>> {
    let pair = config::cache_dir().join(lang::cache_file_name(source, target));
    let mut paths = legacy_paths(&pair, source, target);
    paths.push(overrides_path(&pair, game)?);
    paths.push(pair);
    Ok(paths)
}

fn has_distinct_legacy(path: &Path, source: &str, target: &str) -> Result<bool> {
    for legacy in legacy_paths(path, source, target) {
        if file_revision(&legacy)?.is_some() && !crate::platform::same_file(path, &legacy)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn load_pair(
    path: &Path,
    source_lang: &str,
    target_lang: &str,
) -> Result<Arc<HashMap<String, CacheVal>>> {
    let _lock = lock_pair(path)?;
    let stamp = pair_stamp(path)?.unwrap_or_default();
    let has_legacy = has_distinct_legacy(path, source_lang, target_lang)?;
    if !has_legacy && stamp.version == PAIR_VERSION && !stamp.migrating {
        if let Some(rev) = file_revision(path)? {
            if let Some(cached) = lookup_cached_pair(path, rev) {
                return Ok(cached.decoded);
            }
        }
    }
    let body = read_body(path)?;
    let clean_v2 = !has_legacy
        && stamp.version == PAIR_VERSION
        && !stamp.migrating
        && body
            .as_ref()
            .is_some_and(|b| b.version == PAIR_VERSION && !b.needs_stamp);
    let entries = match body {
        Some(body) if !has_legacy => body.entries,
        Some(body) => read_with_legacy(path, source_lang, target_lang, body.entries)?,
        None => read_with_legacy(path, source_lang, target_lang, Map::new())?,
    };
    let decoded = Arc::new(decode_cache(&entries));
    if clean_v2 {
        store_cached_pair(path, Arc::new(entries), Arc::clone(&decoded))?;
    }
    Ok(decoded)
}

impl TranslationCache {
    pub fn new(source_lang: &str, target_lang: &str) -> Result<Self> {
        anyhow::ensure!(
            lang::canonical_lang_key(source_lang) != "unknown",
            "source language not detected yet"
        );
        let path = config::cache_dir().join(lang::cache_file_name(source_lang, target_lang));
        Self::at(path, source_lang, target_lang)
    }

    /// Cache at an explicit path (tests, tooling).
    pub fn at(path: PathBuf, source_lang: &str, target_lang: &str) -> Result<Self> {
        let base = load_pair(&path, source_lang, target_lang)?;
        Ok(Self::from_base(path, source_lang, target_lang, base))
    }

    fn from_base(
        path: PathBuf,
        source_lang: &str,
        target_lang: &str,
        base: Arc<HashMap<String, CacheVal>>,
    ) -> Self {
        Self {
            source_lang: source_lang.into(),
            target_lang: target_lang.into(),
            path,
            base,
            overlay: HashMap::new(),
            dirty: HashMap::new(),
            displaced_backup: None,
            overrides: HashMap::new(),
        }
    }

    pub fn for_game(game: &Path, source: &str, target: &str) -> Result<Self> {
        anyhow::ensure!(
            lang::canonical_lang_key(source) != "unknown",
            "source language not detected yet"
        );
        let path = config::cache_dir().join(lang::cache_file_name(source, target));
        let base = load_pair(&path, source, target)?;
        let mut cache = Self::from_base(path, source, target, base);
        cache.read_game_overrides(game)?;
        Ok(cache)
    }

    fn get_val(&self, key: &str) -> Option<&CacheVal> {
        match self.overlay.get(key) {
            Some(value) => value.as_ref(),
            None => self.base.get(key),
        }
    }

    /// Refresh only the game-local entries when checking several games
    /// against one in-memory snapshot of their shared pair.
    pub(crate) fn read_game_overrides(&mut self, game: &Path) -> Result<()> {
        let overrides = read_overrides(&overrides_path(&self.path, game)?)?;
        self.overrides = overrides
            .into_iter()
            .map(|(key, value)| {
                (
                    key,
                    LocalOverride {
                        source: value.source,
                        entry: value.entry.cache_value(),
                    },
                )
            })
            .collect();
        Ok(())
    }

    pub fn edit_snapshot(&self, hash: &str, location: &str) -> EditSnapshot {
        EditSnapshot {
            shared: self.get_val(hash).cloned(),
            local: self.overrides.get(location).and_then(|local| {
                let (text, meta) = local.entry.with_meta()?;
                Some(Override {
                    source: local.source.clone(),
                    entry: Entry::new(text, Provenance::from_meta(meta)),
                })
            }),
        }
    }

    pub(crate) fn has_overrides(&self) -> bool {
        !self.overrides.is_empty()
    }

    pub(crate) fn override_at(
        &self,
        key: &str,
        source: &str,
    ) -> Option<(&str, &Map<String, Value>)> {
        self.override_by_hash(key, &text_key(source))
    }

    pub(crate) fn override_by_hash(
        &self,
        key: &str,
        source_hash: &str,
    ) -> Option<(&str, &Map<String, Value>)> {
        let (answer, meta) = self.matching_override_by_hash(key, source_hash)?;
        if matches!(
            meta.get("pass").and_then(Value::as_str),
            Some("quality" | "improved")
        ) && !Provenance::from_meta(meta).reviewed
            && (crate::codes::is_request_wrapper(answer)
                || self
                    .get_by_hash(source_hash)
                    .is_some_and(|(_, meta)| meta_rank(meta) > precedence(Some("improved"), false)))
        {
            return None;
        }
        Some((answer, meta))
    }

    fn matching_override(&self, key: &str, source: &str) -> Option<(&str, &Map<String, Value>)> {
        self.matching_override_by_hash(key, &text_key(source))
    }

    fn matching_override_by_hash(
        &self,
        key: &str,
        source_hash: &str,
    ) -> Option<(&str, &Map<String, Value>)> {
        let entry = self.overrides.get(key)?;
        (entry.source == source_hash)
            .then(|| entry.entry.with_meta())
            .flatten()
    }

    pub(crate) fn get_at(
        &self,
        file: &str,
        path: &[crate::extract::Seg],
        offset: Option<usize>,
        source: &str,
    ) -> Option<&str> {
        if self.has_overrides() {
            if let Some((text, _)) = self.override_at(&location_key(file, path, offset), source) {
                return Some(text);
            }
        }
        self.get(source)
    }

    pub(crate) fn entry(&self, key: &str) -> Option<Entry> {
        let (text, meta) = self.get_val(key)?.with_meta()?;
        Some(Entry::new(text, Provenance::from_meta(meta)))
    }

    pub(crate) fn location_entry(&self, key: &str, source: &str) -> Option<Entry> {
        let (text, meta) = self.matching_override(key, source)?;
        Some(Entry::new(text, Provenance::from_meta(meta)))
    }

    pub fn len(&self) -> usize {
        if self.overlay.is_empty() {
            return self.base.len();
        }
        let mut count = self.base.len();
        for (key, value) in &self.overlay {
            let in_base = self.base.contains_key(key);
            match (in_base, value.is_some()) {
                (false, true) => count += 1,
                (true, false) => count -= 1,
                _ => {}
            }
        }
        count
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, text: &str) -> Option<&str> {
        match self.get_val(&text_key(text)).and_then(|v| v.as_str()) {
            Some(v) => {
                crate::telemetry::cache_hit(&self.pair_label());
                Some(v)
            }
            None => {
                crate::telemetry::cache_miss(&self.pair_label());
                None
            }
        }
    }

    pub fn pair_label(&self) -> String {
        format!("{}>{}", self.source_lang, self.target_lang)
    }

    /// Exact cached outputs for the observer, including game overrides.
    /// Partial answers still count as gaps when they appear on screen.
    pub(crate) fn observed_answers<'a>(
        &'a self,
        kept_terms: &'a [&str],
    ) -> impl Iterator<Item = &'a str> {
        let pair = (self.source_lang.as_str(), self.target_lang.as_str());
        self.base
            .iter()
            .filter(|(key, _)| !self.overlay.contains_key(*key))
            .chain(
                self.overlay
                    .iter()
                    .filter_map(|(key, value)| value.as_ref().map(|value| (key, value))),
            )
            .chain(
                self.overrides
                    .values()
                    .map(|entry| (&entry.source, &entry.entry)),
            )
            .filter_map(move |(source, entry)| {
                let (text, meta) = entry.with_meta()?;
                let flag = |name| meta.get(name).and_then(Value::as_bool) == Some(true);
                (!flag("partial")
                    && !text.trim().is_empty()
                    && (flag("reviewed")
                        || explicit_keep(meta)
                        || if flag("kept") {
                            *source == text_key(text)
                                && crate::scriptcheck::can_keep_unchanged(
                                    text, pair.0, pair.1, kept_terms,
                                )
                        } else {
                            *source != text_key(text)
                        }))
                .then_some(text)
            })
    }

    pub fn get_with_meta(&self, text: &str) -> Option<(&str, &Map<String, Value>)> {
        self.get_by_hash(&text_key(text))
    }

    pub(crate) fn get_by_hash(&self, hash: &str) -> Option<(&str, &Map<String, Value>)> {
        self.get_val(hash)?.with_meta()
    }

    pub fn put(&mut self, text: &str, translated: &str) {
        self.put_entry(
            text,
            Entry::new(translated, Provenance::new(Pass::Fast, None, false)),
        );
    }

    pub fn put_entry(&mut self, text: &str, entry: Entry) {
        self.stage(text_key(text), entry.cache_value());
    }

    pub fn put_with_meta(&mut self, text: &str, translated: &str, mut meta: Map<String, Value>) {
        let mut provenance = Provenance::from_meta(&meta);
        provenance.time.get_or_insert_with(now);
        provenance.write_to(&mut meta);
        self.stage(
            text_key(text),
            CacheVal::Meta {
                t: translated.into(),
                meta,
            },
        );
    }

    fn stage(&mut self, key: String, value: CacheVal) {
        if self
            .get_val(&key)
            .is_none_or(|old| value.rank() >= old.rank())
        {
            let previous = self
                .overlay
                .insert(key.clone(), Some(value))
                .unwrap_or_else(|| self.base.get(&key).cloned());
            self.dirty.entry(key).or_insert(previous);
        }
    }

    /// Forget one entry if it hasn't changed on disk since it was read.
    pub fn drop(&mut self, text: &str) -> bool {
        let key = text_key(text);
        if self.get_val(&key).is_none() {
            return false;
        }
        let previous = self
            .overlay
            .insert(key.clone(), None)
            .unwrap_or_else(|| self.base.get(&key).cloned());
        self.dirty.entry(key).or_insert(previous);
        true
    }

    /// Which of `sources` have a cached result `is_broken` rejects (or that
    /// merely repeat the source: a model handing the text back is refusing).
    pub fn broken<F: Fn(&str) -> bool>(&self, sources: &[&str], is_broken: F) -> Vec<String> {
        let mut out = Vec::new();
        for text in sources {
            if let Some(v) = self.get(text) {
                if !v.is_empty() && is_broken(v) {
                    out.push(text.to_string());
                }
            }
        }
        out
    }

    pub fn flush(&mut self) -> Result<()> {
        let _lock = lock_pair(&self.path)?;
        let stamp = pair_stamp(&self.path)?.unwrap_or_default();
        let has_legacy = has_distinct_legacy(&self.path, &self.source_lang, &self.target_lang)?;
        if !has_legacy && stamp.version == PAIR_VERSION && !stamp.migrating {
            if let Some(rev) = file_revision(&self.path)? {
                if let Some(mut cached) = take_cached_pair(&self.path, rev) {
                    if self.dirty.is_empty() {
                        self.base = Arc::clone(&cached.decoded);
                        self.overlay.clear();
                        restore_cached_pair(&self.path, cached);
                        return Ok(());
                    }
                    let disk = Arc::make_mut(&mut cached.entries);
                    let mut displaced = Map::new();
                    let mut applied = Vec::new();
                    for (key, before) in &self.dirty {
                        let current = disk.get(key);
                        let change = match self.get_val(key) {
                            Some(value) if current.is_none_or(|old| value.rank() >= rank(old)) => {
                                let next = value.to_value();
                                if current == Some(&next) {
                                    continue;
                                }
                                Some(next)
                            }
                            None if current.is_some()
                                && current.cloned().map(CacheVal::from_value).as_ref()
                                    == before.as_ref() =>
                            {
                                None
                            }
                            _ => continue,
                        };
                        if let Some(old_val) = current {
                            displaced.insert(key.clone(), old_val.clone());
                        }
                        if let Some(next) = change {
                            applied.push((key.clone(), Some(CacheVal::from_value_ref(&next))));
                            disk.insert(key.clone(), next);
                        } else {
                            applied.push((key.clone(), None));
                            disk.shift_remove(key);
                        }
                    }
                    if !applied.is_empty() {
                        if !displaced.is_empty() {
                            archive_displaced_entries(
                                &self.path,
                                &mut self.displaced_backup,
                                displaced,
                            )?;
                        }
                        write_v2_body(&self.path, &cached.entries)?;
                        // Drop our Arc to the prior decoded snapshot before mutating
                        // so sole-owner flushes update in place without cloning.
                        self.base = Arc::default();
                        let decoded = Arc::make_mut(&mut cached.decoded);
                        for (key, value) in applied {
                            if let Some(value) = value {
                                decoded.insert(key, value);
                            } else {
                                decoded.remove(&key);
                            }
                        }
                        self.base = Arc::clone(&cached.decoded);
                        self.overlay.clear();
                        self.dirty.clear();
                        store_cached_pair(&self.path, cached.entries, cached.decoded)?;
                    } else {
                        self.base = Arc::clone(&cached.decoded);
                        self.overlay.clear();
                        self.dirty.clear();
                        restore_cached_pair(&self.path, cached);
                    }
                    return Ok(());
                }
            }
        }

        let existing = read_body(&self.path)?;
        let mut disk = read_with_legacy(
            &self.path,
            &self.source_lang,
            &self.target_lang,
            existing
                .as_ref()
                .map(|body| body.entries.clone())
                .unwrap_or_default(),
        )?;
        for (key, before) in &self.dirty {
            let current = disk.get(key);
            let change = match self.get_val(key) {
                Some(value) if current.is_none_or(|old| value.rank() >= rank(old)) => {
                    let next = value.to_value();
                    if current == Some(&next) {
                        continue;
                    }
                    Some(next)
                }
                None if current.is_some()
                    && current.cloned().map(CacheVal::from_value).as_ref() == before.as_ref() =>
                {
                    None
                }
                _ => continue,
            };
            if let Some(next) = change {
                disk.insert(key.clone(), next);
            } else {
                disk.shift_remove(key);
            }
        }
        if existing.as_ref().map_or(!disk.is_empty(), |body| {
            body.version < PAIR_VERSION || body.entries != disk
        }) {
            write_cache(
                &self.path,
                &disk,
                existing.as_ref(),
                Some(&mut self.displaced_backup),
            )?;
        } else if existing.as_ref().is_some_and(|body| body.needs_stamp) {
            write_stamp(&self.path, PAIR_VERSION, false)?;
        }
        retire_legacy(&self.path, &self.source_lang, &self.target_lang)?;
        let decoded = Arc::new(decode_cache(&disk));
        if file_revision(&self.path)?.is_some() {
            store_cached_pair(&self.path, Arc::new(disk), Arc::clone(&decoded))?;
        }
        self.base = decoded;
        self.overlay.clear();
        self.dirty.clear();
        Ok(())
    }
}

fn rank(value: &Value) -> u8 {
    if let Some(meta) = value.get("meta").and_then(Value::as_object) {
        if value.get("t").is_some_and(Value::is_string) {
            return meta_rank(meta);
        }
    }
    u8::from(value.is_string() || value.get("t").is_some_and(Value::is_string))
}

pub(crate) fn explicit_keep(meta: &Map<String, Value>) -> bool {
    meta.get("kept").and_then(Value::as_bool) == Some(true)
        && (meta.get("manual").and_then(Value::as_bool) == Some(true)
            || meta.get("pass").and_then(Value::as_str) == Some("manual"))
}

fn meta_rank(meta: &Map<String, Value>) -> u8 {
    let pass = meta.get("pass").and_then(Value::as_str);
    let reviewed = meta.get("reviewed") == Some(&Value::Bool(true))
        || meta.get("manual") == Some(&Value::Bool(true));
    precedence(pass, reviewed)
}

fn precedence(pass: Option<&str>, reviewed: bool) -> u8 {
    if reviewed || pass == Some("manual") {
        3
    } else if matches!(pass, Some("quality" | "improved")) {
        2
    } else {
        1
    }
}

fn read_with_legacy(
    path: &Path,
    source: &str,
    target: &str,
    mut disk: Map<String, Value>,
) -> Result<Map<String, Value>> {
    for legacy in legacy_paths(path, source, target) {
        if let Some(old) = read_distinct_legacy(path, &legacy)? {
            for (key, value) in old {
                if disk
                    .get(&key)
                    .is_none_or(|current| rank(&value) > rank(current))
                {
                    disk.insert(key, value);
                }
            }
        }
    }
    Ok(disk)
}

fn retire_legacy(path: &Path, source: &str, target: &str) -> Result<()> {
    for legacy in legacy_paths(path, source, target) {
        if read_distinct_legacy(path, &legacy)?.is_some() {
            retire(&legacy, "legacy-backup")?;
        }
        merge_seen(path, &legacy)?;
    }
    Ok(())
}

fn legacy_paths(path: &Path, source: &str, target: &str) -> Vec<PathBuf> {
    let mut paths = vec![path.with_file_name(lang::legacy_cache_file_name(source, target))];
    for filename in lang::historical_cache_file_names(source, target) {
        let old = path.with_file_name(filename);
        if !paths.contains(&old) {
            paths.push(old);
        }
    }
    paths
}

fn retire(path: &Path, suffix: &str) -> Result<()> {
    let backup = backup_path(path, suffix)?;
    fs::rename(path, &backup).with_context(|| {
        format!(
            "could not back up {} to {}",
            path.display(),
            backup.display()
        )
    })
}

fn sidecar(path: &Path) -> PathBuf {
    path.with_extension("games.txt")
}

/// The first line of a `games.txt` written by a versioned build. A file without it is
/// the older, unversioned list, read as version 1.
const SEEN_HEADER: &str = "#rpgmrt-games ";
const SEEN_VERSION: u64 = 1;

/// The list's names, after its version line (if any) is checked.
fn seen_body<'a>(text: &'a str, path: &Path) -> Result<&'a str> {
    let Some(rest) = text.strip_prefix(SEEN_HEADER) else {
        return Ok(text);
    };
    let (version, body) = rest.split_once('\n').unwrap_or((rest, ""));
    let version: u64 = version
        .trim()
        .parse()
        .with_context(|| format!("invalid version line in {}", path.display()))?;
    config::check_version(
        Some(&version.into()),
        &path.display().to_string(),
        SEEN_VERSION,
    )?;
    Ok(body)
}

fn read_seen(pair: &Path) -> Result<Option<String>> {
    read_seen_file(pair)?
        .map(|file| seen_body(&file, &sidecar(pair)).map(str::to_owned))
        .transpose()
}

fn read_seen_file(pair: &Path) -> Result<Option<String>> {
    pair_stamp(pair)?;
    let path = sidecar(pair);
    match fs::read_to_string(&path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("could not read {}", path.display())),
    }
}

fn merge_seen(pair: &Path, legacy: &Path) -> Result<()> {
    let path = sidecar(pair);
    let old_path = sidecar(legacy);
    if crate::platform::same_file(&path, &old_path)? {
        return Ok(());
    }
    if let Some(old) = read_seen(legacy)? {
        let active = read_seen(pair)?.unwrap_or_default();
        let names: std::collections::BTreeSet<_> = active
            .lines()
            .chain(old.lines())
            .filter(|line| !line.trim().is_empty())
            .collect();
        let contents = std::iter::once(format!("{SEEN_HEADER}{SEEN_VERSION}\n"))
            .chain(names.into_iter().map(|name| format!("{name}\n")))
            .collect::<String>();
        stamp_pair(pair, 1)?;
        config::atomic_write(&path, contents.as_bytes())?;
        retire(&old_path, "legacy-backup")?;
    }
    Ok(())
}

fn lock_pair(path: &Path) -> Result<File> {
    let lock_path = path.with_extension("json.lock");
    if let Some(dir) = lock_path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    }
    // Keep this inode across writes: the cache itself is atomically replaced.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("could not open cache lock {}", lock_path.display()))?;
    lock.lock()
        .with_context(|| format!("could not lock {}", lock_path.display()))?;
    Ok(lock)
}

struct Body {
    bytes: Vec<u8>,
    version: u64,
    entries: Map<String, Value>,
    needs_stamp: bool,
}

fn read_body(path: &Path) -> Result<Option<Body>> {
    let stamp = pair_stamp(path)?.unwrap_or_default();
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(e)
                .with_context(|| format!("could not read translation cache {}", path.display()))
        }
    };
    #[cfg(test)]
    note_body_parse(path);
    let mut entries: Map<String, Value> = serde_json::from_slice(&bytes)
        .with_context(|| format!("could not parse translation cache {}", path.display()))?;
    let version = config::check_version(
        entries.shift_remove(BODY_VERSION).as_ref(),
        &path.display().to_string(),
        PAIR_VERSION,
    )?;
    anyhow::ensure!(
        stamp.version <= version || stamp.migrating,
        "translation cache {} has a version {} stamp and a version {version} body",
        path.display(),
        stamp.version,
    );
    if version < PAIR_VERSION {
        for value in entries.values_mut() {
            normalize_v1(value);
        }
    }
    Ok(Some(Body {
        bytes,
        version,
        entries,
        needs_stamp: stamp.version != version || stamp.migrating,
    }))
}

fn read_distinct_legacy(path: &Path, legacy: &Path) -> Result<Option<Map<String, Value>>> {
    // A case alias may have a different canonical spelling under Wine.
    // Comparing identity prevents the backup rename from moving the live file.
    if crate::platform::same_file(path, legacy)? {
        return Ok(None);
    }
    Ok(read_body(legacy)?.map(|body| body.entries))
}

fn decode_cache(disk: &Map<String, Value>) -> HashMap<String, CacheVal> {
    disk.iter()
        .map(|(key, value)| (key.clone(), CacheVal::from_value_ref(value)))
        .collect()
}

fn normalize_v1(value: &mut Value) {
    if let Some(text) = value.as_str() {
        *value = serde_json::json!({"t": text, "meta": {}});
    }
    if let Some(object) = value
        .as_object_mut()
        .filter(|object| object.get("t").is_some_and(Value::is_string))
    {
        let slot = object
            .entry("meta")
            .or_insert_with(|| Value::Object(Map::new()));
        if !slot.is_object() {
            let original = std::mem::replace(slot, Value::Null);
            *slot = serde_json::json!({"legacy_meta": original});
        }
        let meta = slot.as_object_mut().expect("object metadata");
        let mut provenance = Provenance::from_meta(meta);
        provenance.reviewed |= provenance.pass == Pass::Manual;
        if !provenance.reviewed {
            if meta.get("pass").is_some_and(|pass| pass != "fast") {
                meta.insert("legacy_pass".into(), meta["pass"].clone());
            }
            if let Some(model) = meta.get("model").filter(|model| !model.is_null()) {
                meta.insert("legacy_model".into(), model.clone());
            }
            if let Some(time) = meta.get("time").filter(|time| !time.is_null()) {
                meta.insert("legacy_time".into(), time.clone());
            }
            provenance = Provenance {
                pass: Pass::Fast,
                model: None,
                time: None,
                ..provenance
            };
        }
        provenance.write_to(meta);
    }
}

fn write_v2_body(path: &Path, entries: &Map<String, Value>) -> Result<()> {
    #[cfg(test)]
    note_body_write(path);
    config::atomic_write(path, &serde_json::to_vec(&VersionedBody(entries))?)
        .with_context(|| format!("could not write translation cache {}", path.display()))
}

fn write_cache(
    path: &Path,
    data: &Map<String, Value>,
    old: Option<&Body>,
    archive: Option<&mut Option<DisplacedBackup>>,
) -> Result<()> {
    if let Some(old) = old {
        if old.version < PAIR_VERSION {
            backup_bytes(path, "v1-backup", &old.bytes)?;
        } else if let Some(archive) = archive {
            // Legacy aliases can displace a canonical answer even when the
            // caller made no edits. Archive what the write will replace.
            let displaced: Map<_, _> = old
                .entries
                .iter()
                .filter(|(key, value)| data.get(*key) != Some(*value))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            if !displaced.is_empty() {
                archive_displaced_entries(path, archive, displaced)?;
            }
        }
    }
    // An older executable must refuse the cache throughout the upgrade.
    // Only the v2 reader can resume a pending stamp with a v1 or v2 body.
    let upgrading = old.is_none_or(|old| old.needs_stamp || old.version < PAIR_VERSION);
    if upgrading {
        write_stamp(path, PAIR_VERSION, true)?;
    }
    write_v2_body(path, data)?;
    if upgrading {
        write_stamp(path, PAIR_VERSION, false)?;
    }
    Ok(())
}

struct DisplacedBackup {
    path: PathBuf,
    entries: Map<String, Value>,
}

/// Called under the pair lock before publishing any replacement entries.
fn archive_displaced_entries(
    pair: &Path,
    session: &mut Option<DisplacedBackup>,
    displaced: Map<String, Value>,
) -> Result<()> {
    let (path, mut earliest) = if let Some(backup) = session {
        let mut earliest = read_body(&backup.path)?
            .map(|body| body.entries)
            .unwrap_or_default();
        // Another run can prune this file while the session is still open.
        // Restore the earliest entries if this run needs to archive again.
        for (key, value) in &backup.entries {
            earliest.entry(key.clone()).or_insert_with(|| value.clone());
        }
        (backup.path.clone(), earliest)
    } else {
        (
            timestamped_backup_path(pair, DISPLACED_BACKUP_KIND)?,
            Map::new(),
        )
    };
    for (key, value) in displaced {
        earliest.entry(key).or_insert(value);
    }
    earliest.insert(BODY_VERSION.into(), PAIR_VERSION.into());
    write_backup(pair, &path, &serde_json::to_vec(&earliest)?)?;
    earliest.shift_remove(BODY_VERSION);
    *session = Some(DisplacedBackup {
        path: path.clone(),
        entries: earliest,
    });
    prune_displaced_backups(pair, &path)
}

fn prune_displaced_backups(pair: &Path, current: &Path) -> Result<()> {
    let dir = pair
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let prefix = pair.with_added_extension(format!("{DISPLACED_BACKUP_KIND}-"));
    let prefix = prefix
        .file_name()
        .expect("pair backup filename")
        .as_encoded_bytes();
    let mut backups = Vec::new();
    for file in
        fs::read_dir(dir).with_context(|| format!("could not list backups in {}", dir.display()))?
    {
        let file = file?;
        let name = file.file_name();
        let Some(suffix) = name
            .as_encoded_bytes()
            .strip_prefix(prefix)
            .and_then(|suffix| std::str::from_utf8(suffix).ok())
        else {
            continue;
        };
        let (timestamp, sequence) = suffix.split_once('-').unwrap_or((suffix, "0"));
        let (Ok(timestamp), Ok(sequence)) = (
            chrono::NaiveDateTime::parse_from_str(timestamp, BACKUP_TIMESTAMP_FORMAT),
            sequence.parse::<usize>(),
        ) else {
            continue;
        };
        if file.file_type()?.is_file() {
            // The backup we just published is newest even on filesystems
            // with coarse modification times or after a clock adjustment.
            let just_written = Some(name.as_os_str()) == current.file_name();
            backups.push((
                just_written,
                file.metadata()?.modified()?,
                timestamp,
                sequence,
                file.path(),
            ));
        }
    }
    backups.sort_unstable_by(|a, b| b.cmp(a));
    for (_, _, _, _, path) in backups.into_iter().skip(DISPLACED_BACKUP_LIMIT) {
        fs::remove_file(&path).with_context(|| {
            format!("could not prune displaced-entry backup {}", path.display())
        })?;
    }
    Ok(())
}

fn timestamped_backup_path(path: &Path, kind: &str) -> Result<PathBuf> {
    let timestamp = chrono::Utc::now().format(BACKUP_TIMESTAMP_FORMAT);
    backup_path(path, &format!("{kind}-{timestamp}"))
}

pub(crate) fn backup_bytes(path: &Path, suffix: &str, bytes: &[u8]) -> Result<()> {
    write_backup(path, &timestamped_backup_path(path, suffix)?, bytes)
}

fn write_backup(path: &Path, backup: &Path, bytes: &[u8]) -> Result<()> {
    config::atomic_write(backup, bytes).with_context(|| {
        format!(
            "could not back up {} to {}",
            path.display(),
            backup.display()
        )
    })
}

fn backup_path(path: &Path, suffix: &str) -> Result<PathBuf> {
    let base = path.with_added_extension(suffix);
    let mut backup = base.clone();
    for n in 1.. {
        match fs::symlink_metadata(&backup) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(backup),
            Err(e) => {
                return Err(e).with_context(|| format!("could not inspect {}", backup.display()))
            }
            Ok(_) => backup = base.with_extension(format!("{suffix}-{n}")),
        }
    }
    unreachable!()
}

struct LocalOverride {
    source: String,
    entry: CacheVal,
}

#[derive(Deserialize, Serialize)]
struct OverrideFile {
    version: u64,
    entries: BTreeMap<String, Override>,
}

/// Use typed path segments so an object key "0" and array index 0 cannot
/// collide. The source hash is checked independently to guard changed games.
pub fn location_key(file: &str, path: &[crate::extract::Seg], offset: Option<usize>) -> String {
    use crate::extract::Seg;
    let segments: Vec<_> = path
        .iter()
        .map(|seg| match seg {
            Seg::Idx(index) => Value::from(*index),
            Seg::Key(key) => Value::from(key.as_str()),
            Seg::Json => serde_json::json!(["json"]),
            Seg::Word(index) => serde_json::json!(["word", index]),
            Seg::CommentTag(index, tag) => serde_json::json!(["comment-tag", index, tag]),
        })
        .collect();
    text_key(&serde_json::json!([file, segments, offset]).to_string())
}

pub fn game_key(game: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let path = match game.canonicalize() {
        Ok(path) => path,
        // A managed working copy's marker already holds the canonical
        // original path, even while the original install is absent.
        Err(error)
            if error.kind() == std::io::ErrorKind::NotFound
                && game.is_absolute()
                && !game
                    .components()
                    .any(|part| matches!(part, std::path::Component::ParentDir)) =>
        {
            game.to_owned()
        }
        Err(error) => return Err(error.into()),
    };
    Ok(format!(
        "{:x}",
        Sha256::digest(path.as_os_str().as_encoded_bytes())
    ))
}

fn override_dir(pair: &Path) -> PathBuf {
    crate::game_store::cache_sidecar_dir(pair, "overrides")
}

fn overrides_path(pair: &Path, game: &Path) -> Result<PathBuf> {
    crate::game_store::cache_sidecar(&override_dir(pair), game)
}

pub(crate) fn game_overrides(
    game: &Path,
    source: &str,
    target: &str,
) -> Result<BTreeMap<String, Override>> {
    let pair = config::cache_dir().join(lang::cache_file_name(source, target));
    read_overrides(&overrides_path(&pair, game)?)
}

fn read_overrides(path: &Path) -> Result<BTreeMap<String, Override>> {
    let Some(object) = config::read_object(path)? else {
        return Ok(BTreeMap::new());
    };
    config::check_version(object.get("version"), &path.display().to_string(), 1)?;
    let file: OverrideFile = serde_json::from_value(Value::Object(object))
        .with_context(|| format!("could not parse overrides {}", path.display()))?;
    Ok(file.entries)
}

/// Compare both entries because the line can gain an override while open.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EditSnapshot {
    pub shared: Option<CacheVal>,
    pub local: Option<Override>,
}

impl EditSnapshot {
    pub fn entry(&self, source_hash: &str) -> Option<Entry> {
        if let Some(local) = self.local.as_ref().filter(|entry| {
            entry.source == source_hash
                && (!matches!(entry.entry.meta.pass, Pass::Quality | Pass::Improved)
                    || entry.entry.meta.reviewed
                    || self
                        .shared
                        .as_ref()
                        .is_none_or(|shared| shared.rank() <= entry.entry.meta.rank()))
        }) {
            return Some(local.entry.clone());
        }
        let (text, meta) = self.shared.as_ref()?.with_meta()?;
        Some(Entry::new(text, Provenance::from_meta(meta)))
    }

    pub fn replace(&mut self, hash: &str, local: bool, entry: Entry) {
        if local {
            self.local = Some(Override {
                source: hash.into(),
                entry,
            });
        } else {
            let mut value = entry.cache_value();
            if let (Some(CacheVal::Meta { meta: previous, .. }), CacheVal::Meta { meta, .. }) =
                (&self.shared, &mut value)
            {
                let mut extensions = previous.clone();
                for field in [
                    "pass", "model", "judge", "time", "reviewed", "partial", "kept",
                ] {
                    extensions.shift_remove(field);
                }
                extensions.extend(std::mem::take(meta));
                *meta = extensions;
            }
            self.shared = Some(value);
        }
    }
}

pub fn edit_update(
    game: &Path,
    pair: (&str, &str),
    keys: (&str, &str),
    before: &EditSnapshot,
    after: &EditSnapshot,
    local: bool,
) -> Result<()> {
    let (source, target) = pair;
    let path = config::cache_dir().join(lang::cache_file_name(source, target));
    edit_update_at(&path, game, pair, keys, before, after, local)
}

fn edit_update_at(
    path: &Path,
    game: &Path,
    pair: (&str, &str),
    keys: (&str, &str),
    before: &EditSnapshot,
    after: &EditSnapshot,
    local: bool,
) -> Result<()> {
    let (source, target) = pair;
    let (hash, location) = keys;
    let _lock = lock_pair(path)?;
    let existing = read_body(path)?;
    let mut disk = read_with_legacy(
        path,
        source,
        target,
        existing
            .as_ref()
            .map(|body| body.entries.clone())
            .unwrap_or_default(),
    )?;
    let override_path = overrides_path(path, game)?;
    let mut overrides = read_overrides(&override_path)?;
    let latest = EditSnapshot {
        shared: disk.get(hash).cloned().map(CacheVal::from_value),
        local: overrides.get(location).cloned(),
    };
    // An explicit edit can supersede the answer it started from. A later
    // review, import or translation requires reopening before trying again.
    anyhow::ensure!(
        &latest == before,
        "This line changed on disk. Reopen the editor to load the newer answer."
    );
    if local {
        anyhow::ensure!(
            latest
                .local
                .as_ref()
                .is_none_or(|entry| entry.source == hash),
            "The saved override belongs to an older source line."
        );
        if let Some(next) = &after.local {
            overrides.insert(location.into(), next.clone());
        } else {
            overrides.remove(location);
        }
        fs::create_dir_all(override_dir(path))?;
        if latest.local.is_some() {
            backup_bytes(&override_path, "before-edit", &fs::read(&override_path)?)?;
        }
        let next = OverrideFile {
            version: 1,
            entries: overrides,
        };
        config::atomic_write(&override_path, &serde_json::to_vec(&next)?)?;
    } else {
        if let Some(next) = &after.shared {
            disk.insert(hash.into(), next.to_value());
        } else {
            disk.shift_remove(hash);
        }
        write_cache(path, &disk, existing.as_ref(), Some(&mut None))?;
        retire_legacy(path, source, target)?;
        invalidate_cached_pair(path);
    }
    Ok(())
}

/// Stage both sets against their latest on-disk entries, holding the same
/// lock as Fast writes and pair clearing. Each atomic publication is safe
/// to retry, including when the other file was already published.
pub(crate) fn import_entries(
    game: &Path,
    source: &str,
    target: &str,
    entries: BTreeMap<String, Entry>,
    overrides: BTreeMap<String, Override>,
) -> Result<MergeCounts> {
    let path = config::cache_dir().join(lang::cache_file_name(source, target));
    let _lock = lock_pair(&path)?;
    let existing = read_body(&path)?;
    let mut disk = read_with_legacy(
        &path,
        source,
        target,
        existing
            .as_ref()
            .map(|body| body.entries.clone())
            .unwrap_or_default(),
    )?;
    let override_path = overrides_path(&path, game)?;
    let mut game_entries = read_overrides(&override_path)?;
    let mut counts = MergeCounts::default();
    let mut changed = false;
    for (key, entry) in entries {
        if let Some(old) = disk.get(&key) {
            if entry.meta.rank() <= rank(old) {
                counts.kept += 1;
                continue;
            }
            counts.replaced += 1;
        } else {
            counts.new += 1;
        }
        disk.insert(key, entry.cache_value().to_value());
        changed = true;
    }
    let mut local_counts = MergeCounts::default();
    for (key, value) in overrides {
        if let Some(local) = game_entries.get(&key) {
            // A changed line must not evict a previously saved override.
            if local.source != value.source || value.entry.meta.rank() <= local.entry.meta.rank() {
                local_counts.kept += 1;
                continue;
            }
            local_counts.replaced += 1;
        } else {
            local_counts.new += 1;
        }
        game_entries.insert(key, value);
    }
    let override_changed = local_counts.new + local_counts.replaced > 0;
    if let Some(body) = &existing {
        backup_bytes(&path, "before-import", &body.bytes)?;
    }
    if override_changed {
        fs::create_dir_all(override_dir(&path))?;
        match fs::read(&override_path) {
            Ok(bytes) => backup_bytes(&override_path, "before-import", &bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("could not read {}", override_path.display()))
            }
        }
    }
    if changed {
        // The full pre-import backup already preserves the previous body.
        write_cache(&path, &disk, existing.as_ref(), None)?;
        retire_legacy(&path, source, target)?;
        invalidate_cached_pair(&path);
    }
    if override_changed {
        let file = OverrideFile {
            version: 1,
            entries: game_entries,
        };
        config::atomic_write(&override_path, &serde_json::to_vec(&file)?)?;
    }
    counts.add(local_counts);
    Ok(counts)
}

/// A checked edit may replace only the location answer it actually saw.
pub(crate) struct SceneEdit {
    pub expected: Option<Entry>,
    pub value: Override,
}

impl TranslationCache {
    pub(crate) fn publish_scene(
        &mut self,
        game: &Path,
        edits: BTreeMap<String, SceneEdit>,
    ) -> Result<HashSet<String>> {
        if edits.is_empty() {
            return Ok(HashSet::new());
        }
        let _lock = lock_pair(&self.path)?;
        let stamp = pair_stamp(&self.path)?.unwrap_or_default();
        let has_legacy = has_distinct_legacy(&self.path, &self.source_lang, &self.target_lang)?;
        let disk = if !has_legacy && stamp.version == PAIR_VERSION && !stamp.migrating {
            file_revision(&self.path)?
                .and_then(|rev| lookup_cached_pair(&self.path, rev))
                .map(|cached| cached.entries)
        } else {
            None
        };
        let disk = match disk {
            Some(entries) => entries,
            None => {
                let entries = read_body(&self.path)?
                    .map(|body| body.entries)
                    .unwrap_or_default();
                Arc::new(read_with_legacy(
                    &self.path,
                    &self.source_lang,
                    &self.target_lang,
                    entries,
                )?)
            }
        };
        let path = overrides_path(&self.path, game)?;
        let mut locations = read_overrides(&path)?;
        let mut accepted = HashSet::new();
        let mut displaced = false;
        for (key, edit) in edits {
            let old = locations.get(&key);
            if old.is_some_and(|old| old.source != edit.value.source)
                || old.map(|old| &old.entry) != edit.expected.as_ref()
                || old.is_some_and(|old| {
                    old.entry.meta.reviewed || old.entry.meta.pass == Pass::Manual
                })
                || disk
                    .get(&edit.value.source)
                    .is_some_and(|entry| rank(entry) > edit.value.entry.meta.rank())
            {
                continue;
            }
            displaced |= old.is_some();
            accepted.insert(key.clone());
            locations.insert(key, edit.value);
        }
        if accepted.is_empty() {
            return Ok(accepted);
        }
        if displaced {
            backup_bytes(&path, "before-scene-translation", &fs::read(&path)?)?;
        }
        fs::create_dir_all(override_dir(&self.path))?;
        let file = OverrideFile {
            version: 1,
            entries: locations,
        };
        config::atomic_write(&path, &serde_json::to_vec(&file)?)?;
        for key in &accepted {
            let value = &file.entries[key];
            self.overrides.insert(
                key.clone(),
                LocalOverride {
                    source: value.source.clone(),
                    entry: value.entry.clone().cache_value(),
                },
            );
        }
        Ok(accepted)
    }
}

// ---------------------------------------------------------------------------
// What Auto fix has fixed, per game and per pair
// ---------------------------------------------------------------------------

/// The format of `cache/autofixed/<pair>/<game key>.json`.
const AUTOFIXED_VERSION: u64 = 1;

/// Per-game Auto fix totals for one pair, in the folder shape the pair's
/// per-game overrides already use.
///
/// Deliberately not a key inside the cache body: that maps a source-text hash
/// to a translation and is shared by every game holding the string, while this
/// count belongs to one game. Sitting beside the overrides is what lets
/// `Clear translations` retire it with the pair — a pair whose answers were just
/// deleted cannot go on claiming lines Auto fix fixed for it.
fn autofixed_dir(pair: &Path) -> PathBuf {
    crate::game_store::cache_sidecar_dir(pair, "autofixed")
}

fn autofixed_pair(dir: &Path, source_lang: &str, target_lang: &str) -> PathBuf {
    dir.join(lang::cache_file_name(source_lang, target_lang))
}

fn autofixed_path(pair: &Path, game: &Path) -> Result<PathBuf> {
    crate::game_store::cache_sidecar(&autofixed_dir(pair), game)
}

fn autofix_fixed_in(
    dir: &Path,
    source_lang: &str,
    target_lang: &str,
    game: &Path,
) -> Result<usize> {
    let path = autofixed_path(&autofixed_pair(dir, source_lang, target_lang), game)?;
    let Some(object) = config::read_object(&path)? else {
        return Ok(0);
    };
    config::check_version(
        object.get("version"),
        &path.display().to_string(),
        AUTOFIXED_VERSION,
    )?;
    Ok(object
        .get("fixed")
        .and_then(Value::as_u64)
        .unwrap_or_default() as usize)
}

/// Lines Auto fix has fixed for this game and pair since the pair was last
/// cleared. No file is the honest zero of a game that has never been played
/// with Auto fix on.
pub fn autofix_fixed(source_lang: &str, target_lang: &str, game: &Path) -> Result<usize> {
    autofix_fixed_in(&config::cache_dir(), source_lang, target_lang, game)
}

fn note_autofix_fixed_in(
    dir: &Path,
    source_lang: &str,
    target_lang: &str,
    game: &Path,
    added: usize,
) -> Result<usize> {
    let pair = autofixed_pair(dir, source_lang, target_lang);
    fs::create_dir_all(autofixed_dir(&pair))?;
    let path = autofixed_path(&pair, game)?;
    let _lock = config::lock_file(&path.with_extension("json.lock"))?;
    let total = autofix_fixed_in(dir, source_lang, target_lang, game)?.saturating_add(added);
    config::atomic_write(
        &path,
        &serde_json::to_vec(&serde_json::json!({
            "version": AUTOFIXED_VERSION,
            "fixed": total,
        }))?,
    )?;
    Ok(total)
}

/// Add one finished batch to a game's total and say what it now reads.
///
/// The lock is this file's own, never `cache/<pair>.json.lock`: that one is held
/// across a cache flush, and the game page reads this count while a Translate
/// can be flushing beside a live Auto fix session.
pub fn note_autofix_fixed(
    source_lang: &str,
    target_lang: &str,
    game: &Path,
    added: usize,
) -> Result<usize> {
    note_autofix_fixed_in(&config::cache_dir(), source_lang, target_lang, game, added)
}

// ---------------------------------------------------------------------------
// Clearing a pair, and knowing which games a pair covers
// ---------------------------------------------------------------------------

/// The games a pair has produced translations for, one folder name per line.
///
/// Deliberately a sidecar, never a key inside the cache: the cache is keyed by
/// SHA-256 of source text and must stay that way for cross-game reuse, and the
/// library list has to answer "has this game any translated content?" for thirty
/// folders without parsing a multi-megabyte hash map. Deleting it with the pair
/// is the point — a cleared cache claims no games.
fn seen_names(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|line| !line.is_empty())
}

#[cfg(test)]
fn note_game_in(dir: &Path, source: &str, target: &str, name: &str) -> Result<()> {
    write_started(dir, source, target, name, None)
}

fn write_started(
    dir: &Path,
    source: &str,
    target: &str,
    name: &str,
    identity: Option<&str>,
) -> Result<()> {
    let pair = dir.join(lang::cache_file_name(source, target));
    let _lock = lock_pair(&pair)?;
    let path = sidecar(&pair);
    let existing = read_seen_file(&pair)?;
    let mut names = existing.unwrap_or_else(|| format!("{SEEN_HEADER}{SEEN_VERSION}\n"));
    let records = seen_body(&names, &path)?;
    stamp_pair(&pair, 1)?;
    // Write both entries in one replacement. 2.0.1 treats the reserved
    // slash-prefixed entry as a name, which can never match a basename.
    let tagged = identity.map(|hash| format!("/{hash}/{name}"));
    let add_tag = tagged
        .as_ref()
        .is_some_and(|tag| !seen_names(records).any(|line| line == tag));
    let add_name = !seen_names(records).any(|line| line == name);
    if !add_tag && !add_name {
        return Ok(());
    }
    if !names.is_empty() && !names.ends_with('\n') {
        names.push('\n');
    }
    if let Some(tagged) = tagged.filter(|_| add_tag) {
        names.push_str(&tagged);
        names.push('\n');
    }
    if add_name {
        names.push_str(name);
        names.push('\n');
    }
    config::atomic_write(&path, names.as_bytes())
}

pub(crate) fn started_name(game: &Path) -> String {
    game.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .trim()
        .to_owned()
}

#[cfg(test)]
static NOTE_GAME_COUNTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, usize>>,
> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn note_game_count(game: &Path) -> usize {
    let key = fs::canonicalize(game).unwrap_or_else(|_| game.to_path_buf());
    NOTE_GAME_COUNTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .copied()
        .unwrap_or(0)
}

/// Record a game's path identity and the old basename used on downgrade.
pub fn note_game(source: &str, target: &str, game: &Path) -> Result<()> {
    #[cfg(test)]
    {
        let key = fs::canonicalize(game).unwrap_or_else(|_| game.to_path_buf());
        *NOTE_GAME_COUNTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(key)
            .or_default() += 1;
    }
    let name = started_name(game);
    anyhow::ensure!(
        !name.is_empty() && !name.contains(['\r', '\n']),
        "invalid game folder name"
    );
    write_started(
        &config::cache_dir(),
        source,
        target,
        &name,
        Some(&game_key(game)?),
    )
}

pub struct StartedGames {
    names: HashSet<String>,
    identities: HashSet<String>,
}

impl StartedGames {
    fn from_records(records: HashSet<String>) -> Self {
        let mut seen = Self {
            names: HashSet::new(),
            identities: HashSet::new(),
        };
        for record in records {
            if let Some((key, _)) = record
                .strip_prefix('/')
                .and_then(|row| row.split_once('/'))
                .filter(|(key, _)| {
                    key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
            {
                seen.identities.insert(key.to_owned());
            } else {
                seen.names.insert(record);
            }
        }
        seen
    }

    /// The name alone tells an only game of that name, also after it was moved.
    pub fn matches(&self, game: &Path, unique_name: bool) -> bool {
        if !self.identities.is_empty()
            && game_key(game).is_ok_and(|key| self.identities.contains(&key))
        {
            return true;
        }
        unique_name && self.names.contains(&started_name(game))
    }
}

pub fn games_seen(source: &str, target: &str) -> Result<StartedGames> {
    games_seen_in(&config::cache_dir(), source, target).map(StartedGames::from_records)
}

fn games_seen_in(dir: &Path, source_lang: &str, target_lang: &str) -> Result<HashSet<String>> {
    let pair = dir.join(lang::cache_file_name(source_lang, target_lang));
    let mut games = HashSet::new();
    for path in std::iter::once(pair.clone()).chain(legacy_paths(&pair, source_lang, target_lang)) {
        if let Some(text) = read_seen(&path)? {
            games.extend(seen_names(&text).map(str::to_owned));
        }
    }
    Ok(games)
}

/// Clear one game's translations for `(source_lang, target_lang)`: its lines
/// in the shared pair cache, its location overrides, its Auto fix tally, and
/// its started marker. Other games keep their entries and files, and every
/// modified file is backed up on the same filesystem first.
pub fn clear_game(
    game: &Path,
    source_lang: &str,
    target_lang: &str,
    hashes: &HashSet<String>,
) -> Result<usize> {
    anyhow::ensure!(
        lang::canonical_lang_key(source_lang) != "unknown",
        "source language not detected yet"
    );
    clear_game_in(&config::cache_dir(), game, source_lang, target_lang, hashes)
}

fn clear_game_in(
    dir: &Path,
    game: &Path,
    source_lang: &str,
    target_lang: &str,
    hashes: &HashSet<String>,
) -> Result<usize> {
    let path = dir.join(lang::cache_file_name(source_lang, target_lang));
    let _lock = lock_pair(&path)?;
    let key = game_key(game)?;
    let name = started_name(game);
    let prefix = format!("/{key}/");
    let mut removed_keys = HashSet::new();

    for pair in std::iter::once(path.clone()).chain(legacy_paths(&path, source_lang, target_lang)) {
        if let Some(body) = read_body(&pair)? {
            let matching: Vec<String> = body
                .entries
                .keys()
                .filter(|k| hashes.contains(*k))
                .cloned()
                .collect();
            if !matching.is_empty() {
                backup_bytes(&pair, "cleared", &body.bytes)?;
                let mut kept = body.entries.clone();
                for k in &matching {
                    kept.shift_remove(k);
                    removed_keys.insert(k.clone());
                }
                write_cache(&pair, &kept, Some(&body), None)?;
                invalidate_cached_pair(&pair);
            }
        }
        if let Some(text) = read_seen(&pair)? {
            let mut changed = false;
            let kept_lines: Vec<&str> = seen_names(&text)
                .filter(|line| {
                    let is_this_game = line.starts_with(&prefix) || *line == name;
                    if is_this_game {
                        changed = true;
                        false
                    } else {
                        true
                    }
                })
                .collect();
            if changed {
                let sidecar_path = sidecar(&pair);
                backup_bytes(&sidecar_path, "cleared", text.as_bytes())?;
                let mut out = kept_lines.join("\n");
                if !out.is_empty() {
                    out.push('\n');
                }
                config::atomic_write(&sidecar_path, out.as_bytes()).with_context(|| {
                    format!("could not update started games {}", sidecar_path.display())
                })?;
            }
        }
    }

    let mut override_count = 0;
    let override_file = override_dir(&path).join(format!("{key}.json"));
    if override_file.try_exists()? {
        override_count = read_overrides(&override_file)?.len();
        retire(&override_file, "cleared")?;
    }
    let autofixed_file = autofixed_dir(&path).join(format!("{key}.json"));
    if autofixed_file.try_exists()? {
        retire(&autofixed_file, "cleared")?;
    }
    Ok(removed_keys.len() + override_count)
}

/// Clear one active pair. Keep its old files as backups, and leave other pairs alone.
pub fn clear_pair(source_lang: &str, target_lang: &str) -> Result<usize> {
    anyhow::ensure!(
        lang::canonical_lang_key(source_lang) != "unknown",
        "source language not detected yet"
    );
    clear_pair_in(&config::cache_dir(), source_lang, target_lang)
}

fn clear_pair_in(dir: &Path, source_lang: &str, target_lang: &str) -> Result<usize> {
    let path = dir.join(lang::cache_file_name(source_lang, target_lang));
    let _lock = lock_pair(&path)?;
    let mut files = Vec::new();
    let mut stamps = Vec::new();
    let mut keys = HashSet::new();
    for pair in std::iter::once(path.clone()).chain(legacy_paths(&path, source_lang, target_lang)) {
        if let Some(body) = read_body(&pair)? {
            keys.extend(body.entries.into_iter().map(|(key, _)| key));
            files.push(pair.clone());
        }
        if read_seen(&pair)?.is_some() {
            files.push(sidecar(&pair));
        }
        if pair_stamp(&pair)?.is_some() {
            stamps.push(version_path(&pair));
        }
    }
    let overrides = override_dir(&path);
    let mut override_count = 0;
    if overrides.try_exists()? {
        for file in fs::read_dir(&overrides)? {
            let file = file?.path();
            if file.extension().is_some_and(|ext| ext == "json") {
                override_count += read_overrides(&file)?.len();
            }
        }
        files.push(overrides);
    }
    // The Auto fix totals are derived from the same pair's answers, so the
    // count goes with them.
    let autofixed = autofixed_dir(&path);
    if autofixed.try_exists()? {
        files.push(autofixed);
    }
    // If interrupted, any surviving body still has its stamp.
    files.extend(stamps);
    // Snapshot names before renaming. On a case-insensitive filesystem, old
    // and current names can refer to the same marker file.
    let mut distinct: Vec<PathBuf> = Vec::new();
    'files: for file in files {
        for previous in &distinct {
            if crate::platform::same_file(previous, &file)? {
                continue 'files;
            }
        }
        distinct.push(file);
    }
    for file in distinct {
        retire(&file, "cleared")?;
    }
    invalidate_cached_pair(&path);
    Ok(keys.len() + override_count)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The marker list is pair-scoped and survives a re-note without duplicating,
    /// because the library groups games on exactly this file.
    #[test]
    fn game_markers_are_pair_scoped_and_unique() {
        let dir = std::env::temp_dir().join(format!("rpgt-seen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        note_game_in(&dir, "Japanese", "English", "Sample Title C").unwrap();
        note_game_in(&dir, "Japanese", "English", "Sample Title C").unwrap();
        note_game_in(&dir, "Japanese", "English", "Sample Title I").unwrap();
        note_game_in(&dir, "Japanese", "Chinese", "Other Game").unwrap();
        let en = games_seen_in(&dir, "Japanese", "English").unwrap();
        assert_eq!(en.len(), 2);
        assert!(en.contains("Sample Title C") && en.contains("Sample Title I"));
        assert!(!en.contains("Other Game"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migration_keeps_exact_backup_and_legacy_order_and_metadata() {
        let pair = tmp_path("format-version", &lang::cache_file_name("ja", "en"));
        let dir = pair.parent().unwrap();
        fs::create_dir_all(dir).unwrap();
        let first = text_key("first");
        let second = text_key("second");
        let third = text_key("third");
        let legacy = format!(
            r#"{{
  "{second}":{{"t":"Second","extension":[4,3],"meta":{{"reviewed":true,"custom":17}}}},
  "{first}":"First",
  "{third}":{{"t":"Third","meta":{{"pass":"manual"}}}}
}}"#,
        );
        fs::write(&pair, &legacy).unwrap();
        fs::write(sidecar(&pair), "Old game").unwrap();
        let mut cache = TranslationCache::at(pair.clone(), "ja", "en").unwrap();
        assert_eq!(cache.get_with_meta("first").unwrap().0, "First");
        assert_eq!(cache.get_with_meta("third").unwrap().1["reviewed"], true);
        assert_eq!(fs::read_to_string(&pair).unwrap(), legacy);
        assert!(!version_path(&pair).exists());

        cache.flush().unwrap();
        assert_eq!(fs::read_to_string(sidecar(&pair)).unwrap(), "Old game");
        assert_eq!(
            fs::read_to_string(version_path(&pair)).unwrap(),
            r#"{"version":2}"#
        );
        let backup = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().contains(".v1-backup-"))
            .unwrap();
        assert_eq!(fs::read_to_string(backup).unwrap(), legacy);
        let after = read_body(&pair).unwrap().unwrap();
        assert_eq!(after.version, 2);
        assert_eq!(
            after.entries.keys().collect::<Vec<_>>(),
            [&second, &first, &third]
        );
        assert_eq!(
            after.entries[&first]["meta"],
            serde_json::json!({
                "pass": "fast", "model": null, "time": null, "reviewed": false
            })
        );
        assert_eq!(
            after.entries[&second]["extension"],
            serde_json::json!([4, 3])
        );
        assert_eq!(after.entries[&second]["meta"]["custom"], 17);
        assert_eq!(after.entries[&second]["meta"]["reviewed"], true);
        assert_eq!(after.entries[&third]["meta"]["pass"], "manual");
        assert_eq!(after.entries[&third]["meta"]["reviewed"], true);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn readers_wait_for_migration_and_can_recover_either_interrupted_stage() {
        use std::sync::{mpsc, Barrier};
        let pair = tmp_path("interrupted-migration", "pair.json");
        let dir = pair.parent().unwrap();
        let writer = lock_pair(&pair).unwrap();
        let old = serde_json::json!({text_key("first"): "First"}).to_string();
        fs::write(&pair, &old).unwrap();
        backup_bytes(&pair, "v1-backup", old.as_bytes()).unwrap();
        write_stamp(&pair, 2, true).unwrap();

        let barrier = Barrier::new(5);
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            for _ in 0..4 {
                let (tx, pair, barrier) = (tx.clone(), pair.clone(), &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    let cache = TranslationCache::at(pair, "ja", "en").unwrap();
                    tx.send(cache.get_with_meta("first").unwrap().0.to_owned())
                        .unwrap();
                });
            }
            barrier.wait();
            assert!(rx
                .recv_timeout(std::time::Duration::from_millis(50))
                .is_err());
            drop(writer); // interruption after publishing the pending stamp
            for _ in 0..4 {
                assert_eq!(rx.recv().unwrap(), "First");
            }
        });
        assert_eq!(fs::read_to_string(&pair).unwrap(), old);
        let mut cache = TranslationCache::at(pair.clone(), "ja", "en").unwrap();
        cache.flush().unwrap();
        let body = fs::read(&pair).unwrap();

        write_stamp(&pair, 2, true).unwrap(); // interruption after publishing v2 body
        let mut cache = TranslationCache::at(pair.clone(), "ja", "en").unwrap();
        assert_eq!(cache.get_with_meta("first").unwrap().0, "First");
        cache.flush().unwrap();
        assert_eq!(fs::read(&pair).unwrap(), body);
        assert_eq!(
            fs::read_to_string(version_path(&pair)).unwrap(),
            r#"{"version":2}"#
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn future_pair_versions_are_refused_before_loading_or_mutating_either_body() {
        let pair = tmp_path("future-version", &lang::cache_file_name("ja", "en"));
        let dir = pair.parent().unwrap();
        let mut cache = TranslationCache::at(pair.clone(), "ja", "en").unwrap();
        cache.put("first", "First");
        cache.flush().unwrap();
        let body = fs::read(&pair).unwrap();
        note_game_in(dir, "ja", "en", "Old game").unwrap();
        let stamp = version_path(&pair);
        let check_error = |e: anyhow::Error| {
            assert!(
                e.to_string().contains("version 3 (supports 1 through 2)"),
                "{e}"
            );
        };
        fs::write(&stamp, r#"{"version":3}"#).unwrap();
        check_error(
            TranslationCache::at(pair.clone(), "ja", "en")
                .err()
                .unwrap(),
        );
        check_error(games_seen_in(dir, "ja", "en").unwrap_err());
        check_error(note_game_in(dir, "ja", "en", "New game").unwrap_err());
        check_error(clear_pair_in(dir, "ja", "en").unwrap_err());
        cache.put("new", "New");
        check_error(cache.flush().unwrap_err());

        assert_eq!(fs::read_to_string(&stamp).unwrap(), r#"{"version":3}"#);
        assert_eq!(
            fs::read_to_string(sidecar(&pair)).unwrap(),
            "#rpgmrt-games 1\nOld game\n"
        );
        assert_eq!(fs::read(&pair).unwrap(), body);
        // A body published before its final stamp cannot be read as a downgrade.
        fs::write(&stamp, r#"{"version":2}"#).unwrap();
        let future = r#"{"$version":3,"unknownFormat":[]}"#;
        fs::write(&pair, future).unwrap();
        check_error(cache.flush().unwrap_err());
        assert_eq!(fs::read_to_string(&pair).unwrap(), future);
        fs::remove_dir_all(dir).unwrap();
    }

    fn tmp_path(name: &str, filename: &str) -> PathBuf {
        std::env::temp_dir()
            .join(format!("rpgt-test-{}-{name}", std::process::id()))
            .join(filename)
    }

    fn tmp_cache(name: &str) -> TranslationCache {
        TranslationCache::at(tmp_path(name, "pair.json"), "Japanese", "English").unwrap()
    }

    #[test]
    fn started_identity_keeps_the_downgrade_name_without_claiming_a_namesake() {
        let dir = crate::platform::tests::TestDir::new();
        let left = dir.0.join("left/Fixture");
        let right = dir.0.join("right/Fixture");
        fs::create_dir_all(&left).unwrap();
        fs::create_dir_all(&right).unwrap();
        note_game_in(&dir.0, "ja", "en", "Fixture").unwrap();
        let read = || StartedGames::from_records(games_seen_in(&dir.0, "ja", "en").unwrap());
        assert!(read().matches(&left, true));
        assert!(!read().matches(&left, false));
        assert!(!read().matches(&right, false));

        write_started(
            &dir.0,
            "ja",
            "en",
            "Fixture",
            Some(&game_key(&left).unwrap()),
        )
        .unwrap();
        assert!(read().matches(&left, false));
        assert!(!read().matches(&right, false));
        // A moved game keeps its status.
        assert!(read().matches(&right, true));
        // The old reader recognizes the original name and still sees v1.
        let records = games_seen_in(&dir.0, "ja", "en").unwrap();
        assert!(records.contains("Fixture"));
        assert_eq!(records.len(), 2);
        clear_pair_in(&dir.0, "ja", "en").unwrap();
        assert!(!read().matches(&left, true));
    }

    /// A game Translate was pressed on is started before any answer
    /// exists. The mark survives a restart (a fresh read) with no pair file at
    /// all, and Clear translations is what removes it.
    #[test]
    fn a_started_game_survives_a_reload_until_the_pair_is_cleared() {
        let dir = std::env::temp_dir().join(format!("rpgt-started-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        note_game_in(&dir, "Japanese", "English", "Sample Title S").unwrap();
        assert!(!dir.join(lang::cache_file_name("ja", "en")).exists());
        let seen = games_seen_in(&dir, "Japanese", "English").unwrap();
        assert!(seen.contains("Sample Title S"));
        assert_eq!(clear_pair_in(&dir, "Japanese", "English").unwrap(), 0);
        assert!(games_seen_in(&dir, "Japanese", "English")
            .unwrap()
            .is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `Clear cache` on the Game tab is the only operation in the tool allowed to
    /// remove cached work, so the file set it removes has to be exactly this
    /// pair's: the pair file, the legacy slug file that the loader would otherwise
    /// merge straight back in, the sidecar that claims games, and the pair's
    /// per-game folders — and nothing of any other pair's, because that file
    /// belongs to a different translation.
    #[test]
    fn clearing_a_pair_takes_its_files_and_no_elses() {
        let dir = std::env::temp_dir().join(format!("rpgt-clear-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let keep = lang::cache_file_name("Japanese", "Chinese");
        for (s, t, body) in [
            ("Japanese", "English", r#"{"k1":"One","k2":"Two"}"#),
            ("Japanese", "Chinese", r#"{"k9":"Mine"}"#),
        ] {
            std::fs::write(dir.join(lang::cache_file_name(s, t)), body).unwrap();
            note_game_in(&dir, s, t, "Sample Title C").unwrap();
        }
        // A key the old slug-named file also holds, so the count must not double
        // it, plus one it holds alone, which must be counted because it goes too.
        std::fs::write(
            dir.join(lang::legacy_cache_file_name("ja", "en")),
            r#"{"k2":"Two","k3":"Three"}"#,
        )
        .unwrap();

        let overrides = override_dir(&dir.join(lang::cache_file_name("ja", "en")));
        fs::create_dir_all(&overrides).unwrap();
        fs::write(
            overrides.join("example.json"),
            r#"{"version":1,"entries":{}}"#,
        )
        .unwrap();
        // The game page's "Auto fixed" tile reads this folder, so a cleared
        // pair must stop claiming the lines it counted.
        let autofixed = autofixed_dir(&dir.join(lang::cache_file_name("ja", "en")));
        fs::create_dir_all(&autofixed).unwrap();
        fs::write(autofixed.join("example.json"), r#"{"version":1,"fixed":7}"#).unwrap();

        assert_eq!(clear_pair_in(&dir, "ja", "en").unwrap(), 3);
        assert!(!overrides.exists());
        assert!(
            !autofixed.exists(),
            "the Auto fixed count outlived the pair it belongs to"
        );
        assert!(overrides
            .with_added_extension("cleared")
            .join("example.json")
            .is_file());
        assert!(!dir.join(lang::cache_file_name("ja", "en")).exists());
        assert!(
            !dir.join(lang::legacy_cache_file_name("ja", "en")).exists(),
            "a legacy file left behind comes back on the next run"
        );
        let cleared = dir.join(lang::cache_file_name("ja", "en"));
        assert!(!sidecar(&cleared).exists());
        assert!(!version_path(&cleared).exists());
        assert!(version_path(&cleared)
            .with_added_extension("cleared")
            .exists());
        assert_eq!(
            fs::read_to_string(dir.join("japanese_english.json.cleared")).unwrap(),
            r#"{"k1":"One","k2":"Two"}"#,
        );
        assert_eq!(
            fs::read_to_string(dir.join("ja_en.json.cleared")).unwrap(),
            r#"{"k2":"Two","k3":"Three"}"#,
        );
        // A cleared pair claims no games, and the other pair keeps everything.
        assert!(games_seen_in(&dir, "ja", "en").unwrap().is_empty());
        assert!(dir.join(&keep).exists());
        assert!(games_seen_in(&dir, "Japanese", "Chinese")
            .unwrap()
            .contains("Sample Title C"));
        // Clearing a pair that holds nothing is not an error — the GUI offers the
        // button whether or not there is a cache yet.
        assert_eq!(clear_pair_in(&dir, "Korean", "English").unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The game page's "Auto fixed" tile reads this per game and pair, so the
    /// count has to add up across batches, survive a restart, keep one game's
    /// lines out of another's and another pair's, and start over when the pair
    /// is cleared.
    #[test]
    fn autofix_totals_are_per_game_and_pair() {
        let dir = std::env::temp_dir().join(format!("rpgt-autofix-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let games: Vec<_> = ["Sample Title A", "Sample Title B"]
            .into_iter()
            .map(|name| {
                let game = dir.join(name);
                std::fs::create_dir_all(&game).unwrap();
                game
            })
            .collect();
        let [first, second] = games.as_slice() else {
            panic!("two fixture games")
        };

        assert_eq!(autofix_fixed_in(&dir, "ja", "en", first).unwrap(), 0);
        assert_eq!(
            note_autofix_fixed_in(&dir, "ja", "en", first, 4).unwrap(),
            4
        );
        assert_eq!(
            note_autofix_fixed_in(&dir, "ja", "en", first, 3).unwrap(),
            7
        );
        assert_eq!(autofix_fixed_in(&dir, "ja", "en", first).unwrap(), 7);
        assert_eq!(
            note_autofix_fixed_in(&dir, "ja", "en", second, 1).unwrap(),
            1
        );
        assert_eq!(
            autofix_fixed_in(&dir, "ja", "en", first).unwrap(),
            7,
            "another game's batch moved this game's tile"
        );
        assert_eq!(
            note_autofix_fixed_in(&dir, "ja", "fr", first, 2).unwrap(),
            2
        );

        assert_eq!(clear_pair_in(&dir, "ja", "en").unwrap(), 0);
        assert_eq!(
            autofix_fixed_in(&dir, "ja", "en", first).unwrap(),
            0,
            "a cleared pair still claims Auto fix lines"
        );
        assert_eq!(
            autofix_fixed_in(&dir, "ja", "fr", first).unwrap(),
            2,
            "clearing one pair reset another pair's count"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_flush_reload_roundtrip() {
        let mut c = tmp_cache("roundtrip");
        let _ = std::fs::remove_file(&c.path);
        c.put("こんにちは", "Hello");
        let mut meta = Map::new();
        meta.insert("model".into(), Value::String("test".into()));
        c.put_with_meta("こんにちは、村人", "Hello, villager", meta);
        c.flush().unwrap();
        let c2 = TranslationCache::at(c.path.clone(), "Japanese", "English").unwrap();
        assert_eq!(c2.get("こんにちは"), Some("Hello"));
        let (t, m) = c2.get_with_meta("こんにちは、村人").unwrap();
        assert_eq!(t, "Hello, villager");
        assert_eq!(m["model"], Value::String("test".into()));
        let _ = std::fs::remove_dir_all(c.path.parent().unwrap());
    }

    #[test]
    fn drop_removes() {
        let mut c = tmp_cache("drop");
        let _ = std::fs::remove_file(&c.path);
        c.put("あ", "A");
        assert!(c.drop("あ"));
        assert!(!c.drop("あ"));
        assert_eq!(c.get("あ"), None);
        let _ = std::fs::remove_dir_all(c.path.parent().unwrap());
    }

    #[test]
    fn shared_entry_shapes_parse() {
        // The shared format accepts both shapes.
        let dir = std::env::temp_dir().join(format!("rpgt-shapes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.json");
        std::fs::write(
            &path,
            r#"{"aa": "plain", "bb": {"t": "meta", "meta": {"a": 1}}}"#,
        )
        .unwrap();
        let c = TranslationCache::at(path.clone(), "ja", "en").unwrap();
        let k_plain = text_key("aa");
        let _ = k_plain;
        // keys are sha256 of the source, so verify via the raw map instead
        assert_eq!(c.base.len(), 2);
        assert!(matches!(
            c.base.values().find(|v| v.as_str() == Some("plain")),
            Some(CacheVal::Meta { .. })
        ));
        assert!(matches!(
            c.base.values().find(|v| v.as_str() == Some("meta")),
            Some(CacheVal::Meta { .. })
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_writers_merge_only_their_edits() {
        let mut first = tmp_cache("stale-writers");
        first.put("delete me", "old");
        first.flush().unwrap();
        let mut second = TranslationCache::at(first.path.clone(), "Japanese", "English").unwrap();
        first.put("first", "from first");
        first.drop("delete me");
        first.flush().unwrap();
        second.put("second", "from second");
        second.flush().unwrap();
        assert_eq!(second.get_with_meta("first").unwrap().0, "from first");
        assert_eq!(second.get_with_meta("second").unwrap().0, "from second");
        assert!(second.get_with_meta("delete me").is_none());
        fs::remove_dir_all(first.path.parent().unwrap()).unwrap();
    }

    #[test]
    fn staged_updates_keep_a_backup_and_stale_deletions_leave_new_reviews() {
        let mut cache = tmp_cache("staged-updates");
        let key = text_key("source");
        cache.put("source", "Before");
        cache.flush().unwrap();

        let mut stale = TranslationCache::at(cache.path.clone(), "ja", "en").unwrap();
        stale.drop("source");
        cache.put_entry(
            "source",
            Entry::new("Human review", Provenance::new(Pass::Manual, None, true)),
        );
        cache.flush().unwrap();
        stale.flush().unwrap();
        assert_eq!(stale.get_with_meta("source").unwrap().0, "Human review");

        let dir = cache.path.parent().unwrap().to_path_buf();
        let backup = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().contains(".before-update-"))
            .unwrap();
        assert_eq!(
            read_body(&backup).unwrap().unwrap().entries[&key]["t"],
            "Before"
        );

        cache.put_entry(
            "source",
            Entry::new("New review", Provenance::new(Pass::Manual, None, true)),
        );
        cache.drop("source");
        cache.flush().unwrap();
        assert!(cache.get_with_meta("source").is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repeated_flushes_archive_one_session_with_the_earliest_values() {
        let mut seed = tmp_cache("one-backup-per-session");
        for index in 0..24 {
            seed.put(&format!("source {index}"), &format!("Original {index}"));
        }
        seed.flush().unwrap();
        let before = read_body(&seed.path).unwrap().unwrap().entries;

        let mut run = TranslationCache::at(seed.path.clone(), "ja", "en").unwrap();
        for index in 0..24 {
            run.put(&format!("source {index}"), &format!("Translated {index}"));
            run.put("source 0", &format!("First line, revision {index}"));
            run.flush().unwrap();
        }

        let dir = seed.path.parent().unwrap();
        let backups: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|entry| entry.to_string_lossy().contains("pair.json.before-update-"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(read_body(&backups[0]).unwrap().unwrap().entries, before);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn retention_prunes_only_excess_displaced_backups_for_the_same_pair() {
        let mut seed = tmp_cache("displaced-backup-retention");
        seed.put("source", "Run 0");
        seed.flush().unwrap();
        let other_backups = [
            "pair.json.v1-backup-20260101T000000.000000000Z",
            "pair.json.before-import-20260101T000000.000000000Z",
            "pair.json.cleared",
            "different.json.before-update-20260101T000000.000000000Z",
            "pair.json.before-update-not-an-archive",
        ];
        let dir = seed.path.parent().unwrap();
        for file in other_backups {
            fs::write(dir.join(file), "keep these bytes").unwrap();
        }

        let backups = || {
            fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|entry| {
                    let name = entry.file_name().unwrap().to_string_lossy();
                    name.starts_with("pair.json.before-update-")
                        && !other_backups.contains(&name.as_ref())
                })
                .collect::<Vec<_>>()
        };
        let mut first = TranslationCache::at(seed.path.clone(), "ja", "en").unwrap();
        first.put("source", "Run 1");
        first.flush().unwrap();
        let first_backup = backups().pop().unwrap();

        for index in 2..=25 {
            let mut run = TranslationCache::at(seed.path.clone(), "ja", "en").unwrap();
            run.put("source", &format!("Run {index}"));
            run.flush().unwrap();
        }

        let saved: HashSet<_> = backups()
            .into_iter()
            .map(|path| {
                read_body(&path).unwrap().unwrap().entries[&text_key("source")]["t"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        assert_eq!(
            saved,
            (5..25)
                .map(|index| format!("Run {index}"))
                .collect::<HashSet<_>>()
        );

        assert!(!first_backup.exists());
        first.put("source", "Run 1, resumed");
        first.flush().unwrap();
        assert_eq!(backups().len(), 20);
        assert_eq!(
            read_body(&first_backup).unwrap().unwrap().entries[&text_key("source")]["t"],
            "Run 0"
        );
        for file in other_backups {
            assert_eq!(
                fs::read_to_string(dir.join(file)).unwrap(),
                "keep these bytes"
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupt_cache_during_run_is_not_replaced() {
        let mut cache = tmp_cache("corrupt-on-flush");
        fs::write(&cache.path, "{invalid").unwrap();
        cache.put("source", "target");
        let error = cache.flush().unwrap_err().to_string();
        assert!(
            error.contains("could not parse translation cache"),
            "{error}"
        );
        assert_eq!(fs::read(&cache.path).unwrap(), b"{invalid");
        fs::remove_dir_all(cache.path.parent().unwrap()).unwrap();
    }

    #[test]
    fn legacy_merge_is_saved_once_and_the_original_is_backed_up() {
        let dir = std::env::temp_dir().join(format!("rpgt-legacy-cache-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(lang::cache_file_name("ja", "en"));
        let legacy = dir.join(lang::legacy_cache_file_name("ja", "en"));
        let body = serde_json::json!({text_key("legacy entry"): "from legacy"}).to_string();
        fs::write(&legacy, &body).unwrap();
        let mut cache = TranslationCache::at(path.clone(), "ja", "en").unwrap();
        assert_eq!(
            cache.get_with_meta("legacy entry").unwrap().0,
            "from legacy"
        );
        assert!(!path.exists());
        assert!(legacy.exists());
        cache.flush().unwrap();
        assert!(path.exists());
        assert!(!legacy.exists());
        assert_eq!(
            fs::read_to_string(legacy.with_extension("json.legacy-backup")).unwrap(),
            body
        );
        assert!(cache.drop("legacy entry"));
        cache.flush().unwrap();
        let cache = TranslationCache::at(path, "ja", "en").unwrap();
        assert!(cache.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
    #[cfg(windows)]
    #[test]
    fn a_case_alias_never_retires_the_active_cache_or_game_list() {
        let dir = crate::platform::tests::TestDir::new();
        let path = dir.0.join(lang::cache_file_name("Japanese", "English"));
        let alias = dir
            .0
            .join(lang::legacy_cache_file_name("Japanese", "English"));
        assert_ne!(path, alias);
        let data = serde_json::json!({text_key("fixture"): "answer"}).to_string();
        fs::write(&path, &data).unwrap();
        fs::write(sidecar(&path), "Fixture\n").unwrap();
        let mut cache = TranslationCache::at(path.clone(), "Japanese", "English").unwrap();
        assert_eq!(cache.get_with_meta("fixture").unwrap().0, "answer");
        cache.flush().unwrap(); // Publish v2 and retire only distinct legacy paths.
        let active = fs::read_to_string(&path).unwrap();
        assert_eq!(read_body(&path).unwrap().unwrap().version, PAIR_VERSION);
        let reread = TranslationCache::at(path.clone(), "Japanese", "English").unwrap();
        assert_eq!(reread.get_with_meta("fixture").unwrap().0, "answer");
        assert_eq!(fs::read_to_string(sidecar(&path)).unwrap(), "Fixture\n");
        assert!(!alias.with_added_extension("legacy-backup").exists());
        assert_eq!(clear_pair_in(&dir.0, "Japanese", "English").unwrap(), 1);
        assert_eq!(
            fs::read_to_string(path.with_added_extension("cleared")).unwrap(),
            active
        );
        assert_eq!(
            fs::read_to_string(sidecar(&path).with_added_extension("cleared")).unwrap(),
            "Fixture\n"
        );
    }

    #[test]
    fn changed_language_aliases_merge_once_with_original_backups() {
        let dir = std::env::temp_dir().join(format!("rpgt-alias-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("portuguese_indonesian.json");
        let old = dir.join("portugusbrasil-77fed9a224_bahasaindonesia.json");
        let key = text_key("source");
        let existing = text_key("current");
        let old_data =
            serde_json::json!({key.clone(): "kept", existing.clone(): "stale"}).to_string();
        fs::write(&old, &old_data).unwrap();
        fs::write(
            &path,
            serde_json::json!({existing: "current answer"}).to_string(),
        )
        .unwrap();
        fs::write(sidecar(&old), "Hidden tower\n").unwrap();
        let mut migrated = TranslationCache::at(path.clone(), "Portuguese", "Indonesian").unwrap();
        assert_eq!(migrated.get_with_meta("source").unwrap().0, "kept");
        assert_eq!(
            migrated.get_with_meta("current").unwrap().0,
            "current answer"
        );
        assert!(old.exists());
        migrated.flush().unwrap();
        assert!(!old.exists());
        assert_eq!(
            fs::read_to_string(old.with_added_extension("legacy-backup")).unwrap(),
            old_data
        );
        assert_eq!(
            fs::read_to_string(sidecar(&path)).unwrap(),
            "#rpgmrt-games 1\nHidden tower\n"
        );
        migrated.drop("source");
        migrated.flush().unwrap();
        assert!(TranslationCache::at(path, "português", "Bahasa Indonesia")
            .unwrap()
            .get_with_meta("source")
            .is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_alias_merge_backs_up_the_displaced_canonical_answer() {
        let dir = crate::platform::tests::TestDir::new();
        let path = dir.0.join(lang::cache_file_name("ja", "en"));
        let mut current = TranslationCache::at(path.clone(), "ja", "en").unwrap();
        current.put("source", "Canonical answer");
        current.flush().unwrap();

        let legacy_path = dir.0.join(lang::legacy_cache_file_name("ja", "en"));
        fs::write(
            &legacy_path,
            serde_json::json!({text_key("source"): {
                "t": "Reviewed legacy answer", "meta": {"reviewed": true}
            }})
            .to_string(),
        )
        .unwrap();

        current.flush().unwrap();
        assert_eq!(current.get("source"), Some("Reviewed legacy answer"));
        assert!(legacy_path.with_added_extension("legacy-backup").exists());
        let backup = fs::read_dir(&dir.0)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().contains(".before-update-"))
            .expect("the displaced canonical answer was archived");
        assert_eq!(
            read_body(&backup).unwrap().unwrap().entries[&text_key("source")]["t"],
            "Canonical answer"
        );
    }

    #[test]
    fn written_precedence_checks_both_current_snapshot_and_concurrent_changes() {
        let mut fast = tmp_cache("precedence");
        let mut quality = TranslationCache::at(fast.path.clone(), "ja", "en").unwrap();
        fast.put("source", "First Fast");
        quality.put_entry(
            "source",
            Entry::new(
                "Quality",
                Provenance::new(Pass::Improved, Some("model-id"), false),
            ),
        );
        quality.flush().unwrap();
        fast.flush().unwrap();
        assert_eq!(fast.get_with_meta("source").unwrap().0, "Quality");
        fast.put("source", "Second Fast");
        assert_eq!(fast.get_with_meta("source").unwrap().0, "Quality");

        fast.put_entry(
            "source",
            Entry::new("Reviewed", Provenance::new(Pass::Manual, None, true)),
        );
        fast.flush().unwrap();
        quality.put_entry(
            "source",
            Entry::new("New Quality", Provenance::new(Pass::Improved, None, false)),
        );
        quality.flush().unwrap();
        assert_eq!(quality.get_with_meta("source").unwrap().0, "Reviewed");
        fs::remove_dir_all(fast.path.parent().unwrap()).unwrap();
    }

    #[test]
    fn editor_save_and_undo_respect_running_translate_and_newer_reviews() {
        let mut translator = tmp_cache("editor-transaction");
        let path = translator.path.clone();
        let game = path.parent().unwrap();
        let pair = ("Japanese", "English");
        let key = text_key("source");
        let keys = (key.as_str(), "here");
        translator.put("source", "Staged Fast answer");

        let empty = EditSnapshot::default();
        let mut manual = empty.clone();
        manual.replace(
            &key,
            false,
            Entry::new("Manual draft", Provenance::new(Pass::Manual, None, false)),
        );
        edit_update_at(&path, game, pair, keys, &empty, &manual, false).unwrap();
        translator.flush().unwrap();
        let entry = translator.entry(&key).unwrap();
        assert_eq!(entry.t, "Manual draft");
        assert!(!entry.meta.reviewed);
        assert_eq!(entry.meta.pass, Pass::Manual);

        let mut review = manual.clone();
        review.replace(
            &key,
            false,
            Entry::new("Human review", Provenance::new(Pass::Manual, None, true)),
        );
        edit_update_at(&path, game, pair, keys, &manual, &review, false).unwrap();
        assert!(edit_update_at(&path, game, pair, keys, &manual, &empty, false).is_err());
        assert!(edit_update_at(&path, game, pair, keys, &manual, &manual, false).is_err());

        edit_update_at(&path, game, pair, keys, &review, &manual, false).unwrap();
        edit_update_at(&path, game, pair, keys, &manual, &empty, false).unwrap();
        assert!(TranslationCache::at(path.clone(), pair.0, pair.1)
            .unwrap()
            .entry(&key)
            .is_none());
        fs::remove_dir_all(game).unwrap();
    }

    #[test]
    fn stale_translation_cannot_overwrite_a_review_committed_during_the_run() {
        let mut stale = tmp_cache("stale-review");
        let mut reviewer = TranslationCache::at(stale.path.clone(), "Japanese", "English").unwrap();
        let mut meta = Map::new();
        meta.insert("reviewed".into(), Value::Bool(true));
        reviewer.put_with_meta("source", "human edit", meta);
        reviewer.flush().unwrap();
        stale.put("source", "model answer");
        stale.flush().unwrap();
        let (text, meta) = stale.get_with_meta("source").unwrap();
        assert_eq!(text, "human edit");
        assert_eq!(meta["reviewed"], true);
        fs::remove_dir_all(stale.path.parent().unwrap()).unwrap();
    }

    /// `games.txt` carries a version line. The older unversioned
    /// list still reads and gains names, a new list starts with the line,
    /// and a newer version is refused.
    #[test]
    fn games_list_reads_the_unversioned_shape_and_refuses_a_future_version() {
        let dir = crate::platform::tests::TestDir::new();
        let pair = dir.0.join(lang::cache_file_name("ja", "en"));
        fs::write(sidecar(&pair), "Old game").unwrap();
        note_game_in(&dir.0, "ja", "en", "New game").unwrap();
        assert_eq!(
            fs::read_to_string(sidecar(&pair)).unwrap(),
            "Old game\nNew game\n"
        );
        let seen = games_seen_in(&dir.0, "ja", "en").unwrap();
        assert!(seen.contains("Old game") && seen.contains("New game") && seen.len() == 2);

        let other = dir.0.join(lang::cache_file_name("ko", "en"));
        note_game_in(&dir.0, "ko", "en", "Fresh game").unwrap();
        note_game_in(&dir.0, "ko", "en", "Fresh game").unwrap();
        assert_eq!(
            fs::read_to_string(sidecar(&other)).unwrap(),
            "#rpgmrt-games 1\nFresh game\n"
        );
        assert_eq!(
            games_seen_in(&dir.0, "ko", "en").unwrap(),
            HashSet::from(["Fresh game".to_owned()])
        );

        fs::write(sidecar(&other), "#rpgmrt-games 2\nFresh game\n").unwrap();
        let error = games_seen_in(&dir.0, "ko", "en").unwrap_err().to_string();
        assert!(error.contains("version 2"), "{error}");
        assert!(note_game_in(&dir.0, "ko", "en", "Another").is_err());
    }

    #[test]
    fn clear_game_removes_only_that_games_entries_and_keeps_other_games_and_backups() {
        let dir = crate::platform::tests::TestDir::new();
        let game_a = dir.0.join("GameA");
        let game_b = dir.0.join("GameB");
        fs::create_dir_all(&game_a).unwrap();
        fs::create_dir_all(&game_b).unwrap();

        let pair = dir.0.join(lang::cache_file_name("Japanese", "English"));
        let mut cache = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
        cache.put("ゲームAの台詞", "Line from game A");
        cache.put("ゲームBの台詞", "Line from game B");
        cache.flush().unwrap();

        let key_a = game_key(&game_a).unwrap();
        let key_b = game_key(&game_b).unwrap();
        write_started(&dir.0, "Japanese", "English", "GameA", Some(&key_a)).unwrap();
        write_started(&dir.0, "Japanese", "English", "GameB", Some(&key_b)).unwrap();

        let ov_dir = override_dir(&pair);
        fs::create_dir_all(&ov_dir).unwrap();
        let ov_a = ov_dir.join(format!("{key_a}.json"));
        let ov_b = ov_dir.join(format!("{key_b}.json"));
        let sample_ov = serde_json::json!({
            "version": 1,
            "entries": {
                "loc1": { "source": crate::rpgmaker::text_key("ゲームAの台詞"), "entry": { "t": "Override A", "meta": { "pass": "manual", "reviewed": true } } }
            }
        });
        fs::write(&ov_a, serde_json::to_vec(&sample_ov).unwrap()).unwrap();
        fs::write(&ov_b, serde_json::to_vec(&sample_ov).unwrap()).unwrap();

        let hashes_a = HashSet::from([crate::rpgmaker::text_key("ゲームAの台詞")]);
        let cleared = clear_game_in(&dir.0, &game_a, "Japanese", "English", &hashes_a).unwrap();
        assert_eq!(cleared, 2); // 1 shared line + 1 override

        // Game A's shared line and override are gone; Game B's remain intact.
        let reloaded = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
        assert_eq!(reloaded.get("ゲームAの台詞"), None);
        assert_eq!(reloaded.get("ゲームBの台詞"), Some("Line from game B"));
        assert!(!ov_a.exists());
        assert!(ov_b.exists());

        // Started list keeps Game B and drops Game A.
        let seen =
            StartedGames::from_records(games_seen_in(&dir.0, "Japanese", "English").unwrap());
        assert!(!seen.matches(&game_a, true));
        assert!(seen.matches(&game_b, true));

        // Backups were created on disk for the pair cache and Game A's override.
        let has_cache_backup = fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().contains(".cleared-"));
        assert!(has_cache_backup, "pair cache backup must be kept");
    }

    #[test]
    fn unchanged_flush_and_reload_do_not_reparse_pair_file() {
        let dir = crate::platform::tests::TestDir::new();
        let pair = dir.0.join("japanese_english.json");
        let seed = serde_json::json!({
            "$version": 2,
            text_key("seed"): {
                "t": "Seeded",
                "meta": {"pass": "fast", "model": null, "time": null, "reviewed": false}
            }
        });
        fs::write(&pair, serde_json::to_vec(&seed).unwrap()).unwrap();
        write_stamp(&pair, PAIR_VERSION, false).unwrap();

        assert_eq!(body_parse_count(&pair), 0);
        let mut cache = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
        assert_eq!(body_parse_count(&pair), 1);

        for i in 0..3 {
            cache.put(&format!("line-{i}"), &format!("Line {i}"));
            cache.flush().unwrap();
        }
        assert_eq!(
            body_parse_count(&pair),
            1,
            "sequential flushes on an unchanged file must not re-parse it"
        );

        let reloaded = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
        assert_eq!(
            body_parse_count(&pair),
            1,
            "reloading an unchanged file must reuse the in-memory copy"
        );
        assert_eq!(reloaded.get("seed"), Some("Seeded"));
        for i in 0..3 {
            assert_eq!(
                reloaded.get(&format!("line-{i}")),
                Some(format!("Line {i}").as_str())
            );
        }
    }

    #[test]
    fn concurrent_writer_and_external_process_entries_are_preserved_across_flushes() {
        let dir = crate::platform::tests::TestDir::new();
        let pair = dir.0.join("japanese_english.json");

        let mut first = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
        first.put("from-first-1", "First 1");
        first.flush().unwrap();

        // Same-process second writer flushes between two flushes of `first`.
        let mut second = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
        second.put("from-second", "Second");
        second.flush().unwrap();

        first.put("from-first-2", "First 2");
        first.flush().unwrap();

        // Simulated external process atomically replaces the file (bypassing PAIR_STORE).
        let parses_before_external = body_parse_count(&pair);
        let mut raw: Map<String, Value> =
            serde_json::from_slice(&fs::read(&pair).unwrap()).unwrap();
        raw.insert(
            text_key("from-external"),
            serde_json::json!({
                "t": "External",
                "meta": {"pass": "fast", "model": null, "time": null, "reviewed": false}
            }),
        );
        config::atomic_write(&pair, &serde_json::to_vec(&raw).unwrap()).unwrap();

        first.put("from-first-3", "First 3");
        first.flush().unwrap();
        assert_eq!(
            body_parse_count(&pair),
            parses_before_external + 1,
            "an external atomic replacement must trigger a re-read and merge"
        );

        // Verify directly on disk that every writer's entry survived.
        let on_disk: Map<String, Value> =
            serde_json::from_slice(&fs::read(&pair).unwrap()).unwrap();
        assert_eq!(on_disk[&text_key("from-first-1")]["t"], "First 1");
        assert_eq!(on_disk[&text_key("from-second")]["t"], "Second");
        assert_eq!(on_disk[&text_key("from-first-2")]["t"], "First 2");
        assert_eq!(on_disk[&text_key("from-external")]["t"], "External");
        assert_eq!(on_disk[&text_key("from-first-3")]["t"], "First 3");
    }

    #[test]
    fn each_flushed_line_reaches_disk_immediately() {
        let dir = crate::platform::tests::TestDir::new();
        let pair = dir.0.join("japanese_english.json");
        let mut cache = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();

        for i in 0..4 {
            let source = format!("crash-safe-line-{i}");
            let translated = format!("Crash safe {i}");
            cache.put(&source, &translated);
            cache.flush().unwrap();

            // Simulate reading raw disk state after an immediate crash.
            let on_disk: Map<String, Value> =
                serde_json::from_slice(&fs::read(&pair).unwrap()).unwrap();
            assert_eq!(on_disk[BODY_VERSION], Value::from(PAIR_VERSION));
            for j in 0..=i {
                let key = text_key(&format!("crash-safe-line-{j}"));
                assert_eq!(
                    on_disk
                        .get(&key)
                        .and_then(|v| v.get("t"))
                        .and_then(Value::as_str),
                    Some(format!("Crash safe {j}").as_str()),
                    "line {j} must already be on disk immediately after flush {i}"
                );
            }
        }
    }
}
