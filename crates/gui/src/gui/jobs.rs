use super::*;
use crate::config::Settings;

use crate::autofix::{Session, Summary};
use std::thread::JoinHandle;

pub(super) struct AutoFixIo {
    pub path: PathBuf,
    work: JoinHandle<(AutoFixDone, Vec<String>)>,
}

enum AutoFixDone {
    Started(anyhow::Result<Session>),
    Continued(anyhow::Result<Session>),
    Closed(Session, bool),
    Ended(String, String, Summary),
    Forgot(Option<Session>, anyhow::Result<()>),
    Toggled(bool, anyhow::Result<(String, crate::config::GameSettings)>),
}

impl App {
    pub(super) fn auto_fix_wait_reason() -> &'static str {
        tr_static("game-wait-autofix-io")
    }

    // Taking the session gives the worker exclusive ownership. Its completion
    // is published only after end() (including the seen writer's drop) returns.
    fn auto_fix_io(
        &mut self,
        path: PathBuf,
        work: impl FnOnce(&mut dyn FnMut(&str)) -> AutoFixDone + Send + 'static,
    ) {
        debug_assert!(self.auto_fix_io.is_none());
        let work = std::thread::spawn(move || {
            let mut lines = Vec::new();
            let done = work(&mut |line| lines.push(line.to_owned()));
            (done, lines)
        });
        self.auto_fix_io = Some(AutoFixIo { path, work });
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "The Auto fix worker writes the game setting"
    )]
    pub(super) fn save_auto_fix(&mut self, path: PathBuf, on: bool) {
        if self.auto_fix_io.is_some() || self.auto_fix_end {
            return;
        }
        let game = path.clone();
        self.auto_fix_io(path, move |_| {
            let result = cache::game_key(&game).and_then(|key| {
                config::update_game(&key, |settings| settings.auto_fix = Some(on))
                    .map(|settings| (key, settings))
            });
            AutoFixDone::Toggled(on, result)
        });
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "The join is guarded by is_finished"
    )]
    pub(super) fn finish_auto_fix_io(&mut self) {
        if !self
            .auto_fix_io
            .as_ref()
            .is_some_and(|job| job.work.is_finished())
        {
            return;
        }
        self.invalidate_pair_disk();
        let AutoFixIo { path, work } = self.auto_fix_io.take().expect("finished Auto fix work");
        // is_finished guarantees the worker has returned. The join takes its result.
        let Ok((done, lines)) = work.join() else {
            self.push_log("Auto fix worker stopped unexpectedly.");
            return;
        };
        for line in lines {
            self.push_log(&line);
        }
        match done {
            AutoFixDone::Started(Ok(session)) => {
                self.push_log("Auto fix: on for this play session");
                let left = session.queue.counts().queued;
                if left > 0 {
                    self.push_log(&format!(
                        "Auto fix: {} lines from before go first",
                        format_count(left)
                    ));
                }
                if self
                    .watch
                    .as_ref()
                    .is_some_and(|watch| watch.path == path && watch.auto_fix)
                    && !self.auto_fix_end
                    && self.auto_fix_closed.as_ref() != Some(&path)
                {
                    self.prewarm_auto_fix();
                }
                self.auto_fix = Some(AutoFixState { session });
            }
            AutoFixDone::Started(Err(error)) => self.report_problem(
                self.entries.iter().find(|entry| entry.path == path),
                &format!("Auto fix could not start: {error:#}"),
            ),
            AutoFixDone::Continued(Ok(session)) => {
                self.auto_fix = Some(AutoFixState { session });
                self.finish_continue_auto_fix(&path);
            }
            AutoFixDone::Continued(Err(error)) => {
                self.push_log(&format!("Auto fix could not continue: {error:#}"));
            }
            AutoFixDone::Closed(session, left) => {
                let finishing = left && !session.stopped;
                self.auto_fix = Some(AutoFixState { session });
                if finishing {
                    self.push_log("Auto fix: finishing the seen lines after monitoring stopped");
                }
            }
            AutoFixDone::Ended(source, target, summary) => {
                self.finish_end_auto_fix(path, source, target, summary);
            }
            AutoFixDone::Forgot(session, result) => {
                self.auto_fix = session.map(|session| AutoFixState { session });
                match result {
                    Ok(()) => self.push_log("Auto fix: forgot the seen lines"),
                    Err(error) => self.report_problem(
                        self.entries.iter().find(|entry| entry.path == path),
                        &format!("Could not forget the seen lines: {error:#}"),
                    ),
                }
                self.stopped_translate.remove(&path);
            }
            AutoFixDone::Toggled(on, Ok((key, settings))) => {
                self.cfg
                    .playing
                    .games
                    .get_or_insert_default()
                    .insert(key, settings);
                self.settings_error = None;
                self.auto_fix_changed(&path, on);
            }
            AutoFixDone::Toggled(_, Err(error)) => {
                self.settings_error = Some(i18n::tr_args(
                    "game-error-save-autofix",
                    &[("error", format!("{error:#}").into())],
                ));
            }
        }
        self.advance_auto_fix();
    }

    /// A pending end supersedes a close. Restart only after both have been
    /// handled and only for the watch that requested it.
    fn advance_auto_fix(&mut self) {
        if self.auto_fix_io.is_some()
            || self
                .auto_fix
                .as_ref()
                .is_some_and(|state| state.session.running)
        {
            return;
        }
        if std::mem::take(&mut self.auto_fix_end) {
            self.end_auto_fix();
        }
        if self.auto_fix_io.is_some() {
            return;
        }
        if let Some(path) = self.auto_fix_closed.take() {
            self.auto_fix_game_closed(&path);
        }
        if self.auto_fix_io.is_some() {
            return;
        }
        if self
            .auto_fix_restart
            .take()
            .is_some_and(|path| self.watch.as_ref().is_some_and(|watch| watch.path == path))
        {
            self.start_auto_fix();
        }
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "Shutdown drains Auto fix after the last frame"
    )]
    pub(super) fn drain_auto_fix_on_exit(&mut self) {
        // Shutdown drains pending saves after the last frame. Dropping a
        // returned session here also drains its writer.
        if let Some(job) = self.auto_fix_io.take() {
            drop(job.work.join());
        }
        drop(self.auto_fix.take());
    }
}

impl App {
    /// App-wide operations such as changing the active translator or clearing
    /// a shared pair wait for game workers to release those resources.
    pub(super) fn spawn<F>(&mut self, kind: JobKind, work: F)
    where
        F: FnOnce(Sender<Msg>, Ctl, &mut dyn FnMut(&str)) -> Result<String, String>
            + Send
            + 'static,
    {
        if self.busy() {
            let other = self.job.map(|j| j.label()).unwrap_or("a job");
            self.push_log(&format!(
                "already running: {other} — this request was not started"
            ));
            return;
        }
        let ctl = Ctl::default();
        self.cancel = Some(ctl.cancel_trigger());
        self.job = Some(kind);
        self.phase = kind;
        self.started = Some(std::time::Instant::now());
        self.run_progress = progress::RunProgress::default();
        self.error = None;
        run_worker(kind, self.tx.clone(), ctl.clone(), work);
        self.ctl = Some(ctl);
    }

    pub(super) fn spawn_game<F>(&mut self, path: PathBuf, kind: JobKind, work: F)
    where
        F: FnOnce(Sender<Msg>, Ctl, &mut dyn FnMut(&str)) -> Result<String, String>
            + Send
            + 'static,
    {
        let other = self.game_jobs.get(&path);
        let playing = self.running.iter().any(|running| running.path == path);
        let blocked = if kind == JobKind::Launch {
            playing
                || other
                    .is_some_and(|job| !matches!(job.kind, JobKind::Translate | JobKind::AutoFix))
        } else {
            other.is_some() || (playing && !matches!(kind, JobKind::Translate | JobKind::AutoFix))
        };
        if self.job.is_some()
            || self.editor_working()
            || self.copy_work.contains_key(&path)
            || self.launch_jobs.contains_key(&path)
            || (kind != JobKind::AutoFix && self.pending_injections.contains_key(&path))
            || blocked
        {
            self.push_log("The game action could not start while another operation is running.");
            return;
        }
        let ctl = Ctl::default();
        let (tx, messages) = channel();
        if kind == JobKind::Translate {
            self.retry_injections.remove(&path);
        }
        // Automatic injection can run after a separate Play failure. Keep the
        // launch error visible while this worker applies the translations.
        if kind != JobKind::Inject
            || self
                .game_errors
                .get(&path)
                .is_some_and(|(_, previous)| *previous == JobKind::Inject)
        {
            self.game_errors.remove(&path);
            if self
                .selected_entry()
                .is_some_and(|entry| entry.path == path)
            {
                self.error = None;
            }
        }
        let (base_translated, base_total) = if kind == JobKind::Translate && !self.again {
            self.entries
                .iter()
                .find(|entry| entry.path == path)
                .and_then(|entry| entry.progress.as_ref())
                .filter(|p| !p.unscanned)
                .map_or((0, 0), |p| (p.translated, p.total))
        } else {
            (0, 0)
        };
        let jobs = if kind == JobKind::Launch {
            &mut self.launch_jobs
        } else {
            &mut self.game_jobs
        };
        jobs.insert(
            path,
            GameJob {
                kind,
                ctl: ctl.clone(),
                started: std::time::Instant::now(),
                progress: progress::RunProgress::default(),
                messages,
                base_translated,
                base_total,
            },
        );
        run_worker(kind, tx, ctl, work);
    }

    /// The selected game's first start, while it is made ready.
    pub(super) fn preparing(&self) -> Option<&GameJob> {
        self.launch_jobs
            .get(&self.selected_entry()?.path)
            .filter(|job| job.ctl.snapshot().stage == flow::PREPARING_GAME)
    }

