//! Incremental sightings memoization across session feeds and runtime queue
//! persistence for observed lines.

use super::draw_runs::DrawRuns;
use super::history::{coverage_summaries, display_kind, draw_texts, read_summary};
use super::{decode_snapshot, feed_dir, parse_string_record};
use crate::detect::Game;
use anyhow::Result;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) const SIGHTING_ANCHOR_BYTES: usize = 64;

thread_local! {
    /// Snapshots decoded by [`SightingsMemo::read`] on this thread: tests
    /// check a second read with no new data decodes zero snapshots.
    static SIGHTING_ROWS_DECODED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn sighting_rows_decoded() -> u64 {
    SIGHTING_ROWS_DECODED.with(std::cell::Cell::get)
}

#[derive(Default)]
struct SessionSightings {
    offset: u64,
    revision: Option<crate::platform::FileRevision>,
    head: Vec<u8>,
    tail: Vec<u8>,
    runs: DrawRuns,
    draws: BTreeSet<String>,
    removed: BTreeSet<String>,
}

#[derive(Default)]
struct LedgerSightings {
    stamp: Option<(u64, Option<std::time::SystemTime>)>,
    texts: BTreeSet<String>,
}

/// Play-session memo for [`drawn_sightings`].
///
/// Auto fix calls `Scan::sources` on every batch. Re-reading the full monitor
/// history took ~36 s per batch on a 759 MB / 114,000-snapshot history; this
/// memo keeps each session file's `DrawRuns` state and byte offset so later
/// batches decode only appended snapshots (and fall back to a full read if a
/// file is truncated or replaced).
#[derive(Default)]
pub(crate) struct SightingsMemo {
    pair: Option<(String, String)>,
    sessions: HashMap<PathBuf, SessionSightings>,
    ledger: LedgerSightings,
}

pub(super) fn read_slice(
    file: &mut std::fs::File,
    offset: u64,
    len: usize,
) -> std::io::Result<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

pub(super) fn matches_anchors(
    file: &mut std::fs::File,
    offset: u64,
    head: &[u8],
    tail: &[u8],
) -> std::io::Result<bool> {
    if offset == 0 {
        return Ok(true);
    }
    if file.metadata()?.len() < offset {
        return Ok(false);
    }
    if read_slice(file, 0, head.len()).ok().as_deref() != Some(head) {
        return Ok(false);
    }
    if offset > head.len() as u64 {
        let tail_start = offset - tail.len() as u64;
        if read_slice(file, tail_start, tail.len()).ok().as_deref() != Some(tail) {
            return Ok(false);
        }
    }
    Ok(true)
}

impl SightingsMemo {
    pub(crate) fn read(&mut self, game: &Game, src: &str, tgt: &str) -> Result<BTreeSet<String>> {
        self.read_until_stop(game, src, tgt, None)
    }

    pub(crate) fn read_until_stop(
        &mut self,
        game: &Game,
        src: &str,
        tgt: &str,
        stop: Option<&AtomicBool>,
    ) -> Result<BTreeSet<String>> {
        if self.pair.as_ref().is_none_or(|(s, t)| s != src || t != tgt) {
            self.sessions.clear();
            self.ledger = LedgerSightings::default();
            self.pair = Some((src.to_owned(), tgt.to_owned()));
        }

        let summary_paths = coverage_summaries(&game.path, src, tgt)?;
        let present: HashSet<&Path> = summary_paths.iter().map(PathBuf::as_path).collect();
        self.sessions
            .retain(|path, _| present.contains(path.as_path()));

        let stopped = || stop.is_some_and(|flag| flag.load(Ordering::Relaxed));
        for path in summary_paths {
            if stopped() {
                break;
            }
            let summary = read_summary(&path)?;
            let mut state = self.sessions.remove(&path).unwrap_or_default();
            Self::read_session(
                &path.with_extension("jsonl"),
                summary.bytes,
                &mut state,
                stop,
            )?;
            self.sessions.insert(path, state);
        }

        if !stopped() {
            self.refresh_ledger(game, src, tgt)?;
        }

        let mut sources = BTreeSet::new();
        for state in self.sessions.values() {
            sources.extend(state.draws.iter().cloned());
        }
        if !self.ledger.texts.is_empty() {
            for text in &self.ledger.texts {
                if !self
                    .sessions
                    .values()
                    .any(|state| state.removed.contains(text))
                {
                    sources.insert(text.clone());
                }
            }
        }
        Ok(sources)
    }

    fn read_session(
        feed: &Path,
        limit: u64,
        state: &mut SessionSightings,
        stop: Option<&AtomicBool>,
    ) -> Result<()> {
        use std::io::{BufRead, BufReader, Seek, SeekFrom};

        let current_rev = crate::platform::file_revision(feed)?;
        if state.offset > 0
            && state.offset == limit
            && state.revision.is_some()
            && state.revision == current_rev
            && current_rev.is_some_and(crate::platform::FileRevision::is_reliable)
        {
            return Ok(());
        }

        let mut file = std::fs::File::open(feed)?;
        let replaced = state.revision.zip(current_rev).is_some_and(|(prev, curr)| {
            prev.is_reliable() && curr.is_reliable() && !prev.same_file(curr)
        });
        if state.offset > 0
            && (replaced
                || limit < state.offset
                || !matches_anchors(&mut file, state.offset, &state.head, &state.tail)?)
        {
            *state = SessionSightings::default();
        }

        if limit > state.offset {
            let started_at = state.offset;
            file.seek(SeekFrom::Start(started_at))?;
            let mut rows = BufReader::new(Read::by_ref(&mut file).take(limit - started_at));
            let mut line = Vec::new();
            loop {
                if stop.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                    break;
                }
                line.clear();
                let length = rows.read_until(b'\n', &mut line)?;
                if length == 0 {
                    break;
                }
                let text = std::str::from_utf8(&line)
                    .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
                let text = text.strip_suffix('\n').unwrap_or(text);
                let text = text.strip_suffix('\r').unwrap_or(text);
                SIGHTING_ROWS_DECODED.with(|count| count.set(count.get() + 1));
                let mut body = decode_snapshot(text.as_bytes())?;
                for prefix in state.runs.normalize(&mut body) {
                    state.draws.remove(&prefix);
                    state.removed.insert(prefix);
                }
                state
                    .draws
                    .extend(draw_texts(&body).filter(|text| text.chars().any(char::is_alphabetic)));
                state.offset += length as u64;
            }
            drop(rows);
            if state.offset > 0 {
                let anchor_len = state.offset.min(SIGHTING_ANCHOR_BYTES as u64) as usize;
                if started_at == 0 || state.head.len() < anchor_len {
                    state.head = read_slice(&mut file, 0, anchor_len)?;
                }
                let tail_start = state.offset - anchor_len as u64;
                state.tail = read_slice(&mut file, tail_start, anchor_len)?;
            }
            state.revision = crate::platform::file_revision(feed)?;
        } else {
            state.revision = current_rev;
        }
        Ok(())
    }

    fn refresh_ledger(&mut self, game: &Game, src: &str, tgt: &str) -> Result<()> {
        use std::io::{BufRead, BufReader};

        let ledger = crate::game_store::monitor_strings(&feed_dir(game));
        let meta = match std::fs::metadata(&ledger) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.ledger = LedgerSightings::default();
                return Ok(());
            }
            Err(error) => return Err(error.into()),
        };
        let stamp = (meta.len(), meta.modified().ok());
        if self.ledger.stamp == Some(stamp) {
            return Ok(());
        }
        let file = std::fs::File::open(ledger)?;
        let mut texts = BTreeSet::new();
        for line in BufReader::new(file).lines() {
            let line = line?;
            if line.is_empty() {
                continue;
            }
            let entry = parse_string_record(line.as_bytes())?;
            let belongs_to_pair = |field: &str, language: &str| {
                entry[field]
                    .as_str()
                    .is_none_or(|value| crate::flow::same_language(value, language))
            };
            if entry["kind"].as_str().is_some_and(display_kind)
                && entry["where"] != "Title"
                && belongs_to_pair("source_language", src)
                && belongs_to_pair("target_language", tgt)
            {
                if let Some(text) = entry["text"]
                    .as_str()
                    .filter(|text| text.chars().any(char::is_alphabetic))
                {
                    texts.insert(text.to_owned());
                }
            }
        }
        self.ledger = LedgerSightings {
            stamp: Some(stamp),
            texts,
        };
        Ok(())
    }
}

