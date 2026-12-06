//! Read-only, bounded scan of text shipped with a Unity desktop player.
//! See `assets/README.md` for scope and integration.

mod bracketed;
mod containers;
mod format;
mod managed;
mod strings;

pub(crate) use managed::{has_get_pe_kind, image_has_get_pe_kind};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    TextAssetPlain,
    TextAssetScript,
    TextAssetCsv,
    TextAssetJson,
    TextAssetLocale,
    Ugui,
    TextMeshPro,
    ScriptField,
    UnityLocalization,
    I2Localization,
}

/// A file relative to the supplied folder and, for bundles, its internal entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FileLocation {
    pub file: PathBuf,
    pub entry: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Origin {
    pub file: Arc<FileLocation>,
    pub object_id: i64,
    /// Serialized field path or TextAsset position.
    pub field: String,
    pub source: Source,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub origins: Vec<Origin>,
}

impl Line {
    /// The text to translate when a game expands literal control escapes.
    /// Use the shipped text as another lookup key when it differs.
    pub fn display_text(&self) -> std::borrow::Cow<'_, str> {
        display_text(&self.text)
    }

    /// The first tier in which this exact key occurred, from UI to plain text.
    pub fn priority(&self) -> Option<u8> {
        self.origins
            .iter()
            .map(|origin| source_tier(origin.source))
            .min()
    }
}

/// A Unity string as rendered when the game expands its control escapes.
pub fn display_text(text: &str) -> std::borrow::Cow<'_, str> {
    strings::display_text(text)
}

