//! Background compaction for finished screen-monitor session histories.
//!
//! Before 4.1, `RPGMrtObserve.js` and `Collector::record` appended a full
//! snapshot four times per second even on an unchanged screen, leaving
//! multi-hundred-MB `session-*.jsonl` files. Compaction removes only pure
//! liveness beats and consecutive snapshots with identical content (the same
//! rule the recorder now applies to new rows), writes to a sibling temp file on the same
//! filesystem, re-reads both files to prove every reader produces identical
//! results, and only then atomically replaces the original and updates its
//! `session-*.json` byte offset.

use super::{
    decode_snapshot, draw_class, draw_plugin, draw_texts, has_active_sessions, has_event_payload,
    hash_json_value, is_screen_snapshot, is_session_active, measured_strings, name_box,
    read_summary_raw, sighting_key, snapshot_digests, snapshot_place, string_key, window_titles,
    DrawRuns, Seen, SessionSummary, COMPACT_VERSION,
};
use anyhow::{Context, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

const PENDING_VERSION: u64 = 1;

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
struct PendingCompaction {
    v: u64,
    /// New committed byte offset to write into `session-*.json`.
    bytes: u64,
    /// Total byte length of the compacted `session-*.jsonl`.
    feed_len: u64,
    /// Lowercase hex SHA-256 of the compacted `session-*.jsonl`.
    feed_sha256: String,
    /// Basename of the sibling temp file staged in the same directory.
    temp_name: String,
}

fn pending_path(summary_path: &Path) -> Option<PathBuf> {
    let dir = summary_path.parent()?;
    let stem = summary_path.file_stem()?.to_str()?;
    Some(dir.join(format!(".compact-pending-{stem}.json")))
}

fn is_safe_temp_name(name: &str) -> bool {
    name.starts_with(".compact-")
        && name.ends_with(".tmp")
        && !name.contains(['/', '\\'])
        && name != "."
        && name != ".."
}

fn hex_sha256(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex_sha256(&hasher.finalize()))
}

fn remove_if_exists(path: &Path) {
    let _ = fs::remove_file(path);
}

/// Finish or roll back an interrupted compaction for `summary_path`.
///
/// Called at the start of every compaction pass and before any reader uses
/// that session. Never deletes or truncates a feed file.
pub(crate) fn reconcile_pending(summary_path: &Path) -> Result<()> {
    let Some(pending_file) = pending_path(summary_path) else {
        return Ok(());
    };
    let raw = match fs::read(&pending_file) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let feed_path = summary_path.with_extension("jsonl");
    if is_session_active(&feed_path)? {
        return Ok(());
    }
    let pending: PendingCompaction = crate::config::parse_json_record_as(
        &raw,
        "pending compaction",
        PENDING_VERSION,
        |pending: &PendingCompaction| pending.v,
    )?;

    let feed_matches = match fs::metadata(&feed_path) {
        Ok(meta) if meta.len() == pending.feed_len => {
            sha256_file(&feed_path)? == pending.feed_sha256
        }
        Ok(_) => false,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };

    if feed_matches {
        // Crash happened after renaming the compacted feed over the original
        // and before rewriting the summary: finish the summary update now.
        let summary = read_summary_raw(summary_path)?;
        let updated = SessionSummary {
            bytes: pending.bytes,
            compacted: Some(COMPACT_VERSION),
            ..summary
        };
        crate::config::atomic_write(summary_path, &serde_json::to_vec(&updated)?)?;
    }

    // In both cases (completed recovery or crash before rename), clean up any
    // leftover sibling temp file and remove the pending record.
    if let Some(dir) = summary_path.parent() {
        if is_safe_temp_name(&pending.temp_name) {
            remove_if_exists(&dir.join(&pending.temp_name));
        }
    }
    remove_if_exists(&pending_file);
    Ok(())
}

/// Summary of compacting all sessions for one hashed game folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GameCompactionReport {
    pub folder_hash: String,
    pub sessions_checked: usize,
    pub sessions_compacted: usize,
    pub sessions_already_compacted: usize,
    pub sessions_skipped: usize,
    pub sessions_mismatched: usize,
    pub sessions_errored: usize,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub rows_before: u64,
    pub rows_after: u64,
    pub reader_equal: bool,
}

/// Summary of compacting an entire `observe/coverage/` root.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactionReport {
    pub games: Vec<GameCompactionReport>,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub rows_before: u64,
    pub rows_after: u64,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SessionCompactOutcome {
    AlreadyCompacted {
        bytes: u64,
    },
    MarkedCompacted {
        bytes: u64,
        rows: u64,
    },
    Compacted {
        bytes_before: u64,
        bytes_after: u64,
        rows_before: u64,
        rows_after: u64,
    },
    SkippedActive,
    SkippedLocked,
    SkippedMissing,
    ProofMismatch(String),
}

