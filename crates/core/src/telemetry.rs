//! Telemetry: JSONL event logs under `~/.rpg-translator/telemetry/`.
//!
//! One schema (ts / type / session_id + per-type fields) for every log in the
//! directory, so a future `telemetry` report can read them all. Every event is
//! one JSON line, appended; writers never fail a pipeline (telemetry must not
//! be able to kill a translation). Each file rotates to `<name>.1` at 8 MiB
//! (replacing any older `.1`). Cache lookups are counted in memory rather than
//! written per lookup.

use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::app_dir;

pub fn telemetry_dir() -> PathBuf {
    app_dir().join("telemetry")
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// One session id per process, stamped into every event of this run.
pub fn new_session() -> String {
    static SESSION: OnceLock<String> = OnceLock::new();
    SESSION
        .get_or_init(|| {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            format!(
                "{}-{:x}",
                chrono::Utc::now().format("%Y%m%d-%H%M%S"),
                nanos & 0xffff_ffff
            )
        })
        .clone()
}

const TELEMETRY_VERSION: u64 = 1;

/// Size cap per telemetry file (8 MiB). Measured on a real install where
/// unbounded telemetry grew `cache_events.jsonl` to 688 MB and
/// `api_calls.jsonl` to 49 MB.
const MAX_TELEMETRY_BYTES: u64 = 8 * 1024 * 1024;

/// Tracked byte sizes per telemetry file path in this process, so normal
/// appends avoid an extra `stat` syscall on every event.
static FILE_SIZES: OnceLock<Mutex<HashMap<PathBuf, u64>>> = OnceLock::new();

fn file_sizes() -> &'static Mutex<HashMap<PathBuf, u64>> {
    FILE_SIZES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn rotated_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".1");
    PathBuf::from(os)
}

fn append_bytes_with_cap(path: &Path, bytes: &[u8], cap: u64) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let add = bytes.len() as u64;
    let mut sizes = file_sizes()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let (mut current, checked_disk) = match sizes.get(path).copied() {
        Some(len) => (len, false),
        None => (std::fs::metadata(path).map(|m| m.len()).unwrap_or(0), true),
    };

    if current > 0 && current.saturating_add(add) > cap {
        let on_disk = if checked_disk {
            current
        } else {
            // Re-check disk size once right before rotating (at most once per cap)
            // so a second RPGT process does not clobber `.1` if another process
            // already rotated the file.
            std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
        };
        if on_disk > 0 && on_disk.saturating_add(add) > cap {
            match std::fs::rename(path, rotated_path(path)) {
                Ok(()) => {
                    current = 0;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Another process rotated it between metadata() and rename().
                    current = 0;
                }
                Err(_) => {
                    // On Windows, another process may still hold a handle to
                    // the file or its `.1` backup. Keep appending rather than
                    // dropping the line or failing the pipeline.
                    current = on_disk;
                }
            }
        } else {
            current = on_disk;
        }
    }

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(bytes)?;
    sizes.insert(path.to_path_buf(), current.saturating_add(add));
    Ok(())
}

fn event_line(mut event: Value) -> String {
    event["v"] = TELEMETRY_VERSION.into();
    format!("{event}\n")
}

/// Decode one telemetry line, including unstamped v1 lines in existing logs.
pub fn parse_event(line: &[u8]) -> anyhow::Result<Value> {
    let (record, _) = crate::config::parse_json_record(line, "telemetry", TELEMETRY_VERSION)?;
    Ok(Value::Object(record))
}

fn append_jsonl(file: &str, event: Value) {
    let path = telemetry_dir().join(file);
    let line = event_line(event);
    // Telemetry is best-effort diagnostics and must never fail a pipeline.
    let _ = append_bytes_with_cap(&path, line.as_bytes(), MAX_TELEMETRY_BYTES);
}

/// Append a line to the optional human-readable debug log.
pub fn log_debug(msg: &str) {
    if std::env::var("RPGMRT_DEBUG").is_err() {
        return;
    }
    if let Err(e) = append_debug(&telemetry_dir(), msg) {
        eprintln!("could not append the RPGT debug log: {e}");
    }
}

fn append_debug(dir: &Path, msg: &str) -> std::io::Result<()> {
    append_debug_with_cap(dir, msg, MAX_TELEMETRY_BYTES)
}

fn append_debug_with_cap(dir: &Path, msg: &str, cap: u64) -> std::io::Result<()> {
    let line = format!("[v1] [{}] {}\n", now_iso(), msg);
    append_bytes_with_cap(&dir.join("rpgmrt_debug.log"), line.as_bytes(), cap)
}

// ---------------------------------------------------------------------------
// Events (the one schema)
// ---------------------------------------------------------------------------

