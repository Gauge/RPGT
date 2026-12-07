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
            Value::Object(mut o) => {
                let is_standard_meta = o.len() == 2 && {
                    let mut it = o.iter();
                    matches!(
                        (it.next(), it.next()),
                        (Some((k0, Value::String(_))), Some((k1, Value::Object(_))))
                            if k0 == "t" && k1 == "meta"
                    )
                };
                if is_standard_meta {
                    let Some(Value::String(t)) = o.shift_remove("t") else {
                        unreachable!()
                    };
                    let Some(Value::Object(meta)) = o.shift_remove("meta") else {
                        unreachable!()
                    };
                    CacheVal::Meta { t, meta }
                } else {
                    CacheVal::Raw(Value::Object(o))
                }
            }
            other => CacheVal::Raw(other),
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
            Self::Raw(Value::Object(o)) => o.get("t").and_then(Value::as_str).map(|t| {
                let meta = o
                    .get("meta")
                    .and_then(Value::as_object)
                    .unwrap_or_else(|| empty_meta());
                (t, meta)
            }),
            Self::Raw(_) => None,
        }
    }

    pub(crate) fn rank(&self) -> u8 {
        self.with_meta().map_or(0, |(_, meta)| meta_rank(meta))
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            CacheVal::Plain(s) => Some(s),
            CacheVal::Meta { t, .. } => Some(t),
            CacheVal::Raw(Value::Object(o)) => o.get("t").and_then(Value::as_str),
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
        match self {
            Self::Plain(text) => s.serialize_str(text),
            Self::Meta { t, meta } => {
                use serde::ser::SerializeMap;
                let mut map = s.serialize_map(Some(2))?;
                map.serialize_entry("t", t)?;
                map.serialize_entry("meta", meta)?;
                map.end()
            }
            Self::Raw(v) => v.serialize(s),
        }
    }
}

fn empty_meta() -> &'static Map<String, Value> {
    static E: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    E.get_or_init(Map::new)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct PairEntries {
    entries: HashMap<String, (usize, CacheVal)>,
    next_seq: usize,
}

impl PairEntries {
    fn len(&self) -> usize {
        self.entries.len()
    }
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    fn get(&self, key: &str) -> Option<&CacheVal> {
        self.entries.get(key).map(|(_, v)| v)
    }
    fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(key)
    }
    fn remove(&mut self, key: &str) -> Option<CacheVal> {
        self.entries.remove(key).map(|(_, v)| v)
    }
    fn iter(&self) -> impl Iterator<Item = (&String, &CacheVal)> {
        self.entries.iter().map(|(k, (_, v))| (k, v))
    }
    #[cfg(test)]
    fn values(&self) -> impl Iterator<Item = &CacheVal> {
        self.entries.values().map(|(_, v)| v)
    }

    fn insert(&mut self, key: String, value: CacheVal) -> Option<CacheVal> {
        if let Some((_, existing)) = self.entries.get_mut(&key) {
            return Some(std::mem::replace(existing, value));
        }
        let seq = self.next_seq;
        self.next_seq += 1;
        self.entries.insert(key, (seq, value));
        None
    }

    fn ordered(&self) -> Vec<(usize, &str, &CacheVal)> {
        let mut out: Vec<_> = self
            .entries
            .iter()
            .map(|(k, (seq, v))| (*seq, k.as_str(), v))
            .collect();
        out.sort_unstable_by_key(|(seq, _, _)| *seq);
        out
    }

    fn content_eq(&self, other: &Self) -> bool {
        self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .all(|(k, (_, v))| other.get(k) == Some(v))
    }
}

fn parse_pair_entries(bytes: &[u8]) -> serde_json::Result<(Option<Value>, PairEntries)> {
    use serde::de::{MapAccess, Visitor};
    struct ParsedBody(Option<Value>, PairEntries);
    impl<'de> Deserialize<'de> for ParsedBody {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct BodyVisitor;
            impl<'de> Visitor<'de> for BodyVisitor {
                type Value = ParsedBody;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a JSON object mapping source hashes to cache entries")
                }
                fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                    let mut version = None;
                    let mut entries = PairEntries {
                        entries: HashMap::with_capacity(map.size_hint().unwrap_or(0)),
                        next_seq: 0,
                    };
                    while let Some(key) = map.next_key::<String>()? {
                        if key == BODY_VERSION {
                            version = Some(map.next_value::<Value>()?);
                        } else {
                            let val = map.next_value::<CacheVal>()?;
                            entries.insert(key, val);
                        }
                    }
                    Ok(ParsedBody(version, entries))
                }
            }
            d.deserialize_map(BodyVisitor)
        }
    }
    let ParsedBody(version, entries) = serde_json::from_slice(bytes)?;
    Ok((version, entries))
}

