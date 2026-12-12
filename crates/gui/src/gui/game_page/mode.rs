//! Per-game translation mode state (load-time, draw-time, game copy) and
//! Auto fix view synthesis for the game page.

use super::super::theme::WARN;
use super::*;

impl App {
    /// "Auto fix finished 61 lines from the last session. Activity lists the
    /// 2 it couldn't do." after a session that finished with the game closed.
    pub(super) fn auto_fix_finished_hint(&self, path: &Path) -> Option<String> {
        let last = self.auto_fix_last.get(path).filter(|last| last.finished)?;
        let lines = last.fixed + last.couldnt.len();
        let hint = if last.couldnt.is_empty() {
            i18n::tr_args(
                "game-autofix-finished",
                &[
                    ("count", lines.into()),
                    ("formatted", format_count(lines).into()),
                ],
            )
        } else {
            let failed = last.couldnt.len();
            i18n::tr_args(
                "game-autofix-finished-with-failed",
                &[
                    ("count", lines.into()),
                    ("formatted", format_count(lines).into()),
                    ("failed", failed.into()),
                    ("failed_formatted", format_count(failed).into()),
                ],
            )
        };
        Some(hint)
    }

    /// Auto fix for this game and pair: a running session, or the seen list
    /// left on disk.
    pub(in crate::gui) fn auto_fix_view(&self, ui: &mut egui::Ui, pair: &PairKey) -> AutoFixView {
        if let Some(session) = self.auto_fix_for(&pair.path) {
            let progress = session.progress;
            let slot = if !session.has_lines {
                AutoFixSlot::Idle
            } else if session.stopped {
                AutoFixSlot::Stopped
            } else {
                AutoFixSlot::Working
            };
            // Handed lines a running Translate has answered are done.
            let answered = self
                .handed_done
                .as_ref()
                .filter(|(path, _)| *path == pair.path)
                .map_or(0, |(_, done)| (*done).min(session.handed));
            return AutoFixView {
                slot,
                queued: session.queued - answered,
                progress: Some(progress),
            };
        }
        #[cfg(any(debug_assertions, test))]
        let peeked = if self.screenshot_scene("autofix-later") {
            Ok((
                38,
                crate::autofix::seen::Stretch {
                    done: 23,
                    total: 61,
                },
            ))
        } else {
            self.peek_seen(pair)
        };
        #[cfg(not(any(debug_assertions, test)))]
        let peeked = self.peek_seen(pair);
        match peeked {
            Ok((0, _)) => AutoFixView::default(),
            Ok((left, stretch)) => AutoFixView {
                slot: AutoFixSlot::Stopped,
                queued: left,
                progress: Some(crate::autofix::Progress {
                    done: stretch.done,
                    total: stretch.total,
                    fixed: 0,
                    couldnt: 0,
                    left,
                    finishing: true,
                    stopped: true,
                    lines_per_minute: None,
                    sections: {
                        use crate::pipeline::Section;
                        let mut sections = crate::pipeline::Sections::standard();
                        let screen = sections.count(Section::OnScreen);
                        screen.done = stretch.done;
                        screen.total = stretch.total.max(stretch.done + left);
                        screen.queued = left;
                        sections
                    },
                }),
            },
            Err(error) => {
                ui.colored_label(
                    WARN,
                    i18n::tr_args(
                        "game-error-read-autofix",
                        &[("error", format!("{error:#}").into())],
                    ),
                );
                AutoFixView::default()
            }
        }
    }

