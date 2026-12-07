//! Menus, Auto fix toggle, and confirmation dialogs for the game page.
//! Handles the Translate dropdown, the More menu, and modal confirmations for
//! mode switches, rebuilds, and destructive actions.

use super::super::library_panel::original_title;
use super::super::theme::TOUCH;
use super::*;

impl App {
    /// The ▾ half of the Translate split button.
    pub(super) fn translate_menu(
        &mut self,
        ui: &mut egui::Ui,
        filled: bool,
        already_in_language: bool,
        forget: bool,
    ) {
        #[cfg(any(debug_assertions, test))]
        let open_split = self.screenshot_scene("split-menu");
        #[cfg(not(any(debug_assertions, test)))]
        let open_split = false;
        let arrow = egui::RichText::new("▾");
        let menu = if filled {
            egui::Button::new(arrow.color(theme::BACKGROUND)).fill(ACCENT)
        } else {
            egui::Button::new(arrow)
        }
        .min_size(egui::vec2(0.0, TOUCH))
        .corner_radius(egui::CornerRadius {
            nw: 0,
            sw: 0,
            ne: 7,
            se: 7,
        });
        popup_menu(ui, menu, open_split, 280.0, |ui| {
            let forget = forget.then_some(Action::ForgetSeen);
            for option in MENU_ACTIONS.into_iter().chain(forget) {
                let reason = self.action_reason(option, already_in_language);
                let button = egui::Button::new(egui::RichText::new(option.label()))
                    .fill(theme::SURFACE)
                    .min_size(egui::vec2(280.0, TOUCH));
                let mut response = available(ui, reason.as_deref(), button);
                if reason.is_none() {
                    if let Some(explanation) = option.explanation() {
                        response = super::widgets::explain_control(response, &explanation);
                    }
                }
                if response.clicked() {
                    self.perform(option);
                    ui.memory_mut(|memory| memory.close_popup());
                }
            }
        });
    }

    pub(super) fn close_selected_game(&mut self) {
        let Some(path) = self.selected_entry().map(|entry| entry.path.clone()) else {
            return;
        };
        if let Some(running) = self.running.iter().find(|game| game.path == path) {
            running.process.stop();
        }
    }

