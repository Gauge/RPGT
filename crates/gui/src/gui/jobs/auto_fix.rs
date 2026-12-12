//! Frame-independent Auto fix session, translator prewarming and batch work.

use super::*;
use crate::autofix::{Session, Summary};
use crate::runtime::Hardware;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

fn prewarmed_scans() -> &'static Mutex<HashMap<PathBuf, Arc<pipeline::scan_memo::ScanMemo>>> {
    static SCANS: OnceLock<Mutex<HashMap<PathBuf, Arc<pipeline::scan_memo::ScanMemo>>>> =
        OnceLock::new();
    SCANS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[allow(
    clippy::disallowed_methods,
    reason = "Only called from background worker threads"
)]
pub(super) fn prewarmed_scan_for(path: &Path) -> Arc<pipeline::scan_memo::ScanMemo> {
    prewarmed_scans()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(path.to_path_buf())
        .or_default()
        .clone()
}

#[allow(
    clippy::disallowed_methods,
    reason = "Only called from background worker threads"
)]
fn clear_prewarmed_scan(path: &Path) {
    prewarmed_scans()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(path);
}

pub(super) enum BatchError {
    MissingCopy,
    Failed(String),
}

#[derive(Clone, Default)]
struct AutoFixHardware {
    gui: Option<Arc<Hardware>>,
    fallback: Arc<OnceLock<Arc<Hardware>>>,
    #[cfg(test)]
    probe: Option<AutoFixHardwareProbe>,
}

#[cfg(test)]
#[derive(Clone)]
pub(in crate::gui) struct AutoFixHardwareProbe {
    pub detect: fn() -> Hardware,
    pub used: Sender<Arc<Hardware>>,
}

impl AutoFixHardware {
    fn for_batch(self) -> Arc<Hardware> {
        #[cfg(test)]
        let detect = self
            .probe
            .as_ref()
            .map_or(Hardware::detect as fn() -> Hardware, |probe| probe.detect);
        #[cfg(not(test))]
        let detect = Hardware::detect;
        // Only the batch worker probes hardware. Keep its discovery for the
        // session, while preferring the GUI's hardware and GPU selection.
        let hardware = self
            .gui
            .unwrap_or_else(|| self.fallback.get_or_init(|| Arc::new(detect())).clone());
        #[cfg(test)]
        if let Some(probe) = self.probe {
            let _ = probe.used.send(hardware.clone());
        }
        hardware
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "Runs on the Auto fix batch worker thread"
)]
#[allow(clippy::too_many_arguments)]
fn run_auto_fix_batch_on_worker(
    path: PathBuf,
    copy: PathBuf,
    source: String,
    target: String,
    batch: Vec<crate::autofix::Item>,
    detected: Option<crate::detect::Game>,
    cfg: Settings,
    hardware: AutoFixHardware,
    session: Arc<crate::runtime::ManagedSession>,
    guests: Arc<pipeline::Guests>,
    ctl: Ctl,
    log: &mut dyn FnMut(&str),
) -> Result<crate::autofix::BatchResult, BatchError> {
    let Some(_turn) = guests.lock_turn_cancellable(|| ctl.cancelled()) else {
        return Ok(crate::autofix::BatchResult {
            deferred: batch.into_iter().map(|item| item.text).collect(),
            ..Default::default()
        });
    };
    if !copy.is_dir() {
        return Err(BatchError::MissingCopy);
    }
    let game = match detected {
        Some(game) if game.path == path && game.path.is_dir() => game,
        _ => detect_on_worker(&path).map_err(BatchError::Failed)?,
    };
    let hardware = hardware.for_batch();
    let result = crate::autofix::run_batch(
        &game,
        &cfg,
        (&source, &target),
        &batch,
        &ctl,
        Some((&session, &hardware)),
        log,
    )
    .map_err(|error| BatchError::Failed(format!("{error:#}")));
    if let Ok(result) = &result {
        if !result.fixed.is_empty() {
            if let Err(error) =
                cache::note_autofix_fixed(&source, &target, &path, result.fixed.len())
            {
                log(&format!(
                    "could not save this game's Auto fixed count ({}): {error:#}",
                    path.display()
                ));
            }
        }
    }
    result
}