/// Fingerprint the container and managed assembly inputs without decoding
/// assets. Use on a worker to validate a prior extraction.
pub fn input_stamp(root: &Path) -> std::io::Result<String> {
    containers::input_stamp(root)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum IssueKind {
    Io,
    InvalidData,
    Unsupported,
    Limit,
    NoContainers,
    MissingScript,
    MissingTextField,
    MissingManagedSchema,
    SourceLocaleUnavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PlainArtifact {
    WordList,
    Log,
    SourceCode,
    LicenseMetadata,
    Animation,
}

#[derive(Debug, Default)]
pub struct DisplayStats {
    pub found: usize,
    pub decoded: usize,
    pub rejected: usize,
    pub retained: usize,
    pub failed: BTreeMap<IssueKind, usize>,
}

#[derive(Debug, Default)]
pub struct Report {
    /// The first occurrence in the highest available tier determines order.
    /// Each unchanged string appears once.
    pub lines: Vec<Line>,
    /// Each value is the number of failures of that kind in this file.
    pub issues: BTreeMap<Arc<FileLocation>, BTreeMap<IssueKind, usize>>,
    pub serialized_files: usize,
    /// Identified UGUI and TMP components, including empty or rejected labels.
    pub display: BTreeMap<Source, DisplayStats>,
    /// Whole-text asset rejections by structure, counted as files and lines.
    pub plain_artifacts: BTreeMap<PlainArtifact, (usize, usize)>,
    /// Declared tags available in recognized text tables. Useful when matching
    /// an independently determined game source language.
    pub locales: BTreeSet<String>,
    /// Some text could not be retained at its priority.
    pub output_limited: bool,
}

impl Report {
    /// All candidates in display priority and input order within each tier.
    pub fn pretranslation_lines(&self) -> impl Iterator<Item = &Line> {
        self.lines.iter()
    }

    /// An input or output bound prevented the reader from going further.
    pub fn hit_limit(&self) -> bool {
        self.issues
            .values()
            .any(|kinds| kinds.contains_key(&IssueKind::Limit))
    }
}

fn source_tier(source: Source) -> u8 {
    match source {
        Source::Ugui | Source::TextMeshPro => 0,
        Source::UnityLocalization | Source::I2Localization => 1,
        Source::TextAssetCsv
        | Source::TextAssetJson
        | Source::TextAssetScript
        | Source::TextAssetLocale => 2,
        Source::ScriptField => 3,
        Source::TextAssetPlain => 4,
    }
}

/// Resolve a recognized locale code or display name to the caller's
/// canonical language identity. Return `None` for an unknown label.
pub type LocaleKey<'a> = &'a dyn Fn(&str) -> Option<String>;

#[derive(Clone, Copy)]
pub struct Options<'a> {
    /// The game's source locale, configured or identified by the caller.
    /// Multilingual tables are skipped when the source cannot be selected.
    pub source_locale: Option<&'a str>,
    /// Optional recognition for named CSV columns and JSON locales.
    pub locale_key: Option<LocaleKey<'a>>,
    /// A stable language-agnostic prose check on display text. The
    /// caller can also apply its source-language policy here.
    pub is_translatable: &'a dyn Fn(&str) -> bool,
}

/// Scan a game folder (or its player data folder), without opening any file
/// for writing. Failed files or objects are reported while the scan continues.
#[must_use]
pub fn read_game(root: &Path, options: Options<'_>) -> Report {
    read_game_until(root, options, &|| false)
}

/// Like [`read_game`], returning a partial report when the caller cancels.
/// Callers should discard that report if cancellation was requested.
pub fn read_game_until(root: &Path, options: Options<'_>, cancelled: &dyn Fn() -> bool) -> Report {
    let mut scan = Scan::new(options, cancelled, false);
    containers::scan_game(root, &mut scan);
    scan.into_report().0
}

/// Like [`read_game_until`], but when `options.source_locale` is `None`,
/// retains localized table entries in memory so the caller can detect the
/// source language from non-table text and finish with a selected locale in
/// one asset walk.
pub fn read_game_staged_until(
    root: &Path,
    options: Options<'_>,
    cancelled: &dyn Fn() -> bool,
) -> StagedReport {
    let stage = options.source_locale.is_none();
    let mut scan = Scan::new(options, cancelled, stage);
    containers::scan_game(root, &mut scan);
    let staging = scan.staging.take().unwrap_or_default();
    let (report, line_orders) = scan.into_report();
    StagedReport {
        report,
        line_orders,
        staging,
    }
}

/// Result of [`read_game_staged_until`].
pub struct StagedReport {
    report: Report,
    line_orders: Vec<Vec<usize>>,
    staging: Staging,
}

impl StagedReport {
    /// The non-table scan report, including all discovered table locales.
    pub fn report(&self) -> &Report {
        &self.report
    }

    /// Whether staged localization tables hit their in-memory safety bound.
    pub fn tables_limited(&self) -> bool {
        self.staging.limited
    }

    /// Keep the non-table report without selecting any localized table.
    pub fn into_report(mut self) -> Report {
        for group in &self.staging.groups {
            *self
                .report
                .issues
                .entry(group.file().clone())
                .or_default()
                .entry(IssueKind::SourceLocaleUnavailable)
                .or_default() += 1;
        }
        self.report
    }

    /// Replay the non-table lines and the localized table entries matching
    /// `source_locale` in encounter order, applying `keep` to each line's
    /// display text.
    pub fn finish(
        mut self,
        source_locale: Option<&str>,
        locale_key: Option<LocaleKey<'_>>,
        keep: &dyn Fn(&str) -> bool,
    ) -> Report {
        let selected: Vec<Option<usize>> = self
            .staging
            .groups
            .iter()
            .map(|group| strings::match_locale_group(group, source_locale, locale_key))
            .collect();
        for (group, chosen) in self.staging.groups.iter().zip(&selected) {
            if chosen.is_none() && (source_locale.is_none() || group.reports_mismatch()) {
                *self
                    .report
                    .issues
                    .entry(group.file().clone())
                    .or_default()
                    .entry(IssueKind::SourceLocaleUnavailable)
                    .or_default() += 1;
            }
        }
        let mut events: Vec<(usize, String, Origin)> =
            Vec::with_capacity(self.report.lines.len() + self.staging.entries.len());
        let prev_lines = std::mem::take(&mut self.report.lines);
        for (line, orders) in prev_lines.into_iter().zip(self.line_orders) {
            if !keep(&strings::display_text(&line.text)) {
                continue;
            }
            let count = line.origins.len();
            let mut text = Some(line.text);
            for (idx, (origin, order)) in line.origins.into_iter().zip(orders).enumerate() {
                let value = if idx + 1 == count {
                    text.take().expect("last origin takes text")
                } else {
                    text.as_ref().expect("text available").clone()
                };
                events.push((order, value, origin));
            }
        }
        for entry in self.staging.entries {
            match entry {
                StagedEntry::Oversized { file, guards } => {
                    if guards
                        .iter()
                        .all(|guard| selected[guard.group] == Some(guard.index))
                    {
                        *self
                            .report
                            .issues
                            .entry(file)
                            .or_default()
                            .entry(IssueKind::Limit)
                            .or_default() += 1;
                    }
                }
                StagedEntry::Line {
                    order,
                    file,
                    object_id,
                    field,
                    source,
                    text,
                    guards,
                } => {
                    if guards
                        .iter()
                        .all(|guard| selected[guard.group] == Some(guard.index))
                        && keep(&strings::display_text(&text))
                    {
                        events.push((
                            order,
                            text,
                            Origin {
                                file,
                                object_id,
                                field,
                                source,
                            },
                        ));
                    }
                }
            }
        }
        events.sort_unstable_by_key(|(order, _, _)| *order);
        let options = Options {
            source_locale,
            locale_key,
            is_translatable: &|_| true,
        };
        let mut replay = Scan {
            options,
            cancelled: &|| false,
            lines: HashMap::new(),
            rejected: HashSet::new(),
            report: self.report,
            remaining: OUTPUT_BYTES_BY_TIER,
            next_order: 0,
            staging: None,
        };
        for (_, text, origin) in events {
            let _ = replay.add_checked(origin, &text);
        }
        replay.into_report().0
    }
}

const MIB: usize = 1024 * 1024;
// Reserve the budget before reading files, which can interleave sources in
// any order. Plain TextAssets and script fields cannot exhaust the UI budget.
const OUTPUT_BYTES_BY_TIER: [usize; 5] = [16 * MIB, 12 * MIB, 24 * MIB, 48 * MIB, 112 * MIB];
const STAGED_MAX_BYTES: usize = 96 * MIB;
const MAX_STAGED_GROUPS: usize = 200_000;
const MAX_ORIGINS: usize = 3;
const MAX_LINE_BYTES: usize = 32 * 1024;
const MAX_FIELD_BYTES: usize = 4096;

#[derive(Clone, Copy)]
pub(super) struct LocaleGuard {
    pub group: usize,
    pub index: usize,
}

pub(super) enum LocaleGroup {
    Table {
        file: Arc<FileLocation>,
        tags: Vec<String>,
    },
    Single {
        file: Arc<FileLocation>,
        tag: String,
    },
    UnityStringTable {
        file: Arc<FileLocation>,
        tag: String,
    },
}

impl LocaleGroup {
    fn file(&self) -> &Arc<FileLocation> {
        match self {
            Self::Table { file, .. }
            | Self::Single { file, .. }
            | Self::UnityStringTable { file, .. } => file,
        }
    }

    fn reports_mismatch(&self) -> bool {
        matches!(self, Self::Table { .. })
    }
}

enum StagedEntry {
    Line {
        order: usize,
        file: Arc<FileLocation>,
        object_id: i64,
        field: String,
        source: Source,
        text: String,
        guards: Vec<LocaleGuard>,
    },
    Oversized {
        file: Arc<FileLocation>,
        guards: Vec<LocaleGuard>,
    },
}

struct Staging {
    groups: Vec<LocaleGroup>,
    entries: Vec<StagedEntry>,
    guards: Vec<LocaleGuard>,
    remaining_bytes: usize,
    limited: bool,
}

impl Default for Staging {
    fn default() -> Self {
        Self {
            groups: Vec::new(),
            entries: Vec::new(),
            guards: Vec::new(),
            remaining_bytes: STAGED_MAX_BYTES,
            limited: false,
        }
    }
}

struct Retained {
    order: usize,
    tier: usize,
    origins: Vec<(usize, Origin)>,
}

struct Scan<'a> {
    options: Options<'a>,
    cancelled: &'a dyn Fn() -> bool,
    lines: HashMap<String, Retained>,
    rejected: HashSet<String>,
    report: Report,
    remaining: [usize; 5],
    next_order: usize,
    staging: Option<Staging>,
}

