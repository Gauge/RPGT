//! GUI controls and background setting/seen-list I/O for Auto fix.

use super::auto_fix::{AutoFixCommand, AutoFixSnapshot};
use super::*;
use std::thread::JoinHandle;

pub(in crate::gui) struct AutoFixIo {
    pub path: PathBuf,
    work: JoinHandle<AutoFixDone>,
}

enum AutoFixDone {
    Forgot(anyhow::Result<()>),
    Toggled(bool, anyhow::Result<(String, crate::config::GameSettings)>),
}

impl App {
    pub(in crate::gui) fn auto_fix_wait_reason() -> &'static str {
        tr_static("game-wait-autofix-io")
    }

    pub(in crate::gui) fn auto_fix_pending(&self) -> bool {
        self.auto_fix_io.is_some()
            || self
                .auto_fix
                .as_ref()
                .is_some_and(|active| active.waiting_for_io())
    }

    fn auto_fix_io(&mut self, path: PathBuf, work: impl FnOnce() -> AutoFixDone + Send + 'static) {
        debug_assert!(self.auto_fix_io.is_none());
        self.auto_fix_io = Some(AutoFixIo {
            path,
            work: std::thread::spawn(work),
        });
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "The Auto fix worker writes the game setting"
    )]
    pub(in crate::gui) fn save_auto_fix(&mut self, path: PathBuf, on: bool) {
        if self.auto_fix_pending() {
            return;
        }
        let game = path.clone();
        self.auto_fix_io(path, move || {
            let result = cache::game_key(&game).and_then(|key| {
                config::update_game(&key, |settings| settings.auto_fix = Some(on))
                    .map(|settings| (key, settings))
            });
            AutoFixDone::Toggled(on, result)
        });
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "Both joins are guarded by is_finished"
    )]
    pub(in crate::gui) fn finish_auto_fix_io(&mut self) {
        if let Some(active) = &mut self.auto_fix {
            active.refresh();
            if active.work.is_finished() {
                let active = self.auto_fix.take().expect("finished Auto fix loop");
                self.handed_done = None;
                self.invalidate_pair_disk();
                match active.work.join() {
                    Ok(Some(summary)) => {
                        self.finish_end_auto_fix(
                            active.path,
                            active.source,
                            active.target,
                            summary,
                        );
                    }
                    Ok(None) => {}
                    Err(_) => self.push_log("Auto fix worker stopped unexpectedly."),
                }
                self.release_unused_server();
            }
        }
        if self
            .auto_fix_io
            .as_ref()
            .is_some_and(|job| job.work.is_finished())
        {
            self.invalidate_pair_disk();
            let AutoFixIo { path, work } = self.auto_fix_io.take().expect("finished Auto fix work");
            match work.join() {
                Ok(AutoFixDone::Forgot(result)) => {
                    match result {
                        Ok(()) => self.push_log("Auto fix: forgot the seen lines"),
                        Err(error) => self.report_problem(
                            self.entries.iter().find(|entry| entry.path == path),
                            &format!("Could not forget the seen lines: {error:#}"),
                        ),
                    }
                    self.stopped_translate.remove(&path);
                }
                Ok(AutoFixDone::Toggled(on, Ok((key, settings)))) => {
                    self.cfg
                        .playing
                        .games
                        .get_or_insert_default()
                        .insert(key, settings);
                    self.settings_error = None;
                    self.auto_fix_changed(&path, on);
                }
                Ok(AutoFixDone::Toggled(_, Err(error))) => {
                    self.settings_error = Some(i18n::tr_args(
                        "game-error-save-autofix",
                        &[("error", format!("{error:#}").into())],
                    ));
                }
                Err(_) => self.push_log("Auto fix worker stopped unexpectedly."),
            }
        }
        self.advance_auto_fix();
    }

    pub(super) fn advance_auto_fix(&mut self) {
        if self.auto_fix_io.is_none()
            && self.auto_fix.is_none()
            && self
                .auto_fix_restart
                .take()
                .is_some_and(|path| self.watch.as_ref().is_some_and(|watch| watch.path == path))
        {
            self.start_auto_fix();
        }
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "Shutdown joins the loop and its final seen-list flush"
    )]
    pub(in crate::gui) fn drain_auto_fix_on_exit(&mut self) {
        self.stop_watch();
        if let Some(active) = self.auto_fix.take() {
            active.signal.send(AutoFixCommand::Exit);
            if active.work.join().is_err() {
                eprintln!("Auto fix worker stopped unexpectedly.");
            }
        }
        if let Some(job) = self.auto_fix_io.take() {
            drop(job.work.join());
        }
    }

    pub(super) fn stop_auto_fix(&mut self, path: &Path) {
        if let Some(active) = self.auto_fix.as_ref().filter(|active| active.path == path) {
            active.signal.send(AutoFixCommand::Stop);
        }
        #[cfg(test)]
        if let Some(state) = self
            .auto_fix_preview
            .as_mut()
            .filter(|state| state.session.game == path)
        {
            state.session.stop(&mut |_| {});
            let left = state
                .session
                .seen
                .len()
                .max(state.session.queue.counts().queued);
            let game = self.game_ref(path);
            crate::activity::emit(Some(&game), || {
                crate::activity::ActivityKind::Gameplay(
                    crate::activity::GameplayEvent::AutoFixStopped { left },
                )
            });
        }
    }

    /// Continue the live session or start a loop for the saved seen list.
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
            .is_some_and(|active| active.path != path)
        {
            self.push_log("Auto fix is busy with another game.");
            return;
        }
        if self.auto_fix_pending() {
            return;
        }
        #[cfg(test)]
        if let Some(state) = &mut self.auto_fix_preview {
            state.session.resume_work();
            let left = state
                .session
                .seen
                .len()
                .max(state.session.queue.counts().queued);
            let game = self.game_ref(&path);
            crate::activity::emit(Some(&game), || {
                crate::activity::ActivityKind::Gameplay(
                    crate::activity::GameplayEvent::AutoFixContinued { left },
                )
            });
            return;
        }
        if let Some(active) = &self.auto_fix {
            active.signal.send(AutoFixCommand::Continue);
        } else {
            self.resume_auto_fix_loop(path.clone(), source, target);
        }
        if self.stopped_translate.remove(&path) {
            self.translate_selected();
        }
    }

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
        if self.auto_fix_pending()
            || self
                .auto_fix_for(&path)
                .is_some_and(|session| session.running)
        {
            return;
        }
        if let Some(active) = self.auto_fix.as_ref().filter(|active| active.path == path) {
            active.signal.send(AutoFixCommand::Forget);
            self.stopped_translate.remove(&path);
            return;
        }
        let load_time = self.load_time_mode();
        let game = path.clone();
        self.auto_fix_io(path, move || {
            AutoFixDone::Forgot(
                crate::autofix::seen::SeenList::for_game(&game, &source, &target, load_time)
                    .and_then(|mut list| {
                        list.clear()?;
                        list.sync()
                    }),
            )
        });
    }

    pub(in crate::gui) fn auto_fix_for(&self, path: &Path) -> Option<AutoFixSnapshot> {
        #[cfg(any(debug_assertions, test))]
        if let Some(state) = self
            .auto_fix_preview
            .as_ref()
            .filter(|state| state.session.game == path)
        {
            return Some((&state.session).into());
        }
        self.auto_fix
            .as_ref()
            .filter(|active| active.path == path)?
            .snapshot()
            .cloned()
    }

    pub(in crate::gui) fn auto_fix_working(&self, path: &Path) -> bool {
        self.auto_fix_for(path)
            .is_some_and(|session| !session.stopped && session.has_lines)
    }

    pub(in crate::gui) fn auto_fix_finishing(&self, path: &Path) -> bool {
        self.auto_fix_for(path)
            .is_some_and(|session| !session.playing && (!session.stopped || session.running))
    }
}