impl App {
    /// Auto fix was switched for a game. A watched game starts or ends its
    /// session at once; one without the monitor needs a restart.
    pub(in crate::gui) fn auto_fix_changed(&mut self, path: &Path, on: bool) {
        let watched = self.watch.as_mut().filter(|watch| watch.path == path);
        let watching = watched.is_some();
        if let Some(watch) = watched {
            watch.auto_fix = on;
        }
        if !on {
            self.cancel_auto_fix_restart(path);
            if self
                .auto_fix
                .as_ref()
                .is_some_and(|active| active.path == path)
            {
                self.end_auto_fix();
            }
        } else if watching {
            self.start_auto_fix();
        } else if self.playing(path) {
            self.push_log("Auto fix starts the next time the game starts.");
        }
    }

    pub(super) fn cancel_auto_fix_restart(&mut self, path: &Path) {
        if self.auto_fix_restart.as_deref() == Some(path) {
            self.auto_fix_restart = None;
        }
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "The Auto fix worker attaches to the game and opens its seen list"
    )]
    pub(super) fn start_auto_fix(&mut self) {
        let Some(watch) = &self.watch else {
            return;
        };
        if !watch.auto_fix || watch.key.source.is_empty() {
            return;
        }
        if self.auto_fix_io.is_some() {
            self.auto_fix_restart = Some(watch.path.clone());
            return;
        }
        if let Some(active) = &self.auto_fix {
            if active.path == watch.path && !active.ending && !active.closing {
                return;
            }
            self.auto_fix_restart = Some(watch.path.clone());
            self.end_auto_fix();
            return;
        }
        let Some(copy) = self
            .running
            .iter()
            .find(|running| running.path == watch.path)
            .map(|running| running.process.copy.clone())
        else {
            return;
        };
        let path = watch.path.clone();
        let (source, target) = (watch.key.source.clone(), watch.key.target.clone());
        let collector = watch.session.collector.clone();
        let feed = collector.clone();
        let game_path = path.clone();
        let pair = (source.clone(), target.clone());
        self.prewarm_auto_fix();
        self.start_auto_fix_loop(
            path,
            source,
            target,
            Some(collector),
            false,
            move |cfg, log| {
                let game = crate::detect::Game::detect(&game_path.to_string_lossy())?;
                let scan = prewarmed_scan_for(&game_path);
                let mut session = Session::start_with_scan(
                    &game,
                    &copy,
                    (&pair.0, &pair.1),
                    crate::engine::load_time(&game, cfg),
                    &feed,
                    scan,
                    log,
                )?;
                session.background_play_io();
                Ok(session)
            },
        );
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "The loop opens the seen list on its worker"
    )]
    pub(super) fn resume_auto_fix_loop(&mut self, path: PathBuf, source: String, target: String) {
        let game_path = path.clone();
        let pair = (source.clone(), target.clone());
        self.start_auto_fix_loop(path, source, target, None, true, move |cfg, log| {
            let game = crate::detect::Game::detect(&game_path.to_string_lossy())?;
            let copy = workdir::copy_path_for(&game_path, &pair.1);
            Ok(Session::resume(
                &game,
                &copy,
                (&pair.0, &pair.1),
                crate::engine::load_time(&game, cfg),
                log,
            ))
        });
    }

    /// Warm the session's `ScanMemo` in the background as soon as Play starts,
    /// in parallel with `prepare_for_play`, launch and model prewarming.
    pub(super) fn prewarm_auto_fix_scan(
        &self,
        path: &Path,
        cfg: &Settings,
        source: Option<String>,
    ) {
        let path = path.to_owned();
        let cfg = cfg.clone();
        let tx = self.tx.clone();
        let _ = std::thread::Builder::new()
            .name("autofix-scan-prewarm".into())
            .spawn(move || {
                let memo = prewarmed_scan_for(&path);
                let tgt = flow::target_language(&cfg);
                let Ok(game) = runner::detect_play_original(&path, &tgt) else {
                    return;
                };
                let src = source
                    .or_else(|| {
                        flow::effective_source_language(&cfg, None, &game.path)
                            .ok()
                            .flatten()
                    })
                    .unwrap_or_default();
                if src.is_empty() {
                    return;
                }
                let started = std::time::Instant::now();
                if let Ok(reused) =
                    crate::autofix::prewarm_scan(&game, &cfg, (&src, &tgt), &memo, &Ctl::default())
                {
                    if !reused {
                        let _ = tx.send(Msg::Line(format!(
                            "Auto fix: scan ready in {:.2} s",
                            started.elapsed().as_secs_f64()
                        )));
                    }
                }
            });
    }

    /// Load the Self Host model in the background while the game starts. It
    /// holds the translator turn, so the first batch waits for it instead of
    /// loading a second copy.
    #[allow(
        clippy::disallowed_methods,
        reason = "Prewarming holds the translator turn on a worker"
    )]
    pub(super) fn prewarm_auto_fix(&self) {
        let Ok(config::Translator::Managed(id)) = config::translator(&self.cfg) else {
            return;
        };
        if self.translator.session.active_slots(id).is_some() {
            return;
        }
        if self
            .prewarm_active
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_err()
        {
            return;
        }
        let cfg = self.cfg_form();
        let hardware = self.translator.hardware.clone();
        let session = self.translator.session.clone();
        let guests = self.translate_guests.clone();
        let active = self.prewarm_active.clone();
        let tx = self.tx.clone();
        #[cfg(test)]
        let hook = self.prewarm_hook.clone();
        std::thread::spawn(move || {
            struct Reset(std::sync::Arc<std::sync::atomic::AtomicBool>);
            impl Drop for Reset {
                fn drop(&mut self) {
                    self.0.store(false, std::sync::atomic::Ordering::Release);
                }
            }
            let _reset = Reset(active);
            let _turn = guests.lock_turn();
            #[cfg(test)]
            if let Some(hook) = hook {
                hook();
                return;
            }
            let hardware =
                hardware.unwrap_or_else(|| std::sync::Arc::new(crate::runtime::Hardware::detect()));
            let mut log = |line: &str| {
                let _ = tx.send(Msg::Line(line.to_owned()));
            };
            let started = std::time::Instant::now();
            match crate::autofix::prewarm(&cfg, (&session, &hardware), &mut log, &Ctl::default()) {
                Ok(Some(model)) => log(&format!(
                    "Auto fix: {model} ready in {:.1} s",
                    started.elapsed().as_secs_f64()
                )),
                Ok(None) => {}
                Err(error) => log(&format!(
                    "Auto fix: the translator will start with the first fix ({error:#})"
                )),
            }
        });
    }
}

