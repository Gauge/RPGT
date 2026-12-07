//! Live Auto fix session polling, prewarming, batch submission, and result
//! handling while a watched game is running or closing.

use super::auto_fix_io::AutoFixDone;
use super::*;
use crate::autofix::{Session, Summary};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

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
    scan: Arc<pipeline::scan_memo::ScanMemo>,
    detected: Option<crate::detect::Game>,
    cfg: Settings,
    model_checked: bool,
    game_noted: bool,
    hardware: Option<Arc<crate::runtime::Hardware>>,
    session: Arc<crate::runtime::ManagedSession>,
    guests: Arc<pipeline::Guests>,
    tx: &Sender<Msg>,
    mut ctl: Ctl,
    log: &mut dyn FnMut(&str),
) -> Result<String, String> {
    let _turn = guests.lock_turn();
    if !copy.is_dir() {
        let error = "working copy is missing".to_owned();
        let _ = tx.send(Msg::AutoFix(Box::new(Err(error.clone()))));
        return Err(error);
    }
    let game = match detected {
        Some(game) if game.path == path && game.path.is_dir() => game,
        _ => detect_on_worker(&path)?,
    };
    let hardware = hardware.unwrap_or_else(|| Arc::new(crate::runtime::Hardware::detect()));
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
            if self.auto_fix_for(path).is_some() {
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
            let scan = prewarmed_scan_for(&game_path);
            let start =
                crate::detect::Game::detect(&game_path.to_string_lossy()).and_then(|game| {
                    match session.take() {
                        Some(mut session) => {
                            session.set_scan(scan);
                            session.attach(&game, &collector, log)?;
                            Ok(session)
                        }
                        None => Session::start_with_scan(
                            &game,
                            &copy,
                            (&source, &target),
                            crate::engine::load_time(&game, &cfg),
                            &collector,
                            scan,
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

    /// Monitoring stopped, usually because the game closed: Auto fix finishes
    /// the lines it still has, unless it was stopped or has none.
    #[allow(
        clippy::disallowed_methods,
        reason = "The Auto fix worker releases the play files"
    )]
    pub(super) fn auto_fix_game_closed(&mut self, path: &Path) {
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
    pub(in crate::gui) fn end_auto_fix(&mut self) {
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
        let game_path = path.clone();
        self.auto_fix_io(path, move |log| {
            clear_prewarmed_scan(&game_path);
            let summary = state.session.end(translating, log);
            AutoFixDone::Ended(source, target, summary)
        });
    }

    pub(super) fn finish_end_auto_fix(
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
    pub(in crate::gui) fn poll_auto_fix(&mut self) {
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
        let copy_exists = self
            .pair_disk
            .as_ref()
            .filter(|snapshot| {
                snapshot.pair.path == path
                    && crate::lang::canonical_lang_key(&snapshot.pair.target)
                        == crate::lang::canonical_lang_key(&state.session.target)
            })
            .map_or(state.session.copy_exists, |snapshot| snapshot.copy_exists);
        if !copy_exists {
            return;
        }
        let copy = state.session.copy.clone();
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
        self.spawn_game(path.clone(), JobKind::AutoFix, move |tx, ctl, log| {
            run_auto_fix_batch_on_worker(
                worker_path,
                copy,
                source,
                target,
                batch,
                scan,
                detected,
                cfg,
                model_checked,
                game_noted,
                hardware,
                session,
                guests,
                &tx,
                ctl,
                log,
            )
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

    pub(super) fn auto_fix_result(&mut self, result: Result<crate::autofix::BatchResult, String>) {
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
}
