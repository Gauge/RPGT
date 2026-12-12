//! Session history storage, active-session leases, replay of diagnostic and
//! fix sightings, and coverage reports.

use super::compact;
use super::draw_runs::DrawRuns;
use super::ledger::{FixSighting, Ledger, Measurement};
use super::memo::{matches_anchors, read_slice, SIGHTING_ANCHOR_BYTES};
use super::sightings::{
    display_strings, measured_strings, sighting_key, window_title_missed, window_titles,
    CoverageActivity, CoverageContext, Seen,
};
use super::{coverage_dir, decode_snapshot, now_ms, string_key};
use crate::activity::GameRef;
use crate::config::Settings;
use crate::detect::Game;
use crate::game_store::update_queue;
use crate::workdir;
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct SessionSummary {
    pub(crate) v: u64,
    pub(crate) measurement: Measurement,
    pub(crate) diagnostic: BTreeSet<String>,
    pub(crate) bytes: u64,
    /// Compaction format version once `session-*.jsonl` has been compacted
    /// (`1` = pure liveness beats and consecutive identical snapshots removed).
    /// Absent on uncompacted summaries; older builds ignore this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) compacted: Option<u64>,
}

static ACTIVE_SESSIONS: std::sync::LazyLock<Mutex<HashSet<PathBuf>>> =
    std::sync::LazyLock::new(Mutex::default);

pub(crate) fn active_lease_path(feed: &Path) -> Option<PathBuf> {
    let dir = feed.parent()?;
    let stem = feed.file_stem()?.to_str()?;
    Some(dir.join(format!(".active-{stem}")))
}

struct ActiveSessionLease {
    pub(super) feed: PathBuf,
    lease_path: PathBuf,
    _file: std::fs::File,
}

impl ActiveSessionLease {
    fn acquire(feed: &Path) -> Result<Self> {
        let lease_path = active_lease_path(feed).context("coverage feed has no file stem")?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lease_path)?;
        file.lock()?;
        ACTIVE_SESSIONS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(feed.to_path_buf());
        Ok(Self {
            feed: feed.to_path_buf(),
            lease_path,
            _file: file,
        })
    }
}

impl Drop for ActiveSessionLease {
    fn drop(&mut self) {
        ACTIVE_SESSIONS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.feed);
        let _ = std::fs::remove_file(&self.lease_path);
    }
}

pub(crate) fn has_active_sessions() -> bool {
    !ACTIVE_SESSIONS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .is_empty()
}