/// Copy and model jobs register on their worker before touching the game.
/// Registration and batch reservation share a lock, held only around bookkeeping.
#[derive(Default)]
pub(in crate::gui) struct AutoFixAccess {
    state: Mutex<AccessState>,
    changed: std::sync::Condvar,
}

#[derive(Default)]
struct AccessState {
    loop_sender: Option<Sender<AutoFixCommand>>,
    batch: Option<PathBuf>,
    jobs: HashMap<usize, (Option<PathBuf>, Option<Ctl>)>,
    next_job: usize,
}

pub(in crate::gui) struct AutoFixAccessGuard {
    access: Arc<AutoFixAccess>,
    job: Option<usize>,
}

impl Drop for AutoFixAccessGuard {
    #[allow(clippy::disallowed_methods, reason = "Released by a background worker")]
    fn drop(&mut self) {
        let mut state = self
            .access
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let game = if let Some(id) = self.job {
            state.jobs.remove(&id).and_then(|(game, _)| game)
        } else {
            state.batch = None;
            None
        };
        self.access.changed.notify_all();
        if let Some(tx) = &state.loop_sender {
            let _ =
                tx.send(game.map_or(AutoFixCommand::AccessChanged, AutoFixCommand::JobReleased));
        }
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "All access bookkeeping runs on workers"
)]
impl AutoFixAccess {
    fn set_loop_sender(&self, sender: Option<Sender<AutoFixCommand>>) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .loop_sender = sender;
    }

    pub(in crate::gui) fn job(
        self: &Arc<Self>,
        path: Option<PathBuf>,
        translate: Option<Ctl>,
    ) -> AutoFixAccessGuard {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let id = state.next_job;
        state.next_job += 1;
        state.jobs.insert(id, (path.clone(), translate));
        if let Some(tx) = &state.loop_sender {
            let _ = tx.send(AutoFixCommand::AccessChanged);
        }
        drop(
            self.changed
                .wait_while(state, |state| {
                    state
                        .batch
                        .as_ref()
                        .is_some_and(|batch| path.as_ref().is_none_or(|path| path == batch))
                })
                .unwrap_or_else(|error| error.into_inner()),
        );
        AutoFixAccessGuard {
            access: self.clone(),
            job: Some(id),
        }
    }

    fn translating(&self, path: &Path) -> Option<(usize, Ctl)> {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .jobs
            .iter()
            .find_map(|(&id, (game, ctl))| match ctl {
                Some(ctl) if game.as_deref() == Some(path) => Some((id, ctl.clone())),
                _ => None,
            })
    }

    fn batch(self: &Arc<Self>, path: &Path) -> Option<AutoFixAccessGuard> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.batch.is_some()
            || state
                .jobs
                .values()
                .any(|(game, _)| game.as_deref().is_none_or(|game| game == path))
        {
            return None;
        }
        state.batch = Some(path.to_owned());
        Some(AutoFixAccessGuard {
            access: self.clone(),
            job: None,
        })
    }
}