    /// A game being made ready has no window to close, so it must not outlive RPGT.
    #[allow(
        clippy::disallowed_methods,
        reason = "Shutdown waits for hidden games after the last frame"
    )]
    pub(super) fn stop_launches(&mut self) {
        for job in self.launch_jobs.values() {
            job.ctl.cancel_trigger()();
        }
        for (_, job) in self.launch_jobs.drain() {
            if job.ctl.snapshot().stage == flow::PREPARING_GAME {
                while job.messages.recv().is_ok() {}
            }
        }
    }

    /// Stop: a game's first start ends at once. Otherwise a running Translate
    /// stops after its batch, and Auto fix stops asking the model (both, when
    /// they run together).
    pub(super) fn stop(&mut self) {
        if let Some(job) = self.preparing() {
            job.ctl.cancel_trigger()();
            return;
        }
        let path = self.selected_entry().map(|entry| entry.path.clone());
        let translate = self
            .active_game_job()
            .filter(|job| job.kind == JobKind::Translate)
            .map(|job| job.ctl.cancel_trigger());
        let auto_fix = path
            .as_ref()
            .is_some_and(|path| self.auto_fix_working(path));
        if translate.is_none() && !auto_fix {
            if let Some(cancel) = self
                .cancel
                .as_ref()
                .filter(|_| self.job.is_some_and(JobKind::stoppable))
            {
                cancel();
                self.push_log("stop requested — finishing the current batch first");
            }
            return;
        }
        if let Some(cancel) = translate {
            cancel();
            self.push_log("stop requested — finishing the current batch first");
            if let Some(path) = path.clone() {
                if self.auto_fix_for(&path).is_some() {
                    self.stopped_translate.insert(path);
                }
            }
        }
        if let Some(path) = path {
            self.stop_auto_fix(&path);
        }
    }

    /// Stop Auto fix for a game; the seen list keeps what is left.
    fn stop_auto_fix(&mut self, path: &Path) {
        let mut lines = Vec::new();
        let Some(state) = self
            .auto_fix
            .as_mut()
            .filter(|state| state.session.game == path && !state.session.stopped)
        else {
            return;
        };
        state.session.stop(&mut |line| lines.push(line.to_owned()));
        let left = state
            .session
            .seen
            .len()
            .max(state.session.queue.counts().queued);
        for line in lines {
            self.push_log(&line);
        }
        self.push_log(&format!(
            "Auto fix stopped with {} lines left; the lines being translated finish first",
            format_count(left)
        ));
        let game = self.game_ref(path);
        crate::activity::emit(Some(&game), || {
            crate::activity::ActivityKind::Gameplay(
                crate::activity::GameplayEvent::AutoFixStopped { left },
            )
        });
    }

    /// Continue: Auto fix picks up the seen list again, with the game
    /// running or closed. A Translate stopped with it starts again too.
    #[allow(
        clippy::disallowed_methods,
        reason = "The Auto fix worker opens the seen list"
    )]
    pub(super) fn continue_auto_fix(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let path = entry.path.clone();
        let target = flow::target_language(&self.cfg_form());
        let Some(source) = self.selected_source(entry) else {
            return;
        };
        if self
            .auto_fix
            .as_ref()
            .is_some_and(|state| state.session.game != path)
        {
            self.push_log("Auto fix is busy with another game.");
            return;
        }
        if self.auto_fix_io.is_some() || self.auto_fix_end {
            return;
        }
        if self.auto_fix.is_none() {
            let cfg = self.cfg_form();
            let game_path = path.clone();
            self.auto_fix_io(path, move |log| {
                AutoFixDone::Continued(
                    crate::detect::Game::detect(&game_path.to_string_lossy()).map(|game| {
                        let copy = workdir::copy_path_for(&game_path, &target);
                        Session::resume(
                            &game,
                            &copy,
                            (&source, &target),
                            crate::engine::load_time(&game, &cfg),
                            log,
                        )
                    }),
                )
            });
            return;
        }
        self.finish_continue_auto_fix(&path);
    }

    fn finish_continue_auto_fix(&mut self, path: &Path) {
        let Some(state) = self.auto_fix.as_mut() else {
            return;
        };
        state.session.resume_work();
        let left = state
            .session
            .seen
            .len()
            .max(state.session.queue.counts().queued);
        self.push_log(&format!(
            "Auto fix continued with {} lines",
            format_count(left)
        ));
        let game = self.game_ref(path);
        crate::activity::emit(Some(&game), || {
            crate::activity::ActivityKind::Gameplay(
                crate::activity::GameplayEvent::AutoFixContinued { left },
            )
        });
        if self.stopped_translate.remove(path)
            && self
                .selected_entry()
                .is_some_and(|entry| entry.path == path)
        {
            self.translate_selected();
        }
    }

    /// "Forget these lines": empty the game's seen list.
    #[allow(
        clippy::disallowed_methods,
        reason = "The Auto fix worker opens and clears the seen list"
    )]
    pub(super) fn forget_seen_lines(&mut self) {
        self.confirm_forget = false;
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let path = entry.path.clone();
        let target = flow::target_language(&self.cfg_form());
        let Some(source) = self.selected_source(entry) else {
            return;
        };
        if self.auto_fix_io.is_some()
            || self.auto_fix_end
            || self
                .auto_fix_for(&path)
                .is_some_and(|session| session.running)
        {
            return;
        }
        let load_time = self.load_time_mode();
        let mut state = self
            .auto_fix_for(&path)
            .is_some()
            .then(|| self.auto_fix.take())
            .flatten();
        let game = path.clone();
        self.auto_fix_io(path, move |_| {
            let result = match &mut state {
                Some(state) => state.session.forget(),
                None => {
                    crate::autofix::seen::SeenList::for_game(&game, &source, &target, load_time)
                        .and_then(|mut list| {
                            list.clear()?;
                            list.sync()
                        })
                }
            };
            AutoFixDone::Forgot(state.map(|state| state.session), result)
        });
    }

    fn game_ref(&self, path: &Path) -> crate::activity::GameRef {
        crate::activity::GameRef {
            path: path.to_owned(),
            title: self
                .entries
                .iter()
                .find(|entry| entry.path == path)
                .map_or_else(String::new, |entry| {
                    library_panel::original_title(entry).to_owned()
                }),
        }
    }

    pub(super) fn auto_fix_for(&self, path: &Path) -> Option<&crate::autofix::Session> {
        self.auto_fix
            .as_ref()
            .map(|state| &state.session)
            .filter(|session| session.game == path)
    }

    /// Auto fix is asking the model, or has lines to ask, for this game.
    pub(super) fn auto_fix_working(&self, path: &Path) -> bool {
        self.auto_fix_for(path)
            .is_some_and(|session| !session.stopped && session.has_lines())
    }

    /// Auto fix is finishing this game's seen lines with the game closed.
    pub(super) fn auto_fix_finishing(&self, path: &Path) -> bool {
        self.auto_fix_for(path)
            .is_some_and(|session| !session.playing() && (!session.stopped || session.running))
    }

    /// Refresh the library on a background worker.
    pub(super) fn refresh_library(&mut self) {
        if let Some(ctl) = &self.library_ctl {
            self.library_dirty = true;
            ctl.cancel_trigger()();
            return;
        }
        self.library_dirty = false;
        self.library_progress = Some((0, 0));
        self.library_error = None;
        let cfg = self.cfg.clone();
        let pairs = self.pairs.clone();
        let tx = self.tx.clone();
        let ctl = Ctl::default();
        self.library_ctl = Some(ctl.clone());
        std::thread::spawn(move || {
            let mut log = |line: &str| {
                let _ = tx.send(Msg::Line(line.to_owned()));
            };
            if let Err(error) = crate::platform::lower_thread_priority() {
                log(&format!(
                    "could not lower library refresh priority: {error}"
                ));
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                refresh_entries(&cfg, &pairs, &tx, &ctl, &mut log)
            }));
            let _ = tx.send(Msg::LibraryDone(
                result.map_err(|_| i18n::tr("game-error-library-panicked")),
            ));
        });
    }

    pub(super) fn scan_selected(&mut self) {
        self.refresh_library();
    }
}

fn translating(jobs: &std::collections::HashMap<PathBuf, GameJob>, path: &Path) -> bool {
    jobs.get(path)
        .is_some_and(|job| job.kind == JobKind::Translate)
}

/// A refresh that read the disk before Translate recorded its start must not
/// take the game out of Translated.
fn keep_started(entry: &mut Entry, shown: &Entry) {
    entry.started |= shown.started;
    entry.last_started = entry.last_started.max(shown.last_started);
}

fn run_worker<F>(kind: JobKind, tx: Sender<Msg>, ctl: Ctl, work: F)
where
    F: FnOnce(Sender<Msg>, Ctl, &mut dyn FnMut(&str)) -> Result<String, String> + Send + 'static,
{
    std::thread::spawn(move || {
        let wire = tx.clone();
        llm::install_wire(move |line| {
            let _ = wire.send(Msg::Line(line.to_owned()));
        });
        let mut log = |line: &str| {
            let _ = tx.send(Msg::Line(line.to_owned()));
        };
        // Report the failed worker so its slot can be released on panic.
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            work(tx.clone(), ctl, &mut log)
        }));
        let result = out.unwrap_or_else(|_| Err(i18n::tr("game-error-worker-panicked")));
        let _ = tx.send(Msg::Done(kind, result));
    });
}

/// A launched game, held by a thread of its own: its error log is read again
/// every second, and once more with the link check after it exits, which the
/// window must not wait for.
pub(super) struct FollowedGame {
    pub copy: PathBuf,
    pub pid: u32,
    pub live: Option<pipeline::LiveProgress>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: std::thread::Thread,
}