impl<'a> Scan<'a> {
    fn new(options: Options<'a>, cancelled: &'a dyn Fn() -> bool, stage: bool) -> Self {
        Self {
            options,
            cancelled,
            lines: HashMap::new(),
            rejected: HashSet::new(),
            report: Report::default(),
            remaining: OUTPUT_BYTES_BY_TIER,
            next_order: 0,
            staging: stage.then(Staging::default),
        }
    }

    fn into_report(mut self) -> (Report, Vec<Vec<usize>>) {
        let mut ordered = self
            .lines
            .into_iter()
            .map(|(text, entry)| {
                let (orders, origins): (Vec<_>, Vec<_>) = entry.origins.into_iter().unzip();
                ((entry.tier, entry.order), Line { text, origins }, orders)
            })
            .collect::<Vec<_>>();
        ordered.sort_unstable_by_key(|(order, _, _)| *order);
        let mut lines = Vec::with_capacity(ordered.len());
        let mut line_orders = Vec::with_capacity(ordered.len());
        for (_, line, orders) in ordered {
            lines.push(line);
            line_orders.push(orders);
        }
        self.report.lines = lines;
        (self.report, line_orders)
    }

    pub(super) fn can_stage(&self) -> bool {
        self.staging
            .as_ref()
            .is_some_and(|staging| !staging.limited)
    }

