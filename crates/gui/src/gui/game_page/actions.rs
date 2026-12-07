//! Game page header, primary action bar, and action availability/dispatch.
//! Owns the Play and Translate controls, disabled-state explanations, and
//! routing from clicked actions into background jobs.

use super::super::library_panel::{original_title, translated_title};
use super::super::theme::{ACCENT, TOUCH};
use super::*;

impl App {
    pub(super) fn header(
        &mut self,
        ui: &mut egui::Ui,
        entry: &Entry,
        progress: Option<&library::Progress>,
    ) {
        ui.horizontal(|ui| {
            let source_label = language_display_for_combo(&self.source);
            let target_label = language_display_for_combo(&self.target);
            let pair_width = (language_combo_width(ui, &source_label)
                + language_combo_width(ui, &target_label)
                + 66.0)
                .max(306.0);
            let title_width = (ui.available_width() - pair_width).max(180.0);
            ui.allocate_ui_with_layout(
                egui::vec2(title_width, 64.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_max_width(title_width);
                    // The translated title is the heading as soon as it is
                    // cached; the original stays visible under it.
                    let translated = translated_title(progress);
                    ui.add(
                        egui::Label::new(title_text(
                            translated.unwrap_or_else(|| original_title(entry)),
                            None,
                            24.0,
                        ))
                        .wrap(),
                    );
                    if translated.is_some() {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(original_title(entry)).color(theme::MUTED),
                            )
                            .truncate(),
                        );
                    }
                    let maker = if entry.engine == crate::engine::EngineKind::Unity {
                        ""
                    } else {
                        "RPG Maker "
                    };
                    ui.label(dim(&format!("{maker}{} · {}", entry.engine, entry.name)));
                },
            );
            available_ui(ui, self.pair_reason(), |ui| {
                ui.horizontal(|ui| {
                    let before = (self.source.clone(), self.target.clone());
                    language_combo(ui, "game_source", &mut self.source);
                    ui.label("→");
                    language_combo(ui, "game_target", &mut self.target);
                    if before != (self.source.clone(), self.target.clone()) {
                        let changed_source = (self.source != before.0).then(|| self.source.clone());
                        let changed_target = (self.target != before.1).then(|| self.target.clone());
                        self.pairs.insert(
                            entry.path.clone(),
                            (self.source.clone(), self.target.clone()),
                        );
                        self.save_game_pair(&entry.path, changed_source, changed_target);
                        self.confirm_clear = false;
                        self.confirm_rebuild = false;
                        self.error = None;
                        self.scan = None;
                        self.scan_selected();
                    }
                });
            });
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn action_bar(
        &mut self,
        ui: &mut egui::Ui,
        entry: &Entry,
        progress: Option<&library::Progress>,
        translating: bool,
        copy: &Path,
        has_copy: bool,
        translated: bool,
        source: Option<&str>,
        target: &str,
        auto_fix: &AutoFixView,
    ) {
        let already_in_language = source.is_some_and(|source| flow::same_language(source, target));
        let playing = self.playing_this();
        let state = buttons(
            progress,
            translated,
            already_in_language,
            translating,
            playing,
        );
        let play_first = self.needs_play_first(entry);
        // Auto fix uses the Translate slot as Translate does: Stop while it
        // works, Continue (filled) while lines wait.
        let preparing = self.preparing().is_some();
        let (translate_action, translate_filled, play_filled) = match auto_fix.slot {
            _ if preparing => (Action::Stop, false, state.filled == Filled::Play),
            _ if translating => (
                state.translate,
                state.filled == Filled::Translate,
                state.filled == Filled::Play,
            ),
            AutoFixSlot::Working => (Action::Stop, false, state.filled == Filled::Play),
            AutoFixSlot::Stopped => (Action::Continue, true, playing),
            AutoFixSlot::Idle if play_first => (state.translate, false, true),
            AutoFixSlot::Idle => (
                state.translate,
                state.filled == Filled::Translate,
                state.filled == Filled::Play,
            ),
        };
        let forget = auto_fix.queued > 0 || auto_fix.slot != AutoFixSlot::Idle;
        ui.horizontal(|ui| {
            // Tight spacing keeps the ▾ flush with Translate; the gaps
            // between the other controls are explicit.
            ui.spacing_mut().item_spacing.x = 1.0;
            let launching = self.launching();
            let configure = !self.has_usable_model();
            let play_width = play_slot_width(ui);
            let split_width = split_slot_width(ui);
            for (action, filled) in [
                (state.play, play_filled),
                (translate_action, translate_filled),
            ] {
                let is_configure = configure && action == Action::Translate;
                let reason = if is_configure {
                    self.game_busy_reason().map(str::to_owned)
                } else {
                    self.action_reason(action, already_in_language)
                };
                // The launching panel is gone: the Play button is what
                // says how far the start has got.
                let label = match (&launching, action) {
                    (Some(snapshot), Action::Play) => launch_label(snapshot),
                    _ if is_configure => i18n::tr("game-action-configure"),
                    _ => action.label(),
                };
                let split = matches!(action, Action::Translate | Action::Stop | Action::Continue);
                let width = if split { split_width } else { play_width };
                let clicked = ui
                    .allocate_ui_with_layout(
                        egui::vec2(width, TOUCH),
                        // Fixed per-locale width for a button whose text changes
                        // state: sized to the widest state label so nothing
                        // truncates and the row does not shift while starting.
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            let text = egui::RichText::new(label).strong();
                            let mut button = if filled {
                                egui::Button::new(text.color(theme::BACKGROUND)).fill(ACCENT)
                            } else {
                                egui::Button::new(text)
                            };
                            if split {
                                button = button.corner_radius(egui::CornerRadius {
                                    nw: 7,
                                    sw: 7,
                                    ne: 0,
                                    se: 0,
                                });
                            }
                            let mut response = available(
                                ui,
                                reason.as_deref(),
                                button.min_size(egui::vec2(width, TOUCH)),
                            );
                            let hover = if is_configure {
                                None
                            } else if preparing && action == Action::Stop {
                                Some(i18n::tr("game-action-stop-preparing-help"))
                            } else {
                                action.explanation()
                            };
                            if let Some(hover) = hover {
                                response = response.on_hover_text(hover);
                            }
                            response.clicked()
                        },
                    )
                    .inner;
                if clicked {
                    if is_configure {
                        self.tab = Tab::Translator;
                        self.refresh_models();
                    } else {
                        self.perform(action);
                    }
                }
                if split {
                    self.translate_menu(ui, filled, already_in_language, forget);
                } else {
                    ui.add_space(13.0);
                }
            }
            ui.add_space(18.0);
            self.auto_fix_toggle(ui, entry, translated);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.more_menu(ui, entry, copy, has_copy, source, target);
            });
        });
        let finished = self.auto_fix_finished_hint(&entry.path);
        let pair_issue = source.and_then(|source| self.managed_pair_issue(source, target));
        let auto_fix = self.auto_fix_on(entry, translated);
        let status = if let Some(to_copy) = self.switching_to() {
            i18n::tr(if to_copy {
                "game-status-switching-to-copy"
            } else {
                "game-status-switching-to-load-time"
            })
        } else if self.injection_waiting() {
            i18n::tr("game-status-live-pending")
        } else {
            finished
                .as_deref()
                .filter(|_| !translating && !playing)
                .unwrap_or_default()
                .to_owned()
        };
        if already_in_language && !translating {
            let language = crate::llm::detect_display_name(target);
            ui.label(dim(&i18n::tr_args(
                "game-status-already-in-language",
                &[("language", language.into())],
            )));
            return;
        }
        // Auto fix, Improve and Translate again stay offered in every state,
        // so a model that cannot translate this pair is always named.
        let pair_issue = pair_issue.filter(|_| !translating);
        if let Some(issue) = &pair_issue {
            ui.colored_label(WARN, issue);
        }
        match (self.model_pending(), self.managed_fit_issue()) {
            _ if pair_issue.is_some() => {}
            _ if preparing
                || state.filled == Filled::Play
                || (play_first && !auto_fix)
                || finished.is_some()
                || self.switching_to().is_some() =>
            {
                if !status.is_empty() {
                    ui.label(dim(&status));
                }
            }
            (_, Some(reason)) if !translating => {
                ui.colored_label(WARN, reason);
            }
            (Err(error), _) => {
                ui.colored_label(theme::ERROR, format!("{error:#}"));
            }
            _ => {
                if !status.is_empty() {
                    ui.label(dim(&status));
                }
            }
        }
        if !auto_fix {
            if let Some(reason) = self.auto_fix_hardware_reason() {
                ui.label(dim(reason));
            }
        }
    }

    #[cfg(test)]
    pub(in crate::gui) fn perform_for_test(&mut self, action: Action) {
        self.perform(action);
    }

    #[cfg(test)]
    pub(in crate::gui) fn action_available(&self, action: Action) -> bool {
        self.action_reason(action, false).is_none()
    }

    pub(super) fn action_reason(
        &self,
        action: Action,
        already_in_language: bool,
    ) -> Option<String> {
        if matches!(action, Action::Continue | Action::ForgetSeen)
            && (self.auto_fix_io.is_some() || self.auto_fix_end)
        {
            return Some(Self::auto_fix_wait_reason().into());
        }
        if matches!(
            action,
            Action::Play | Action::Translate | Action::TranslateAgain
        ) && self.selected_entry().is_some_and(|e| self.il2cpp_off(e))
        {
            return Some(i18n::tr("game-notice-il2cpp-off"));
        }
        match action {
            Action::Stop if self.preparing().is_some() => None,
            Action::Stop => (!matches!(self.visible_job(), Some(JobKind::Translate))
                && !self
                    .selected_entry()
                    .is_some_and(|entry| self.auto_fix_working(&entry.path)))
            .then(|| i18n::tr("game-wait-start-translation")),
            Action::Continue => {
                let path = &self.selected_entry()?.path;
                if self
                    .auto_fix
                    .as_ref()
                    .is_some_and(|state| state.session.game != *path)
                {
                    return Some(i18n::tr("game-wait-autofix-other-game"));
                }
                if self.editor_working() {
                    return Some(i18n::tr("game-wait-editor"));
                }
                let target = flow::target_language(&self.cfg_form());
                #[cfg(any(debug_assertions, test))]
                let preview = self.screenshot_scene("autofix-later");
                #[cfg(not(any(debug_assertions, test)))]
                let preview = false;
                let has_copy = self
                    .pair_disk
                    .as_ref()
                    .filter(|snapshot| {
                        snapshot.pair.path == *path
                            && crate::lang::canonical_lang_key(&snapshot.pair.target)
                                == crate::lang::canonical_lang_key(&target)
                    })
                    .is_some_and(|snapshot| snapshot.copy_exists);
                if self.auto_fix_for(path).is_none() && !preview && !has_copy {
                    return Some(i18n::tr("game-wait-play-for-copy"));
                }
                self.job.map(|kind| super::job_wait_reason(kind).into())
            }
            Action::ForgetSeen => {
                let path = &self.selected_entry()?.path;
                (self.auto_fix_working(path)
                    || self
                        .auto_fix_for(path)
                        .is_some_and(|session| session.running))
                .then(|| i18n::tr("game-wait-stop-autofix"))
            }
            Action::CloseGame => {
                (!self.playing_this()).then(|| i18n::tr("game-wait-game-not-running"))
            }
            Action::Play => {
                if self.playing_this() {
                    return Some(i18n::tr("game-wait-close-before-start"));
                }
                if self.switching_to().is_some() {
                    return None;
                }
                if let Some(reason) = self
                    .selected_entry()
                    .and_then(|entry| self.proton_reason_text(&entry.path))
                {
                    return Some(reason);
                }
                if self
                    .selected_entry()
                    .is_some_and(|entry| self.launch_jobs.contains_key(&entry.path))
                {
                    return Some(i18n::tr("game-wait-game-start"));
                }
                if self.editor_working() {
                    return Some(i18n::tr("game-wait-editor"));
                }
                if self.visible_job() == Some(JobKind::Translate) && self.job.is_none() {
                    return None;
                }
                // Auto fix finishing the seen lines never holds the game up.
                if self
                    .visible_job()
                    .is_none_or(|kind| kind == JobKind::AutoFix)
                    && self.job.is_none()
                    && !self.injection_waiting()
                {
                    return None;
                }
                self.game_busy_reason().map(str::to_owned)
            }
            _ if already_in_language => Some(i18n::tr("game-wait-different-target")),
            _ => self
                .game_busy_reason()
                .map(str::to_owned)
                .or_else(|| self.translation_setup_reason()),
        }
    }

    pub(super) fn il2cpp_off(&self, entry: &Entry) -> bool {
        entry.il2cpp && self.cfg.playing.unity_il2cpp != Some(true)
    }

    /// A checked game without shipped or seen text still discovers it during play.
    fn needs_play_first(&self, entry: &Entry) -> bool {
        let caps = entry.engine.caps();
        caps.auto_fix
            && !caps.observer
            && self.selected_progress(entry).map_or(entry.il2cpp, |p| {
                p.total == 0 && (entry.il2cpp || !p.unscanned)
            })
    }

    pub(in crate::gui) fn translation_setup_reason(&self) -> Option<String> {
        self.managed_fit_issue()
            .or_else(|| match self.model_pending() {
                Ok(Some(model)) => Some(i18n::tr_args(
                    "game-wait-download-model",
                    &[("model", model.display_name.as_str().into())],
                )),
                Err(_) => Some(i18n::tr("game-wait-choose-translator")),
                Ok(None) => None,
            })
    }

    pub(super) fn rebuild_reason(&self) -> Option<&'static str> {
        self.playing_this()
            .then(|| tr_static("game-wait-close-game"))
            .or_else(|| self.game_busy_reason())
    }

    pub(super) fn perform(&mut self, action: Action) {
        if matches!(
            action,
            Action::Play | Action::Translate | Action::TranslateAgain
        ) {
            // The finished line stays until the next Play or Translate.
            if let Some(path) = self.selected_entry().map(|entry| entry.path.clone()) {
                if let Some(last) = self.auto_fix_last.get_mut(&path) {
                    last.finished = false;
                }
            }
        }
        match action {
            Action::Stop => self.stop(),
            Action::Continue => self.continue_auto_fix(),
            Action::ForgetSeen => self.confirm_forget = true,
            Action::Play
                if self.switching_to().is_some()
                    || self
                        .selected_entry()
                        .is_some_and(|entry| self.copy_work.contains_key(&entry.path)) =>
            {
                if let Some(entry) = self.selected_entry() {
                    self.play_after_switch.insert(entry.path.clone());
                }
            }
            Action::Play => self.play_selected(),
            Action::CloseGame => self.close_selected_game(),
            Action::Translate | Action::TranslateAgain => {
                self.again = action == Action::TranslateAgain;
                self.translate_selected();
            }
        }
    }
}
