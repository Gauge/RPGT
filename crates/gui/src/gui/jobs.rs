//! Background job orchestration and worker-thread handoff for the GUI.
//!
//! Owns `AutoFixIo`, `FollowedGame`, `refresh_entries`, `scan_on_worker`, and
//! `refresh_after_translate`, coordinating Translate, Play, and Auto fix sessions.
//! Docs: `docs/live-translation.md`, `docs/translation-file.md`.

mod auto_fix;
mod auto_fix_io;
mod play;
mod pump;
mod scan;
mod translate;

#[cfg(test)]
pub(super) use auto_fix::AutoFixHardwareProbe;
pub(super) use auto_fix::{AutoFixAccess, AutoFixLoop};
pub(super) use auto_fix_io::AutoFixIo;
pub(super) use play::FollowedGame;
pub(super) use scan::refresh_after_translate;
#[cfg(test)]
pub(super) use scan::{refresh_entries, scan_on_worker};

use super::*;
#[cfg(test)]
use crate::autofix::Session;
use crate::config::Settings;
use play::queue_injection;
use scan::{detect_on_worker, keep_started, translating};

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
        run_worker(
            kind,
            self.tx.clone(),
            ctl.clone(),
            self.auto_fix_access.clone(),
            None,
            work,
        );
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
            path.clone(),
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
        run_worker(
            kind,
            tx,
            ctl,
            self.auto_fix_access.clone(),
            Some(path),
            work,
        );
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
}

fn run_worker<F>(
    kind: JobKind,
    tx: Sender<Msg>,
    ctl: Ctl,
    access: std::sync::Arc<AutoFixAccess>,
    path: Option<PathBuf>,
    work: F,
) where
    F: FnOnce(Sender<Msg>, Ctl, &mut dyn FnMut(&str)) -> Result<String, String> + Send + 'static,
{
    std::thread::spawn(move || {
        let guard = access.job(path, (kind == JobKind::Translate).then(|| ctl.clone()));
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
        drop(guard);
        let _ = tx.send(Msg::Done(kind, result));
    });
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
