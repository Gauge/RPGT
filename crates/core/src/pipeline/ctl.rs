//! Run control, cancellation, model-switch coordination, and live progress
//! snapshots shared between the translation pipeline and its callers.

use super::{guests, plan, scan_memo, Guests, Section, Sections};
use crate::cache::TranslationCache;
use crate::config::{self, Settings};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

/// How a caller watches and stops a long-running job.
///
/// The CLI passes [`Ctl::silent`] and behaves exactly as it always did; the GUI
/// passes one wired to its event loop, which polls [`Progress::snapshot`] while
/// The UI signals cancellation through [`Ctl::cancel_trigger`]. Backends can
/// see that signal during a request. The pipeline checks it between rounds so
/// any replies already received can still be verified and cached.
#[derive(Clone, Default)]
pub struct Ctl {
    pub(super) cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set while an Auto fix round is running when a newly seen screen line
    /// arrives in the queue: stops dispatching further background waves so the
    /// active wave drains and the seen line starts within one batch time.
    pub(super) preempt: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) progress: std::sync::Arc<ProgressInner>,
    pub live_copy: Option<std::path::PathBuf>,
    /// Lines Auto fix wants first. A running Translate moves their
    /// batches forward between rounds, the way it does for the game's events.
    pub(super) promote: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// A model switch asked for while the job runs (see [`Ctl::request_switch`]).
    pub(super) switch: std::sync::Arc<std::sync::Mutex<Switch>>,
    /// The answers a run resumed after a model switch may ask for.
    pub(super) resume: std::sync::Arc<std::sync::Mutex<Option<plan::Resume>>>,
    /// A play session's scan, reused by each Auto fix batch.
    pub scan: Option<std::sync::Arc<scan_memo::ScanMemo>>,
    /// Where on-screen lines were drawn, by source line: sent with them to
    /// the model (Auto fix).
    pub(super) shown:
        std::sync::Arc<std::sync::Mutex<HashMap<String, crate::engine::mvmz::shown::Shown>>>,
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
    pub(super) parallelism: AtomicUsize,
    pub(super) processed: AtomicUsize,
    pub(super) pending: AtomicUsize,
    /// The game title's answer once it is cached, so the GUI can show it
    /// while the rest of the run is still going.
    title: std::sync::Mutex<Option<String>>,
    pub(super) sections: std::sync::Mutex<Sections>,
    live_batch: AtomicUsize,
    pub(super) guest_base: std::sync::Mutex<guests::Tally>,
    pub(super) last_resource_check: std::sync::Mutex<Option<Instant>>,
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

    pub(super) fn now(&self) -> Instant {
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

    /// Promote this round's screen lines without changing another job's queue.
    pub(crate) fn promote_live(&mut self, lines: Vec<String>) {
        self.promote = std::sync::Arc::new(std::sync::Mutex::new(lines));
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
    pub(super) fn switched(&self) {
        let mut state = self.switch_state();
        if matches!(*state, Switch::Switching(_)) {
            *state = Switch::None;
        }
    }

    pub(crate) fn clear_resume(&self) {
        self.set_resume(None);
    }

    pub(super) fn set_resume(&self, lines: Option<plan::Resume>) {
        *self
            .resume
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = lines;
    }

    pub(super) fn resume(&self) -> Option<plan::Resume> {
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

    pub(super) fn shown_for(&self, line: &str) -> Option<crate::engine::mvmz::shown::Shown> {
        self.shown
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(line)
            .cloned()
    }

    pub(super) fn take_promoted(&self) -> Vec<String> {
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

    pub(super) fn batch_published(
        &self,
        rows: usize,
        done: usize,
        translated: usize,
        failed: usize,
    ) {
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
