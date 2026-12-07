//! Live screen-text feed: the observer plugin posts every visible string to
//! this collector while the game runs; the feed lands in
//! `~/.rpg-translator/observe/<slug>/feed-<date>.jsonl` (one snapshot per
//! line, plus `latest.json`).
//!
//! The HTTP server is deliberately tiny — std only, single-threaded accept
//! loop, `text/plain` bodies so the game's file:// page never triggers a
//! CORS preflight — because it must be boring: everything interesting
//! happens in the JSONL file it appends.

use crate::detect::Game;
use crate::rpgmaker::text_key as string_key;
use crate::workdir;
use anyhow::{Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

mod collector;
mod compact;
mod draw_runs;
mod history;
mod ledger;
mod memo;
mod session;
mod sightings;
mod sinks;

pub use collector::{handle_conn, parse_http, Collector};
pub use compact::{
    compact_all_in_background, compact_coverage_root, set_compaction_paused, CompactionReport,
    GameCompactionReport,
};
pub(crate) use draw_runs::DrawRuns;
pub(crate) use history::{
    coverage_feed, has_active_sessions, is_session_active, read_summary_raw, replay_fixes,
    runtime_abstention_fallback, runtime_display, runtime_sightings, runtime_source_language,
    SessionSummary,
};
pub use history::{coverage_report, report_game, save_report};
pub(crate) use ledger::{window_class, FixSighting};
pub use ledger::{Ledger, Measurement, Record};
pub use memo::queued;
#[cfg(test)]
pub(crate) use memo::sighting_rows_decoded;
pub(crate) use memo::{clear_resolved, drawn_sightings, enqueue_runtime, SightingsMemo};
pub use session::{start_session, summarize, tail_and_display, Session};
pub use sightings::{feed_strings, where_hint, where_text, Seen};
pub(crate) use sightings::{screen_rows, sighting_key, window_title_missed, window_titles};
pub use sinks::run;

// Internal re-exports shared with `compact.rs` and `listener_tests.rs`.
#[cfg(test)]
use crate::activity::{self, ActivityKind, Disposition, GameRef, GameplayEvent};
#[cfg(test)]
use crate::config::Settings;
#[cfg(test)]
use crate::game_store::{read_queue, update_queue};
use collector::{has_event_payload, hash_json_value, is_screen_snapshot, snapshot_digests};
#[cfg(test)]
use draw_runs::join_fragments;
use history::draw_texts;
#[cfg(test)]
use history::{
    feed_rows_decoded, read_summary, visit_diagnostic_sightings, CoverageSession, FEED_READS,
};
use ledger::{draw_class, draw_plugin, name_box, snapshot_place};
#[cfg(test)]
use serde_json::json;
#[cfg(test)]
use session::{serve_connection, start_listener};
use sightings::measured_strings;
#[cfg(test)]
use sightings::{CoverageActivity, CoverageContext};
#[cfg(test)]
use std::collections::BTreeSet;
#[cfg(test)]
use std::io::Read;
#[cfg(test)]
use std::net::{TcpListener, TcpStream};
#[cfg(test)]
use std::sync::Arc;

/// Byte-substring search (std has no `find` on slices).
fn find_sub(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

pub const DEFAULT_PORT: u16 = 8732;

/// Feed payloads the collector understands. v2 added `src` (a string read off
/// the command that produced it, with the event that ran it), `log` (battle-log
/// lines) and `lines` (per-glyph draws re-joined into readable runs). v1 is
/// still accepted so an old working copy keeps reporting while it is replayed.
/// v3 adds post-fit geometry and occurrence counts from TextFit.
pub const FEED_VERSION: i64 = 3;

const STRINGS_VERSION: u64 = 1;
const REPORT_VERSION: u64 = 1;
const REPORT_PREFIX: &str = "# RPGMrt untranslated.txt v";

pub(crate) fn decode_snapshot(body: &[u8]) -> Result<Value> {
    let (mut record, version) =
        crate::config::parse_json_record(body, "observer feed", FEED_VERSION as u64)?;
    record.insert("v".into(), version.into());
    Ok(Value::Object(record))
}

/// Decode one line of a session's strings.jsonl, including unstamped v1 lines.
pub fn parse_string_record(line: &[u8]) -> Result<Value> {
    let (record, _) =
        crate::config::parse_json_record(line, "observer strings.jsonl", STRINGS_VERSION)?;
    Ok(Value::Object(record))
}

/// Validate and remove the version header from an untranslated.txt report.
pub fn parse_report(text: &str) -> Result<&str> {
    let (header, body) = text.split_once('\n').unwrap_or((text, ""));
    let Some(version) = header.strip_prefix(REPORT_PREFIX) else {
        return Ok(text);
    };
    let version = version
        .trim_end_matches('\r')
        .parse::<u64>()
        .context("invalid untranslated.txt version")?;
    crate::config::check_version(Some(&version.into()), "untranslated.txt", REPORT_VERSION)?;
    Ok(body)
}

/// File the plugin appends feed lines to, inside the working copy (the
/// plugin writes it relative to the game root, which is its cwd).
pub use crate::game_store::FEED_FILE;

/// Where the plugin writes its own diagnostics ("flush ran, and this is what it
/// saw") when it produces no feed. Fixed name rather than derived from the
/// feed, so the collector can clear it per session no matter how the plugin is
/// configured, and so a human troubleshooting a game always knows to look here.
pub use crate::game_store::DIAG_FILE;

/// The plugin source, embedded at build time: one binary, no assets to
/// install alongside it.
/// Where feeds live: one folder per game, inside the shared data home.
pub fn feed_dir(g: &Game) -> PathBuf {
    feed_dir_for(&g.title)
}

/// The same directory, from the title alone: the GUI has a library row, not a
/// detected game, when it decides where a session's feed belongs.
pub use crate::game_store::feed_dir_for;

pub(crate) const CAPTURE_ENV: &str = "RPGMRT_OBSERVE";
use crate::game_store::CAPTURE_FILE;
pub const UNSUPPORTED: &str = "watching the game is not available for this engine";

pub(crate) fn capture_active(copy: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(crate::game_store::copy_path(copy, CAPTURE_FILE)) {
        Ok(metadata) => Ok(metadata.is_file()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("Could not check whether the screen monitor is running"),
    }
}

/// Serialize token checks and plugin-list writes between launches and cleanup.
pub(crate) fn lock_capture_edit(copy: &Path) -> Result<std::fs::File> {
    let name = copy.file_name().context("working copy has no name")?;
    let home = crate::config::app_dir();
    let locks = Path::new("state/locks/observe");
    let relative = locks.join(name);
    // Rebuild replaces the entire working copy, so the lock must live in
    // the app's state directory for the same copy name to keep one lock.
    crate::platform::verify_write(&home, &relative)?;
    std::fs::create_dir_all(home.join(locks))?;
    crate::platform::verify_write(&home, &relative)?;
    crate::config::lock_file(&home.join(relative))
}

/// A monitor token prepared for a launch and activated under its Play lease.
pub struct Capture {
    root: PathBuf,
    source: PathBuf,
    runtime: &'static dyn crate::engine::RuntimeAdapter,
    runtime_dir: String,
    token: String,
    active: AtomicBool,
}

impl Capture {
    pub fn start(g: &Game, wd: &Path) -> Result<Self> {
        check_copy(wd, &g.path)?;
        let runtime = crate::engine::runtime_for(g)
            .filter(|_| g.engine.caps().observer)
            .context(UNSUPPORTED)?;
        let timestamp = chrono::Utc::now()
            .timestamp_nanos_opt()
            .context("system clock is outside the observer token range")?;
        Ok(Self {
            root: wd.canonicalize()?,
            source: g.path.clone(),
            runtime,
            runtime_dir: runtime.observer_runtime(g).to_owned(),
            token: format!("{}-{timestamp}", std::process::id()),
            active: AtomicBool::new(false),
        })
    }

    /// Called by the launcher while it owns this copy. Preserve a diagnostic
    /// session's feed when it relaunches to continue after a freeze.
    pub(crate) fn activate(&self, copy: &Path) -> Result<()> {
        anyhow::ensure!(
            copy.canonicalize()? == self.root,
            "monitor belongs to another copy"
        );
        check_copy(&self.root, &self.source)?;
        let token_path = crate::game_store::copy_path(&self.root, CAPTURE_FILE);
        crate::platform::verify_write(&self.root, Path::new(CAPTURE_FILE))?;
        match std::fs::read_to_string(&token_path) {
            Ok(token) if token == self.token => return Ok(()),
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e).with_context(|| format!("reading {}", token_path.display())),
        }
        for file in [FEED_FILE, DIAG_FILE] {
            remove_if_present(&self.root.join(file))?;
        }
        self.runtime
            .install_observer(&self.root, &self.runtime_dir)?;
        crate::config::atomic_write(&token_path, self.token.as_bytes())?;
        self.active.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub fn stop(&self) -> Result<()> {
        if !self.active.load(Ordering::Relaxed) {
            return Ok(());
        }
        let _edit = lock_capture_edit(&self.root)?;
        check_copy(&self.root, &self.source)?;
        let file = crate::game_store::copy_path(self.root.as_ref(), CAPTURE_FILE);
        match std::fs::read_to_string(&file) {
            Ok(token) if token == self.token => {
                self.runtime
                    .disable_observer(&self.root, &self.runtime_dir)?;
                remove_if_present(&file)?;
                self.active.store(false, Ordering::Relaxed);
                Ok(())
            }
            Ok(_) => {
                self.active.store(false, Ordering::Relaxed);
                Ok(())
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.active.store(false, Ordering::Relaxed);
                Ok(())
            }
            Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        if let Err(e) = self.stop() {
            eprintln!(
                "could not disable the monitor in {}: {e:#}",
                self.root.display()
            );
        }
    }
}

pub(crate) fn remove_if_present(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("removing {}", path.display())),
    }
}

pub(crate) fn check_copy(wd: &Path, source: &Path) -> Result<()> {
    workdir::guard_copy(wd, source)?;
    let root = wd.canonicalize()?;
    if root.parent() != Some(workdir::copies_dir().canonicalize()?.as_path())
        || workdir::source_of(wd).as_deref().map(Path::new) != Some(source)
    {
        anyhow::bail!("observer requires a working copy with a matching source marker");
    }
    Ok(())
}

pub(crate) fn disable_stale_plugin(wd: &Path, log: &mut dyn FnMut(&str)) {
    crate::engine::disable_stale_observer(wd, CAPTURE_FILE, log);
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) const COMPACT_VERSION: u64 = 1;

pub(crate) use crate::game_store::coverage_dir;

#[cfg(test)]
mod listener_tests;