struct TempGuard(Option<PathBuf>);

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn path(&self) -> &Path {
        self.0.as_deref().expect("temp guard path")
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReplayDrawEvent {
    Seen {
        text: String,
        plugin: Option<String>,
        draw_class: Option<String>,
        scene: Option<String>,
        map: Option<usize>,
        speaker: Option<String>,
    },
    Superseded(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReplayMeasuredEvent {
    Seen {
        text: String,
        kind: String,
        whence: String,
        file_hint: Option<String>,
        scene: Option<String>,
        map: Option<usize>,
        speaker: Option<String>,
        plugin: Option<String>,
    },
    Superseded(String),
}

#[derive(Debug, PartialEq)]
struct SessionProof {
    /// Exact output of `SightingsMemo` / `drawn_sightings` over `0..committed_limit`.
    drawn_sightings: BTreeSet<String>,
    drawn_removed: BTreeSet<String>,
    /// Exact output of `visit_diagnostic_sightings` (`runtime_sightings` and
    /// `coverage_report` diagnostic entries) over `0..committed_limit`.
    diagnostic_sightings: BTreeMap<String, Seen>,
    /// Exact window titles read by `coverage_report` over `0..committed_limit`.
    window_titles: BTreeSet<String>,
    /// Exact ordered replay events for `replay_fixes` (`autofix::explain`) over
    /// the entire file.
    replay_draws: Vec<ReplayDrawEvent>,
    replay_measured_order: Vec<ReplayMeasuredEvent>,
    replay_measured_final: BTreeMap<String, Seen>,
    /// SHA-256 digest of all non-screen event payloads (`src`, `scripts`, `log`,
    /// `overflow`, `comments`, `sites`) in order, preserving `--learn` and
    /// diagnostic evidence.
    event_payload_digest: [u8; 32],
}

#[derive(Default)]
struct ProofCollector {
    runs: DrawRuns,
    drawn_sightings: BTreeSet<String>,
    drawn_removed: BTreeSet<String>,

    diagnostic_sightings: BTreeMap<String, Seen>,
    window_titles: BTreeSet<String>,

    replay_checked_draws: HashSet<String>,
    replay_draws: Vec<ReplayDrawEvent>,
    replay_identities: HashMap<String, String>,
    replay_entries: BTreeMap<String, (Seen, bool)>,
    replay_measured_order: Vec<ReplayMeasuredEvent>,

    event_hasher: Sha256,
}

impl ProofCollector {
    /// Feed one decoded snapshot into all reader projections without cloning
    /// the JSON tree. Returns whether `DrawRuns::normalize` superseded any
    /// prefix on this row.
    fn push(&mut self, mut snapshot: Value, in_committed_prefix: bool) -> bool {
        if in_committed_prefix {
            self.window_titles
                .extend(window_titles(&snapshot).map(str::to_owned));
        }
        self.push_event_payloads(&snapshot);

        let superseded = self.runs.normalize(&mut snapshot);
        let had_superseded = !superseded.is_empty();
        let draws: Vec<String> = draw_texts(&snapshot).collect();
        let measured = measured_strings(&snapshot);

        if in_committed_prefix {
            // 1. SightingsMemo / drawn_sightings projection
            for prefix in &superseded {
                self.drawn_sightings.remove(prefix);
                self.drawn_removed.insert(prefix.clone());
            }
            self.drawn_sightings.extend(
                draws
                    .iter()
                    .filter(|text| text.chars().any(char::is_alphabetic))
                    .cloned(),
            );

            // 2. visit_diagnostic_sightings / runtime_sightings / coverage_report projection
            for prefix in &superseded {
                let key = string_key(&sighting_key(prefix));
                if self.diagnostic_sightings.get(&key).is_some_and(|seen| {
                    seen.kind == "drawn" || (seen.kind == "window" && seen.whence == "menu")
                }) {
                    self.diagnostic_sightings.remove(&key);
                }
            }
            for seen in &measured {
                let key = string_key(&sighting_key(&seen.text));
                match self.diagnostic_sightings.entry(key) {
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        entry.insert(seen.clone());
                    }
                    std::collections::btree_map::Entry::Occupied(mut entry) => {
                        let old = entry.get();
                        if old.file_hint.is_none()
                            && (seen.file_hint.is_some()
                                || (old.kind == "drawn" && seen.kind != "drawn"))
                        {
                            entry.insert(seen.clone());
                        }
                    }
                }
            }
        }

        // 3. replay_fixes projection (full file)
        for prefix in superseded {
            let identity = sighting_key(&prefix);
            if self
                .replay_entries
                .get(self.replay_identities.get(&identity).unwrap_or(&prefix))
                .is_some_and(|(seen, provisional)| seen.kind != "drawn" && !provisional)
            {
                continue;
            }
            if self.replay_checked_draws.remove(&prefix) {
                self.replay_draws.push(ReplayDrawEvent::Superseded(prefix));
            }
            if let Some(text) = self.replay_identities.get(&identity).cloned() {
                if self
                    .replay_entries
                    .get(&text)
                    .is_some_and(|(seen, provisional)| seen.kind == "drawn" || *provisional)
                {
                    self.replay_entries.remove(&text);
                    self.replay_identities.remove(&identity);
                    self.replay_measured_order
                        .push(ReplayMeasuredEvent::Superseded(text));
                }
            }
        }

        let (scene, map) = snapshot_place(&snapshot);
        let speaker = name_box(&snapshot);

        for text in draws {
            if self.replay_checked_draws.insert(text.clone()) {
                self.replay_draws.push(ReplayDrawEvent::Seen {
                    plugin: draw_plugin(&snapshot, &text),
                    draw_class: draw_class(&snapshot, &text),
                    scene: scene.clone(),
                    map,
                    speaker: speaker.clone(),
                    text,
                });
            }
        }

        for s in measured {
            let text = s.text.trim().to_string();
            if text.is_empty() || crate::codes::text_key_only(&text) {
                continue;
            }
            let provisional = s.kind == "window" && s.whence == "menu" && s.file_hint.is_none();
            let identity = sighting_key(&text);
            let previous = self
                .replay_identities
                .entry(identity)
                .or_insert_with(|| text.clone());
            match self.replay_entries.get_mut(previous) {
                Some((rec, rec_provisional)) => {
                    *rec_provisional &= provisional;
                    if (rec.whence.is_empty() && !s.whence.is_empty())
                        || (rec.file_hint.is_none() && s.file_hint.is_some())
                    {
                        rec.whence = s.whence;
                    }
                    if rec.file_hint.is_none() {
                        rec.file_hint = s.file_hint;
                    }
                    if rec.file_hint.is_some() || (rec.kind == "drawn" && s.kind != "drawn") {
                        rec.kind = s.kind;
                    }
                }
                None => {
                    let plugin = draw_plugin(&snapshot, &text);
                    self.replay_measured_order.push(ReplayMeasuredEvent::Seen {
                        text: text.clone(),
                        kind: s.kind.clone(),
                        whence: s.whence.clone(),
                        file_hint: s.file_hint.clone(),
                        scene: scene.clone(),
                        map,
                        speaker: speaker.clone(),
                        plugin,
                    });
                    self.replay_entries.insert(
                        text,
                        (
                            Seen {
                                text: s.text,
                                kind: s.kind,
                                whence: s.whence,
                                file_hint: s.file_hint,
                            },
                            provisional,
                        ),
                    );
                }
            }
        }
        had_superseded
    }

    fn push_event_payloads(&mut self, v: &Value) {
        if !has_event_payload(v) {
            return;
        }
        for key in ["src", "scripts", "log", "overflow", "sites", "comments"] {
            if let Some(val) = v.get(key) {
                self.event_hasher.update((key.len() as u64).to_le_bytes());
                self.event_hasher.update(key.as_bytes());
                hash_json_value(&mut self.event_hasher, val);
            }
        }
    }

    fn finish(self) -> SessionProof {
        let replay_measured_final = self
            .replay_entries
            .into_iter()
            .map(|(k, (seen, _))| (k, seen))
            .collect();
        SessionProof {
            drawn_sightings: self.drawn_sightings,
            drawn_removed: self.drawn_removed,
            diagnostic_sightings: self.diagnostic_sightings,
            window_titles: self.window_titles,
            replay_draws: self.replay_draws,
            replay_measured_order: self.replay_measured_order,
            replay_measured_final,
            event_payload_digest: self.event_hasher.finalize().into(),
        }
    }
}

fn diff_proofs(expected: &SessionProof, actual: &SessionProof) -> Option<String> {
    let mut diffs = Vec::new();
    if expected.drawn_sightings != actual.drawn_sightings
        || expected.drawn_removed != actual.drawn_removed
    {
        diffs.push("drawn_sightings");
    }
    if expected.diagnostic_sightings != actual.diagnostic_sightings {
        diffs.push("diagnostic_sightings");
    }
    if expected.window_titles != actual.window_titles {
        diffs.push("window_titles");
    }
    if expected.replay_draws != actual.replay_draws
        || expected.replay_measured_order != actual.replay_measured_order
        || expected.replay_measured_final != actual.replay_measured_final
    {
        diffs.push("replay_fixes");
    }
    if expected.event_payload_digest != actual.event_payload_digest {
        diffs.push("event_payloads");
    }
    if diffs.is_empty() {
        None
    } else {
        Some(format!("reader mismatch: {}", diffs.join(", ")))
    }
}

fn read_proof_and_sha256(path: &Path, committed_limit: u64) -> Result<(SessionProof, String)> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut proof = ProofCollector::default();
    let mut hasher = Sha256::new();
    let mut line = Vec::new();
    let mut pos = 0u64;
    loop {
        line.clear();
        let len = reader.read_until(b'\n', &mut line)?;
        if len == 0 {
            break;
        }
        hasher.update(&line);
        let end = pos + len as u64;
        anyhow::ensure!(
            pos >= committed_limit || end <= committed_limit,
            "snapshot row straddles committed summary offset"
        );
        let in_committed = end <= committed_limit;
        let text = std::str::from_utf8(&line)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        let text = text.strip_suffix('\n').unwrap_or(text);
        let text = text.strip_suffix('\r').unwrap_or(text);
        let snapshot = decode_snapshot(text.as_bytes())?;
        proof.push(snapshot, in_committed);
        pos = end;
    }
    Ok((proof.finish(), hex_sha256(&hasher.finalize())))
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum CrashInjection {
    None,
    BeforeRename,
    AfterRename,
}

#[cfg(test)]
thread_local! {
    static INJECT_PROOF_MISMATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static INJECT_CRASH: std::cell::Cell<CrashInjection> = const { std::cell::Cell::new(CrashInjection::None) };
}

#[cfg(test)]
pub(crate) fn with_injected_proof_mismatch<T>(f: impl FnOnce() -> T) -> T {
    INJECT_PROOF_MISMATCH.with(|flag| flag.set(true));
    let result = f();
    INJECT_PROOF_MISMATCH.with(|flag| flag.set(false));
    result
}

#[cfg(test)]
fn with_injected_crash<T>(mode: CrashInjection, f: impl FnOnce() -> T) -> T {
    INJECT_CRASH.with(|flag| flag.set(mode));
    let result = f();
    INJECT_CRASH.with(|flag| flag.set(CrashInjection::None));
    result
}

fn create_sibling_temp(dir: &Path) -> Result<(TempGuard, File)> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    loop {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(".compact-{}-{id}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((TempGuard::new(path), file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("could not create {}", path.display()))
            }
        }
    }
}