    /// Record the game's mode the first time this version sees its working
    /// copy: a copy an earlier version wrote translations into stays a game
    /// copy, so nothing changes under a player mid-game, and a translated
    /// game keeps its mode when the Settings default changes later. The copy's
    /// data files are read on a thread; nothing else uses the copy meanwhile.
    pub(super) fn remember_mode(
        &mut self,
        entry: &Entry,
        target: &str,
        translated_source: Option<&str>,
    ) {
        if !entry.engine.caps().load_time
            || crate::game_mode::recorded(&self.cfg, &entry.path).is_some()
            || self.copy_work.contains_key(&entry.path)
            || !self.mode_checked.insert(entry.path.clone())
        {
            return;
        }
        let current = self.game_copy(entry);
        let unique_legacy = crate::library::unique_started_name(&entry.path, self.entries.iter());
        let translated_source = translated_source.map(str::to_owned);
        let (path, target, tx) = (entry.path.clone(), target.to_owned(), self.tx.clone());
        let access = self.auto_fix_access.clone();
        let work = std::thread::spawn(move || {
            let _access = access.job(Some(path.clone()), None);
            let Ok(game) = crate::detect::Game::detect(&path.to_string_lossy()) else {
                return;
            };
            let copy = crate::game_mode::existing_mode(&game, &target).or_else(|| {
                let source = translated_source?;
                cache::games_seen(&source, &target)
                    .is_ok_and(|games| games.matches(&path, unique_legacy))
                    .then_some(current)
            });
            if let Some(copy) = copy {
                let _ = tx.send(Msg::ExistingMode(path, copy));
            }
        });
        self.copy_work.insert(entry.path.clone(), work);
    }