impl FollowedGame {
    fn start(path: PathBuf, mut process: runner::RunningGame, tx: Sender<Msg>) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};
        let (copy, pid) = (process.copy().to_owned(), process.pid());
        let live = process.live_progress();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut next_report = Instant::now();
            loop {
                if stopping.swap(false, Ordering::Relaxed) {
                    process.stop();
                }
                let exited = !process.is_running();
                if exited || Instant::now() >= next_report {
                    next_report = Instant::now() + Duration::from_secs(1);
                    // The game must always be reported as exited, even when
                    // its log cannot be read.
                    let report =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| process.report()))
                            .unwrap_or_else(|_| {
                                Err(anyhow::anyhow!("reading it stopped unexpectedly"))
                            })
                            .unwrap_or_else(|error| {
                                let mut report = runner::BootReport::default();
                                report.problems.push(i18n::tr_args(
                                    "game-error-read-boot-log",
                                    &[("error", format!("{error:#}").into())],
                                ));
                                report
                            });
                    let message = Msg::BootReport {
                        path: path.clone(),
                        report,
                        exited,
                    };
                    if tx.send(message).is_err() || exited {
                        break;
                    }
                }
                std::thread::park_timeout(Duration::from_millis(100));
            }
        });
        Self {
            copy,
            pid,
            live,
            stop,
            thread: thread.thread().clone(),
        }
    }

    pub(super) fn stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.thread.unpark();
    }
}

pub(super) fn refresh_entries(
    cfg: &Settings,
    pairs: &std::collections::HashMap<PathBuf, (String, String)>,
    tx: &Sender<Msg>,
    ctl: &Ctl,
    log: &mut dyn FnMut(&str),
) {
    let mut entries = library::discover(cfg);
    for (entry, _) in &mut entries {
        let saved = cache::game_key(&entry.path)
            .ok()
            .and_then(|key| cfg.game(&key));
        let pair = pairs.get(&entry.path).cloned().or_else(|| {
            saved
                .filter(|g| g.source_language.is_some() || g.target_language.is_some())
                .map(|g| {
                    (
                        g.source_language.clone().unwrap_or_default(),
                        g.target_language
                            .clone()
                            .unwrap_or_else(|| flow::target_language(cfg)),
                    )
                })
        });
        if let Some((source, target)) = pair {
            if !source.trim().is_empty() && !source.eq_ignore_ascii_case("auto") {
                match flow::game_source_language(cfg, Some(&source), &entry.path) {
                    Ok(source) => entry.source = source,
                    Err(error) => log(&format!(
                        "could not read the source language for {}: {error:#}",
                        entry.path.display()
                    )),
                }
            }
            if !target.trim().is_empty() {
                entry.target.clone_from(&target);
                let copy = workdir::copy_path_for(&entry.path, &target);
                entry.copy = workdir::has_target_copy(&copy, &entry.path, &target).then_some(copy);
            }
        }
    }
    let _ = tx.send(Msg::Library(
        entries.iter().map(|(entry, _)| entry.clone()).collect(),
    ));
    library::check_progress(entries, cfg, ctl, |update| {
        let message = match update {
            library::CheckUpdate::Count(done, total) => Msg::LibraryProgress(done, total),
            library::CheckUpdate::Game(entry) => Msg::EntryProgress(entry),
            library::CheckUpdate::Error(error) => {
                log(&error);
                return;
            }
        };
        let _ = tx.send(message);
    });
}

pub(super) fn scan_on_worker(
    g: &crate::detect::Game,
    cfg: &Settings,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
) -> Result<ScanInfo, String> {
    if ctl.cancelled() {
        return Err("scan cancelled".into());
    }
    if !crate::engine::can_scan(g) {
        return Err(format!("Unsupported engine: {}", g.engine));
    }
    ctl.stage("Scanning game data");
    flow::take_in_translation_files(g, cfg, log);
    let source =
        flow::effective_source_language(cfg, None, &g.path).map_err(|e| format!("{e:#}"))?;
    if source.is_none() {
        log(flow::SOURCE_NOT_DETECTED);
    }
    let target = flow::target_language(cfg);
    let mut positions = None;
    let progress = library::measure_and_retain(g, cfg, source.as_deref(), &target, ctl, |scan| {
        positions = Some(std::sync::Arc::new(editor::Sources::remember(scan)));
    })
    .map_err(|e| e.to_string())?;
    Ok(ScanInfo {
        positions,
        path: g.path.clone(),
        source,
        target,
        translated_title: progress.title,
        unique: progress.total,
        cached: progress.translated,
        pending: progress.total.saturating_sub(progress.translated),
        refused: progress.refused,
        unscanned: progress.unscanned,
        tokens: progress.tokens,
        sections: progress.sections,
    })
}

pub(super) fn refresh_after_translate(
    g: &crate::detect::Game,
    cfg: &Settings,
    tx: &Sender<Msg>,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
) {
    match scan_on_worker(g, cfg, log, ctl) {
        Ok(scan) => {
            let _ = tx.send(Msg::Scan(scan));
        }
        Err(e) => log(&format!("could not refresh the scan after injection: {e}")),
    }
}

/// One game folder, detected on the worker (detection touches the disk, and a
/// cold Steam library of 105 folders is not instant).
fn detect_on_worker(path: &Path) -> Result<crate::detect::Game, String> {
    crate::detect::Game::detect(&path.display().to_string()).map_err(|e| e.to_string())
}