#[derive(Clone)]
pub(in crate::gui) struct AutoFixSnapshot {
    pub running: bool,
    pub stopped: bool,
    pub playing: bool,
    pub queued: usize,
    pub handed: usize,
    pub has_lines: bool,
    pub progress: crate::autofix::Progress,
    #[cfg(test)]
    pub scan: Arc<pipeline::scan_memo::ScanMemo>,
    #[cfg(test)]
    pub seen: usize,
}

impl From<&Session> for AutoFixSnapshot {
    fn from(session: &Session) -> Self {
        Self {
            running: session.running,
            stopped: session.stopped,
            playing: session.playing(),
            queued: session.queue.counts().queued,
            handed: session.queue.handed().len(),
            has_lines: session.has_lines(),
            progress: session.progress(Instant::now()),
            #[cfg(test)]
            scan: session.scan.clone(),
            #[cfg(test)]
            seen: session.seen.len(),
        }
    }
}

pub(super) enum AutoFixCommand {
    AccessChanged,
    JobReleased(PathBuf),
    Stop,
    Continue,
    Forget,
    GameClosing,
    GameClosed(Sender<()>),
    End,
    Exit,
    Config(Box<Settings>, bool),
    Hardware(Arc<Hardware>),
    BatchDone(usize, Box<Result<crate::autofix::BatchResult, BatchError>>),
    #[cfg(test)]
    SimulateBatch(bool),
}

#[derive(Clone)]
pub(super) struct AutoFixSignal(Sender<AutoFixCommand>);

impl AutoFixSignal {
    pub(super) fn send(&self, command: AutoFixCommand) {
        let _ = self.0.send(command);
    }
}

pub(in crate::gui) struct AutoFixLoop {
    pub path: PathBuf,
    pub source: String,
    pub target: String,
    pub(super) signal: AutoFixSignal,
    pub(super) work: std::thread::JoinHandle<Option<Summary>>,
    pub(super) ending: bool,
    closing: bool,
    _shutdown: LoopShutdown,
    cfg: Settings,
    snapshot: Arc<Mutex<Option<AutoFixSnapshot>>>,
    last: Option<AutoFixSnapshot>,
}

impl AutoFixLoop {
    pub(in crate::gui) fn snapshot(&self) -> Option<&AutoFixSnapshot> {
        self.last.as_ref()
    }

    pub(super) fn waiting_for_io(&self) -> bool {
        self.ending
            || self
                .snapshot()
                .is_none_or(|snapshot| self.closing && snapshot.playing)
    }

    pub(super) fn refresh(&mut self) {
        if let Ok(snapshot) = self.snapshot.try_lock() {
            self.last.clone_from(&snapshot);
        }
    }
}

struct AutoFixWorker {
    cfg: Settings,
    hardware: AutoFixHardware,
    managed: Arc<crate::runtime::ManagedSession>,
    guests: Arc<pipeline::Guests>,
    access: Arc<AutoFixAccess>,
    tx: Sender<Msg>,
    activity: Option<crate::activity::SessionLog>,
    game: crate::activity::GameRef,
}

struct Batch {
    ctl: Ctl,
    // Release the copy after finish_batch/abandon_batch, even on unwind.
    _access: AutoFixAccessGuard,
}

impl AutoFixWorker {
    fn log(&self, line: &str) {
        let _ = self.tx.send(Msg::Line(line.to_owned()));
    }