pub(crate) fn is_session_active(feed: &Path) -> Result<bool> {
    if ACTIVE_SESSIONS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(feed)
    {
        return Ok(true);
    }
    let Some(lease_path) = active_lease_path(feed) else {
        return Ok(false);
    };
    let lease = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lease_path)
    {
        Ok(lease) => lease,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    match lease.try_lock() {
        Ok(()) => {
            drop(lease);
            // Stale lease from a crashed process; remove it so compaction can proceed.
            let _ = std::fs::remove_file(&lease_path);
            Ok(false)
        }
        Err(std::fs::TryLockError::WouldBlock) => Ok(true),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

pub(super) struct CoverageSession {
    pub(super) feed: PathBuf,
    pub(super) summary: PathBuf,
    pub(super) queue: PathBuf,
    pub(super) settled: Arc<Mutex<BTreeSet<String>>>,
    lease: Mutex<Option<ActiveSessionLease>>,
}

impl CoverageSession {
    pub(super) fn new(game: &Path, src: &str, tgt: &str) -> Result<Self> {
        use std::fs::OpenOptions;
        let dir = coverage_dir(game, src, tgt)?;
        std::fs::create_dir_all(&dir)?;
        static NEXT_SESSION: AtomicU64 = AtomicU64::new(0);
        loop {
            let id = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
            let base = format!(
                "session-{:020}-{:010}-{id:020}",
                now_ms(),
                std::process::id()
            );
            let feed = dir.join(format!("{base}.jsonl"));
            match OpenOptions::new().write(true).create_new(true).open(&feed) {
                Ok(_) => {
                    let lease = ActiveSessionLease::acquire(&feed)?;
                    return Ok(Self {
                        feed,
                        summary: dir.join(format!("{base}.json")),
                        queue: crate::game_store::copy_path(&dir, crate::game_store::QUEUE_FILE),
                        settled: Arc::default(),
                        lease: Mutex::new(Some(lease)),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub(super) fn release_active(&self) {
        self.lease.lock().unwrap_or_else(|p| p.into_inner()).take();
    }

    pub(super) fn write(&self, ledger: &Ledger, queued: BTreeSet<String>) -> Result<()> {
        let summary = SessionSummary {
            v: 1,
            bytes: std::fs::metadata(&self.feed)?.len(),
            measurement: ledger.measurement(),
            diagnostic: ledger
                .entries
                .iter()
                .filter(|(_, rec)| rec.diagnostic)
                .map(|(text, _)| string_key(&sighting_key(text)))
                .collect(),
            compacted: None,
        };
        // Translate reads the queue first, then replays the committed
        // evidence. A new key must never be visible before its source.
        crate::config::atomic_write(&self.summary, &serde_json::to_vec(&summary)?)?;
        update_queue(&self.queue, |existing| {
            existing.retain(|key| !ledger.superseded_draws.contains(key));
            // Check under the same queue lock Auto fix uses to prune. A
            // writer that wins the lock first is pruned by Auto fix instead.
            let settled = self.settled.lock().unwrap_or_else(|p| p.into_inner());
            existing.extend(queued.into_iter().filter(|key| !settled.contains(key)));
        })
    }
}

pub(super) fn coverage_summaries(game: &Path, src: &str, tgt: &str) -> Result<Vec<PathBuf>> {
    let dir = coverage_dir(game, src, tgt)?;
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut summaries = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("session-"))
            && path.extension().is_some_and(|ext| ext == "json")
        {
            summaries.push(path);
        }
    }
    Ok(summaries)
}

pub(crate) fn read_summary_raw(path: &Path) -> Result<SessionSummary> {
    let bytes = std::fs::read(path)?;
    crate::config::parse_json_record_as(
        &bytes,
        "coverage session",
        1,
        |summary: &SessionSummary| summary.v,
    )
}

pub(crate) fn read_summary(path: &Path) -> Result<SessionSummary> {
    if let Err(error) = compact::reconcile_pending(path) {
        eprintln!(
            "observe compaction recovery skipped {}: {error:#}",
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        );
    }
    read_summary_raw(path)
}

fn last_session(game: &Path, src: &str, tgt: &str) -> Result<Option<(PathBuf, SessionSummary)>> {
    coverage_summaries(game, src, tgt)?
        .into_iter()
        .max()
        .map(|path| Ok((path.with_extension("jsonl"), read_summary(&path)?)))
        .transpose()
}

/// A play session's monitor feed, replayed for `rpgt autofix-explain`.
pub(crate) struct FixReplay {
    /// Distinct strings the monitor judged untranslated.
    pub untranslated: usize,
    /// Untranslated runtime text not taken, by window class and reason.
    pub dropped: BTreeMap<(String, &'static str), usize>,
    /// What Auto fix would have taken from them, in order.
    pub fixes: Vec<FixSighting>,
}

/// The saved monitor feed of a session: `latest`, or a session file name.
pub(crate) fn coverage_feed(game: &Path, src: &str, tgt: &str, session: &str) -> Result<PathBuf> {
    if session == "latest" {
        return last_session(game, src, tgt)?
            .map(|(feed, _)| feed)
            .context("This game has no saved screen monitor session for this language pair.");
    }
    let name = Path::new(session)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| stem.starts_with("session-") && !stem.contains(['/', '\\']))
        .context("A session is `latest` or a monitor session file name (session-….jsonl).")?;
    let feed = coverage_dir(game, src, tgt)?.join(format!("{name}.jsonl"));
    let summary = feed.with_extension("json");
    if summary.is_file() {
        if let Err(error) = compact::reconcile_pending(&summary) {
            eprintln!(
                "observe compaction recovery skipped {}: {error:#}",
                summary
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            );
        }
    }
    anyhow::ensure!(feed.is_file(), "No monitor session {name} for this game.");
    Ok(feed)
}

/// Replay a saved feed through the monitor's own mapping, as of now: the
/// cache and scan as they are, Auto fix collecting. Nothing is written.
pub(crate) fn replay_fixes(
    game: &Game,
    cfg: &Settings,
    (src, tgt): (&str, &str),
    feed: &Path,
) -> Result<(
    FixReplay,
    Option<std::sync::Arc<crate::pipeline::scan_memo::Scan>>,
)> {
    use std::io::{BufRead, BufReader};
    let coverage = CoverageActivity {
        game: GameRef::from(game),
        active: AtomicBool::new(false),
        context: CoverageContext::new(game, cfg, src, tgt)?,
    };
    let mut ledger = Ledger::new(src, tgt);
    ledger.fixes = Some(Vec::new());
    for line in BufReader::new(std::fs::File::open(feed)?).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        // A damaged row is skipped, as the live monitor would have.
        if let Ok(snapshot) = decode_snapshot(line.as_bytes()) {
            ledger.note_with_activity(&snapshot, Some(&coverage));
        }
    }
    let replay = FixReplay {
        untranslated: ledger.untranslated_count(),
        dropped: std::mem::take(&mut ledger.fix_drops),
        fixes: ledger.fixes.take().unwrap_or_default(),
    };
    Ok((replay, coverage.context.scan.clone()))
}

/// How far a saved feed has been read for its diagnostic sightings, and
/// what it held up to there. A feed normally only grows, so a later read of
/// the same feed decodes only the rows added since; if compaction replaces
/// the file (`FileRevision` or anchor change), it resets and re-reads from 0.
#[derive(Default)]
pub(super) struct FeedRead {
    offset: u64,
    revision: Option<crate::platform::FileRevision>,
    head: Vec<u8>,
    tail: Vec<u8>,
    runs: DrawRuns,
    /// Every measured sighting by key; the summary's diagnostic set picks
    /// from them when they are visited.
    sightings: BTreeMap<String, Seen>,
}

pub(super) static FEED_READS: std::sync::LazyLock<Mutex<HashMap<PathBuf, FeedRead>>> =
    std::sync::LazyLock::new(Mutex::default);

thread_local! {
    /// Rows decoded by [`visit_diagnostic_sightings`] on this thread: tests
    /// check a second read of the same feed decodes none of the old ones.
    static FEED_ROWS_DECODED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn feed_rows_decoded() -> u64 {
    FEED_ROWS_DECODED.with(std::cell::Cell::get)
}

pub(super) fn visit_diagnostic_sightings(
    feed: &Path,
    summary: &SessionSummary,
    mut visit: impl FnMut(String, Seen),
) -> Result<()> {
    use std::io::{BufRead, BufReader, Seek, SeekFrom};
    if summary.diagnostic.is_empty() {
        return Ok(());
    }
    let taken = FEED_READS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(feed);
    let current_rev = crate::platform::file_revision(feed)?;
    let mut read = taken.unwrap_or_default();
    let unchanged = read.offset > 0
        && read.offset == summary.bytes
        && read.revision.is_some()
        && read.revision == current_rev
        && current_rev.is_some_and(crate::platform::FileRevision::is_reliable);
    if !unchanged {
        let mut file = std::fs::File::open(feed)?;
        let replaced = read.revision.zip(current_rev).is_some_and(|(prev, curr)| {
            prev.is_reliable() && curr.is_reliable() && !prev.same_file(curr)
        });
        if read.offset > 0
            && (replaced
                || summary.bytes < read.offset
                || !matches_anchors(&mut file, read.offset, &read.head, &read.tail)?)
        {
            read = FeedRead::default();
        }
        if summary.bytes > read.offset {
            let started_at = read.offset;
            file.seek(SeekFrom::Start(started_at))?;
            let mut rows = BufReader::new(Read::by_ref(&mut file).take(summary.bytes - started_at));
            let mut line = Vec::new();
            loop {
                line.clear();
                let length = rows.read_until(b'\n', &mut line)?;
                if length == 0 {
                    break;
                }
                let text = std::str::from_utf8(&line)
                    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
                let text = text.strip_suffix('\n').unwrap_or(text);
                let text = text.strip_suffix('\r').unwrap_or(text);
                FEED_ROWS_DECODED.with(|rows| rows.set(rows.get() + 1));
                let mut snapshot = decode_snapshot(text.as_bytes())?;
                read.offset += length as u64;
                let FeedRead {
                    runs, sightings, ..
                } = &mut read;
                for prefix in runs.normalize(&mut snapshot) {
                    let key = string_key(&sighting_key(&prefix));
                    if sightings.get(&key).is_some_and(|seen| {
                        seen.kind == "drawn" || (seen.kind == "window" && seen.whence == "menu")
                    }) {
                        sightings.remove(&key);
                    }
                }
                for seen in measured_strings(&snapshot) {
                    let key = string_key(&sighting_key(&seen.text));
                    match sightings.entry(key) {
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            entry.insert(seen);
                        }
                        std::collections::btree_map::Entry::Occupied(mut entry) => {
                            let old = entry.get();
                            if old.file_hint.is_none()
                                && (seen.file_hint.is_some()
                                    || (old.kind == "drawn" && seen.kind != "drawn"))
                            {
                                entry.insert(seen);
                            }
                        }
                    }
                }
            }
            drop(rows);
            if read.offset > 0 {
                let anchor_len = read.offset.min(SIGHTING_ANCHOR_BYTES as u64) as usize;
                if started_at == 0 || read.head.len() < anchor_len {
                    read.head = read_slice(&mut file, 0, anchor_len)?;
                }
                let tail_start = read.offset - anchor_len as u64;
                read.tail = read_slice(&mut file, tail_start, anchor_len)?;
            }
            read.revision = crate::platform::file_revision(feed)?;
        } else {
            read.revision = current_rev;
        }
    }
    for (key, seen) in &read.sightings {
        if summary.diagnostic.contains(key) {
            visit(key.clone(), seen.clone());
        }
    }
    FEED_READS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(feed.to_path_buf(), read);
    Ok(())
}

/// Earlier untranslated draws still need a backstop after a successful play
/// session replaces the latest ledger with target-language sightings.
pub(crate) fn runtime_sightings(game: &Path, src: &str, tgt: &str) -> Result<BTreeSet<String>> {
    let mut sources = BTreeSet::new();
    for path in coverage_summaries(game, src, tgt)? {
        visit_diagnostic_sightings(
            &path.with_extension("jsonl"),
            &read_summary(&path)?,
            |_, seen| {
                sources.insert(seen.text.trim().to_owned());
            },
        )?;
    }
    Ok(sources)
}

pub(super) fn display_kind(kind: &str) -> bool {
    matches!(kind, "drawn" | "window" | "choice")
}

pub(super) fn draw_texts(body: &Value) -> impl Iterator<Item = String> + '_ {
    display_strings(body)
        .into_iter()
        .filter(|seen| display_kind(&seen.kind))
        .map(|seen| seen.text)
        // An assembled line can combine multiple calls. The backstop also
        // needs the original argument for one call, including edge spaces.
        .chain(
            body["drawn"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|draw| draw["t"].as_str().map(str::to_owned)),
        )
        .chain(
            body["visible"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["window"] == "message window")
                .filter_map(|row| row["t"].as_str())
                .filter(|text| text.contains(['\u{1b}', '\x0c']))
                .filter(|text| !crate::codes::text_key_only(text))
                .flat_map(crate::engine::mvmz::textfit::rich_display_spans)
                .map(str::to_owned),
        )
}

pub(super) fn bounded_display(text: &str) -> bool {
    text.chars().take(513).count() <= 512 && text.chars().any(char::is_alphabetic)
}

pub(crate) fn runtime_display(text: &str) -> bool {
    bounded_display(text) && crate::engine::mvmz::textfit::plain_display(text)
}

pub(crate) fn runtime_source_language(text: &str, src: &str, tgt: &str) -> bool {
    match crate::scriptcheck::observed_completeness(text, src, tgt) {
        "untranslated" => true,
        // The engine can insert an already translated actor name into source
        // prose. Several source-only letters distinguish that from a stray
        // glyph or punctuation in an otherwise translated label.
        "partial" => crate::scriptcheck::leftover_count(text, src, tgt) >= 4,
        "unknown" => runtime_abstention_fallback(text, src, tgt),
        _ => false,
    }
}

pub(crate) fn runtime_abstention_fallback(text: &str, src: &str, tgt: &str) -> bool {
    // Coverage abstains on brief labels. A draw can still supply a whole
    // short label in source-only writing, an anchored counter, or a counted
    // label (a floor, a turn): one source-only letter beside a number, with
    // no target-language writing.
    let leftover = crate::scriptcheck::leftover_count(text, src, tgt);
    (leftover >= 2
        || crate::engine::mvmz::textfit::single_count(text).is_some()
        || (leftover == 1 && text.chars().any(|ch| ch.is_ascii_digit())))
        && crate::scriptcheck::completeness(text, src, tgt) == "untranslated"
}

pub fn coverage_report(game: &Path, src: &str, tgt: &str) -> Result<Option<String>> {
    let Some((feed, summary)) = last_session(game, src, tgt)? else {
        return Ok(None);
    };
    let mut out = format!(
        "# RPGMrt coverage report v1\n{src} → {tgt} · {}\n",
        summary.measurement.summary()
    );
    if summary.diagnostic.is_empty() {
        out.push_str("\nNo unscanned text gaps found.\n");
    }
    let mut entries = BTreeMap::<String, Seen>::new();
    visit_diagnostic_sightings(&feed, &summary, |key, seen| {
        if entries
            .get(&key)
            .is_none_or(|old| old.file_hint.is_none() && seen.file_hint.is_some())
        {
            entries.insert(key, seen);
        }
    })?;
    for seen in entries.into_values() {
        out.push_str(&format!(
            "\n[{}] {}\n    {}\n",
            seen.kind,
            seen.text.trim(),
            seen.whence
        ));
        if let Some(hint) = seen.file_hint {
            out.push_str(&format!("    {hint}\n"));
        }
    }
    use std::io::{BufRead, BufReader};
    let original = Game::detect(&game.to_string_lossy())
        .ok()
        .map_or_else(String::new, |game| game.title);
    let cache = crate::cache::TranslationCache::for_game(game, src, tgt)?;
    let answer = cache.get(&original);
    let mut titles = BTreeSet::new();
    for line in BufReader::new(std::fs::File::open(&feed)?.take(summary.bytes)).lines() {
        let snapshot = decode_snapshot(line?.as_bytes())?;
        titles.extend(
            window_titles(&snapshot)
                .filter(|text| window_title_missed(text, src, tgt, &original, answer))
                .map(str::to_owned),
        );
    }
    for title in titles {
        out.push_str(&format!(
            "\n[window-title] {}\n    Desktop window title\n",
            title.trim()
        ));
    }
    Ok(Some(out))
}

pub fn report_game(path: &str, target: Option<&str>, save: Option<&Path>) -> Result<()> {
    let cfg = crate::config::try_load_config()?;
    let copy = workdir::read_source(Path::new(path))?;
    let original = copy
        .as_ref()
        .map(|marker| marker.original.to_string_lossy());
    let game = Game::detect(original.as_deref().unwrap_or(path))?;
    let src = crate::flow::effective_source_language(&cfg, None, &game.path)?.unwrap_or_default();
    let configured = crate::flow::target_language(&cfg);
    let tgt = target
        .or_else(|| copy.as_ref().and_then(|marker| marker.target.as_deref()))
        .unwrap_or(&configured);
    let report = coverage_report(&game.path, &src, tgt)?
        .context("no coverage session for this language pair")?;
    if let Some(path) = save {
        save_report(path, &report, &game.path)?;
    } else {
        print!("{report}");
    }
    Ok(())
}

pub fn save_report(path: &Path, report: &str, original: &Path) -> Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent.canonicalize()?;
    anyhow::ensure!(
        !parent.starts_with(original.canonicalize()?),
        "cannot save a report inside the original game"
    );
    let path = parent.join(path.file_name().context("missing report file name")?);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("could not create {}", path.display()))?;
    file.write_all(report.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_summary_raw_pins_version_and_parse_errors() {
        let dir = std::env::temp_dir().join(format!("rpgt-summary-pin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session-0001.json");

        let valid = SessionSummary {
            v: 1,
            measurement: Measurement::default(),
            diagnostic: BTreeSet::new(),
            bytes: 42,
            compacted: None,
        };
        std::fs::write(&path, serde_json::to_vec(&valid).unwrap()).unwrap();
        let (result, parses, map_parses) =
            crate::config::count_json_record_parses(|| read_summary_raw(&path));
        assert_eq!(result.unwrap(), valid);
        assert_eq!((parses, map_parses), (1, 0));

        // Missing version -> rejected by typed struct (missing field `v`)
        let mut without_v = serde_json::to_value(&valid).unwrap();
        without_v.as_object_mut().unwrap().remove("v");
        std::fs::write(&path, serde_json::to_vec(&without_v).unwrap()).unwrap();
        let err = read_summary_raw(&path).unwrap_err().to_string();
        assert!(err.contains("missing field `v`"), "unexpected error: {err}");

        // Newer format version (same schema and changed schema)
        let mut future = serde_json::to_value(&valid).unwrap();
        future["v"] = serde_json::json!(2);
        for payload in [serde_json::to_vec(&future).unwrap(), br#"{"v":2}"#.to_vec()] {
            std::fs::write(&path, payload).unwrap();
            let err = read_summary_raw(&path).unwrap_err().to_string();
            assert!(
                err.contains("unsupported coverage session version 2 (supports 1 through 1)"),
                "unexpected error: {err}"
            );
        }

        // Corrupt JSON
        std::fs::write(&path, b"{not json").unwrap();
        let err = read_summary_raw(&path).unwrap_err().to_string();
        assert!(
            err.contains("could not parse coverage session JSON record"),
            "unexpected error: {err}"
        );

        // Empty file
        std::fs::write(&path, b"").unwrap();
        let err = read_summary_raw(&path).unwrap_err().to_string();
        assert!(
            err.contains("could not parse coverage session JSON record"),
            "unexpected error: {err}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