impl App {
    /// Translate, then write. There is no separate Inject button on purpose: a
    /// run that ended with cached text nobody injected is the failure a player
    /// could not see coming, so the step is not offered and cannot be skipped.
    pub(super) fn translate_selected(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let path = entry.path.clone();
        self.untranslated.retain(|key, _| key.path != path);
        let mut cfg = self.cfg_form();
        let again = self.again;
        let session = self.translator.session.clone();
        let hardware = self.translator.hardware.clone();
        let guests = self.translate_guests.clone();
        let default_target = flow::target_language(&cfg);
        let title_targets: Vec<flow::LibraryTitleTarget> = self
            .entries
            .iter()
            .filter(|e| {
                e.is_game()
                    && !e.is_copy
                    && e.progress
                        .as_ref()
                        .and_then(|p| p.title.as_deref())
                        .is_none()
            })
            .filter_map(|e| {
                let title = library_panel::original_title(e).to_owned();
                if title.trim().is_empty() {
                    return None;
                }
                let (source_lang, target_lang) = match self.pairs.get(&e.path) {
                    Some((s, t)) => (s.clone(), t.clone()),
                    None => (
                        e.source.clone().unwrap_or_default(),
                        if e.target.is_empty() {
                            default_target.clone()
                        } else {
                            e.target.clone()
                        },
                    ),
                };
                if source_lang.is_empty() || source_lang.eq_ignore_ascii_case("auto") {
                    return None;
                }
                Some(flow::LibraryTitleTarget {
                    path: e.path.clone(),
                    title,
                    source_lang,
                    target_lang,
                })
            })
            .collect();
        // Pressing Translate starts the game for this pair: it
        // moves to the top of Translated now, while it may still be queued.
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.path == path) {
            entry.started = true;
            entry.last_started = Some(std::time::SystemTime::now());
        }
        self.spawn_game(path.clone(), JobKind::Translate, move |tx, mut ctl, log| {
            let g = detect_on_worker(&path)?;
            // Persist it before waiting for the translator. A first run whose
            // source is still undetected is marked once detection finishes.
            if let Ok(Some(src)) = flow::effective_source_language(&cfg, None, &g.path) {
                let tgt = flow::target_language(&cfg);
                if !flow::same_language(&src, &tgt) {
                    crate::pipeline::mark_started(&src, &tgt, &g, log);
                }
            }
            // Every game can request a translation independently. A single
            // turn through the translator preserves the shared endpoint's
            // concurrency limit and the managed session's one active model.
            ctl.stage("Waiting for translator");
            let Some(_turn) = guests.lock_turn_cancellable(|| ctl.cancelled()) else {
                return Ok("Stopped while waiting for translator".into());
            };
            let hardware =
                hardware.unwrap_or_else(|| std::sync::Arc::new(crate::runtime::Hardware::detect()));
            if !title_targets.is_empty() && !ctl.cancelled() {
                for (game_path, title) in flow::translate_library_titles(
                    &title_targets,
                    &cfg,
                    log,
                    &ctl,
                    Some((&session, &hardware)),
                ) {
                    let _ = tx.send(Msg::LibraryTitle(game_path, title));
                }
            }
            ctl.guests = Some(guests.clone());
            flow::enable_live_translation(&g, &cfg, &mut ctl, log)
                .map_err(|error| format!("{error:#}"))?;
            let started = std::time::Instant::now();
            let stats = flow::translate_drafts_with_session(
                &g,
                &mut cfg,
                None,
                again,
                log,
                &ctl,
                Some((&session, &hardware)),
            );
            flow::end_live_translation(&ctl);
            let stats = stats.map_err(|error| format!("{error:#}"))?;
            if stats.already_in_language() {
                refresh_after_translate(&g, &cfg, &tx, log, &ctl);
                return Ok(flow::already_in_language(&stats.target_lang));
            }
            if stats.translate_during_play {
                refresh_after_translate(&g, &cfg, &tx, log, &ctl);
                return Ok(flow::TRANSLATE_DURING_PLAY.into());
            }
            let _ = tx.send(Msg::Speed(flow::lines_per_minute(
                stats.translated,
                started.elapsed(),
            )));
            let pair = PairKey::new(g.path.clone(), &stats.source_lang, &stats.target_lang);
            let left = flow::untranslated_lines(&stats);
            if !left.is_empty() && !ctl.cancelled() {
                let _ = tx.send(Msg::Untranslated(pair, left));
            }
            queue_injection(&g, cfg, &stats, &tx)?;
            Ok(flow::summary_line(&stats))
        });
    }

    /// Auto fix was switched for a game. A watched game starts or ends its
    /// session at once; one without the monitor needs a restart.
    pub(super) fn auto_fix_changed(&mut self, path: &Path, on: bool) {
        let watched = self.watch.as_mut().filter(|watch| watch.path == path);
        let watching = watched.is_some();
        if let Some(watch) = watched {
            watch.auto_fix = on;
        }
        if !on {
            self.cancel_auto_fix_restart(path);
            if self.auto_fix_for(path).is_some() {
                self.end_auto_fix();
            }
        } else if watching {
            self.start_auto_fix();
        } else if self.playing(path) {
            self.push_log("Auto fix starts the next time the game starts.");
        }
    }

    fn cancel_auto_fix_restart(&mut self, path: &Path) {
        if self.auto_fix_restart.as_deref() == Some(path) {
            self.auto_fix_restart = None;
        }
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "The Auto fix worker attaches to the game and opens its seen list"
    )]
    fn start_auto_fix(&mut self) {
        let Some(watch) = &self.watch else {
            return;
        };
        if !watch.auto_fix || watch.key.source.is_empty() {
            return;
        }
        if self.auto_fix_io.is_some() || self.auto_fix_end || self.auto_fix_closed.is_some() {
            self.auto_fix_restart = Some(watch.path.clone());
            return;
        }
        if self.auto_fix_for(&watch.path).is_some_and(Session::playing) {
            return;
        }
        // Finish the old session, including its last write, before opening
        // any seen list for the next session.
        if self
            .auto_fix
            .as_ref()
            .is_some_and(|state| state.session.game != watch.path)
        {
            self.auto_fix_restart = Some(watch.path.clone());
            self.end_auto_fix();
            return;
        }
        if self
            .auto_fix
            .as_ref()
            .is_some_and(|state| state.session.running)
        {
            self.auto_fix_restart = Some(watch.path.clone());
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
        let cfg = self.cfg_for_game(&path, &source, &target);
        let collector = watch.session.collector.clone();
        let mut session = self.auto_fix.take().map(|state| state.session);
        let game_path = path.clone();
        self.auto_fix_io(path, move |log| {
            let start =
                crate::detect::Game::detect(&game_path.to_string_lossy()).and_then(|game| {
                    match session.take() {
                        Some(mut session) => {
                            session.attach(&game, &collector, log)?;
                            Ok(session)
                        }
                        None => Session::start(
                            &game,
                            &copy,
                            (&source, &target),
                            crate::engine::load_time(&game, &cfg),
                            &collector,
                            log,
                        ),
                    }
                });
            AutoFixDone::Started(start.map(|mut session| {
                session.background_play_io();
                session
            }))
        });
    }

    /// Load the Self Host model in the background while the game starts. It
    /// holds the translator turn, so the first batch waits for it instead of
    /// loading a second copy.
    #[allow(
        clippy::disallowed_methods,
        reason = "Prewarming holds the translator turn on a worker"
    )]
    fn prewarm_auto_fix(&self) {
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

    /// Monitoring stopped, usually because the game closed: Auto fix finishes
    /// the lines it still has, unless it was stopped or has none.
    #[allow(
        clippy::disallowed_methods,
        reason = "The Auto fix worker releases the play files"
    )]
    fn auto_fix_game_closed(&mut self, path: &Path) {
        // Only the matching Auto fix session can queue its close. In
        // particular, a replacement watch can close before the old batch
        // returns, without replacing the old session's pending close.
        let matches = self.auto_fix.as_ref().map_or_else(
            || {
                self.auto_fix_io
                    .as_ref()
                    .is_some_and(|job| job.path == path)
            },
            |state| state.session.game == path,
        );
        if !matches {
            return;
        }
        if self.auto_fix_io.is_some()
            || self
                .auto_fix_for(path)
                .is_some_and(|session| session.running)
        {
            self.auto_fix_closed = Some(path.to_owned());
            return;
        }
        let mut session = self
            .auto_fix
            .take()
            .expect("matching Auto fix session")
            .session;
        let translating = self
            .game_jobs
            .get(path)
            .is_some_and(|job| job.kind == JobKind::Translate);
        self.auto_fix_io(path.to_owned(), move |_| {
            let left = session.game_closed(translating);
            AutoFixDone::Closed(session, left)
        });
    }

    /// End the session and flush its seen writer off the frame thread.
    #[allow(
        clippy::disallowed_methods,
        reason = "The Auto fix worker drains the seen writer"
    )]
    pub(super) fn end_auto_fix(&mut self) {
        if self.auto_fix_io.is_some()
            || self
                .auto_fix
                .as_ref()
                .is_some_and(|state| state.session.running)
        {
            self.auto_fix_end = true;
            return;
        }
        let Some(state) = self.auto_fix.take() else {
            return;
        };
        let path = state.session.game.clone();
        if self.auto_fix_closed.as_ref() == Some(&path) {
            self.auto_fix_closed = None;
        }
        let translating = self
            .game_jobs
            .get(&path)
            .is_some_and(|job| job.kind == JobKind::Translate);
        let (source, target) = (state.session.source.clone(), state.session.target.clone());
        self.auto_fix_io(path, move |log| {
            let summary = state.session.end(translating, log);
            AutoFixDone::Ended(source, target, summary)
        });
    }

    fn finish_end_auto_fix(
        &mut self,
        path: PathBuf,
        source: String,
        target: String,
        summary: Summary,
    ) {
        // The answers are in the cache and the live table. They are built
        // into the data files once the game has closed and Auto fix has
        // finished or stopped, as after Translate.
        if summary.fixed > 0 {
            let cfg = self.cfg_for_game(&path, &source, &target);
            let request = flow::PendingInjection::for_pair(cfg, source, target);
            self.pending_injections
                .entry(path.clone())
                .or_insert(request);
        }
        if summary.left > 0 {
            self.push_log(&format!(
                "Auto fix: {} lines are left in the seen list; they go first next time",
                format_count(summary.left)
            ));
        }
        // The session's summary is an Activity entry, with every line Auto
        // fix couldn't translate; the game page keeps only the counts.
        if summary.fixed > 0
            || !summary.couldnt.is_empty()
            || summary.left > 0
            || !summary.skipped.is_empty()
        {
            let game = self.game_ref(&path);
            crate::activity::emit(Some(&game), || {
                crate::activity::ActivityKind::Gameplay(
                    crate::activity::GameplayEvent::AutoFixSession {
                        fixed: summary.fixed,
                        couldnt: summary.couldnt.clone(),
                        left: summary.left,
                        skipped: summary.skipped.clone(),
                        dropped: summary.dropped.len(),
                    },
                )
            });
        }
        let fixed = summary.fixed;
        self.auto_fix_last.insert(path, summary);
        if fixed > 0 {
            self.refresh_library();
        }
    }

    /// Count the handed lines a running Translate has answered, every two
    /// seconds, off the UI thread.
    fn count_handed(&mut self, path: &Path) {
        let Some(session) = self.auto_fix_for(path) else {
            return;
        };
        let sources: Vec<String> = session
            .queue
            .handed()
            .iter()
            .map(|item| item.source.clone().unwrap_or_else(|| item.text.clone()))
            .collect();
        if sources.is_empty() {
            self.handed_done = None;
            return;
        }
        let now = std::time::Instant::now();
        if self
            .handed_check
            .is_some_and(|at| now.duration_since(at) < std::time::Duration::from_secs(2))
        {
            return;
        }
        let (source, target) = (session.source.clone(), session.target.clone());
        self.handed_check = Some(now);
        let tx = self.tx.clone();
        let path = path.to_owned();
        std::thread::spawn(move || {
            let Ok(cache) = cache::TranslationCache::for_game(&path, &source, &target) else {
                return;
            };
            let done = sources
                .iter()
                .filter(|line| cache.get(line).is_some())
                .count();
            let _ = tx.send(Msg::HandedDone(path, done));
        });
    }

    /// Read the game's signals, then hand ready lines to a running Translate
    /// or start the next Auto fix batch. With the game closed, the seen lines
    /// are finished; the session ends once they are done or it is stopped.
    #[allow(
        clippy::disallowed_methods,
        reason = "The batch worker holds the translator turn and updates counts while the frame only checks one working copy directory"
    )]
    fn poll_auto_fix(&mut self) {
        self.advance_auto_fix();
        if self.auto_fix_io.is_some() || self.auto_fix_end || self.auto_fix_closed.is_some() {
            return;
        }
        let Some(path) = self
            .auto_fix
            .as_ref()
            .map(|state| state.session.game.clone())
        else {
            return;
        };
        let collector = self
            .watch
            .as_ref()
            .filter(|watch| watch.path == path)
            .map(|watch| watch.session.collector.clone());
        let now = std::time::Instant::now();
        let mut lines = Vec::new();
        if let Some((collector, state)) = collector.zip(self.auto_fix.as_mut()) {
            if state.session.playing() {
                state
                    .session
                    .absorb(&collector, now, &mut |line| lines.push(line.to_owned()));
            }
        }
        for line in lines {
            self.push_log(&line);
        }
        let Some(state) = &mut self.auto_fix else {
            return;
        };
        if !state.session.playing()
            && !state.session.running
            && (state.session.stopped || !state.session.has_lines())
        {
            self.end_auto_fix();
            return;
        }
        let translate = self
            .game_jobs
            .get(&path)
            .filter(|job| job.kind == JobKind::Translate)
            .map(|job| job.ctl.clone());
        if let Some(ctl) = translate {
            let Some(state) = &mut self.auto_fix else {
                return;
            };
            if !state.session.stopped {
                let texts = state.session.queue.hand_to_translate();
                if !texts.is_empty() {
                    ctl.promote(texts);
                }
            }
            self.count_handed(&path);
            return;
        }
        if state.session.running && state.session.queue.has_seen_waiting() {
            if let Some(job) = self
                .game_jobs
                .get(&path)
                .filter(|job| job.kind == JobKind::AutoFix)
            {
                job.ctl.preempt();
            }
        }
        let blocked = self.game_jobs.contains_key(&path)
            || self.copy_work.contains_key(&path)
            || self.launch_jobs.contains_key(&path)
            || self.job.is_some()
            || self.editor_working();
        let shape =
            crate::autofix::Shape::for_translator(&self.cfg, Some(&self.translator.session));
        let Some(state) = &mut self.auto_fix else {
            return;
        };
        state.session.queue.set_shape(shape);
        if blocked || !state.session.ready(now) {
            return;
        }
        let copy = state.session.copy.clone();
        if !copy.is_dir() {
            return;
        }
        let batch = state.session.queue.take_batch();
        let scan = state.session.scan.clone();
        state.session.running = true;
        let (source, target) = (state.session.source.clone(), state.session.target.clone());
        let detected = state.session.detected_game().cloned();
        let cfg = self.cfg_for_game(&path, &source, &target);
        let (model_checked, game_noted) = self
            .auto_fix
            .as_mut()
            .expect("auto fix session")
            .session
            .begin_batch(&cfg);
        let hardware = self.translator.hardware.clone();
        let session = self.translator.session.clone();
        let guests = self.translate_guests.clone();
        let worker_path = path.clone();
        self.spawn_game(path.clone(), JobKind::AutoFix, move |tx, mut ctl, log| {
            let path = worker_path;
            let _turn = guests.lock_turn();
            let game = match detected {
                Some(game) if game.path == path && game.path.is_dir() => game,
                _ => detect_on_worker(&path)?,
            };
            let hardware =
                hardware.unwrap_or_else(|| std::sync::Arc::new(crate::runtime::Hardware::detect()));
            ctl.live_copy = Some(copy);
            ctl.scan = Some(scan);
            ctl.set_model_checked(model_checked);
            ctl.set_game_noted(game_noted);
            let result = crate::autofix::run_batch(
                &game,
                &cfg,
                (&source, &target),
                &batch,
                &ctl,
                Some((&session, &hardware)),
                log,
            )
            .map_err(|error| format!("{error:#}"));
            let summary = match &result {
                Ok(result) => format!(
                    "{} of {} lines fixed",
                    format_count(result.fixed.len()),
                    format_count(batch.len())
                ),
                Err(error) => error.clone(),
            };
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
            let failed = result.is_err();
            let _ = tx.send(Msg::AutoFix(Box::new(result)));
            if failed {
                Err(summary)
            } else {
                Ok(summary)
            }
        });
        if !self.game_jobs.contains_key(&path) {
            // The job could not start; the lines go back to the queue.
            if let Some(state) = &mut self.auto_fix {
                state.session.running = false;
                state.session.cancel_batch_start();
                state.session.queue.requeue();
            }
        }
    }

    fn auto_fix_result(&mut self, result: Result<crate::autofix::BatchResult, String>) {
        let Some(state) = &mut self.auto_fix else {
            return;
        };
        state.session.running = false;
        let mut unsaved = None;
        let mut failed = None;
        let mut dropped = Vec::new();
        match result {
            Ok(result) => {
                match state.session.finish_batch(&result) {
                    Ok(lines) => dropped = lines,
                    Err(error) => {
                        unsaved = Some(format!("Auto fix could not save the seen list: {error:#}"));
                    }
                }
                let game = crate::activity::GameRef {
                    path: state.session.game.clone(),
                    title: self
                        .entries
                        .iter()
                        .find(|entry| entry.path == state.session.game)
                        .map_or_else(String::new, |entry| {
                            library_panel::original_title(entry).to_owned()
                        }),
                };
                crate::activity::emit(Some(&game), || {
                    crate::activity::ActivityKind::Gameplay(
                        crate::activity::GameplayEvent::AutoFix {
                            lines: result.fixed.len() + result.failed.len(),
                            fixed: result.fixed.len(),
                            couldnt: result.failed.len(),
                            improve: None,
                            retried: result.retried,
                            millis: (result.seconds * 1000.0) as u64,
                            asked: Some(result.asked),
                            translate_millis: Some((result.translate_seconds * 1000.0) as u64),
                            skipped: result.skipped.clone(),
                            requests: Some(result.requests),
                            slots: (result.requests > 0).then_some(result.slots),
                        },
                    )
                });
                self.invalidate_pair_disk();
            }
            Err(error) => {
                match state.session.abandon_batch() {
                    Ok(lines) => dropped = lines,
                    Err(save) => {
                        unsaved = Some(format!("Auto fix could not save the seen list: {save:#}"));
                    }
                }
                failed = Some(format!("Auto fix: a batch failed: {error}"));
            }
        }
        if let Some(problem) = unsaved {
            self.report_problem(None, &problem);
        }
        if !dropped.is_empty() {
            self.push_log(&format!(
                "Auto fix: {} lines failed a second time and left the seen list; Activity lists them",
                format_count(dropped.len())
            ));
        }
        // With no session panel this reaches the player through the log
        // and Activity.
        if let Some(line) = failed {
            self.push_log(&line);
        }
    }

    /// Launch. A game with no working copy gets one first — a straight copy of
    /// the untouched original into the translation directory — so `Play` means
    /// "let me see this game" whether or not anything has been translated. The
    /// original folder is never launched (it still holds only source text) and
    /// never written.
    pub(super) fn play_selected(&mut self) {
        if self.playing_this() || self.selected_entry().is_none() {
            return;
        }
        let gamescope = self.gamescope_for_launch();
        let gamescope_fullscreen = self.gamescope_fullscreen && gamescope;
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let path = entry.path.clone();
        let complete = self.selected_progress(entry).is_some_and(|p| p.complete());
        let game = entry.name.clone();
        let proton = self.proton.clone();
        let cfg = self.cfg_form();
        // Auto fix needs the screen monitor and turns it on for the session.
        let translated = self
            .selected_progress(entry)
            .is_some_and(|p| p.translated > 0);
        let auto_fix = self.auto_fix_on(entry, translated);
        let monitor = self.monitor || auto_fix;
        // Start loading a Self Host model immediately when Play is pressed, so
        // it overlaps with preparing, launching and scanning the game.
        if auto_fix {
            self.prewarm_auto_fix();
        }
        #[cfg(test)]
        let scan_gate = self.scan_gate.clone();
        let translating = self
            .active_game_job()
            .is_some_and(|job| job.kind == JobKind::Translate);
        // The monitor outlives this job and its channel.
        let monitor_log = self.tx.clone();
        let translator = crate::engine::unity::session::Translator {
            source: cfg.translation.source_language.clone(),
            target: cfg.translation.target_language.clone(),
            guests: self.translate_guests.clone(),
            session: self.translator.session.clone(),
            hardware: self.translator.hardware.clone(),
        };
        let translating_gpu = match self.active_translation_device() {
            Some(crate::activity::TranslatorDevice::Gpu { id, .. }) => id,
            _ => None,
        };
        self.spawn_game(path.clone(), JobKind::Launch, move |tx, ctl, log| {
            let tgt = flow::target_language(&cfg);
            let g = runner::detect_play_original(&path, &tgt).map_err(|e| e.to_string())?;
            if g.engine != crate::engine::EngineKind::Unity {
                runner::require_playable(&g.path).map_err(|e| e.to_string())?;
            }
            let source =
                flow::effective_source_language(&cfg, None, &g.path).map_err(|e| e.to_string())?;
            let wd = flow::prepare_for_play(
                &g,
                &cfg,
                source.as_deref(),
                complete,
                translating,
                &ctl,
                log,
            )
            .map_err(|error| format!("{error:#}"))?;
            let watch = if monitor && g.engine.caps().observer {
                let src = source.unwrap_or_else(|| {
                    log(flow::SOURCE_NOT_DETECTED);
                    String::new()
                });
                let capture = observe::Capture::start(&g, &wd).map_err(|e| e.to_string())?;
                Some((capture, src, tgt))
            } else {
                None
            };
            let mut opts = runner::LaunchOptions::from_config(&cfg);
            opts.proton = (!proton.is_empty()).then_some(proton.as_str());
            opts.gamescope = gamescope;
            opts.gamescope_fullscreen = gamescope_fullscreen;
            opts.translating_gpu = translating_gpu.as_deref();
            opts.translator = Some(&translator);
            let stop = ctl.cancellation();
            opts.stop = Some(&stop);
            // From here the Play button says "Starting…" instead of naming the
            // copy, because there is nothing left of the copy to build.
            ctl.stage(if runner::needs_preparing(&wd) {
                flow::PREPARING_GAME
            } else {
                flow::STARTING_GAME
            });
            let process = match runner::launch_game(&wd, &opts, watch.as_ref().map(|w| &w.0), log) {
                Err(error) if ctl.cancelled() => return Ok(format!("{error:#}")),
                Err(error) if g.engine == crate::engine::EngineKind::Unity => {
                    return Err(format!("{error:#}"));
                }
                process => process.map_err(|e| e.to_string())?,
            };
            let pid = process.pid();
            // The collector reads the whole game as it starts, so it starts
            // here rather than on the window's thread.
            let watch = watch.map(|(capture, src, tgt)| {
                let (feed, dir) = (
                    crate::game_store::copy_path(wd.as_ref(), observe::FEED_FILE),
                    observe::feed_dir(&g),
                );
                log(&format!(
                    "monitor: feed {} → {}",
                    feed.display(),
                    dir.display()
                ));
                #[cfg(test)]
                if let Some(gate) = &scan_gate {
                    gate();
                }
                let session = observe::start_session(
                    &feed,
                    &dir,
                    &cfg,
                    &src,
                    &tgt,
                    observe::DEFAULT_PORT,
                    move |m: &str| {
                        let _ = monitor_log.send(Msg::Line(m.to_string()));
                    },
                )
                .map_err(|error| format!("{error:#}"));
                Box::new(WatchLaunch {
                    auto_fix,
                    game_key: cache::game_key(&g.path).ok(),
                    capture,
                    session,
                    src,
                    tgt,
                })
            });
            let _ = tx.send(Msg::Launched {
                process,
                game,
                path: g.path,
                watch,
            });
            Ok(format!("launched {} (pid {pid})", g.title))
        });
    }
}