    fn event(&self, event: crate::activity::GameplayEvent) {
        if let Some(activity) = &self.activity {
            activity.push(
                Some(self.game.clone()),
                crate::activity::ActivityKind::Gameplay(event),
            );
        }
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "Runs on the Auto fix loop thread"
    )]
    fn run(
        mut self,
        mut session: Session,
        mut collector: Option<Arc<observe::Collector>>,
        rx: Receiver<AutoFixCommand>,
        tx: Sender<AutoFixCommand>,
        snapshot: Arc<Mutex<Option<AutoFixSnapshot>>>,
    ) -> Summary {
        let signal = AutoFixSignal(tx);
        let mut batch: Option<Batch> = None;
        let mut ending = false;
        let mut closed = None;
        let mut monitor_flushing = false;
        let mut exiting = false;
        let mut translating = None;
        let mut next_read = Instant::now();
        let mut handed_check = Instant::now();
        // The monitor and plugin feed are sampled at their original cadence.
        // Batch completions, commands and job releases wake us immediately.
        let read_interval = Duration::from_millis(120);
        let mut received = None;
        loop {
            for command in received.take().into_iter().chain(rx.try_iter()) {
                match command {
                    AutoFixCommand::AccessChanged => {}
                    AutoFixCommand::JobReleased(game) => {
                        if game == session.game {
                            session.copy_exists = session.copy.is_dir();
                        }
                    }
                    AutoFixCommand::Stop => {
                        if !session.stopped {
                            session.stop(&mut |line| self.log(line));
                            let left = session.seen.len().max(session.queue.counts().queued);
                            self.log(&format!("Auto fix stopped with {} lines left; the lines being translated finish first", format_count(left)));
                            self.event(crate::activity::GameplayEvent::AutoFixStopped { left });
                        }
                    }
                    AutoFixCommand::Continue => {
                        session.copy_exists = session.copy.is_dir();
                        session.resume_work();
                        let left = session.seen.len().max(session.queue.counts().queued);
                        self.log(&format!(
                            "Auto fix continued with {} lines",
                            format_count(left)
                        ));
                        self.event(crate::activity::GameplayEvent::AutoFixContinued { left });
                    }
                    AutoFixCommand::Forget if !session.running => {
                        match session.forget() {
                            Ok(()) => self.log("Auto fix: forgot the seen lines"),
                            Err(error) => {
                                self.problem(&format!("Could not forget the seen lines: {error:#}"))
                            }
                        }
                        let _ = self.tx.send(Msg::AutoFixChanged);
                    }
                    AutoFixCommand::Forget => {}
                    AutoFixCommand::GameClosing => monitor_flushing = true,
                    AutoFixCommand::GameClosed(drained) => {
                        monitor_flushing = false;
                        closed = Some(drained);
                    }
                    AutoFixCommand::End => ending = true,
                    AutoFixCommand::Exit => {
                        ending = true;
                        exiting = true;
                        if let Some(batch) = &batch {
                            batch.ctl.cancel_trigger()();
                        }
                    }
                    AutoFixCommand::Hardware(hardware) => self.hardware.gui = Some(hardware),
                    AutoFixCommand::Config(cfg, retry) => {
                        self.cfg = *cfg;
                        if retry {
                            let retried = session.retry_failed();
                            if retried > 0 {
                                self.log(&format!("Auto fix: {} lines that failed get one more try with the new model", format_count(retried)));
                            }
                        }
                    }
                    AutoFixCommand::BatchDone(count, result) => {
                        self.finish_batch(&mut session, count, *result, exiting);
                        batch = None;
                    }
                    #[cfg(test)]
                    AutoFixCommand::SimulateBatch(running) => session.running = running,
                }
            }
            let now = Instant::now();
            if let Some(current) = &collector {
                if now >= next_read {
                    session.absorb(current, now, &mut |line| self.log(line));
                    next_read = now + read_interval;
                }
            }
            let translate = self.access.translating(&session.game);
            let translate_id = translate.as_ref().map(|(id, _)| *id);
            if translating.is_some() && translating != translate_id {
                session.queue.translate_ended(now);
                let _ = self.tx.send(Msg::HandedDone(session.game.clone(), 0));
            }
            translating = translate_id;

            if !session.running {
                if let Some(drained) = closed.take() {
                    if let Some(collector) = collector.take() {
                        session.absorb_final(&collector, &mut |line| self.log(line));
                    }
                    let left = session.game_closed(translating.is_some());
                    let _ = self.tx.send(Msg::AutoFixChanged);
                    let _ = drained.send(());
                    if left && !session.stopped {
                        self.log("Auto fix: finishing the seen lines after monitoring stopped");
                    }
                }
            }
            if !monitor_flushing
                && !session.running
                && (ending || (!session.playing() && (session.stopped || !session.has_lines())))
            {
                break;
            }

            let mut wake_at = collector.as_ref().map(|_| next_read);
            if let Some((_, ctl)) = translate {
                if !session.stopped && !ending {
                    let texts = session.queue.hand_to_translate();
                    if !texts.is_empty() {
                        ctl.promote(texts);
                    }
                }
                if !session.queue.handed().is_empty() {
                    if now >= handed_check {
                        self.count_handed(&session);
                        handed_check = now + Duration::from_secs(2);
                    }
                    wake_at = wake_at.into_iter().chain([handed_check]).min();
                }
            } else if let Some(batch) = &batch {
                if !ending
                    && closed.is_none()
                    && !monitor_flushing
                    && !session.stopped
                    && session.queue.should_preempt()
                {
                    batch.ctl.preempt();
                }
            } else if !ending
                && closed.is_none()
                && !monitor_flushing
                && session.copy_exists
                && !session.running
                && session.has_lines()
            {
                session
                    .queue
                    .set_shape(crate::autofix::Shape::for_translator(
                        &self.cfg,
                        Some(&self.managed),
                    ));
                if session.ready(now) {
                    if let Some(access) = self.access.batch(&session.game) {
                        batch = Some(self.start_batch(&mut session, &signal, access));
                    }
                } else {
                    wake_at = wake_at.into_iter().chain(session.batch_at(now)).min();
                }
            }

            let view = (&session).into();
            *snapshot.lock().unwrap_or_else(|error| error.into_inner()) = Some(view);
            received = if let Some(at) = wake_at {
                rx.recv_timeout(at.saturating_duration_since(Instant::now()))
                    .ok()
            } else {
                rx.recv().ok()
            };
        }
        if let Some(collector) = collector {
            session.absorb_final(&collector, &mut |line| self.log(line));
        }
        clear_prewarmed_scan(&session.game);
        let summary = session.end(translating.is_some(), &mut |line| self.log(line));
        if summary.left > 0 {
            self.log(&format!(
                "Auto fix: {} lines are left in the seen list; they go first next time",
                format_count(summary.left)
            ));
        }
        if summary.fixed > 0
            || !summary.couldnt.is_empty()
            || summary.left > 0
            || !summary.skipped.is_empty()
        {
            self.event(crate::activity::GameplayEvent::AutoFixSession {
                fixed: summary.fixed,
                couldnt: summary.couldnt.clone(),
                left: summary.left,
                skipped: summary.skipped.clone(),
                dropped: summary.dropped.len(),
            });
        }
        self.access.set_loop_sender(None);
        summary
    }

    fn problem(&self, line: &str) {
        self.log(line);
        crate::activity::problem(Some(&self.game), crate::activity::Severity::Error, line, "");
    }

    fn count_handed(&self, session: &Session) {
        if let Ok(cache) =
            cache::TranslationCache::for_game(&session.game, &session.source, &session.target)
        {
            let done = session
                .queue
                .handed()
                .iter()
                .filter(|line| {
                    cache
                        .get(line.source.as_deref().unwrap_or(&line.text))
                        .is_some()
                })
                .count();
            let _ = self.tx.send(Msg::HandedDone(session.game.clone(), done));
        }
    }

    fn start_batch(
        &self,
        session: &mut Session,
        signal: &AutoFixSignal,
        access: AutoFixAccessGuard,
    ) -> Batch {
        let mut ctl = Ctl::default();
        session.prepare_batch_ctl(&self.cfg, &mut ctl);
        let items = session.queue.take_batch();
        let count = items.len();
        session.running = true;
        let path = session.game.clone();
        let copy = session.copy.clone();
        let source = session.source.clone();
        let target = session.target.clone();
        let detected = session.detected_game().cloned();
        let cfg = self.cfg.clone();
        let hardware = self.hardware.clone();
        let managed = self.managed.clone();
        let guests = self.guests.clone();
        let tx = self.tx.clone();
        let signal = signal.clone();
        let worker_ctl = ctl.clone();
        std::thread::spawn(move || {
            let wire = tx.clone();
            llm::install_wire(move |line| {
                let _ = wire.send(Msg::Line(line.to_owned()));
            });
            let mut log = |line: &str| {
                let _ = tx.send(Msg::Line(line.to_owned()));
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_auto_fix_batch_on_worker(
                    path, copy, source, target, items, detected, cfg, hardware, managed, guests,
                    worker_ctl, &mut log,
                )
            }))
            .unwrap_or_else(|_| Err(BatchError::Failed(i18n::tr("game-error-worker-panicked"))));
            signal.send(AutoFixCommand::BatchDone(count, Box::new(result)));
        });
        Batch {
            ctl,
            _access: access,
        }
    }

    fn finish_batch(
        &self,
        session: &mut Session,
        count: usize,
        result: Result<crate::autofix::BatchResult, BatchError>,
        exiting: bool,
    ) {
        session.running = false;
        let saved = match result {
            Ok(mut result) => {
                if exiting {
                    result.deferred.append(&mut result.failed);
                }
                let saved = session.finish_batch(&result);
                self.event(crate::activity::GameplayEvent::AutoFix {
                    lines: result.fixed.len() + result.failed.len(),
                    fixed: result.fixed.len(),
                    couldnt: result.failed.len(),
                    improve: None,
                    retried: result.retried,
                    millis: (result.seconds * 1000.0) as u64,
                    asked: Some(result.asked),
                    translate_millis: Some((result.translate_seconds * 1000.0) as u64),
                    skipped: result.skipped,
                    requests: Some(result.requests),
                    slots: (result.requests > 0).then_some(result.slots),
                });
                self.log(&format!(
                    "{}: {} of {} lines fixed",
                    JobKind::AutoFix.past(),
                    format_count(result.fixed.len()),
                    format_count(count)
                ));
                saved
            }
            Err(_) if exiting => {
                session.cancel_batch_start();
                session.queue.requeue();
                return;
            }
            Err(BatchError::MissingCopy) => {
                session.copy_exists = false;
                session.cancel_batch_start();
                session.queue.requeue();
                self.report_batch_error(session, "working copy is missing");
                return;
            }
            Err(BatchError::Failed(error)) => {
                self.report_batch_error(session, &error);
                session.abandon_batch()
            }
        };
        match saved {
            Ok(lines) if !lines.is_empty() => self.log(&format!(
                "Auto fix: {} lines failed a second time and left the seen list; Activity lists them",
                format_count(lines.len())
            )),
            Err(error) => self.problem(&format!("Auto fix could not save the seen list: {error:#}")),
            _ => {}
        }
        let _ = self.tx.send(Msg::AutoFixChanged);
    }
    fn report_batch_error(&self, session: &Session, error: &str) {
        self.log(&format!("Auto fix: a batch failed: {error}"));
        let _ = self
            .tx
            .send(Msg::AutoFixError(session.game.clone(), error.to_owned()));
    }
}