pub struct TranslationCache {
    pub source_lang: String,
    pub target_lang: String,
    pub path: PathBuf,
    /// Shared immutable snapshot of the last-known on-disk pair entries.
    base: Arc<PairEntries>,
    /// Unflushed local mutations (`Some` = put, `None` = drop) layered over `base`.
    overlay: HashMap<String, Option<CacheVal>>,
    dirty: HashMap<String, Option<CacheVal>>,
    displaced_backup: Option<DisplacedBackup>,
    overrides: HashMap<String, LocalOverride>,
    /// When true, `flush()` leaves dirty mutations in memory so a session's
    /// debounced background writer can coalesce disk writes.
    deferred_flush: bool,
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
    /// Exact on-disk v2 entries (without `$version`), preserving key order
    /// and unknown/extension fields.
    entries: Arc<PairEntries>,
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

fn pair_store() -> std::sync::MutexGuard<'static, HashMap<PathBuf, CachedPair>> {
    PAIR_STORE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn store_cached_pair(path: &Path, entries: Arc<PairEntries>) -> Result<()> {
    if let Some(revision) = file_revision(path)?.filter(|rev| rev.is_reliable()) {
        pair_store().insert(pair_store_key(path), CachedPair { revision, entries });
    }
    Ok(())
}

fn restore_cached_pair(path: &Path, cached: CachedPair) {
    pair_store().insert(pair_store_key(path), cached);
}

fn lookup_cached_pair(path: &Path, revision: FileRevision) -> Option<CachedPair> {
    if !revision.is_reliable() {
        return None;
    }
    let guard = pair_store();
    let cached = guard.get(&pair_store_key(path))?;
    (cached.revision == revision).then(|| CachedPair {
        revision: cached.revision,
        entries: Arc::clone(&cached.entries),
    })
}

fn take_cached_pair(path: &Path, revision: FileRevision) -> Option<CachedPair> {
    if !revision.is_reliable() {
        return None;
    }
    let key = pair_store_key(path);
    let mut guard = pair_store();
    guard
        .get(&key)
        .is_some_and(|cached| cached.revision == revision)
        .then(|| guard.remove(&key))
        .flatten()
}

fn invalidate_cached_pair(path: &Path) {
    pair_store().remove(&pair_store_key(path));
}

#[cfg(test)]
fn bump_counter(store: &OnceLock<Mutex<HashMap<PathBuf, usize>>>, path: &Path) {
    *store
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(pair_store_key(path))
        .or_default() += 1;
}

#[cfg(test)]
fn read_counter(store: &OnceLock<Mutex<HashMap<PathBuf, usize>>>, path: &Path) -> usize {
    store
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&pair_store_key(path))
        .copied()
        .unwrap_or(0)
}

#[cfg(test)]
static PARSE_COUNTS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
#[cfg(test)]
static WRITE_COUNTS: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();
#[cfg(test)]
pub(crate) fn body_parse_count(path: &Path) -> usize {
    read_counter(&PARSE_COUNTS, path)
}
#[cfg(test)]
pub(crate) fn body_write_count(path: &Path) -> usize {
    read_counter(&WRITE_COUNTS, path)
}

/// Serializes `entries` in exact insertion order followed by `"$version": 2`.
struct VersionedBody<'a>(&'a PairEntries);

