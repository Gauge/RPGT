//! Typed Activity events, with a bounded live window and an asynchronous archive.

mod store;
pub use store::{SavedSession, Store, Warnings};

pub const KEEP_KEY: &str = "keep_activity_log";

use crate::detect::Game;
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::fmt::{self, Write as _};
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};

use std::cell::RefCell;
#[cfg(not(test))]
use std::sync::OnceLock;

pub const CAPACITY: usize = 100_000;
#[cfg(not(test))]
static SESSION: OnceLock<SessionLog> = OnceLock::new();

pub type SessionLog = Arc<ActivityLog>;

/// Owns the writer through application shutdown so queued events are drained.
pub struct SessionGuard {
    log: SessionLog,
    writer: Option<std::thread::JoinHandle<()>>,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let sender = self
            .log
            .window
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .writer
            .take();
        if std::thread::panicking() {
            if let Some(sender) = &sender {
                // A stopped writer has already left its session to recovery.
                let _ = sender.send(store::WriteCommand::UncleanExit);
            }
        }
        // Disconnect only after queuing the unwinding status, so the writer
        // drains accepted events before it finalizes the index.
        drop(sender);
        if self
            .writer
            .take()
            .is_some_and(|writer| writer.join().is_err())
        {
            self.log
                .storage_problem(&anyhow::anyhow!("the Activity writer stopped unexpectedly"));
        }
    }
}

#[cfg(not(test))]
pub fn start_session(cfg: &crate::config::Settings) -> Option<SessionGuard> {
    let log = Arc::new(ActivityLog::new(CAPACITY));
    if SESSION.set(Arc::clone(&log)).is_err() {
        return None;
    }
    log.start_writer(
        &crate::config::app_dir(),
        store::now(),
        store::Retention {
            days: cfg.diagnostics.activity_keep_days.unwrap_or(30).max(0),
            bytes: (cfg.diagnostics.activity_keep_mb.unwrap_or(200).max(0) as u64)
                .saturating_mul(1_000_000),
        },
        cfg.diagnostics.keep_activity_log.unwrap_or(true),
    )
}

thread_local! {
    static TEST_SESSION: RefCell<Option<SessionLog>> = const { RefCell::new(None) };
}

pub fn session() -> Option<SessionLog> {
    if let Some(log) = TEST_SESSION.with(|current| current.borrow().clone()) {
        return Some(log);
    }
    #[cfg(test)]
    return None;
    #[cfg(not(test))]
    SESSION.get().cloned()
}

#[doc(hidden)]
pub fn with_test_session<T>(run: impl FnOnce(&ActivityLog) -> T) -> T {
    let log = Arc::new(ActivityLog::new(CAPACITY));
    scope_test_session(Some(Arc::clone(&log)), || run(&log))
}

/// Capture the current test's log for work deliberately delegated to a thread.
#[cfg(test)]
pub(crate) fn inherit_test_session<T>(run: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let log = session();
    move || scope_test_session(log, run)
}

fn scope_test_session<T>(log: Option<SessionLog>, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<SessionLog>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_SESSION.with(|current| current.replace(self.0.take()));
        }
    }

    let _restore = Restore(TEST_SESSION.with(|current| current.replace(log)));
    run()
}

pub fn emit(game: Option<&GameRef>, kind: impl FnOnce() -> ActivityKind) {
    if let Some(log) = session() {
        log.push(game.cloned(), kind());
    }
}

pub(crate) fn slot_memory_limit(detail: &str) {
    emit(None, || {
        ActivityKind::App(AppEvent::SlotMemoryLimited {
            detail: detail.into(),
        })
    });
}

/// Note what hardware detection found (`detail`, empty when nothing is
/// missing) once per change: `marker` keeps the last note, so the same
/// fallback isn't logged again on every start or detection.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn hardware_note(marker: &Path, detail: &str) {
    if detail.is_empty() {
        let _ = std::fs::remove_file(marker);
        return;
    }
    if std::fs::read_to_string(marker).is_ok_and(|seen| seen == detail) {
        return;
    }
    if let Some(parent) = marker.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    // Logged even if the marker can't be written; then it shows each start.
    let _ = std::fs::write(marker, detail);
    emit(None, || {
        ActivityKind::App(AppEvent::HardwareNote {
            detail: detail.into(),
        })
    });
}

pub fn problem(game: Option<&GameRef>, severity: Severity, detail: &str, next: &str) {
    emit(game, || {
        ActivityKind::Problem(Problem {
            severity,
            detail: detail.into(),
            next: next.into(),
            line: None,
        })
    });
}

pub fn game_boot_problems(game: &GameRef, copy: &Path, report: &crate::runner::BootReport) {
    if let Some(log) = session().filter(|_| !report.problems.is_empty()) {
        log.record(ActivityEvent {
            time: store::now(),
            game: Some(game.clone()),
            working_copy: Some(copy.to_owned()),
            kind: ActivityKind::Problem(Problem {
                severity: Severity::Error,
                detail: format!("{}\n{}", report.summary(), report.problems.join("\n")),
                next: "Open Details on the game page.".into(),
                line: None,
            }),
        });
    }
}