/// Compact one finished coverage session (`session-*.json` + `session-*.jsonl`).
pub(crate) fn compact_session(summary_path: &Path) -> Result<SessionCompactOutcome> {
    let feed_path = summary_path.with_extension("jsonl");
    if !feed_path.is_file() {
        return Ok(SessionCompactOutcome::SkippedMissing);
    }
    if is_session_active(&feed_path)? {
        return Ok(SessionCompactOutcome::SkippedActive);
    }

    reconcile_pending(summary_path)?;

    let summary = read_summary_raw(summary_path)?;
    let orig_len = fs::metadata(&feed_path)?.len();
    if summary.compacted.is_some_and(|v| v >= COMPACT_VERSION) && summary.bytes <= orig_len {
        return Ok(SessionCompactOutcome::AlreadyCompacted { bytes: orig_len });
    }
    if summary.bytes > orig_len {
        anyhow::bail!(
            "summary committed offset ({}) exceeds feed length ({orig_len})",
            summary.bytes
        );
    }

    // Use the existing file lock on `session-*.jsonl` (same lock `append_jsonl`
    // acquires) in non-blocking mode so we never block or touch a file another
    // process has locked.
    let feed_file = match OpenOptions::new().read(true).write(true).open(&feed_path) {
        Ok(file) => file,
        Err(error)
            if error.kind() == std::io::ErrorKind::PermissionDenied
                || crate::platform::is_sharing_error(&error) =>
        {
            return Ok(SessionCompactOutcome::SkippedLocked);
        }
        Err(error) => return Err(error.into()),
    };
    match feed_file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(SessionCompactOutcome::SkippedLocked),
        Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
    }

    let orig_rev = crate::platform::file_revision(&feed_path)?;
    let dir = feed_path
        .parent()
        .context("coverage feed has no parent directory")?;
    let (mut tmp_guard, tmp_file) = create_sibling_temp(dir)?;
    let mut writer = BufWriter::new(tmp_file);

    let mut orig_proof = ProofCollector::default();
    let mut last_screen: Option<[u8; 32]> = None;
    let mut last_drawn: Option<[u8; 32]> = None;
    let mut last_kept_tick: Option<u64> = None;
    let mut last_had_superseded = false;

    let mut rows_before = 0u64;
    let mut rows_after = 0u64;
    let mut new_committed_bytes = 0u64;
    let mut new_total_bytes = 0u64;

    {
        let mut reader = BufReader::new(&feed_file);
        let mut line = Vec::new();
        let mut pos = 0u64;
        loop {
            line.clear();
            let len = reader.read_until(b'\n', &mut line)?;
            if len == 0 {
                break;
            }
            let end = pos + len as u64;
            anyhow::ensure!(
                pos >= summary.bytes || end <= summary.bytes,
                "snapshot row straddles committed summary offset"
            );
            let in_committed = end <= summary.bytes;
            let text = std::str::from_utf8(&line)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
            let trimmed = text.strip_suffix('\n').unwrap_or(text);
            let trimmed = trimmed.strip_suffix('\r').unwrap_or(trimmed);
            let v = decode_snapshot(trimmed.as_bytes())?;

            let is_screen = is_screen_snapshot(&v);
            let has_event = has_event_payload(&v);
            let (screen_digest, drawn_digest) = if is_screen {
                let (screen, drawn) = snapshot_digests(&v);
                (Some(screen), drawn)
            } else {
                (None, None)
            };
            let tick = v.get("tick").and_then(Value::as_u64);

            let had_superseded = orig_proof.push(v, in_committed);
            rows_before += 1;

            // Keep a snapshot with non-empty drawn/lines if `tick` is absent or
            // advanced past DrawRuns' 8-frame slot expiry window so slot aging
            // stays identical. Also keep the first quiet frame after a drawn
            // frame (`last_drawn == drawn_digest`) or after a supersession so
            // `DrawRuns::normalize` filters `visible` identically on both feeds.
            let draw_window_expired = drawn_digest.is_some()
                && match (last_kept_tick, tick) {
                    (Some(prev), Some(curr)) if curr > prev => curr - prev > 8,
                    _ => true,
                };
            let pure_beat = is_screen
                && !has_event
                && !draw_window_expired
                && !last_had_superseded
                && last_screen == screen_digest
                && last_drawn == drawn_digest;

            if !pure_beat {
                if is_screen {
                    last_screen = screen_digest;
                    last_drawn = drawn_digest;
                }
                last_kept_tick = tick;
                last_had_superseded = had_superseded;
                writer.write_all(&line)?;
                rows_after += 1;
                new_total_bytes += len as u64;
                if in_committed {
                    new_committed_bytes += len as u64;
                }
            }
            pos = end;
        }
    }

    // If nothing was dropped, mark the summary compacted without replacing the
    // feed file so incremental readers do not need to re-read it.
    if rows_after == rows_before && new_total_bytes == orig_len {
        drop(writer);
        drop(tmp_guard);
        if is_session_active(&feed_path)? || crate::platform::file_revision(&feed_path)? != orig_rev
        {
            return Ok(SessionCompactOutcome::SkippedActive);
        }
        let updated = SessionSummary {
            compacted: Some(COMPACT_VERSION),
            ..summary
        };
        crate::config::atomic_write(summary_path, &serde_json::to_vec(&updated)?)?;
        return Ok(SessionCompactOutcome::MarkedCompacted {
            bytes: orig_len,
            rows: rows_before,
        });
    }

    let tmp_file = writer.into_inner()?;
    tmp_file.sync_all()?;
    drop(tmp_file);

    // Re-read the compacted sibling from disk and prove every reader returns
    // identical results before touching the original, hashing it in the same
    // pass for crash recovery.
    let expected = orig_proof.finish();
    #[cfg_attr(not(test), allow(unused_mut))]
    let (mut actual, feed_sha256) = read_proof_and_sha256(tmp_guard.path(), new_committed_bytes)?;

    #[cfg(test)]
    if INJECT_PROOF_MISMATCH.with(std::cell::Cell::get) {
        actual
            .drawn_sightings
            .insert("__injected_mismatch__".into());
    }

    if let Some(reason) = diff_proofs(&expected, &actual) {
        eprintln!(
            "observe compaction skipped {}: {reason}",
            feed_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        );
        return Ok(SessionCompactOutcome::ProofMismatch(reason));
    }

    if is_session_active(&feed_path)? || crate::platform::file_revision(&feed_path)? != orig_rev {
        return Ok(SessionCompactOutcome::SkippedActive);
    }

    // Stage a versioned pending record beside the session before replacing the
    // feed so a crash or power loss before or after the rename is recoverable.
    let pending_file = pending_path(summary_path).context("summary path has no file stem")?;
    let temp_name = tmp_guard
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .context("compaction temp file has no UTF-8 name")?
        .to_owned();
    let pending = PendingCompaction {
        v: PENDING_VERSION,
        bytes: new_committed_bytes,
        feed_len: new_total_bytes,
        feed_sha256,
        temp_name,
    };
    crate::config::atomic_write(&pending_file, &serde_json::to_vec(&pending)?)?;
    let mut pending_guard = TempGuard::new(pending_file.clone());

    #[cfg(test)]
    if INJECT_CRASH.with(std::cell::Cell::get) == CrashInjection::BeforeRename {
        // Simulate abrupt crash before rename: leave both the temp file and
        // pending record on disk for recovery to clean up.
        tmp_guard.disarm();
        pending_guard.disarm();
        anyhow::bail!("injected crash before rename");
    }

    // Release our handle before rename so Windows can replace the target file
    // atomically. If another process holds the file open on Windows, rename
    // fails with a sharing error and the guards clean up both temp and pending.
    drop(feed_file);

    match fs::rename(tmp_guard.path(), &feed_path) {
        Ok(()) => {
            tmp_guard.disarm();
        }
        Err(error)
            if error.kind() == std::io::ErrorKind::PermissionDenied
                || crate::platform::is_sharing_error(&error) =>
        {
            return Ok(SessionCompactOutcome::SkippedLocked);
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "could not replace {} with {}",
                    feed_path.display(),
                    tmp_guard.path().display()
                )
            });
        }
    }

    #[cfg(test)]
    if INJECT_CRASH.with(std::cell::Cell::get) == CrashInjection::AfterRename {
        // Simulate abrupt crash after rename and before summary rewrite: leave
        // the pending record on disk so the next pass or reader recovers it.
        pending_guard.disarm();
        anyhow::bail!("injected crash after rename");
    }

    let updated = SessionSummary {
        bytes: new_committed_bytes,
        compacted: Some(COMPACT_VERSION),
        ..summary
    };
    if let Err(error) = crate::config::atomic_write(summary_path, &serde_json::to_vec(&updated)?) {
        // Keep the pending record on disk so the next reader/pass can finish
        // updating the summary to match the already-replaced feed.
        pending_guard.disarm();
        return Err(error);
    }
    drop(pending_guard);

    Ok(SessionCompactOutcome::Compacted {
        bytes_before: orig_len,
        bytes_after: new_total_bytes,
        rows_before,
        rows_after,
    })
}