    pub(super) fn register_group(&mut self, group: LocaleGroup) -> Option<usize> {
        let staging = self.staging.as_mut()?;
        if staging.limited {
            return None;
        }
        if staging.groups.len() >= MAX_STAGED_GROUPS {
            staging.limited = true;
            staging.entries.clear();
            return None;
        }
        let id = staging.groups.len();
        staging.groups.push(group);
        Some(id)
    }

    pub(super) fn push_guard(&mut self, guard: LocaleGuard) {
        if let Some(staging) = self.staging.as_mut() {
            staging.guards.push(guard);
        }
    }

    pub(super) fn pop_guard(&mut self) {
        if let Some(staging) = self.staging.as_mut() {
            staging.guards.pop();
        }
    }

    fn issue(&mut self, file: &Arc<FileLocation>, kind: IssueKind) {
        *self
            .report
            .issues
            .entry(file.clone())
            .or_default()
            .entry(kind)
            .or_default() += 1;
    }

    fn add(
        &mut self,
        file: &Arc<FileLocation>,
        object_id: i64,
        field: &str,
        source: Source,
        text: &str,
    ) -> Result<bool, IssueKind> {
        if self
            .staging
            .as_ref()
            .is_some_and(|staging| !staging.guards.is_empty())
        {
            return self.stage_add(file, object_id, field, source, text);
        }
        if text.len() > MAX_LINE_BYTES || field.len() > MAX_FIELD_BYTES {
            self.issue(file, IssueKind::Limit);
            return Err(IssueKind::Limit);
        }
        if !strings::candidate(text, source) || self.rejected.contains(text) {
            return Ok(false);
        }
        let known = self.lines.contains_key(text);
        if !known && !(self.options.is_translatable)(&strings::display_text(text)) {
            if text.len() <= 512 && self.rejected.len() < 4096 {
                self.rejected.insert(text.to_owned());
            }
            return Ok(false);
        }
        let origin = Origin {
            file: file.clone(),
            object_id,
            field: field.to_owned(),
            source,
        };
        self.add_checked(origin, text)
    }