pub(crate) fn game_notice(game: &GameRef, copy: &Path, notice: &GameNotice) {
    if let Some(log) = session() {
        let kind = if notice.kind.is_error() {
            ActivityKind::Problem(Problem {
                severity: Severity::Error,
                detail: notice.to_string(),
                next: "Open Details on the game page.".into(),
                line: None,
            })
        } else {
            ActivityKind::Gameplay(GameplayEvent::Popup(notice.clone()))
        };
        log.record(ActivityEvent {
            time: chrono::DateTime::parse_from_rfc3339(&notice.at)
                .map_or_else(|_| store::now(), |at| at.timestamp_millis()),
            game: Some(game.clone()),
            working_copy: Some(copy.to_owned()),
            kind,
        });
    }
}

pub(crate) fn game_problem(game: &Game, error: &anyhow::Error, next: &str) {
    if session().is_some() {
        problem(
            Some(&game.into()),
            Severity::Error,
            &format!("{error:#}"),
            next,
        );
    }
}

thread_local! {
    static CURRENT_GAME: std::cell::RefCell<Option<GameRef>> = const {
        std::cell::RefCell::new(None)
    };
}

/// Scope synchronous client calls, including preflight and recovery, to a game.
pub(crate) fn for_game<T>(game: Option<&GameRef>, run: impl FnOnce() -> T) -> T {
    let Some(game) = game else { return run() };
    struct Restore(Option<GameRef>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT_GAME.with(|current| current.replace(self.0.take()));
        }
    }
    let _restore = Restore(CURRENT_GAME.with(|current| current.replace(Some(game.clone()))));
    run()
}