    /// Why Auto fix starts off on this PC (the low hardware tier).
    pub(in crate::gui) fn auto_fix_hardware_reason(&self) -> Option<&'static str> {
        crate::autofix::hardware_reason(&self.cfg, self.translator.hardware.as_deref())
            .map(|_| tr_static("game-autofix-hardware-reason"))
    }

    /// Whether Auto fix is on for this game: its own remembered choice, or the
    /// default for a game with any translation.
    pub(in crate::gui) fn auto_fix_on(&self, entry: &Entry, translated: bool) -> bool {
        let caps = entry.engine.caps();
        if !caps.auto_fix {
            return false;
        }
        // Without a scan, playing is how such a game gets translated at all.
        let translated = translated || !caps.observer;
        let key = crate::cache::game_key(&entry.path).unwrap_or_default();
        crate::autofix::enabled_for(
            &self.cfg,
            &key,
            translated,
            self.auto_fix_hardware_reason().is_some(),
        )
    }

    pub(super) fn auto_fix_toggle(&mut self, ui: &mut egui::Ui, entry: &Entry, translated: bool) {
        let before = self.auto_fix_on(entry, translated);
        let mut on = before;
        let toggle_label = i18n::tr("game-autofix-toggle");
        if !entry.engine.caps().auto_fix {
            available_ui(ui, Some(tr_static("game-autofix-unsupported")), |ui| {
                toggle(ui, &mut on, &toggle_label);
            });
            return;
        }
        if self.auto_fix_io.is_some() || self.auto_fix_end {
            available_ui(ui, Some(Self::auto_fix_wait_reason()), |ui| {
                toggle(ui, &mut on, &toggle_label);
            });
            return;
        }
        let response = toggle(ui, &mut on, &toggle_label);
        let hover = self
            .auto_fix_hardware_reason()
            .map(str::to_owned)
            .unwrap_or_else(|| i18n::tr("game-autofix-toggle-help"));
        response.on_hover_text(hover);
        if on == before {
            return;
        }
        self.save_auto_fix(entry.path.clone(), on);
    }

    pub(super) fn more_menu(
        &mut self,
        ui: &mut egui::Ui,
        entry: &Entry,
        copy: &Path,
        has_copy: bool,
        source: Option<&str>,
        target: &str,
    ) {
        #[cfg(any(debug_assertions, test))]
        let open_more = self.screenshot_scene("more-menu")
            || self.screenshot_scene("disabled-copy")
            || self.screenshot_scene("mode-menu")
            || self.screenshot_scene("mode-menu-draw-time")
            || self.screenshot_scene("mode-menu-copy");
        #[cfg(not(any(debug_assertions, test)))]
        let open_more = false;
        popup_menu(ui, egui::Button::new("⋯"), open_more, 295.0, |ui| {
            let open_folder = |path: PathBuf| {
                let tx = self.tx.clone();
                let game = crate::activity::GameRef {
                    path: entry.path.clone(),
                    title: original_title(entry).to_owned(),
                };
                std::thread::spawn(move || {
                    if let Err(error) = reveal_path(&path) {
                        let line = format!("could not open {}: {error}", path.display());
                        crate::activity::problem(
                            Some(&game),
                            crate::activity::Severity::Error,
                            &line,
                            "",
                        );
                        let _ = tx.send(Msg::Line(line));
                    }
                });
            };
            if available(
                ui,
                (!has_copy).then(|| tr_static("game-more-open-copy-disabled")),
                egui::Button::new(i18n::tr("game-more-open-copy")),
            )
            .clicked()
            {
                open_folder(copy.to_owned());
                ui.memory_mut(|memory| memory.close_popup());
            }
            if available(
                ui,
                None,
                egui::Button::new(i18n::tr("game-more-open-original")),
            )
            .clicked()
            {
                open_folder(entry.path.clone());
                ui.memory_mut(|memory| memory.close_popup());
            }
            let editor_source = source;
            if available(
                ui,
                editor_source
                    .is_none()
                    .then(|| tr_static("game-more-choose-source")),
                egui::Button::new(i18n::tr("game-more-edit-translations")),
            )
            .clicked()
            {
                if let Some(source) = editor_source {
                    self.open_editor(ui.ctx(), entry, source, target);
                }
                ui.memory_mut(|memory| memory.close_popup());
            }
            if available(
                ui,
                self.rebuild_reason(),
                egui::Button::new(i18n::tr("game-more-rebuild-copy")),
            )
            .clicked()
            {
                self.replace_saves = false;
                self.confirm_rebuild = true;
                ui.memory_mut(|memory| memory.close_popup());
            }
            let clear = match source {
                Some(source) => i18n::tr_args(
                    "game-more-clear-pair",
                    &[
                        ("source", crate::lang::short_label(source).into()),
                        ("target", crate::lang::short_label(target).into()),
                    ],
                ),
                None => i18n::tr("game-more-clear"),
            };
            if available(
                ui,
                source
                    .is_none()
                    .then(|| tr_static("game-more-choose-source"))
                    .or_else(|| self.busy_reason()),
                egui::Button::new(egui::RichText::new(clear).color(ERROR)),
            )
            .clicked()
            {
                self.confirm_clear = true;
                ui.memory_mut(|memory| memory.close_popup());
            }
            ui.separator();
            let switching = self
                .switching
                .contains_key(&entry.path)
                .then(|| tr_static("game-wait-switching"));
            let mut on_screen = self.draw_time(entry);
            let reason = self.draw_time_reason(entry).or(switching);
            let response = available_ui(ui, reason, |ui| {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut on_screen, "");
                    ui.vertical(|ui| {
                        ui.set_max_width(250.0);
                        ui.label(egui::RichText::new(i18n::tr("game-more-draw-time")).strong());
                        ui.add(
                            egui::Label::new(dim(&i18n::tr("game-more-draw-time-subtitle"))).wrap(),
                        );
                    });
                });
            });
            response
                .response
                .on_hover_text(i18n::tr("game-mode-draw-time-help"));
            if on_screen != self.draw_time(entry) {
                self.set_draw_time(entry, on_screen, has_copy);
                ui.memory_mut(|memory| memory.close_popup());
            }
            let mut on = self.game_copy(entry);
            let reason = self.game_copy_reason(entry).or_else(|| {
                self.switching
                    .contains_key(&entry.path)
                    .then(|| tr_static("game-wait-switching"))
            });
            let _ = available_ui(ui, reason, |ui| {
                ui.horizontal(|ui| {
                    ui.checkbox(&mut on, "");
                    ui.vertical(|ui| {
                        ui.set_max_width(250.0);
                        ui.label(egui::RichText::new(i18n::tr("game-more-full-copy")).strong());
                        ui.add(
                            egui::Label::new(dim(&i18n::tr("game-more-full-copy-subtitle"))).wrap(),
                        );
                    });
                });
            });
            if on != self.game_copy(entry) {
                self.set_game_copy(entry, on, has_copy);
                ui.memory_mut(|memory| memory.close_popup());
            }
        });
    }

    pub(super) fn confirmations(
        &mut self,
        ctx: &egui::Context,
        source: Option<&str>,
        target: &str,
    ) {
        if self.confirm_forget {
            egui::Modal::new(egui::Id::new("forget_confirm")).show(ctx, |ui| {
                ui.heading(i18n::tr("game-confirm-forget-title"));
                ui.set_max_width(510.0);
                ui.label(i18n::tr("game-confirm-forget-body"));
                ui.horizontal(|ui| {
                    if ui.button(i18n::tr("game-confirm-cancel")).clicked() {
                        self.confirm_forget = false;
                    }
                    let reason = self.action_reason(Action::ForgetSeen, false);
                    if available(
                        ui,
                        reason.as_deref(),
                        egui::Button::new(
                            egui::RichText::new(i18n::tr("game-confirm-forget-confirm"))
                                .color(ERROR),
                        ),
                    )
                    .clicked()
                    {
                        self.forget_seen_lines();
                    }
                });
            });
        }
        if self.confirm_clear {
            if let Some(source) = source {
                egui::Modal::new(egui::Id::new("clear_confirm")).show(ctx, |ui| {
                    ui.heading(i18n::tr_args(
                        "game-confirm-clear-title",
                        &[
                            ("source", crate::lang::short_label(source).into()),
                            ("target", crate::lang::short_label(target).into()),
                        ],
                    ));
                    ui.set_max_width(510.0);
                    ui.label(i18n::tr("game-confirm-clear-body"));
                    ui.horizontal(|ui| {
                        if ui.button(i18n::tr("game-confirm-cancel")).clicked() {
                            self.confirm_clear = false;
                        }
                        if available(
                            ui,
                            self.busy_reason(),
                            egui::Button::new(
                                egui::RichText::new(i18n::tr("game-confirm-clear-confirm"))
                                    .color(ERROR),
                            ),
                        )
                        .clicked()
                        {
                            self.clear_cache();
                        }
                    });
                });
            }
        }
        if let Some((game, files)) = self.confirm_switch.clone() {
            egui::Modal::new(egui::Id::new("switch_confirm")).show(ctx, |ui| {
                ui.heading(i18n::tr("game-confirm-switch-title"));
                ui.set_max_width(510.0);
                let shown: Vec<_> = files.iter().take(6).map(String::as_str).collect();
                let more = files.len().saturating_sub(shown.len());
                let list = shown.join(", ");
                let changed = if more > 0 {
                    i18n::tr_args(
                        "game-confirm-switch-changed-more",
                        &[
                            ("count", files.len().into()),
                            ("formatted", format_count(files.len()).into()),
                            ("files", list.into()),
                            ("more", format_count(more).into()),
                        ],
                    )
                } else {
                    i18n::tr_args(
                        "game-confirm-switch-changed",
                        &[
                            ("count", files.len().into()),
                            ("formatted", format_count(files.len()).into()),
                            ("files", list.into()),
                        ],
                    )
                };
                ui.add(egui::Label::new(changed).wrap());
                ui.add(
                    egui::Label::new(dim(&i18n::tr_args(
                        "game-confirm-switch-backup",
                        &[("dir", crate::game_mode::BACKUP_DIR.into())],
                    )))
                    .wrap(),
                );
                ui.horizontal(|ui| {
                    if ui.button(i18n::tr("game-confirm-cancel")).clicked() {
                        self.confirm_switch = None;
                    }
                    if available(
                        ui,
                        self.rebuild_reason(),
                        egui::Button::new(i18n::tr("game-confirm-switch-confirm")),
                    )
                    .clicked()
                    {
                        self.confirm_switch = None;
                        self.start_switch(game.clone(), false, true);
                    }
                });
            });
        }
        if self.confirm_rebuild {
            egui::Modal::new(egui::Id::new("rebuild_confirm")).show(ctx, |ui| {
                ui.heading(i18n::tr("game-confirm-rebuild-title"));
                ui.set_max_width(510.0);
                ui.label(i18n::tr("game-confirm-rebuild-body"));
                ui.add_sized(
                    [220.0, TOUCH],
                    egui::Checkbox::new(
                        &mut self.replace_saves,
                        i18n::tr("game-confirm-rebuild-replace-saves"),
                    ),
                );
                ui.horizontal(|ui| {
                    if ui.button(i18n::tr("game-confirm-cancel")).clicked() {
                        self.confirm_rebuild = false;
                    }
                    if available(
                        ui,
                        self.rebuild_reason(),
                        egui::Button::new(i18n::tr("game-confirm-rebuild-confirm")),
                    )
                    .clicked()
                    {
                        self.rebuild_selected();
                    }
                });
            });
        }
    }
}