impl Serialize for VersionedBody<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let ordered = self.0.ordered();
        let mut map = serializer.serialize_map(Some(ordered.len() + 1))?;
        for (_, key, value) in ordered {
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

fn load_pair(path: &Path, source_lang: &str, target_lang: &str) -> Result<Arc<PairEntries>> {
    let _lock = lock_pair(path)?;
    let stamp = pair_stamp(path)?.unwrap_or_default();
    let has_legacy = has_distinct_legacy(path, source_lang, target_lang)?;
    if !has_legacy && stamp.version == PAIR_VERSION && !stamp.migrating {
        if let Some(rev) = file_revision(path)? {
            if let Some(cached) = lookup_cached_pair(path, rev) {
                return Ok(cached.entries);
            }
        }
    }
    let body = read_body_entries(path)?;
    let clean_v2 = !has_legacy
        && stamp.version == PAIR_VERSION
        && !stamp.migrating
        && body
            .as_ref()
            .is_some_and(|b| b.version == PAIR_VERSION && !b.needs_stamp);
    let entries = match body {
        Some(body) if !has_legacy => body.entries,
        Some(body) => read_with_legacy(path, source_lang, target_lang, body.entries)?,
        None => read_with_legacy(path, source_lang, target_lang, PairEntries::default())?,
    };
    let entries = Arc::new(entries);
    if clean_v2 {
        store_cached_pair(path, Arc::clone(&entries))?;
    }
    Ok(entries)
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
        base: Arc<PairEntries>,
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
            deferred_flush: false,
        }
    }

    pub(crate) fn set_deferred_flush(&mut self, deferred: bool) {
        self.deferred_flush = deferred;
    }

    pub(crate) fn has_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// Drain staged mutations so a background writer can commit them under the
    /// pair lock while this cache keeps serving the answers from `overlay`.
    pub(crate) fn take_dirty_mutations(
        &mut self,
    ) -> HashMap<String, (Option<CacheVal>, Option<CacheVal>)> {
        let dirty = std::mem::take(&mut self.dirty);
        dirty
            .into_iter()
            .map(|(key, before)| {
                let desired = self.overlay.get(&key).cloned().flatten();
                (key, (before, desired))
            })
            .collect()
    }

    /// Refresh the on-disk snapshot and game overrides while retaining any
    /// unflushed in-memory overlay entries that are not outranked by disk.
    pub(crate) fn reload_base(&mut self, game: &Path) -> Result<()> {
        let base = load_pair(&self.path, &self.source_lang, &self.target_lang)?;
        self.read_game_overrides(game)?;
        let mut dropped = Vec::new();
        self.overlay
            .retain(|key, value| match (value, base.get(key)) {
                (Some(local), Some(disk)) if disk == local || disk.rank() > local.rank() => {
                    if disk.rank() > local.rank() {
                        dropped.push(key.clone());
                    }
                    false
                }
                (None, None) => false,
                _ => true,
            });
        for key in dropped {
            self.dirty.remove(&key);
        }
        self.base = base;
        Ok(())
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
        if self.deferred_flush {
            return Ok(());
        }
        let updated = commit_dirty_iter(
            &self.path,
            &self.source_lang,
            &self.target_lang,
            self.dirty.is_empty(),
            self.dirty.iter().map(|(key, before)| {
                let desired = self.overlay.get(key).and_then(Option::as_ref);
                (key.as_str(), before.as_ref(), desired)
            }),
            &mut self.displaced_backup,
            Some(&mut self.base),
        )?;
        self.base = updated;
        self.overlay.clear();
        self.dirty.clear();
        Ok(())
    }
}

/// Commit a batch of dirty mutations `(key -> (before, desired))` under the pair
/// lock using the cache's own precedence, backup, migration, and atomic-write rules.
pub(crate) fn commit_dirty_batch(
    path: &Path,
    source_lang: &str,
    target_lang: &str,
    dirty: &HashMap<String, (Option<CacheVal>, Option<CacheVal>)>,
    displaced_backup: &mut Option<DisplacedBackup>,
) -> Result<Arc<PairEntries>> {
    commit_dirty_iter(
        path,
        source_lang,
        target_lang,
        dirty.is_empty(),
        dirty
            .iter()
            .map(|(key, (before, desired))| (key.as_str(), before.as_ref(), desired.as_ref())),
        displaced_backup,
        None,
    )
}