fn queue_injection(
    game: &crate::detect::Game,
    cfg: Settings,
    stats: &pipeline::Stats,
    tx: &Sender<Msg>,
) -> Result<(), String> {
    let request = flow::PendingInjection::for_translation(game, cfg, stats)
        .map_err(|error| format!("{error:#}"))?;
    tx.send(Msg::TranslationReady(Box::new(request)))
        .map_err(|_| "The game page closed before the working copy could be updated".into())
}

impl App {
    pub(super) fn rebuild_selected(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let path = entry.path.clone();
        if self.playing(&path) {
            return;
        }
        self.confirm_rebuild = false;
        let mode = if self.replace_saves {
            workdir::CopyMode::ReplaceSaves
        } else {
            workdir::CopyMode::Rebuild
        };
        let cfg = self.cfg_form();
        self.spawn_game(path.clone(), JobKind::Rebuild, move |tx, ctl, log| {
            let game = detect_on_worker(&path)?;
            let target = flow::target_language(&cfg);
            let source = flow::effective_source_language(&cfg, None, &game.path)
                .map_err(|e| format!("{e:#}"))?;
            let copy = if let Some(source) = source {
                let report =
                    flow::inject_game_with_mode(&game, &cfg, &source, &target, mode, log, &ctl)
                        .map_err(|e| format!("{e:#}"))?;
                let _ = tx.send(Msg::TranslationNotice(path.clone(), report.notice.clone()));
                report.workdir
            } else {
                workdir::prepare_with_mode(&game, &target, &target, mode, log)
                    .map_err(|e| format!("{e:#}"))?
            };
            Ok(format!("Rebuilt {}", copy.display()))
        });
    }