    pub(in crate::gui) fn save_game_copy(&mut self, game: &Path, copy: bool) -> bool {
        self.save_mode(game, crate::game_mode::copy_choice(copy))
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "The mode switch currently commits its preference before it can change the working copy"
    )]
    pub(in crate::gui) fn save_mode(
        &mut self,
        game: &Path,
        mode: crate::game_mode::GameMode,
    ) -> bool {
        match crate::game_mode::save_mode(game, mode) {
            Ok((key, settings)) => {
                self.cfg
                    .playing
                    .games
                    .get_or_insert_default()
                    .insert(key, settings);
                self.settings_error = None;
                true
            }
            Err(error) => {
                self.report_problem(
                    self.selected_entry(),
                    &format!("could not record how the game is translated: {error:#}"),
                );
                false
            }
        }
    }

    pub(in crate::gui) fn draw_time(&self, entry: &Entry) -> bool {
        self.selected_mode(entry) == crate::game_mode::GameMode::ScreenOnly
    }

    /// Why the ⋯ menu's "Translate on screen only" can't change.
    pub(in crate::gui) fn draw_time_reason(&self, entry: &Entry) -> Option<&'static str> {
        self.game_copy_reason(entry)
            .or_else(|| {
                (!entry.engine.caps().screen_only)
                    .then(|| tr_static("game-mode-draw-time-unavailable"))
            })
            .or_else(|| {
                self.game_copy(entry)
                    .then(|| tr_static("game-mode-draw-time-in-copy"))
            })
    }

    /// The ⋯ menu's "Translate on screen only". Between the two thin modes
    /// only the plugin's mode in the working copy's plugin list changes:
    /// nothing is copied or rebuilt, and saves are untouched. The plugin list
    /// is written on a thread.
    pub(in crate::gui) fn set_draw_time(&mut self, entry: &Entry, on: bool, has_copy: bool) {
        if self.draw_time(entry) == on || self.draw_time_reason(entry).is_some() {
            return;
        }
        let before = self.selected_mode(entry);
        let mode = if on {
            crate::game_mode::GameMode::ScreenOnly
        } else {
            crate::game_mode::GameMode::LoadTime
        };
        if !self.save_mode(&entry.path, mode) || !has_copy {
            return;
        }
        let mut cfg = self.cfg_form();
        cfg.playing.translation_mode = Some(mode);
        let target = flow::target_language(&cfg);
        let path = entry.path.clone();
        let tx = self.tx.clone();
        let access = self.auto_fix_access.clone();
        let work = std::thread::spawn(move || {
            let _access = access.job(Some(path.clone()), None);
            let switched = crate::detect::Game::detect(&path.to_string_lossy()).and_then(|game| {
                let copy = workdir::copy_path_for(&path, &target);
                let source = flow::effective_source_language(&cfg, None, &game.path)?;
                crate::engine::install_translation_for_play(
                    &game,
                    &copy,
                    &cfg,
                    source.as_deref(),
                    &target,
                )
            });
            if let Err(error) = switched {
                let _ = tx.send(Msg::ModeKept(path, before, format!("{error:#}")));
            }
        });
        self.copy_work.insert(entry.path.clone(), work);
    }

    /// Why the ⋯ menu's "Write translations into a game copy" can't change.
    pub(super) fn game_copy_reason(&self, entry: &Entry) -> Option<&'static str> {
        if !entry.engine.caps().load_time {
            return Some(tr_static("game-mode-copy-always"));
        }
        if crate::game_mode::GameMode::explicit(&self.cfg)
            .ok()
            .flatten()
            .is_some()
        {
            return Some(tr_static("game-mode-copy-overridden"));
        }
        self.rebuild_reason()
    }

    /// The ⋯ menu toggle. A game with a working copy switches straight away,
    /// except when going back to load-time translation would replace data
    /// files changed outside RPGT: then it asks once.
    pub(in crate::gui) fn set_game_copy(&mut self, entry: &Entry, on: bool, has_copy: bool) {
        if self.game_copy(entry) == on || self.game_copy_reason(entry).is_some() {
            return;
        }
        if !has_copy || on {
            self.start_switch(entry.path.clone(), on, has_copy);
            return;
        }
        // Comparing every data file takes a while in a large game.
        let copy = workdir::copy_path_for(&entry.path, &flow::target_language(&self.cfg_form()));
        let path = entry.path.clone();
        let tx = self.tx.clone();
        let access = self.auto_fix_access.clone();
        let work = std::thread::spawn(move || {
            let _access = access.job(Some(path.clone()), None);
            let changes = crate::detect::Game::detect(&path.to_string_lossy())
                .and_then(|game| crate::game_mode::outside_changes(&game, &copy))
                .map(|changes| changes.outside)
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(Msg::OutsideChanges(path, changes));
        });
        self.copy_work.insert(entry.path.clone(), work);
    }

    /// The data files were compared: switch to load-time translation, or ask
    /// first. Choosing another game meanwhile leaves this one as it was, as it
    /// does for the question.
    pub(in crate::gui) fn outside_changes(
        &mut self,
        path: PathBuf,
        changes: Result<Vec<String>, String>,
    ) {
        // The comparison has sent its answer and is done with the copy.
        self.copy_work.remove(&path);
        let entry = self.entries.iter().find(|entry| entry.path == path);
        match changes {
            Err(error) => {
                self.report_problem(
                    entry,
                    &format!("could not check the working copy's data files: {error}"),
                );
                self.play_after_switch.remove(&path);
            }
            _ if self.selected_entry().is_none_or(|entry| entry.path != path) => {}
            Ok(files) if files.is_empty() => self.start_switch(path, false, true),
            Ok(files) => {
                self.play_after_switch.remove(&path);
                self.confirm_switch = Some((path, files));
            }
        }
    }

    /// Record the new choice (the toggle shows it straight away) and, for a
    /// game with a working copy, switch the copy.
    pub(in crate::gui) fn start_switch(&mut self, game: PathBuf, on: bool, has_copy: bool) {
        let before = self
            .entries
            .iter()
            .find(|entry| entry.path == game)
            .map(|entry| self.selected_mode(entry))
            .unwrap_or(crate::game_mode::copy_choice(!on));
        if !self.save_game_copy(&game, on) {
            return;
        }
        if has_copy {
            self.switching.insert(game.clone(), before);
            self.switch_selected(game, on);
        }
    }

    /// Load-time mode with the translation file kept in the working copy
    /// (the game folder can't be written): Inject's notice, in one line.
    pub(super) fn translation_file_note(&self, ui: &mut egui::Ui, pair: &PairKey) {
        if !self.load_time_mode() {
            return;
        }
        let in_copy = self
            .pair_snapshot(pair, true)
            .and_then(|disk| disk.file.as_ref())
            .is_some_and(|(_, in_copy)| *in_copy);
        #[cfg(any(debug_assertions, test))]
        let in_copy = in_copy || self.screenshot_scene("mode-read-only");
        if !in_copy {
            return;
        }
        let note = match self.translation_notices.get(&pair.path) {
            Some(notice) if notice != crate::engine::IN_COPY => notice.clone(),
            _ => i18n::tr("game-notice-translation-in-copy"),
        };
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(WARN, "!");
            ui.label(note);
        });
    }

    fn peek_seen(&self, pair: &PairKey) -> Result<(usize, crate::autofix::seen::Stretch), String> {
        self.pair_snapshot(pair, self.load_time_mode())
            .map_or(Ok(Default::default()), |disk| disk.seen.clone())
    }
}