fn apply_dirty_entries<'a, I>(
    disk: &mut PairEntries,
    dirty: I,
    collect_displaced: bool,
) -> (bool, Map<String, Value>)
where
    I: Iterator<Item = (&'a str, Option<&'a CacheVal>, Option<&'a CacheVal>)>,
{
    let mut displaced = Map::new();
    let mut changed = false;
    for (key, before, desired) in dirty {
        let current = disk.get(key);
        let change = match desired {
            Some(value) if current.is_none_or(|old| value.rank() >= old.rank()) => {
                if current == Some(value) {
                    continue;
                }
                Some(value.clone())
            }
            None if current.is_some() && current == before => None,
            _ => continue,
        };
        if collect_displaced {
            if let Some(old_val) = current {
                displaced.insert(key.to_owned(), old_val.to_value());
            }
        }
        if let Some(next) = change {
            disk.insert(key.to_owned(), next);
        } else {
            disk.remove(key);
        }
        changed = true;
    }
    (changed, displaced)
}

fn commit_dirty_iter<'a, I>(
    path: &Path,
    source_lang: &str,
    target_lang: &str,
    dirty_empty: bool,
    dirty: I,
    displaced_backup: &mut Option<DisplacedBackup>,
    caller_base: Option<&mut Arc<PairEntries>>,
) -> Result<Arc<PairEntries>>
where
    I: Iterator<Item = (&'a str, Option<&'a CacheVal>, Option<&'a CacheVal>)>,
{
    let _lock = lock_pair(path)?;
    let stamp = pair_stamp(path)?.unwrap_or_default();
    let has_legacy = has_distinct_legacy(path, source_lang, target_lang)?;
    if !has_legacy && stamp.version == PAIR_VERSION && !stamp.migrating {
        if let Some(rev) = file_revision(path)? {
            if let Some(mut cached) = take_cached_pair(path, rev) {
                if dirty_empty {
                    let snapshot = Arc::clone(&cached.entries);
                    restore_cached_pair(path, cached);
                    return Ok(snapshot);
                }
                if let Some(base) = caller_base {
                    if Arc::ptr_eq(base, &cached.entries) {
                        *base = Arc::default();
                    }
                }
                let (changed, displaced) =
                    apply_dirty_entries(Arc::make_mut(&mut cached.entries), dirty, true);
                if changed {
                    if !displaced.is_empty() {
                        archive_displaced_entries(path, displaced_backup, displaced)?;
                    }
                    write_v2_body(path, &cached.entries)?;
                    let snapshot = Arc::clone(&cached.entries);
                    store_cached_pair(path, cached.entries)?;
                    return Ok(snapshot);
                }
                let snapshot = Arc::clone(&cached.entries);
                restore_cached_pair(path, cached);
                return Ok(snapshot);
            }
        }
    }

    let existing = read_body_entries(path)?;
    let (old_meta, mut disk) = if has_legacy {
        let base = existing
            .as_ref()
            .map(|body| body.entries.clone())
            .unwrap_or_default();
        (
            existing,
            read_with_legacy(path, source_lang, target_lang, base)?,
        )
    } else {
        match existing {
            Some(mut body) => {
                let entries = std::mem::take(&mut body.entries);
                (Some(body), entries)
            }
            None => (None, PairEntries::default()),
        }
    };
    let (dirty_changed, displaced) = apply_dirty_entries(&mut disk, dirty, !has_legacy);
    let needs_write = if has_legacy {
        old_meta.as_ref().map_or(!disk.is_empty(), |body| {
            body.version < PAIR_VERSION || !body.entries.content_eq(&disk)
        })
    } else {
        old_meta.as_ref().map_or(!disk.is_empty(), |body| {
            body.version < PAIR_VERSION || dirty_changed
        })
    };
    if needs_write {
        let precomputed = (!has_legacy).then_some(displaced);
        write_cache(
            path,
            &disk,
            old_meta.as_ref(),
            Some(displaced_backup),
            precomputed,
        )?;
    } else if old_meta.as_ref().is_some_and(|body| body.needs_stamp) {
        write_stamp(path, PAIR_VERSION, false)?;
    }
    retire_legacy(path, source_lang, target_lang)?;
    let entries = Arc::new(disk);
    if file_revision(path)?.is_some() {
        store_cached_pair(path, Arc::clone(&entries))?;
    }
    Ok(entries)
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

/// Whether `meta` has higher precedence than an unreviewed `Pass::Fast`
/// translation and must survive a cache merge over it.
pub(crate) fn outranks_fast(meta: &Map<String, Value>) -> bool {
    meta_rank(meta) > precedence(None, false)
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
    mut disk: PairEntries,
) -> Result<PairEntries> {
    for legacy in legacy_paths(path, source, target) {
        if let Some(old) = read_distinct_legacy(path, &legacy)? {
            for (_, key, value) in old.ordered() {
                if disk
                    .get(key)
                    .is_none_or(|current| value.rank() > current.rank())
                {
                    disk.insert(key.to_owned(), value.clone());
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

struct BodyEntries {
    bytes: Vec<u8>,
    version: u64,
    entries: PairEntries,
    needs_stamp: bool,
}

fn read_body_entries(path: &Path) -> Result<Option<BodyEntries>> {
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
    bump_counter(&PARSE_COUNTS, path);
    let (version_val, mut entries) = parse_pair_entries(&bytes)
        .with_context(|| format!("could not parse translation cache {}", path.display()))?;
    let version = config::check_version(
        version_val.as_ref(),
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
        for (_, value) in entries.entries.values_mut() {
            let mut raw = value.to_value();
            normalize_v1(&mut raw);
            *value = CacheVal::from_value(raw);
        }
    }
    Ok(Some(BodyEntries {
        bytes,
        version,
        entries,
        needs_stamp: stamp.version != version || stamp.migrating,
    }))
}

fn read_distinct_legacy(path: &Path, legacy: &Path) -> Result<Option<PairEntries>> {
    // A case alias may have a different canonical spelling under Wine.
    // Comparing identity prevents the backup rename from moving the live file.
    if crate::platform::same_file(path, legacy)? {
        return Ok(None);
    }
    Ok(read_body_entries(legacy)?.map(|body| body.entries))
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

fn write_v2_body(path: &Path, entries: &PairEntries) -> Result<()> {
    #[cfg(test)]
    bump_counter(&WRITE_COUNTS, path);
    config::atomic_write(path, &serde_json::to_vec(&VersionedBody(entries))?)
        .with_context(|| format!("could not write translation cache {}", path.display()))
}

fn write_cache(
    path: &Path,
    data: &PairEntries,
    old: Option<&BodyEntries>,
    archive: Option<&mut Option<DisplacedBackup>>,
    precomputed: Option<Map<String, Value>>,
) -> Result<()> {
    if let Some(old) = old {
        if old.version < PAIR_VERSION {
            backup_bytes(path, "v1-backup", &old.bytes)?;
        } else if let Some(archive) = archive {
            let displaced = precomputed.unwrap_or_else(|| {
                old.entries
                    .ordered()
                    .into_iter()
                    .filter(|(_, key, value)| data.get(key) != Some(*value))
                    .map(|(_, key, value)| (key.to_owned(), value.to_value()))
                    .collect()
            });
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

pub(crate) struct DisplacedBackup {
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
        let mut earliest = read_body_entries(&backup.path)?
            .map(|body| {
                let mut map = Map::with_capacity(body.entries.len());
                for (_, key, value) in body.entries.ordered() {
                    map.insert(key.to_owned(), value.to_value());
                }
                map
            })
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
            if let (Some((_, previous)), CacheVal::Meta { meta, .. }) = (
                self.shared.as_ref().and_then(CacheVal::with_meta),
                &mut value,
            ) {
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
    let existing = read_body_entries(path)?;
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
        shared: disk.get(hash).cloned(),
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
            disk.insert(hash.into(), next.clone());
        } else {
            disk.remove(hash);
        }
        write_cache(path, &disk, existing.as_ref(), Some(&mut None), None)?;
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
    let existing = read_body_entries(&path)?;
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
            if entry.meta.rank() <= old.rank() {
                counts.kept += 1;
                continue;
            }
            counts.replaced += 1;
        } else {
            counts.new += 1;
        }
        disk.insert(key, entry.cache_value());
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
        write_cache(&path, &disk, existing.as_ref(), None, None)?;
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
                let entries = read_body_entries(&self.path)?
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
                    .is_some_and(|entry| entry.rank() > edit.value.entry.meta.rank())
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
        if let Some(body) = read_body_entries(&pair)? {
            let matching: Vec<String> = body
                .entries
                .entries
                .keys()
                .filter(|k| hashes.contains(*k))
                .cloned()
                .collect();
            if !matching.is_empty() {
                backup_bytes(&pair, "cleared", &body.bytes)?;
                let mut kept = body.entries.clone();
                for k in &matching {
                    kept.remove(k);
                    removed_keys.insert(k.clone());
                }
                write_cache(&pair, &kept, Some(&body), None, None)?;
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
        if let Some(body) = read_body_entries(&pair)? {
            keys.extend(body.entries.entries.into_keys());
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
mod tests;