    /// Switch a game's working copy to the recorded mode. The Play button
    /// says "Copying… N%" while it runs; saves are kept either way.
    pub(super) fn switch_selected(&mut self, path: PathBuf, to_copy: bool) {
        let mut cfg = self.cfg_form();
        if to_copy {
            cfg.playing.translation_mode = Some(crate::game_mode::GameMode::GameCopy);
        } else if cfg.playing.translation_mode != Some(crate::game_mode::GameMode::ScreenOnly) {
            cfg.playing.translation_mode = Some(crate::game_mode::GameMode::LoadTime);
        }
        let game_path = path.clone();
        self.spawn_game(path.clone(), JobKind::Switch, move |tx, ctl, log| {
            let path = game_path;
            let game = detect_on_worker(&path)?;
            let source = flow::effective_source_language(&cfg, None, &game.path)
                .map_err(|e| format!("{e:#}"))?;
            let done = crate::game_mode::switch(&game, &cfg, to_copy, source.as_deref(), log, &ctl)
                .map_err(|e| format!("{e:#}"))?;
            let _ = tx.send(Msg::TranslationNotice(path.clone(), done.notice.clone()));
            let mut summary = if to_copy {
                format!(
                    "translations written into the game copy {}",
                    done.copy.display()
                )
            } else {
                format!("{} now uses load-time translation", done.copy.display())
            };
            if let Some(backup) = &done.backup {
                summary.push_str(&format!(
                    "; data files changed outside RPGT backed up to {}",
                    backup.display()
                ));
            }
            Ok(summary)
        });
        if !self.game_jobs.contains_key(&path) {
            // It could not start: the toggle goes back.
            if let Some(before) = self.switching.remove(&path) {
                self.save_mode(&path, before);
            }
        }
    }

    /// Clear translations for the selected game and its active language pair.
    /// Other games keep their translation files and cache entries.
    pub(super) fn clear_cache(&mut self) {
        if self.busy() {
            return;
        }
        self.confirm_clear = false;
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let path = entry.path.clone();
        let cfg = self.cfg_form();
        let tgt = flow::target_language(&cfg);
        self.spawn(JobKind::ClearCache, move |tx, _ctl, log| {
            let src = flow::effective_source_language(&cfg, None, &path)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| flow::SOURCE_NOT_DETECTED.to_owned())?;
            let n = format_count(
                flow::clear_game_translations(&path, &cfg, &src, &tgt)
                    .map_err(|e| e.to_string())?,
            );
            let _ = tx.send(Msg::GameCleared(path.clone(), src.clone(), tgt.clone()));
            log(&format!(
                "cleared {n} cached translation(s) for {src} → {tgt}"
            ));
            Ok(format!("cache cleared — {n} string(s) for {src} → {tgt}"))
        });
    }

    /// Show the last successful discovery while the live request runs.
    pub(super) fn load_model_choices(&mut self) {
        let base = provider::normalize_base(self.cfg.connection.api_url.as_deref().unwrap_or(""));
        self.models = provider::cached_models(&base);
        self.models_at = base;
    }

    pub(super) fn refresh_models(&mut self) {
        let cfg = if self.translator.connecting {
            match self.draft_endpoint_settings() {
                Ok(cfg) => cfg,
                Err(error) => {
                    self.settings_error = Some(error);
                    return;
                }
            }
        } else if matches!(
            config::translator(&self.cfg),
            Ok(config::Translator::Endpoint)
        ) {
            self.cfg.clone()
        } else {
            return;
        };
        let base = provider::normalize_base(cfg.connection.api_url.as_deref().unwrap_or(""));
        if base.is_empty() {
            return;
        }
        if self.models_at != base {
            self.models = provider::cached_models(&base);
            self.models_at.clone_from(&base);
        }
        self.model_list_request += 1;
        self.model_list_pending = true;
        self.model_list_error = None;
        let request = self.model_list_request;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = provider::refresh_models(&cfg).map_err(|error| error.to_string());
            let _ = tx.send(Msg::Models {
                request,
                base,
                result,
            });
        });
    }

    pub(super) fn probe(&mut self) {
        let cfg = self.cfg_form();
        self.model_list_error = None;
        self.spawn(JobKind::Probe, move |tx, _ctl, log| {
            let prof = provider::probe_configured(&cfg, log).map_err(|error| error.to_string())?;
            if prof.base.is_empty() {
                return Err(config::NO_ENDPOINT.into());
            }
            if !prof.probed_ok {
                return Err(format!("{} did not answer", prof.base));
            }
            let _ = tx.send(Msg::EndpointReady);
            let thinks = match prof.thinking {
                Some(true) => "thinks",
                Some(false) => "does not think",
                None => "thinking unknown",
            };
            Ok(format!("{} · {} · {thinks}", prof.dialect, prof.model))
        });
    }

    /// The error card's Retry: the same job again, not a guess at a smaller one.
    pub(super) fn retry(&mut self, kind: JobKind) {
        match kind {
            JobKind::Scan => self.scan_selected(),
            JobKind::Translate => self.translate_selected(),
            JobKind::AutoFix => {}
            JobKind::Inject => {
                if let Some(path) = self.selected_entry().map(|entry| entry.path.clone()) {
                    if let Some(request) = self.retry_injections.remove(&path) {
                        self.pending_injections.insert(path, request);
                        self.apply_ready_translations();
                    }
                }
            }
            JobKind::Launch => self.play_selected(),
            JobKind::Probe => self.test_active(),
            JobKind::Download => {
                let failed = self.translator.failed_download;
                if let Some(model) = failed.or_else(|| self.model_pending().ok().flatten()) {
                    self.download_model(model);
                }
            }
            JobKind::ClearCache => self.clear_cache(),
            JobKind::Rebuild => self.rebuild_selected(),
            JobKind::AddModel => self.start_add_model(),
            JobKind::Switch => {
                if let Some(entry) = self.selected_entry().cloned() {
                    let on = !self.game_copy(&entry);
                    self.set_game_copy(&entry, on, true);
                }
            }
        }
    }
}