// Keep the public logger signature, which passes fields of an existing event schema.
#[allow(clippy::too_many_arguments)]
pub fn log_api_call(
    endpoint: &str,
    method: &str,
    status_code: Option<u16>,
    request_size: usize,
    response_size: usize,
    duration_seconds: f64,
    success: bool,
    error: Option<&str>,
    model: &str,
    usage: Option<&Value>,
    retry_count: u32,
    extra: Option<Map<String, Value>>,
) {
    let usage = usage.and_then(|u| u.as_object());
    let tok = |k: &str| usage.and_then(|u| u.get(k)).cloned();
    let mut ev = json!({
        "ts": now_iso(),
        "type": "api_call",
        "session_id": new_session(),
        "endpoint": endpoint,
        "method": method,
        "status_code": status_code,
        "request_size": request_size,
        "response_size": response_size,
        "duration_seconds": (duration_seconds * 1000.0).round() / 1000.0,
        "success": success,
        "error": error,
        "model": model,
        "prompt_tokens": tok("prompt_tokens"),
        "completion_tokens": tok("completion_tokens"),
        "total_tokens": tok("total_tokens"),
        "retry_count": retry_count,
    });
    if let Some(x) = extra {
        ev.as_object_mut()
            .unwrap()
            .insert("extra".into(), Value::Object(x));
    }
    metrics(|m| {
        m.api_calls += 1;
        if success {
            m.api_ok += 1;
        } else {
            m.api_failed += 1;
        }
        m.api_seconds += duration_seconds;
        m.api_retries += retry_count as u64;
        m.add_tokens(usage.and_then(|usage| usage.get("total_tokens")));
    });
    append_jsonl("api_calls.jsonl", ev);
}

// Keep the public logger signature, which passes fields of an existing event schema.
#[allow(clippy::too_many_arguments)]
pub fn log_pipeline_event(
    event: &str,
    game_path: Option<&str>,
    game_title: Option<&str>,
    engine: Option<&str>,
    details: Option<Value>,
    duration_seconds: Option<f64>,
    success: bool,
    error: Option<&str>,
) {
    let ev = json!({
        "ts": now_iso(),
        "type": "pipeline_event",
        "session_id": new_session(),
        "event": event,
        "game_path": game_path,
        "game_title": game_title,
        "engine": engine,
        "details": details,
        "duration_seconds": duration_seconds.map(|d| (d * 1000.0).round() / 1000.0),
        "success": success,
        "error": error,
    });
    append_jsonl("pipeline_events.jsonl", ev);
}

pub fn log_error(
    error_type: &str,
    message: &str,
    game_path: Option<&str>,
    game_title: Option<&str>,
    stage: &str,
    context: Option<Value>,
) {
    let ev = json!({
        "ts": now_iso(),
        "type": "error",
        "session_id": new_session(),
        "error_type": error_type,
        "message": message,
        "game_path": game_path,
        "game_title": game_title,
        "stage": stage,
        "traceback": Value::Null,
        "context": context,
    });
    metrics(|m| m.errors += 1);
    append_jsonl("errors.jsonl", ev);
}

pub fn log_cache_event(
    action: &str,
    source_lang: &str,
    target_lang: &str,
    key: Option<&str>,
    details: Option<Value>,
) {
    let ev = json!({
        "ts": now_iso(),
        "type": "cache_event",
        "session_id": new_session(),
        "action": action,
        "source_lang": source_lang,
        "target_lang": target_lang,
        "key": key,
        "details": details,
    });
    append_jsonl("cache_events.jsonl", ev);
}

/// Record a cache hit in process metrics without writing a per-lookup event.
pub fn cache_hit(_pair: &str) {
    metrics(|m| m.cache_hits += 1);
}

/// Record a cache miss in process metrics without writing a per-lookup event.
pub fn cache_miss(_pair: &str) {
    metrics(|m| m.cache_misses += 1);
}

// ---------------------------------------------------------------------------
// In-process metrics for the end-of-run summary
// ---------------------------------------------------------------------------

/// One counter set per process: `metrics()` and `snapshot()` must see each
/// other, or the run summary reports zeroes while the logs fill up.
static METRICS: OnceLock<Mutex<Metrics>> = OnceLock::new();

