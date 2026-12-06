//! Translation run orchestration: scan, plan, request, verify, publish.
//!
//! The rules that matter here, and why:
//! * Every string that ends up in `pending` produces a result: a real
//!   translation, an explicitly marked partial, or a named failure. Nothing is
//!   dropped silently.
//! * A cached answer is reused only when it is *usable*; a cached answer that
//!   still holds source-language letters is a half-done job, so it is retried
//!   and the cache overwrites it when the better answer arrives.
//! * Batches stay within scene boundaries. Speakers and pronouns are metadata
//!   and never become part of the strings written to the game.

pub mod editor_outcomes;
mod guests;
pub(crate) mod plan;
mod progress;
pub(crate) mod publish;
mod request;
pub(crate) mod scan;
pub mod scan_memo;
pub(crate) mod scene;
mod verify;

pub use guests::Guests;
pub(crate) use guests::{Guest, TurnWait};
pub use plan::{adjacency_context, file_positions, group_pending, make_batches};
use plan::{dependencies_ready, BatchDependencies, BatchPrompt, SceneBatch};
pub(crate) use progress::Rank as SectionRank;
pub use progress::{
    section_map, sections_from_extraction, CurrentWork, Section, SectionProgress, Sections,
};
pub(crate) use scan::{session_lookahead, session_scan};
use verify::ShiftCounts;
pub(crate) use verify::{assess, assess_game_locations, assess_locations, assess_locations_for};
pub use verify::{check_batch_answer, CheckedAnswer, NO_FOREIGN_NOTE};

use crate::config::Settings;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use crate::activity::{self, ActivityKind, AppEvent, GameRef, Severity};
use crate::cache::TranslationCache;
use crate::characters;
use crate::codes::{codes_ok, mask_codes};
use crate::config;
use crate::detect::Game;
use crate::engine::{scan_cfg, EngineKind, ScanCfg};
use crate::lang::selection as language;

use crate::llm::{self, Llm};
use crate::runtime::{self, ManagedModel, PromptProfile};

use crate::telemetry::{self, log_error, log_pipeline_event};

/// The progress line while Translate asks the lookahead pass's plugin
/// text: "Preparing plugin text 340 / 1,200".
pub const LOOKAHEAD_STAGE: &str = "Preparing plugin text";

// ---------------------------------------------------------------------------
// Preflight: go / no-go before spending an hour on an endpoint
// ---------------------------------------------------------------------------