pub(crate) fn emit_ai(event: impl FnOnce() -> AiEvent) {
    if session().is_some() {
        CURRENT_GAME.with(|game| emit(game.borrow().as_ref(), || ActivityKind::Ai(event())));
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameRef {
    /// Original game path, as used for the library row, independent of target.
    pub path: PathBuf,
    pub title: String,
}

impl From<&Game> for GameRef {
    fn from(game: &Game) -> Self {
        Self {
            path: game.path.clone(),
            title: game.title.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActivityEvent {
    /// Unix timestamp in milliseconds.
    pub time: i64,
    pub game: Option<GameRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_copy: Option<PathBuf>,
    pub kind: ActivityKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "event", rename_all = "snake_case")]
pub enum ActivityKind {
    Translation(Translation),
    Ai(AiEvent),
    Gameplay(GameplayEvent),
    Problem(Problem),
    App(AppEvent),
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Translation,
    Ai,
    Gameplay,
    Problem,
    App,
}

impl ActivityKind {
    pub fn category(&self) -> Category {
        match self {
            Self::Translation(_) => Category::Translation,
            Self::Ai(_) => Category::Ai,
            Self::Gameplay(_) => Category::Gameplay,
            Self::Problem(_) => Category::Problem,
            Self::App(_) => Category::App,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Location {
    pub file: String,
    /// JSON pointer for extracted values, or engine provenance for sightings.
    pub path: String,
    /// Script literals may share the command's pointer.
    pub script_offset: Option<usize>,
}

impl fmt::Display for Location {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.file)?;
        if !self.file.is_empty() && !self.path.is_empty() {
            f.write_char('#')?;
        }
        f.write_str(&self.path)?;
        if let Some(offset) = self.script_offset {
            write!(f, " (script byte {offset})")?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Translation {
    pub source: String,
    pub translation: Option<String>,
    pub location: Location,
    pub result: TranslationResult,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum TranslationResult {
    Accepted,
    KeptUnchanged { reason: String },
    FixedOnRetry,
    // Nothing writes this now. The retired Quality pass wrote it until
    // 2026-11-22, and Activity sessions are kept for 30 days, so the
    // existing sessions still contain it; without the variant
    // those records would read as damaged.
    QualityEdited { before: String },
    Improved { before: String, reason: String },
    Partial,
    Failed { reason: String },
    Refused,
}

impl fmt::Display for TranslationResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Accepted => f.write_str("accepted"),
            Self::KeptUnchanged { reason } => write!(f, "kept unchanged ({reason})"),
            Self::FixedOnRetry => f.write_str("fixed on retry"),
            Self::QualityEdited { .. } => f.write_str("Quality edit"),
            Self::Improved { reason, .. } => write!(f, "improved ({reason})"),
            Self::Partial => f.write_str("partial (source-language text remains)"),
            Self::Failed { reason } => write!(f, "failed ({reason})"),
            Self::Refused => f.write_str("the service refused this line · retry pending"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslatorSource {
    SelfHost,
    Local,
    External,
}

impl fmt::Display for TranslatorSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::SelfHost => "Self Host",
            Self::Local => "Local",
            Self::External => "External",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "device", rename_all = "snake_case")]
pub enum TranslatorDevice {
    Cpu,
    Gpu {
        name: String,
        backend: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
}

impl fmt::Display for TranslatorDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cpu => f.write_str("CPU"),
            Self::Gpu { name, backend, .. } => write!(f, "{name} ({backend})"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AiEvent {
    Translator {
        model: String,
        quantization: Option<String>,
        source: TranslatorSource,
        device: Option<TranslatorDevice>,
        prompt_profile: Option<String>,
        /// Batch answers must have exactly one string per line.
        exact_count: bool,
        /// Batch answers are a string array of free length. Records written
        /// before this field existed read as false.
        #[serde(default)]
        free_length: bool,
    },
    Request {
        id: u64,
        batch_size: usize,
        bytes: usize,
        timeout_seconds: u64,
        attempt: u32,
        label: Option<String>,
        /// Requests in flight when this one was sent, itself included.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        in_flight: Option<usize>,
    },
    Response {
        id: u64,
        status: Option<u16>,
        seconds: f64,
        tokens_in: Option<u64>,
        tokens_out: Option<u64>,
        finish_reason: Option<String>,
    },
    Retry {
        id: Option<u64>,
        reason: String,
        next: String,
    },
    Failure {
        id: Option<u64>,
        reason: String,
        next: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    NextTranslate,
    CoverageReport,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum GameplayEvent {
    Popup(GameNotice),
    Untranslated {
        text: String,
        location: Location,
        disposition: Disposition,
    },
    CoverageStarted,
    CoverageStopped {
        distinct: usize,
        untranslated: usize,
    },
    /// One Auto fix batch while the game runs.
    AutoFix {
        lines: usize,
        fixed: usize,
        couldnt: usize,
        /// The Improve model that retried lines that failed before, in entries
        /// written by 1.0.0. One model does everything now, so it is `None`.
        improve: Option<String>,
        retried: usize,
        millis: u64,
        /// Distinct lines sent to the model (absent in entries before 1.0.1).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked: Option<usize>,
        /// The part of `millis` the translation run took, the model included.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        translate_millis: Option<u64>,
        /// Lines not asked, or answered with no live row, by reason code.
        /// They are neither fixed nor couldn't.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        skipped: std::collections::BTreeMap<String, usize>,
        /// Requests sent to the model (absent before 1.2.6).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requests: Option<usize>,
        /// The most requests in flight at once: the server slots used.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slots: Option<usize>,
    },
    /// The end of a play session with Auto fix on: its totals and every line
    /// it couldn't translate (the game page has no session panel).
    AutoFixSession {
        fixed: usize,
        couldnt: Vec<String>,
        /// Lines still waiting when the game closed; Translate asks them.
        left: usize,
        /// Lines seen but not asked, by reason code.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        skipped: std::collections::BTreeMap<String, usize>,
        /// Lines dropped from the seen list after their second try; they are
        /// among `couldnt`.
        #[serde(default, skip_serializing_if = "is_zero")]
        dropped: usize,
    },
    /// Stop was pressed while Auto fix had lines left.
    AutoFixStopped {
        left: usize,
    },
    /// Continue picked the seen lines up again.
    AutoFixContinued {
        left: usize,
    },
    /// Opening the seen list took out steps of a growing line and number
    /// variants of a line it keeps.
    AutoFixSeenTidied {
        before: usize,
        after: usize,
        steps: usize,
        numbers: usize,
    },
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameNotice {
    pub kind: GameNoticeKind,
    pub message: String,
    pub scene: String,
    pub path: String,
    pub at: String,
    pub answer: Option<GameAnswer>,
    pub repeat: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameNoticeKind {
    Alert,
    Confirm,
    Prompt,
    BeforeUnload,
    ConsoleWarn,
    ConsoleError,
    EngineError,
    NodeException,
    WineError,
    WineException,
}

impl GameNoticeKind {
    pub(crate) fn is_error(self) -> bool {
        matches!(
            self,
            Self::ConsoleError
                | Self::EngineError
                | Self::NodeException
                | Self::WineError
                | Self::WineException
        )
    }
}

impl fmt::Display for GameNoticeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Alert => "Alert",
            Self::Confirm => "Confirmation",
            Self::Prompt => "Prompt",
            Self::BeforeUnload => "Leave-page prompt",
            Self::ConsoleWarn => "Console warning",
            Self::ConsoleError => "Console error",
            Self::EngineError => "Engine error screen",
            Self::NodeException => "Uncaught NW.js exception",
            Self::WineError => "Wine error",
            Self::WineException => "Wine crash",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameAnswer {
    Confirm(bool),
    Prompt(Option<String>),
}

impl fmt::Display for GameNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.kind)?;
        if !self.message.is_empty() {
            write!(f, " · {}", self.message)?;
        }
        match &self.answer {
            Some(GameAnswer::Confirm(answer)) => write!(f, " · Answer: {answer}")?,
            Some(GameAnswer::Prompt(Some(answer))) => write!(f, " · Answer: {answer:?}")?,
            Some(GameAnswer::Prompt(None)) => f.write_str(" · Answer: cancelled")?,
            None => {}
        }
        for part in [&self.scene, &self.path] {
            if !part.is_empty() {
                write!(f, " · {part}")?;
            }
        }
        if let Some(repeat) = self.repeat.filter(|repeat| *repeat > 1) {
            write!(f, " · Repeat {repeat}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub severity: Severity,
    pub detail: String,
    pub next: String,
    pub line: Option<RejectedLine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RejectedLine {
    pub source: String,
    pub answer: Option<String>,
    pub location: Location,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AppEvent {
    // Kept so saved Activity logs from earlier versions still read without
    // flagging the session as damaged. Nothing writes these anymore.
    DiagnosticsStarted {
        visible: bool,
    },
    DiagnosticsFinished {
        crashes: usize,
        missed: usize,
        overflow: u64,
        partial: bool,
    },
    LibraryLoaded {
        games: usize,
        unsupported: usize,
    },
    ScanDone {
        positions: usize,
        unique: usize,
        already_translated: Option<usize>,
        pending: Option<usize>,
        seconds: f64,
    },
    TranslationDone(Box<crate::pipeline::TranslationSummary>),
    WorkingCopyCreated {
        path: PathBuf,
    },
    WorkingCopyRebuilt {
        path: PathBuf,
    },
    UnicodeNamesAliased {
        names: usize,
    },
    /// A translation file RPGT didn't write was found beside the game and
    /// its answers taken into the cache.
    TranslationFileFound {
        lines: usize,
    },
    /// Read only: sessions saved before 1.1.1 recorded local patch installs.
    /// Nothing writes this event any more; old records still read and render.
    #[serde(rename = "local_patches_installed")]
    RetiredPatchesInstalled {},
    ServerStarted {
        port: u16,
        backend: String,
        /// Parallel request slots the server was started with.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slots: Option<u16>,
    },
    ServerStopped {
        port: u16,
    },
    SlotMemoryLimited {
        detail: String,
    },
    /// Hardware detection fell back to the CPU. Informational: the System
    /// check reports a missing GPU driver as its own item.
    HardwareNote {
        detail: String,
    },
}

impl fmt::Display for ActivityEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let time = chrono::DateTime::from_timestamp_millis(self.time)
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("%H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|| self.time.to_string());
        let label = match self.kind.category() {
            Category::Translation => "Translation",
            Category::Ai => "AI",
            Category::Gameplay => "Gameplay",
            Category::Problem => "Problem",
            Category::App => "App",
        };
        write!(f, "{time} [{label}]")?;
        if let Some(game) = &self.game {
            write!(f, " {}", game.title)?;
        }
        write!(f, "  {}", self.kind)?;
        if let Some(copy) = &self.working_copy {
            write!(f, " · Working copy: {}", copy.display())?;
        }
        Ok(())
    }
}

/// Group decimal counts consistently across the workbench.
/// Auto fix's lines not asked, as " · not asked: 3 not source language".
fn write_skipped(
    f: &mut fmt::Formatter<'_>,
    skipped: &std::collections::BTreeMap<String, usize>,
) -> fmt::Result {
    let mut reasons = skipped.iter().filter(|(_, count)| **count > 0).peekable();
    if reasons.peek().is_none() {
        return Ok(());
    }
    f.write_str(" · not asked:")?;
    for (i, (reason, count)) in reasons.enumerate() {
        let reason = match reason.as_str() {
            "not_source_language" => "not source language",
            "not_display_text" => "not display text",
            "backstop_off" => "plugin text off in Settings",
            "no_live_row" => "answered, no live row fits",
            "no_live_table" => "answered, no live table",
            "kept_original" => "kept in the original on purpose",
            "not_sent" => "not sent",
            other => other,
        };
        let separator = if i == 0 { " " } else { ", " };
        write!(f, "{separator}{} {reason}", format_count(count))?;
    }
    Ok(())
}

pub fn format_count(value: impl ToString) -> String {
    let value = value.to_string();
    let (sign, digits) = value
        .strip_prefix('-')
        .map_or(("", value.as_str()), |digits| ("-", digits));
    let mut grouped = String::from(sign);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

impl fmt::Display for ActivityKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Translation(t) => {
                let before = match &t.result {
                    TranslationResult::QualityEdited { before }
                    | TranslationResult::Improved { before, .. } => before,
                    _ => &t.source,
                };
                write!(f, "{before}")?;
                if let Some(answer) = &t.translation {
                    write!(f, " → {answer}")?;
                }
                write!(f, " · {} · {}", t.location, t.result)
            }
            Self::Ai(AiEvent::Translator {
                model,
                quantization,
                source,
                device,
                prompt_profile,
                exact_count,
                free_length,
            }) => {
                write!(f, "Using {model} ({source}")?;
                if let Some(quantization) = quantization {
                    write!(f, ", {quantization}")?;
                }
                f.write_char(')')?;
                if let Some(device) = device {
                    write!(f, " on {device}")?;
                }
                if let Some(profile) = prompt_profile {
                    write!(f, " · prompt profile {profile}")?;
                }
                write!(
                    f,
                    " · Translate · {}",
                    match (*exact_count, *free_length) {
                        (true, _) => "exact-count output on",
                        (false, true) => "array output, free length",
                        (false, false) => "exact-count output off",
                    }
                )
            }
            Self::Ai(AiEvent::Request {
                id,
                batch_size,
                bytes,
                timeout_seconds,
                attempt,
                label,
                in_flight,
            }) => {
                write!(
                    f,
                    "Request #{id} · {} line(s) · {} bytes · up to {} s · attempt {attempt}",
                    format_count(batch_size),
                    format_count(bytes),
                    format_count(timeout_seconds)
                )?;
                if let Some(in_flight) = in_flight {
                    write!(f, " · {in_flight} in flight")?;
                }
                if let Some(label) = label {
                    write!(f, " · {label}")?;
                }
                Ok(())
            }
            Self::Ai(AiEvent::Response {
                id,
                status,
                seconds,
                tokens_in,
                tokens_out,
                finish_reason,
            }) => {
                write!(f, "Answer #{id} · ")?;
                if let Some(status) = status {
                    write!(f, "HTTP {status} in {seconds:.1} s")?;
                } else {
                    write!(f, "no HTTP response after {seconds:.1} s")?;
                }
                if let Some(tokens) = tokens_in {
                    write!(f, " · {} tokens in", format_count(tokens))?;
                }
                if let Some(tokens) = tokens_out {
                    write!(f, " · {} tokens out", format_count(tokens))?;
                }
                if let Some(reason) = finish_reason {
                    write!(f, " · {reason}")?;
                }
                Ok(())
            }
            Self::Ai(AiEvent::Retry { id, reason, next })
            | Self::Ai(AiEvent::Failure { id, reason, next }) => {
                if let Some(id) = id {
                    write!(f, "Request #{id} · ")?;
                }
                write!(f, "{reason} · {next}")
            }
            Self::Gameplay(GameplayEvent::Popup(notice)) => write!(f, "{notice}"),
            Self::Gameplay(GameplayEvent::Untranslated {
                text,
                location,
                disposition,
            }) => {
                let next = match disposition {
                    Disposition::NextTranslate => "queued for next Translate",
                    Disposition::CoverageReport => "included in coverage report",
                };
                write!(f, "Untranslated on screen: {text} · {location} · {next}")
            }
            Self::Gameplay(GameplayEvent::CoverageStarted) => {
                f.write_str("Active Translation Monitoring started")
            }
            Self::Gameplay(GameplayEvent::AutoFix {
                lines,
                fixed,
                couldnt,
                improve,
                retried,
                millis,
                asked,
                translate_millis,
                skipped,
                requests,
                slots,
            }) => {
                write!(
                    f,
                    "Auto fix: {} lines · {} fixed · {} couldn't",
                    format_count(lines),
                    format_count(fixed),
                    format_count(couldnt)
                )?;
                if let Some(asked) = asked {
                    write!(f, " · {} asked", format_count(asked))?;
                }
                if let Some(requests) = requests.filter(|requests| *requests > 0) {
                    let plural = if requests == 1 { "" } else { "s" };
                    write!(f, " · {} request{plural}", format_count(requests))?;
                    if let Some(slots) = slots {
                        let plural = if *slots == 1 { "" } else { "s" };
                        write!(f, " on {slots} slot{plural}")?;
                    }
                }
                if let Some(model) = improve.as_ref().filter(|_| *retried > 0) {
                    write!(f, " · {} retried with {model}", format_count(retried))?;
                }
                write_skipped(f, skipped)?;
                write!(f, " · {:.1} s", *millis as f64 / 1000.0)?;
                if let Some(translating) = translate_millis.filter(|millis| *millis > 0) {
                    write!(f, " ({:.1} s translating)", translating as f64 / 1000.0)?;
                }
                Ok(())
            }
            Self::Gameplay(GameplayEvent::AutoFixSession {
                fixed,
                couldnt,
                left,
                skipped,
                dropped,
            }) => {
                write!(
                    f,
                    "Auto fix session ended · {} fixed · {} couldn't",
                    format_count(fixed),
                    format_count(couldnt.len())
                )?;
                if *left > 0 {
                    write!(f, " · {} left for next time", format_count(left))?;
                }
                if *dropped > 0 {
                    write!(f, " · {} dropped after a second try", format_count(dropped))?;
                }
                write_skipped(f, skipped)?;
                if !couldnt.is_empty() {
                    f.write_str(" · couldn't translate:")?;
                    for line in couldnt {
                        write!(f, "\n{line}")?;
                    }
                }
                Ok(())
            }
            Self::Gameplay(GameplayEvent::AutoFixStopped { left }) => {
                write!(f, "Auto fix stopped ({} left)", format_count(left))
            }
            Self::Gameplay(GameplayEvent::AutoFixContinued { .. }) => {
                f.write_str("Auto fix continued")
            }
            Self::Gameplay(GameplayEvent::AutoFixSeenTidied {
                before,
                after,
                steps,
                numbers,
            }) => write!(
                f,
                "Auto fix seen list tidied: {} → {} lines · {} steps of a longer line · {} number variants",
                format_count(before),
                format_count(after),
                format_count(steps),
                format_count(numbers)
            ),
            Self::Gameplay(GameplayEvent::CoverageStopped {
                distinct,
                untranslated,
            }) => {
                write!(
                    f,
                    "Active Translation Monitoring stopped · {} distinct strings · {} untranslated",
                    format_count(distinct),
                    format_count(untranslated)
                )
            }
            Self::Problem(p) => {
                write!(
                    f,
                    "{}: {}",
                    match p.severity {
                        Severity::Warning => "Warning",
                        Severity::Error => "Error",
                    },
                    p.detail,
                )?;
                if !p.next.is_empty() {
                    write!(f, " · {}", p.next)?;
                }
                if let Some(line) = &p.line {
                    write!(f, " · {}", line.source)?;
                    if let Some(answer) = &line.answer {
                        write!(f, " → {answer}")?;
                    }
                    write!(f, " · {}", line.location)?;
                }
                Ok(())
            }
            Self::App(AppEvent::LibraryLoaded { games, unsupported }) => {
                write!(
                    f,
                    "Library loaded: {} games · {} unsupported folders",
                    format_count(games),
                    format_count(unsupported)
                )
            }
            Self::App(AppEvent::ScanDone {
                positions,
                unique,
                already_translated,
                pending,
                seconds,
            }) => {
                write!(
                    f,
                    "Scan: {} locations · {} unique lines · {seconds:.1} s",
                    format_count(positions),
                    format_count(unique)
                )?;
                if let Some(count) = already_translated {
                    write!(f, " · {} already translated", format_count(count))?;
                }
                if let Some(count) = pending {
                    write!(f, " · {} to do", format_count(count))?;
                }
                Ok(())
            }
            Self::App(AppEvent::TranslationDone(summary)) => write!(f, "{summary}"),
            Self::App(AppEvent::DiagnosticsStarted { visible }) => f.write_str(if *visible {
                "Started visible diagnostics."
            } else {
                "Started headless diagnostics."
            }),
            Self::App(AppEvent::DiagnosticsFinished {
                crashes,
                missed,
                overflow,
                partial,
            }) => {
                let state = if *partial {
                    "Partial diagnostic report"
                } else {
                    "Diagnostic report"
                };
                write!(
                    f,
                    "{state} saved · Crashes: {crashes} · Missed text: {missed} kinds · Overflow: {overflow}"
                )
            }
            Self::App(AppEvent::WorkingCopyCreated { path }) => {
                write!(f, "Working copy created: {}", path.display())
            }
            Self::App(AppEvent::WorkingCopyRebuilt { path }) => {
                write!(f, "Working copy rebuilt: {}", path.display())
            }
            Self::App(AppEvent::TranslationFileFound { lines }) => {
                write!(
                    f,
                    "Translation file found beside the game: {lines} lines taken in"
                )
            }
            Self::App(AppEvent::UnicodeNamesAliased { names }) => {
                let (count, noun, pronoun) = if *names == 1 {
                    ("1".to_string(), "file name", "it")
                } else {
                    (names.to_string(), "file names", "them")
                };
                write!(
                    f,
                    "Made {count} {noun} available in both Unicode forms so the game can find {pronoun}"
                )
            }
            Self::App(AppEvent::RetiredPatchesInstalled {}) => {
                f.write_str("Local patches installed (no longer supported)")
            }
            Self::App(AppEvent::ServerStarted {
                port,
                backend,
                slots,
            }) => {
                write!(f, "Managed server started · {backend} · port {port}")?;
                match slots {
                    Some(1) => f.write_str(" · 1 slot"),
                    Some(slots) => write!(f, " · {slots} slots"),
                    None => Ok(()),
                }
            }
            Self::App(AppEvent::ServerStopped { port }) => {
                write!(f, "Managed server stopped · port {port}")
            }
            Self::App(AppEvent::SlotMemoryLimited { detail }) => f.write_str(detail),
            Self::App(AppEvent::HardwareNote { detail }) => f.write_str(detail),
        }
    }
}

#[derive(Default)]
pub struct Filter<'a> {
    pub category: Option<Category>,
    pub game: Option<&'a Path>,
    pub text: &'a str,
}

/// A position in one ActivityLog. Keep the returned cursor for the next poll.
#[derive(Clone, Copy, Default)]
pub struct Cursor(u64);

pub struct Page {
    pub events: Vec<Arc<ActivityEvent>>,
    pub next: Cursor,
    pub dropped_total: u64,
    pub missed: u64,
}

#[derive(Default)]
struct Window {
    events: VecDeque<Arc<ActivityEvent>>,
    dropped: u64,
    problems: u64,
    game_paths: HashSet<PathBuf>,
    games: Vec<GameRef>,
    writer: Option<mpsc::Sender<store::WriteCommand>>,
    recording: bool,
}

/// The lock protects the ring, never formatting, searching or disk writes.
pub struct ActivityLog {
    capacity: usize,
    window: Mutex<Window>,
}

impl ActivityLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            window: Mutex::new(Window::default()),
        }
    }

    fn start_writer(
        self: &Arc<Self>,
        dir: &Path,
        start: i64,
        retention: store::Retention,
        keep: bool,
    ) -> Option<SessionGuard> {
        let store = Store::new(dir);
        let (tx, rx) = mpsc::channel();
        let log = Arc::clone(self);
        match std::thread::Builder::new()
            .name("activity-writer".into())
            .spawn(move || store::write_session(store, start, retention, keep, rx, &log))
        {
            Ok(writer) => {
                let mut window = self.window.lock().unwrap_or_else(|p| p.into_inner());
                window.writer = Some(tx);
                window.recording = keep;
                Some(SessionGuard {
                    log: Arc::clone(self),
                    writer: Some(writer),
                })
            }
            Err(error) => {
                self.storage_problem(&error.into());
                None
            }
        }
    }

    fn send(&self, command: store::WriteCommand) -> bool {
        let mut window = self.window.lock().unwrap_or_else(|p| p.into_inner());
        if let store::WriteCommand::Keep(keep) = &command {
            window.recording = *keep;
        }
        window
            .writer
            .as_ref()
            .is_some_and(|writer| writer.send(command).is_ok())
    }

    pub fn keep_between_sessions(&self, keep: bool) {
        if !self.send(store::WriteCommand::Keep(keep)) {
            self.storage_problem(&anyhow::anyhow!("the Activity writer is unavailable"));
        }
    }

    pub fn delete_saved(&self) -> anyhow::Result<mpsc::Receiver<Result<(), String>>> {
        let (tx, rx) = mpsc::channel();
        anyhow::ensure!(
            self.send(store::WriteCommand::Delete(tx)),
            "the Activity writer is unavailable"
        );
        Ok(rx)
    }

    fn storage_problem(&self, error: &anyhow::Error) {
        self.storage_notice(
            &format!("Could not save Activity history: {error:#}"),
            "Check the Activity folder and restart RPGT.",
        );
    }

    fn storage_notice(&self, detail: &str, next: &str) {
        eprintln!("{detail}");
        self.insert(
            ActivityEvent {
                time: store::now(),
                game: None,
                working_copy: None,
                kind: ActivityKind::Problem(Problem {
                    severity: Severity::Warning,
                    detail: detail.into(),
                    next: next.into(),
                    line: None,
                }),
            },
            false,
        );
    }

    pub fn push(&self, game: Option<GameRef>, kind: ActivityKind) {
        self.record(ActivityEvent {
            time: store::now(),
            game,
            working_copy: None,
            kind,
        });
    }

    fn record(&self, event: ActivityEvent) {
        self.insert(event, true);
    }

    pub fn from_events(events: Vec<ActivityEvent>) -> Self {
        let log = Self::new(events.len());
        for event in events {
            log.insert(event, false);
        }
        log
    }

    fn insert(&self, event: ActivityEvent, persist: bool) {
        let event = Arc::new(event);
        let mut window = self.window.lock().unwrap_or_else(|p| p.into_inner());
        if persist && window.recording {
            if let Some(writer) = &window.writer {
                if writer
                    .send(store::WriteCommand::Event(Arc::clone(&event)))
                    .is_err()
                {
                    // A stopped writer cannot accept future events. Report
                    // once and keep the live Activity view working.
                    window.writer = None;
                    eprintln!("Could not save Activity history: the writer stopped unexpectedly.");
                }
            }
        }
        if event.kind.category() == Category::Problem {
            window.problems += 1;
        }
        if let Some(game) = &event.game {
            if window.game_paths.insert(game.path.clone()) {
                window.games.push(game.clone());
            }
        }
        if window.events.len() == self.capacity {
            window.events.pop_front();
            window.dropped += 1;
        }
        if self.capacity != 0 {
            window.events.push_back(event);
        }
    }

    /// Read cumulative problems and newly seen games, including events that
    /// rolled out of the window before the drawer could poll them.
    pub fn session_progress(&self, known_games: usize) -> (u64, Vec<GameRef>) {
        let window = self.window.lock().unwrap_or_else(|p| p.into_inner());
        (
            window.problems,
            window.games.iter().skip(known_games).cloned().collect(),
        )
    }

    /// Poll an unfiltered page. Use a default cursor to start at session start.
    /// Only the requested Arc references are copied, even on a full ring.
    pub fn poll(&self, cursor: Cursor, limit: usize) -> Page {
        let window = self.window.lock().unwrap_or_else(|p| p.into_inner());
        let offset = cursor.0.saturating_sub(window.dropped) as usize;
        let events: Vec<_> = window
            .events
            .iter()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect();
        Page {
            next: Cursor(cursor.0.max(window.dropped) + events.len() as u64),
            dropped_total: window.dropped,
            missed: window.dropped.saturating_sub(cursor.0),
            events,
        }
    }

    pub fn query(&self, filter: &Filter<'_>) -> Vec<Arc<ActivityEvent>> {
        let needle = filter.text.to_lowercase();
        self.poll(Cursor::default(), self.capacity)
            .events
            .into_iter()
            .filter(|event| {
                filter.category.is_none_or(|c| c == event.kind.category())
                    && filter.game.is_none_or(|path| {
                        event.game.as_ref().is_some_and(|game| game.path == path)
                    })
                    && (needle.is_empty() || event.to_string().to_lowercase().contains(&needle))
            })
            .collect()
    }

    pub fn copy_text(&self, filter: &Filter<'_>) -> String {
        let mut text = String::new();
        for event in self.query(filter) {
            writeln!(text, "{event}").expect("writing to a String");
        }
        text
    }

    /// Save versioned JSON lines, each with a readable message as well as the
    /// structured event. Use create_new to preserve any existing file.
    pub fn save_to_file(&self, path: &Path) -> anyhow::Result<()> {
        let page = self.poll(Cursor::default(), self.capacity);
        let mut file = BufWriter::new(std::fs::File::create_new(path)?);
        serde_json::to_writer(
            &mut file,
            &serde_json::json!({"v": 1, "dropped": page.dropped_total}),
        )?;
        writeln!(file)?;
        for event in page.events {
            #[derive(Serialize)]
            struct Line<'a> {
                v: u8,
                text: String,
                event: &'a ActivityEvent,
            }
            serde_json::to_writer(
                &mut file,
                &Line {
                    v: 1,
                    text: event.to_string(),
                    event: &event,
                },
            )?;
            writeln!(file)?;
        }
        file.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translator_line_names_the_answer_constraint() {
        let event = |exact_count, free_length| {
            ActivityKind::Ai(AiEvent::Translator {
                model: "m".into(),
                quantization: None,
                source: TranslatorSource::Local,
                device: None,
                prompt_profile: Some("p".into()),
                exact_count,
                free_length,
            })
            .to_string()
        };
        assert!(event(true, false).ends_with("exact-count output on"));
        assert!(event(false, true).ends_with("array output, free length"));
        assert!(event(false, false).ends_with("exact-count output off"));
    }

    #[test]
    fn translator_records_from_before_the_mode_field_was_dropped_still_read() {
        let old = serde_json::json!({"action": "translator", "model": "m", "quantization": null,
            "source": "self_host", "device": null, "prompt_profile": null, "mode": "fast",
            "exact_count": true});
        assert!(matches!(
            serde_json::from_value::<AiEvent>(old).unwrap(),
            AiEvent::Translator {
                exact_count: true,
                free_length: false,
                ..
            }
        ));
    }

    #[test]
    fn readable_activity_messages_group_large_counts() {
        let scan = ActivityKind::App(AppEvent::ScanDone {
            positions: 3011,
            unique: 2000,
            already_translated: Some(1001),
            pending: Some(999),
            seconds: 2.5,
        });
        assert_eq!(scan.to_string(), "Scan: 3,011 locations · 2,000 unique lines · 2.5 s · 1,001 already translated · 999 to do");
        let response = ActivityKind::Ai(AiEvent::Response {
            id: 1,
            status: Some(200),
            seconds: 2.0,
            tokens_in: Some(1180),
            tokens_out: Some(4309),
            finish_reason: None,
        });
        assert!(response
            .to_string()
            .ends_with("1,180 tokens in · 4,309 tokens out"));
    }

    #[test]
    fn requests_and_server_starts_show_parallel_use_and_old_records_still_read() {
        let old = serde_json::json!({"action": "request", "id": 3, "batch_size": 8,
            "bytes": 900, "timeout_seconds": 600, "attempt": 1, "label": null});
        let old: AiEvent = serde_json::from_value(old).unwrap();
        assert!(matches!(
            old,
            AiEvent::Request {
                in_flight: None,
                ..
            }
        ));
        assert!(!serde_json::to_string(&old).unwrap().contains("in_flight"));
        let request = ActivityKind::Ai(AiEvent::Request {
            id: 4,
            batch_size: 8,
            bytes: 900,
            timeout_seconds: 600,
            attempt: 1,
            label: None,
            in_flight: Some(3),
        });
        assert!(request.to_string().ends_with("attempt 1 · 3 in flight"));
        let old = serde_json::json!({"action": "server_started", "port": 9, "backend": "CUDA"});
        let old: AppEvent = serde_json::from_value(old).unwrap();
        assert!(matches!(old, AppEvent::ServerStarted { slots: None, .. }));
        let started = ActivityKind::App(AppEvent::ServerStarted {
            port: 9,
            backend: "CUDA".into(),
            slots: Some(4),
        });
        assert_eq!(
            started.to_string(),
            "Managed server started · CUDA · port 9 · 4 slots"
        );
    }

    #[test]
    fn activity_session_excludes_unrelated_threads() {
        with_test_session(|log| {
            std::thread::spawn(|| {
                emit(None, || {
                    ActivityKind::App(AppEvent::ServerStopped { port: 12345 })
                });
            })
            .join()
            .unwrap();
            assert!(log.poll(Cursor::default(), usize::MAX).events.is_empty());
        });
        assert!(session().is_none());
    }

    #[test]
    fn hardware_note_is_informational_and_logged_once_per_change() {
        let dir = std::env::temp_dir().join(format!("rpgt-hardware-note-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let marker = dir.join("data").join("hardware-note.txt");
        let notes = |log: &ActivityLog| {
            log.query(&Filter::default())
                .iter()
                .map(|event| {
                    assert_eq!(event.kind.category(), Category::App);
                    event.kind.to_string()
                })
                .collect::<Vec<_>>()
        };
        with_test_session(|log| {
            let vulkan =
                "Vulkan detection unavailable: no driver. Using the CPU for managed local models.";
            hardware_note(&marker, vulkan);
            hardware_note(&marker, vulkan);
            assert_eq!(notes(log), [vulkan]);
            // A different state is noted; clearing it lets the first show again.
            hardware_note(&marker, "DXGI found no hardware adapters");
            hardware_note(&marker, "");
            assert!(!marker.exists());
            hardware_note(&marker, vulkan);
            assert_eq!(notes(log).len(), 3);
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saved_activity_log_with_legacy_diagnostics_events_reads_without_damage() {
        let root = crate::platform::tests::TestDir::new();
        let store = Store::new(&root.0);
        let id = "1700000000000-1";
        let log_dir = root.0.join("activity");
        std::fs::create_dir_all(&log_dir).unwrap();
        let started = serde_json::json!({
            "v": 1,
            "event": {
                "time": 1700000000000_i64,
                "game": null,
                "kind": {
                    "type": "app",
                    "event": { "action": "diagnostics_started", "visible": false }
                }
            }
        });
        let finished = serde_json::json!({
            "v": 1,
            "event": {
                "time": 1700000005000_i64,
                "game": null,
                "kind": {
                    "type": "app",
                    "event": {
                        "action": "diagnostics_finished",
                        "crashes": 0,
                        "missed": 3,
                        "overflow": 1,
                        "partial": true
                    }
                }
            }
        });
        std::fs::write(
            log_dir.join(format!("{id}.jsonl")),
            format!("{started}\n{finished}\n"),
        )
        .unwrap();

        let mut warnings = Warnings::default();
        let mut events = Vec::new();
        store
            .read_events(id, &mut warnings, |event| {
                events.push(event.kind.to_string());
                Ok(())
            })
            .unwrap();
        assert_eq!(
            warnings.message(),
            None,
            "legacy diagnostics events flagged log as damaged"
        );
        assert_eq!(
            events,
            [
                "Started headless diagnostics.",
                "Partial diagnostic report saved · Crashes: 0 · Missed text: 3 kinds · Overflow: 1",
            ]
        );
    }
}