/// Compact all finished, uncompacted session files under `root`
/// (typically `HOME/observe/coverage`).
pub fn compact_coverage_root(root: &Path) -> Result<CompactionReport> {
    compact_coverage_root_inner(root, false)
}

fn compact_coverage_root_inner(root: &Path, yield_when_busy: bool) -> Result<CompactionReport> {
    let started = Instant::now();
    let mut report = CompactionReport::default();
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(report),
        Err(error) => return Err(error.into()),
    };

    let mut game_dirs: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.is_dir() {
            game_dirs.push(path);
        }
    }
    game_dirs.sort();

    for game_dir in game_dirs {
        let folder_hash = game_dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut game_report = GameCompactionReport {
            folder_hash,
            reader_equal: true,
            ..GameCompactionReport::default()
        };

        let Ok(pair_entries) = fs::read_dir(&game_dir) else {
            continue;
        };
        let mut pair_dirs: Vec<PathBuf> = pair_entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        pair_dirs.sort();

        for pair_dir in pair_dirs {
            let Ok(files) = fs::read_dir(&pair_dir) else {
                continue;
            };
            let mut summaries: Vec<PathBuf> = files
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .is_some_and(|name| name.to_string_lossy().starts_with("session-"))
                        && path.extension().is_some_and(|ext| ext == "json")
                })
                .collect();
            summaries.sort();

            for summary_path in summaries {
                if yield_when_busy {
                    wait_while_busy();
                }
                game_report.sessions_checked += 1;
                match compact_session(&summary_path) {
                    Ok(SessionCompactOutcome::AlreadyCompacted { bytes }) => {
                        game_report.sessions_already_compacted += 1;
                        game_report.bytes_before += bytes;
                        game_report.bytes_after += bytes;
                    }
                    Ok(SessionCompactOutcome::MarkedCompacted { bytes, rows }) => {
                        game_report.sessions_compacted += 1;
                        game_report.bytes_before += bytes;
                        game_report.bytes_after += bytes;
                        game_report.rows_before += rows;
                        game_report.rows_after += rows;
                    }
                    Ok(SessionCompactOutcome::Compacted {
                        bytes_before,
                        bytes_after,
                        rows_before,
                        rows_after,
                    }) => {
                        game_report.sessions_compacted += 1;
                        game_report.bytes_before += bytes_before;
                        game_report.bytes_after += bytes_after;
                        game_report.rows_before += rows_before;
                        game_report.rows_after += rows_after;
                    }
                    Ok(
                        SessionCompactOutcome::SkippedActive
                        | SessionCompactOutcome::SkippedLocked
                        | SessionCompactOutcome::SkippedMissing,
                    ) => {
                        game_report.sessions_skipped += 1;
                    }
                    Ok(SessionCompactOutcome::ProofMismatch(_)) => {
                        game_report.sessions_mismatched += 1;
                        game_report.reader_equal = false;
                    }
                    Err(error) => {
                        game_report.sessions_errored += 1;
                        game_report.reader_equal = false;
                        eprintln!(
                            "observe compaction error on {}: {error:#}",
                            summary_path
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_default()
                        );
                    }
                }
            }
        }

        if game_report.sessions_checked > 0 {
            report.bytes_before += game_report.bytes_before;
            report.bytes_after += game_report.bytes_after;
            report.rows_before += game_report.rows_before;
            report.rows_after += game_report.rows_after;
            report.games.push(game_report);
        }
    }

    report.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(report)
}

