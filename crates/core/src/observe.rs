//! Live screen-text feed: the observer plugin posts every visible string to
//! this collector while the game runs; the feed lands in
//! `~/.rpg-translator/observe/<slug>/feed-<date>.jsonl` (one snapshot per
//! line, plus `latest.json`).
//!
//! The HTTP server is deliberately tiny — std only, single-threaded accept
//! loop, `text/plain` bodies so the game's file:// page never triggers a
//! CORS preflight — because it must be boring: everything interesting
//! happens in the JSONL file it appends.

use crate::activity::{
    self, ActivityKind, Disposition, GameRef, GameplayEvent, Location, Severity,
};
use crate::config::Settings;
use crate::detect::Game;
use crate::rpgmaker::text_key as string_key;
use crate::workdir;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

mod compact;
pub use compact::{
    compact_all_in_background, compact_coverage_root, set_compaction_paused, CompactionReport,
    GameCompactionReport,
};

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

pub(crate) fn replace_file(path: &Path, text: &str) -> Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_extension(format!("{}.{}.tmp", std::process::id(), seq));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = f.write_all(text.as_bytes());
    drop(f);
    if let Err(e) = result.and_then(|_| std::fs::rename(&temp, path)) {
        remove_if_present(&temp)?;
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
    Ok(())
}

pub(crate) fn disable_stale_plugin(wd: &Path, log: &mut dyn FnMut(&str)) {
    crate::engine::disable_stale_observer(wd, CAPTURE_FILE, log);
}

/// Parse one HTTP request. Returns (method, path, body) or a parse error
/// string — malformed requests get 400, never a panic.
pub fn parse_http(raw: &[u8]) -> std::result::Result<(String, String, Vec<u8>), String> {
    let split = find_sub(raw, b"\r\n\r\n").ok_or_else(|| "incomplete headers".to_string())?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|e| e.to_string())?;
    let mut lines = head.lines();
    let request = lines.next().ok_or_else(|| "empty request".to_string())?;
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().map_err(|_| "bad content-length")?;
            }
        }
    }
    let body_start = split + 4;
    let end = body_start
        .checked_add(content_length)
        .ok_or_else(|| "content-length overflow".to_string())?;
    if raw.len() < end {
        return Err("incomplete body".to_string());
    }
    Ok((method, path, raw[body_start..end].to_vec()))
}

fn response(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
         Access-Control-Allow-Origin: *\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Shared collector state: counters for `/status`, files for history.
pub struct Collector {
    pub dir: PathBuf,
    pub events: AtomicU64,
    pub bytes: AtomicU64,
    pub last_seen_ms: AtomicU64,
    /// Everything seen this session, kept as it arrives so transitory text is
    /// still there to read after it has scrolled away.
    pub ledger: Mutex<Ledger>,
    activity: Option<CoverageActivity>,
    session: Option<CoverageSession>,
}

pub(crate) fn screen_rows(body: &Value) -> impl Iterator<Item = &Value> {
    body["visible"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| {
            row["route"] != "window-title" && !(row["route"] == "dom" && row["cls"] == "Title")
        })
}

pub(crate) fn window_titles(body: &Value) -> impl Iterator<Item = &str> {
    body["window_title"]["t"].as_str().into_iter().chain(
        body["visible"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| {
                row["route"] == "window-title" || (row["route"] == "dom" && row["cls"] == "Title")
            })
            .filter_map(|row| row["t"].as_str()),
    )
}

pub(crate) fn window_title_missed(
    text: &str,
    src: &str,
    tgt: &str,
    original: &str,
    answer: Option<&str>,
) -> bool {
    let key = sighting_key(text);
    let original = sighting_key(original);
    if let Some(answer) = answer
        .map(sighting_key)
        .filter(|answer| *answer != original)
    {
        if key == answer {
            return false;
        }
        if key == original {
            return true;
        }
    }
    runtime_source_language(text, src, tgt)
}

fn current_screen(body: &Value) -> Vec<Seen> {
    let mut visible = Vec::<Seen>::new();
    let mut dedup = HashSet::new();
    for row in screen_rows(body) {
        let (Some(text), Some(window)) = (row["t"].as_str(), row["window"].as_str()) else {
            continue;
        };
        let hint = row.get("w").and_then(where_hint);
        if crate::codes::text_key_only(text)
            || !crate::rpgmaker::is_translatable(&visible_text(text))
            || !dedup.insert((sighting_key(text), hint.clone()))
        {
            continue;
        }
        visible.push(Seen {
            text: text.into(),
            whence: row["cls"].as_str().unwrap_or(window).into(),
            kind: if row["raster"] == true {
                "drawn"
            } else {
                "window"
            }
            .into(),
            file_hint: hint,
        });
    }
    visible
}

struct CoverageActivity {
    game: GameRef,
    active: AtomicBool,
    context: CoverageContext,
}

#[derive(Default)]
struct CoverageContext {
    answers: HashSet<String>,
    extracted: HashSet<String>,
    pending: HashSet<String>,
    by_location: BTreeMap<String, Vec<String>>,
    partial_answers: BTreeMap<String, BTreeSet<String>>,
    cache: Option<crate::cache::TranslationCache>,
    backstop_enabled: bool,
    /// Where each extracted line lives, for Auto fix's area expansion.
    areas: crate::engine::mvmz::areas::Areas,
    /// The scan this context was built from, kept for Auto fix's batches;
    /// it also resolves drawn text with its codes resolved.
    scan: Option<std::sync::Arc<crate::pipeline::scan_memo::Scan>>,
}

impl CoverageContext {
    fn new(game: &Game, cfg: &Settings, src: &str, tgt: &str) -> Result<Self> {
        let paired = crate::pipeline::scan_memo::paired_settings(cfg, &game.path, src, tgt);
        let scan = crate::engine::scan_cfg(&paired, game)?;
        let assets = game.assets();
        let ex = crate::extract::extract(game, scan.as_ref(), assets.as_ref())?;
        let cache = (!src.is_empty())
            .then(|| crate::cache::TranslationCache::for_game(&game.path, src, tgt))
            .transpose()?;
        let mut context = Self {
            backstop_enabled: crate::engine::mvmz::textfit::backstop_enabled(&paired),
            areas: crate::engine::mvmz::areas::Areas::new(
                game,
                ex.locations
                    .iter()
                    .map(|(file, path, text)| (file.as_str(), path.as_slice(), text.as_str())),
            ),
            ..Self::default()
        };
        // The lookahead pass's candidates join the area the code ties
        // them to, unless the cache already answers them. Keep the full list
        // for Scan::lookahead so the first Auto fix round never recomputes it.
        let mut lookahead_candidates = None;
        if context.backstop_enabled
            && !src.is_empty()
            && game.engine.caps().text_fit == crate::engine::TextFitMode::Runtime
        {
            let seen = &ex.seen;
            let candidates = crate::engine::mvmz::lookahead::candidates(
                game,
                (src, tgt),
                &|text| seen.contains(text),
                assets.as_ref(),
            );
            for candidate in &candidates {
                let answered = cache.as_ref().is_some_and(|cache| {
                    crate::engine::mvmz::textfit::assess_runtime(
                        cache.get_with_meta(&candidate.text),
                        &candidate.text,
                    )
                    .0
                });
                if let Some(area) = candidate.area.as_ref().filter(|_| !answered) {
                    context
                        .areas
                        .add_candidates(area.clone(), [candidate.text.clone()]);
                }
            }
            lookahead_candidates = Some(candidates);
        }
        let flags = if let Some(cache) = &cache {
            let resources = crate::characters::keep_resources(game, (src, tgt))?;
            let terms = crate::characters::kept_names(&resources);
            context
                .answers
                .extend(cache.observed_answers(&terms).map(sighting_key));
            Some(crate::pipeline::assess_locations(cache, &ex, &terms))
        } else {
            None
        };
        for (file, path, text, offset, script_command) in ex
            .locations
            .iter()
            .map(|(file, path, text)| (file, path, text, None, None))
            .chain(ex.script_lits.iter().map(|lit| {
                (
                    &lit.relfile,
                    &lit.path,
                    &lit.value,
                    Some(lit.start),
                    lit.command,
                )
            }))
        {
            if let Some(cache) = &cache {
                let entry = cache
                    .override_at(&crate::cache::location_key(file, path, offset), text)
                    .or_else(|| cache.get_with_meta(text));
                if let Some((answer, _)) = entry
                    .filter(|(_, meta)| meta.get("partial").and_then(Value::as_bool) == Some(true))
                {
                    context
                        .partial_answers
                        .entry(sighting_key(answer))
                        .or_default()
                        .insert(text.clone());
                }
            }
            let hint = extraction_hint(file, path, script_command);
            context
                .by_location
                .entry(hint)
                .or_default()
                .push(text.clone());
        }
        for text in &ex.unique {
            let (usable, reviewed) = flags
                .as_ref()
                .and_then(|flags| flags.get(text.as_str()).copied())
                .unwrap_or_else(|| {
                    crate::pipeline::assess(
                        cache.as_ref().and_then(|cache| cache.get_with_meta(text)),
                        text,
                    )
                });
            context.extracted.insert(text.clone());
            if !usable && !reviewed {
                context.pending.insert(text.clone());
            }
        }
        context.cache = cache;
        let scan = crate::pipeline::scan_memo::Scan::new(
            crate::pipeline::scan_memo::fingerprint(game, &paired),
            ex.detached(),
        );
        if let Some(candidates) = lookahead_candidates {
            scan.seed_lookahead(candidates);
        }
        context.scan = Some(std::sync::Arc::new(scan));
        Ok(context)
    }

    fn source_for<'a>(&'a self, text: &str, hint: Option<&str>) -> Option<&'a str> {
        if let Some(source) = self.extracted.get(text) {
            return Some(source);
        }
        // A plain line drawn inside formatting codes.
        if text.contains(['\u{1b}', '\\']) {
            if let Some(source) = self
                .extracted
                .get(&crate::engine::mvmz::resolve::shown(text))
            {
                return Some(source);
            }
        }
        let visible = sighting_key(text);
        if let Some(sources) = hint.and_then(|hint| self.by_location.get(hint)) {
            let mut matching = sources
                .iter()
                .filter(|source| sighting_key(source) == visible);
            if let Some(source) = matching
                .next()
                .filter(|source| matching.all(|other| other == *source))
            {
                return Some(source);
            }
        }
        if let Some(sources) = self.partial_answers.get(&visible) {
            return (sources.len() == 1)
                .then(|| sources.first().expect("one matching source").as_str());
        }
        // A line drawn with its codes resolved (a name, a number, a colour).
        self.scan
            .as_ref()
            .and_then(|scan| scan.resolver.source_for(text))
    }
}

pub(crate) fn extraction_hint(
    file: &str,
    path: &[crate::extract::Seg],
    script_command: Option<(usize, usize)>,
) -> String {
    let end = path
        .iter()
        .position(|segment| matches!(segment, crate::extract::Seg::Key(key) if key == "list"))
        .map_or(path.len(), |list| (list + 2).min(path.len()));
    let file = file.rsplit('/').next().unwrap_or(file);
    format!("data/{file} → {}", json_path(&path[..end], script_command))
}

fn json_path(path: &[crate::extract::Seg], script: Option<(usize, usize)>) -> String {
    let mut out = String::new();
    for (i, segment) in path.iter().enumerate() {
        if let Some((first, last)) = script {
            if i + 1 == path.len() {
                if first == last {
                    out.push_str(&format!("[{first}]"));
                } else {
                    out.push_str(&format!("[{first}..={last}]"));
                }
                break;
            }
        }
        match segment {
            crate::extract::Seg::Idx(index) => out.push_str(&format!("[{index}]")),
            crate::extract::Seg::Key(key) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(key);
            }
            crate::extract::Seg::Json => out.push_str(".(JSON)"),
            crate::extract::Seg::Word(index) => out.push_str(&format!(".word[{index}]")),
            crate::extract::Seg::CommentTag(index, _) => {
                out.push_str(&format!(".comment-tag[{index}]"))
            }
        }
    }
    out
}