    fn stage_add(
        &mut self,
        file: &Arc<FileLocation>,
        object_id: i64,
        field: &str,
        source: Source,
        text: &str,
    ) -> Result<bool, IssueKind> {
        if self.staging.as_ref().is_none_or(|staging| staging.limited) {
            return Ok(false);
        }
        if text.len() > MAX_LINE_BYTES || field.len() > MAX_FIELD_BYTES {
            if let Some(staging) = self.staging.as_mut() {
                let guards = staging.guards.clone();
                staging.entries.push(StagedEntry::Oversized {
                    file: file.clone(),
                    guards,
                });
            }
            return Err(IssueKind::Limit);
        }
        if !strings::candidate(text, source) || self.rejected.contains(text) {
            return Ok(false);
        }
        if !self.lines.contains_key(text)
            && !(self.options.is_translatable)(&strings::display_text(text))
        {
            if text.len() <= 512 && self.rejected.len() < 4096 {
                self.rejected.insert(text.to_owned());
            }
            return Ok(false);
        }
        let cost = 128 + text.len() + field.len();
        let Some(staging) = self.staging.as_mut() else {
            return Ok(false);
        };
        if cost > staging.remaining_bytes {
            staging.limited = true;
            staging.entries.clear();
            return Ok(false);
        }
        staging.remaining_bytes -= cost;
        let guards = staging.guards.clone();
        staging.entries.push(StagedEntry::Line {
            order: self.next_order,
            file: file.clone(),
            object_id,
            field: field.to_owned(),
            source,
            text: text.to_owned(),
            guards,
        });
        self.next_order += 1;
        Ok(true)
    }

    fn add_checked(&mut self, origin: Origin, text: &str) -> Result<bool, IssueKind> {
        let known = self.lines.contains_key(text);
        let tier = usize::from(source_tier(origin.source));
        let previous = self.lines.get(text);
        let promote = previous.is_some_and(|entry| entry.tier > tier);
        if previous.is_some_and(|entry| {
            (!promote && entry.origins.len() == MAX_ORIGINS)
                || entry
                    .origins
                    .iter()
                    .any(|(_, existing)| *existing == origin)
        }) {
            return Ok(true);
        }
        // Also cover the standalone JSON snapshot's escaped representation.
        let line_cost =
            128 + text.len() + text.bytes().filter(|b| b"\"\\\n\r\t".contains(b)).count();
        let origin_cost = 128 + origin.field.len();
        let cost = origin_cost + if !known || promote { line_cost } else { 0 };
        if cost > self.remaining[tier] {
            if previous.is_some() && !promote {
                return Ok(true);
            }
            self.report.output_limited = true;
            self.issue(&origin.file, IssueKind::Limit);
            return Err(IssueKind::Limit);
        }
        let seq = self.next_order;
        match self.lines.get_mut(text) {
            Some(entry) => {
                if promote {
                    self.remaining[entry.tier] += line_cost;
                    entry.order = seq;
                    entry.tier = tier;
                    if entry.origins.len() == MAX_ORIGINS {
                        if let Some((_, old)) = entry.origins.pop() {
                            self.remaining[usize::from(source_tier(old.source))] +=
                                128 + old.field.len();
                        }
                    }
                }
                entry.origins.push((seq, origin));
            }
            None => {
                self.lines.insert(
                    text.to_owned(),
                    Retained {
                        order: seq,
                        tier,
                        origins: vec![(seq, origin)],
                    },
                );
            }
        }
        self.next_order += 1;
        self.remaining[tier] -= cost;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