static COMPACT_RUNNING: AtomicBool = AtomicBool::new(false);
static COMPACT_AGAIN: AtomicBool = AtomicBool::new(false);
static GUI_PAUSED: AtomicBool = AtomicBool::new(false);
static PAUSE_WAKE: LazyLock<(Mutex<()>, Condvar)> = LazyLock::new(Default::default);

/// Signal whether Play, Translate, or Auto fix is active in the GUI so the
/// background compaction thread pauses between sessions.
pub fn set_compaction_paused(paused: bool) {
    let was_paused = GUI_PAUSED.swap(paused, Ordering::AcqRel);
    if was_paused && !paused {
        let _guard = PAUSE_WAKE.0.lock().unwrap_or_else(|p| p.into_inner());
        PAUSE_WAKE.1.notify_all();
    }
}

fn is_busy() -> bool {
    GUI_PAUSED.load(Ordering::Acquire) || has_active_sessions() || crate::llm::has_in_flight()
}

fn wait_while_busy() {
    while is_busy() {
        let guard = PAUSE_WAKE.0.lock().unwrap_or_else(|p| p.into_inner());
        if !is_busy() {
            break;
        }
        let _ = PAUSE_WAKE.1.wait_timeout(guard, Duration::from_millis(500));
    }
}

/// Run history compaction on a detached background thread at idle CPU/I/O
/// priority so it never competes with Play, Translate, or Auto fix. Concurrent
/// calls coalesce into one extra pass.
pub fn compact_all_in_background() {
    if COMPACT_RUNNING.swap(true, Ordering::AcqRel) {
        COMPACT_AGAIN.store(true, Ordering::Release);
        return;
    }
    let root = crate::config::app_dir().join("observe").join("coverage");
    let spawned = std::thread::Builder::new()
        .name("observe-compact".into())
        .spawn(move || {
            crate::platform::set_background_thread_priority();
            loop {
                COMPACT_AGAIN.store(false, Ordering::Release);
                if let Err(error) = compact_coverage_root_inner(&root, true) {
                    eprintln!("observe background compaction failed: {error:#}");
                }
                if !COMPACT_AGAIN.swap(false, Ordering::AcqRel) {
                    COMPACT_RUNNING.store(false, Ordering::Release);
                    if COMPACT_AGAIN.swap(false, Ordering::AcqRel)
                        && !COMPACT_RUNNING.swap(true, Ordering::AcqRel)
                    {
                        continue;
                    }
                    break;
                }
            }
        });
    if spawned.is_err() {
        COMPACT_RUNNING.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::Game;
    use crate::observe::{
        coverage_dir, coverage_report, drawn_sightings, read_summary, replay_fixes,
        runtime_sightings, sighting_key, string_key, Collector, Measurement, SightingsMemo,
    };
    use serde_json::json;

    fn test_game(root: &Path) -> Game {
        let data = root.join("data");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(root.join("js")).unwrap();
        fs::write(root.join("js/rmmz_core.js"), "// synthetic MZ core").unwrap();
        fs::write(
            data.join("System.json"),
            r#"{"gameTitle":"Test","locale":"ja_JP"}"#,
        )
        .unwrap();
        fs::write(data.join("MapInfos.json"), r#"[null]"#).unwrap();
        Game::detect(&root.to_string_lossy()).unwrap()
    }

    fn write_raw_session(
        dir: &Path,
        name: &str,
        rows: &[Value],
        diagnostic: BTreeSet<String>,
        committed_rows: usize,
    ) -> (PathBuf, PathBuf) {
        fs::create_dir_all(dir).unwrap();
        let feed = dir.join(format!("{name}.jsonl"));
        let summary_path = dir.join(format!("{name}.json"));
        let mut raw = String::new();
        let mut committed_bytes = 0u64;
        for (i, row) in rows.iter().enumerate() {
            let line = format!("{}\n", serde_json::to_string(row).unwrap());
            raw.push_str(&line);
            if i < committed_rows {
                committed_bytes = raw.len() as u64;
            }
        }
        fs::write(&feed, &raw).unwrap();
        let summary = SessionSummary {
            v: 1,
            measurement: Measurement {
                distinct: 3,
                judged: 3,
                untranslated: 2,
            },
            diagnostic,
            bytes: committed_bytes,
            compacted: None,
        };
        fs::write(&summary_path, serde_json::to_vec(&summary).unwrap()).unwrap();
        (feed, summary_path)
    }

    fn sample_rows_with_beats() -> Vec<Value> {
        let mut rows = Vec::new();
        // Growing draw at one bitmap slot (prefix should be superseded by DrawRuns).
        rows.push(json!({
            "v": 3,
            "tick": 1,
            "playtime": 1,
            "scene": "Scene_Map",
            "mapId": 1,
            "rendered_windows": true,
            "window_title": "森の物語",
            "windows": [],
            "visible": [{"route": "bitmap", "window": "Window_Custom", "t": "冒険の"}],
            "drawn": [{"w": "Window_Custom", "b": 1, "x": 10, "y": 20, "t": "冒険の"}],
            "lines": [{"w": "Window_Custom", "bitmap": 1, "x": 10, "y": 20, "t": "冒険の"}],
            "src": [],
            "scripts": [],
            "log": [],
            "overflow": []
        }));
        rows.push(json!({
            "v": 3,
            "tick": 2,
            "playtime": 1,
            "scene": "Scene_Map",
            "mapId": 1,
            "rendered_windows": true,
            "window_title": "森の物語",
            "windows": [],
            "visible": [{"route": "bitmap", "window": "Window_Custom", "t": "冒険の始まり"}],
            "drawn": [{"w": "Window_Custom", "b": 1, "x": 10, "y": 20, "t": "冒険の始まり"}],
            "lines": [{"w": "Window_Custom", "bitmap": 1, "x": 10, "y": 20, "t": "冒険の始まり"}],
            "src": [],
            "scripts": [],
            "log": [],
            "overflow": []
        }));
        // 30 pure liveness beats on the same unchanged screen.
        for tick in 3..=32 {
            rows.push(json!({
                "v": 3,
                "tick": tick,
                "playtime": tick / 4,
                "scene": "Scene_Map",
                "mapId": 1,
                "rendered_windows": true,
                "window_title": "森の物語",
                "windows": [],
                "visible": [{"route": "bitmap", "window": "Window_Custom", "t": "冒険の始まり"}],
                "drawn": [],
                "lines": [],
                "src": [],
                "scripts": [],
                "log": [],
                "overflow": []
            }));
        }
        // A row with an event payload on the same screen must be kept.
        rows.push(json!({
            "v": 3,
            "tick": 33,
            "playtime": 8,
            "scene": "Scene_Map",
            "mapId": 1,
            "rendered_windows": true,
            "window_title": "森の物語",
            "windows": [],
            "visible": [{"route": "bitmap", "window": "Window_Custom", "t": "冒険の始まり"}],
            "drawn": [],
            "lines": [],
            "src": [{"k": "show_text", "t": "森の奥へ進もう。"}],
            "scripts": [],
            "log": [],
            "overflow": []
        }));
        // Scene change with a new untranslated label + 20 repeated identical snapshots.
        for tick in 34..=53 {
            rows.push(json!({
                "v": 3,
                "tick": tick,
                "playtime": tick / 4,
                "scene": "Scene_Menu",
                "mapId": 1,
                "rendered_windows": true,
                "window_title": "森の物語",
                "windows": [],
                "visible": [{"route": "bitmap", "window": "Window_Status", "t": "装備を確認する"}],
                "drawn": [{"w": "Window_Status", "b": 2, "x": 4, "y": 4, "t": "装備を確認する"}],
                "lines": [{"w": "Window_Status", "bitmap": 2, "x": 4, "y": 4, "t": "装備を確認する"}],
                "src": [],
                "scripts": [],
                "log": [],
                "overflow": []
            }));
        }
        rows
    }

    #[test]
    fn compaction_shrinks_beats_and_repeated_snapshots_with_identical_reader_outputs() {
        let _home = crate::runtime::tests::TestHome::new();
        let game_root = _home.path().join("game");
        let game = test_game(&game_root);
        let (src, tgt) = ("Japanese", "English");
        let cfg = crate::config::defaults();
        let cov_dir = coverage_dir(&game.path, src, tgt).unwrap();

        let rows = sample_rows_with_beats();
        let diagnostic: BTreeSet<String> = [
            string_key(&sighting_key("冒険の始まり")),
            string_key(&sighting_key("装備を確認する")),
        ]
        .into_iter()
        .collect();
        let (feed_path, summary_path) =
            write_raw_session(&cov_dir, "session-0001", &rows, diagnostic, rows.len());

        let sightings_before = drawn_sightings(&game, src, tgt).unwrap();
        let runtime_before = runtime_sightings(&game.path, src, tgt).unwrap();
        let report_before = coverage_report(&game.path, src, tgt).unwrap().unwrap();
        let (replay_before, _) = replay_fixes(&game, &cfg, (src, tgt), &feed_path).unwrap();
        let summary_before = read_summary(&summary_path).unwrap();

        let outcome = compact_session(&summary_path).unwrap();
        let SessionCompactOutcome::Compacted {
            bytes_before,
            bytes_after,
            rows_before,
            rows_after,
        } = outcome
        else {
            panic!("expected Compacted, got {outcome:?}");
        };
        assert!(
            bytes_after < bytes_before,
            "expected compacted file ({bytes_after}) to be smaller than original ({bytes_before})"
        );
        assert!(
            rows_after < rows_before,
            "expected fewer rows after compaction ({rows_after} < {rows_before})"
        );

        let summary_after = read_summary(&summary_path).unwrap();
        assert_eq!(summary_after.v, 1);
        assert_eq!(summary_after.compacted, Some(COMPACT_VERSION));
        assert_eq!(summary_after.bytes, bytes_after);
        assert_eq!(summary_after.measurement, summary_before.measurement);
        assert_eq!(summary_after.diagnostic, summary_before.diagnostic);

        let sightings_after = drawn_sightings(&game, src, tgt).unwrap();
        let runtime_after = runtime_sightings(&game.path, src, tgt).unwrap();
        let report_after = coverage_report(&game.path, src, tgt).unwrap().unwrap();
        let (replay_after, _) = replay_fixes(&game, &cfg, (src, tgt), &feed_path).unwrap();

        assert_eq!(sightings_after, sightings_before);
        assert_eq!(runtime_after, runtime_before);
        assert_eq!(report_after, report_before);
        assert_eq!(replay_after.untranslated, replay_before.untranslated);
        assert_eq!(replay_after.dropped, replay_before.dropped);
        assert_eq!(replay_after.fixes, replay_before.fixes);

        // Second compaction pass is a no-op.
        assert_eq!(
            compact_session(&summary_path).unwrap(),
            SessionCompactOutcome::AlreadyCompacted { bytes: bytes_after }
        );
    }

    #[test]
    fn injected_reader_difference_leaves_original_untouched() {
        let _home = crate::runtime::tests::TestHome::new();
        let game_root = _home.path().join("game");
        let game = test_game(&game_root);
        let (src, tgt) = ("Japanese", "English");
        let cov_dir = coverage_dir(&game.path, src, tgt).unwrap();

        let rows = sample_rows_with_beats();
        let (feed_path, summary_path) =
            write_raw_session(&cov_dir, "session-0001", &rows, BTreeSet::new(), rows.len());
        let orig_feed = fs::read(&feed_path).unwrap();
        let orig_summary = fs::read(&summary_path).unwrap();

        let outcome = with_injected_proof_mismatch(|| compact_session(&summary_path).unwrap());
        assert!(
            matches!(outcome, SessionCompactOutcome::ProofMismatch(_)),
            "expected ProofMismatch, got {outcome:?}"
        );
        assert_eq!(fs::read(&feed_path).unwrap(), orig_feed);
        assert_eq!(fs::read(&summary_path).unwrap(), orig_summary);
        let leftover_temps: Vec<_> = fs::read_dir(&cov_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".compact-"))
            .collect();
        assert!(
            leftover_temps.is_empty(),
            "temp files must be cleaned up on proof mismatch"
        );
    }

    #[test]
    fn active_session_file_is_never_compacted() {
        let _home = crate::runtime::tests::TestHome::new();
        let game_root = _home.path().join("game");
        let game = test_game(&game_root);
        let (src, tgt) = ("Japanese", "English");
        let cfg = crate::config::defaults();

        let mut collector =
            Collector::with_languages(crate::observe::feed_dir(&game), src, tgt).unwrap();
        collector.track_activity(&game, &cfg, src, tgt).unwrap();
        let (feed_path, summary_path) = {
            let session = collector.session.as_ref().unwrap();
            (session.feed.clone(), session.summary.clone())
        };

        // Record one snapshot so the summary exists, then append duplicate beats
        // directly to the active feed file to prove compaction refuses to touch it.
        let rows = sample_rows_with_beats();
        collector
            .record(serde_json::to_string(&rows[0]).unwrap().as_bytes())
            .unwrap();
        for row in &rows[1..] {
            let mut line = serde_json::to_string(row).unwrap();
            line.push('\n');
            crate::game_store::append_jsonl(&feed_path, line.as_bytes()).unwrap();
        }
        let mut summary = read_summary(&summary_path).unwrap();
        summary.bytes = fs::metadata(&feed_path).unwrap().len();
        fs::write(&summary_path, serde_json::to_vec(&summary).unwrap()).unwrap();
        let before_feed = fs::read(&feed_path).unwrap();

        assert_eq!(
            compact_session(&summary_path).unwrap(),
            SessionCompactOutcome::SkippedActive
        );
        assert_eq!(fs::read(&feed_path).unwrap(), before_feed);

        // Once the session stops and releases its active lease, compaction succeeds.
        collector.coverage_stopped().unwrap();
        assert!(matches!(
            compact_session(&summary_path).unwrap(),
            SessionCompactOutcome::Compacted { .. }
        ));
    }

    #[test]
    fn sightings_memo_returns_same_set_after_compaction_replaces_partially_read_file() {
        let _home = crate::runtime::tests::TestHome::new();
        let game_root = _home.path().join("game");
        let game = test_game(&game_root);
        let (src, tgt) = ("Japanese", "English");
        let cov_dir = coverage_dir(&game.path, src, tgt).unwrap();

        let rows = sample_rows_with_beats();
        // Start with summary.bytes partway through the file so SightingsMemo
        // caches a partial offset + FileRevision + anchors.
        let (feed_path, summary_path) =
            write_raw_session(&cov_dir, "session-0001", &rows, BTreeSet::new(), 5);

        let mut memo = SightingsMemo::default();
        let partial = memo.read(&game, src, tgt).unwrap();
        assert!(partial.contains("冒険の始まり"));
        assert!(!partial.contains("装備を確認する"));

        // Now commit the full file and capture the expected full set.
        let mut summary = read_summary(&summary_path).unwrap();
        summary.bytes = fs::metadata(&feed_path).unwrap().len();
        fs::write(&summary_path, serde_json::to_vec(&summary).unwrap()).unwrap();
        let expected = drawn_sightings(&game, src, tgt).unwrap();
        assert!(expected.contains("装備を確認する"));

        // Compact the session (replaces the file on disk with a smaller one and
        // updates summary.bytes).
        assert!(matches!(
            compact_session(&summary_path).unwrap(),
            SessionCompactOutcome::Compacted { .. }
        ));

        // The existing SightingsMemo must notice the replaced file (FileRevision)
        // and re-read from the start, returning the exact same sightings set.
        let after = memo.read(&game, src, tgt).unwrap();
        assert_eq!(after, expected);
    }

    #[test]
    fn crash_after_rename_before_summary_write_recovers_consistently() {
        let _home = crate::runtime::tests::TestHome::new();
        let game_root = _home.path().join("game");
        let game = test_game(&game_root);
        let (src, tgt) = ("Japanese", "English");
        let cfg = crate::config::defaults();
        let cov_dir = coverage_dir(&game.path, src, tgt).unwrap();

        // Include an uncommitted tail row so recovery must restore the exact
        // committed offset (not merely the compacted file length).
        let rows = sample_rows_with_beats();
        let committed_rows = rows.len() - 5;
        let diagnostic: BTreeSet<String> = [string_key(&sighting_key("冒険の始まり"))]
            .into_iter()
            .collect();
        let (feed_path, summary_path) =
            write_raw_session(&cov_dir, "session-0001", &rows, diagnostic, committed_rows);
        let pending_file = pending_path(&summary_path).unwrap();

        let sightings_before = drawn_sightings(&game, src, tgt).unwrap();
        let runtime_before = runtime_sightings(&game.path, src, tgt).unwrap();
        let report_before = coverage_report(&game.path, src, tgt).unwrap().unwrap();
        let (replay_before, _) = replay_fixes(&game, &cfg, (src, tgt), &feed_path).unwrap();
        let summary_before = read_summary_raw(&summary_path).unwrap();

        // Simulate a crash right after renaming the compacted feed over the
        // original and before rewriting session-0001.json.
        let err = with_injected_crash(CrashInjection::AfterRename, || {
            compact_session(&summary_path)
        });
        assert!(err.is_err(), "injected crash must return Err");
        assert!(pending_file.is_file(), "pending record must remain on disk");
        let crashed_summary = read_summary_raw(&summary_path).unwrap();
        let compacted_len = fs::metadata(&feed_path).unwrap().len();
        assert!(
            crashed_summary.bytes > compacted_len,
            "summary still holds the pre-compaction offset ({}) > compacted len ({compacted_len})",
            crashed_summary.bytes
        );

        // Next compaction pass recovers the pending record and leaves summary
        // and feed consistent without failing on the stale offset.
        let recovered = compact_session(&summary_path).unwrap();
        assert_eq!(
            recovered,
            SessionCompactOutcome::AlreadyCompacted {
                bytes: compacted_len
            }
        );
        assert!(
            !pending_file.exists(),
            "pending record must be removed after recovery"
        );
        let summary_after = read_summary(&summary_path).unwrap();
        assert_eq!(summary_after.compacted, Some(COMPACT_VERSION));
        assert!(summary_after.bytes <= compacted_len);
        assert_eq!(summary_after.measurement, summary_before.measurement);
        assert_eq!(summary_after.diagnostic, summary_before.diagnostic);

        // Every reader returns results identical to the pre-compaction proof.
        assert_eq!(drawn_sightings(&game, src, tgt).unwrap(), sightings_before);
        assert_eq!(
            runtime_sightings(&game.path, src, tgt).unwrap(),
            runtime_before
        );
        assert_eq!(
            coverage_report(&game.path, src, tgt).unwrap().unwrap(),
            report_before
        );
        let (replay_after, _) = replay_fixes(&game, &cfg, (src, tgt), &feed_path).unwrap();
        assert_eq!(replay_after.untranslated, replay_before.untranslated);
        assert_eq!(replay_after.dropped, replay_before.dropped);
        assert_eq!(replay_after.fixes, replay_before.fixes);
    }

    #[test]
    fn crash_before_rename_leaves_original_untouched_and_cleans_up_stale_files() {
        let _home = crate::runtime::tests::TestHome::new();
        let game_root = _home.path().join("game");
        let game = test_game(&game_root);
        let (src, tgt) = ("Japanese", "English");
        let cov_dir = coverage_dir(&game.path, src, tgt).unwrap();

        let rows = sample_rows_with_beats();
        let (feed_path, summary_path) =
            write_raw_session(&cov_dir, "session-0001", &rows, BTreeSet::new(), rows.len());
        let pending_file = pending_path(&summary_path).unwrap();
        let orig_feed = fs::read(&feed_path).unwrap();
        let orig_summary = fs::read(&summary_path).unwrap();

        // Simulate a crash after writing the pending record and temp file, but
        // before renaming the temp file over the original feed.
        let err = with_injected_crash(CrashInjection::BeforeRename, || {
            compact_session(&summary_path)
        });
        assert!(err.is_err(), "injected crash must return Err");
        assert!(pending_file.is_file(), "pending record must remain on disk");
        let temps_before: Vec<_> = fs::read_dir(&cov_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".compact-"))
            .collect();
        assert!(
            temps_before.len() >= 2,
            "both pending record and temp file should be present before recovery"
        );

        // Reading the session triggers reconcile_pending, which sees the feed
        // is still the original, leaves it untouched, and removes both the
        // pending record and stale temp file.
        let summary = read_summary(&summary_path).unwrap();
        assert_eq!(summary.compacted, None);
        assert_eq!(fs::read(&feed_path).unwrap(), orig_feed);
        assert_eq!(fs::read(&summary_path).unwrap(), orig_summary);
        assert!(!pending_file.exists());
        let temps_after: Vec<_> = fs::read_dir(&cov_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".compact-"))
            .collect();
        assert!(
            temps_after.is_empty(),
            "stale temp and pending record must be cleaned up"
        );
    }

    #[test]
    fn reconcile_pending_pins_version_and_parse_errors() {
        let dir = std::env::temp_dir().join(format!("rpgt-compact-pin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let summary_path = dir.join("session-0001.json");
        let pending_file = pending_path(&summary_path).unwrap();

        // Valid v1 (feed absent -> cleans up pending record and returns Ok)
        let valid = PendingCompaction {
            v: PENDING_VERSION,
            bytes: 10,
            feed_len: 10,
            feed_sha256: "00".into(),
            temp_name: ".compact-test.tmp".into(),
        };
        fs::write(&pending_file, serde_json::to_vec(&valid).unwrap()).unwrap();
        let (result, parses, map_parses) =
            crate::config::count_json_record_parses(|| reconcile_pending(&summary_path));
        result.unwrap();
        assert_eq!((parses, map_parses), (1, 0));
        assert!(!pending_file.exists());

        // Missing version -> rejected by typed struct (missing field `v`)
        let mut without_v = serde_json::to_value(&valid).unwrap();
        without_v.as_object_mut().unwrap().remove("v");
        fs::write(&pending_file, serde_json::to_vec(&without_v).unwrap()).unwrap();
        let err = reconcile_pending(&summary_path).unwrap_err().to_string();
        assert!(err.contains("missing field `v`"), "unexpected error: {err}");

        // Newer format version (same schema and changed schema)
        let mut future = serde_json::to_value(&valid).unwrap();
        future["v"] = serde_json::json!(2);
        for payload in [serde_json::to_vec(&future).unwrap(), br#"{"v":2}"#.to_vec()] {
            fs::write(&pending_file, payload).unwrap();
            let err = reconcile_pending(&summary_path).unwrap_err().to_string();
            assert!(
                err.contains("unsupported pending compaction version 2 (supports 1 through 1)"),
                "unexpected error: {err}"
            );
        }

        // Corrupt JSON
        fs::write(&pending_file, b"{not json").unwrap();
        let err = reconcile_pending(&summary_path).unwrap_err().to_string();
        assert!(
            err.contains("could not parse pending compaction JSON record"),
            "unexpected error: {err}"
        );

        // Empty file
        fs::write(&pending_file, b"").unwrap();
        let err = reconcile_pending(&summary_path).unwrap_err().to_string();
        assert!(
            err.contains("could not parse pending compaction JSON record"),
            "unexpected error: {err}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
