//! Background I/O and lifecycle controls for Auto fix sessions.
//! Keeps Auto fix sidecar reads/writes off the UI thread and owns stop,
//! continue, forget-seen, and exit-drain transitions.

use super::*;
use crate::autofix::{Session, Summary};
use std::thread::JoinHandle;

pub(in crate::gui) struct AutoFixIo {
    pub path: PathBuf,
    work: JoinHandle<(AutoFixDone, Vec<String>)>,
}

pub(super) enum AutoFixDone {
    Started(anyhow::Result<Session>),
    Continued(anyhow::Result<Session>),
    Closed(Session, bool),
    Ended(String, String, Summary),
    Forgot(Option<Session>, anyhow::Result<()>),
    Toggled(bool, anyhow::Result<(String, crate::config::GameSettings)>),
}

impl App {
    pub(in crate::gui) fn auto_fix_wait_reason() -> &'static str {
        tr_static("game-wait-autofix-io")
    }

    // Taking the session gives the worker exclusive ownership. Its completion
    // is published only after end() (including the seen writer's drop) returns.
    pub(super) fn auto_fix_io(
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
    pub(in crate::gui) fn save_auto_fix(&mut self, path: PathBuf, on: bool) {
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
    pub(in crate::gui) fn finish_auto_fix_io(&mut self) {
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
    pub(super) fn advance_auto_fix(&mut self) {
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
    pub(in crate::gui) fn drain_auto_fix_on_exit(&mut self) {
        // Shutdown drains pending saves after the last frame. Dropping a
        // returned session here also drains its writer.
        if let Some(job) = self.auto_fix_io.take() {
            drop(job.work.join());
        }
        drop(self.auto_fix.take());
    }
}

impl App {
    /// Stop Auto fix for a game; the seen list keeps what is left.
    pub(super) fn stop_auto_fix(&mut self, path: &Path) {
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
    pub(in crate::gui) fn continue_auto_fix(&mut self) {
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
    pub(in crate::gui) fn forget_seen_lines(&mut self) {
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

    pub(in crate::gui) fn auto_fix_for(&self, path: &Path) -> Option<&crate::autofix::Session> {
        self.auto_fix
            .as_ref()
            .map(|state| &state.session)
            .filter(|session| session.game == path)
    }

    /// Auto fix is asking the model, or has lines to ask, for this game.
    pub(in crate::gui) fn auto_fix_working(&self, path: &Path) -> bool {
        self.auto_fix_for(path)
            .is_some_and(|session| !session.stopped && session.has_lines())
    }

    /// Auto fix is finishing this game's seen lines with the game closed.
    pub(in crate::gui) fn auto_fix_finishing(&self, path: &Path) -> bool {
        self.auto_fix_for(path)
            .is_some_and(|session| !session.playing() && (!session.stopped || session.running))
    }
}