/// The language and samples of the model check before Translate: English,
/// unless the model's profile translates only from other languages into
/// `target` (a pair-specific model is checked in its own direction).
fn preflight_samples(llm: &Llm, target: &str) -> (String, [&'static str; 2]) {
    let english = || {
        let samples = runtime::preflight_samples("english").expect("English preflight samples");
        ("English".to_owned(), samples)
    };
    if llm.supports_pair("english", target) {
        return english();
    }
    runtime::TESTED_LANGUAGES
        .iter()
        .filter(|source| llm.supports_pair(source, target))
        .find_map(|source| {
            runtime::preflight_samples(source)
                .map(|samples| (llm::detect_display_name(source), samples))
        })
        .unwrap_or_else(english)
}

pub(crate) fn profile_preflight(llm: &Llm, target: &str) -> (bool, Vec<String>) {
    let (source, samples) = preflight_samples(llm, target);
    let source = source.as_str();
    let masked: Vec<_> = samples.iter().map(|sample| mask_codes(sample).0).collect();
    let (max_n, max_chars) = llm.batch_limits();
    let checked = (|| {
        let mut answers = Vec::new();
        for batch in make_batches(&masked, max_n, max_chars) {
            llm::note_next_call("preflight");
            answers.extend(llm.translate_batch(&batch, source, target, None, &[], &[], 0)?);
        }
        anyhow::ensure!(
            answers.len() == samples.len(),
            "wrong number of preflight translations"
        );
        anyhow::ensure!(
            !answers
                .iter()
                .any(|answer| crate::codes::is_request_wrapper(answer)),
            "model echoed the translation request wrapper"
        );
        anyhow::ensure!(
            samples
                .iter()
                .zip(&answers)
                .all(|(source, answer)| codes_ok(source, answer)),
            "control codes not preserved in preflight output"
        );
        Ok::<(), anyhow::Error>(())
    })();
    match checked {
        Ok(()) => (true, vec!["translation check: OK".into()]),
        Err(error) => (false, vec![format!("mini-translation failed: {error}")]),
    }
}

/// Probe the selected endpoint and try a short translation.
pub fn preflight(cfg: &Settings, log: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
    Llm::endpoint_preflight(cfg, log)
}

fn report_preflight(
    game: &Game,
    (ok, report): (bool, Vec<String>),
    seconds: f64,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<()> {
    for line in &report {
        log(&format!("  preflight: {line}"));
    }
    if !ok {
        let why = report.last().cloned().unwrap_or_else(|| "unknown".into());
        log_pipeline_event(
            "preflight",
            Some(&game.path.display().to_string()),
            Some(&game.title),
            Some(EngineKind::as_str(game.engine)),
            Some(json!({"report": report})),
            Some(seconds),
            false,
            Some(&why),
        );
        anyhow::bail!("Preflight failed - not starting translation: {why}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Glossary: proper names from the game's own database
// ---------------------------------------------------------------------------

/// Canonical proper-name terms for this game (actors, classes, enemies,
/// skills, items, weapons, armors). Consistent renderings of these are what
/// makes thousands of separately translated lines read as one game.
pub fn extract_glossary(g: &Game) -> Vec<String> {
    crate::engine::data_for(g).glossary(g)
}

// ---------------------------------------------------------------------------
// The pipeline
// ---------------------------------------------------------------------------

/// How a caller watches and stops a long-running job.
///
/// The CLI passes [`Ctl::silent`] and behaves exactly as it always did; the GUI
/// passes one wired to its event loop, which polls [`Progress::snapshot`] while
/// The UI signals cancellation through [`Ctl::cancel_trigger`]. Backends can
/// see that signal during a request. The pipeline checks it between rounds so
/// any replies already received can still be verified and cached.
#[derive(Clone, Default)]
pub struct Ctl {
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set while an Auto fix round is running when a newly seen screen line
    /// arrives in the queue: stops dispatching further background waves so the
    /// active wave drains and the seen line starts within one batch time.
    preempt: std::sync::Arc<std::sync::atomic::AtomicBool>,
    progress: std::sync::Arc<ProgressInner>,
    pub live_copy: Option<std::path::PathBuf>,
    /// Lines Auto fix wants first. A running Translate moves their
    /// batches forward between rounds, the way it does for the game's events.
    promote: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// A model switch asked for while the job runs (see [`Ctl::request_switch`]).
    switch: std::sync::Arc<std::sync::Mutex<Switch>>,
    /// The answers a run resumed after a model switch may ask for.
    resume: std::sync::Arc<std::sync::Mutex<Option<plan::Resume>>>,
    /// A play session's scan, reused by each Auto fix batch.
    pub scan: Option<std::sync::Arc<scan_memo::ScanMemo>>,
    /// Where on-screen lines were drawn, by source line: sent with them to
    /// the model (Auto fix).
    shown: std::sync::Arc<std::sync::Mutex<HashMap<String, crate::engine::mvmz::shown::Shown>>>,
    /// Gets each batch's checked answers before they are written to disk.
    pub(crate) answered: Option<std::sync::Arc<Answered>>,
    /// Running games, which go before the rest of a long job.
    pub guests: Option<std::sync::Arc<Guests>>,
    /// The model passed its check earlier in this session.
    pub(crate) model_checked: bool,
    /// The game was already recorded in the pair's game list earlier in this session.
    pub(crate) game_noted: bool,
    /// Simulated clock for checkpoint timing tests.
    #[cfg(test)]
    pub(crate) clock: Option<std::sync::Arc<dyn Fn() -> Instant + Send + Sync>>,
}

pub(crate) type Answered = dyn Fn(&TranslationCache) + Send + Sync;

/// Where a model switch is. The batches in flight always finish first.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Switch {
    #[default]
    None,
    /// The user chose another model: these are its settings and its name.
    Requested(Box<Settings>, String),
    /// The old model is stopped and the new one is starting.
    Switching(String),
    /// The new model could not start. Translate waits for another choice.
    Paused(String),
}

#[derive(Default)]
pub struct ProgressInner {
    stage: std::sync::Mutex<String>,
    pub done: std::sync::atomic::AtomicUsize,
    pub total: std::sync::atomic::AtomicUsize,
    pub translated: std::sync::atomic::AtomicUsize,
    pub failed: std::sync::atomic::AtomicUsize,
    waiting: AtomicUsize,
    parallelism: AtomicUsize,
    processed: AtomicUsize,
    pending: AtomicUsize,
    /// The game title's answer once it is cached, so the GUI can show it
    /// while the rest of the run is still going.
    title: std::sync::Mutex<Option<String>>,
    sections: std::sync::Mutex<Sections>,
    live_batch: AtomicUsize,
    guest_base: std::sync::Mutex<guests::Tally>,
    last_resource_check: std::sync::Mutex<Option<Instant>>,
}

impl ProgressInner {
    fn set_stage(&self, s: &str) {
        if let Ok(mut g) = self.stage.lock() {
            *g = s.to_string();
        }
    }
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub stage: String,
    pub done: usize,
    pub total: usize,
    pub translated: usize,
    pub failed: usize,
    pub parallelism: usize,
    pub processed: usize,
    pub pending: usize,
    pub title: Option<String>,
    pub sections: Sections,
}

/// The game page can observe a running Unity session without taking its worker's lock.
#[derive(Clone)]
pub struct LiveProgress(std::sync::Arc<ProgressInner>);

pub struct LiveBatch {
    pub id: usize,
    pub sections: Sections,
    pub failed: usize,
    pub parallelism: usize,
}

impl LiveProgress {
    pub fn read(&self) -> Option<LiveBatch> {
        use std::sync::atomic::Ordering::Relaxed;
        let sections = self.0.sections.try_lock().ok()?;
        sections.current.as_ref()?;
        Some(LiveBatch {
            id: self.0.live_batch.load(Relaxed),
            sections: sections.clone(),
            failed: self.0.failed.load(Relaxed),
            parallelism: self.0.parallelism.load(Relaxed),
        })
    }
}

pub(crate) struct RateLimitWait<'a>(&'a AtomicUsize);

impl Drop for RateLimitWait<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}

impl Ctl {
    pub fn silent() -> Self {
        Self::default()
    }

    fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(clock) = &self.clock {
            return clock();
        }
        Instant::now()
    }

    /// Skip the model check for this batch because the same translator, model,
    /// source and target already passed it in this session.
    pub fn set_model_checked(&mut self, checked: bool) {
        self.model_checked = checked;
    }

    /// Skip recording the game in the pair's game list because an earlier batch
    /// in this session already recorded it.
    pub fn set_game_noted(&mut self, noted: bool) {
        self.game_noted = noted;
    }

    /// A closure the GUI can keep and call from the UI thread to stop the job.
    pub fn cancel_trigger(&self) -> Box<dyn Fn() + Send + Sync> {
        let c = self.cancellation();
        Box::new(move || c.store(true, std::sync::atomic::Ordering::Relaxed))
    }

    pub fn cancellation(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.cancel.clone()
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Ask a running Auto fix round to stop dispatching further background
    /// waves so a newly seen screen line can start within one batch time.
    pub fn preempt(&self) {
        self.preempt
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn preempted(&self) -> bool {
        self.preempt.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Ask a running Translate to move these lines' batches forward.
    pub fn promote(&self, lines: impl IntoIterator<Item = String>) {
        self.promote
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .extend(lines);
    }

    /// Switch the running job to the model `cfg` selects. The request or
    /// batch in flight finishes on the old model; the remaining lines go to the
    /// new one. A later request replaces an earlier one.
    pub fn request_switch(&self, cfg: Settings, name: String) {
        *self.switch_state() = Switch::Requested(Box::new(cfg), name);
    }

    fn switch_state(&self) -> std::sync::MutexGuard<'_, Switch> {
        self.switch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn switch(&self) -> Switch {
        self.switch_state().clone()
    }

    pub(crate) fn set_switch(&self, state: Switch) {
        *self.switch_state() = state;
    }

    pub(crate) fn pause_switch(&self, message: String) {
        let mut state = self.switch_state();
        // A new selection can arrive before the failed startup is reported.
        if !matches!(*state, Switch::Requested(..)) {
            *state = Switch::Paused(message);
        }
    }

    pub(crate) fn start_switch(&self, current_name: String) -> Option<(Box<Settings>, String)> {
        let mut state = self.switch_state();
        let old = std::mem::take(&mut *state);
        match old {
            Switch::Requested(chosen, name) => {
                *state = Switch::Switching(name.clone());
                Some((chosen, name))
            }
            _ => {
                *state = Switch::Switching(current_name);
                None
            }
        }
    }

    /// Whether a requested model differs from the one `cfg` translates with.
    /// A request for the model already in use is dropped.
    pub(crate) fn switch_wanted(&self, cfg: &Settings) -> bool {
        let mut state = self.switch_state();
        match &*state {
            Switch::Requested(chosen, _) => {
                let wanted =
                    config::translator_identity(chosen) != config::translator_identity(cfg);
                if !wanted {
                    *state = Switch::None;
                }
                wanted
            }
            _ => false,
        }
    }

    /// The model switch is done once the new model is connected.
    fn switched(&self) {
        let mut state = self.switch_state();
        if matches!(*state, Switch::Switching(_)) {
            *state = Switch::None;
        }
    }

    pub(crate) fn clear_resume(&self) {
        self.set_resume(None);
    }

    fn set_resume(&self, lines: Option<plan::Resume>) {
        *self
            .resume
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = lines;
    }

    fn resume(&self) -> Option<plan::Resume> {
        self.resume
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Where these lines were drawn on screen, for their prompts. Replaces
    /// what an earlier batch set.
    pub(crate) fn set_shown(&self, lines: HashMap<String, crate::engine::mvmz::shown::Shown>) {
        *self
            .shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = lines;
    }

    fn shown_for(&self, line: &str) -> Option<crate::engine::mvmz::shown::Shown> {
        self.shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(line)
            .cloned()
    }

    fn take_promoted(&self) -> Vec<String> {
        std::mem::take(
            &mut *self
                .promote
                .lock()
                .unwrap_or_else(|error| error.into_inner()),
        )
    }

    /// Name the phase the job is in, in the words a person reading the bar
    /// would use. Public because a scan or an inject is not this module's work
    /// but has to report into the same bar.
    pub fn stage(&self, s: &str) {
        self.progress.set_stage(s);
    }

    pub(crate) fn rate_limit_wait(&self) -> RateLimitWait<'_> {
        self.progress.waiting.fetch_add(1, Relaxed);
        RateLimitWait(&self.progress.waiting)
    }

    /// Drive the bar from outside the batch loop — the scan and the inject walk
    /// files, not batches, and their progress is counted by [`crate::extract`]
    /// and `workdir::apply_with_progress` rather than by [`Ctl::bump`].
    ///
    /// `total` is clamped up to `done` because a caller counts its total from a
    /// list it builds itself and its steps from the walk that follows: when the
    /// walk finds a file the list did not contain, a bar that reads 12/9 is worse
    /// than one that simply fills up.
    pub fn set_progress(&self, done: usize, total: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        self.progress.done.store(done, Relaxed);
        self.progress.total.store(total.max(done), Relaxed);
    }

    /// Publish the translated game title the moment it is in the cache.
    pub(crate) fn set_title(&self, title: &str) {
        if let Ok(mut slot) = self.progress.title.lock() {
            *slot = Some(title.to_owned());
        }
    }

    pub fn bump(&self, done: usize, translated: usize, failed: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        self.progress.done.store(done, Relaxed);
        self.progress.translated.store(translated, Relaxed);
        self.progress.failed.store(failed, Relaxed);
    }

    fn batch_published(&self, rows: usize, done: usize, translated: usize, failed: usize) {
        self.progress.processed.fetch_add(rows, Relaxed);
        self.bump(done, translated, failed);
    }

    pub fn snapshot(&self) -> Snapshot {
        use std::sync::atomic::Ordering::Relaxed;
        let p = &self.progress;
        let switch = match self.switch() {
            Switch::Requested(_, name) | Switch::Switching(name) => {
                Some(format!("Switching to {name}…"))
            }
            Switch::Paused(message) => Some(message),
            Switch::None => None,
        };
        let (sections, live_failed) = self.sections();
        Snapshot {
            stage: if let Some(switch) = switch {
                switch
            } else if p.waiting.load(Relaxed) > 0 {
                "Waiting for rate limit".into()
            } else {
                p.stage.lock().map(|g| g.clone()).unwrap_or_default()
            },
            done: p.done.load(Relaxed),
            total: p.total.load(Relaxed),
            translated: p.translated.load(Relaxed),
            failed: p.failed.load(Relaxed) + live_failed,
            parallelism: p.parallelism.load(Relaxed),
            processed: p.processed.load(Relaxed),
            pending: p.pending.load(Relaxed),
            title: p.title.lock().map(|g| g.clone()).unwrap_or_default(),
            sections,
        }
    }

    fn sections(&self) -> (Sections, usize) {
        let mut sections = self
            .progress
            .sections
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let mut failed = 0;
        if let Some(guests) = self.guests.as_ref().and_then(|guests| guests.progress()) {
            let base = self
                .progress
                .guest_base
                .lock()
                .map(|base| *base)
                .unwrap_or_default();
            let completed = guests.finished.done.saturating_sub(base.done);
            if sections.progress.is_empty() {
                let active = guests
                    .active
                    .as_ref()
                    .is_some_and(|(sections, _)| !sections.progress.is_empty());
                if completed == 0 && !active {
                    return (sections, 0);
                }
                // Unity can borrow the model while this job is still reading its files.
                sections = Sections::with_sections([Section::OnScreen]);
            }
            let held = sections.count(Section::OnScreen);
            held.done += completed;
            held.total += completed;
            failed = guests.finished.failed.saturating_sub(base.failed);
            if let Some((active, active_failures)) = guests.active {
                if !active.progress.is_empty() {
                    failed += active_failures;
                }
                if let Some(incoming) = active
                    .progress
                    .iter()
                    .find(|p| p.section == Section::OnScreen)
                {
                    held.done += incoming.done;
                    held.total += incoming.total;
                }
                if active.current.is_some() {
                    sections.current = active.current;
                }
            }
        }
        (sections, failed)
    }

    pub(crate) fn live_progress(&self) -> LiveProgress {
        LiveProgress(self.progress.clone())
    }

    pub(crate) fn start_live_batch(&self) {
        if let Ok(mut slot) = self.progress.sections.lock() {
            use std::sync::atomic::Ordering::Relaxed;
            self.progress.live_batch.fetch_add(1, Relaxed);
            self.progress.failed.store(0, Relaxed);
            *slot = Sections::default();
        }
    }

    pub(crate) fn clear_current_section(&self) {
        if let Ok(mut slot) = self.progress.sections.lock() {
            slot.current = None;
        }
    }

    pub(crate) fn set_sections(&self, sections: &Sections) {
        if let Ok(mut slot) = self.progress.sections.lock() {
            slot.clone_from(sections);
        }
    }

    #[cfg(debug_assertions)]
    pub fn preview_progress(&self, sections: &Sections, processed: usize, pending: usize) {
        self.set_sections(sections);
        self.progress.processed.store(processed, Relaxed);
        self.progress.pending.store(pending, Relaxed);
    }
}

/// Scan and lookahead results captured during Translate so the immediately
/// following Inject step reuses them instead of re-scanning the game.
pub(crate) struct ReusableScan {
    pub(crate) extraction: crate::extract::Extraction<'static>,
    pub(crate) lookahead_pair: Option<(String, String)>,
    pub(crate) lookahead: BTreeSet<String>,
}

#[derive(Default)]
pub struct Stats {
    pub positions: usize,
    pub unique: usize,
    pub cached_before: usize,
    pub pending: usize,
    pub translated: usize,
    pub passthrough: usize,
    pub failed: Vec<String>,
    pub refused: Vec<String>,
    pub partial: Vec<String>,
    pub source_lang: String,
    pub target_lang: String,
    /// Unity has too little text to translate before the game runs.
    pub translate_during_play: bool,
    pub summary: Option<TranslationSummary>,
    /// The lines a model switch stopped the run before asking, for the next
    /// model. `None` when the run was not switched.
    pub remaining: Option<Vec<String>>,
    /// Whether this run recorded (or knew it had already recorded) the game in
    /// the pair's game list.
    pub(crate) game_noted: bool,
    /// Sources and drawn rows already published live during this run.
    pub(crate) live_published: publish::LivePublished,
    /// Sources from batches not started because a newly seen screen line
    /// preempted a multi-wave Auto fix round.
    pub(crate) deferred: HashSet<String>,
    /// Prepared Unity shipped snapshot kept in memory for injection within the same run.
    pub(crate) unity_shipped: Option<std::sync::Arc<crate::engine::unity::shipped::Snapshot>>,
    /// Scan and lookahead artifacts for the immediately following inject.
    pub(crate) reusable: Option<ReusableScan>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TranslationSummary {
    pub lines: usize,
    pub failed: usize,
    pub refused: usize,
    pub partial: usize,
    pub seconds: f64,
    pub scan_seconds: f64,
    pub connect_seconds: f64,
    pub preflight_seconds: f64,
    pub injection_seconds: Option<f64>,
    pub calls: usize,
    pub preflight_calls: usize,
    pub prompt_tokens: u64,
    pub cached_prompt_tokens: u64,
    pub completion_tokens: u64,
    pub prompt_seconds: f64,
    pub completion_seconds: f64,
    pub http_retries: usize,
    pub numbered_retries: usize,
    pub tail_retries: usize,
    pub splits: usize,
    pub single_requests: usize,
    pub loop_guard_retries: usize,
    #[serde(default)]
    pub batch_cap_hits: usize,
    pub tokenizer_requests: usize,
    pub tokenizer_seconds: f64,
    #[serde(default = "one")]
    pub parallelism: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_memory_limit: Option<String>,
    #[serde(default)]
    pub first_reply_code_lines: usize,
    #[serde(default)]
    pub first_reply_code_ok: usize,
    /// Batch answers re-asked alone as a possible neighbour's translation.
    #[serde(default)]
    pub shift_reasks: usize,
    /// Of those, re-asks that gave a different answer.
    #[serde(default)]
    pub shift_reasks_changed: usize,
}

fn one() -> usize {
    1
}

impl std::fmt::Display for TranslationSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let lines_per_minute = self.lines as f64 * 60.0 / self.seconds.max(f64::EPSILON);
        let calls_per_line = self.calls as f64 / self.lines.max(1) as f64;
        let elapsed = if self.seconds >= 60.0 {
            let seconds = self.seconds.round() as u64;
            format!("{}m {}s", seconds / 60, seconds % 60)
        } else {
            format!("{:.1}s", self.seconds)
        };
        write!(
            f,
            "{} lines in {elapsed} · {lines_per_minute:.0} lines/min · peak {} at a time · {calls_per_line:.2} calls/line · {} failed · {} partial",
            activity::format_count(self.lines), self.parallelism, self.failed, self.partial
        )?;
        if let Some(limit) = &self.slot_memory_limit {
            write!(f, " · {limit}")?;
        }
        if self.refused > 0 {
            write!(f, " · {} refused", self.refused)?;
        }
        write!(
            f,
            " · scan {:.1}s · connect {:.1}s · preflight {:.1}s ({} measured calls) · {} prompt tokens ({} cached, {:.1}s processing) · {} completion tokens",
            self.scan_seconds, self.connect_seconds, self.preflight_seconds, self.preflight_calls,
            self.prompt_tokens, self.cached_prompt_tokens, self.prompt_seconds, self.completion_tokens
        )?;
        if self.completion_seconds > 0.0 {
            write!(
                f,
                " ({:.0} tokens/s)",
                self.completion_tokens as f64 / self.completion_seconds
            )?;
        }
        if let Some(seconds) = self.injection_seconds {
            write!(f, " · injection {seconds:.1}s")?;
        }
        write!(
            f,
            " · {} HTTP retries · recovery {} numbered, {} tails, {} splits, {} single requests",
            self.http_retries,
            self.numbered_retries,
            self.tail_retries,
            self.splits,
            self.single_requests
        )?;
        if self.loop_guard_retries > 0 {
            write!(f, " · {} repetition retries", self.loop_guard_retries)?;
        }
        match self.batch_cap_hits {
            0 => (),
            1 => write!(f, " · 1 batch cap hit")?,
            hits => write!(f, " · {hits} batch cap hits")?,
        }
        if self.tokenizer_requests > 0 {
            write!(
                f,
                " · {} local tokenizations in {:.1}s",
                self.tokenizer_requests, self.tokenizer_seconds
            )?;
        }
        Ok(())
    }
}

impl TranslationSummary {
    pub(crate) fn publish(&self, g: &Game, log: &mut dyn FnMut(&str)) {
        log(&self.to_string());
        log_pipeline_event(
            "translation_summary",
            Some(&g.path.display().to_string()),
            Some(&g.title),
            Some(EngineKind::as_str(g.engine)),
            Some(json!(self)),
            Some(self.seconds),
            true,
            None,
        );
        activity::emit(Some(&GameRef::from(g)), || {
            ActivityKind::App(AppEvent::TranslationDone(Box::new(self.clone())))
        });
    }
}

impl Stats {
    pub fn already_in_language(&self) -> bool {
        language::same_language(&self.source_lang, &self.target_lang)
    }
}

pub fn folder_name(g: &Game) -> String {
    g.path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| g.path.display().to_string())
}

/// Note that this language pair now covers `g`, without letting the bookkeeping
/// fail the job it describes: the list answers "does this game have translated
/// content?", and a lost line in it is worth far less than a run whose answers
/// are already on disk.
pub fn note_game(src: &str, tgt: &str, g: &Game, log: &mut dyn FnMut(&str)) {
    let _ = note_game_checked(src, tgt, g, log);
}

fn note_game_checked(src: &str, tgt: &str, g: &Game, log: &mut dyn FnMut(&str)) -> bool {
    match crate::cache::note_game(src, tgt, &g.path) {
        Ok(()) => true,
        Err(e) => {
            log(&format!(
                "  (could not record this game in the pair's game list: {e})"
            ));
            false
        }
    }
}

/// Translate was pressed on `g` for this pair: the game belongs
/// under Translated from now on, even if the run stops before its first
/// answer. The mark lives in the pair's game list, so Clear translations
/// removes it with the cache. The start time only orders the list.
pub fn mark_started(src: &str, tgt: &str, g: &Game, log: &mut dyn FnMut(&str)) {
    note_game(src, tgt, g, log);
    let summaries = crate::library::scan_summary::directory();
    if let Err(e) = crate::library::scan_summary::note_started(&summaries, &g.path) {
        log(&format!(
            "  (could not record when this game was started: {e:#})"
        ));
    }
}

pub fn translate_game(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    limit: Option<usize>,
    again: bool,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<Stats> {
    translate_game_ctl(g, cfg, scancfg, limit, again, log, &Ctl::silent())
}

/// Translate the game, or re-translate it.
///
/// `again` selects the strings that already have a usable answer instead of
/// the ones that have none (see [`plan::select_pending`]); everything after the
/// selection is the same run, including the flush on cancel.
pub fn translate_game_ctl(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    limit: Option<usize>,
    again: bool,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
) -> anyhow::Result<Stats> {
    translate_game_with(
        g,
        cfg,
        scancfg,
        plan::Scope::Translate { again, limit },
        log,
        ctl,
        None,
        None,
    )
}

/// Use the managed translation pipeline and recovery ladder against a
/// benchmark's verified local server.
pub struct LabExecution {
    pub slots: usize,
    pub fixed_seed: Option<u32>,
    /// On-screen lines with the window class and scene that drew them, sent
    /// with their place the way Auto fix sends them.
    pub on_screen: Vec<(String, String, Option<String>)>,
    /// Screening a model whose preflight verdict is recorded separately.
    pub skip_preflight: bool,
}

/// A managed replay's outcome and every scene batch it sent, in order.
pub struct LabOutcome {
    pub stats: Stats,
    pub batches: Vec<crate::llm::LabBatch>,
}

pub fn translate_game_with_lab_profile(
    g: &Game,
    cfg: &mut Settings,
    endpoint: Option<&str>,
    model: &str,
    profile: &'static PromptProfile,
    execution: &LabExecution,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<LabOutcome> {
    anyhow::ensure!(
        (1..=64).contains(&execution.slots),
        "invalid lab slot count"
    );
    anyhow::ensure!(
        execution.fixed_seed.is_none() || execution.slots == 1,
        "fixed managed replays require one slot"
    );
    let scancfg = scan_cfg(cfg, g)?;
    let batches = crate::llm::LabBatchLog::default();
    let session = crate::runtime::ManagedSession::default();
    let mut connect = |cfg: &Settings, log: &mut dyn FnMut(&str)| {
        let mut llm = if let Some(endpoint) = endpoint {
            Llm::with_prompt_profile(cfg, endpoint, model, profile, log)?
        } else {
            let entry = crate::runtime::catalogue_model(model)?;
            anyhow::ensure!(
                entry.prompt_profile == profile.id
                    && profile.layout.server == crate::runtime::RequestServer::Ctranslate2
                    && execution.slots == 1,
                "CTranslate2 replay requires the catalogue profile and one request slot"
            );
            let model = session.ensure(
                &crate::config::app_dir(),
                model,
                &crate::runtime::Hardware::default(),
                true,
                |_| std::ops::ControlFlow::Continue(()),
            )?;
            connect_managed(cfg, &model, log)?
        };
        llm.set_lab_dispatch(execution.slots, execution.fixed_seed);
        llm.set_lab_skip_preflight(execution.skip_preflight);
        llm.set_lab_batch_log(batches.clone());
        Ok(llm)
    };
    let ctl = Ctl::silent();
    ctl.set_shown(
        execution
            .on_screen
            .iter()
            .filter_map(|(text, whence, scene)| {
                crate::engine::mvmz::shown::Shown::of(whence, scene.as_deref(), None)
                    .map(|shown| (text.clone(), shown))
            })
            .collect(),
    );
    let stats = translate_game_managed_lazy(
        g,
        cfg,
        scancfg.as_ref(),
        None,
        false,
        log,
        &ctl,
        profile,
        &mut connect,
        None,
    )?;
    let batches = std::mem::take(
        &mut *batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    Ok(LabOutcome { stats, batches })
}

type ManagedConnect<'a> = dyn FnMut(&Settings, &mut dyn FnMut(&str)) -> anyhow::Result<Llm> + 'a;

pub(crate) fn connect_managed(
    cfg: &Settings,
    model: &ManagedModel,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<Llm> {
    let llm = Llm::new_managed(cfg, model, log)?;
    let (name, _, device) = model.activity_identity();
    log(&format!("Using {name} on {device}"));
    llm.emit_translator_identity(Some(model));
    Ok(llm)
}

pub(crate) type CharacterJudge<'a> =
    dyn FnMut(&mut dyn FnMut(&str)) -> anyhow::Result<Option<Llm>> + 'a;

struct ManagedTranslation<'a> {
    profile: &'static PromptProfile,
    connect: &'a mut ManagedConnect<'a>,
    judge: Option<&'a mut CharacterJudge<'a>>,
}

/// Defer loading weights until the scan actually needs a model.
#[allow(clippy::too_many_arguments)]
pub(crate) fn translate_game_managed_lazy<'a>(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    limit: Option<usize>,
    again: bool,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
    profile: &'static PromptProfile,
    connect: &'a mut ManagedConnect<'a>,
    judge: Option<&'a mut CharacterJudge<'a>>,
) -> anyhow::Result<Stats> {
    translate_game_with(
        g,
        cfg,
        scancfg,
        plan::Scope::Translate { again, limit },
        log,
        ctl,
        Some(ManagedTranslation {
            profile,
            connect,
            judge,
        }),
        None,
    )
}

/// Translate only `only`, through the same scan, checks and recovery ladder as
/// a normal run. Auto fix uses it with the selected model for the lines the
/// player saw untranslated. A line in `only` that has gained a usable answer
/// in the meantime is not asked again, so an existing translation is never
/// replaced here.
#[allow(clippy::too_many_arguments)]
pub(crate) fn translate_only<'a>(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    only: &HashSet<String>,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
    managed: Option<(&'static PromptProfile, &'a mut ManagedConnect<'a>)>,
    shared_cache: Option<&mut TranslationCache>,
) -> anyhow::Result<Stats> {
    translate_game_with(
        g,
        cfg,
        scancfg,
        plan::Scope::Live(only),
        log,
        ctl,
        managed.map(|(profile, connect)| ManagedTranslation {
            profile,
            connect,
            judge: None,
        }),
        shared_cache,
    )
}

#[allow(clippy::too_many_arguments)]
fn translate_game_with(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    scope: plan::Scope<'_>,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
    managed: Option<ManagedTranslation<'_>>,
    shared_cache: Option<&mut TranslationCache>,
) -> anyhow::Result<Stats> {
    if let Some(guests) = ctl.guests.as_ref() {
        if let Ok(mut base) = ctl.progress.guest_base.lock() {
            *base = guests.completed();
        }
    }
    let game = activity::session().map(|_| GameRef::from(g));
    activity::for_game(game.as_ref(), || {
        let result = translate_game_inner(
            g,
            cfg,
            scancfg,
            scope,
            log,
            ctl,
            managed,
            shared_cache,
            game.as_ref(),
        );
        if let (Some(game), Err(err)) = (&game, &result) {
            activity::problem(
                Some(game),
                Severity::Error,
                &format!("{err:#}"),
                "ending the translation run",
            );
        }
        result
    })
}

#[allow(clippy::too_many_arguments)]
fn translate_game_inner(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    scope: plan::Scope<'_>,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
    managed: Option<ManagedTranslation<'_>>,
    shared_cache: Option<&mut TranslationCache>,
    game: Option<&GameRef>,
) -> anyhow::Result<Stats> {
    let _snapshot = crate::engine::snapshot::enter_for_game(g);
    let only = scope.selected();
    let again = scope.again();
    let _rate_limit_progress = llm::RateLimitProgress::install(ctl);
    let (managed_profile, mut managed_connect, judge) = match managed {
        Some(managed) => (Some(managed.profile), Some(managed.connect), managed.judge),
        None => (None, None, None),
    };
    let connect_seconds = std::cell::Cell::new(0.0);
    let mut connect = |log: &mut dyn FnMut(&str)| {
        let start = Instant::now();
        let result = if let Some(connect) = managed_connect.as_mut() {
            connect(cfg, log)
        } else {
            Llm::new(cfg, log)
        };
        if managed_profile.is_some() && result.is_ok() {
            ctl.switched();
        }
        connect_seconds.set(connect_seconds.get() + start.elapsed().as_secs_f64());
        result.map(|client| client.with_cancellation(ctl))
    };
    let session = telemetry::new_session();
    let _ = session;
    let gpath = g.path.display().to_string();
    if only.is_none() {
        // A stop during the scan must still leave the game started. Without a
        // known source yet, the pair is unknown until detection below.
        if let Ok(Some(src)) = language::effective_source_language(cfg, None, &g.path) {
            let tgt = cfg
                .translation
                .target_language
                .as_deref()
                .unwrap_or("English")
                .trim()
                .to_string();
            let refused =
                managed_profile.is_some_and(|profile| profile.pair_refusal(&src, &tgt).is_some());
            if !language::same_language(&src, &tgt) && !refused {
                mark_started(&src, &tgt, g, log);
            }
        }
    }
    ctl.stage("scanning");
    log(&format!(
        "Scanning game: {}",
        crate::platform::shown_path(&g.path)
    ));
    let t0 = Instant::now();
    let unity_scan = if only.is_none() && g.engine == crate::engine::EngineKind::Unity {
        crate::engine::unity::check_setting(g)?;
        // This needs no translator, and can take minutes.
        if let Some(guests) = &ctl.guests {
            guests.open();
        }
        let prepared = crate::engine::unity::shipped::prepare(g, cfg, ctl, log);
        if let Some(guests) = &ctl.guests {
            guests.close();
        }
        let snapshot = prepared?;
        Some(crate::engine::unity::Scan::from_snapshot(g, cfg, snapshot)?)
    } else {
        None
    };
    let scancfg = unity_scan
        .as_ref()
        .map_or(scancfg, |scan| scan as &dyn ScanCfg);
    let assets = g.assets();
    let scanner = scan::Scan { game: g, ctl };
    let scan::Scanned {
        mut ex,
        memo: memo_scan,
    } = scanner.run(
        cfg,
        scancfg,
        assets.as_ref(),
        ctl.scan.as_deref().filter(|_| scope.live()),
        log,
    )?;
    let detached_ex = ex.detached();
    // The files are read, and nothing is translated yet. A full bar would look
    // finished while the translator gets ready.
    ctl.set_progress(0, 0);
    log(&format!(
        "Scan complete: {} strings in {} locations, {} unique",
        ex.total(),
        ex.stats.len(),
        ex.unique.len()
    ));
    let scan_seconds = t0.elapsed().as_secs_f64();
    let positions = ex.total();
    let scanned = |unique, already_translated, pending| {
        activity::emit(game, || {
            ActivityKind::App(AppEvent::ScanDone {
                positions,
                unique,
                already_translated: Some(already_translated),
                pending: Some(pending),
                seconds: scan_seconds,
            })
        })
    };
    // Honor an explicit or previously detected source before using any model.
    let mut src = match unity_scan.as_ref().and_then(|scan| scan.shipped_source()) {
        Some(source) => source.to_owned(),
        None => language::effective_source_language(cfg, None, &g.path)?.unwrap_or_default(),
    };
    let tgt = cfg
        .translation
        .target_language
        .as_deref()
        .unwrap_or("English")
        .trim()
        .to_string();
    let mut llm = None;
    let mut endpoint_setup = Vec::new();
    if let Some(scan) = &unity_scan {
        if src.is_empty() {
            anyhow::ensure!(
                !scan.has_unselected_tables()
                    && crate::engine::unity::too_little_source_text(&ex.unique),
                "{}",
                language::PICK_SOURCE
            );
        }
        if src.is_empty() || (ex.unique.is_empty() && !language::same_language(&src, &tgt)) {
            scanned(ex.unique.len(), 0, 0);
            log(crate::flow::TRANSLATE_DURING_PLAY);
            return Ok(Stats {
                positions: ex.total(),
                unique: ex.unique.len(),
                source_lang: src,
                target_lang: tgt,
                translate_during_play: true,
                ..Stats::default()
            });
        }
    }
    if unity_scan.is_none()
        && language::game_chosen_source(cfg, None, &g.path).is_none()
        && language::source_language(cfg, None).is_empty()
        && !ex.unique.is_empty()
    {
        ctl.stage("detecting source language");
        log("Detecting source language...");
        let sample = crate::scriptcheck::source_sample(&ex.unique);
        // What play has shown of a Unity game may be a menu in the target
        // language, which says nothing about the rest.
        let partial = g.engine == crate::engine::EngineKind::Unity;
        let found = if partial {
            let mut others = ex.unique.clone();
            others.retain(|text| !crate::scriptcheck::written_in(text, &tgt));
            crate::scriptcheck::source_so_far(&others, &tgt)
        } else {
            crate::scriptcheck::identify_source(&sample)
        };
        if let Some(source) = found {
            if source != src {
                language::save_detected_source(&g.path, &source)?;
                src = source;
            }
            log(&format!("Source: {src} (detected locally)"));
        } else if crate::scriptcheck::lang_scripts(&src).is_none() {
            use language::PICK_SOURCE;
            let translation_only = if let Some(profile) = managed_profile {
                profile.translation_only
            } else {
                cfg.connection.endpoint_translation_only.unwrap_or(false)
                    || runtime::endpoint_translation_only(
                        cfg.connection.model.as_deref().unwrap_or(""),
                    )?
            };
            anyhow::ensure!(!translation_only, "{PICK_SOURCE}");
            let created = if managed_profile.is_some() {
                connect(log)
            } else {
                connect(&mut |line| endpoint_setup.push(line.to_owned()))
            }
            .map_err(|error| anyhow::anyhow!("{PICK_SOURCE} {error:#}"))?;
            if managed_profile.is_none() {
                if let Err(error) = created.health() {
                    report_preflight(g, (false, vec![error.to_string()]), 0.0, log)?;
                }
            }
            anyhow::ensure!(!created.translation_only()?, "{PICK_SOURCE}");
            src = created
                .detect_language(&sample)
                .map_err(|error| anyhow::anyhow!("{PICK_SOURCE} {error:#}"))?;
            anyhow::ensure!(
                crate::scriptcheck::lang_scripts(&src).is_some(),
                "{PICK_SOURCE}"
            );
            if !partial || !language::same_language(&src, &tgt) {
                language::save_detected_source(&g.path, &src)?;
            }
            log(&format!("Source: {src} (detected by the chat model)"));
            llm = Some(created);
        }
    }
    if language::same_language(&src, &tgt) {
        scanned(ex.unique.len(), 0, 0);
        log(&language::already_in_language(&tgt));
        return Ok(Stats {
            positions: ex.total(),
            unique: ex.unique.len(),
            source_lang: src,
            target_lang: tgt,
            ..Stats::default()
        });
    }
    // An empty source here means there is nothing to translate.
    let configured_profile = if managed_profile.is_some() {
        managed_profile
    } else {
        runtime::endpoint_prompt_profile(cfg.connection.model.as_deref().unwrap_or(""))?
    };
    if let Some(refusal) = configured_profile
        .filter(|_| !src.is_empty())
        .and_then(|profile| profile.pair_refusal(&src, &tgt))
    {
        anyhow::bail!(refusal);
    }
    if only.is_none() && !src.is_empty() {
        mark_started(&src, &tgt, g, log);
    }
    use crate::observe;
    let scan::Sources {
        queued,
        draws,
        replayed_draws,
        runtime,
        lookahead,
        lookahead_set,
        lookahead_for_inject,
        lookahead_files,
        lookahead_params,
    } = scanner.sources(
        cfg,
        &mut ex,
        assets.as_ref(),
        memo_scan.as_deref(),
        (&src, &tgt),
        only,
        log,
    )?;
    let unique: Vec<_> = ex.unique.iter().chain(&runtime).chain(&lookahead).collect();
    // Lines with no file to write: their answers must suit a drawn line.
    // Names a script compares are drawn only through the backstop.
    let display_only: BTreeSet<String> = runtime
        .union(&lookahead_set)
        .cloned()
        .chain(ex.backstop_names.iter().cloned())
        .collect();
    if unique.is_empty() {
        scanned(ex.unique.len(), 0, 0);
        return Ok(Stats {
            reusable: Some(ReusableScan {
                extraction: detached_ex,
                lookahead_pair: lookahead_for_inject
                    .as_ref()
                    .map(|_| (src.clone(), tgt.clone())),
                lookahead: lookahead_for_inject.unwrap_or_default(),
            }),
            ..Default::default()
        });
    }

    let trace_api = cfg.diagnostics.trace_api.unwrap_or(false);

    let mut owned_cache = None;
    let cache: &mut TranslationCache = match shared_cache {
        Some(cache) => cache,
        None => {
            let loaded = TranslationCache::for_game(&g.path, &src, &tgt)?;
            telemetry::log_cache_event(
                "load",
                &src,
                &tgt,
                None,
                Some(json!({"entries": loaded.len(), "path": loaded.path.display().to_string()})),
            );
            owned_cache.insert(loaded)
        }
    };
    let owned_scenes;
    let scenes: &[scene::Scene] = match &memo_scan {
        Some(scan) => scan.scenes(g)?,
        None => {
            owned_scenes = scene::assemble(g, &ex)?;
            &owned_scenes
        }
    };
    let started_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    let mut characters = match &memo_scan {
        Some(scan) => scan.characters(g, (&src, &tgt))?,
        None => characters::Index::new(g, (&src, &tgt), scenes, &ex.name_box_names)?,
    };
    let resume = ctl.resume();
    let plan::CachePlan {
        stale,
        stale_sources,
        location_flags,
        flags,
    } = plan::CachePlan::read(
        cache,
        &ex,
        &unique,
        scenes,
        &characters,
        &display_only,
        resume.as_ref(),
        scope.selected(),
    );
    let usable_flags: Vec<bool> = flags.iter().map(|f| f.0).collect();
    let reviewed_flags: Vec<bool> = flags.iter().map(|f| f.1).collect();
    let cached_before = usable_flags.iter().filter(|u| **u).count();
    scanned(unique.len(), cached_before, unique.len() - cached_before);
    let plan::Priority {
        sources: priority,
        resolved,
        runtime_pending,
    } = plan::Priority::from_queue(
        &unique,
        &flags,
        &runtime,
        &queued,
        replayed_draws,
        scope.selected(),
    );
    if !scope.live() {
        observe::clear_resolved(&g.path, &src, &tgt, &resolved)?;
        observe::enqueue_runtime(&g.path, &src, &tgt, &runtime_pending)?;
    }
    // Live fixes already publish those rows through the play session.
    if let Some(copy) = ctl.live_copy.as_deref().filter(|_| !scope.live()) {
        publish::Live {
            game: g,
            cfg,
            copy,
            extraction: &ex,
        }
        .backstop(cache, draws, &lookahead, &lookahead_set, log)?;
    }
    let plan::Selected {
        pending,
        title,
        ordinary,
        re_ask,
        left_alone,
    } = plan::Selection {
        scope,
        unique: &unique,
        usable_flags: &usable_flags,
        reviewed_flags: &reviewed_flags,
        stale_sources: &stale_sources,
        priority: &priority,
        resume: resume.as_ref(),
    }
    .run(plan::askable_title(g), cache);
    let no_answer = unique.len() - cached_before;
    let finish_queue = |cache: &TranslationCache, terms: &[&str]| -> anyhow::Result<()> {
        if priority.is_empty() || scope.live() {
            return Ok(());
        }
        let location_flags = assess_locations(cache, &ex, terms);
        let resolved = priority
            .iter()
            .filter(|&&text| {
                let (usable, reviewed) =
                    plan::assess_source(cache, &location_flags, text, display_only.contains(text));
                usable || reviewed
            })
            .map(|text| crate::rpgmaker::text_key(text))
            .collect();
        observe::clear_resolved(&g.path, &src, &tgt, &resolved)
    };
    if again {
        log(&format!(
            "Translating again: {} already-translated lines ({} had no answer, \
             {} left alone as reviewed)",
            re_ask, no_answer, left_alone
        ));
    } else {
        log(&format!(
            "Cache: {} cached, {} pending",
            cached_before,
            pending.len()
        ));
    }
    let mut stats = Stats {
        positions: ex.total(),
        unique: unique.len(),
        cached_before,
        pending: pending.len(),
        source_lang: src.clone(),
        target_lang: tgt.clone(),
        unity_shipped: unity_scan
            .as_ref()
            .and_then(crate::engine::unity::Scan::snapshot),
        reusable: Some(ReusableScan {
            extraction: detached_ex,
            lookahead_pair: lookahead_for_inject
                .as_ref()
                .map(|_| (src.clone(), tgt.clone())),
            lookahead: lookahead_for_inject.unwrap_or_default(),
        }),
        ..Default::default()
    };
    if pending.is_empty() {
        return Ok(stats);
    }

    // Gather everything that reads game data files (glossary and play order)
    // before releasing the scan snapshot, so the model phase holds zero parsed
    // data files in memory.
    let mut glossary_terms = match &memo_scan {
        Some(scan) => scan.glossary(g).to_vec(),
        None => extract_glossary(g),
    };
    let mut glossary_seen: HashSet<String> = glossary_terms.iter().cloned().collect();
    for term in ex.actor_names.iter().chain(&ex.name_box_names) {
        if !ex.script_literals.contains(term) && glossary_seen.insert(term.clone()) {
            glossary_terms.push(term.clone());
        }
    }
    let glossary_matcher = plan::GlossaryMatcher::new(&glossary_terms);
    let play_order = (g.engine.is_mv_mz() || (g.engine == EngineKind::VxAce && !scope.live()))
        .then(|| crate::engine::mvmz::play_order::PlayOrder::load(g))
        .flatten();
    crate::engine::snapshot::release_parsed_data();

    if managed_profile.is_none() {
        let price = config::active_connection(cfg)?.and_then(|profile| profile.price_per_million);
        let address = cfg.connection.api_url.as_deref().unwrap_or("");
        if price.is_some()
            || (!address.is_empty()
                && crate::connections::Privacy::for_address(address)
                    == crate::connections::Privacy::Internet)
        {
            let estimate = crate::connections::TokenEstimate::for_lines(
                pending.iter().map(String::as_str),
                cfg,
            );
            log(&estimate.label(price));
        }
    }

    if let Some(judge) = judge.filter(|_| characters.needs_inference() && !ctl.cancelled()) {
        // A managed session hosts one model. Complete the small character pass
        // before preparing the translator, then the same session swaps weights.
        drop(llm.take());
        ctl.stage("preparing characters");
        match judge(log) {
            Ok(Some(client)) => characters.prepare(
                Some(&client.with_cancellation(ctl)),
                || ctl.cancelled(),
                log,
            )?,
            Ok(None) => log("Character inference needs an installed general-purpose model."),
            Err(error) => log(&format!("Character judge unavailable: {error:#}")),
        }
    }

    // -- preflight: never start an hour of work on an endpoint that cannot do
    // the job -------------------------------------------------------------
    if ctl.cancelled() {
        anyhow::bail!("cancelled before translation started");
    }
    ctl.stage("getting the translator ready");
    let mut preflight_start = Instant::now();
    let mut preflight_calls = 0;
    let mut preflight_batch_cap_hits = 0;
    let verdict = if ctl.model_checked {
        (true, Vec::new())
    } else if managed_profile.is_some() {
        let client = match llm.as_ref() {
            Some(client) => client,
            None => llm.insert(connect(log)?),
        };
        preflight_start = Instant::now();
        client.start_measurement();
        let verdict = client.preflight(&tgt, log);
        if let Some(metrics) = client.take_measurement() {
            preflight_calls = metrics.http_attempts;
            preflight_batch_cap_hits = metrics.batch_cap_hits;
        }
        verdict
    } else {
        preflight(cfg, log)
    };
    let preflight_seconds = preflight_start.elapsed().as_secs_f64();
    report_preflight(g, verdict, preflight_seconds, log)?;
    for line in &endpoint_setup {
        log(line);
    }
    let llm = match llm {
        Some(client) => client,
        None => connect(log)?,
    };
    if managed_profile.is_none() {
        llm.emit_translator_identity(None);
        ctl.switched();
    }
    llm.start_measurement();
    if !glossary_terms.is_empty() {
        log(&format!(
            "Glossary: {} proper-name terms",
            glossary_terms.len()
        ));
    }
    ctl.stage("preparing characters");
    let judge = (!llm.translation_only()?).then_some(&llm);
    characters.prepare(judge, || ctl.cancelled(), log)?;

    let kept_names = characters.kept_names();
    let planner = plan::BatchPlanner {
        priority: &priority,
        lookahead: &lookahead_set,
        labels: &ex.name_box_names,
    };
    let plan::BatchPlan {
        batches,
        lookahead_total,
        joined,
    } = planner.run(plan::BatchInput {
        game: g,
        scenes,
        pending: &pending,
        stale: &stale,
        ordinary: &ordinary,
        lookahead_files: &lookahead_files,
        characters: &characters,
        glossary: &glossary_matcher,
        play_order: g.engine.is_mv_mz().then_some(play_order.as_ref()).flatten(),
        title: title.as_deref(),
        limits: llm.batch_limits(),
        with_context: !llm.retry_context("A").is_empty(),
    });
    if let Some((pieces, packed)) = joined {
        log(&format!(
            "Batches: joined {} scene batches into {} full requests",
            activity::format_count(pieces),
            activity::format_count(packed)
        ));
    }
    let lookahead_batch = |batch: &SceneBatch<'_>| planner.lookahead_batch(batch);
    let labels = |batch: &SceneBatch<'_>| planner.labels(batch);
    // A previous run's measured throughput makes the estimate honest.
    let est: Option<i64> = llm
        .profile
        .borrow()
        .measured
        .get("last_call")
        .and_then(|lc| {
            let n = lc.get("n").and_then(|v| v.as_i64()).unwrap_or(0);
            let secs = lc.get("seconds").and_then(|v| v.as_f64()).unwrap_or(0.0);
            if n > 0 && secs > 0.0 {
                Some(((secs / n as f64) * pending.len() as f64 / 60.0) as i64)
            } else {
                None
            }
        });
    log(&format!(
        "Translating {} strings in {} batches{}",
        pending.len(),
        batches.len(),
        est.map(|m| format!(", ~{m} min based on last run"))
            .unwrap_or_default()
    ));

    // The bar changes what it counts here: files read becomes batches asked, so
    // both halves are set together — a game with 312 data files and 40 batches
    // would otherwise read a progress of 312/40 until the first batch finished.
    ctl.progress.done.store(0, Relaxed);
    ctl.progress.total.store(batches.len(), Relaxed);
    let mut translated = 0usize;
    // Strings whose batch answer failed and had to be re-asked alone. Worth a
    // number in the log: each one is 1-6 extra API calls, and a run that reports
    // only its failures hides the calls it made to try to fix them.
    let mut re_asked = 0usize;
    let mut stopped = false;
    let mut switching = false;
    let mut processed = 0;
    let mut editor_outcomes = editor_outcomes::Run::default();

    let cooldown = llm.batch_cooldown();
    let mut dispatch = llm.dispatch_width();
    // Auto fix sends a few requests per run: they start at every slot the
    // server has instead of ramping up from one.
    if scope.live() {
        dispatch.start_wide();
    }
    let context = publish::Locations::new(game, &ex, title.as_deref(), &lookahead_set);
    let live = ctl.live_copy.as_deref().map(|copy| publish::Live {
        game: g,
        cfg,
        copy,
        extraction: &ex,
    });
    let publisher = publish::Batch {
        game: g,
        activity_game: game,
        locations: &context,
        location_flags: &location_flags,
        model: &llm.model,
        started_at: &started_at,
        scope,
        live: live.is_some(),
        answered: ctl.answered.as_deref(),
    };
    let request = request::Request {
        pair: (&src, &tgt),
        escape_scopes: &ex.escape_scopes,
    };
    let verify = verify::Verify {
        pair: (&src, &tgt),
        kept_names: &kept_names,
        runtime: &display_only,
    };
    let dependencies: Vec<_> = batches
        .iter()
        .map(|batch| BatchDependencies::new(batch, &characters, &glossary_matcher))
        .collect();
    ctl.progress.processed.store(0, Relaxed);
    ctl.progress
        .pending
        .store(batches.iter().map(|batch| batch.texts.len()).sum(), Relaxed);
    // While the game is played, its events move batches forward between
    // rounds. `order` is the dispatch sequence over `batches`; promotion only
    // permutes it, keeping every batch after the batches its prompt reads.
    let mut order: Vec<usize> = (0..batches.len()).collect();
    let mut section_run = progress::Run::new(
        &batches,
        &ex,
        g.engine,
        scope.live(),
        ctl,
        &lookahead_set,
        &lookahead_params,
    );
    if !scope.live() {
        let pending_set: HashSet<&str> = batches
            .iter()
            .flat_map(|batch| batch.texts.iter().map(String::as_str))
            .collect();
        let cached_sections =
            progress::sections_from_extraction(&ex, |text| !pending_set.contains(text));
        section_run.add_already_done(&cached_sections);
    }
    if title.is_some() && !scope.live() {
        section_run.title();
    }
    let fixed = |index: usize| {
        let batch = &batches[index];
        labels(batch) || batch.priority || batch.names
    };
    let mut play_priority = crate::engine::mvmz::play_events::Priority::new(
        batches
            .iter()
            .zip(&dependencies)
            .enumerate()
            .map(
                |(index, (batch, needs))| crate::engine::mvmz::play_events::Batch {
                    fixed: fixed(index),
                    maps: batch.maps(),
                    scenes: batch.scenes.clone(),
                    texts: &batch.texts,
                    reads: needs.reads.iter().copied().collect(),
                    writes: needs.writes.iter().copied().collect(),
                },
            )
            .collect(),
    );
    if !scope.live() {
        let ace_order = (g.engine == EngineKind::VxAce)
            .then_some(play_order.as_ref())
            .flatten();
        play_priority.reorder_by(&mut order[usize::from(title.is_some())..], |index| {
            let map =
                ace_order.and_then(|order| batches[index].file().map(|file| order.rank(file)));
            (!fixed(index), section_run.key(index), map, index)
        });
        play_priority.set_baseline(&order);
    }
    let mut play = ctl
        .live_copy
        .as_deref()
        .map(crate::engine::mvmz::play_events::Feed::new);
    let prior_speed = llm
        .profile
        .borrow()
        .measured
        .get("last_call")
        .and_then(|m| {
            let seconds = m.get("seconds")?.as_f64()?;
            (seconds > 0.0).then_some(m.get("n")?.as_f64()? / seconds)
        });
    section_run.working(order.first().copied(), &batches, scenes, cache, prior_speed);
    ctl.set_sections(&section_run.view);
    let mut done = 0;
    let mut lookahead_done = 0usize;
    let mut peak_width = 1;
    let mut first_reply_code_lines = 0;
    let mut first_reply_code_ok = 0;
    let mut shift = ShiftCounts::default();
    let translating_since = Instant::now();
    // Publish immediately during Auto fix and play-while-translating so live
    // rows reach the game as soon as each batch is checked; normal Translate
    // publishes strictly in scan order (docs/harness.md Decision 1).
    let publish_immediately = scope.live() || live.is_some();
    // Periodic shared-cache checkpoint interval for normal Translate (not a
    // user setting, per I6). Bounding full-cache rewrites to once per 10 s
    // avoids quadratic write amplification on large games (measured:
    // 103 full rewrites / ~49 MB written for a 0.94 MB cache on a 3,449-line
    // game at 1 s) while capping abrupt-crash loss to ~10 s of answers.
    const CACHE_CHECKPOINT_INTERVAL: Duration = Duration::from_secs(10);
    let mut last_checkpoint = ctl.now();
    let mut scene_checkpoint_done = 0;
    let mut scene_edits = BTreeMap::new();
    let pool_threads = dispatch.max_width().max(1);
    let pool = std::sync::Arc::new(crate::harness::WorkPool::new(dispatch.width()));
    let pending_jobs: std::sync::Mutex<HashMap<usize, (Llm, BatchPrompt)>> =
        std::sync::Mutex::new(HashMap::new());
    llm.set_work_pool(Some(std::sync::Arc::clone(&pool)));
    let loop_result = std::thread::scope(|threads| -> anyhow::Result<()> {
        struct ShutdownGuard<'a>(&'a crate::harness::WorkPool);
        impl Drop for ShutdownGuard<'_> {
            fn drop(&mut self) {
                self.0.shutdown();
            }
        }
        let _shutdown = ShutdownGuard(&pool);
        let (finished, replies) = std::sync::mpsc::channel();
        for _ in 0..pool_threads {
            let pool = std::sync::Arc::clone(&pool);
            let pending_jobs = &pending_jobs;
            let batches = &batches;
            let (context, request, verify) = (&context, &request, &verify);
            let finished = finished.clone();
            let run = llm::inherit_wire(move || {
                activity::for_game(game, || {
                    let _rate_limit_progress = llm::RateLimitProgress::install(ctl);
                    loop {
                        let (item, _guard) = pool.next_work();
                        match item {
                            crate::harness::PoolItem::Subtask(task) => task(),
                            crate::harness::PoolItem::Batch(index) => {
                                let (worker, prompt) = pending_jobs
                                    .lock()
                                    .expect("pending jobs lock")
                                    .remove(&index)
                                    .expect("queued batch job");
                                let scene_batch = &batches[index];
                                let result =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        let started = Instant::now();
                                        let requested = request.run(
                                            scene_batch,
                                            &worker,
                                            &prompt,
                                            || ctl.cancelled(),
                                            |reason| {
                                                context.request_failed(game, reason);
                                            },
                                        );
                                        let answers = verify.run(
                                            scene_batch,
                                            &worker,
                                            &prompt,
                                            requested,
                                            |idx, reason, answer| {
                                                context.rejected(
                                                    game,
                                                    scene_batch,
                                                    idx,
                                                    reason,
                                                    answer,
                                                );
                                            },
                                        );
                                        (worker, answers, started.elapsed().as_secs_f64())
                                    }));
                                let _ = finished.send((index, result));
                            }
                            crate::harness::PoolItem::Shutdown => break,
                        }
                    }
                });
            });
            #[cfg(test)]
            let run = activity::inherit_test_session(run);
            threads.spawn(run);
        }

        const LOOKAHEAD: usize = 64;
        let mut active: HashMap<usize, (usize, std::sync::Arc<std::sync::atomic::AtomicBool>)> =
            HashMap::new();
        let mut dispatched = vec![false; batches.len()];
        let mut published = vec![false; batches.len()];
        let mut undispatched = batches.len();
        let mut next_publish = 0usize;
        let mut completed: HashMap<usize, verify::VerifiedBatch> = HashMap::new();
        let mut observe = None;
        let mut pressure_epoch = 0;
        const RESOURCE_CHECK_INTERVAL: Duration = Duration::from_secs(2);
        let mut last_attention_check = Instant::now();
        let mut resource_check = false;
        let mut force_resource_check = false;

        #[allow(clippy::too_many_arguments)]
        let publish_one = |index: usize,
                           result: verify::VerifiedBatch,
                           cache: &mut TranslationCache,
                           log: &mut dyn FnMut(&str),
                           done: &mut usize,
                           processed: &mut usize,
                           lookahead_done: &mut usize,
                           translated: &mut usize,
                           re_asked: &mut usize,
                           scene_checkpoint_done: &mut usize,
                           last_checkpoint: &mut Instant,
                           scene_edits: &mut BTreeMap<String, crate::cache::SceneEdit>,
                           section_run: &mut progress::Run,
                           stats: &mut Stats,
                           editor_outcomes: &mut editor_outcomes::Run,
                           first_reply_code_lines: &mut usize,
                           first_reply_code_ok: &mut usize,
                           shift: &mut ShiftCounts,
                           published: &mut [bool],
                           order: &[usize],
                           next_publish: &mut usize|
         -> anyhow::Result<()> {
            let first_title = title.is_some() && *done == 0;
            let scene_batch = &batches[index];
            *first_reply_code_lines += result.first_reply_code_lines;
            *first_reply_code_ok += result.first_reply_code_ok;
            shift.reasked += result.shift.reasked;
            shift.changed += result.shift.changed;
            let batch = &scene_batch.texts;
            *processed += batch.len();
            if lookahead_batch(scene_batch) {
                *lookahead_done += batch.len();
            }
            let next = *done + 1;
            let now = ctl.now();
            if scene_edits.is_empty() {
                *scene_checkpoint_done = *done;
            }
            let checkpoint = if !publish_immediately {
                next < batches.len()
                    && now.saturating_duration_since(*last_checkpoint) >= CACHE_CHECKPOINT_INTERVAL
            } else {
                next.is_multiple_of(3) || next == batches.len()
            };
            // Bound pending scene edits to three batches without forcing a
            // full shared-cache rewrite: scene edits live in their own small
            // per-game overrides file.
            let publish_scene = if publish_immediately {
                true
            } else {
                checkpoint
                    || (next < batches.len()
                        && !scene_edits.is_empty()
                        && next - *scene_checkpoint_done >= 3)
            };
            let title_flush = title.as_deref().filter(|_| first_title);
            let outcome = publisher.run(
                scene_batch,
                result,
                cache,
                publish::Flush {
                    checkpoint,
                    title: title_flush,
                    scene_edits,
                    publish_scene,
                },
                log,
            )?;
            if checkpoint || title_flush.is_some() {
                *last_checkpoint = now;
            }
            if publish_scene {
                *scene_checkpoint_done = next;
            }
            if let Some(title) = &outcome.title {
                ctl.set_title(title);
            }
            if let Some(live) = &live {
                live.batch(cache, &outcome.live_answers, &mut stats.live_published, log)?;
            }
            *translated += outcome.translated;
            *re_asked += outcome.re_asked;
            stats.passthrough += outcome.passthrough;
            let failed_in_batch: HashSet<&str> = outcome
                .failed
                .iter()
                .chain(&outcome.partial)
                .chain(&outcome.refused)
                .map(String::as_str)
                .collect();
            section_run.finish(index, &batches[index].texts, &failed_in_batch);
            stats.failed.extend(outcome.failed);
            stats.partial.extend(outcome.partial);
            stats.refused.extend(outcome.refused);
            editor_outcomes.merge(outcome.editor_outcomes);
            published[index] = true;
            while *next_publish < order.len() && published[order[*next_publish]] {
                *next_publish += 1;
            }
            *done = next;
            ctl.batch_published(batch.len(), *done, *translated, stats.failed.len());
            log(&format!("  {done}/{} batches", batches.len()));
            Ok(())
        };

        while done < batches.len() {
            if !stopped && ctl.cancelled() {
                stopped = true;
                switching = false;
                log("  stopped by user - strings translated so far are already cached");
            } else if !stopped && !switching && ctl.switch_wanted(cfg) {
                switching = true;
                log("  model switch requested - the batches in flight finished on this model");
            }
            let guests = ctl.guests.as_ref().filter(|guests| guests.waiting());
            let preempted = scope.live() && ctl.preempted();
            if !stopped && !switching && !preempted && undispatched > 0 {
                if let Some(guests) = guests.filter(|_| active.is_empty()) {
                    // They may be waiting for lines that are done.
                    translated += publish::checkpoint(g, cache, &mut scene_edits, log)?;
                    last_checkpoint = ctl.now();
                    scene_checkpoint_done = done;
                    guests.serve(|| ctl.cancelled());
                }
                if active.is_empty() {
                    let due = ctl
                        .progress
                        .last_resource_check
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_none_or(|last| last.elapsed() >= RESOURCE_CHECK_INTERVAL);
                    if resource_check || force_resource_check || due {
                        if let Err(error) = llm.check_resources() {
                            publish::checkpoint(g, cache, &mut scene_edits, log)?;
                            std::mem::take(&mut editor_outcomes).publish(&g.path, &src, &tgt)?;
                            return Err(error);
                        }
                        resource_check = false;
                        force_resource_check = false;
                        *ctl.progress
                            .last_resource_check
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(Instant::now());
                    }
                } else if !resource_check
                    && last_attention_check.elapsed() >= Duration::from_millis(250)
                {
                    resource_check = llm.resources_need_attention();
                    last_attention_check = Instant::now();
                }
                // Check play events and promoted lines on every completion so
                // newly seen screen lines jump to the front without waiting for
                // slow in-flight batches to drain.
                {
                    use crate::engine::mvmz::{play_events, play_order};
                    let mut events = play.as_mut().map_or_else(Vec::new, play_events::Feed::read);
                    events.extend(
                        ctl.take_promoted()
                            .into_iter()
                            .map(play_events::Event::Line),
                    );
                    if !events.is_empty() {
                        let mut fixed_head = Vec::new();
                        let mut pending_tail = Vec::new();
                        for &idx in &order[next_publish..] {
                            if dispatched[idx] || published[idx] {
                                fixed_head.push(idx);
                            } else {
                                pending_tail.push(idx);
                            }
                        }
                        let visible = events.iter().filter_map(|event| match event {
                            play_events::Event::Line(text) => Some(text.as_str()),
                            _ => None,
                        });
                        section_run.promote(&pending_tail, &batches, &visible.collect());
                        let mut neighbours = |id| play_order::neighbours(g, id);
                        if let Some(moved) =
                            play_priority.absorb(events, &mut pending_tail, &mut neighbours)
                        {
                            let mut why = Vec::new();
                            if let Some(map) = moved.map {
                                why.push(format!("entered map {map}"));
                            }
                            if moved.lines > 0 {
                                let plural = if moved.lines == 1 { "" } else { "s" };
                                why.push(format!(
                                    "{} untranslated line{plural} on screen",
                                    moved.lines
                                ));
                            }
                            log(&format!(
                                "  Playing: {}; {} batches moved forward",
                                why.join(", "),
                                moved.moved
                            ));
                        }
                        order.truncate(next_publish);
                        order.extend(fixed_head);
                        order.extend(pending_tail);
                    }
                }
                // A retry can be sleeping while another worker finishes.
                // Apply pressure before giving that slot to another batch.
                if active
                    .values()
                    .any(|(epoch, pressure)| *epoch == pressure_epoch && pressure.load(Relaxed))
                {
                    dispatch.back_off();
                    pressure_epoch += 1;
                    observe = None;
                }
                // Let the worker that saw Retry-After finish and report
                // pressure before assigning new slots.
                let cooling_down = !active.is_empty()
                    && cooldown
                        .as_ref()
                        .and_then(|cooldown| cooldown.remaining())
                        .is_some();
                let refill = guests.is_none();
                if !resource_check && !cooling_down && (refill || active.is_empty()) {
                    let limit = llm.managed_slot_limit().unwrap_or(usize::MAX);
                    if dispatch.width() > limit {
                        dispatch.back_off();
                        pressure_epoch += 1;
                        observe = None;
                    }
                    let width = dispatch.width().min(limit);
                    let first_title = title.is_some() && done == 0;
                    let width = if first_title { 1 } else { width };
                    pool.set_limit(width);
                    let window_end = if first_title {
                        (next_publish + 1).min(order.len())
                    } else {
                        (next_publish + LOOKAHEAD).min(order.len())
                    };
                    let mut dispatched_now = Vec::new();
                    for pos in next_publish..window_end {
                        if active.len() >= width {
                            break;
                        }
                        let index = order[pos];
                        if dispatched[index] || published[index] {
                            continue;
                        }
                        let needs = &dependencies[index];
                        let earlier_ready = dependencies_ready(
                            needs,
                            (next_publish..pos)
                                .filter(|&j| !published[order[j]])
                                .map(|j| &dependencies[order[j]]),
                        );
                        if !earlier_ready
                            || !dependencies_ready(needs, active.keys().map(|&i| &dependencies[i]))
                        {
                            continue;
                        }
                        let scene_batch = &batches[index];
                        let worker = llm.batch_worker(cooldown.clone());
                        let pressure = worker.pressure_signal();
                        let prompt =
                            BatchPrompt::new(scene_batch, &characters, cache, &needs.terms, ctl);
                        pending_jobs
                            .lock()
                            .expect("pending jobs lock")
                            .insert(index, (worker, prompt));
                        active.insert(index, (pressure_epoch, pressure));
                        dispatched[index] = true;
                        undispatched -= 1;
                        dispatched_now.push(index);
                        pool.push_batch(index);
                    }
                    if let Some(&first_index) = dispatched_now.first() {
                        let speed = (processed != 0)
                            .then(|| processed as f64 / translating_since.elapsed().as_secs_f64())
                            .or(prior_speed);
                        section_run.working(Some(first_index), &batches, scenes, cache, speed);
                        ctl.set_sections(&section_run.view);
                        peak_width = peak_width.max(active.len());
                        ctl.progress.parallelism.store(active.len(), Relaxed);
                        if dispatched_now
                            .iter()
                            .any(|&index| lookahead_batch(&batches[index]))
                        {
                            ctl.stage(&format!(
                                "{LOOKAHEAD_STAGE} {} / {}",
                                crate::activity::format_count(lookahead_done),
                                crate::activity::format_count(lookahead_total)
                            ));
                        } else {
                            ctl.stage(&format!("batch {}/{}", done + 1, batches.len()));
                        }
                    }
                    if active.len() == dispatch.width() {
                        if observe.is_none() {
                            observe = Some((
                                Instant::now(),
                                0,
                                crate::harness::DispatchSample {
                                    width: dispatch.width(),
                                    rows: 0,
                                    output_chars: 0,
                                    failures: 0,
                                    elapsed: 0.0,
                                    request_seconds: 0.0,
                                    pressure: false,
                                },
                            ));
                        }
                    } else if refill {
                        observe = None;
                    }
                } else if refill {
                    observe = None;
                }
            }
            if active.is_empty() {
                // Drain any completed out-of-order batches before stopping so
                // accepted answers are never lost on Stop or model switch.
                if !completed.is_empty() {
                    let remaining_indices: Vec<usize> = order[next_publish..]
                        .iter()
                        .copied()
                        .filter(|idx| completed.contains_key(idx))
                        .collect();
                    for idx in remaining_indices {
                        if let Some(result) = completed.remove(&idx) {
                            publish_one(
                                idx,
                                result,
                                cache,
                                log,
                                &mut done,
                                &mut processed,
                                &mut lookahead_done,
                                &mut translated,
                                &mut re_asked,
                                &mut scene_checkpoint_done,
                                &mut last_checkpoint,
                                &mut scene_edits,
                                &mut section_run,
                                &mut stats,
                                &mut editor_outcomes,
                                &mut first_reply_code_lines,
                                &mut first_reply_code_ok,
                                &mut shift,
                                &mut published,
                                &order,
                                &mut next_publish,
                            )?;
                        }
                    }
                }
                if preempted && undispatched > 0 {
                    for (idx, batch) in batches.iter().enumerate() {
                        if !dispatched[idx] && !published[idx] {
                            stats.deferred.extend(batch.texts.iter().cloned());
                        }
                    }
                }
                break;
            }
            let (index, result) = replies
                .recv()
                .expect("active worker must report its result");
            let (worker_epoch, _) = active.remove(&index).expect("active worker");
            let (worker, result, seconds) =
                result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            let pressure = llm.absorb_worker(&worker);
            let batch_rows = batches[index].texts.len();
            let batch_output_chars: usize = result
                .answers
                .iter()
                .filter_map(|(answer, _, _)| answer.text())
                .map(|text| text.chars().count())
                .sum();
            let batch_failures = result
                .answers
                .iter()
                .filter(|(answer, _, _)| {
                    matches!(
                        answer,
                        CheckedAnswer::Failed(_)
                            | CheckedAnswer::Refused
                            | CheckedAnswer::Partial(_)
                    )
                })
                .count();

            if publish_immediately {
                publish_one(
                    index,
                    result,
                    cache,
                    log,
                    &mut done,
                    &mut processed,
                    &mut lookahead_done,
                    &mut translated,
                    &mut re_asked,
                    &mut scene_checkpoint_done,
                    &mut last_checkpoint,
                    &mut scene_edits,
                    &mut section_run,
                    &mut stats,
                    &mut editor_outcomes,
                    &mut first_reply_code_lines,
                    &mut first_reply_code_ok,
                    &mut shift,
                    &mut published,
                    &order,
                    &mut next_publish,
                )?;
            } else {
                completed.insert(index, result);
                while next_publish < order.len() {
                    let head = order[next_publish];
                    let Some(ready) = completed.remove(&head) else {
                        break;
                    };
                    publish_one(
                        head,
                        ready,
                        cache,
                        log,
                        &mut done,
                        &mut processed,
                        &mut lookahead_done,
                        &mut translated,
                        &mut re_asked,
                        &mut scene_checkpoint_done,
                        &mut last_checkpoint,
                        &mut scene_edits,
                        &mut section_run,
                        &mut stats,
                        &mut editor_outcomes,
                        &mut first_reply_code_lines,
                        &mut first_reply_code_ok,
                        &mut shift,
                        &mut published,
                        &order,
                        &mut next_publish,
                    )?;
                }
            }
            let current = active
                .keys()
                .copied()
                .min_by_key(|&index| (section_run.key(index), index))
                .or_else(|| {
                    order[next_publish..]
                        .iter()
                        .copied()
                        .find(|&idx| !dispatched[idx] && !published[idx])
                });
            let speed = processed as f64 / translating_since.elapsed().as_secs_f64();
            section_run.working(current, &batches, scenes, cache, Some(speed));
            ctl.set_sections(&section_run.view);

            if pressure {
                force_resource_check = true;
                if worker_epoch == pressure_epoch {
                    dispatch.back_off();
                    pressure_epoch += 1;
                }
                observe = None;
            } else if let Some((started, completed_samples, sample)) = &mut observe {
                *completed_samples += 1;
                sample.rows += batch_rows;
                sample.output_chars += batch_output_chars;
                sample.failures += batch_failures;
                sample.request_seconds += seconds;
                if *completed_samples == sample.width {
                    sample.elapsed = started.elapsed().as_secs_f64();
                    dispatch.observe(observe.take().expect("measurement").2);
                }
            }
        }
        Ok(())
    });
    llm.set_work_pool(None);
    loop_result?;
    section_run.view.current = None;
    ctl.set_sections(&section_run.view);
    if ctl.cancelled() {
        stopped = true;
        switching = false;
    }
    if !scope.live() || llm.profile.borrow().measured.get("last_call").is_none() {
        llm.note_throughput(processed, translating_since.elapsed().as_secs_f64());
    }
    if re_asked > 0 {
        log(&format!(
            "  {re_asked} string(s) had to be re-asked one at a time after their batch answer \
             failed validation"
        ));
    }
    let summarize = |stats: &Stats| {
        let metrics = llm.take_measurement().unwrap_or_default();
        TranslationSummary {
            lines: processed,
            parallelism: peak_width,
            slot_memory_limit: llm.managed_slot_memory_limit(),
            first_reply_code_lines,
            first_reply_code_ok,
            shift_reasks: shift.reasked,
            shift_reasks_changed: shift.changed,
            failed: stats.failed.len(),
            refused: stats.refused.len(),
            partial: stats.partial.len(),
            seconds: t0.elapsed().as_secs_f64(),
            scan_seconds,
            connect_seconds: connect_seconds.get(),
            preflight_seconds,
            injection_seconds: None,
            calls: metrics.http_attempts + preflight_calls,
            preflight_calls,
            prompt_tokens: metrics.prompt_tokens,
            cached_prompt_tokens: metrics.cached_prompt_tokens,
            completion_tokens: metrics.completion_tokens,
            prompt_seconds: metrics.prompt_seconds,
            completion_seconds: metrics.completion_seconds,
            http_retries: metrics.http_retries,
            numbered_retries: metrics.numbered_retries,
            tail_retries: metrics.tail_retries,
            splits: metrics.splits,
            single_requests: metrics.single_requests,
            loop_guard_retries: metrics.loop_guard_retries,
            batch_cap_hits: metrics.batch_cap_hits + preflight_batch_cap_hits,
            tokenizer_requests: metrics.tokenizer_requests,
            tokenizer_seconds: metrics.tokenizer_seconds,
        }
    };
    if stopped || switching {
        // Stop must never lose an answer: flush before returning, whatever the
        // periodic schedule had planned.
        translated += publish::checkpoint(g, cache, &mut scene_edits, log)?;
        editor_outcomes.publish(&g.path, &src, &tgt)?;
        finish_queue(cache, &kept_names)?;
        if switching && done < order.len() {
            let remaining = order[done..].iter().map(|&index| &batches[index]);
            ctl.set_resume(Some(plan::Resume::for_batches(remaining.clone())));
            stats.remaining = Some(
                remaining
                    .flat_map(|batch| batch.texts.iter().cloned())
                    .collect(),
            );
        }
        llm.save_profile();
        telemetry::log_cache_event(
            "flush",
            &src,
            &tgt,
            None,
            Some(json!({"entries": cache.len(), "reason": "stopped"})),
        );
        // The game was marked started before the first request, so a
        // stop keeps it under Translated whether or not anything was answered.
        stats.translated = translated;
        stats.summary = Some(summarize(&stats));
        return Ok(stats);
    }

    if stats.passthrough > 0 {
        log(&format!(
            "  {} string(s) deliberately kept as-is",
            stats.passthrough
        ));
    }
    if !stats.partial.is_empty() {
        log(&format!(
            "  {} string(s) still hold source-language words: kept the best attempt",
            stats.partial.len()
        ));
        let mut details = json!({"count": stats.partial.len(),
                                "source_language": src, "target_language": tgt});
        if trace_api {
            details["examples"] = json!(stats.partial.iter().take(20).collect::<Vec<_>>());
        }
        log_pipeline_event(
            "partial_translation",
            Some(&gpath),
            Some(&g.title),
            Some(EngineKind::as_str(g.engine)),
            Some(details),
            None,
            true,
            None,
        );
        log_error(
            "PartialTranslation",
            &format!(
                "{} string(s) still contain source-language text",
                stats.partial.len()
            ),
            Some(&gpath),
            Some(&g.title),
            "translate",
            None,
        );
    }
    translated += publish::checkpoint(g, cache, &mut scene_edits, log)?;
    editor_outcomes.publish(&g.path, &src, &tgt)?;
    finish_queue(cache, &kept_names)?;
    // The throughput the next run's estimate is built from, written once instead
    // of once per batch. Live batches skip rewriting providers.json every line.
    if !scope.live() {
        llm.save_profile();
    }
    telemetry::log_cache_event(
        "flush",
        &src,
        &tgt,
        None,
        Some(json!({"entries": cache.len()})),
    );
    // Both modes get here, and both earn the note: after a gap-filling run the
    // pair answers for this game's strings, and after a Translate again run it answers
    // for them better. Recorded after the flush, so the list can never name a
    // game whose answers are still only in memory.
    stats.game_noted = if ctl.game_noted {
        true
    } else {
        note_game_checked(&src, &tgt, g, log)
    };
    stats.translated = translated;
    stats.summary = Some(summarize(&stats));
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::plan::{fill_batches, join_group, select_pending};
    use super::verify::{walk_back_shifts, RowAnswer};
    use super::*;
    use crate::codes::{unmask, BatchLiterals};
    use serde_json::Map;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    /// Four lines; each row's own translation is `truth[row]`.
    fn shift_case() -> (Vec<String>, [&'static str; 4]) {
        (
            s(&[
                "門を開けてくれ。",
                "鍵はどこにある？",
                "北の塔で待っている。",
                "夜明けまでに戻れ。",
            ]),
            [
                "Open the gate for me.",
                "Where is the key?",
                "I'll wait in the north tower.",
                "Be back by dawn.",
            ],
        )
    }

    fn walk(
        sources: &[String],
        replies: [Option<&str>; 4],
        mut answers: Vec<RowAnswer>,
        truth: [&str; 4],
    ) -> (Vec<Option<String>>, usize, usize) {
        let mut literals = BatchLiterals::new(sources).with_answers(replies);
        let mut shift = ShiftCounts::default();
        // The first pass re-asks the rows the model's own array marked.
        for (idx, answer) in answers.iter_mut().enumerate() {
            if literals.shifted(idx) && !answer.1 {
                *answer = (CheckedAnswer::Translated(truth[idx].into()), true, 0);
                shift.reasked += 1;
                shift.changed += usize::from(replies[idx] != Some(truth[idx]));
            }
        }
        walk_back_shifts(&mut literals, &mut answers, &mut shift, |idx, _| {
            (CheckedAnswer::Translated(truth[idx].into()), true, 0)
        });
        (
            answers.iter().map(|(answer, _, _)| answer.text()).collect(),
            shift.reasked,
            shift.changed,
        )
    }

    fn batch(text: &str) -> RowAnswer {
        (CheckedAnswer::Translated(text.into()), false, 0)
    }

    #[test]
    fn a_pair_specific_model_refuses_another_pair_before_it_is_loaded() {
        if std::env::var_os("RPGMRT_PAIR_REFUSAL_CHILD").is_none() {
            let home =
                std::env::temp_dir().join(format!("rpgt-pair-refusal-{}", std::process::id()));
            std::fs::create_dir_all(&home).unwrap();
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "pipeline::tests::a_pair_specific_model_refuses_another_pair_before_it_is_loaded",
                ])
                .env("RPGMRT_PAIR_REFUSAL_CHILD", "1")
                .env("RPGMRT_HOME", &home)
                .output()
                .unwrap();
            let _ = std::fs::remove_dir_all(&home);
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("1 passed"), "{said}");
            return;
        }
        let dir = crate::config::app_dir().join("game");
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::create_dir_all(dir.join("js")).unwrap();
        std::fs::write(dir.join("js/rmmz_core.js"), "// engine stub").unwrap();
        let events = json!({"events": [null, {"pages": [{"list": [
            {"code": 401, "parameters": ["こんにちは"]}
        ]}]}]});
        std::fs::write(dir.join("data/Map001.json"), events.to_string()).unwrap();
        let game = crate::detect::Game::detect(dir.to_str().unwrap()).unwrap();
        let profile = runtime::prompt_profile("plamo-3-translate-0-8b").unwrap();
        for (source, target) in [("Japanese", "French"), ("English", "Japanese")] {
            let mut cfg = crate::config::defaults();
            cfg.insert("source_language".into(), source.into());
            cfg.insert("target_language".into(), target.into());
            let scan = scan_cfg(&cfg, &game).unwrap();
            let mut connect = |_: &Settings, _: &mut dyn FnMut(&str)| -> anyhow::Result<Llm> {
                panic!("the model must not be loaded for a pair it does not translate")
            };
            let error = translate_game_managed_lazy(
                &game,
                &mut cfg,
                scan.as_ref(),
                None,
                false,
                &mut |_| {},
                &Ctl::silent(),
                profile,
                &mut connect,
                None,
            )
            .err()
            .unwrap()
            .to_string();
            assert!(
                error.contains(&format!(
                    "translates only Japanese → English, not {source} → {target}"
                )),
                "{error}"
            );
        }
    }

    #[test]
    fn a_pair_specific_model_is_preflighted_in_its_own_direction() {
        let cfg = crate::config::defaults();
        let client = |id: &str| {
            Llm::with_prompt_profile(
                &cfg,
                "http://127.0.0.1:12345",
                "fixture",
                crate::runtime::prompt_profile(id).unwrap(),
                &mut |_| {},
            )
            .unwrap()
        };
        let (source, samples) = preflight_samples(&client("plamo-3-translate-0-8b"), "English");
        assert_eq!(source, "Japanese");
        assert!(samples
            .iter()
            .all(|sample| sample.contains(|c: char| !c.is_ascii())));
        assert_eq!(
            preflight_samples(&client("index-translate-2b"), "Spanish").0,
            "English"
        );
    }

    #[test]
    fn a_dropped_row_is_walked_back_to_where_the_shift_began() {
        // Exact count: the model skipped row 1, so rows 1 and 2 carry the
        // next row's translation and the last slot repeats the one before.
        // Only the last row fails its checks and is re-asked alone.
        let (sources, truth) = shift_case();
        let replies = [
            Some(truth[0]),
            Some(truth[2]),
            Some(truth[3]),
            Some("Be back by dawn!"),
        ];
        let answers = vec![
            batch(truth[0]),
            batch(truth[2]),
            batch(truth[3]),
            (CheckedAnswer::Translated(truth[3].into()), true, 0),
        ];
        let (finals, reasked, changed) = walk(&sources, replies, answers, truth);
        assert_eq!(finals, truth.map(|text| Some(text.to_owned())));
        // The model's own array already showed the near-duplicate pair (2, 3).
        // Each pass then walks one row further back.
        assert_eq!((reasked, changed), (2, 2));
    }

    #[test]
    fn a_blank_last_slot_reveals_the_shift_only_after_its_re_ask() {
        let (sources, truth) = shift_case();
        let replies = [Some(truth[0]), Some(truth[2]), Some(truth[3]), Some("")];
        let answers = vec![
            batch(truth[0]),
            batch(truth[2]),
            batch(truth[3]),
            (CheckedAnswer::Translated(truth[3].into()), true, 0),
        ];
        let (finals, reasked, changed) = walk(&sources, replies, answers, truth);
        assert_eq!(finals, truth.map(|text| Some(text.to_owned())));
        assert_eq!((reasked, changed), (2, 2));
    }

    #[test]
    fn aligned_batches_are_not_re_asked() {
        let (sources, truth) = shift_case();
        let answers = truth.iter().map(|text| batch(text)).collect();
        let (finals, reasked, _) = walk(&sources, truth.map(Some), answers, truth);
        assert_eq!(finals, truth.map(|text| Some(text.to_owned())));
        assert_eq!(reasked, 0);
    }

    #[test]
    fn batches_respect_both_limits() {
        let strs = s(&["a", "b", "c", "d"]);
        assert_eq!(make_batches(&strs, 2, 1000).len(), 2);
        let long = s(&["xxxxxxxxxx", "yyyyyyyyyy", "z"]);
        let bs = make_batches(&long, 10, 15);
        assert_eq!(bs.len(), 2);
        // The second batch starts a fresh character budget, so "z" rides along
        // with the string that opened it.
        assert_eq!(bs[1], s(&["yyyyyyyyyy", "z"]));
    }

    fn piece(file: &'static str, scene: usize, texts: &[&str], names: bool) -> SceneBatch<'static> {
        SceneBatch {
            texts: s(texts),
            lines: vec![None; texts.len()],
            local: vec![false; texts.len()],
            contexts: Vec::new(),
            priority: false,
            names,
            group: Some("Conversation"),
            files: vec![Some(file); texts.len()],
            scenes: vec![Some(scene); texts.len()],
        }
    }

    fn fill(pieces: Vec<SceneBatch<'static>>, reads: &[(&str, &str)]) -> Vec<SceneBatch<'static>> {
        fill_batches(
            pieces,
            (4, 30),
            |batch| batch.names,
            |batch, idx| {
                reads
                    .iter()
                    .filter(|(line, _)| *line == batch.texts[idx])
                    .map(|(_, name)| (*name).to_owned())
                    .collect()
            },
        )
    }

    #[test]
    fn small_scenes_and_scene_tails_fill_each_request_in_order() {
        // One-line events, a five-line scene split 4 + 1 and a two-line
        // scene: before, five requests with 1, 1, 4, 1 and 2 lines.
        let pieces = vec![
            piece("Map001.json", 0, &["a"], false),
            piece("Map001.json", 1, &["b"], false),
            piece("Map002.json", 2, &["c1", "c2", "c3", "c4"], false),
            piece("Map002.json", 2, &["c5"], false),
            piece("Map003.json", 3, &["d1", "d2"], false),
            piece("Map003.json", 4, &["e1", "e2", "e3"], false),
        ];
        let packed = fill(pieces, &[]);
        let texts: Vec<_> = packed.iter().map(|batch| batch.texts.clone()).collect();
        // The four-line conversation keeps its request to itself; small
        // pieces fill each other's room, in order, splitting where needed.
        assert_eq!(
            texts,
            [
                s(&["a", "b"]),
                s(&["c1", "c2", "c3", "c4"]),
                s(&["c5", "d1", "d2", "e1"]),
                s(&["e2", "e3"])
            ]
        );
        // Each line keeps its own file and scene for promotion.
        assert_eq!(packed[0].scenes, [Some(0), Some(1)]);
        assert_eq!(packed[2].maps(), [2, 3]);
        assert_eq!(packed[2].file(), Some("Map002.json"));
    }

    #[test]
    fn dialogue_scenes_share_requests_but_fields_keep_to_themselves() {
        assert_eq!(join_group("Conversation"), join_group("Common event"));
        assert_eq!(join_group("Plugin dialogue"), "dialogue");
        assert_ne!(
            join_group("Items · description"),
            join_group("Conversation")
        );
        assert_ne!(
            join_group("Items · description"),
            join_group("Skills · description")
        );
        assert_ne!(join_group("Choice branch"), join_group("Conversation"));
    }

    #[test]
    fn filling_stops_at_a_kind_change_the_character_limit_and_a_name_it_needs() {
        let pieces = vec![
            piece("Actors.json", 0, &["Mara"], true),
            // Dialogue never joins a name request.
            piece("Map001.json", 1, &["hello"], false),
            // This line's prompt reads the name the previous request writes.
            piece("Map001.json", 2, &["x"], false),
            piece("Map001.json", 3, &["y"], false),
            piece("Map001.json", 4, &["Mara, wait"], false),
            // Thirty characters is the limit.
            piece("Map002.json", 5, &["zzzzzzzzzzzzzzzzzzzzzzzzz"], false),
        ];
        let packed = fill(pieces, &[("x", "hello")]);
        let texts: Vec<_> = packed.iter().map(|batch| batch.texts.clone()).collect();
        assert_eq!(
            texts,
            [
                s(&["Mara"]),
                s(&["hello"]),
                s(&["x", "y", "Mara, wait"]),
                s(&["zzzzzzzzzzzzzzzzzzzzzzzzz"]),
            ]
        );
    }

    #[test]
    fn a_batch_waits_for_earlier_name_writes_but_independent_batches_can_overlap() {
        let batch =
            |reads: &'static [&'static str], writes: &'static [&'static str]| BatchDependencies {
                reads: reads.iter().copied().collect(),
                writes: writes.iter().copied().collect(),
                terms: Vec::new(),
            };
        let requests = [
            batch(&[], &["Mara"]),
            batch(&["Inez"], &["Ready?"]),
            batch(&["Mara"], &["Lead the way."]),
            batch(&[], &["Keep watch."]),
        ];
        assert!(dependencies_ready(&requests[1], &requests[..1]));
        assert!(!dependencies_ready(&requests[2], &requests[..2]));
        assert!(dependencies_ready(&requests[2], [&requests[1]]));
        assert!(dependencies_ready(&requests[3], [&requests[2]]));
    }

    #[test]
    fn adjacency_reads_both_ways() {
        let lst = s(&["one", "two", "three", "four", "five"]);
        let ctx = adjacency_context(&lst, 2);
        assert!(ctx.starts_with("before: one / two"), "{ctx}");
        assert!(ctx.contains("after: four / five"));
        // edges do not panic
        assert!(adjacency_context(&lst, 0).starts_with("after:"));
        assert!(adjacency_context(&lst, 4).starts_with("before:"));
    }

    #[test]
    fn masking_round_trips_through_the_batch_path() {
        let original = "\\C[3]\\N[1]\\V[2]";
        let (masked, tokens) = mask_codes(original);
        assert_eq!(masked, "§1§§2§§3§");
        let back = unmask(&masked, &tokens).unwrap();
        assert_eq!(back, original);
        assert!(codes_ok(original, &back));
    }

    #[test]
    fn groups_keep_file_order() {
        let mut pos = HashMap::new();
        pos.insert("a1".to_string(), ("A.json".to_string(), 0usize));
        pos.insert("a2".to_string(), ("A.json".to_string(), 1usize));
        pos.insert("b1".to_string(), ("B.json".to_string(), 0usize));
        let pending = s(&["a1", "b1", "a2"]);
        let groups = group_pending(&pending, &pos);
        assert_eq!(groups[0].0, "A.json");
        assert_eq!(groups[0].1, s(&["a1", "a2"]));
        assert_eq!(groups[1].0, "B.json");
    }

    /// The gap-filling run is byte-for-byte the run that existed before the
    /// again mode did — the mirror only ever adds the already-answered half,
    /// and never a string a person signed off.
    #[test]
    fn again_selects_the_mirror_and_leaves_reviewed_text_alone() {
        //              answered, needs work / answered + reviewed / gap /
        //              answered, not reviewed / gap that a reviewer never saw
        let usable = [true, true, false, true, false];
        let reviewed = [false, true, true, false, false];
        assert_eq!(select_pending(&usable, &reviewed, false), vec![4]);
        assert_eq!(select_pending(&usable, &reviewed, true), vec![0, 3, 4]);
        // Nothing usable and nothing reviewed: the two modes agree, so an
        // "again" tick on an untouched game cannot do something surprising.
        let empty = [false, false];
        let none = [false, false];
        assert_eq!(
            select_pending(&empty, &none, true),
            select_pending(&empty, &none, false)
        );
    }

    /// One lookup answers both halves of the question, including the two cases
    /// that are easy to get wrong: a person's `reviewed` mark rescues an entry
    /// that still holds source-language letters, and an empty stored answer is
    /// no answer at all even when it is marked.
    #[test]
    fn one_lookup_says_whether_an_entry_is_usable_and_reviewed() {
        let mut c = TranslationCache::at(
            std::env::temp_dir().join(format!("rpgt-assess-{}.json", std::process::id())),
            "Japanese",
            "English",
        )
        .unwrap();
        c.put("こんにちは", "Hello");
        let mut kept = Map::new();
        kept.insert("reviewed".into(), json!(true));
        kept.insert("confidence".into(), json!(0.2));
        c.put_with_meta("さようなら", "さようなら", kept);
        c.put_with_meta("おはよう", "", Map::new());

        assert_eq!(
            assess(c.get_with_meta("こんにちは"), "こんにちは"),
            (true, false)
        );
        assert_eq!(
            assess(c.get_with_meta("さようなら"), "さようなら"),
            (true, true)
        );
        assert_eq!(
            assess(c.get_with_meta("おはよう"), "おはよう"),
            (false, false)
        );
        assert_eq!(assess(c.get_with_meta("未登録"), "未登録"), (false, false));
        // Review still permits a deliberate unchanged answer.
        assert_eq!(
            assess(c.get_with_meta("さようなら"), "さようなら"),
            (true, true)
        );
    }
    #[test]
    fn legacy_non_echoes_stay_cached_and_reviewed_entries_are_never_pending() {
        let original = "The guard is still asleep.";
        let older = "The night watch has not woken up.";
        assert!(!crate::scriptcheck::translation_ok(
            original, older, "English", "Spanish"
        ));
        assert_eq!(assess(Some((older, &Map::new())), original), (true, false));

        let metadata = json!({"reviewed": true, "partial": true});
        let reviewed = assess(Some(("Ir", metadata.as_object().unwrap())), "Go %1");
        assert_eq!(reviewed, (false, true));
        assert!(select_pending(&[reviewed.0], &[reviewed.1], false).is_empty());
        assert!(select_pending(&[reviewed.0], &[reviewed.1], true).is_empty());
    }

    #[test]
    fn cache_retries_same_script_echoes_and_marked_partials() {
        let mut cache = TranslationCache::at(
            std::env::temp_dir().join(format!("rpgt-assess-es-{}.json", std::process::id())),
            "English",
            "Spanish",
        )
        .unwrap();
        let original = "Wait inside until the storm has passed.";
        cache.put(original, original);
        assert_eq!(
            assess(cache.get_with_meta(original), original),
            (false, false)
        );
        let translated = "Espera dentro hasta que pase la tormenta.";
        cache.put_with_meta(
            original,
            translated,
            json!({"partial": true, "confidence": 1.0})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert_eq!(
            assess(cache.get_with_meta(original), original),
            (false, false)
        );
        cache.put(original, translated);
        assert_eq!(
            assess(cache.get_with_meta(original), original),
            (true, false)
        );
    }

    #[test]
    fn check_resources_is_rate_limited_to_once_per_two_seconds_in_busy_loop() {
        use crate::llm::backend::{
            Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
        };
        use crate::provider::Profile;
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        #[derive(Clone)]
        struct ResourceCountingBackend {
            checks: Arc<AtomicUsize>,
            replies: Arc<AtomicUsize>,
        }

        impl Backend for ResourceCountingBackend {
            fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
                BackendCaps {
                    output: StructuredOutput::RootSchema,
                    judgment: None,
                    template_options: false,
                    max_parallel_requests: 1,
                    context_window: Some(4096),
                    streaming: Some(false),
                    sampling: Some(false),
                    batch_of_lines: true,
                    conversation: false,
                    tokenizer: false,
                }
            }

            fn fork(&self) -> Box<dyn Backend> {
                Box::new(self.clone())
            }

            fn request_address(&self, _: &Profile) -> String {
                "resource-counting-fixture".into()
            }

            fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
                (true, Vec::new())
            }

            fn check_resources(&self) -> anyhow::Result<()> {
                self.checks.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }

            fn translate(
                &self,
                _: &Profile,
                _: BackendRequest<'_>,
                _: u64,
            ) -> anyhow::Result<BackendResponse> {
                let n = self.replies.fetch_add(1, Ordering::SeqCst) + 1;
                let answer = serde_json::to_string(&[format!("Translated line {n}")]).unwrap();
                Ok(BackendResponse {
                    status: 200,
                    raw: String::new(),
                    retry_after: None,
                    answer: Some(answer),
                })
            }
        }

        let dir = crate::platform::tests::TestDir::new();
        let game_dir = dir.0.clone();
        let data_dir = game_dir.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(game_dir.join("js")).unwrap();
        std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
        std::fs::write(
            data_dir.join("System.json"),
            serde_json::to_string(&json!({
                "gameTitle": "テストゲーム",
                "terms": { "basic": [], "commands": [], "params": [], "messages": {} }
            }))
            .unwrap(),
        )
        .unwrap();
        let nonce = dir
            .0
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("run");
        let list: Vec<serde_json::Value> = (1..=12)
            .map(|i| {
                json!({
                    "code": 401,
                    "indent": 0,
                    "parameters": [format!("テスト会話の文章その{i}（{nonce}）です。")]
                })
            })
            .collect();
        std::fs::write(
            data_dir.join("Map001.json"),
            serde_json::to_string(&json!({
                "displayName": "村",
                "events": [null, {
                    "id": 1,
                    "name": "EV001",
                    "pages": [{ "list": list }]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            data_dir.join("MapInfos.json"),
            serde_json::to_string(&json!([null, {"id": 1, "name": "Map001"}])).unwrap(),
        )
        .unwrap();
        std::fs::write(game_dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();

        let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
        let mut cfg = Settings::default();
        cfg.insert("source_language".into(), json!("Japanese"));
        cfg.insert("target_language".into(), json!("English"));
        cfg.insert("batch_strings".into(), json!(1));
        cfg.insert("parallel_requests".into(), json!(1));
        cfg.insert("characters".into(), json!(false));

        let checks = Arc::new(AtomicUsize::new(0));
        let replies = Arc::new(AtomicUsize::new(0));
        let backend = ResourceCountingBackend {
            checks: Arc::clone(&checks),
            replies: Arc::clone(&replies),
        };
        let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
        let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
            Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
        };
        let managed = ManagedTranslation {
            profile,
            connect: &mut connect,
            judge: None,
        };
        let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
        let ctl = Ctl::silent();
        let started = Instant::now();
        let stats = translate_game_inner(
            &game,
            &mut cfg,
            scancfg.as_ref(),
            plan::Scope::Translate {
                again: true,
                limit: None,
            },
            &mut |_| {},
            &ctl,
            Some(managed),
            None,
            None,
        )
        .unwrap();
        assert!(
            replies.load(Ordering::SeqCst) >= 10,
            "expected at least 10 sequential batches, got {} (translated={})",
            replies.load(Ordering::SeqCst),
            stats.translated
        );
        // One check at the start, then at most one per 2 s of the run, however
        // slow the test machine is; never one per batch.
        let allowed = 1 + (started.elapsed().as_secs() / 2) as usize;
        let checks = checks.load(Ordering::SeqCst);
        assert!(
            checks >= 1 && checks <= allowed && checks < replies.load(Ordering::SeqCst),
            "check_resources ran {checks} times for {} batches (allowed {allowed})",
            replies.load(Ordering::SeqCst)
        );
    }

    fn parse_batch_rows(user: &str) -> Option<Vec<String>> {
        let arr = serde_json::from_str::<serde_json::Value>(user.lines().last()?).ok()?;
        arr.as_array()?
            .iter()
            .map(|item| {
                item.as_str()
                    .or_else(|| item.get("t").and_then(serde_json::Value::as_str))
                    .map(str::to_owned)
            })
            .collect()
    }

    #[test]
    fn lookahead_dispatches_independent_batches_around_dependency_and_publishes_in_scan_order() {
        use crate::llm::backend::{
            Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
        };
        use crate::provider::Profile;
        use std::sync::{Arc, Condvar, Mutex};

        const NAME_A: &str = "ミリア";
        const LINE_B: &str = "ミリアが扉を開けた。";
        const LINE_C: &str = "空がとても青い。";
        const LINE_D: &str = "風が静かに吹く。";

        #[derive(Default)]
        struct Shared {
            started: Vec<String>,
            a_finished: bool,
            b_saw_alice: bool,
            b_started_before_a_finished: bool,
            c_and_d_ran_during_a: bool,
        }

        #[derive(Clone)]
        struct LookaheadBackend {
            shared: Arc<(Mutex<Shared>, Condvar)>,
        }

        impl Backend for LookaheadBackend {
            fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
                BackendCaps {
                    output: StructuredOutput::RootSchema,
                    judgment: None,
                    template_options: false,
                    max_parallel_requests: 4,
                    context_window: Some(4096),
                    streaming: Some(false),
                    sampling: Some(false),
                    batch_of_lines: true,
                    conversation: false,
                    tokenizer: false,
                }
            }
            fn dispatch_width(&self, _: &BackendCaps) -> crate::harness::DispatchWidth {
                crate::harness::DispatchWidth::managed(vec![1, 2, 4])
            }
            fn fork(&self) -> Box<dyn Backend> {
                Box::new(self.clone())
            }
            fn request_address(&self, _: &Profile) -> String {
                "lookahead-fixture".into()
            }
            fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
                (true, Vec::new())
            }
            fn translate(
                &self,
                _: &Profile,
                request: BackendRequest<'_>,
                _: u64,
            ) -> anyhow::Result<BackendResponse> {
                let messages = request.body["messages"].as_array().unwrap();
                let system = messages[0]["content"].as_str().unwrap_or("");
                let user = messages[1]["content"].as_str().unwrap_or("");
                let row = parse_batch_rows(user).unwrap();
                let src = row[0].clone();
                let (lock, cvar) = &*self.shared;
                let answer = if src == NAME_A {
                    let mut state = lock.lock().unwrap();
                    state.started.push(src);
                    cvar.notify_all();
                    // Wait until BOTH independent batches C and D have started while A is running.
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while !(state.started.iter().any(|s| s == LINE_C)
                        && state.started.iter().any(|s| s == LINE_D))
                    {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        let (g, _) = cvar.wait_timeout(state, remaining).unwrap();
                        state = g;
                    }
                    state.c_and_d_ran_during_a = state.started.iter().any(|s| s == LINE_C)
                        && state.started.iter().any(|s| s == LINE_D);
                    state.a_finished = true;
                    cvar.notify_all();
                    "Milia"
                } else if src == LINE_B {
                    let mut state = lock.lock().unwrap();
                    state.started.push(src);
                    if !state.a_finished {
                        state.b_started_before_a_finished = true;
                    }
                    state.b_saw_alice = system.contains("Milia");
                    cvar.notify_all();
                    "Milia opened the door."
                } else if src == LINE_C {
                    let mut state = lock.lock().unwrap();
                    state.started.push(src);
                    cvar.notify_all();
                    "The sky is very blue."
                } else if src == LINE_D {
                    let mut state = lock.lock().unwrap();
                    state.started.push(src);
                    cvar.notify_all();
                    "The wind blows quietly."
                } else {
                    "Other translated line."
                };
                Ok(BackendResponse {
                    status: 200,
                    raw: String::new(),
                    retry_after: None,
                    answer: Some(serde_json::to_string(&[answer]).unwrap()),
                })
            }
        }

        let dir = crate::platform::tests::TestDir::new();
        let game_dir = dir.0.clone();
        let data_dir = game_dir.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(game_dir.join("js")).unwrap();
        std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
        std::fs::write(
            data_dir.join("System.json"),
            serde_json::to_string(&json!({
                "gameTitle": "",
                "terms": { "basic": [], "commands": [], "params": [], "messages": {} }
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            data_dir.join("Actors.json"),
            serde_json::to_string(&json!([null, {
                "id": 1, "name": NAME_A, "nickname": "", "profile": ""
            }]))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            data_dir.join("Map001.json"),
            serde_json::to_string(&json!({
                "displayName": "",
                "events": [null, {
                    "id": 1,
                    "name": "EV001",
                    "pages": [{ "list": [
                        {"code": 401, "indent": 0, "parameters": [LINE_B]},
                        {"code": 401, "indent": 0, "parameters": [LINE_C]},
                        {"code": 401, "indent": 0, "parameters": [LINE_D]},
                        {"code": 0, "indent": 0, "parameters": []}
                    ]}]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            data_dir.join("MapInfos.json"),
            serde_json::to_string(&json!([null, {"id": 1, "name": ""}])).unwrap(),
        )
        .unwrap();
        std::fs::write(game_dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();

        let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
        let mut cfg = Settings::default();
        cfg.insert("source_language".into(), json!("Japanese"));
        cfg.insert("target_language".into(), json!("English"));
        cfg.insert("batch_strings".into(), json!(1));
        cfg.insert("parallel_requests".into(), json!(4));
        cfg.insert("characters".into(), json!(false));

        let shared = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let backend = LookaheadBackend {
            shared: Arc::clone(&shared),
        };
        let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
        let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
            Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
        };
        let managed = ManagedTranslation {
            profile,
            connect: &mut connect,
            judge: None,
        };
        let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
        let publish_order = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_published = Arc::new(Mutex::new(HashSet::<String>::new()));
        let order_cb = Arc::clone(&publish_order);
        let seen_cb = Arc::clone(&seen_published);
        let mut ctl = Ctl::silent();
        ctl.answered = Some(Arc::new(move |cache: &TranslationCache| {
            let mut order = order_cb.lock().unwrap();
            let mut seen = seen_cb.lock().unwrap();
            for key in [NAME_A, LINE_B, LINE_C, LINE_D] {
                if cache.get(key).is_some() && seen.insert(key.to_owned()) {
                    order.push(key.to_owned());
                }
            }
        }));
        translate_game_inner(
            &game,
            &mut cfg,
            scancfg.as_ref(),
            plan::Scope::Translate {
                again: true,
                limit: None,
            },
            &mut |_| {},
            &ctl,
            Some(managed),
            None,
            None,
        )
        .unwrap();

        let state = shared.0.lock().unwrap();
        assert!(
            state.c_and_d_ran_during_a,
            "independent batches C and D must run while A is in flight; started={:?}",
            state.started
        );
        assert!(
            !state.b_started_before_a_finished,
            "dependent batch B must wait for A to finish"
        );
        assert!(
            state.b_saw_alice,
            "dependent batch B must see A's published glossary term in its prompt"
        );
        let published = publish_order.lock().unwrap();
        assert_eq!(
            *published,
            vec![NAME_A, LINE_B, LINE_C, LINE_D],
            "results must publish in scan order even when C and D finish first"
        );
    }

    #[test]
    fn failing_rows_in_one_batch_retry_in_parallel_on_shared_pool() {
        use crate::llm::backend::{
            Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
        };
        use crate::provider::Profile;
        use std::sync::{Arc, Condvar, Mutex};

        #[derive(Default)]
        struct RetryState {
            in_flight: usize,
            peak: usize,
        }

        #[derive(Clone)]
        struct ParallelRetryBackend {
            state: Arc<(Mutex<RetryState>, Condvar)>,
        }

        impl Backend for ParallelRetryBackend {
            fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
                BackendCaps {
                    output: StructuredOutput::RootSchema,
                    judgment: None,
                    template_options: false,
                    max_parallel_requests: 4,
                    context_window: Some(4096),
                    streaming: Some(false),
                    sampling: Some(false),
                    batch_of_lines: true,
                    conversation: false,
                    tokenizer: false,
                }
            }
            fn dispatch_width(&self, _: &BackendCaps) -> crate::harness::DispatchWidth {
                crate::harness::DispatchWidth::managed(vec![1, 2, 4])
            }
            fn fork(&self) -> Box<dyn Backend> {
                Box::new(self.clone())
            }
            fn request_address(&self, _: &Profile) -> String {
                "parallel-retry-fixture".into()
            }
            fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
                (true, Vec::new())
            }
            fn translate(
                &self,
                _: &Profile,
                request: BackendRequest<'_>,
                _: u64,
            ) -> anyhow::Result<BackendResponse> {
                let messages = request.body["messages"].as_array().unwrap();
                let user = messages[1]["content"].as_str().unwrap_or("");
                if let Some(rows) = parse_batch_rows(user) {
                    if rows.len() == 8 {
                        // Return 4 valid translations and 4 untranslated echoes so those 4 rows retry.
                        let reply: Vec<String> = rows
                            .iter()
                            .enumerate()
                            .map(|(i, src)| {
                                if i < 4 {
                                    src.clone()
                                } else {
                                    format!("Valid English line number {i}.")
                                }
                            })
                            .collect();
                        return Ok(BackendResponse {
                            status: 200,
                            raw: String::new(),
                            retry_after: None,
                            answer: Some(serde_json::to_string(&reply).unwrap()),
                        });
                    }
                }
                // Single-line retry: wait until all 4 retries overlap on the shared pool.
                let (lock, cvar) = &*self.state;
                {
                    let mut st = lock.lock().unwrap();
                    st.in_flight += 1;
                    st.peak = st.peak.max(st.in_flight);
                    cvar.notify_all();
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while st.peak < 4 {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        let (g, _) = cvar.wait_timeout(st, remaining).unwrap();
                        st = g;
                    }
                    st.in_flight -= 1;
                }
                Ok(BackendResponse {
                    status: 200,
                    raw: String::new(),
                    retry_after: None,
                    answer: Some("Retried English translation.".into()),
                })
            }
        }

        let dir = crate::platform::tests::TestDir::new();
        let game_dir = dir.0.clone();
        let data_dir = game_dir.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(game_dir.join("js")).unwrap();
        std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
        std::fs::write(
            data_dir.join("System.json"),
            serde_json::to_string(&json!({
                "gameTitle": "",
                "terms": { "basic": [], "commands": [], "params": [], "messages": {} }
            }))
            .unwrap(),
        )
        .unwrap();
        let lines = [
            "地下室の扉を開けてください。",
            "古い鍵を机の上で見つけた。",
            "森の奥から風が吹いてくる。",
            "明日の朝にまた出発しよう。",
            "宿屋で少し休むことにした。",
            "道具屋で薬を三つ買った。",
            "橋の向こうに小さな村がある。",
            "星空がとてもきれいに見えた。",
        ];
        // Give each line its own event (scene) so promoting line 9 moves its scene
        // strictly ahead of line 8's scene.
        let mut events: Vec<serde_json::Value> = vec![serde_json::Value::Null];
        for (i, line) in lines.iter().enumerate() {
            events.push(json!({
                "id": i + 1,
                "name": format!("EV{:03}", i + 1),
                "pages": [{ "list": [
                    {"code": 401, "indent": 0, "parameters": [line]},
                    {"code": 0, "indent": 0, "parameters": []}
                ]}]
            }));
        }
        std::fs::write(
            data_dir.join("Map001.json"),
            serde_json::to_string(&json!({
                "displayName": "",
                "events": events
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            data_dir.join("MapInfos.json"),
            serde_json::to_string(&json!([null, {"id": 1, "name": ""}])).unwrap(),
        )
        .unwrap();
        std::fs::write(game_dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();

        let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
        let mut cfg = Settings::default();
        cfg.insert("source_language".into(), json!("Japanese"));
        cfg.insert("target_language".into(), json!("English"));
        cfg.insert("batch_strings".into(), json!(8));
        cfg.insert("parallel_requests".into(), json!(4));
        cfg.insert("characters".into(), json!(false));

        let state = Arc::new((Mutex::new(RetryState::default()), Condvar::new()));
        let backend = ParallelRetryBackend {
            state: Arc::clone(&state),
        };
        let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
        let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
            Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
        };
        let managed = ManagedTranslation {
            profile,
            connect: &mut connect,
            judge: None,
        };
        let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
        let ctl = Ctl::silent();
        let stats = translate_game_inner(
            &game,
            &mut cfg,
            scancfg.as_ref(),
            plan::Scope::Translate {
                again: true,
                limit: None,
            },
            &mut |_| {},
            &ctl,
            Some(managed),
            None,
            None,
        )
        .unwrap();
        assert_eq!(stats.translated, 8);
        assert!(stats.failed.is_empty());
        let peak = state.0.lock().unwrap().peak;
        assert!(
            peak >= 4,
            "4 failing rows on a 4-slot server must overlap in time (peak={peak})"
        );
    }

    #[test]
    fn autofix_refills_past_slow_line_and_promotes_newly_seen_line() {
        use crate::llm::backend::{
            Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
        };
        use crate::provider::Profile;
        use std::sync::{Arc, Condvar, Mutex};

        let dir = crate::platform::tests::TestDir::new();
        let game_dir = dir.0.clone();
        let nonce = dir
            .0
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("autofix");
        let lines: Vec<String> = (0..10)
            .map(|i| format!("冒険の記録その{i}を確認した。({nonce})"))
            .collect();
        let slow_line = lines[0].clone();
        let fast_line = lines[1].clone();
        let promoted_line = lines[9].clone();
        let background_line = lines[8].clone();

        #[derive(Default)]
        struct RefillState {
            started: Vec<String>,
            promoted_sent: bool,
            next_started_before_slow_finished: bool,
        }

        #[derive(Clone)]
        struct RefillBackend {
            state: Arc<(Mutex<RefillState>, Condvar)>,
            ctl: Ctl,
            slow_line: String,
            fast_line: String,
            promoted_line: String,
            background_line: String,
        }

        impl Backend for RefillBackend {
            fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
                BackendCaps {
                    output: StructuredOutput::RootSchema,
                    judgment: None,
                    template_options: false,
                    max_parallel_requests: 8,
                    context_window: Some(4096),
                    streaming: Some(false),
                    sampling: Some(false),
                    batch_of_lines: true,
                    conversation: false,
                    tokenizer: false,
                }
            }
            fn dispatch_width(&self, _: &BackendCaps) -> crate::harness::DispatchWidth {
                crate::harness::DispatchWidth::managed(vec![1, 2, 4, 8])
            }
            fn fork(&self) -> Box<dyn Backend> {
                Box::new(self.clone())
            }
            fn request_address(&self, _: &Profile) -> String {
                "autofix-refill-fixture".into()
            }
            fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
                (true, Vec::new())
            }
            fn translate(
                &self,
                _: &Profile,
                request: BackendRequest<'_>,
                _: u64,
            ) -> anyhow::Result<BackendResponse> {
                let messages = request.body["messages"].as_array().unwrap();
                let user = messages[1]["content"].as_str().unwrap_or("");
                let row = parse_batch_rows(user).unwrap();
                let src = row[0].clone();
                let (lock, cvar) = &*self.state;
                if src == self.slow_line {
                    let mut st = lock.lock().unwrap();
                    st.started.push(src);
                    // Promote line 9 while the first wave is in flight so it jumps ahead of line 8.
                    if !st.promoted_sent {
                        st.promoted_sent = true;
                        self.ctl.promote(vec![self.promoted_line.clone()]);
                    }
                    cvar.notify_all();
                    // Wait until wave-2 line starts while slow line 0 is still running!
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while !st.started.iter().any(|s| s == &self.promoted_line) {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        let (g, _) = cvar.wait_timeout(st, remaining).unwrap();
                        st = g;
                    }
                    st.next_started_before_slow_finished =
                        st.started.iter().any(|s| s == &self.promoted_line);
                } else if src == self.promoted_line || src == self.background_line {
                    let mut st = lock.lock().unwrap();
                    st.started.push(src);
                    cvar.notify_all();
                } else if src == self.fast_line {
                    // Wait until line 0 has queued the promotion, then finish immediately to free
                    // exactly one slot so the promoted line must be picked ahead of background_line.
                    let mut st = lock.lock().unwrap();
                    st.started.push(src);
                    cvar.notify_all();
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while !st.promoted_sent {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        let (g, _) = cvar.wait_timeout(st, remaining).unwrap();
                        st = g;
                    }
                } else {
                    // Hold the remaining wave-1 slots until promoted_line has started, so only
                    // fast_line's single freed slot is available when promotion is absorbed.
                    let mut st = lock.lock().unwrap();
                    st.started.push(src);
                    cvar.notify_all();
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while !st.started.iter().any(|s| s == &self.promoted_line) {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        let (g, _) = cvar.wait_timeout(st, remaining).unwrap();
                        st = g;
                    }
                }
                Ok(BackendResponse {
                    status: 200,
                    raw: String::new(),
                    retry_after: None,
                    answer: Some(serde_json::to_string(&["Checked the adventure log."]).unwrap()),
                })
            }
        }

        let data_dir = game_dir.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(game_dir.join("js")).unwrap();
        std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
        std::fs::write(
            data_dir.join("System.json"),
            serde_json::to_string(&json!({
                "gameTitle": "",
                "terms": { "basic": [], "commands": [], "params": [], "messages": {} }
            }))
            .unwrap(),
        )
        .unwrap();
        // Give each line its own event (scene) so promoting line 9 moves its scene
        // strictly ahead of line 8's scene.
        let mut events: Vec<serde_json::Value> = vec![serde_json::Value::Null];
        for (i, line) in lines.iter().enumerate() {
            events.push(json!({
                "id": i + 1,
                "name": format!("EV{:03}", i + 1),
                "pages": [{ "list": [
                    {"code": 401, "indent": 0, "parameters": [line]},
                    {"code": 0, "indent": 0, "parameters": []}
                ]}]
            }));
        }
        std::fs::write(
            data_dir.join("Map001.json"),
            serde_json::to_string(&json!({
                "displayName": "",
                "events": events
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            data_dir.join("MapInfos.json"),
            serde_json::to_string(&json!([null, {"id": 1, "name": ""}])).unwrap(),
        )
        .unwrap();
        std::fs::write(game_dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();

        let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
        let mut cfg = Settings::default();
        cfg.insert("source_language".into(), json!("Japanese"));
        cfg.insert("target_language".into(), json!("English"));
        cfg.insert("batch_strings".into(), json!(1));
        cfg.insert("parallel_requests".into(), json!(8));
        cfg.insert("characters".into(), json!(false));

        let ctl = Ctl::silent();
        let state = Arc::new((Mutex::new(RefillState::default()), Condvar::new()));
        let backend = RefillBackend {
            state: Arc::clone(&state),
            ctl: ctl.clone(),
            slow_line,
            fast_line,
            promoted_line: promoted_line.clone(),
            background_line: background_line.clone(),
        };
        let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
        let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
            Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
        };
        let managed = ManagedTranslation {
            profile,
            connect: &mut connect,
            judge: None,
        };
        let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
        let wanted: HashSet<String> = lines.iter().cloned().collect();
        let stats = translate_game_inner(
            &game,
            &mut cfg,
            scancfg.as_ref(),
            plan::Scope::Live(&wanted),
            &mut |_| {},
            &ctl,
            Some(managed),
            None,
            None,
        )
        .unwrap();
        assert_eq!(stats.translated, 10);
        let st = state.0.lock().unwrap();
        assert!(
            st.next_started_before_slow_finished,
            "Auto fix must refill and start the next line before the slow line finishes; started={:?}",
            st.started
        );
        let pos_promoted = st
            .started
            .iter()
            .position(|s| s == &promoted_line)
            .expect("promoted line started");
        let pos_background = st
            .started
            .iter()
            .position(|s| s == &background_line)
            .expect("background line started");
        assert!(
            pos_promoted < pos_background,
            "newly seen promoted line must start ahead of background line; started={:?}",
            st.started
        );
    }

    #[test]
    fn parallel_pool_produces_identical_prompts_and_answers_to_single_slot() {
        use crate::llm::backend::{
            Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
        };
        use crate::provider::Profile;
        use std::sync::{Arc, Mutex};

        #[derive(Clone)]
        struct RecordingBackend {
            width: usize,
            prompts: Arc<Mutex<Vec<(String, String)>>>,
        }

        impl Backend for RecordingBackend {
            fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
                BackendCaps {
                    output: StructuredOutput::RootSchema,
                    judgment: None,
                    template_options: false,
                    max_parallel_requests: self.width,
                    context_window: Some(4096),
                    streaming: Some(false),
                    sampling: Some(false),
                    batch_of_lines: true,
                    conversation: false,
                    tokenizer: false,
                }
            }
            fn dispatch_width(&self, _: &BackendCaps) -> crate::harness::DispatchWidth {
                if self.width == 1 {
                    crate::harness::DispatchWidth::managed(vec![1])
                } else {
                    crate::harness::DispatchWidth::managed(vec![1, 2, self.width])
                }
            }
            fn fork(&self) -> Box<dyn Backend> {
                Box::new(self.clone())
            }
            fn request_address(&self, _: &Profile) -> String {
                "recording-fixture".into()
            }
            fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
                (true, Vec::new())
            }
            fn translate(
                &self,
                _: &Profile,
                request: BackendRequest<'_>,
                _: u64,
            ) -> anyhow::Result<BackendResponse> {
                let messages = request.body["messages"].as_array().unwrap();
                let system = messages[0]["content"].as_str().unwrap_or("").to_owned();
                let user = messages[1]["content"].as_str().unwrap_or("").to_owned();
                self.prompts
                    .lock()
                    .unwrap()
                    .push((system.clone(), user.clone()));
                if let Some(rows) = parse_batch_rows(&user) {
                    let reply: Vec<String> = rows
                        .iter()
                        .map(|src| match src.as_str() {
                            "セレン" => "Selen".into(),
                            "セレンが橋を渡った。" => "Selen crossed the bridge.".into(),
                            "森の奥で光が見えた。" => {
                                "A light appeared deep in the forest.".into()
                            }
                            "古い地図を開いた。" => "Opened the old map.".into(),
                            // Trigger a single-line retry on this row in the batch reply.
                            "港に船が着いた。" => src.clone(),
                            other => format!("Translated: {other}"),
                        })
                        .collect();
                    return Ok(BackendResponse {
                        status: 200,
                        raw: String::new(),
                        retry_after: None,
                        answer: Some(serde_json::to_string(&reply).unwrap()),
                    });
                }
                Ok(BackendResponse {
                    status: 200,
                    raw: String::new(),
                    retry_after: None,
                    answer: Some("A ship arrived at the harbor.".into()),
                })
            }
        }

        let run_with_width = |width: usize| {
            let dir = crate::platform::tests::TestDir::new();
            let game_dir = dir.0.join("game");
            let data_dir = game_dir.join("data");
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::create_dir_all(game_dir.join("js")).unwrap();
            std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
            std::fs::write(
                data_dir.join("System.json"),
                serde_json::to_string(&json!({
                    "gameTitle": "",
                    "terms": { "basic": [], "commands": [], "params": [], "messages": {} }
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                data_dir.join("Actors.json"),
                serde_json::to_string(&json!([null, {
                    "id": 1, "name": "セレン", "nickname": "", "profile": ""
                }]))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                data_dir.join("Map001.json"),
                serde_json::to_string(&json!({
                    "displayName": "",
                    "events": [null, {
                        "id": 1,
                        "name": "EV001",
                        "pages": [{ "list": [
                            {"code": 401, "indent": 0, "parameters": ["セレンが橋を渡った。"]},
                            {"code": 401, "indent": 0, "parameters": ["森の奥で光が見えた。"]},
                            {"code": 401, "indent": 0, "parameters": ["古い地図を開いた。"]},
                            {"code": 401, "indent": 0, "parameters": ["港に船が着いた。"]},
                            {"code": 0, "indent": 0, "parameters": []}
                        ]}]
                    }]
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                data_dir.join("MapInfos.json"),
                serde_json::to_string(&json!([null, {"id": 1, "name": ""}])).unwrap(),
            )
            .unwrap();
            std::fs::write(game_dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();

            let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
            let mut cfg = Settings::default();
            cfg.insert("source_language".into(), json!("Japanese"));
            cfg.insert("target_language".into(), json!("English"));
            cfg.insert("batch_strings".into(), json!(1));
            cfg.insert("parallel_requests".into(), json!(width));
            cfg.insert("characters".into(), json!(false));

            let prompts = Arc::new(Mutex::new(Vec::new()));
            let backend = RecordingBackend {
                width,
                prompts: Arc::clone(&prompts),
            };
            let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
            let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
                Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
            };
            let managed = ManagedTranslation {
                profile,
                connect: &mut connect,
                judge: None,
            };
            let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
            let ctl = Ctl::silent();
            translate_game_inner(
                &game,
                &mut cfg,
                scancfg.as_ref(),
                plan::Scope::Translate {
                    again: true,
                    limit: None,
                },
                &mut |_| {},
                &ctl,
                Some(managed),
                None,
                None,
            )
            .unwrap();
            let cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
            let answers: BTreeMap<String, String> = [
                "セレン",
                "セレンが橋を渡った。",
                "森の奥で光が見えた。",
                "古い地図を開いた。",
                "港に船が着いた。",
            ]
            .into_iter()
            .map(|k| (k.to_owned(), cache.get(k).unwrap().to_owned()))
            .collect();
            let mut recorded = prompts.lock().unwrap().clone();
            recorded.sort();
            (recorded, answers)
        };

        let (prompts_1, answers_1) = run_with_width(1);
        let (prompts_4, answers_4) = run_with_width(4);
        assert_eq!(prompts_1, prompts_4, "prompts must be identical");
        assert_eq!(answers_1, answers_4, "answers must be identical");
    }

    #[derive(Clone)]
    struct ClockedBatchBackend {
        clock_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
        step_ms: u64,
    }

    impl crate::llm::backend::Backend for ClockedBatchBackend {
        fn capabilities(
            &self,
            _: &crate::provider::Profile,
            _: &Settings,
        ) -> crate::llm::backend::BackendCaps {
            crate::llm::backend::BackendCaps {
                output: crate::llm::backend::StructuredOutput::RootSchema,
                judgment: None,
                template_options: false,
                max_parallel_requests: 1,
                context_window: Some(4096),
                streaming: Some(false),
                sampling: Some(false),
                batch_of_lines: true,
                conversation: false,
                tokenizer: false,
            }
        }
        fn dispatch_width(
            &self,
            _: &crate::llm::backend::BackendCaps,
        ) -> crate::harness::DispatchWidth {
            crate::harness::DispatchWidth::managed(vec![1])
        }
        fn fork(&self) -> Box<dyn crate::llm::backend::Backend> {
            Box::new(self.clone())
        }
        fn request_address(&self, _: &crate::provider::Profile) -> String {
            "clocked-fixture".into()
        }
        fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
            (true, Vec::new())
        }
        fn translate(
            &self,
            _: &crate::provider::Profile,
            request: crate::llm::backend::BackendRequest<'_>,
            _: u64,
        ) -> anyhow::Result<crate::llm::backend::BackendResponse> {
            self.clock_ms
                .fetch_add(self.step_ms, std::sync::atomic::Ordering::Relaxed);
            let messages = request.body["messages"].as_array().unwrap();
            let user = messages[1]["content"].as_str().unwrap_or("");
            let rows = parse_batch_rows(user).expect("batch request");
            let reply: Vec<String> = rows
                .iter()
                .map(|src| {
                    let num = src
                        .chars()
                        .filter(|c| c.is_ascii_digit())
                        .collect::<String>();
                    format!("The old village road number {num} continues onward.")
                })
                .collect();
            Ok(crate::llm::backend::BackendResponse {
                status: 200,
                raw: String::new(),
                retry_after: None,
                answer: Some(serde_json::to_string(&reply).unwrap()),
            })
        }
    }

    fn make_numbered_game(root: &std::path::Path, count: usize) -> (Game, Vec<String>) {
        let game_dir = root.join("game");
        let data_dir = game_dir.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(game_dir.join("js")).unwrap();
        std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
        std::fs::write(
            data_dir.join("System.json"),
            serde_json::to_string(&json!({
                "gameTitle": "",
                "locale": "ja_JP",
                "terms": {"basic": [], "commands": [], "params": [], "messages": {}},
                "weaponTypes": [], "armorTypes": [], "elements": [], "skillTypes": []
            }))
            .unwrap(),
        )
        .unwrap();
        let lines: Vec<String> = (1..=count)
            .map(|i| format!("古い村の道が {i} 番目まで続いている。"))
            .collect();
        let mut commands: Vec<serde_json::Value> = lines
            .iter()
            .map(|line| json!({"code": 401, "indent": 0, "parameters": [line]}))
            .collect();
        commands.push(json!({"code": 0, "indent": 0, "parameters": []}));
        std::fs::write(
            data_dir.join("Map001.json"),
            serde_json::to_string(&json!({
                "displayName": "",
                "events": [null, {
                    "id": 1,
                    "name": "EV001",
                    "pages": [{"list": commands}]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            data_dir.join("MapInfos.json"),
            serde_json::to_string(&json!([null, {"id": 1, "name": ""}])).unwrap(),
        )
        .unwrap();
        std::fs::write(game_dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();
        (Game::detect(&game_dir.to_string_lossy()).unwrap(), lines)
    }

    #[test]
    fn normal_translate_checkpoints_cache_at_most_once_per_10s() {
        use std::sync::{
            atomic::{AtomicU64, Ordering::Relaxed},
            Arc,
        };

        let home = crate::runtime::tests::TestHome::new();
        let (game, lines) = make_numbered_game(home.path(), 30);
        let cache_path = home.path().join("cache.json");
        let mut cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
        let writes_before = crate::cache::body_write_count(&cache_path);

        let mut cfg = Settings::default();
        cfg.insert("source_language".into(), json!("Japanese"));
        cfg.insert("target_language".into(), json!("English"));
        cfg.insert("batch_strings".into(), json!(1));
        cfg.insert("parallel_requests".into(), json!(1));
        cfg.insert("characters".into(), json!(false));

        let base = Instant::now();
        let clock_ms = Arc::new(AtomicU64::new(0));
        let backend = ClockedBatchBackend {
            clock_ms: Arc::clone(&clock_ms),
            step_ms: 1_000,
        };
        let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
        let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
            Llm::from_backend(
                cfg,
                crate::provider::Profile::default(),
                None,
                Box::new(backend.clone()),
            )
        };
        let managed = ManagedTranslation {
            profile,
            connect: &mut connect,
            judge: None,
        };
        let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
        let mut ctl = Ctl::silent();
        let clock_read = Arc::clone(&clock_ms);
        ctl.clock = Some(Arc::new(move || {
            base + Duration::from_millis(clock_read.load(Relaxed))
        }));

        translate_game_inner(
            &game,
            &mut cfg,
            scancfg.as_ref(),
            plan::Scope::Translate {
                again: true,
                limit: None,
            },
            &mut |_| {},
            &ctl,
            Some(managed),
            Some(&mut cache),
            None,
        )
        .unwrap();

        let writes = crate::cache::body_write_count(&cache_path) - writes_before;
        // 30 batches at 1 s each = 30 s simulated time:
        // periodic checkpoints at t = 10 s and t = 20 s, plus the final write.
        assert_eq!(
            writes, 3,
            "expected 2 periodic 10 s checkpoints plus 1 final write over 30 simulated seconds"
        );
        let saved = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
        for line in &lines {
            assert!(saved.get(line).is_some(), "missing cached line: {line}");
        }
    }

    #[test]
    fn stop_mid_run_flushes_all_accepted_answers_to_cache() {
        use std::sync::{
            atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
            Arc,
        };

        let home = crate::runtime::tests::TestHome::new();
        let (game, lines) = make_numbered_game(home.path(), 20);
        let cache_path = home.path().join("cache.json");
        let mut cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
        let writes_before = crate::cache::body_write_count(&cache_path);

        let mut cfg = Settings::default();
        cfg.insert("source_language".into(), json!("Japanese"));
        cfg.insert("target_language".into(), json!("English"));
        cfg.insert("batch_strings".into(), json!(1));
        cfg.insert("parallel_requests".into(), json!(1));
        cfg.insert("characters".into(), json!(false));

        let base = Instant::now();
        let clock_ms = Arc::new(AtomicU64::new(0));
        let backend = ClockedBatchBackend {
            clock_ms: Arc::clone(&clock_ms),
            step_ms: 500,
        };
        let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
        let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
            Llm::from_backend(
                cfg,
                crate::provider::Profile::default(),
                None,
                Box::new(backend.clone()),
            )
        };
        let managed = ManagedTranslation {
            profile,
            connect: &mut connect,
            judge: None,
        };
        let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
        let mut ctl = Ctl::silent();
        let clock_read = Arc::clone(&clock_ms);
        ctl.clock = Some(Arc::new(move || {
            base + Duration::from_millis(clock_read.load(Relaxed))
        }));
        let cancel = ctl.cancel_trigger();
        let seen_count = Arc::new(AtomicUsize::new(0));
        let writes_at_stop = Arc::new(AtomicUsize::new(usize::MAX));
        let seen_cb = Arc::clone(&seen_count);
        let writes_cb = Arc::clone(&writes_at_stop);
        let path_cb = cache_path.clone();
        ctl.answered = Some(Arc::new(move |_| {
            if seen_cb.fetch_add(1, Relaxed) + 1 == 7 {
                writes_cb.store(
                    crate::cache::body_write_count(&path_cb) - writes_before,
                    Relaxed,
                );
                cancel();
            }
        }));

        translate_game_inner(
            &game,
            &mut cfg,
            scancfg.as_ref(),
            plan::Scope::Translate {
                again: true,
                limit: None,
            },
            &mut |_| {},
            &ctl,
            Some(managed),
            Some(&mut cache),
            None,
        )
        .unwrap();

        assert_eq!(
            writes_at_stop.load(Relaxed),
            0,
            "no periodic cache write should occur at 3.5 s (< 10 s) before Stop"
        );
        let writes = crate::cache::body_write_count(&cache_path) - writes_before;
        assert_eq!(writes, 1, "Stop must flush the cache once");
        let saved = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
        for line in &lines[..7] {
            assert!(
                saved.get(line).is_some(),
                "accepted line before Stop must be in the cache file: {line}"
            );
        }
        assert_eq!(
            saved.len(),
            7,
            "only the 7 lines accepted before Stop should be cached"
        );
    }

    #[test]
    fn guest_handoff_mid_run_flushes_cache_before_guest_proceeds() {
        use std::sync::{
            atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
            Arc, Mutex,
        };

        let home = crate::runtime::tests::TestHome::new();
        let (game, lines) = make_numbered_game(home.path(), 10);
        let cache_path = home.path().join("cache.json");
        let mut cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
        let writes_before = crate::cache::body_write_count(&cache_path);

        let mut cfg = Settings::default();
        cfg.insert("source_language".into(), json!("Japanese"));
        cfg.insert("target_language".into(), json!("English"));
        cfg.insert("batch_strings".into(), json!(1));
        cfg.insert("parallel_requests".into(), json!(1));
        cfg.insert("characters".into(), json!(false));

        let base = Instant::now();
        let clock_ms = Arc::new(AtomicU64::new(0));
        let backend = ClockedBatchBackend {
            clock_ms: Arc::clone(&clock_ms),
            step_ms: 500,
        };
        let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
        let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
            Llm::from_backend(
                cfg,
                crate::provider::Profile::default(),
                None,
                Box::new(backend.clone()),
            )
        };
        let managed = ManagedTranslation {
            profile,
            connect: &mut connect,
            judge: None,
        };
        let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
        let guests = Arc::new(Guests::default());
        let _turn = guests.lock_turn();
        let mut ctl = Ctl::silent();
        ctl.guests = Some(Arc::clone(&guests));
        let clock_read = Arc::clone(&clock_ms);
        ctl.clock = Some(Arc::new(move || {
            base + Duration::from_millis(clock_read.load(Relaxed))
        }));

        let seen_count = Arc::new(AtomicUsize::new(0));
        let writes_before_guest = Arc::new(AtomicUsize::new(usize::MAX));
        let guest_saw_cached = Arc::new(Mutex::new(Vec::<bool>::new()));
        let guest_writes_seen = Arc::new(AtomicUsize::new(0));
        let guest_handle = Arc::new(Mutex::new(None));

        let seen_cb = Arc::clone(&seen_count);
        let writes_cb = Arc::clone(&writes_before_guest);
        let guest_saw_cb = Arc::clone(&guest_saw_cached);
        let guest_writes_cb = Arc::clone(&guest_writes_seen);
        let handle_cb = Arc::clone(&guest_handle);
        let guests_cb = Arc::clone(&guests);
        let path_cb = cache_path.clone();
        let first_five: Vec<String> = lines[..5].to_vec();

        ctl.answered = Some(Arc::new(move |_| {
            if seen_cb.fetch_add(1, Relaxed) + 1 == 5 {
                writes_cb.store(
                    crate::cache::body_write_count(&path_cb) - writes_before,
                    Relaxed,
                );
                // Register the waiting guest synchronously before publish_one
                // returns so the next loop iteration hands off before batch 6.
                let mut guest = guests_cb.enter();
                let guests_t = Arc::clone(&guests_cb);
                let path_t = path_cb.clone();
                let first_five_t = first_five.clone();
                let saw_t = Arc::clone(&guest_saw_cb);
                let gw_t = Arc::clone(&guest_writes_cb);
                *handle_cb.lock().unwrap() = Some(std::thread::spawn(move || {
                    match guest.wait_for_turn(&guests_t, || false, || false) {
                        guests::TurnWait::Served => {
                            gw_t.store(
                                crate::cache::body_write_count(&path_t) - writes_before,
                                Relaxed,
                            );
                            let disk = TranslationCache::at(path_t, "Japanese", "English").unwrap();
                            let present: Vec<bool> = first_five_t
                                .iter()
                                .map(|line| disk.get(line).is_some())
                                .collect();
                            *saw_t.lock().unwrap() = present;
                        }
                        _ => panic!("expected guest to be served mid-run"),
                    }
                }));
            }
        }));

        translate_game_inner(
            &game,
            &mut cfg,
            scancfg.as_ref(),
            plan::Scope::Translate {
                again: true,
                limit: None,
            },
            &mut |_| {},
            &ctl,
            Some(managed),
            Some(&mut cache),
            None,
        )
        .unwrap();

        if let Some(handle) = guest_handle.lock().unwrap().take() {
            handle.join().unwrap();
        } else {
            panic!("guest thread was never spawned");
        }

        assert_eq!(
            writes_before_guest.load(Relaxed),
            0,
            "no periodic cache write should occur at 2.5 s (< 10 s) before guest handoff"
        );
        assert_eq!(
            guest_writes_seen.load(Relaxed),
            1,
            "guest handoff must flush the cache before the guest proceeds"
        );
        assert_eq!(
            *guest_saw_cached.lock().unwrap(),
            vec![true; 5],
            "guest must see all 5 previously answered lines in the cache file"
        );
        let writes = crate::cache::body_write_count(&cache_path) - writes_before;
        assert_eq!(
            writes, 2,
            "expected 1 flush at guest handoff plus 1 final flush at run completion"
        );
        let saved = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
        for line in &lines {
            assert!(saved.get(line).is_some(), "missing cached line: {line}");
        }
    }
}