fn activity_location(seen: &Seen) -> Location {
    let (file, path) = match seen.file_hint.as_deref() {
        Some(hint) => hint
            .split_once(" → ")
            .unwrap_or((hint, seen.whence.as_str())),
        None => (
            "",
            if seen.whence.is_empty() {
                seen.kind.as_str()
            } else {
                seen.whence.as_str()
            },
        ),
    };
    Location {
        file: file.into(),
        path: path.into(),
        script_offset: None,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// One piece of text a snapshot reported, plus what the game said about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub text: String,
    /// How the observer came by it: `show_text`, `choices`, `script`,
    /// `battle_log`, `window` or `drawn`.
    pub kind: String,
    /// Human-readable origin, e.g. `common_event 1 · command 1 (code 355)`.
    pub whence: String,
    /// Where to open to fix it, e.g.
    /// `data/CommonEvents.json → [1].list[1]`.
    pub file_hint: Option<String>,
}

fn command_range(w: &Value) -> Option<String> {
    let first = w.get("cmd")?.as_i64()?;
    let end = w.get("cmd_end").and_then(Value::as_i64);
    Some(match end {
        Some(last) if w.get("code").and_then(Value::as_i64) == Some(355) && last > first => {
            format!("{first}..={last}")
        }
        _ => first.to_string(),
    })
}

/// Where an event command lives, as a file and a path inside it.
///
/// The engine reports ids, and in these files the id *is* the index: MV and MZ
/// both write a leading `null` so `[1]` is common event 1. Pages are the one
/// exception — `_eventInfo.page` counts from 1 while `pages` counts from 0.
pub fn where_hint(w: &Value) -> Option<String> {
    let num = |k: &str| w.get(k).and_then(|v| v.as_i64());
    let tail = match command_range(w) {
        Some(c) => format!(".list[{c}]"),
        None => String::new(),
    };
    let kind = w.get("kind").and_then(|k| k.as_str()).unwrap_or("");
    if kind == "common_event" || w.get("common").is_some() {
        let n = num("common")?;
        return Some(format!("data/CommonEvents.json → [{n}]{tail}"));
    }
    if kind == "battle_event" {
        let troop = num("troop")?;
        let page = num("page").map(|p| p.saturating_sub(1)).unwrap_or(0);
        return Some(format!("data/Troops.json → [{troop}].pages[{page}]{tail}"));
    }
    let map = num("map")?;
    match num("event") {
        Some(ev) => {
            let page = num("page").map(|p| p.saturating_sub(1)).unwrap_or(0);
            Some(format!(
                "data/Map{map:03}.json → events[{ev}].pages[{page}]{tail}"
            ))
        }
        None => Some(format!("data/Map{map:03}.json")),
    }
}

/// `common_event 1 · command 1 (code 355)` — the same fact in words.
pub fn where_text(w: &Value) -> String {
    let num = |k: &str| w.get(k).and_then(|v| v.as_i64());
    let mut parts: Vec<String> = Vec::new();
    let kind = w.get("kind").and_then(|k| k.as_str()).unwrap_or("event");
    match kind {
        "common_event" => parts.push(format!("common_event {}", num("common").unwrap_or(0))),
        "battle_event" => parts.push(format!("troop {}", num("troop").unwrap_or(0))),
        other => {
            parts.push(other.to_string());
            if let Some(m) = num("map") {
                parts.push(format!("map {m}"));
            }
            if let Some(e) = num("event") {
                parts.push(format!("event {e}"));
            }
        }
    }
    if let Some(p) = num("page") {
        parts.push(format!("page {p}"));
    }
    if let Some(c) = command_range(w) {
        parts.push(format!("command {c}"));
    }
    if let Some(code) = num("code") {
        parts.push(format!("code {code}"));
    }
    parts.join(" · ")
}

/// Every string in one snapshot, and where each came from.
///
/// Ordered by how much the observer trusts it: a string read off the command
/// that produced it beats one reassembled from draw calls, because the first
/// still carries its escape codes and its event id and the second has neither.
pub fn feed_strings(body: &Value) -> Vec<Seen> {
    let mut out: Vec<Seen> = Vec::new();
    if let Some(srcs) = body.get("src").and_then(|s| s.as_array()) {
        for s in srcs {
            let Some(t) = s.get("t").and_then(|t| t.as_str()) else {
                continue;
            };
            let kind = s
                .get("k")
                .and_then(|k| k.as_str())
                .unwrap_or("source")
                .to_string();
            let (whence, hint) = match s.get("w") {
                Some(w) => (where_text(w), where_hint(w)),
                None => (String::new(), None),
            };
            out.push(Seen {
                text: t.to_string(),
                kind,
                whence,
                file_hint: hint,
            });
        }
    }
    out.extend(display_strings(body));
    out
}

fn window_strings(body: &Value) -> Vec<Seen> {
    if body["rendered_windows"] == true {
        // New snapshots put rendered window rows in `visible`. The window
        // model and the battle-log queue can still carry undrawn source text.
        return Vec::new();
    }
    let mut out = Vec::new();
    if let Some(logs) = body.get("log").and_then(|l| l.as_array()) {
        for l in logs {
            if let Some(t) = l.as_str() {
                out.push(Seen {
                    text: t.to_string(),
                    kind: "battle_log".into(),
                    whence: "battle log".into(),
                    file_hint: None,
                });
            }
        }
    }
    if let Some(ws) = body.get("windows").and_then(|w| w.as_array()) {
        for w in ws {
            let cls = w
                .get("w")
                .and_then(|c| c.as_str())
                .unwrap_or("Window")
                .to_string();
            if let Some(t) = w.get("text").and_then(|t| t.as_str()) {
                out.push(Seen {
                    text: t.to_string(),
                    kind: "window".into(),
                    whence: cls.clone(),
                    file_hint: None,
                });
            }
            if let Some(items) = w.get("items").and_then(|i| i.as_array()) {
                for i in items {
                    if let Some(t) = i.as_str() {
                        out.push(Seen {
                            text: t.to_string(),
                            kind: "choice".into(),
                            whence: cls.clone(),
                            file_hint: None,
                        });
                    }
                }
            }
        }
    }
    out
}

fn display_strings(body: &Value) -> Vec<Seen> {
    let mut out = if body["rendered_windows"] == true {
        current_screen(body)
    } else {
        window_strings(body)
    };
    // Assembled runs when the plugin sent them; raw draws from an older plugin.
    let rendered = body["lines"]
        .as_array()
        .or_else(|| body["drawn"].as_array());
    for d in rendered.into_iter().flatten() {
        let Some(t) = d.get("t").and_then(|t| t.as_str()) else {
            continue;
        };
        let owner = d.get("w").and_then(|w| w.as_str()).unwrap_or("Bitmap");
        let x = d.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
        let y = d.get("y").and_then(|v| v.as_i64()).unwrap_or(0);
        let s = d.get("s").and_then(|v| v.as_i64()).unwrap_or(0);
        out.push(Seen {
            text: t.to_string(),
            kind: "drawn".into(),
            whence: format!("{owner} at {x},{y} · {s}px"),
            file_hint: None,
        });
    }
    out
}

fn visible_text(text: &str) -> String {
    crate::codes::display_text(&text.replace('\u{1b}', "\\"))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn sighting_key(text: &str) -> String {
    let visible = visible_text(text);
    if visible.is_empty() {
        text.trim().to_owned()
    } else {
        visible
    }
}

fn measured_strings(body: &Value) -> Vec<Seen> {
    let rendered_windows = body["rendered_windows"] == true;
    let sightings: Vec<_> = current_screen(body)
        .into_iter()
        .chain(feed_strings(body))
        .flat_map(|seen| {
            if seen.kind == "window" && seen.text.contains('\n') {
                return seen
                    .text
                    .lines()
                    .map(|line| Seen {
                        text: line.to_owned(),
                        ..seen.clone()
                    })
                    .collect::<Vec<_>>();
            }
            vec![seen]
        })
        .collect();
    let rendered: HashSet<_> = sightings
        .iter()
        .filter(|seen| {
            matches!(
                seen.kind.as_str(),
                "drawn" | "window" | "choice" | "battle_log"
            )
        })
        .map(|seen| sighting_key(&seen.text))
        .collect();
    let mut attributed = HashSet::new();
    sightings
        .into_iter()
        .filter(|seen| {
            let text = sighting_key(&seen.text);
            if (rendered_windows && !display_kind(&seen.kind)
                || matches!(seen.kind.as_str(), "script" | "plugin_command"))
                && !rendered.contains(&text)
            {
                return false;
            }
            // A proven event occurrence retains its raw codes and attribution.
            // Window and bitmap sightings of the same visible text count once.
            attributed.insert(text)
        })
        .collect()
}

/// What the observer learned about one distinct string.
#[derive(Clone, Debug)]
pub struct Record {
    pub kind: String,
    pub whence: String,
    pub file_hint: Option<String>,
    pub seen: u64,
    pub first_playtime: u64,
    pub last_playtime: u64,
    last_frame: u64,
    /// Language evidence marks the text as untranslated or partial.
    pub untranslated: bool,
    pub judged: bool,
    queue_key: Option<String>,
    diagnostic: bool,
    provisional: bool,
}

/// Fold draw-only typewriter sightings. Version 2's `b` was a position in
/// the flush queue. New draws carry a stable bitmap id in `bitmap`; old
/// snapshots can use an unambiguous window class and position on that map.
type DrawSlot = (u64, String, Option<u64>, i64, i64);

#[derive(Debug, Default)]
pub(crate) struct DrawRuns {
    frame: u64,
    last_tick: Option<u64>,
    scene: String,
    scene_epoch: u64,
    slots: HashMap<DrawSlot, (u64, String)>,
    // None marks a text that has separate evidence somewhere else in the session.
    origins: HashMap<String, Option<DrawSlot>>,
    message_text: bool,
    /// One typing run per message page and baseline. The contents bitmap is
    /// the page: a window that moves to the next page draws into a new bitmap.
    message_rows: BTreeMap<(Option<u64>, i64), GlyphRow>,
}

#[derive(Debug)]
struct GlyphRow {
    frame: u64,
    first_x: i64,
    last_x: i64,
    text: String,
}

impl DrawRuns {
    /// Advance the logical flush clock. When the plugin's monotonic `tick` is
    /// present, advance by the elapsed flush count so slots age identically
    /// whether quiet flushes were skipped or recorded. Fall back to counting
    /// snapshots when `tick` is absent or goes backwards (legacy feeds, restarts).
    fn advance_frame(&mut self, tick: Option<u64>) -> u64 {
        let step = match (self.last_tick, tick) {
            (Some(prev), Some(curr)) if curr > prev => curr - prev,
            _ => 1,
        };
        self.last_tick = tick;
        self.frame = self.frame.saturating_add(step);
        self.frame
    }

    pub(crate) fn normalize(&mut self, body: &mut Value) -> BTreeSet<String> {
        let scene = format!("{}:{}", body["scene"], body["mapId"]);
        if self.scene != scene {
            self.slots.clear();
            self.message_text = false;
            self.message_rows.clear();
            self.scene = scene;
            self.scene_epoch += 1;
        }
        let frame = self.advance_frame(body.get("tick").and_then(Value::as_u64));
        self.slots
            .retain(|_, (last, _)| frame.saturating_sub(*last) <= 8);
        let has_message = body["windows"].as_array().is_some_and(|windows| {
            windows.iter().any(|window| {
                window["w"] == "Window_Message"
                    && if body["rendered_windows"] == true {
                        window["message_state"] == true
                    } else {
                        window["text"].as_str().is_some_and(|text| !text.is_empty())
                    }
            })
        });
        // Stock MV/MZ exposes the full, already converted message while
        // rasterizing it. Its glyphs (including the flush that closes the
        // window) provide no additional string.
        let message_text = self.message_text || has_message;
        self.message_text = has_message;

        let mut superseded = BTreeSet::new();
        for seen in window_strings(body) {
            self.origins.insert(seen.text, None);
        }
        let mut frame_slots = HashMap::<_, HashSet<_>>::new();
        if let Some(raw) = body["drawn"].as_array() {
            for draw in raw {
                if let Some(owner) = draw["w"].as_str() {
                    frame_slots
                        .entry(owner.to_owned())
                        .or_default()
                        .insert(draw["b"].as_u64());
                }
            }
        }

        if message_text {
            self.message_rows.clear();
        } else if frame_slots
            .get("Window_Message")
            .is_some_and(|ids| ids.len() == 1)
        {
            self.join_message_glyphs(body, frame, &mut superseded);
        }

        // Use assembled lines for coverage. Keep whole raw arguments for the
        // backstop, since its matcher receives the argument to one drawText.
        let key = if body["lines"].is_array() {
            "lines"
        } else {
            "drawn"
        };
        // Only the assembled lines are re-read as lines. The backstop matcher
        // receives the argument of one drawText, so raw draws must stay raw.
        let mut whole: Vec<String> = Vec::new();
        if key == "lines" {
            if let Some(rows) = body[key].as_array_mut() {
                *rows = join_lines(std::mem::take(rows));
            }
            // The monitor's per-window rows hold the same pieces as the lines it
            // assembled. Once a piece sits inside a line the page really drew, it
            // is not a line of its own. Taken here, because the pass below
            // drops these rows whenever the core's own line is on screen.
            whole = body[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["w"].as_str().is_some_and(message_window))
                .filter_map(|row| row["t"].as_str())
                .filter(|text| text.chars().count() > 1)
                .map(str::to_owned)
                .collect();
        }
        if let Some(rows) = body[key].as_array_mut() {
            rows.retain(|row| {
                let Some(text) = row["t"].as_str() else {
                    return false;
                };
                let owner = row["w"].as_str().unwrap_or("Bitmap");
                if owner == "Window_Message" && message_text {
                    return false;
                }
                if let (Some(x), Some(y)) = (row["x"].as_i64(), row["y"].as_i64()) {
                    let bitmap = row["bitmap"].as_u64();
                    if bitmap.is_some()
                        || (owner != "Bitmap"
                            && frame_slots.get(owner).is_none_or(|ids| ids.len() <= 1))
                    {
                        let slot = (self.scene_epoch, owner.to_owned(), bitmap, x, y);
                        let origin = self
                            .origins
                            .entry(text.to_owned())
                            .or_insert_with(|| Some(slot.clone()));
                        if origin.as_ref().is_some_and(|previous| previous != &slot) {
                            *origin = None;
                        }
                        if let Some((last, previous)) = self.slots.get_mut(&slot) {
                            let same_frame = *last == frame;
                            *last = frame;
                            if text == previous {
                                return true;
                            }
                            if text.starts_with(previous.as_str()) && !previous.trim().is_empty() {
                                superseded.insert(std::mem::replace(previous, text.to_owned()));
                            } else if same_frame
                                && previous.starts_with(text)
                                && !text.trim().is_empty()
                            {
                                superseded.insert(text.to_owned());
                                return false;
                            } else {
                                *previous = text.to_owned();
                            }
                        } else {
                            self.slots.insert(slot, (frame, text.to_owned()));
                        }
                    }
                }
                true
            });
            superseded.retain(|text| self.origins.get(text).is_none_or(Option::is_some));
            rows.retain(|row| {
                row["t"]
                    .as_str()
                    .is_some_and(|text| !superseded.contains(text))
            });
        }
        if key == "lines" {
            let kept: HashSet<_> = body["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| row["t"].as_str().map(str::to_owned))
                .collect();
            if let Some(raw) = body["drawn"].as_array_mut() {
                raw.retain(|row| {
                    let Some(text) = row["t"].as_str() else {
                        return false;
                    };
                    (!message_text || row["w"] != "Window_Message")
                        && !superseded.contains(text)
                        && (text.chars().count() != 1 || kept.contains(text))
                });
            }
        }
        // The per-window rows carry no geometry, so the marker itself is what
        // tells one piece from the next here. Joined first, because a
        // head whose id is still to come is a piece of the line after it.
        if let Some(visible) = body["visible"].as_array_mut() {
            *visible = join_fragments(std::mem::take(visible));
        }
        if !whole.is_empty() {
            if let Some(visible) = body["visible"].as_array_mut() {
                visible.retain(|row| {
                    let class = row["cls"].as_str().unwrap_or_default();
                    let Some(text) = row["t"].as_str() else {
                        return true;
                    };
                    if !message_window(class) {
                        return true;
                    }
                    // A line's spacing carries no text of its own, and a piece of
                    // a line the page already reported is not a second line.
                    let piece = text.trim();
                    !piece.is_empty()
                        && whole
                            .iter()
                            .all(|line| line.trim() != piece && !line.contains(piece))
                });
            }
        }
        // The generic window fallback may repeat a partial bitmap row.
        if let Some(visible) = body["visible"].as_array_mut() {
            visible.retain(|row| {
                row.get("w").is_some()
                    || row["window"] != "menu"
                    || row["t"]
                        .as_str()
                        .is_none_or(|text| !superseded.contains(text))
            });
        }
        superseded
    }

    /// A message the core draws one character at a time is one line, not
    /// thirty sightings. The core's own logical line is preferred (the caller
    /// drops these rows whenever it is on screen); this is the fallback for a
    /// core that has cleared `_textState` by the time the frame is sampled,
    /// when the only record of the page is its glyphs.
    fn join_message_glyphs(
        &mut self,
        body: &mut Value,
        frame: u64,
        superseded: &mut BTreeSet<String>,
    ) {
        // A page's glyphs keep their contents bitmap id on some MV builds and
        // lose it on others; both are the same line, and the id is what tells
        // one message page from the next drawn at the same height. A renderer
        // that reveals text a word at a time leaves 2–6 character pieces here
        // rather than single glyphs, and they belong to the line the same way.
        let is_message_glyph = |row: &Value| {
            row["w"] == "Window_Message"
                && row["t"]
                    .as_str()
                    .is_some_and(|text| !text.is_empty() && text.chars().count() <= 64)
                && row["x"].is_number()
                && row["y"].is_number()
        };
        self.message_rows
            .retain(|_, row| frame.saturating_sub(row.frame) <= 8);
        let mut glyphs: Vec<_> = body["drawn"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| is_message_glyph(row))
            .filter_map(|row| {
                Some((
                    row["y"].as_i64()?,
                    row["x"].as_i64()?,
                    row["s"].as_i64()?,
                    row["bitmap"].as_u64(),
                    row["t"].as_str()?,
                ))
            })
            .collect();
        if glyphs.is_empty() {
            return;
        }
        glyphs.sort_by_key(|&(y, x, _, bitmap, _)| (bitmap, y, x));
        let mut combined = BTreeMap::new();
        for (y, x, size, bitmap, text) in glyphs {
            let row = self
                .message_rows
                .entry((bitmap, y))
                .or_insert_with(|| GlyphRow {
                    frame,
                    first_x: x,
                    last_x: x,
                    text: String::new(),
                });
            let step = x.saturating_sub(row.last_x);
            // A marker whose id has not closed yet is the same line however far
            // the next glyph sits: a proportional font advances the marker's
            // wide glyphs further than the size times this step, and cutting a
            // marker in half reports a marked line as a missed one.
            if !row.text.is_empty()
                && (step <= 0
                    || (step > size.clamp(8, 128) * 3 / 2 && !marker_open(&row.text))
                    || row.text.chars().count() >= 400)
            {
                row.text.clear();
                row.first_x = x;
            }
            if !row.text.is_empty() {
                superseded.insert(row.text.clone());
            }
            row.text.push_str(text);
            row.frame = frame;
            row.last_x = x;
            let mut line = json!({"w": "Window_Message", "t": row.text, "x": row.first_x,
                                  "y": y, "s": size});
            if let Some(bitmap) = bitmap {
                line["bitmap"] = bitmap.into();
            }
            combined.insert((bitmap, y), line);
        }
        let joined: Vec<String> = combined
            .values()
            .map(|line| line["t"].as_str().unwrap_or("").to_owned())
            .collect();
        let lines = body["lines"].as_array_mut();
        if let Some(lines) = lines {
            // The assembled rows of the same page are pieces of these lines:
            // a per-glyph renderer reaches here with 2–6 character chunks, not
            // single glyphs, and both halves of a cut marker read as misses.
            lines.retain(|row| {
                row["w"] != "Window_Message"
                    || !joined
                        .iter()
                        .any(|line| row["t"].as_str().is_some_and(|text| line.contains(text)))
            });
            lines.extend(combined.into_values());
        } else if let Some(draws) = body["drawn"].as_array_mut() {
            draws.retain(|row| !is_message_glyph(row));
            draws.extend(combined.into_values());
        }
    }
}

/// The head of the marker-mode answer, repeated here because the observer must
/// not reach into the diagnostics module for every frame it reads.
const MARKER_HEAD: &str = "\u{27e6}EN\u{27e7}";
/// Marker ids are 12 letters, truncated to one more character than a label of
/// three or fewer, so an id shorter than this may still be open.
const MARKER_ID: usize = 12;

/// True when `text` ends inside a marker: an unclosed head, or an id of `A`–`P`
/// that the next glyph can still lengthen.
fn marker_open(text: &str) -> bool {
    let Some(index) = text.rfind('\u{27e6}') else {
        return false;
    };
    let tail = &text[index..];
    if MARKER_HEAD.starts_with(tail) {
        return true;
    }
    let Some(id) = tail.strip_prefix(MARKER_HEAD) else {
        return false;
    };
    !id.is_empty() && id.len() < MARKER_ID && id.bytes().all(|byte| (b'A'..=b'P').contains(&byte))
}

/// True for a window whose draws are a wrapped page of text, where one
/// baseline of one contents bitmap is one line the core wrapped: a message, a
/// scroll, a battle log, a choice list, or a plugin's relative of one.
fn message_window(window: &str) -> bool {
    ["Message", "ScrollText", "BattleLog", "ChoiceList"]
        .iter()
        .any(|part| window.contains(part))
}

/// One drawn line of a message page, collected across the frame's draws.
struct Line {
    slot: usize,
    left: i64,
    pieces: Vec<(i64, String)>,
}

/// Re-read a page of text from the draws that made it, one line per baseline.
///
/// The monitor joins a glyph run only while each glyph advances about one font
/// size, and a proportional font puts a marker's wide glyphs further apart than
/// that: the run stops in the middle of the marker, half of it reads as a line
/// the extractor never produced, and the rest of the page reads as words no
/// data file holds. Estimating the step again here fails the same way, because
/// the recorded font size is not the advance. What a draw really does carry is
/// the page (its contents bitmap) and the baseline, and in a window that wraps
/// text those two are the line.
fn join_lines(rows: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(rows.len());
    let mut lines: BTreeMap<(String, Option<u64>, i64), Line> = BTreeMap::new();
    for row in rows {
        let keyed = row["w"]
            .as_str()
            .filter(|window| message_window(window))
            .and_then(|_| {
                let text = row["t"].as_str().filter(|text| !text.is_empty())?;
                let x = row["x"].as_i64()?;
                let y = row["y"].as_i64()?;
                Some((
                    (
                        row["w"].as_str().unwrap_or_default().to_owned(),
                        row["bitmap"].as_u64(),
                        y,
                    ),
                    (x, text.to_owned()),
                ))
            });
        let Some((key, (x, text))) = keyed else {
            out.push(row);
            continue;
        };
        let slot = out.len();
        let line = lines.entry(key).or_insert_with(|| {
            out.push(row.clone());
            Line {
                slot,
                left: x,
                pieces: Vec::new(),
            }
        });
        if x < line.left {
            line.left = x;
            out[line.slot] = row.clone();
        }
        line.pieces.push((x, text));
    }
    for mut line in lines.into_values().filter(|line| line.pieces.len() > 1) {
        line.pieces.sort_by_key(|(x, _)| *x);
        let mut text = String::new();
        for (_, piece) in line.pieces {
            if text.chars().count() + piece.chars().count() > 400 {
                break;
            }
            text.push_str(&piece);
        }
        out[line.slot]["t"] = text.into();
    }
    out
}

/// True when every character of `text` is a marker character: the brackets of
/// the head, or one of the id letters `A`–`P`.
fn marker_piece(text: &str) -> bool {
    let text = text.trim_end();
    !text.is_empty()
        && text
            .chars()
            .all(|ch| ch == '\u{27e6}' || ch == '\u{27e7}' || ('A'..='P').contains(&ch))
}

/// Fold a piece into the line before it while that line is still inside a
/// marker.
///
/// The per-window rows of a frame carry no geometry, so the marker itself is the
/// only thing that says whether the next row continues this one. A piece of a
/// marker id is not a word no data file holds: it is the answer the injector
/// wrote, cut in half by an observer that stopped the run mid-marker.
fn join_fragments(rows: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(rows.len());
    for row in rows {
        let joined = out.last_mut().is_some_and(|line| join_fragment(line, &row));
        if joined {
            continue;
        }
        out.push(row);
    }
    out
}

fn join_fragment(line: &mut Value, next: &Value) -> bool {
    let (Some(text), Some(tail)) = (line["t"].as_str(), next["t"].as_str()) else {
        return false;
    };
    if line["cls"] != next["cls"]
        || !message_window(line["cls"].as_str().unwrap_or_default())
        || !marker_open(text)
        || !marker_piece(tail)
        || text.chars().count() + tail.chars().count() > 400
    {
        return false;
    }
    let joined = format!("{text}{tail}");
    line["t"] = joined.into();
    true
}

/// Every distinct string the game has shown, kept for the whole session.
///
/// The feed is a timeline; this is the answer to "what still needs fixing", and
/// the reason it exists at all is transitory text. A battle-log line that
/// scrolled past in one second stays here with the event that produced it,
/// whether or not anyone was watching the console when it appeared.
#[derive(Debug)]
pub struct Ledger {
    order: Vec<String>,
    entries: BTreeMap<String, Record>,
    src_lang: String,
    tgt_lang: String,
    dirty: bool,
    identities: BTreeMap<String, String>,
    checked_draws: HashSet<String>,
    runtime_queue: BTreeSet<String>,
    superseded_draws: BTreeSet<String>,
    draw_runs: DrawRuns,
    /// Untranslated sightings for Auto fix, while it is on.
    fixes: Option<Vec<FixSighting>>,
    /// Untranslated runtime text Auto fix did not take, by window class and
    /// reason, while it is on. Counts only, for `autofix-explain`.
    fix_drops: BTreeMap<(String, &'static str), usize>,
    /// Content digest of the last written screen snapshot (without `tick`,
    /// `ts`, `playtime`, `drawn`, `lines`) and its last non-empty `drawn`/`lines`
    /// digest, used by `Collector::record` to skip pure liveness beats.
    last_screen: Option<[u8; 32]>,
    last_drawn: Option<[u8; 32]>,
}

/// One untranslated sighting Auto fix can act on: an extracted line shown
/// without its translation, or source-language text drawn that matches no
/// extracted line (runtime-only).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FixSighting {
    /// The extracted source, or the drawn text when runtime-only.
    pub text: String,
    /// The drawn text, when it differs from its extracted source.
    pub drawn: Option<String>,
    pub runtime_only: bool,
    /// The plugin file that drew it, when the monitor could tell.
    pub plugin: Option<String>,
    pub scene: Option<String>,
    pub map: Option<usize>,
    /// The window or draw call, for the issue log.
    pub whence: String,
    /// The name a visible name box shows, for a message's speaker.
    pub speaker: Option<String>,
}

/// The text of a visible name box in a snapshot: the speaker of the message
/// on screen. Only a window whose class names a name box counts.
fn name_box(body: &Value) -> Option<String> {
    let name_box = |class: &str| {
        let class = class.to_ascii_lowercase();
        ["namebox", "namewindow", "nameplate"]
            .iter()
            .any(|part| class.contains(part))
    };
    body["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|window| window["w"].as_str().is_some_and(name_box))
        .filter_map(|window| window["text"].as_str())
        .chain(
            screen_rows(body)
                .filter(|row| row["cls"].as_str().is_some_and(name_box))
                .filter_map(|row| row["t"].as_str()),
        )
        .map(str::trim)
        .find(|text| !text.is_empty() && !text.contains('\n'))
        .map(str::to_owned)
}

fn snapshot_place(body: &Value) -> (Option<String>, Option<usize>) {
    (
        body["scene"].as_str().map(str::to_owned),
        body["mapId"]
            .as_u64()
            .and_then(|id| usize::try_from(id).ok())
            .filter(|id| *id > 0),
    )
}

/// The window class in a sighting's `whence`: a class name is code, not game
/// text; anything else is counted as `other`.
pub(crate) fn window_class(whence: &str) -> String {
    let owner = whence.split(" at ").next().unwrap_or_default();
    let identifier = owner
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
    let class = identifier
        && ["Window_", "Scene_", "Sprite_"]
            .iter()
            .any(|prefix| owner.starts_with(prefix));
    if class || matches!(owner, "drawn" | "battle log" | "menu" | "Bitmap") {
        owner.to_owned()
    } else {
        "other".to_owned()
    }
}

/// The window class that drew a text, when the snapshot names one.
/// A draw that no visible row matches (a line assembled from its glyphs, a
/// step of a growing line) is attributed to the window that owns its bitmap.
fn draw_class(body: &Value, text: &str) -> Option<String> {
    screen_rows(body)
        .filter(|row| row["t"].as_str() == Some(text))
        .find_map(|row| row["cls"].as_str())
        .or_else(|| {
            ["lines", "drawn"]
                .iter()
                .flat_map(|field| body[*field].as_array().into_iter().flatten())
                .filter(|row| row["t"].as_str() == Some(text))
                .filter_map(|row| row["w"].as_str())
                .find(|owner| *owner != "Bitmap")
        })
        .map(str::to_owned)
}

/// The plugin the monitor attributed a drawn text to.
fn draw_plugin(body: &Value, text: &str) -> Option<String> {
    ["visible", "drawn", "lines"]
        .iter()
        .flat_map(|field| body[*field].as_array().into_iter().flatten())
        .filter(|row| row["t"].as_str() == Some(text))
        .find_map(|row| row["plugin"].as_str())
        .map(str::to_owned)
}

impl Ledger {
    fn take_fixes(&mut self) -> Vec<FixSighting> {
        self.fixes.as_mut().map(std::mem::take).unwrap_or_default()
    }

    pub fn new(src: &str, tgt: &str) -> Self {
        Self {
            order: Vec::new(),
            entries: BTreeMap::new(),
            src_lang: src.to_string(),
            tgt_lang: tgt.to_string(),
            dirty: false,
            identities: BTreeMap::new(),
            checked_draws: HashSet::new(),
            runtime_queue: BTreeSet::new(),
            superseded_draws: BTreeSet::new(),
            draw_runs: DrawRuns::default(),
            fixes: None,
            fix_drops: BTreeMap::new(),
            last_screen: None,
            last_drawn: None,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn judged_count(&self) -> usize {
        self.entries.values().filter(|r| r.judged).count()
    }

    pub fn untranslated_count(&self) -> usize {
        self.entries.values().filter(|r| r.untranslated).count()
    }

    /// The strings the game showed most recently, newest first, for the handful
    /// of rows a live panel has room for. The ledger keeps everything; this is
    /// only the part a person can read while the game is running.
    pub fn recent(&self, n: usize) -> Vec<(&str, &Record)> {
        let mut all: Vec<(&String, &Record)> = self.entries.iter().collect();
        all.sort_by(|a, b| {
            b.1.last_frame
                .cmp(&a.1.last_frame)
                .then_with(|| a.0.cmp(b.0))
        });
        all.into_iter()
            .take(n)
            .map(|(k, r)| (k.as_str(), r))
            .collect()
    }

    /// Is this worth a reader's attention? Control codes are masked first, so a
    /// line that is only `\C[3]` or an icon name, a damage number or a heart
    /// glyph cannot fill the report that a human has to scan.
    fn worth_reading(masked: &str) -> bool {
        crate::rpgmaker::is_translatable(masked)
    }

    /// How one string is shown to a human, in the console and in the report.
    pub fn line(
        text: &str,
        kind: &str,
        whence: &str,
        hint: Option<&str>,
        untranslated: bool,
    ) -> String {
        let flat: String = text
            .chars()
            .take(120)
            .collect::<String>()
            .replace('\n', " / ");
        let mark = if untranslated {
            "  ← still source language"
        } else {
            ""
        };
        let mut out = format!("[{kind}] {flat}{mark}");
        if !whence.is_empty() {
            out.push_str(&format!("\n    {whence}"));
        }
        if let Some(h) = hint {
            out.push_str(&format!("\n    {h}"));
        }
        out
    }

    /// Add every string in one snapshot; return one line per string never seen
    /// before, which is what makes a flash of text impossible to miss.
    pub fn note(&mut self, body: &Value) -> Vec<String> {
        self.note_with_activity(body, None)
    }

    fn note_with_activity(
        &mut self,
        body: &Value,
        coverage: Option<&CoverageActivity>,
    ) -> Vec<String> {
        let mut snapshot = body.clone();
        for prefix in self.draw_runs.normalize(&mut snapshot) {
            let identity = sighting_key(&prefix);
            let key = string_key(&prefix);
            if self
                .entries
                .get(self.identities.get(&identity).unwrap_or(&prefix))
                .is_some_and(|rec| rec.kind != "drawn" && !rec.provisional)
            {
                continue;
            }
            self.checked_draws.remove(&prefix);
            self.runtime_queue.remove(&key);
            self.superseded_draws.insert(key);
            if let Some(text) = self.identities.get(&identity) {
                if self
                    .entries
                    .get(text)
                    .is_some_and(|rec| rec.kind == "drawn" || rec.provisional)
                {
                    self.entries.remove(text);
                    self.order.retain(|entry| entry != text);
                    self.identities.remove(&identity);
                }
            }
            self.dirty = true;
        }
        let body = &snapshot;
        let playtime = body.get("playtime").and_then(|p| p.as_u64()).unwrap_or(0);
        let mut fresh = Vec::new();
        let sightings = if let Some(coverage) = coverage {
            self.queue_draws(body, &coverage.context);
            measured_strings(body)
        } else if body["rendered_windows"] == true {
            measured_strings(body)
        } else {
            feed_strings(body)
        };
        for s in sightings {
            let text = s.text.trim().to_string();
            if text.is_empty() || crate::codes::text_key_only(&text) {
                continue;
            }
            if coverage.is_none() && !Self::worth_reading(&crate::codes::mask_codes(&text).0) {
                continue;
            }
            let provisional = s.kind == "window" && s.whence == "menu" && s.file_hint.is_none();
            let context = coverage.map(|coverage| &coverage.context);
            let identity = if context.is_some() {
                sighting_key(&text)
            } else {
                text.clone()
            };
            let source =
                context.and_then(|context| context.source_for(&text, s.file_hint.as_deref()));
            let previous = self
                .identities
                .entry(identity.clone())
                .or_insert_with(|| text.clone());
            match self.entries.get_mut(previous) {
                Some(rec) => {
                    rec.seen += 1;
                    rec.provisional &= provisional;
                    rec.last_playtime = playtime;
                    rec.last_frame = self.draw_runs.frame;
                    // A better-attributed sighting wins: "drawn by a bitmap" is
                    // strictly less useful than "common event 1, command 1".
                    if (rec.whence.is_empty() && !s.whence.is_empty())
                        || (rec.file_hint.is_none() && s.file_hint.is_some())
                    {
                        self.dirty = true;
                        rec.whence = s.whence;
                    }
                    if rec.file_hint.is_none() {
                        rec.file_hint = s.file_hint;
                    }
                    if rec.diagnostic && source.is_some() {
                        rec.diagnostic = false;
                        rec.queue_key = source
                            .filter(|source| {
                                context.is_some_and(|context| context.pending.contains(*source))
                            })
                            .map(string_key);
                        self.dirty = true;
                    }
                    if rec.file_hint.is_some() || (rec.kind == "drawn" && s.kind != "drawn") {
                        rec.kind = s.kind;
                    }
                }
                None => {
                    let verdict =
                        if context.is_some_and(|context| context.answers.contains(&identity)) {
                            "complete"
                        } else if context
                            .is_some_and(|context| context.partial_answers.contains_key(&identity))
                        {
                            "partial"
                        } else {
                            crate::scriptcheck::observed_completeness(
                                &text,
                                &self.src_lang,
                                &self.tgt_lang,
                            )
                        };
                    let untranslated = matches!(verdict, "untranslated" | "partial");
                    let queue_key = source
                        .filter(|source| {
                            verdict != "complete"
                                && context.is_some_and(|context| context.pending.contains(*source))
                        })
                        .map(string_key);
                    let diagnostic = untranslated && source.is_none();
                    // Auto fix takes every extracted line drawn untranslated:
                    // one with no answer is asked, one answered gets its
                    // live row.
                    if let (Some(fixes), Some(source)) = (
                        &mut self.fixes,
                        source.filter(|_| queue_key.is_some() || untranslated),
                    ) {
                        let (scene, map) = snapshot_place(body);
                        fixes.push(FixSighting {
                            text: source.to_owned(),
                            drawn: (source != text).then(|| text.clone()),
                            runtime_only: false,
                            plugin: None,
                            scene,
                            map,
                            whence: s.whence.clone(),
                            speaker: name_box(body),
                        });
                    }
                    if diagnostic {
                        if let Some(context) = context {
                            self.queue_runtime_line(body, &text, &s.whence, context);
                        }
                    }
                    if let Some(coverage) = coverage.filter(|coverage| {
                        (diagnostic || queue_key.is_some())
                            && coverage.active.load(Ordering::Relaxed)
                    }) {
                        let disposition = if queue_key.is_some()
                            || self.runtime_queue.contains(&string_key(&text))
                        {
                            Disposition::NextTranslate
                        } else {
                            Disposition::CoverageReport
                        };
                        activity::emit(Some(&coverage.game), || {
                            ActivityKind::Gameplay(GameplayEvent::Untranslated {
                                text: text.clone(),
                                location: activity_location(&s),
                                disposition,
                            })
                        });
                    }
                    fresh.push(Ledger::line(
                        &text,
                        &s.kind,
                        &s.whence,
                        s.file_hint.as_deref(),
                        untranslated,
                    ));
                    self.entries.insert(
                        text.clone(),
                        Record {
                            kind: s.kind,
                            whence: s.whence,
                            file_hint: s.file_hint,
                            seen: 1,
                            first_playtime: playtime,
                            last_playtime: playtime,
                            last_frame: self.draw_runs.frame,
                            untranslated,
                            judged: verdict != "unknown",
                            queue_key,
                            diagnostic,
                            provisional,
                        },
                    );
                    self.order.push(text);
                }
            }
        }
        fresh
    }
}

impl Ledger {
    /// Untranslated window text that matches no extracted line: the text a
    /// plugin assembles (a log entry, a custom list) is a runtime-only line
    /// too, the same as a drawn one.
    fn queue_runtime_line(
        &mut self,
        body: &Value,
        text: &str,
        whence: &str,
        context: &CoverageContext,
    ) {
        let shown = crate::engine::mvmz::resolve::shown(text);
        if !self.checked_draws.insert(shown.clone()) {
            return;
        }
        let dropped = if !context.backstop_enabled {
            Some("backstop_off")
        } else if !bounded_display(&shown) {
            Some("too_long_or_no_letters")
        } else if !crate::engine::mvmz::textfit::plain_display(&shown) {
            Some("codes_in_text")
        } else if context.extracted.contains(&shown) {
            Some("extracted_line")
        } else if context.answers.contains(&sighting_key(&shown)) {
            Some("answered")
        } else if !runtime_source_language(&shown, &self.src_lang, &self.tgt_lang) {
            Some("language_unsure")
        } else {
            None
        };
        if let Some(reason) = dropped {
            if self.fixes.is_some() {
                *self
                    .fix_drops
                    .entry((window_class(whence), reason))
                    .or_default() += 1;
            }
            return;
        }
        let (usable, reviewed) = crate::engine::mvmz::textfit::assess_runtime(
            context
                .cache
                .as_ref()
                .and_then(|cache| cache.get_with_meta(&shown)),
            &shown,
        );
        if !usable && !reviewed {
            self.runtime_queue.insert(string_key(&shown));
            self.dirty = true;
        }
        if let Some(fixes) = &mut self.fixes {
            let (scene, map) = snapshot_place(body);
            fixes.push(FixSighting {
                plugin: draw_plugin(body, text),
                text: shown,
                drawn: None,
                runtime_only: true,
                scene,
                map,
                whence: whence.to_owned(),
                speaker: name_box(body),
            });
        }
    }

    fn queue_draws(&mut self, body: &Value, context: &CoverageContext) {
        if !context.backstop_enabled {
            return;
        }
        for text in draw_texts(body) {
            if !runtime_display(&text)
                || !self.checked_draws.insert(text.clone())
                || context.extracted.contains(&text)
                // An extracted line drawn with its codes resolved is asked
                // as that line.
                || context.source_for(&text, None).is_some()
                || context.answers.contains(&sighting_key(&text))
                || !runtime_source_language(&text, &self.src_lang, &self.tgt_lang)
            {
                continue;
            }
            let (usable, reviewed) = crate::engine::mvmz::textfit::assess_runtime(
                context
                    .cache
                    .as_ref()
                    .and_then(|cache| cache.get_with_meta(&text)),
                &text,
            );
            if !usable && !reviewed {
                self.runtime_queue.insert(string_key(&text));
                self.dirty = true;
            }
            // Drawn in the source language with an answer: its live row is
            // missing, and Auto fix writes it.
            if let Some(fixes) = &mut self.fixes {
                let (scene, map) = snapshot_place(body);
                fixes.push(FixSighting {
                    plugin: draw_plugin(body, &text),
                    whence: draw_class(body, &text).unwrap_or_else(|| "drawn".into()),
                    text,
                    drawn: None,
                    runtime_only: true,
                    scene,
                    map,
                    speaker: name_box(body),
                });
            }
        }
    }

    fn queued_changes(&self) -> BTreeSet<String> {
        self.entries
            .values()
            .filter_map(|record| record.queue_key.clone())
            .chain(self.runtime_queue.iter().cloned())
            .collect()
    }

    /// The whole session, one JSON object per line, for scripts and diffing.
    pub fn jsonl(&self) -> String {
        let mut out = String::new();
        for text in &self.order {
            let Some(r) = self.entries.get(text) else {
                continue;
            };
            let line = json!({
                "v": STRINGS_VERSION,
                "text": text,
                "kind": r.kind,
                "where": r.whence,
                "file": r.file_hint,
                "seen": r.seen,
                "first_playtime": r.first_playtime,
                "last_playtime": r.last_playtime,
                "untranslated": r.untranslated,
                "source_language": self.src_lang,
                "target_language": self.tgt_lang,
            });
            out.push_str(&line.to_string());
            out.push('\n');
        }
        out
    }

    /// The report a person reads: what the player is still shown in the source
    /// language, and where to go and change it. Newest first, because the line
    /// that started this session is the one they are looking for.
    pub fn report(&self) -> String {
        let mut out = format!(
            "{REPORT_PREFIX}{REPORT_VERSION}\n# Still in {} → {} for this game ({} of {} strings seen)\n",
            self.src_lang,
            self.tgt_lang,
            self.untranslated_count(),
            self.entries.len()
        );
        out.push_str("# Newest first. A [script] entry came from a Script event command.\n");
        let mut found = 0usize;
        for text in self.order.iter().rev() {
            let Some(r) = self.entries.get(text) else {
                continue;
            };
            if !r.untranslated {
                continue;
            }
            found += 1;
            out.push_str(&format!("\n[{kind}] {text}\n", kind = r.kind));
            out.push_str(&format!(
                "    seen {n}x · playtime {pt}s\n",
                n = r.seen,
                pt = r.last_playtime
            ));
            if !r.whence.is_empty() {
                out.push_str(&format!("    {w}\n", w = r.whence));
            }
            if let Some(h) = &r.file_hint {
                out.push_str(&format!("    {h}\n"));
            }
        }
        if found == 0 {
            out.push_str("\n(none judged untranslated)\n");
        }
        out
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Measurement {
    pub distinct: usize,
    pub judged: usize,
    pub untranslated: usize,
}

impl Measurement {
    pub fn percent(self) -> Option<String> {
        (self.judged > 0).then(|| {
            let translated = self.judged.saturating_sub(self.untranslated);
            // Truncate the displayed percentage so 98.99% cannot meet the 99% bar.
            let tenths = translated as u128 * 1_000 / self.judged as u128;
            format!("{}.{:01}%", tenths / 10, tenths % 10)
        })
    }

    pub fn summary(self) -> String {
        self.percent().map_or_else(
            || "On-screen coverage unavailable (no judged strings)".into(),
            |percent| {
                format!(
                    "{percent} of on-screen text translated ({} of {} judged)",
                    self.judged.saturating_sub(self.untranslated),
                    self.judged
                )
            },
        )
    }
}

pub(crate) const COMPACT_VERSION: u64 = 1;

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
    feed: PathBuf,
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

struct CoverageSession {
    feed: PathBuf,
    summary: PathBuf,
    queue: PathBuf,
    lease: Mutex<Option<ActiveSessionLease>>,
}

pub(crate) use crate::game_store::coverage_dir;

impl CoverageSession {
    fn new(game: &Path, src: &str, tgt: &str) -> Result<Self> {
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
                        lease: Mutex::new(Some(lease)),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn release_active(&self) {
        self.lease.lock().unwrap_or_else(|p| p.into_inner()).take();
    }

    fn write(&self, ledger: &Ledger, queued: BTreeSet<String>) -> Result<()> {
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
            existing.extend(queued);
        })
    }
}

impl Ledger {
    pub(crate) fn measurement(&self) -> Measurement {
        Measurement {
            distinct: self.len(),
            judged: self.judged_count(),
            untranslated: self.untranslated_count(),
        }
    }
}

fn coverage_summaries(game: &Path, src: &str, tgt: &str) -> Result<Vec<PathBuf>> {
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
    crate::config::parse_json_record(&bytes, "coverage session", 1)?;
    Ok(serde_json::from_slice(&bytes)?)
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
struct FeedRead {
    offset: u64,
    revision: Option<crate::platform::FileRevision>,
    head: Vec<u8>,
    tail: Vec<u8>,
    runs: DrawRuns,
    /// Every measured sighting by key; the summary's diagnostic set picks
    /// from them when they are visited.
    sightings: BTreeMap<String, Seen>,
}

static FEED_READS: std::sync::LazyLock<Mutex<HashMap<PathBuf, FeedRead>>> =
    std::sync::LazyLock::new(Mutex::default);

thread_local! {
    /// Rows decoded by [`visit_diagnostic_sightings`] on this thread: tests
    /// check a second read of the same feed decodes none of the old ones.
    static FEED_ROWS_DECODED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn feed_rows_decoded() -> u64 {
    FEED_ROWS_DECODED.with(std::cell::Cell::get)
}

fn visit_diagnostic_sightings(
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

fn display_kind(kind: &str) -> bool {
    matches!(kind, "drawn" | "window" | "choice")
}

fn draw_texts(body: &Value) -> impl Iterator<Item = String> + '_ {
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

fn bounded_display(text: &str) -> bool {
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

const SIGHTING_ANCHOR_BYTES: usize = 64;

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

fn read_slice(file: &mut std::fs::File, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn matches_anchors(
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
                    .is_none_or(|value| crate::lang::selection::same_language(value, language))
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
    let src = crate::lang::selection::effective_source_language(&cfg, None, &game.path)?
        .unwrap_or_default();
    let configured = crate::lang::selection::target_language(&cfg);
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

fn is_screen_snapshot(v: &Value) -> bool {
    v.get("scene").is_some()
        || v.get("windows").is_some()
        || v.get("visible").is_some()
        || v.get("drawn").is_some()
}

fn has_event_payload(v: &Value) -> bool {
    for key in ["src", "scripts", "log", "overflow", "sites"] {
        if v.get(key)
            .and_then(Value::as_array)
            .is_some_and(|rows| !rows.is_empty())
        {
            return true;
        }
    }
    if let Some(comments) = v.get("comments") {
        if !comments.is_null() && comments.as_array().is_none_or(|rows| !rows.is_empty()) {
            return true;
        }
    }
    false
}

fn hash_json_value(hasher: &mut Sha256, value: &Value) {
    match value {
        Value::Null => hasher.update([0]),
        Value::Bool(b) => hasher.update([1, u8::from(*b)]),
        Value::Number(n) => {
            hasher.update([2]);
            let text = n.to_string();
            hasher.update((text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
        Value::String(text) => {
            hasher.update([3]);
            hasher.update((text.len() as u64).to_le_bytes());
            hasher.update(text.as_bytes());
        }
        Value::Array(items) => {
            hasher.update([4]);
            hasher.update((items.len() as u64).to_le_bytes());
            for item in items {
                hash_json_value(hasher, item);
            }
        }
        Value::Object(map) => {
            hasher.update([5]);
            let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
            keys.sort_unstable();
            hasher.update((keys.len() as u64).to_le_bytes());
            for key in keys {
                hasher.update((key.len() as u64).to_le_bytes());
                hasher.update(key.as_bytes());
                hash_json_value(hasher, &map[key]);
            }
        }
    }
}

fn snapshot_digests(v: &Value) -> ([u8; 32], Option<[u8; 32]>) {
    let mut screen = Sha256::new();
    if let Some(map) = v.as_object() {
        let mut keys: Vec<&str> = map
            .keys()
            .map(String::as_str)
            .filter(|key| !matches!(*key, "tick" | "ts" | "playtime" | "drawn" | "lines"))
            .collect();
        keys.sort_unstable();
        screen.update((keys.len() as u64).to_le_bytes());
        for key in keys {
            screen.update((key.len() as u64).to_le_bytes());
            screen.update(key.as_bytes());
            hash_json_value(&mut screen, &map[key]);
        }
    } else {
        hash_json_value(&mut screen, v);
    }

    let has_drawn = v
        .get("drawn")
        .and_then(Value::as_array)
        .is_some_and(|rows| !rows.is_empty());
    let has_lines = v
        .get("lines")
        .and_then(Value::as_array)
        .is_some_and(|rows| !rows.is_empty());
    let drawn = if has_drawn || has_lines {
        let mut h = Sha256::new();
        hash_json_value(&mut h, &v["drawn"]);
        hash_json_value(&mut h, &v["lines"]);
        Some(h.finalize().into())
    } else {
        None
    };
    (screen.finalize().into(), drawn)
}

impl Collector {
    pub fn new(dir: PathBuf) -> Result<Self> {
        Self::with_languages(dir, "Japanese", "English")
    }

    /// The pair the report judges a string against: a session translating
    /// Chinese has no business flagging Japanese as untranslated.
    pub fn with_languages(dir: PathBuf, src: &str, tgt: &str) -> Result<Self> {
        std::fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            events: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            last_seen_ms: AtomicU64::new(0),
            ledger: Mutex::new(Ledger::new(src, tgt)),
            activity: None,
            session: None,
        })
    }

    pub(crate) fn track_activity(
        &mut self,
        game: &Game,
        cfg: &Settings,
        src: &str,
        tgt: &str,
    ) -> Result<()> {
        self.activity = Some(CoverageActivity {
            game: GameRef::from(game),
            active: AtomicBool::new(false),
            context: CoverageContext::new(game, cfg, src, tgt)?,
        });
        self.session = Some(CoverageSession::new(&game.path, src, tgt)?);
        Ok(())
    }

    pub(crate) fn coverage_started(&self) {
        if let Some(coverage) = &self.activity {
            let _ledger = self.ledger.lock().unwrap_or_else(|p| p.into_inner());
            coverage.active.store(true, Ordering::Relaxed);
            activity::emit(Some(&coverage.game), || {
                ActivityKind::Gameplay(GameplayEvent::CoverageStarted)
            });
        }
    }

    fn coverage_stopped(&self) -> Result<Measurement> {
        let ledger = self.ledger.lock().unwrap_or_else(|p| p.into_inner());
        let measurement = ledger.measurement();
        if let Some(coverage) = &self.activity {
            coverage.active.store(false, Ordering::Relaxed);
            activity::emit(Some(&coverage.game), || {
                ActivityKind::Gameplay(GameplayEvent::CoverageStopped {
                    distinct: measurement.distinct,
                    untranslated: measurement.untranslated,
                })
            });
        }
        if let Some(session) = &self.session {
            let result = session.write(&ledger, ledger.queued_changes());
            session.release_active();
            result?;
        }
        Ok(measurement)
    }

    /// Start collecting untranslated sightings for Auto fix.
    pub(crate) fn start_fixes(&self) {
        let mut ledger = self.ledger.lock().unwrap_or_else(|p| p.into_inner());
        ledger.fixes.get_or_insert_with(Vec::new);
    }

    pub(crate) fn scan(&self) -> Option<Arc<crate::pipeline::scan_memo::Scan>> {
        self.activity
            .as_ref()
            .and_then(|coverage| coverage.context.scan.clone())
    }

    /// Hand the scan the monitor started from to an Auto fix session.
    pub(crate) fn seed_scan(&self, memo: &crate::pipeline::scan_memo::ScanMemo) {
        if let Some(scan) = self.scan() {
            memo.seed(scan);
        }
    }

    /// The sightings since the last call.
    pub(crate) fn take_fixes(&self) -> Vec<FixSighting> {
        let mut ledger = self.ledger.lock().unwrap_or_else(|p| p.into_inner());
        ledger.take_fixes()
    }

    /// The monitor may be holding the ledger while it writes its feed.
    /// A frame leaves its sightings queued until the next poll in that case.
    pub(crate) fn try_take_fixes(&self) -> Vec<FixSighting> {
        match self.ledger.try_lock() {
            Ok(mut ledger) => ledger.take_fixes(),
            Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner().take_fixes(),
            Err(std::sync::TryLockError::WouldBlock) => Vec::new(),
        }
    }

    /// The extracted lines of an area that had no usable translation when the
    /// session started, in the order a player meets them.
    pub(crate) fn area_pending(&self, area: &crate::engine::mvmz::areas::Area) -> Vec<String> {
        self.pending_of(|areas| areas.texts(area))
    }

    /// A map's own untranslated extracted lines and lookahead candidates.
    pub(crate) fn map_pending(&self, id: usize) -> Vec<String> {
        self.pending_of(|areas| areas.map_texts(id))
    }

    fn pending_of<'a>(
        &'a self,
        texts: impl FnOnce(&'a crate::engine::mvmz::areas::Areas) -> Vec<&'a str>,
    ) -> Vec<String> {
        let Some(coverage) = &self.activity else {
            return Vec::new();
        };
        let context = &coverage.context;
        texts(&context.areas)
            .into_iter()
            // Lookahead candidates are not extracted, so they count as pending.
            .filter(|text| context.pending.contains(*text) || !context.extracted.contains(*text))
            .map(str::to_owned)
            .collect()
    }

    fn today() -> String {
        chrono::Local::now().format("%Y%m%d").to_string()
    }

    /// Record one snapshot. Returns a line for every string the game has never
    /// shown before, so the caller can announce it the moment it appears —
    /// including text that was already gone again by the time anyone looked.
    pub fn record(&self, body: &[u8]) -> Result<Vec<String>> {
        let v = decode_snapshot(body)?;
        let mut ledger = self.ledger.lock().unwrap_or_else(|p| p.into_inner());
        let is_screen = is_screen_snapshot(&v);
        let (screen_digest, drawn_digest) = if is_screen {
            let (screen, drawn) = snapshot_digests(&v);
            (Some(screen), drawn)
        } else {
            (None, None)
        };
        // A pure liveness beat carries no new screen state, no new draws, and
        // no event payload (`src`/`scripts`/`log`/`overflow`/`comments`/`sites`).
        // Skipping its append and `latest.json` rewrite prevents multi-hundred-MB
        // session histories on static screens while keeping `/status` liveness fresh.
        let pure_beat = is_screen
            && !has_event_payload(&v)
            && ledger.last_screen == screen_digest
            && (drawn_digest.is_none() || ledger.last_drawn == drawn_digest);
        if pure_beat {
            self.events.fetch_add(1, Ordering::Relaxed);
            self.last_seen_ms.store(now_ms(), Ordering::Relaxed);
            return Ok(Vec::new());
        }
        if is_screen {
            let screen_changed = ledger.last_screen != screen_digest;
            ledger.last_screen = screen_digest;
            if drawn_digest.is_some() {
                ledger.last_drawn = drawn_digest;
            } else if screen_changed {
                ledger.last_drawn = None;
            }
        }
        let path = self
            .session
            .as_ref()
            .map(|session| session.feed.clone())
            .unwrap_or_else(|| crate::game_store::daily_feed(&self.dir, &Self::today()));
        let mut line = serde_json::to_string(&v)?;
        line.push('\n');
        crate::game_store::append_jsonl(&path, line.as_bytes())?;
        crate::config::atomic_write(
            &crate::game_store::latest_snapshot(&self.dir),
            line.as_bytes(),
        )?;
        self.events.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(line.len() as u64, Ordering::Relaxed);
        self.last_seen_ms.store(now_ms(), Ordering::Relaxed);
        let fresh = ledger.note_with_activity(&v, self.activity.as_ref());
        if let Some(session) = &self.session {
            if !fresh.is_empty() || ledger.dirty || !session.summary.exists() {
                ledger.dirty = true;
                session.write(&ledger, ledger.queued_changes())?;
                ledger.dirty = false;
                ledger.runtime_queue.clear();
                ledger.superseded_draws.clear();
                for record in ledger.entries.values_mut() {
                    record.queue_key = None;
                }
            }
        }
        Ok(fresh)
    }

    pub fn status_json(&self) -> String {
        let age = now_ms().saturating_sub(self.last_seen_ms.load(Ordering::Relaxed));
        let measurement = {
            let ledger = self.ledger.lock().unwrap_or_else(|p| p.into_inner());
            ledger.measurement()
        };
        json!({
            "events": self.events.load(Ordering::Relaxed),
            "bytes": self.bytes.load(Ordering::Relaxed),
            "strings": measurement.distinct,
            "judged": measurement.judged,
            "coverage": measurement.percent(),
            "untranslated": measurement.untranslated,
            "last_seen_seconds_ago": age / 1000,
            "dir": self.dir.display().to_string(),
        })
        .to_string()
    }
}

/// Handle one connection. Returns true when a feed event was recorded.
pub fn handle_conn(stream: &mut TcpStream, state: &Collector) -> bool {
    let mut buf = vec![0u8; 4 * 1024 * 1024]; // 4 MB cap: feed lines are ~KB
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .ok();
    stream
        .set_write_timeout(Some(std::time::Duration::from_secs(5)))
        .ok();
    let mut filled = 0usize;
    let mut parsed: Option<(String, String, Vec<u8>)> = None;
    while filled < buf.len() {
        match stream.read(&mut buf[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                filled += n;
                match parse_http(&buf[..filled]) {
                    Ok(v) => {
                        parsed = Some(v);
                        break;
                    }
                    Err(e) if e != "incomplete headers" && e != "incomplete body" => break,
                    Err(_) => continue,
                }
            }
        }
    }
    let Some((method, path, body)) = parsed else {
        let _ = stream.write_all(response("400 Bad Request", "{}").as_bytes());
        return false;
    };
    // CORS is open on purpose: the collector binds loopback, and the only
    // useful cross-origin caller is a game page with a file:// origin.
    if method == "OPTIONS" {
        let _ = stream.write_all(
            "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\n\
             Access-Control-Allow-Headers: Content-Type\r\n\
             Access-Control-Allow-Methods: POST, GET, OPTIONS\r\nConnection: close\r\n\r\n"
                .as_bytes(),
        );
        return false;
    }
    match path.as_str() {
        "/feed" if method == "POST" => {
            let (status, body) = match state.record(&body) {
                Ok(_) => ("200 OK", json!({"ok": true})),
                Err(e) => (
                    "400 Bad Request",
                    json!({"ok": false, "error": format!("{e:#}")}),
                ),
            };
            let _ = stream.write_all(response(status, &body.to_string()).as_bytes());
            status == "200 OK"
        }
        "/latest" => {
            let result = match std::fs::read(crate::game_store::latest_snapshot(&state.dir)) {
                Ok(bytes) => decode_snapshot(&bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    Ok(json!({"v": FEED_VERSION, "windows": [], "drawn": []}))
                }
                Err(e) => Err(e.into()),
            };
            let (status, body) = match result {
                Ok(body) => ("200 OK", body),
                Err(e) => (
                    "500 Internal Server Error",
                    json!({"error": format!("latest.json: {e:#}")}),
                ),
            };
            let _ = stream.write_all(response(status, &body.to_string()).as_bytes());
            false
        }
        "/status" => {
            let s = state.status_json();
            let _ = stream.write_all(response("200 OK", &s).as_bytes());
            false
        }
        _ => {
            let _ = stream.write_all(response("404 Not Found", "{}").as_bytes());
            false
        }
    }
}

/// One-line summary of a snapshot for the console: what the player sees.
pub fn summarize(body: &Value) -> String {
    let scene = body.get("scene").and_then(|s| s.as_str()).unwrap_or("?");
    let mut parts = vec![scene.to_string()];
    if let Some(ws) = body.get("windows").and_then(|w| w.as_array()) {
        for w in ws {
            let cls = w.get("w").and_then(|x| x.as_str()).unwrap_or("?");
            if let Some(t) = w.get("text").and_then(|t| t.as_str()) {
                let flat: String = t.chars().take(70).collect::<String>();
                parts.push(format!("{cls}: {}", flat.replace('\n', " / ")));
            }
            if let Some(items) = w.get("items").and_then(|i| i.as_array()) {
                let j: Vec<String> = items
                    .iter()
                    .filter_map(|i| i.as_str())
                    .map(|s| s.chars().take(18).collect())
                    .collect();
                if !j.is_empty() {
                    parts.push(format!("{cls}[{}]", j.join(" | ")));
                }
            }
        }
    }
    // Everything read from a source other than a window. Before this, the
    // console printed only window text — which a game that draws its own text
    // never populates, so a screenful of strings scrolled past in silence.
    let mut extra = 0usize;
    for s in feed_strings(body) {
        if matches!(s.kind.as_str(), "window" | "choice") {
            continue;
        }
        if extra == 6 {
            parts.push("…".into());
            break;
        }
        extra += 1;
        let flat: String = s.text.chars().take(70).collect::<String>();
        parts.push(format!("[{}] {}", s.kind, flat.replace('\n', " / ")));
    }
    parts.join("  \u{b7}  ")
}

/// Tail the game-folder feed file the plugin appends to, recording every
/// complete line and printing a console line whenever the on-screen summary
/// changes. Polling (300 ms) is deliberate: it survives the file being
/// rotated by a fresh session and needs no platform watcher crate.
pub fn tail_and_display(
    path: &std::path::Path,
    state: &Collector,
    mut should_stop: impl FnMut() -> bool,
    log: &mut dyn FnMut(&str),
) {
    let mut last_summary = String::new();
    let mut reader = crate::game_store::MonitorRead::default();
    loop {
        let stopping = should_stop();
        let chunk = reader.read(path).unwrap_or_default();
        for raw in chunk.split(|byte| *byte == b'\n') {
            let Ok(line) = std::str::from_utf8(raw) else {
                continue;
            };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let fresh = match state.record(line.as_bytes()) {
                Ok(fresh) => fresh,
                Err(e) => {
                    log(&format!("could not record the observer feed: {e:#}"));
                    if let Some(coverage) = &state.activity {
                        activity::problem(
                            Some(&coverage.game),
                            Severity::Warning,
                            &format!("{e:#}"),
                            "continuing to read the observer feed",
                        );
                    }
                    continue;
                }
            };
            // Announce each string the first time the game shows it. This is the
            // line the user is waiting for when text flashed by too fast to read.
            for f in &fresh {
                for l in f.lines() {
                    log(&format!("  {l}"));
                }
            }
            if let Ok(v) = serde_json::from_str::<Value>(line) {
                let s = summarize(&v);
                if s != last_summary {
                    last_summary = s.clone();
                    log(&s);
                }
            }
        }
        if stopping {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

/// Dropping the listener closes the listening socket before a replacement
/// session can bind, even if the old worker is still handling a connection.
struct Listener {
    socket: Arc<Mutex<Option<TcpListener>>>,
    worker: std::thread::Thread,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.socket.lock().unwrap_or_else(|p| p.into_inner()).take();
        self.worker.unpark();
    }
}

fn start_listener(collector: &Arc<Collector>, port: u16) -> Result<(u16, Listener)> {
    let listener = TcpListener::bind(("127.0.0.1", port))?;
    listener.set_nonblocking(true)?;
    let bound = listener.local_addr()?.port();
    let socket = Arc::new(Mutex::new(Some(listener)));
    let worker_socket = socket.clone();
    let state = collector.clone();
    let worker = std::thread::Builder::new()
        .name("observer-http".into())
        .spawn(move || loop {
            let incoming = {
                let listener = worker_socket.lock().unwrap_or_else(|p| p.into_inner());
                let Some(listener) = listener.as_ref() else {
                    break;
                };
                listener.accept()
            };
            match incoming {
                Ok((mut stream, _)) => serve_connection(&mut stream, &state),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::park_timeout(std::time::Duration::from_millis(150));
                }
                Err(e) => {
                    eprintln!("monitor listener stopped: {e}");
                    break;
                }
            }
        })?;
    Ok((
        bound,
        Listener {
            socket,
            worker: worker.thread().clone(),
        },
    ))
}

fn serve_connection(stream: &mut TcpStream, state: &Collector) {
    // The plugin's POST must be read to the end. On platforms where accept
    // inherits the listener's nonblocking mode, a partial request would
    // otherwise be dropped on WouldBlock.
    match stream.set_nonblocking(false) {
        Ok(()) => {
            handle_conn(stream, state);
        }
        Err(e) => eprintln!("monitor could not set accepted connection to blocking: {e}"),
    }
}

/// HTTP is optional for a file-fed session. Report an unavailable port and
/// keep tailing the game.
fn log_listener(
    collector: &Arc<Collector>,
    port: u16,
    log: &mut dyn FnMut(&str),
) -> Option<Listener> {
    match start_listener(collector, port) {
        Ok((bound, listener)) => {
            log(&format!("monitor status: http://127.0.0.1:{bound}/status"));
            Some(listener)
        }
        Err(e) => {
            log(&format!(
                "monitor HTTP unavailable on 127.0.0.1:{port}: {e}"
            ));
            None
        }
    }
}

pub struct Session {
    pub collector: Arc<Collector>,
    stop: Arc<AtomicBool>,
    listener: Option<Listener>,
    tail: Option<std::thread::JoinHandle<Result<Measurement>>>,
    warm: Option<std::thread::JoinHandle<()>>,
}

impl Session {
    pub fn finish(&mut self) -> Result<Measurement> {
        self.listener.take();
        self.stop.store(true, Ordering::Relaxed);
        if let Some(warm) = self.warm.take() {
            let _ = warm.join();
        }
        match self.tail.take() {
            Some(tail) => tail
                .join()
                .map_err(|_| anyhow::anyhow!("coverage collector panicked"))?,
            None => Ok(self
                .collector
                .ledger
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .measurement()),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(warm) = self.warm.take() {
            let _ = warm.join();
        }
    }
}

/// GUI collector: share the same ledger between the file tail and HTTP.
pub fn start_session(
    feed: &Path,
    dir: &Path,
    cfg: &Settings,
    src: &str,
    tgt: &str,
    port: u16,
    mut log: impl FnMut(&str) + Send + 'static,
) -> Result<Session> {
    let mut collector = Collector::with_languages(dir.to_path_buf(), src, tgt)?;
    let game = {
        let setup = (|| {
            let root = feed.parent().context("observer feed has no parent")?;
            let source =
                workdir::read_source(root)?.context("working copy has no source marker")?;
            let game = Game::detect(&source.original.to_string_lossy())?;
            collector.track_activity(&game, cfg, src, tgt)?;
            Ok::<_, anyhow::Error>(game)
        })();
        match setup {
            Ok(game) => game,
            Err(error) => return Err(error.context("could not prepare coverage measurement")),
        }
    };
    let collector = Arc::new(collector);
    collector.coverage_started();
    let listener = log_listener(&collector, port, &mut log);
    let state = collector.clone();
    let feed = feed.to_path_buf();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_tail = stop.clone();
    // Warm the saved screen-monitor history in the background alongside model
    // loading so the first Auto fix round finds it ready or waits only for
    // what is left.
    let warm = if crate::engine::mvmz::textfit::backstop_enabled(cfg) && !src.is_empty() {
        collector.scan().and_then(|scan| {
            let stop = stop.clone();
            let src = src.to_owned();
            let tgt = tgt.to_owned();
            std::thread::Builder::new()
                .name("sightings-warm".into())
                .spawn(move || {
                    // Safe to ignore: the first Auto fix round calls
                    // drawn_sightings and logs any persistent error.
                    let _ = scan.warm_drawn_sightings(&game, &src, &tgt, &stop);
                })
                .ok()
        })
    } else {
        None
    };
    let thread = std::thread::Builder::new()
        .name("observer-tail".into())
        .spawn(move || {
            tail_and_display(
                &feed,
                &state,
                || stop_tail.load(Ordering::Relaxed),
                &mut log,
            );
            state.coverage_stopped()
        })?;
    Ok(Session {
        collector,
        stop,
        listener,
        tail: Some(thread),
        warm,
    })
}

/// Resolve only engine-generated event locations. File names and JSON indices
/// are constructed here, so a malformed feed cannot turn learning into a
/// filesystem lookup outside the original's data directory.
fn script_list(where_: &Value) -> Option<(String, Vec<crate::extract::Seg>, usize)> {
    use crate::extract::Seg::{Idx, Key};
    let num = |key| {
        where_
            .get(key)?
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
    };
    let page = || num("page").unwrap_or(1).checked_sub(1);
    let kind = where_.get("kind").and_then(Value::as_str).unwrap_or("");
    let (file, mut path) = if kind == "common_event" || where_.get("common").is_some() {
        ("CommonEvents.json".into(), vec![Idx(num("common")?)])
    } else if kind == "battle_event" {
        (
            "Troops.json".into(),
            vec![Idx(num("troop")?), Key("pages".into()), Idx(page()?)],
        )
    } else {
        (
            format!("Map{:03}.json", num("map")?),
            vec![
                Key("events".into()),
                Idx(num("event")?),
                Key("pages".into()),
                Idx(page()?),
            ],
        )
    };
    path.push(Key("list".into()));
    Some((file, path, num("cmd")?))
}

struct ScriptSpan {
    command: usize,
    start: usize,
    end: usize,
}

fn read_script(
    data: &Value,
    list_path: &[crate::extract::Seg],
    first: usize,
) -> Option<(String, Vec<ScriptSpan>)> {
    let list = crate::engine::mvmz::data::get_by_path(data, list_path)?;
    let mut index = first;
    let mut script = String::new();
    let mut spans = Vec::new();
    while let Some(command) = list.get(index) {
        if command.get("code")?.as_u64()? != if index == first { 355 } else { 655 } {
            break;
        }
        let line = command.get("parameters")?.get(0)?.as_str()?;
        if index > first {
            script.push('\n');
        }
        let start = script.len();
        script.push_str(line);
        spans.push(ScriptSpan {
            command: index,
            start,
            end: script.len(),
        });
        index += 1;
    }
    (!spans.is_empty()).then_some((script, spans))
}

fn learning_files<'a>(
    files: &'a mut BTreeMap<String, (Value, Value)>,
    file: &str,
    game: &Game,
    played: &Path,
) -> Result<&'a (Value, Value)> {
    Ok(match files.entry(file.to_owned()) {
        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::btree_map::Entry::Vacant(entry) => {
            let data_path = Path::new(&game.data_base).join(file);
            let load = |root: &Path| {
                crate::engine::mvmz::data::load_data_file(&root.join(&data_path))
                    .map(|(data, _)| data)
            };
            entry.insert((load(&game.path)?, load(played)?))
        }
    })
}

#[derive(Default)]
struct SinkEvidence {
    candidates: BTreeMap<(String, String), crate::sinks::LearnedLiteral>,
    confirmed: BTreeMap<String, BTreeSet<String>>,
    denied: BTreeSet<String>,
}

impl SinkEvidence {
    fn observe(&mut self, row: crate::sinks::LearnedLiteral, rendered: &str) {
        self.confirmed
            .entry(row.sink.clone())
            .or_default()
            .insert(string_key(rendered));
        self.candidates
            .entry((row.location.clone(), row.script.clone()))
            .or_insert(row)
            .observations += 1;
    }

    fn observe_comment(
        &mut self,
        observation: &Value,
        files: &mut BTreeMap<String, (Value, Value)>,
        game: &Game,
        played: &Path,
    ) -> Result<()> {
        use crate::engine::mvmz::data::{
            comment_block, comment_signature, comment_tags, get_by_path,
        };
        use crate::extract::Seg::{CommentTag, Idx, Key};
        let Some((file, list_path, first)) = script_list(observation) else {
            return Ok(());
        };
        let Some(draws) = observation.get("draws").and_then(Value::as_array) else {
            return Ok(());
        };
        let (original, played) = learning_files(files, &file, game, played)?;
        let read = |data| comment_block(get_by_path(data, &list_path)?.as_array()?, first);
        let Some(lines) = read(original) else {
            return Ok(());
        };
        let digest = string_key(&comment_signature(&lines));
        if observation.get("source").and_then(Value::as_str) != Some(&digest)
            || read(played).as_ref() != Some(&lines)
        {
            return Ok(());
        }
        for (line, comment) in lines.iter().enumerate() {
            for (index, (tag, range)) in comment_tags(comment).enumerate() {
                let text = &comment[range];
                if !crate::rpgmaker::is_translatable(text)
                    || !draws.iter().any(|draw| draw.as_str() == Some(text))
                    || lines
                        .iter()
                        .flat_map(|line| line.match_indices(text))
                        .count()
                        != 1
                {
                    continue;
                }
                let mut path = list_path.clone();
                path.extend([
                    Idx(first + line),
                    Key("parameters".into()),
                    Idx(0),
                    CommentTag(index, tag.into()),
                ]);
                self.observe(
                    crate::sinks::LearnedLiteral {
                        sink: crate::sinks::comment_sink(tag),
                        decision: "translate".into(),
                        file: file.clone(),
                        location: crate::cache::location_key(&file, &path, Some(0)),
                        path: json_path(&path, None),
                        offset: 0,
                        script: digest.clone(),
                        observations: 0,
                    },
                    text,
                );
            }
        }
        Ok(())
    }
}

fn learn_sinks(
    game: &Game,
    played: &Path,
    cfg: &Settings,
    feed: &Path,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    use crate::extract::Seg::{Idx, Key};
    use crate::sinks::{self, LearnedLiteral, Position, Sinks, Verdict};
    use std::io::{BufRead, BufReader};
    let sinks = Sinks::load(cfg, &game.path)?;
    let mut files = BTreeMap::<String, (Value, Value)>::new();
    let mut evidence = SinkEvidence::default();
    let mut runs = DrawRuns::default();
    for line in BufReader::new(std::fs::File::open(feed)?).lines() {
        let mut snapshot = decode_snapshot(line?.as_bytes())?;
        runs.normalize(&mut snapshot);
        if let Some(comments) = snapshot.get("comments").and_then(Value::as_array) {
            for observation in comments {
                evidence.observe_comment(observation, &mut files, game, played)?;
            }
        }
        let Some(scripts) = snapshot.get("scripts").and_then(Value::as_array) else {
            continue;
        };
        // Simultaneous scripts can draw the same string. Without one origin the
        // matching render is not evidence about either call.
        let [where_] = scripts.as_slice() else {
            continue;
        };
        let Some((file, list_path, first)) = script_list(where_) else {
            continue;
        };
        let (original, played) = learning_files(&mut files, &file, game, played)?;
        let Some((script, spans)) = read_script(original, &list_path, first) else {
            continue;
        };
        if read_script(played, &list_path, first).is_none_or(|(played, _)| played != script) {
            continue;
        }
        let doc = crate::jslex::lex(&script);
        if doc.broken {
            continue;
        }
        let rendered: HashSet<_> = feed_strings(&snapshot)
            .iter()
            .filter(|s| {
                matches!(
                    s.kind.as_str(),
                    "window" | "choice" | "drawn" | "battle_log"
                )
            })
            .map(|s| visible_text(&s.text))
            .collect();
        for (index, literal) in doc.lits.iter().enumerate() {
            let rendered_value = visible_text(&literal.value);
            if literal.substitution || !crate::rpgmaker::is_translatable(&rendered_value) {
                continue;
            }
            let usage = sinks::use_of(&script, &doc, index);
            let (verdict, sink) = sinks::classify(&script, &doc, index, &sinks);
            if usage.position != Position::Argument
                || usage.callee.as_deref() != Some(&sink)
                || verdict != Verdict::Unknown
            {
                continue;
            }
            let Some(span) = spans
                .iter()
                .find(|span| literal.start >= span.start && literal.end <= span.end)
            else {
                continue;
            };
            if !rendered.contains(&rendered_value)
                || doc
                    .lits
                    .iter()
                    .filter(|other| visible_text(&other.value) == rendered_value)
                    .count()
                    != 1
            {
                evidence.denied.insert(sink);
                continue;
            }
            let mut path = list_path.clone();
            path.extend([Idx(span.command), Key("parameters".into()), Idx(0)]);
            let offset = literal.start - span.start;
            let location = crate::cache::location_key(&file, &path, Some(offset));
            let digest = string_key(&script);
            evidence.observe(
                LearnedLiteral {
                    sink,
                    decision: "translate".into(),
                    file: file.clone(),
                    location,
                    path: if let Some(last) = spans.last().filter(|span| span.command > first) {
                        json_path(&path[..list_path.len() + 1], Some((first, last.command)))
                    } else {
                        json_path(&path, None)
                    },
                    offset,
                    script: digest,
                    observations: 0,
                },
                &rendered_value,
            );
        }
    }
    let path = sinks::learned_policy_path(&game.path)?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("json.lock"))?;
    lock.lock()?;
    let mut existing = sinks::read_learned(&path)?;
    let mut changed = false;
    let SinkEvidence {
        candidates,
        confirmed,
        denied,
    } = evidence;
    for row in &mut existing {
        if denied.contains(&row.sink) && row.decision == "translate" {
            row.decision = "never".into();
            changed = true;
            log(&format!(
                "Demoted learned sink {} at {}",
                row.sink, row.path
            ));
        }
    }
    for row in candidates.into_values() {
        if denied.contains(&row.sink)
            || confirmed
                .get(&row.sink)
                .is_none_or(|values| values.len() < 2)
            || existing
                .iter()
                .any(|old| old.location == row.location && old.script == row.script)
        {
            continue;
        }
        log(&format!(
            "Learned display sink {} at {}",
            row.sink, row.path
        ));
        existing.push(row);
        changed = true;
    }
    if changed {
        if path.exists() {
            let backup = path.with_extension(format!("json.{}.bak", now_ms()));
            let mut input = std::fs::File::open(&path)?;
            let mut saved = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&backup)?;
            std::io::copy(&mut input, &mut saved)?;
            saved.sync_all()?;
        }
        let mut root = crate::config::read_object(&path)?.unwrap_or_default();
        root.insert("policy_version".into(), 1.into());
        root.insert("learned_literals".into(), serde_json::to_value(existing)?);
        crate::config::atomic_write(&path, &serde_json::to_vec_pretty(&root)?)?;
    } else {
        log("No new display sinks met the learning threshold.");
    }
    Ok(())
}

/// The `observe` command prepares and launches the game and reports its feed.
pub fn run(
    path: &str,
    target: Option<&str>,
    port: u16,
    learn: bool,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let cfg = crate::config::try_load_config()?;
    let configured = crate::lang::selection::target_language(&cfg);
    let given = Path::new(path);
    let (g, wd, tgt) = if let Some(source) = workdir::read_source(given)? {
        let g = Game::detect(&source.original.to_string_lossy())?;
        let wd = crate::runner::select_launch_copy(path, target, &configured, log)?;
        let tgt = workdir::read_source(&wd)?
            .and_then(|s| s.target)
            .context("the copy has no recorded target language")?;
        (g, wd, tgt)
    } else {
        let g = Game::detect(path)?;
        crate::runner::require_playable(&g.path)?;
        let tgt = target.unwrap_or(&configured);
        let wd = workdir::prepare_with_mode(&g, tgt, &configured, workdir::CopyMode::Reuse, log)?;
        (g, wd, tgt.to_string())
    };
    let src = crate::lang::selection::effective_source_language(&cfg, None, &g.path)?
        .unwrap_or_else(|| {
            log(crate::lang::selection::SOURCE_NOT_DETECTED);
            String::new()
        });
    let dir = feed_dir(&g);
    let opts = crate::runner::LaunchOptions::from_config(&cfg);
    let interrupt = crate::runner::InterruptFlag::install()?;
    let mut collector = Collector::with_languages(dir.clone(), &src, &tgt)?;
    collector.track_activity(&g, &cfg, &src, &tgt)?;
    let collector = Arc::new(collector);
    let capture = Capture::start(&g, &wd)?;
    let mut process = crate::runner::launch_game(&wd, &opts, Some(&capture), log)?;
    let game_feed = crate::game_store::copy_path(wd.as_ref(), FEED_FILE);
    log(&format!(
        "feed: {} (mirrored to {})",
        game_feed.display(),
        dir.display()
    ));
    collector.coverage_started();
    let listener = (!learn).then(|| log_listener(&collector, port, log));
    log("Ctrl-C stops collecting and leaves the game running");
    let mut next_report = std::time::Instant::now();
    let mut report_failed = false;
    tail_and_display(
        &game_feed,
        &collector,
        || {
            let stopping = interrupt.is_set() || !process.is_running();
            let now = std::time::Instant::now();
            if stopping || now >= next_report {
                next_report = now + std::time::Duration::from_secs(1);
                let failure = process.report().err();
                if let Some(error) = failure.as_ref().filter(|_| !report_failed) {
                    activity::problem(
                        Some(&GameRef::from(&g)),
                        Severity::Warning,
                        &format!("Could not read the game error log: {error:#}"),
                        "Continuing to watch the game.",
                    );
                }
                report_failed = failure.is_some();
            }
            stopping
        },
        log,
    );
    drop(listener);
    let stopped = capture.stop();
    let measurement = collector.coverage_stopped()?;
    log(&format!(
        "collected {} distinct strings · {}",
        measurement.distinct,
        measurement.summary()
    ));
    stopped?;
    if learn {
        let session = collector
            .session
            .as_ref()
            .context("coverage session unavailable")?;
        learn_sinks(&g, &wd, &cfg, &session.feed, log)?;
    }
    if let Some(session) = &collector.session {
        // Safe to ignore: compaction is best-effort and logs any mismatch
        // without touching the original session files.
        let _ = compact::compact_session(&session.summary);
    }
    Ok(())
}

#[cfg(test)]
mod listener_tests {
    use super::*;

    #[test]
    fn a_counted_label_in_source_writing_is_queued() {
        // One source-only letter beside a number: a floor, a turn, a count.
        for text in ["1階：", "10層～", "【3】階"] {
            assert!(
                runtime_source_language(text, "japanese", "english"),
                "{text}"
            );
        }
        // Target-language writing in it, or no number: still abstained.
        for text in ["B1階・", "階", "Floor 1"] {
            assert!(
                !runtime_source_language(text, "japanese", "english"),
                "{text}"
            );
        }
    }

    #[test]
    fn a_draw_with_no_visible_row_names_its_window() {
        let body = serde_json::json!({
            "visible": [{"t": "その他", "cls": "Window_Help"}],
            "lines": [{"t": "組み立てた行", "w": "Window_PartyLog"}],
            "drawn": [{"t": "一文字", "w": "Bitmap"}],
        });
        assert_eq!(draw_class(&body, "その他").as_deref(), Some("Window_Help"));
        assert_eq!(
            draw_class(&body, "組み立てた行").as_deref(),
            Some("Window_PartyLog")
        );
        assert_eq!(draw_class(&body, "一文字"), None);
        assert_eq!(
            window_class("Window_PartyLog at 0,0 · 20px"),
            "Window_PartyLog"
        );
        assert_eq!(window_class("drawn"), "drawn");
        assert_eq!(window_class("game text here"), "other");
    }

    #[test]
    fn a_message_sighting_carries_the_name_box() {
        let body = serde_json::json!({
            "windows": [{"w": "Window_NameBox", "text": " Ann "}, {"w": "Window_Message", "text": "x"}],
        });
        assert_eq!(name_box(&body).as_deref(), Some("Ann"));
        let none = serde_json::json!({"windows": [{"w": "Window_Message", "text": "x"}]});
        assert_eq!(name_box(&none), None);
    }

    #[test]
    fn a_growing_feed_is_decoded_once_per_row() {
        let dir = std::env::temp_dir().join(format!("rpgt-feed-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let feed = dir.join("session.jsonl");
        let row = |tick: u64, text: &str| {
            format!(
                "{}\n",
                json!({"v": 2, "tick": tick, "src": [{"k": "show_text", "t": text}]})
            )
        };
        let key = |text: &str| string_key(&sighting_key(text));
        let summary = |bytes: u64| SessionSummary {
            v: 1,
            measurement: Measurement::default(),
            diagnostic: [key("first line"), key("second line")]
                .into_iter()
                .collect(),
            bytes,
            compacted: None,
        };
        let seen = |summary: &SessionSummary| {
            let mut texts = Vec::new();
            visit_diagnostic_sightings(&feed, summary, |_, seen| texts.push(seen.text)).unwrap();
            texts
        };
        let mut body: String = (0..200).map(|tick| row(tick, "first line")).collect();
        std::fs::write(&feed, &body).unwrap();
        let before = feed_rows_decoded();
        assert_eq!(seen(&summary(body.len() as u64)), ["first line"]);
        assert_eq!(feed_rows_decoded() - before, 200);
        // The game plays on: two more rows, and only they are decoded.
        body.push_str(&row(200, "second line"));
        body.push_str(&row(201, "not diagnostic"));
        std::fs::write(&feed, &body).unwrap();
        let before = feed_rows_decoded();
        let grown = seen(&summary(body.len() as u64));
        assert_eq!(feed_rows_decoded() - before, 2);
        // The same answer as a read from the start.
        FEED_READS.lock().unwrap().remove(&feed);
        assert_eq!(seen(&summary(body.len() as u64)), grown);
        assert_eq!(grown, ["first line", "second line"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
    use std::io::Write;
    use std::time::Duration;

    /// The coverage `queue.json` reads without a version and at
    /// version 1, and a newer version is refused and left as it is.
    #[test]
    fn the_coverage_queue_reads_old_and_current_files_and_refuses_newer() {
        let dir = crate::platform::tests::TestDir::new();
        let path = dir.0.join("queue.json");
        std::fs::write(&path, r#"{"pending":["a"]}"#).unwrap();
        assert_eq!(read_queue(&path).unwrap(), BTreeSet::from(["a".to_owned()]));
        update_queue(&path, |pending| {
            pending.insert("b".into());
        })
        .unwrap();
        let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved, json!({"v": 1, "pending": ["a", "b"]}));
        let future = r#"{"v":2,"pending":["a"]}"#;
        std::fs::write(&path, future).unwrap();
        let error = read_queue(&path).unwrap_err().to_string();
        assert!(error.contains("version 2"), "{error}");
        assert!(update_queue(&path, |pending| pending.clear()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), future);
    }

    #[test]
    fn a_marker_fragment_does_not_consume_a_non_ascii_sighting() {
        let rows = join_fragments(vec![
            json!({"t": "⟦EN⟧ABC", "cls": "Window_Message"}),
            json!({"t": "あ", "cls": "Window_Message"}),
        ]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["t"], "あ");
    }

    #[test]
    fn recent_sightings_are_ordered_by_latest_frame() {
        let mut ledger = Ledger::new("English", "Spanish");
        for text in ["Earlier text", "Earlier text", "Later text"] {
            ledger.note(&json!({"v": 2, "log": [text], "playtime": 1}));
        }
        assert_eq!(ledger.recent(1)[0].0, "Later text");
    }

    #[test]
    fn the_observer_report_does_not_claim_undecided_strings_are_translated() {
        let mut ledger = Ledger::new("English", "Spanish");
        ledger.note(&json!({"v": 2, "log": ["X"]}));
        assert_eq!(ledger.len(), 1);
        assert_eq!(ledger.judged_count(), 0);
        let report = ledger.report();
        assert!(report.contains("none judged untranslated"), "{report}");
        assert!(!report.contains("Japanese"), "{report}");
    }

    #[test]
    fn a_message_baseline_reads_as_one_line() {
        // The observer assembles a run of glyphs until one advances further
        // than its font size, which cuts a marker's wide glyphs apart: the page
        // reaches the feed as pieces of one line.
        let mut runs = DrawRuns::default();
        let mut body = json!({
            "v": 2, "scene": "Scene_Map", "mapId": 3, "rendered_windows": true,
            "windows": [{"w": "Window_Message", "open": 1, "message_state": false}],
            "visible": [
                {"t": "\u{27e6}EN", "window": "message window", "cls": "Window_Message",
                 "raster": true, "route": "bitmap"},
                {"t": "\u{27e7}KCG", "window": "message window", "cls": "Window_Message",
                 "raster": true, "route": "bitmap"},
            ],
            "lines": [
                {"w": "Window_Message", "bitmap": 793, "t": "\u{27e6}EN", "x": 168, "y": 0,
                 "s": 23, "route": "bitmap"},
                {"w": "Window_Message", "bitmap": 793, "t": "\u{27e7}KCG", "x": 252, "y": 0,
                 "s": 23, "route": "bitmap"},
                {"w": "Window_Message", "bitmap": 793, "t": "\u{27e6}EN", "x": 168, "y": 31,
                 "s": 23, "route": "bitmap"},
                {"w": "Window_Message", "bitmap": 793, "t": "\u{27e7}LBCICABCG", "x": 252,
                 "y": 31, "s": 23, "route": "bitmap"},
            ],
        });
        runs.normalize(&mut body);
        let lines: Vec<&str> = body["lines"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["t"].as_str())
            .collect();
        let visible: Vec<&str> = body["visible"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|row| row["t"].as_str())
            .collect();
        println!("lines={lines:?} visible={visible:?}");
        assert_eq!(
            lines,
            ["\u{27e6}EN\u{27e7}KCG", "\u{27e6}EN\u{27e7}LBCICABCG"]
        );
        assert!(
            visible.is_empty(),
            "pieces of a line are not lines themselves"
        );
    }

    #[test]
    fn activity_records_first_untranslated_sightings_and_disposition() {
        activity::with_test_session(|log| {
            let path =
                std::env::temp_dir().join(format!("rpgt-coverage-activity-{}", std::process::id()));
            let mut collector =
                Collector::with_languages(path.clone(), "Japanese", "English").unwrap();
            let game = GameRef {
                path: path.join("original"),
                title: "Synthetic game".into(),
            };
            let known = "北の塔へ行ってください。";
            let runtime_only = "足元に注意してください。";
            collector.activity = Some(CoverageActivity {
                game: game.clone(),
                active: AtomicBool::new(false),
                context: CoverageContext {
                    extracted: [known.to_owned()].into(),
                    pending: [known.to_owned()].into(),
                    backstop_enabled: true,
                    ..Default::default()
                },
            });
            collector.coverage_started();
            let snapshot = json!({"v": 2, "src": [
                {"t": known, "w": {"kind": "map_event", "map": 7, "event": 12, "page": 1, "cmd": 4}},
            ], "drawn": [
                {"t": runtime_only},
                {"t": "Please wait for the ferry."}
            ]});
            let body = serde_json::to_vec(&snapshot).unwrap();
            assert_eq!(collector.record(&body).unwrap().len(), 3);
            assert!(collector.record(&body).unwrap().is_empty());
            assert_eq!(
                collector.ledger.lock().unwrap().queued_changes(),
                [string_key(known), string_key(runtime_only)].into()
            );
            collector.coverage_stopped().unwrap();
            let rows = log.query(&crate::activity::Filter {
                game: Some(&game.path),
                ..Default::default()
            });
            assert_eq!(rows.len(), 4);
            assert!(matches!(
                rows[0].kind,
                ActivityKind::Gameplay(GameplayEvent::CoverageStarted)
            ));
            assert!(
                matches!(&rows[1].kind, ActivityKind::Gameplay(GameplayEvent::Untranslated {
            text, disposition: Disposition::NextTranslate, location
        }) if text == known && location.file == "data/Map007.json" && location.path.contains("events[12]"))
            );
            assert!(
                matches!(&rows[2].kind, ActivityKind::Gameplay(GameplayEvent::Untranslated {
            text, disposition: Disposition::NextTranslate, ..
        }) if text == runtime_only)
            );
            assert!(matches!(
                rows[3].kind,
                ActivityKind::Gameplay(GameplayEvent::CoverageStopped {
                    distinct: 3,
                    untranslated: 2
                })
            ));
            std::fs::remove_dir_all(path).unwrap();
        });
    }

    #[test]
    fn observer_marks_untranslated_text_when_languages_share_a_script() {
        let mut ledger = Ledger::new("English", "Spanish");
        let sighting = "The guard is waiting behind the door.";
        let lines = ledger.note(&json!({"v": 2, "log": [sighting]}));
        assert_eq!(
            lines,
            [format!(
                "[battle_log] {sighting}  ← still source language\n    battle log"
            )]
        );
        assert_eq!(ledger.untranslated_count(), 1);
    }

    fn collector(tag: &str) -> Arc<Collector> {
        let dir = std::env::temp_dir().join(format!("rpgt-listener-{tag}-{}", std::process::id()));
        Arc::new(Collector::new(dir).unwrap())
    }

    #[test]
    fn stopping_a_session_releases_its_status_port_before_relaunch() {
        let collector = collector("rebind");
        let (port, listener) = start_listener(&collector, 0).unwrap();
        let session = Session {
            stop: Arc::new(AtomicBool::new(false)),
            collector: collector.clone(),
            listener: Some(listener),
            tail: None,
            warm: None,
        };

        drop(session);
        let (_, replacement) =
            start_listener(&collector, port).expect("the old status port is free");
        let mut client = TcpStream::connect(("127.0.0.1", port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client.write_all(b"GET /status HTTP/1.1\r\n\r\n").unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        drop(replacement);
        std::fs::remove_dir_all(&collector.dir).unwrap();
    }

    #[test]
    fn a_nonblocking_accepted_socket_waits_for_the_post_body() {
        let collector = collector("split");
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_nonblocking(true).unwrap();

        let body = r#"{"v":2,"tick":1}"#;
        client
            .write_all(
                format!(
                    "POST /feed HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();

        let state = collector.clone();
        let (ready, begun) = std::sync::mpsc::channel();
        let (done, finished) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            ready.send(()).unwrap();
            serve_connection(&mut stream, &state);
            done.send(()).unwrap();
        });
        begun.recv().unwrap();
        assert_eq!(
            finished.recv_timeout(Duration::from_millis(75)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        client.write_all(body.as_bytes()).unwrap();
        worker.join().unwrap();
        let mut response = String::new();
        client.read_to_string(&mut response).unwrap();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");
        assert_eq!(collector.events.load(Ordering::Relaxed), 1);
        std::fs::remove_dir_all(&collector.dir).unwrap();
    }

    fn write_test_session(dir: &Path, name: &str, lines: &[Value]) -> (PathBuf, PathBuf) {
        let jsonl = dir.join(format!("{name}.jsonl"));
        let summary = dir.join(format!("{name}.json"));
        let mut raw = String::new();
        for line in lines {
            raw.push_str(&line.to_string());
            raw.push('\n');
        }
        std::fs::write(&jsonl, &raw).unwrap();
        let sum = json!({
            "v": 1,
            "measurement": {"distinct": 0, "judged": 0, "untranslated": 0},
            "diagnostic": [],
            "bytes": raw.len() as u64,
        });
        std::fs::write(&summary, sum.to_string()).unwrap();
        (jsonl, summary)
    }

    fn synthetic_game(root: &Path) -> Game {
        std::fs::create_dir_all(root.join("js")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("js/rmmz_core.js"), "// synthetic MZ core").unwrap();
        std::fs::write(root.join("data/Map001.json"), r#"{"events":[]}"#).unwrap();
        Game::detect(root.to_str().unwrap()).unwrap()
    }

    /// Gives each test its own game title so `feed_dir(&game)` and working
    /// copies under the shared `app_dir()` never collide across parallel tests.
    fn isolated_synthetic_game(home: &crate::runtime::tests::TestHome) -> Game {
        synthetic_game(&home.path().join(home.path().file_name().unwrap()))
    }

    #[test]
    fn sightings_memo_incremental_matches_full_across_appends_truncation_and_replacement() {
        let home = crate::runtime::tests::TestHome::new();
        let game = isolated_synthetic_game(&home);
        let src = "Japanese";
        let tgt = "English";
        let cov_dir = coverage_dir(&game.path, src, tgt).unwrap();
        std::fs::create_dir_all(&cov_dir).unwrap();

        let snap_draw = |text: &str, bitmap: u64, x: i64, y: i64| {
            json!({
                "v": 3,
                "scene": "Scene_Map",
                "mapId": 1,
                "rendered_windows": true,
                "windows": [],
                "lines": [{"w": "Window_Base", "bitmap": bitmap, "x": x, "y": y, "t": text}],
                "drawn": [{"w": "Window_Base", "b": bitmap, "x": x, "y": y, "t": text}],
                "visible": []
            })
        };

        // Session 1 starts with a prefix ("Alpha") that will be superseded
        // after the first read; session 2 has two snapshots.
        let s1_initial = vec![snap_draw("Alpha", 1, 10, 20)];
        let s2_initial = vec![
            snap_draw("SecondOne", 2, 10, 20),
            snap_draw("SecondTwo", 2, 10, 50),
        ];
        let (s1_jsonl, s1_summary) = write_test_session(&cov_dir, "session-0001", &s1_initial);
        let (s2_jsonl, s2_summary) = write_test_session(&cov_dir, "session-0002", &s2_initial);

        // Also seed strings.jsonl with "Alpha" (should be filtered once
        // superseded across the boundary) and "LedgerOnly" (should survive).
        let feed = feed_dir(&game);
        std::fs::create_dir_all(&feed).unwrap();
        let ledger_path = crate::game_store::monitor_strings(&feed);
        let write_ledger = |entries: &[&str]| {
            let mut body = String::new();
            for text in entries {
                body.push_str(
                    &json!({
                        "v": STRINGS_VERSION,
                        "text": text,
                        "kind": "drawn",
                        "where": "Window_Base",
                        "source_language": src,
                        "target_language": tgt,
                    })
                    .to_string(),
                );
                body.push('\n');
            }
            std::fs::write(&ledger_path, body).unwrap();
        };
        write_ledger(&["Alpha", "LedgerOnly"]);

        let mut memo = SightingsMemo::default();
        let first = memo.read(&game, src, tgt).unwrap();
        assert_eq!(first, drawn_sightings(&game, src, tgt).unwrap());
        assert!(first.contains("Alpha"));
        assert!(first.contains("LedgerOnly"));

        // Append a growing draw to session 1 whose prefix removal crosses the
        // earlier read boundary, and add a new session 3.
        let mut s1_appended = std::fs::read_to_string(&s1_jsonl).unwrap();
        s1_appended.push_str(&snap_draw("Alpha Beta", 1, 10, 20).to_string());
        s1_appended.push('\n');
        std::fs::write(&s1_jsonl, &s1_appended).unwrap();
        std::fs::write(
            &s1_summary,
            json!({
                "v": 1,
                "measurement": {"distinct": 0, "judged": 0, "untranslated": 0},
                "diagnostic": [],
                "bytes": s1_appended.len() as u64,
            })
            .to_string(),
        )
        .unwrap();
        let (s3_jsonl, s3_summary) = write_test_session(
            &cov_dir,
            "session-0003",
            &[snap_draw("ThirdSessionA", 3, 10, 20)],
        );

        let before_decoded = sighting_rows_decoded();
        let second = memo.read(&game, src, tgt).unwrap();
        let decoded_on_append = sighting_rows_decoded() - before_decoded;
        // Only the 1 appended row in session 1 and 1 new row in session 3.
        assert_eq!(decoded_on_append, 2);
        assert_eq!(second, drawn_sightings(&game, src, tgt).unwrap());
        assert!(
            !second.contains("Alpha"),
            "prefix superseded across read boundary must be removed from draws and ledger"
        );
        assert!(second.contains("Alpha Beta"));
        assert!(second.contains("ThirdSessionA"));
        assert!(second.contains("LedgerOnly"));

        // Truncate session 2 (shorter file and smaller summary.bytes).
        let truncated = format!("{}\n", snap_draw("TruncatedLine", 2, 10, 20));
        std::fs::write(&s2_jsonl, &truncated).unwrap();
        std::fs::write(
            &s2_summary,
            json!({
                "v": 1,
                "measurement": {"distinct": 0, "judged": 0, "untranslated": 0},
                "diagnostic": [],
                "bytes": truncated.len() as u64,
            })
            .to_string(),
        )
        .unwrap();
        let after_truncate = memo.read(&game, src, tgt).unwrap();
        assert_eq!(after_truncate, drawn_sightings(&game, src, tgt).unwrap());
        assert!(after_truncate.contains("TruncatedLine"));
        assert!(!after_truncate.contains("SecondOne"));

        // Replace session 3 with different content of the exact same byte
        // length and summary.bytes (anchor check must trigger a full re-read).
        let replaced = format!("{}\n", snap_draw("ThirdSessionB", 3, 10, 20));
        assert_eq!(
            replaced.len(),
            std::fs::metadata(&s3_jsonl).unwrap().len() as usize
        );
        std::fs::write(&s3_jsonl, &replaced).unwrap();
        std::fs::write(
            &s3_summary,
            json!({
                "v": 1,
                "measurement": {"distinct": 0, "judged": 0, "untranslated": 0},
                "diagnostic": [],
                "bytes": replaced.len() as u64,
            })
            .to_string(),
        )
        .unwrap();
        let after_replace = memo.read(&game, src, tgt).unwrap();
        assert_eq!(after_replace, drawn_sightings(&game, src, tgt).unwrap());
        assert!(after_replace.contains("ThirdSessionB"));
        assert!(!after_replace.contains("ThirdSessionA"));

        // Rewrite strings.jsonl with a different entry and size.
        write_ledger(&["LedgerRewrittenEntry"]);
        let after_ledger = memo.read(&game, src, tgt).unwrap();
        assert_eq!(after_ledger, drawn_sightings(&game, src, tgt).unwrap());
        assert!(after_ledger.contains("LedgerRewrittenEntry"));
        assert!(!after_ledger.contains("LedgerOnly"));
    }

    #[test]
    fn sightings_memo_second_read_without_new_data_decodes_zero_snapshots() {
        let home = crate::runtime::tests::TestHome::new();
        let game = isolated_synthetic_game(&home);
        let src = "Japanese";
        let tgt = "English";
        let cov_dir = coverage_dir(&game.path, src, tgt).unwrap();
        std::fs::create_dir_all(&cov_dir).unwrap();

        let row = json!({
            "v": 3,
            "scene": "Scene_Map",
            "mapId": 1,
            "rendered_windows": true,
            "windows": [],
            "lines": [{"w": "Window_Base", "bitmap": 1, "x": 10, "y": 20, "t": "StableText"}],
            "drawn": [{"w": "Window_Base", "b": 1, "x": 10, "y": 20, "t": "StableText"}],
            "visible": []
        });
        write_test_session(&cov_dir, "session-0001", &[row.clone(), row]);

        let mut memo = SightingsMemo::default();
        let before1 = sighting_rows_decoded();
        let first = memo.read(&game, src, tgt).unwrap();
        let decoded1 = sighting_rows_decoded() - before1;
        assert_eq!(decoded1, 2);

        let before2 = sighting_rows_decoded();
        let second = memo.read(&game, src, tgt).unwrap();
        let decoded2 = sighting_rows_decoded() - before2;
        assert_eq!(
            decoded2, 0,
            "second read with no new data must decode 0 snapshots"
        );
        assert_eq!(first, second);
    }

    #[test]
    fn collector_deduplicates_240_identical_snapshots_and_skips_latest_rewrite() {
        let home = crate::runtime::tests::TestHome::new();
        let game = synthetic_game(&home.path().join("w299-240-identical"));
        let src = "Japanese";
        let tgt = "English";
        let dir = home.path().join("observe-dir");
        let mut collector = Collector::with_languages(dir.clone(), src, tgt).unwrap();
        let cfg = Settings::default();
        collector.track_activity(&game, &cfg, src, tgt).unwrap();

        let make_snap = |tick: u64, with_drawn: bool| -> Vec<u8> {
            let drawn = if with_drawn {
                json!([{"b": 0, "bitmap": 1, "w": "Window_Base", "t": "勇者の剣", "x": 10, "y": 20, "s": 24, "route": "bitmap"}])
            } else {
                json!([])
            };
            let lines = if with_drawn {
                json!([{"bitmap": 1, "w": "Window_Base", "t": "勇者の剣", "x": 10, "y": 20, "s": 24, "route": "bitmap"}])
            } else {
                json!([])
            };
            json!({
                "v": 3,
                "tick": tick,
                "ts": 1_700_000_000_000u64 + tick * 250,
                "playtime": tick / 4,
                "engine": "MZ",
                "rendered_windows": true,
                "scene": "Scene_Map",
                "mapId": 1,
                "window_title": {"t": "テストゲーム", "route": "window-title"},
                "windows": [{"w": "Window_Base", "r": [0, 0, 400, 100], "text": "勇者の剣", "items": [], "index": -1, "open": true, "message_state": false}],
                "visible": [{"t": "勇者の剣", "window": "menu", "cls": "Window_Base", "raster": true, "route": "bitmap"}],
                "drawn": drawn,
                "lines": lines,
                "src": [],
                "scripts": [],
                "log": [],
            })
            .to_string()
            .into_bytes()
        };

        // 240 snapshots of an unchanged screen: first carries the initial draw,
        // subsequent 239 carry either identical draws or empty draws (liveness beats).
        for tick in 1..=120 {
            collector.record(&make_snap(tick, true)).unwrap();
        }
        for tick in 121..=240 {
            collector.record(&make_snap(tick, false)).unwrap();
        }

        assert_eq!(collector.events.load(Ordering::Relaxed), 240);
        assert!(collector.last_seen_ms.load(Ordering::Relaxed) > 0);
        let feed_path = collector.session.as_ref().unwrap().feed.clone();
        let feed_lines: Vec<String> = std::fs::read_to_string(&feed_path)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(
            feed_lines.len(),
            1,
            "240 identical snapshots must produce 1 history line, got {}",
            feed_lines.len()
        );
        // latest.json was written once (tick 1) and not rewritten on pure beats.
        let latest: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("latest.json")).unwrap())
                .unwrap();
        assert_eq!(latest["tick"], 1);
    }

    #[test]
    fn deduplicated_collector_matches_unfiltered_drawn_sightings_and_coverage_report() {
        // Build a synthetic recorded stream exercising DrawRuns prefix
        // superseding, transitory single-frame draws, src provenance, window
        // title, scene changes, and repeated static frames.
        let mut stream: Vec<Value> = Vec::new();
        let mut tick = 0u64;
        let mut push = |mut snap: Value| {
            tick += 1;
            snap["v"] = json!(3);
            snap["tick"] = json!(tick);
            snap["ts"] = json!(1_700_000_000_000u64 + tick * 250);
            snap["playtime"] = json!(tick / 4);
            snap["engine"] = json!("MZ");
            snap["rendered_windows"] = json!(true);
            stream.push(snap);
        };

        // 1. Typewriter growing prefix draw on Scene_Map map 1, followed by 10 unchanged frames.
        for partial in ["勇", "勇者", "勇者の冒険"] {
            push(json!({
                "scene": "Scene_Map", "mapId": 1,
                "window_title": {"t": "物語の始まり", "route": "window-title"},
                "windows": [{"w": "Window_Custom", "r": [0, 0, 400, 120], "text": partial, "items": [], "index": -1, "open": true, "message_state": false}],
                "visible": [{"t": partial, "window": "menu", "cls": "Window_Custom", "raster": true, "route": "bitmap"}],
                "drawn": [{"b": 0, "bitmap": 1, "w": "Window_Custom", "t": partial, "x": 12, "y": 16, "s": 24, "route": "bitmap"}],
                "lines": [{"bitmap": 1, "w": "Window_Custom", "t": partial, "x": 12, "y": 16, "s": 24, "route": "bitmap"}],
                "src": [], "scripts": [], "log": [],
            }));
        }
        for _ in 0..10 {
            push(json!({
                "scene": "Scene_Map", "mapId": 1,
                "window_title": {"t": "物語の始まり", "route": "window-title"},
                "windows": [{"w": "Window_Custom", "r": [0, 0, 400, 120], "text": "勇者の冒険", "items": [], "index": -1, "open": true, "message_state": false}],
                "visible": [{"t": "勇者の冒険", "window": "menu", "cls": "Window_Custom", "raster": true, "route": "bitmap"}],
                "drawn": [], "lines": [],
                "src": [], "scripts": [], "log": [],
            }));
        }

        // 2. Transitory single-frame draw on same screen (drawn non-empty, visible unchanged), then 5 unchanged frames.
        push(json!({
            "scene": "Scene_Map", "mapId": 1,
            "window_title": {"t": "物語の始まり", "route": "window-title"},
            "windows": [{"w": "Window_Custom", "r": [0, 0, 400, 120], "text": "勇者の冒険", "items": [], "index": -1, "open": true, "message_state": false}],
            "visible": [{"t": "勇者の冒険", "window": "menu", "cls": "Window_Custom", "raster": true, "route": "bitmap"}],
            "drawn": [{"b": 1, "bitmap": 2, "w": "Sprite_Popup", "t": "一瞬の警告メッセージ", "x": 40, "y": 80, "s": 20, "route": "bitmap"}],
            "lines": [{"bitmap": 2, "w": "Sprite_Popup", "t": "一瞬の警告メッセージ", "x": 40, "y": 80, "s": 20, "route": "bitmap"}],
            "src": [], "scripts": [], "log": [],
        }));
        for _ in 0..5 {
            push(json!({
                "scene": "Scene_Map", "mapId": 1,
                "window_title": {"t": "物語の始まり", "route": "window-title"},
                "windows": [{"w": "Window_Custom", "r": [0, 0, 400, 120], "text": "勇者の冒険", "items": [], "index": -1, "open": true, "message_state": false}],
                "visible": [{"t": "勇者の冒険", "window": "menu", "cls": "Window_Custom", "raster": true, "route": "bitmap"}],
                "drawn": [], "lines": [],
                "src": [], "scripts": [], "log": [],
            }));
        }

        // 3. Scene change with src provenance + battle log + plugin attribution, then 10 unchanged frames.
        push(json!({
            "scene": "Scene_Battle", "mapId": 2,
            "window_title": {"t": "物語の始まり", "route": "window-title"},
            "windows": [{"w": "Window_BattleLog", "r": [0, 0, 600, 80], "text": "スライムが現れた", "items": [], "index": -1, "open": true, "message_state": false}],
            "visible": [{"t": "スライムが現れた", "window": "battle log", "cls": "Window_BattleLog", "plugin": "CustomHud.js", "raster": true, "route": "bitmap"}],
            "drawn": [{"b": 0, "bitmap": 3, "w": "Window_BattleLog", "t": "スライムが現れた", "x": 8, "y": 8, "s": 24, "route": "bitmap"}],
            "lines": [{"bitmap": 3, "w": "Window_BattleLog", "t": "スライムが現れた", "x": 8, "y": 8, "s": 24, "route": "bitmap"}],
            "src": [{"t": "スライムが現れた", "w": "map 2, event 3, command 401"}],
            "scripts": [],
            "log": ["スライムが現れた"],
        }));
        for _ in 0..10 {
            push(json!({
                "scene": "Scene_Battle", "mapId": 2,
                "window_title": {"t": "物語の始まり", "route": "window-title"},
                "windows": [{"w": "Window_BattleLog", "r": [0, 0, 600, 80], "text": "スライムが現れた", "items": [], "index": -1, "open": true, "message_state": false}],
                "visible": [{"t": "スライムが現れた", "window": "battle log", "cls": "Window_BattleLog", "plugin": "CustomHud.js", "raster": true, "route": "bitmap"}],
                "drawn": [], "lines": [],
                "src": [], "scripts": [], "log": [],
            }));
        }

        let src = "Japanese";
        let tgt = "English";
        let cfg = Settings::default();

        // Run through OLD (unfiltered) path in home_old.
        let (old_sightings, old_report, old_lines) = {
            let home_old = crate::runtime::tests::TestHome::new();
            let game = synthetic_game(&home_old.path().join("w299-dedup-old"));
            let cov = CoverageActivity {
                game: GameRef::from(&game),
                active: AtomicBool::new(false),
                context: CoverageContext::new(&game, &cfg, src, tgt).unwrap(),
            };
            let session = CoverageSession::new(&game.path, src, tgt).unwrap();
            let mut ledger = Ledger::new(src, tgt);
            for snap in &stream {
                let mut line = serde_json::to_string(snap).unwrap();
                line.push('\n');
                crate::game_store::append_jsonl(&session.feed, line.as_bytes()).unwrap();
                ledger.note_with_activity(snap, Some(&cov));
            }
            session.write(&ledger, ledger.queued_changes()).unwrap();
            let lines = std::fs::read_to_string(&session.feed)
                .unwrap()
                .lines()
                .count();
            let sightings = drawn_sightings(&game, src, tgt).unwrap();
            let report = coverage_report(&game.path, src, tgt).unwrap().unwrap();
            (sightings, report, lines)
        };

        // Run through NEW (deduplicated) Collector::record path in home_new.
        let (new_sightings, new_report, new_lines) = {
            let home_new = crate::runtime::tests::TestHome::new();
            let game = synthetic_game(&home_new.path().join("w299-dedup-new"));
            let mut collector =
                Collector::with_languages(home_new.path().join("observe"), src, tgt).unwrap();
            collector.track_activity(&game, &cfg, src, tgt).unwrap();
            for snap in &stream {
                let bytes = serde_json::to_vec(snap).unwrap();
                collector.record(&bytes).unwrap();
            }
            collector.coverage_stopped().unwrap();
            let feed_path = collector.session.as_ref().unwrap().feed.clone();
            let lines = std::fs::read_to_string(&feed_path).unwrap().lines().count();
            let sightings = drawn_sightings(&game, src, tgt).unwrap();
            let report = coverage_report(&game.path, src, tgt).unwrap().unwrap();
            (sightings, report, lines)
        };

        assert_eq!(old_lines, stream.len());
        assert!(
            new_lines < old_lines / 2,
            "new path should drop pure beats: old={old_lines}, new={new_lines}"
        );
        assert_eq!(
            old_sightings, new_sightings,
            "drawn_sightings must be identical between old and new paths"
        );
        assert_eq!(
            old_report, new_report,
            "coverage_report must be identical between old and new paths"
        );
        // Verify prefix superseding worked and transitory draw was kept.
        assert!(!new_sightings.contains("勇"));
        assert!(!new_sightings.contains("勇者"));
        assert!(new_sightings.contains("勇者の冒険"));
        assert!(new_sightings.contains("一瞬の警告メッセージ"));
        assert!(new_sightings.contains("スライムが現れた"));
    }

    #[test]
    fn draw_runs_ages_slots_by_tick_across_skipped_flushes() {
        // "AB" drawn in a slot at tick 1, 12 quiet flushes (ticks 2..=13),
        // then "ABCD" drawn in the same slot at tick 14. Both the old path
        // (with all 12 quiet snapshots present) and the new path (with quiet
        // flushes skipped by the plugin or dropped as pure beats by Collector)
        // must age the slot past 8 flushes and keep both "AB" and "ABCD".
        let snap = |tick: u64, text: &str, with_draw: bool| -> Value {
            let drawn = if with_draw {
                json!([{"b": 0, "bitmap": 1, "w": "Window_Custom", "t": text, "x": 12, "y": 16, "s": 24, "route": "bitmap"}])
            } else {
                json!([])
            };
            let lines = if with_draw {
                json!([{"bitmap": 1, "w": "Window_Custom", "t": text, "x": 12, "y": 16, "s": 24, "route": "bitmap"}])
            } else {
                json!([])
            };
            json!({
                "v": 3,
                "tick": tick,
                "ts": 1_700_000_000_000u64 + tick * 250,
                "playtime": tick / 4,
                "engine": "MZ",
                "rendered_windows": true,
                "scene": "Scene_Map",
                "mapId": 1,
                "windows": [{"w": "Window_Custom", "r": [0, 0, 400, 100], "text": text, "items": [], "index": -1, "open": true, "message_state": false}],
                "visible": [{"t": text, "window": "menu", "cls": "Window_Custom", "raster": true, "route": "bitmap"}],
                "drawn": drawn,
                "lines": lines,
                "src": [], "scripts": [], "log": [],
            })
        };

        let mut full_stream = vec![snap(1, "AB", true)];
        for tick in 2..=13 {
            full_stream.push(snap(tick, "AB", false));
        }
        full_stream.push(snap(14, "ABCD", true));
        let skipped_stream = vec![snap(1, "AB", true), snap(14, "ABCD", true)];

        let src = "English";
        let tgt = "Japanese";
        let cfg = Settings::default();

        // Old path: all 14 snapshots recorded unfiltered.
        let (old_sightings, old_report) = {
            let home = crate::runtime::tests::TestHome::new();
            let game = synthetic_game(&home.path().join("w299-tick-old"));
            let cov = CoverageActivity {
                game: GameRef::from(&game),
                active: AtomicBool::new(false),
                context: CoverageContext::new(&game, &cfg, src, tgt).unwrap(),
            };
            let session = CoverageSession::new(&game.path, src, tgt).unwrap();
            let mut ledger = Ledger::new(src, tgt);
            for s in &full_stream {
                let mut line = serde_json::to_string(s).unwrap();
                line.push('\n');
                crate::game_store::append_jsonl(&session.feed, line.as_bytes()).unwrap();
                ledger.note_with_activity(s, Some(&cov));
            }
            session.write(&ledger, ledger.queued_changes()).unwrap();
            (
                drawn_sightings(&game, src, tgt).unwrap(),
                coverage_report(&game.path, src, tgt).unwrap().unwrap(),
            )
        };

        // New path A: Collector receives the full stream and drops the 12 pure beats.
        let (dedup_sightings, dedup_report) = {
            let home = crate::runtime::tests::TestHome::new();
            let game = synthetic_game(&home.path().join("w299-tick-dedup"));
            let mut collector =
                Collector::with_languages(home.path().join("observe"), src, tgt).unwrap();
            collector.track_activity(&game, &cfg, src, tgt).unwrap();
            for s in &full_stream {
                collector.record(&serde_json::to_vec(s).unwrap()).unwrap();
            }
            collector.coverage_stopped().unwrap();
            (
                drawn_sightings(&game, src, tgt).unwrap(),
                coverage_report(&game.path, src, tgt).unwrap().unwrap(),
            )
        };

        // New path B: plugin skipped the 12 quiet flushes; Collector sees only tick 1 and tick 14.
        let (skipped_sightings, skipped_report) = {
            let home = crate::runtime::tests::TestHome::new();
            let game = synthetic_game(&home.path().join("w299-tick-skipped"));
            let mut collector =
                Collector::with_languages(home.path().join("observe"), src, tgt).unwrap();
            collector.track_activity(&game, &cfg, src, tgt).unwrap();
            for s in &skipped_stream {
                collector.record(&serde_json::to_vec(s).unwrap()).unwrap();
            }
            collector.coverage_stopped().unwrap();
            (
                drawn_sightings(&game, src, tgt).unwrap(),
                coverage_report(&game.path, src, tgt).unwrap().unwrap(),
            )
        };

        assert!(old_sightings.contains("AB") && old_sightings.contains("ABCD"));
        assert_eq!(dedup_sightings, old_sightings);
        assert_eq!(skipped_sightings, old_sightings);
        assert_eq!(dedup_report, old_report);
        assert_eq!(skipped_report, old_report);

        // Fallback: missing or backwards tick falls back to counting snapshots.
        let mut runs = DrawRuns::default();
        let mut first = snap(50, "AB", true);
        assert!(runs.normalize(&mut first).is_empty());
        let mut restart = snap(1, "ABCD", true);
        let superseded = runs.normalize(&mut restart);
        assert!(
            superseded.contains("AB"),
            "backwards tick must fall back to +1 frame and supersede prefix"
        );

        let mut no_tick_runs = DrawRuns::default();
        let mut a = snap(1, "AB", true);
        a.as_object_mut().unwrap().remove("tick");
        let mut b = snap(2, "ABCD", true);
        b.as_object_mut().unwrap().remove("tick");
        assert!(no_tick_runs.normalize(&mut a).is_empty());
        assert!(no_tick_runs.normalize(&mut b).contains("AB"));
    }

    #[test]
    fn session_lookahead_does_not_recompute_after_session_scan_seeded_it() {
        let home = crate::runtime::tests::TestHome::new();
        let game = isolated_synthetic_game(&home);
        std::fs::create_dir_all(game.path.join("js/plugins")).unwrap();
        std::fs::write(
            game.path.join("js/plugins.js"),
            r#"var $plugins = [{"name":"LookaheadPlugin","status":true,"parameters":{"label":"探索開始"}}];"#,
        )
        .unwrap();
        std::fs::write(
            game.path.join("js/plugins/LookaheadPlugin.js"),
            "Window_Base.prototype.testLabel = function() { this.drawText('プラグイン表示', 0, 0); };",
        )
        .unwrap();
        let copy = crate::workdir::prepare_with_mode(
            &game,
            "Japanese",
            "English",
            crate::workdir::CopyMode::Reuse,
            &mut |_| {},
        )
        .unwrap();
        let cfg = Settings::default();
        let feed = crate::game_store::copy_path(copy.as_ref(), FEED_FILE);
        let dir = feed_dir(&game);
        let mut session =
            start_session(&feed, &dir, &cfg, "Japanese", "English", 0, |_| {}).unwrap();
        let memo = crate::pipeline::scan_memo::ScanMemo::default();
        session.collector.seed_scan(&memo);
        let scan = memo.current().expect("session scan must be seeded");
        let found = crate::pipeline::session_lookahead(&game, &cfg, &scan, ("Japanese", "English"));
        assert!(
            !found.is_empty(),
            "fixture plugin must produce lookahead candidates"
        );
        assert_eq!(
            scan.lookahead_runs(),
            0,
            "session_lookahead must reuse the candidates seeded by CoverageContext::new"
        );
        let _ = session.finish();
        let _ = std::fs::remove_dir_all(&copy);
    }

    #[test]
    fn first_autofix_round_reuses_session_scan_with_same_settings() {
        let home = crate::runtime::tests::TestHome::new();
        let game = isolated_synthetic_game(&home);
        let copy = crate::workdir::prepare_with_mode(
            &game,
            "Japanese",
            "English",
            crate::workdir::CopyMode::Reuse,
            &mut |_| {},
        )
        .unwrap();
        // Use non-default scan settings that are NOT on disk (try_load_config
        // would disagree) and a per-game pinned source.
        let mut cfg = Settings::from_iter([
            ("translate_plugin_sources".into(), json!(false)),
            ("translate_script_literals".into(), json!(false)),
            ("source_language".into(), json!("Japanese")),
            ("target_language".into(), json!("English")),
        ]);
        crate::lang::selection::pin_game_source(&mut cfg, &game.path, "Japanese");
        let feed = crate::game_store::copy_path(copy.as_ref(), FEED_FILE);
        let dir = feed_dir(&game);
        let mut session =
            start_session(&feed, &dir, &cfg, "Japanese", "English", 0, |_| {}).unwrap();
        let memo = crate::pipeline::scan_memo::ScanMemo::default();
        session.collector.seed_scan(&memo);

        // Simulate Round 1 of autofix::run_batch with the same per-game config.
        let chosen =
            crate::pipeline::scan_memo::paired_settings(&cfg, &game.path, "Japanese", "English");
        let ctl = crate::pipeline::Ctl::default();
        let (_, reused) = crate::pipeline::session_scan(&game, &chosen, &ctl, &memo).unwrap();
        assert!(
            reused,
            "first Auto fix round must reuse the session scan seeded by start_session"
        );
        assert_eq!(
            memo.extractions(),
            0,
            "no second extraction may run when settings match"
        );
        let _ = session.finish();
        let _ = std::fs::remove_dir_all(&copy);
    }

    #[test]
    fn start_session_warms_drawn_sightings_in_background_with_identical_results() {
        let home = crate::runtime::tests::TestHome::new();
        let game = isolated_synthetic_game(&home);
        let copy = crate::workdir::prepare_with_mode(
            &game,
            "Japanese",
            "English",
            crate::workdir::CopyMode::Reuse,
            &mut |_| {},
        )
        .unwrap();
        let src = "Japanese";
        let tgt = "English";
        let cov_dir = coverage_dir(&game.path, src, tgt).unwrap();
        std::fs::create_dir_all(&cov_dir).unwrap();
        let row = json!({
            "v": 3,
            "scene": "Scene_Map",
            "mapId": 1,
            "rendered_windows": true,
            "windows": [],
            "lines": [{"w": "Window_Base", "bitmap": 1, "x": 10, "y": 20, "t": "WarmHistoryLine"}],
            "drawn": [{"w": "Window_Base", "b": 1, "x": 10, "y": 20, "t": "WarmHistoryLine"}],
            "visible": []
        });
        write_test_session(&cov_dir, "session-0001", &[row]);

        let expected = drawn_sightings(&game, src, tgt).unwrap();
        assert!(expected.contains("WarmHistoryLine"));

        let cfg = Settings::default();
        let feed = crate::game_store::copy_path(copy.as_ref(), FEED_FILE);
        let dir = feed_dir(&game);
        let mut session = start_session(&feed, &dir, &cfg, src, tgt, 0, |_| {}).unwrap();
        // Wait for the background warm thread to finish, then verify the first
        // drawn_sightings call on this thread decodes 0 rows and returns the
        // exact same set.
        if let Some(warm) = session.warm.take() {
            warm.join().unwrap();
        }
        let scan = session.collector.scan().expect("session scan");
        let before = sighting_rows_decoded();
        let actual = scan.drawn_sightings(&game, src, tgt).unwrap();
        assert_eq!(
            sighting_rows_decoded() - before,
            0,
            "first round must find the warmed sightings already decoded"
        );
        assert_eq!(actual, expected);
        let _ = session.finish();
        let _ = std::fs::remove_dir_all(&copy);
    }
}
