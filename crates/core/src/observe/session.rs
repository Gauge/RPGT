//! Local HTTP listener, feed tailing, and background [`Session`] lifecycle
//! for screen monitoring during gameplay.

use super::collector::{handle_conn, Collector};
use super::ledger::Measurement;
use super::sightings::feed_strings;
use crate::activity::{self, Severity};
use crate::config::Settings;
use crate::detect::Game;
use crate::workdir;
use anyhow::{Context, Result};
use serde_json::Value;
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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
pub(super) struct Listener {
    socket: Arc<Mutex<Option<TcpListener>>>,
    worker: std::thread::Thread,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.socket.lock().unwrap_or_else(|p| p.into_inner()).take();
        self.worker.unpark();
    }
}

pub(super) fn start_listener(collector: &Arc<Collector>, port: u16) -> Result<(u16, Listener)> {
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

pub(super) fn serve_connection(stream: &mut TcpStream, state: &Collector) {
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
pub(super) fn log_listener(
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
    pub(super) stop: Arc<AtomicBool>,
    pub(super) listener: Option<Listener>,
    pub(super) tail: Option<std::thread::JoinHandle<Result<Measurement>>>,
    pub(super) warm: Option<std::thread::JoinHandle<()>>,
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