#[derive(Clone, Default)]
pub struct Metrics {
    pub api_calls: u64,
    pub api_ok: u64,
    pub api_failed: u64,
    pub api_seconds: f64,
    pub api_retries: u64,
    pub tokens: u64,
    pub errors: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

impl Metrics {
    fn add_tokens(&mut self, total: Option<&Value>) {
        self.tokens = self
            .tokens
            .saturating_add(total.and_then(Value::as_u64).unwrap_or(0));
    }
}

fn metrics<F: FnOnce(&mut Metrics)>(f: F) {
    METRICS.get_or_init(|| Mutex::new(Metrics::default()));
    let m = METRICS.get().unwrap();
    if let Ok(mut m) = m.lock() {
        f(&mut m);
    }
}

pub fn snapshot() -> Metrics {
    METRICS.get_or_init(|| Mutex::new(Metrics::default()));
    let m = METRICS.get().unwrap();
    m.lock().map(|m| m.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_reported_tokens_saturate_the_process_total() {
        let mut m = Metrics::default();
        m.add_tokens(Some(&json!(u64::MAX)));
        m.add_tokens(Some(&json!(1)));
        assert_eq!(m.tokens, u64::MAX);
    }

    #[test]
    fn telemetry_records_support_legacy_and_current_but_refuse_future_versions() {
        let old = br#"{"type":"api_call","status_code":200}"#;
        let legacy = parse_event(old).unwrap();
        assert_eq!(legacy["status_code"], 200);
        let line = event_line(legacy.clone());
        assert!(line.ends_with('\n'));
        let mut current = parse_event(line.as_bytes()).unwrap();
        assert_eq!(
            current.as_object_mut().unwrap().shift_remove("v"),
            Some(json!(1))
        );
        assert_eq!(current, legacy);
        let error = parse_event(br#"{"v":2,"different_layout":[]}"#).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unsupported telemetry version 2"),
            "{error}"
        );
    }
    #[test]
    fn debug_log_appends_stamped_messages_after_legacy_text() {
        let dir = std::env::temp_dir().join(format!("rpgt-debug-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("rpgmrt_debug.log");
        std::fs::write(&file, "[timestamp] old debug message\n").unwrap();
        append_debug(&dir, "new debug message").unwrap();
        let log = std::fs::read_to_string(&file).unwrap();
        assert!(
            log.starts_with("[timestamp] old debug message\n[v1] ["),
            "{log}"
        );
        assert!(log.ends_with("] new debug message\n"), "{log}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn test_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rpgt-telemetry-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn file_at_cap_rotates_to_dot_one_and_new_file_holds_new_line() {
        let dir = test_dir("rotate");
        let path = dir.join("api_calls.jsonl");
        let backup = dir.join("api_calls.jsonl.1");
        let first = event_line(json!({"type": "api_call", "seq": 1}));
        let second = event_line(json!({"type": "api_call", "seq": 2}));
        let third = event_line(json!({"type": "api_call", "seq": 3}));
        let cap = first.len() as u64;

        append_bytes_with_cap(&path, first.as_bytes(), cap).unwrap();
        assert!(!backup.exists());

        // Appending past the cap rotates the first generation to `.1`.
        append_bytes_with_cap(&path, second.as_bytes(), cap).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), first);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), second);
        assert_eq!(
            parse_event(std::fs::read(&path).unwrap().trim_ascii_end()).unwrap()["seq"],
            2
        );

        // Next rotation replaces the older `.1`.
        append_bytes_with_cap(&path, third.as_bytes(), cap).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), second);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), third);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn oversized_existing_file_rotates_on_first_append_then_replaces_on_next() {
        let dir = test_dir("existing");
        let path = dir.join("cache_events.jsonl");
        let backup = dir.join("cache_events.jsonl.1");
        let legacy_big = "x".repeat(256);
        std::fs::write(&path, &legacy_big).unwrap();

        let first_new = event_line(json!({"type": "cache_event", "action": "load"}));
        let second_new = event_line(json!({"type": "cache_event", "action": "flush"}));
        let cap = first_new.len() as u64;

        append_bytes_with_cap(&path, first_new.as_bytes(), cap).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), legacy_big);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), first_new);

        append_bytes_with_cap(&path, second_new.as_bytes(), cap).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), first_new);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), second_new);

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn external_rotation_does_not_clobber_dot_one() {
        let dir = test_dir("concurrent");
        let path = dir.join("pipeline_events.jsonl");
        let backup = dir.join("pipeline_events.jsonl.1");
        let first = event_line(json!({"type": "pipeline_event", "seq": 1}));
        let other = event_line(json!({"type": "pipeline_event", "seq": 2}));
        let mine = event_line(json!({"type": "pipeline_event", "seq": 3}));
        let cap = (first.len() + other.len()) as u64;

        // Fill close to cap so our next write triggers the rotation check.
        append_bytes_with_cap(&path, first.as_bytes(), cap).unwrap();
        append_bytes_with_cap(&path, other.as_bytes(), cap).unwrap();

        // Simulate another RPGT process rotating `path` -> `.1` and starting fresh.
        std::fs::rename(&path, &backup).unwrap();
        std::fs::write(&path, &other).unwrap();

        // Our next write sees `path` is small on disk and appends instead of clobbering `.1`.
        append_bytes_with_cap(&path, mine.as_bytes(), cap).unwrap();
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            format!("{first}{other}")
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            format!("{other}{mine}")
        );

        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn debug_log_rotates_at_cap() {
        let dir = test_dir("debug-rotate");
        let path = dir.join("rpgmrt_debug.log");
        let backup = dir.join("rpgmrt_debug.log.1");
        append_debug_with_cap(&dir, "first message", 40).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        append_debug_with_cap(&dir, "second message", 40).unwrap();
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), first);
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .ends_with("] second message\n"));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
