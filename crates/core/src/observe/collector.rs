//! HTTP framing, snapshot deduplication digests, and the live [`Collector`]
//! that ingests screen-monitor posts into feeds and the session ledger.

use super::history::CoverageSession;
use super::ledger::{FixSighting, Ledger, Measurement};
use super::sightings::{CoverageActivity, CoverageContext};
use super::{decode_snapshot, find_sub, now_ms, FEED_VERSION};
use crate::activity::{self, ActivityKind, GameRef, GameplayEvent};
use crate::config::Settings;
use crate::detect::Game;
use anyhow::Result;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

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

pub(super) fn response(status: &str, body: &str) -> String {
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
    pub(super) activity: Option<CoverageActivity>,
    pub(super) session: Option<CoverageSession>,
}

pub(super) fn is_screen_snapshot(v: &Value) -> bool {
    v.get("scene").is_some()
        || v.get("windows").is_some()
        || v.get("visible").is_some()
        || v.get("drawn").is_some()
}

pub(super) fn has_event_payload(v: &Value) -> bool {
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

pub(super) fn hash_json_value(hasher: &mut Sha256, value: &Value) {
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

pub(super) fn snapshot_digests(v: &Value) -> ([u8; 32], Option<[u8; 32]>) {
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

    pub(super) fn coverage_stopped(&self) -> Result<Measurement> {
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

    pub(crate) fn queue_settlements(&self) -> Option<Arc<Mutex<BTreeSet<String>>>> {
        self.session.as_ref().map(|session| session.settled.clone())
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