impl App {
    fn start_auto_fix_loop(
        &mut self,
        path: PathBuf,
        source: String,
        target: String,
        collector: Option<Arc<observe::Collector>>,
        continued: bool,
        open: impl FnOnce(&Settings, &mut dyn FnMut(&str)) -> anyhow::Result<Session> + Send + 'static,
    ) {
        let cfg = self.cfg_for_game(&path, &source, &target);
        let worker = AutoFixWorker {
            cfg: cfg.clone(),
            hardware: AutoFixHardware {
                gui: self.translator.hardware.clone(),
                #[cfg(test)]
                probe: self.auto_fix_hardware_probe.clone(),
                ..Default::default()
            },
            managed: self.translator.session.clone(),
            guests: self.translate_guests.clone(),
            access: self.auto_fix_access.clone(),
            tx: self.tx.clone(),
            activity: crate::activity::session(),
            game: self.game_ref(&path),
        };
        let (tx, rx) = channel();
        let notify = tx.clone();
        let snapshot = Arc::new(Mutex::new(None));
        let publish = snapshot.clone();
        let work = std::thread::Builder::new()
            .name("autofix-loop".into())
            .spawn(move || {
                // Observe releases during startup too. A job can restore the
                // copy after Session has checked it but before run begins.
                worker.access.set_loop_sender(Some(notify.clone()));
                let mut session = match open(&worker.cfg, &mut |line| worker.log(line)) {
                    Ok(session) => session,
                    Err(error) => {
                        if continued {
                            worker.log(&format!("Auto fix could not continue: {error:#}"));
                        } else {
                            worker.problem(&format!("Auto fix could not start: {error:#}"));
                        }
                        worker.access.set_loop_sender(None);
                        return None;
                    }
                };
                if continued {
                    session.resume_work();
                    let left = session.seen.len().max(session.queue.counts().queued);
                    worker.log(&format!(
                        "Auto fix continued with {} lines",
                        format_count(left)
                    ));
                    worker.event(crate::activity::GameplayEvent::AutoFixContinued { left });
                } else if collector.is_some() {
                    worker.log("Auto fix: on for this play session");
                    let left = session.queue.counts().queued;
                    if left > 0 {
                        worker.log(&format!(
                            "Auto fix: {} lines from before go first",
                            format_count(left)
                        ));
                    }
                }
                Some(worker.run(session, collector, rx, notify, publish))
            });
        match work {
            Ok(work) => {
                let signal = AutoFixSignal(tx);
                self.auto_fix = Some(AutoFixLoop {
                    path,
                    source,
                    target,
                    work,
                    _shutdown: LoopShutdown(signal.clone()),
                    signal,
                    ending: false,
                    closing: false,
                    cfg,
                    snapshot,
                    last: None,
                });
            }
            Err(error) => self.report_problem(None, &format!("Auto fix could not start: {error}")),
        }
    }