/// Draw arguments are separate from attribution in the coverage report. An
/// event record can win attribution while a plugin draws the same text.
pub(crate) fn drawn_sightings(game: &Game, src: &str, tgt: &str) -> Result<BTreeSet<String>> {
    SightingsMemo::default().read(game, src, tgt)
}

pub(crate) fn enqueue_runtime(
    game: &Path,
    src: &str,
    tgt: &str,
    pending: &BTreeSet<String>,
) -> Result<()> {
    if !pending.is_empty() {
        let queue = crate::game_store::pair_file(game, src, tgt, crate::game_store::QUEUE_FILE)?;
        update_queue(&queue, |queue| queue.extend(pending.iter().cloned()))?;
    }
    Ok(())
}

use crate::game_store::{read_queue, update_queue};

pub fn queued(game: &Path, src: &str, tgt: &str) -> Result<BTreeSet<String>> {
    read_queue(&crate::game_store::pair_file(
        game,
        src,
        tgt,
        crate::game_store::QUEUE_FILE,
    )?)
}

pub(crate) fn clear_resolved(
    game: &Path,
    src: &str,
    tgt: &str,
    resolved: &BTreeSet<String>,
) -> Result<()> {
    if !resolved.is_empty() {
        update_queue(
            &crate::game_store::pair_file(game, src, tgt, crate::game_store::QUEUE_FILE)?,
            |pending| {
                pending.retain(|key| !resolved.contains(key));
            },
        )?;
    }
    Ok(())
}