impl App {
    /// Take everything the workers have sent since the last frame.
    pub(super) fn pump(&mut self, ctx: &egui::Context) {
        if let Some(editor) = &mut self.editor {
            editor.pump(ctx);
        }
        let mut update_logs = Vec::new();
        self.update
            .poll(&mut |line| update_logs.push(line.to_owned()));
        for line in update_logs {
            self.push_log(&line);
        }
        self.finish_copy_work();
        let mut received: Vec<_> = self.rx.try_iter().map(|msg| (None, msg)).collect();
        for (path, job) in self.game_jobs.iter().chain(&self.launch_jobs) {
            received.extend(job.messages.try_iter().map(|msg| (Some(path.clone()), msg)));
        }
        for (game, m) in received {
            match m {
                Msg::Line(l) => self.push_log(&l),
                Msg::SettingsProblem(error) => self.settings_error = Some(error),
                Msg::LibraryFolderChecked(raw, result) => self.finish_library_folder(raw, result),
                Msg::BootReport {
                    path,
                    report,
                    exited,
                } => self.boot_report(&path, report, exited),
                Msg::ModeKept(path, before, error) => {
                    // The toggle goes back.
                    self.save_mode(&path, before);
                    self.play_after_switch.remove(&path);
                    self.report_problem(
                        self.entries.iter().find(|entry| entry.path == path),
                        &format!("could not switch the working copy's translation mode: {error}"),
                    );
                }
                Msg::OutsideChanges(path, changes) => self.outside_changes(path, changes),
                Msg::ExistingMode(path, copy) => {
                    if crate::game_mode::recorded(&self.cfg, &path).is_none() {
                        self.save_game_copy(&path, copy);
                    }
                }
                Msg::GameCleared(path, source, target) => {
                    self.invalidate_pair_disk();
                    let pair = PairKey::new(path.clone(), &source, &target);
                    self.untranslated.retain(|key, _| *key != pair);
                    self.editor_undo.retain(|key, _| *key != pair);
                    if let Some(entry) = self.entries.iter_mut().find(|e| e.path == path) {
                        entry.started = false;
                        entry.last_started = None;
                        entry.progress = None;
                    }
                    if self.scan.as_ref().is_some_and(|scan| scan.path == path) {
                        self.scan = None;
                    }
                }
                Msg::AutoFix(result) => self.auto_fix_result(*result),
                Msg::HandedDone(path, done) => self.handed_done = Some((path, done)),
                Msg::TranslationReady(request) => {
                    if let Some(path) = game {
                        self.pending_injections.insert(path, *request);
                    }
                }
                Msg::LibraryProgress(done, total) => self.library_progress = Some((done, total)),
                Msg::LibraryDone(result) => {
                    self.library_progress = None;
                    self.library_ctl = None;
                    if let Err(error) = result {
                        self.report_problem(None, &error);
                        self.library_error = Some(error);
                    }
                }
                Msg::Library(entries) if !self.library_dirty => {
                    // A re-list must not lose the game someone is looking at, so
                    // the selection is kept by path rather than by index.
                    let keep = self
                        .selected
                        .and_then(|i| self.entries.get(i))
                        .map(|e| e.path.clone());
                    let previous: std::collections::HashMap<_, _> = self
                        .entries
                        .iter()
                        .map(|entry| (entry.path.as_path(), entry))
                        .collect();
                    self.entries = entries
                        .into_iter()
                        .map(|mut entry| {
                            if let Some(old) = previous.get(entry.path.as_path()) {
                                if old.source == entry.source && old.target == entry.target {
                                    entry.progress.clone_from(&old.progress);
                                }
                                if translating(&self.game_jobs, &entry.path) {
                                    keep_started(&mut entry, old);
                                }
                            }
                            entry
                        })
                        .collect();
                    self.selected = keep
                        .as_ref()
                        .and_then(|p| self.entries.iter().position(|e| &e.path == p));
                }
                Msg::Library(_) => {}
                Msg::Scan(info) => {
                    if let Some(entry) = self.entries.iter_mut().find(|e| e.path == info.path) {
                        entry.source.clone_from(&info.source);
                        entry.target.clone_from(&info.target);
                        entry.progress = Some(library::Progress {
                            total: info.unique,
                            translated: info.cached,
                            title: info.translated_title.clone(),
                            refused: info.refused,
                            unscanned: info.unscanned,
                            tokens: info.tokens.clone(),
                            sections: info.sections.clone(),
                        });
                    }
                    if self
                        .selected_entry()
                        .is_some_and(|entry| entry.path == info.path)
                    {
                        if self.source.trim().is_empty() || self.source.eq_ignore_ascii_case("auto")
                        {
                            if let Some(src) = &info.source {
                                self.source = display_language(src);
                            }
                        }
                        self.scan = Some(info);
                    }
                }
                Msg::EntryProgress(mut entry) if !self.library_dirty => {
                    let entry_path = entry.path.clone();
                    let detected_source = entry.source.clone();
                    if let Some(current) = self.entries.iter_mut().find(|e| e.path == entry_path) {
                        if translating(&self.game_jobs, &entry_path) {
                            keep_started(&mut entry, current);
                        }
                        *current = *entry;
                    }
                    if self
                        .selected_entry()
                        .is_some_and(|selected| selected.path == entry_path)
                        && (self.source.trim().is_empty()
                            || self.source.eq_ignore_ascii_case("auto"))
                    {
                        if let Some(src) = detected_source {
                            self.source = display_language(&src);
                        }
                    }
                }
                Msg::EntryProgress(_) => {}
                Msg::LibraryTitle(path, title) => {
                    if let Some(entry) = self.entries.iter_mut().find(|e| e.path == path) {
                        let progress = entry.progress.get_or_insert_with(Default::default);
                        progress.title = Some(title.clone());
                    }
                    if let Some(scan) = self.scan.as_mut().filter(|scan| scan.path == path) {
                        scan.translated_title = Some(title);
                    }
                }
                Msg::Untranslated(pair, left) => {
                    self.untranslated.insert(pair, left);
                }
                Msg::DataSize(size) => self.data_size = Some(size),
                Msg::Hardware(hardware) => self.set_detected_hardware(hardware),
                Msg::Local(services) => self.translator.local = Some(services),
                Msg::ConnectionSelected(changes) => self.apply_connection(changes),
                Msg::ConnectionModels(id, models) => {
                    self.translator.online_connections.insert(id.clone());
                    self.translator.connection_models.insert(id, models);
                }
                Msg::PickerAvailability(available) => {
                    self.picker_available = Some(available);
                }
                Msg::FolderPicked(path) => {
                    self.picking_folder = false;
                    if let Some(path) = path {
                        self.start_library_folder(path.to_string_lossy().into_owned(), ctx);
                    }
                }
                Msg::GgufPicked(path) => {
                    self.picking_gguf = false;
                    if let Some(path) = path {
                        self.translator.own.input = path.to_string_lossy().into_owned();
                        self.start_add_model();
                    }
                }
                Msg::EndpointReady => {
                    self.translator.tested = true;
                    if !self.translator.connecting {
                        self.load_model_choices();
                    }
                }
                Msg::ConnectionSaved(changes) => {
                    if let Ok(Some(profile)) = config::active_connection(&changes.clone().into()) {
                        self.translator.online_connections.insert(profile.id);
                    }
                    self.translator.connecting = false;
                    self.api_key.clear();
                    self.apply_connection(changes);
                    self.translator.tested = true;
                }
                Msg::NetworkScan(result, cancelled) => {
                    self.translator.scan = None;
                    match result {
                        Ok(services) if !cancelled || !services.is_empty() => {
                            self.translator.scan_results = Some(services);
                        }
                        Ok(_) => {}
                        Err(error) => self.translator.scan_error = Some(error),
                    }
                }
                Msg::Speed(speed) => self.translator.last_speed = Some(speed),
                Msg::TranslationNotice(path, notice) => match notice {
                    Some(notice) => {
                        self.translation_notices.insert(path, notice);
                    }
                    None => {
                        self.translation_notices.remove(&path);
                    }
                },
                Msg::Models {
                    request,
                    base,
                    result,
                } if request == self.model_list_request => {
                    self.model_list_pending = false;
                    match result {
                        Ok(models) => {
                            self.models = models;
                            self.models_at = base;
                        }
                        Err(error) => self.model_list_error = Some((base, error)),
                    }
                }
                Msg::Models { .. } => {}
                Msg::Launched {
                    process,
                    game,
                    path,
                    watch,
                } => {
                    // The game is recorded first: Auto fix starts with the
                    // watch and needs the running copy.
                    if watch.is_some() {
                        self.stop_watch();
                    }
                    self.boot_reports.remove(process.copy());
                    let process = FollowedGame::start(path.clone(), process, self.tx.clone());
                    self.running.push(Running {
                        game,
                        path: path.clone(),
                        process,
                    });
                    if let Some(watch) = watch {
                        self.start_watch(path, *watch);
                    }
                }
                Msg::Done(kind, result) => {
                    if let Some(path) = game {
                        if kind == JobKind::Translate {
                            if let Some(state) = self
                                .auto_fix
                                .as_mut()
                                .filter(|state| state.session.game == path)
                            {
                                state
                                    .session
                                    .queue
                                    .translate_ended(std::time::Instant::now());
                            }
                            self.handed_done = None;
                        }
                        if kind == JobKind::Launch {
                            self.launch_jobs.remove(&path)
                        } else {
                            self.game_jobs.remove(&path)
                        };
                        if matches!(kind, JobKind::Translate | JobKind::AutoFix) {
                            self.release_unused_server();
                        }
                        if kind == JobKind::Switch {
                            let before = self.switching.remove(&path);
                            let play = self.play_after_switch.remove(&path);
                            match (&result, before) {
                                (Err(_), Some(before)) => {
                                    // The switch failed: the toggle goes back.
                                    self.save_mode(&path, before);
                                }
                                (Ok(_), _)
                                    if play
                                        && self
                                            .selected_entry()
                                            .is_some_and(|entry| entry.path == path) =>
                                {
                                    self.play_after_switch.insert(path.clone());
                                }
                                _ => {}
                            }
                        }
                        let selected = self
                            .selected_entry()
                            .is_some_and(|entry| entry.path == path);
                        match result {
                            Ok(summary) => {
                                if kind == JobKind::Inject {
                                    self.retry_injections.remove(&path);
                                }
                                self.push_log(&format!("{}: {summary}", kind.past()));
                            }
                            Err(error) => {
                                let row = self.entries.iter().find(|entry| entry.path == path);
                                self.report_problem(
                                    row,
                                    &format!("{} failed: {error}", kind.label()),
                                );
                                if selected {
                                    self.error = Some((error.clone(), kind));
                                    self.error_details = false;
                                }
                                self.game_errors.insert(path, (error, kind));
                            }
                        }
                        // Even a failed run may have saved answers before it
                        // stopped, so recompute the rows from the cache. Auto
                        // fix batches run every few seconds while the game
                        // plays; the rows are recomputed once its session ends.
                        if kind != JobKind::AutoFix {
                            self.refresh_library();
                        }
                        continue;
                    }
                    self.job = None;
                    self.ctl = None;
                    self.cancel = None;
                    self.started = None;
                    if kind == JobKind::Download {
                        let model = self.translator.download.take();
                        self.translator.failed_download = model.filter(|_| result.is_err());
                    }
                    if kind == JobKind::AddModel {
                        self.translator.own.refresh();
                        if result.is_ok() {
                            self.translator.own.input.clear();
                        }
                    }
                    match result {
                        Ok(summary) => {
                            if kind == JobKind::ClearCache {
                                self.scan = None;
                            }
                            self.push_log(&format!("{}: {summary}", kind.past()));
                            // Cached strings and a new working copy both move a
                            // game between the two groups, so the list is redrawn
                            // from disk rather than left to be edited by hand.
                            if matches!(
                                kind,
                                JobKind::Translate
                                    | JobKind::ClearCache
                                    | JobKind::Launch
                                    | JobKind::Rebuild
                            ) {
                                self.refresh_library();
                            }
                        }
                        Err(e) => {
                            let game = matches!(
                                kind,
                                JobKind::Translate
                                    | JobKind::Scan
                                    | JobKind::Inject
                                    | JobKind::Launch
                                    | JobKind::ClearCache
                                    | JobKind::Rebuild
                            )
                            .then(|| self.selected_entry())
                            .flatten();
                            self.report_problem(game, &format!("{} failed: {e}", kind.label()));
                            self.error = Some((e, kind));
                            self.error_details = false;
                        }
                    }
                }
            }
        }
        // Play pressed during a switch starts the game once the switch ends.
        if let Some(path) = self.selected_entry().map(|entry| entry.path.clone()) {
            if self.play_after_switch.contains(&path)
                && !self.switching.contains_key(&path)
                && !self.copy_work.contains_key(&path)
            {
                self.play_after_switch.remove(&path);
                self.play_selected();
            }
        }
        self.finish_auto_fix_io();
        self.poll_auto_fix();
        self.apply_ready_translations();
        self.apply_live_titles();
        if let Some(job) = self
            .active_game_job_mut()
            .filter(|job| job.kind == JobKind::Translate)
        {
            job.progress
                .observe(std::time::Instant::now(), &job.ctl.snapshot());
        }
        if self.phase == JobKind::Translate && self.job == Some(JobKind::Translate) {
            let snapshot = self.snapshot();
            self.run_progress
                .observe(std::time::Instant::now(), &snapshot);
        }
        if self.library_dirty && self.library_progress.is_none() {
            self.refresh_library();
        }
        // A job's bar and a running game's clock only move if the window is
        // asked to draw again; egui would otherwise sleep until the next click.
        if self.busy()
            || self.library_progress.is_some()
            || !self.running.is_empty()
            || self.watch.is_some()
            || self.auto_fix_io.is_some()
            || (self.translator.hardware.is_some() && self.translator.local.is_none())
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }

    /// Show a running Translate's title answer and live line progress as soon
    /// as they arrive, so Library rows update in real time.
    fn apply_live_titles(&mut self) {
        let updates: Vec<_> = self
            .game_jobs
            .iter()
            .filter(|(_, job)| job.kind == JobKind::Translate)
            .map(|(path, job)| {
                (
                    path.clone(),
                    job.base_translated,
                    job.base_total,
                    job.ctl.snapshot(),
                )
            })
            .collect();
        for (path, base_translated, base_total, snapshot) in updates {
            let (sec_done, sec_total): (usize, usize) = snapshot
                .sections
                .progress
                .iter()
                .fold((0, 0), |(d, t), r| (d + r.done.min(r.total), t + r.total));
            let (live_translated, live_total) = if sec_total > 0 {
                (sec_done, sec_total)
            } else {
                let translated = base_translated.saturating_add(snapshot.translated);
                let total = base_total
                    .max(base_translated.saturating_add(snapshot.pending))
                    .max(translated);
                (translated, total)
            };
            if let Some(entry) = self.entries.iter_mut().find(|entry| entry.path == path) {
                let progress = entry.progress.get_or_insert_with(Default::default);
                if let Some(title) = snapshot.title.as_deref() {
                    if progress.title.as_deref() != Some(title) {
                        progress.title = Some(title.to_owned());
                    }
                }
                if sec_total > 0 {
                    progress.sections = snapshot.sections.clone();
                }
                if live_total > 0
                    && (sec_total > 0 || snapshot.translated > 0 || snapshot.pending > 0)
                {
                    progress.total = live_total;
                    progress.translated = live_translated.min(live_total);
                    progress.unscanned = false;
                }
            }
            if let Some(scan) = self.scan.as_mut().filter(|scan| scan.path == path) {
                if let Some(title) = snapshot.title {
                    scan.translated_title = Some(title);
                }
                if sec_total > 0 {
                    scan.sections = snapshot.sections;
                }
                if live_total > 0
                    && (sec_total > 0 || snapshot.translated > 0 || snapshot.pending > 0)
                {
                    scan.unique = live_total;
                    scan.cached = live_translated.min(live_total);
                    scan.pending = live_total.saturating_sub(scan.cached);
                    scan.unscanned = false;
                }
            }
        }
    }

    /// Start the screen-text collector for a game this window is launching.
    pub(super) fn start_watch(&mut self, path: PathBuf, watch: WatchLaunch) {
        let WatchLaunch {
            auto_fix,
            game_key,
            capture,
            session: started,
            src,
            tgt,
        } = watch;
        match started {
            Ok(session) => {
                // A saved toggle can arrive while the launch worker is out.
                // Use that explicit choice rather than the Play snapshot.
                let auto_fix = game_key
                    .as_deref()
                    .and_then(|key| self.cfg.game(key))
                    .and_then(|settings| settings.auto_fix)
                    .unwrap_or(auto_fix);
                let key = PairKey::new(path.clone(), &src, &tgt);
                self.watch = Some(WatchState {
                    path,
                    auto_fix,
                    session,
                    capture,
                    key,
                });
                self.start_auto_fix();
            }
            Err(e) => self.report_problem(
                self.entries.iter().find(|entry| entry.path == path),
                &format!("monitor could not start: {e}"),
            ),
        }
    }

    /// Stop the monitor. Reading the last of its feed and taking its plugin
    /// out of the working copy happen on a thread.
    pub(super) fn stop_watch(&mut self) {
        let Some(mut watch) = self.watch.take() else {
            return;
        };
        self.cancel_auto_fix_restart(&watch.path);
        self.auto_fix_game_closed(&watch.path);
        let path = watch.path.clone();
        let game = self.game_ref(&path);
        let tx = self.tx.clone();
        let work = std::thread::spawn(move || {
            let problem = |line: String| {
                crate::activity::problem(Some(&game), crate::activity::Severity::Error, &line, "");
                let _ = tx.send(Msg::Line(line));
            };
            if let Err(error) = watch.capture.stop() {
                problem(format!("could not disable the monitor: {error:#}"));
            }
            match watch.session.finish() {
                // The measurement is on disk for the coverage report and
                // Activity; the game page no longer holds it in memory, because
                // the tile that showed it became "Auto fixed".
                Ok(measurement) => {
                    let _ = tx.send(Msg::Line(measurement.summary()));
                    observe::compact_all_in_background();
                }
                Err(error) => problem(format!("could not finish the coverage session: {error:#}")),
            }
        });
        self.copy_work.insert(path, work);
    }

    /// Release the games whose short working-copy work has finished. Runs
    /// before the messages are read, so what that work sent is handled in the
    /// same frame, before anything else uses the copy.
    fn finish_copy_work(&mut self) {
        let selected = self.selected_entry().map(|entry| entry.path.clone());
        let finished: Vec<_> = self
            .copy_work
            .iter()
            .filter(|(_, work)| work.is_finished())
            .map(|(path, _)| path.clone())
            .collect();
        for path in finished {
            self.copy_work.remove(&path);
            if selected.as_ref() != Some(&path) {
                self.play_after_switch.remove(&path);
            }
        }
    }

    /// What the game's error log says now. With the last report the game has
    /// exited: `Play` comes back and the collector stops with it.
    fn boot_report(&mut self, path: &Path, report: runner::BootReport, exited: bool) {
        let Some(index) = self.running.iter().position(|game| game.path == path) else {
            return;
        };
        let running = &self.running[index];
        let copy = running.process.copy.clone();
        if self
            .boot_reports
            .get(&copy)
            .is_none_or(|previous| previous.problems != report.problems)
        {
            crate::activity::game_boot_problems(
                &crate::activity::GameRef {
                    path: path.to_owned(),
                    title: running.game.clone(),
                },
                &copy,
                &report,
            );
        }
        self.boot_reports.insert(copy, report);
        if exited {
            let running = self.running.remove(index);
            if self.watch.as_ref().is_some_and(|watch| watch.path == path) {
                self.stop_watch();
            }
            self.push_log(&format!(
                "{} exited (pid {})",
                running.game, running.process.pid
            ));
            let played = self.entries.iter().find(|entry| entry.path == path);
            if played.is_some_and(|entry| entry.engine == crate::engine::EngineKind::Unity) {
                // Playing is what finds its lines.
                self.scan = None;
                self.refresh_library();
            }
        }
    }

    fn apply_ready_translations(&mut self) {
        if self.job.is_some() || self.editor_working() {
            return;
        }
        let ready: Vec<_> = self
            .pending_injections
            .keys()
            .filter(|path| {
                !self.game_jobs.contains_key(*path)
                    && !self.copy_work.contains_key(*path)
                    && !self.launch_jobs.contains_key(*path)
                    && !self.running.iter().any(|running| &running.path == *path)
                    && self
                        .auto_fix_io
                        .as_ref()
                        .is_none_or(|job| job.path != **path)
                    && self.auto_fix_for(path).is_none()
            })
            .cloned()
            .collect();
        for path in ready {
            let Some(request) = self.pending_injections.remove(&path) else {
                continue;
            };
            self.retry_injections.insert(path.clone(), request.clone());
            self.spawn_game(path.clone(), JobKind::Inject, move |tx, ctl, log| {
                let game = detect_on_worker(&path)?;
                let report = request
                    .when_closed(&game, false, log, &ctl)
                    .map_err(|error| format!("{error:#}"))?
                    .expect("launch stays blocked by the injection job");
                let _ = tx.send(Msg::TranslationNotice(path.clone(), report.notice.clone()));
                refresh_after_translate(&game, &request.cfg, &tx, log, &ctl);
                Ok(format!(
                    "injected {} strings into {} file(s) at {}",
                    format_count(report.applied),
                    format_count(report.files),
                    report.workdir.display()
                ))
            });
        }
    }
}

impl App {
    pub(super) fn snapshot(&self) -> pipeline::Snapshot {
        #[cfg(any(debug_assertions, test))]
        if self.screenshot_scene("translating")
            || self.screenshot_scene("translating-switch")
            || self.screenshot_scene("autofix-translating")
            || self.screenshot_scene("autofix-together")
            || self.screenshot_scene("activity-badge")
        {
            let mut snap = screenshots::translation_preview(
                self.screenshot_scene("autofix-together")
                    || self.screenshot_scene("autofix-translating"),
            );
            if self.screenshot_scene("translating-switch") {
                snap.stage = "Switching to Index-Translate 9B…".into();
            }
            return snap;
        }
        self.active_game_job()
            .map(|job| &job.ctl)
            .or(self.ctl.as_ref())
            .map_or_else(pipeline::Snapshot::default, Ctl::snapshot)
    }
}

#[cfg(test)]
mod auto_fix_tests;