    pub(in crate::gui) fn update_auto_fix_config(&mut self, retry: bool) {
        let Some(active) = &self.auto_fix else {
            return;
        };
        let cfg = self.cfg_for_game(&active.path, &active.source, &active.target);
        let active = self.auto_fix.as_mut().expect("Auto fix loop");
        if retry || cfg != active.cfg {
            active.cfg = cfg.clone();
            active
                .signal
                .send(AutoFixCommand::Config(Box::new(cfg), retry));
        }
    }

    pub(in crate::gui) fn update_auto_fix_hardware(&self, hardware: Arc<Hardware>) {
        if let Some(active) = &self.auto_fix {
            active.signal.send(AutoFixCommand::Hardware(hardware));
        }
    }

    /// Monitoring stopped. The loop drains the last sightings and finishes the
    /// seen lines even if the window never draws again after this notification.
    pub(super) fn auto_fix_game_closing(&mut self, path: &Path) -> Option<AutoFixSignal> {
        let active = self
            .auto_fix
            .as_mut()
            .filter(|active| active.path == path)?;
        active.closing = true;
        active.signal.send(AutoFixCommand::GameClosing);
        Some(active.signal.clone())
    }

    pub(in crate::gui) fn end_auto_fix(&mut self) {
        #[cfg(test)]
        if let Some(AutoFixState { session }) = self.auto_fix_preview.take() {
            self.start_test_auto_fix(session);
        }
        if let Some(active) = &mut self.auto_fix {
            active.ending = true;
            active.signal.send(AutoFixCommand::End);
        }
    }

    pub(super) fn finish_end_auto_fix(
        &mut self,
        path: PathBuf,
        source: String,
        target: String,
        summary: Summary,
    ) {
        if summary.fixed > 0 {
            let cfg = self.cfg_for_game(&path, &source, &target);
            let request = flow::PendingInjection::for_pair(cfg, source, target);
            self.pending_injections
                .entry(path.clone())
                .or_insert(request);
        }
        let fixed = summary.fixed;
        self.auto_fix_last.insert(path, summary);
        if fixed > 0 {
            self.refresh_library();
        }
    }

    #[cfg(test)]
    pub(in crate::gui) fn start_test_auto_fix(&mut self, session: Session) {
        self.start_auto_fix_loop(
            session.game.clone(),
            session.source.clone(),
            session.target.clone(),
            None,
            false,
            move |_, _| Ok(session),
        );
    }
}

struct LoopShutdown(AutoFixSignal);

impl Drop for LoopShutdown {
    fn drop(&mut self) {
        self.0.send(AutoFixCommand::Exit);
    }
}
