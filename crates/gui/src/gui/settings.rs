//! Settings tab UI for translation, text fitting, playing, and storage options.
//!
//! Renders validated controls backed by `Settings` (`config.json`), including
//! `validated_endpoint`, GPU selection, Gamescope, Activity retention, and updates.
//! Docs: `docs/configuration.md`, `docs/platforms.md`.

use super::theme::{self, ACCENT, ERROR, TOUCH};
use super::*;
use crate::engine::unity::IL2CPP_KEY;

#[allow(dead_code)]
pub(super) const NO_GAME_GPU: &str = "No GPU could be identified. Connect a GPU and restart RPGT.";
#[cfg(test)]
const WINDOWS_GPU_REASON: &str = "RPGT cannot choose the GPU for native Windows games. Choose a GPU for the game in Windows Graphics settings.";

fn game_gpu_disabled_reason(detected: bool, has_gpu: bool) -> Option<String> {
    if cfg!(target_os = "windows") {
        Some(i18n::tr("settings-playing-windows-gpu-reason"))
    } else if !detected {
        Some(i18n::tr("settings-playing-detecting-gpus"))
    } else if !has_gpu {
        Some(i18n::tr("settings-playing-no-game-gpu"))
    } else {
        None
    }
}

fn combo_width(ui: &egui::Ui, label: &str, min_w: f32, max_w: f32) -> f32 {
    let text_w = ui.fonts(|f| {
        f.layout_no_wrap(
            label.to_owned(),
            egui::TextStyle::Button.resolve(ui.style()),
            theme::INK,
        )
        .size()
        .x
    });
    (text_w + 38.0).clamp(min_w, max_w)
}

fn gpu_menu(ui: &mut egui::Ui, id: &str, choices: &[(String, String)], choice: &mut String) {
    let label = choices
        .iter()
        .find(|(key, _)| key == choice)
        .map_or_else(|| choices[0].1.as_str(), |(_, label)| label.as_str());
    let width = combo_width(ui, label, 260.0, 380.0);
    egui::ComboBox::from_id_salt(id)
        .width(width)
        .selected_text(label)
        .show_ui(ui, |ui| {
            for (key, label) in choices {
                ui.selectable_value(choice, key.clone(), label);
            }
        });
}

impl App {
    #[allow(
        clippy::disallowed_methods,
        reason = "Legacy preference callers consume the confirmed write inline"
    )]
    pub(super) fn set_setting(&mut self, key: &str, value: Value) -> bool {
        if self.cfg.value(key).as_ref() == Some(&value) {
            self.settings_error = None;
            return true;
        }
        let mut changes = Map::new();
        changes.insert(key.into(), value.clone());
        match config::save_config(&changes) {
            Ok(()) => {
                self.cfg.insert(key.into(), value);
                self.settings_error = None;
                true
            }
            Err(error) => {
                self.settings_error = Some(i18n::tr_args(
                    "settings-error-save-failed",
                    &[("key", key.into()), ("error", format!("{error:#}").into())],
                ));
                false
            }
        }
    }

    /// The default is also the selected game's target until that game has its
    /// own pair, so it waits for that game as the game page's pair does.
    fn default_target_reason(&self) -> Option<&'static str> {
        let entry = self.selected_entry()?;
        (!self.pairs.contains_key(&entry.path))
            .then(|| self.pair_reason())
            .flatten()
    }

    pub(super) fn save_target(&mut self, before: &str, target: String) {
        if before != target && self.set_setting("target_language", target.clone().into()) {
            if let Some(entry) = self.selected_entry() {
                let remembered_target = cache::game_key(&entry.path)
                    .ok()
                    .and_then(|key| self.cfg.game(&key))
                    .and_then(|g| g.target_language.as_deref())
                    .is_some();
                if !remembered_target && !self.pairs.contains_key(&entry.path) {
                    self.target = target;
                }
            } else {
                self.target = target;
            }
            self.scan = None;
            self.refresh_library();
        }
    }

    pub(super) fn folders(&mut self, ui: &mut egui::Ui) {
        let mut paths = self
            .cfg
            .paths
            .library_paths
            .as_ref()
            .cloned()
            .unwrap_or_default();
        let mut remove = None;
        for (i, path) in paths.iter().enumerate() {
            ui.push_id(i, |ui| {
                theme::card().inner_margin(3).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let text_width = (ui.available_width() - TOUCH - 12.0).max(120.0);
                        let raw = path.as_str().unwrap_or_default();
                        ui.add_sized(
                            [text_width, TOUCH],
                            egui::Label::new(mono(raw))
                                .halign(egui::Align::Min)
                                .truncate(),
                        )
                        .on_hover_text(raw);
                        if ui
                            .button("✕")
                            .on_hover_text(i18n::tr("settings-games-remove-folder-tooltip"))
                            .clicked()
                        {
                            remove = Some(i);
                        }
                    });
                });
            });
        }
        if let Some(i) = remove {
            paths.remove(i);
            if self.set_setting("library_paths", paths.clone().into()) {
                self.refresh_library();
            }
        }

        let mut add = false;
        let picker = self.picker_available();
        ui.horizontal(|ui| {
            let reason = if self.checking_library_folder {
                Some(i18n::tr("settings-games-folder-checking"))
            } else if self.picking_folder {
                Some(i18n::tr("settings-games-folder-dialog-open"))
            } else {
                None
            };
            let button_label = if picker {
                i18n::tr("settings-games-add-folder-picker")
            } else {
                i18n::tr("settings-games-add-folder")
            };
            let clicked =
                available(ui, reason.as_deref(), egui::Button::new(button_label)).clicked();
            if picker {
                if clicked {
                    self.picking_folder = true;
                    let tx = self.tx.clone();
                    let ctx = ui.ctx().clone();
                    std::thread::spawn(move || {
                        let picked = picker::pick_folder();
                        let _ = tx.send(Msg::FolderPicked(picked));
                        ctx.request_repaint();
                    });
                }
            } else {
                add = clicked;
                let hint = i18n::tr("settings-games-folder-hint");
                let response = entry_field(ui, &mut self.folder_input, &hint, 390.0);
                add |= reason.is_none()
                    && response.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
            }
        });
        if add {
            let raw = self.folder_input.trim().to_owned();
            self.start_library_folder(raw, ui.ctx());
        }
    }

    pub(super) fn start_library_folder(&mut self, raw: String, ctx: &egui::Context) {
        self.checking_library_folder = true;
        let paths = library::library_paths(&self.cfg);
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = check_library_folder(&raw, &paths);
            let _ = tx.send(Msg::LibraryFolderChecked(raw, result));
            ctx.request_repaint();
        });
    }

    pub(super) fn finish_library_folder(&mut self, raw: String, result: Result<(), String>) {
        self.checking_library_folder = false;
        if let Err(error) = result {
            self.settings_error = Some(error);
            return;
        }
        let mut paths = self.cfg.paths.library_paths.clone().unwrap_or_default();
        paths.push(raw.clone().into());
        if self.set_setting("library_paths", paths.into()) {
            if self.folder_input.trim() == raw {
                self.folder_input.clear();
            }
            self.refresh_library();
        }
    }

    pub(super) fn settings_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(i18n::tr("settings-heading"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.colored_label(ACCENT, i18n::tr("settings-autosave-note"));
            });
        });
        ui.add_space(4.0);
        if let Some(error) = &self.settings_error {
            ui.colored_label(ERROR, error);
        }
        // The system-check screenshots show their section without scrolling.
        #[cfg(any(debug_assertions, test))]
        let (playing_only, system_only) = (
            self.screenshot_scene("system-no-gamescope"),
            self.screenshot_scene("system-settings"),
        );
        #[cfg(not(any(debug_assertions, test)))]
        let (playing_only, system_only) = (false, false);

        if !playing_only && !system_only {
            self.translation_section(ui);
            self.games_section(ui);
        }
        if !system_only {
            self.playing_section(ui);
        }
        if !playing_only && !system_only {
            self.activity_and_storage_section(ui);
        }
        section(ui, &i18n::tr("settings-group-system-check"), |ui| {
            self.system_check_settings(ui)
        });
        if !playing_only && !system_only {
            let advanced = egui::CollapsingHeader::new(
                egui::RichText::new(i18n::tr("settings-group-advanced"))
                    .size(13.0)
                    .color(ACCENT)
                    .strong(),
            );
            #[cfg(any(debug_assertions, test))]
            let advanced =
                advanced.open(self.screenshot_scene("settings-advanced").then_some(true));
            advanced
                .id_salt("advanced_settings")
                .show(ui, |ui| self.advanced_settings(ui));
        }
    }

    pub(super) fn translation_section(&mut self, ui: &mut egui::Ui) {
        section(ui, &i18n::tr("settings-group-translation"), |ui| {
            let old = self
                .cfg
                .translation
                .target_language
                .as_deref()
                .unwrap_or("English")
                .to_owned();
            let mut target = old.clone();
            setting_row(ui, &i18n::tr("settings-translation-language"), "", |ui| {
                available_ui(ui, self.default_target_reason(), |ui| {
                    language_combo(ui, "default_target", &mut target);
                });
            });
            self.save_target(&old, target);
            ui.separator();
            setting_row(
                ui,
                &i18n::tr("settings-translation-text-fitting"),
                "",
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let old = self.fit_enabled;
                        state_toggle(ui, &mut self.fit_enabled);
                        if self.fit_enabled != old
                            && !self.set_setting("text_fit_enabled", self.fit_enabled.into())
                        {
                            self.fit_enabled = old;
                        }
                        ui.add_space(12.0);
                        ui.label(i18n::tr("settings-translation-min-font"))
                            .on_hover_text(i18n::tr("settings-translation-min-font-tooltip"));
                        if let Some(value) = number_field(
                            ui,
                            &mut self.fit_min_font,
                            config::DEFAULT_TEXT_FIT_MIN_FONT_SIZE..=96,
                        ) {
                            self.apply_field("text_fit_min_font_size", value);
                        }
                        ui.label(i18n::tr("settings-unit-px"));
                    });
                },
            );
        });
    }

    pub(super) fn games_section(&mut self, ui: &mut egui::Ui) {
        section(ui, &i18n::tr("settings-group-games"), |ui| {
            let folders_row = ui.horizontal(|ui| {
                caption(ui, &i18n::tr("settings-games-folders"), "");
                ui.vertical(|ui| self.folders(ui));
            });
            if self.focus_game_folders {
                folders_row.response.scroll_to_me(Some(egui::Align::TOP));
                self.focus_game_folders = false;
            }
            ui.separator();
            setting_row(ui, &i18n::tr("settings-games-auto-fix"), "", |ui| {
                let before = self.cfg.playing.auto_fix_default.unwrap_or(true);
                let mut on = before;
                state_toggle(ui, &mut on);
                if on != before {
                    self.set_setting(crate::autofix::DEFAULT_KEY, on.into());
                }
            });
            ui.separator();
            setting_row(ui, &i18n::tr("settings-games-full-copy"), "", |ui| {
                let before = crate::game_mode::default_copy(&self.cfg);
                let mut on = before;
                state_toggle(ui, &mut on);
                if on != before {
                    self.set_setting(crate::game_mode::DEFAULT_KEY, on.into());
                }
            });
            ui.separator();
            setting_row(ui, &i18n::tr("settings-games-unity-il2cpp"), "", |ui| {
                let before = self.cfg.playing.unity_il2cpp == Some(true);
                let mut on = before;
                state_toggle(ui, &mut on);
                if on != before {
                    self.set_setting(IL2CPP_KEY, on.into());
                }
            });
        });
    }

    pub(super) fn playing_section(&mut self, ui: &mut egui::Ui) {
        section(ui, &i18n::tr("settings-group-playing"), |ui| {
            #[cfg(target_os = "linux")]
            {
                self.proton_row(ui);
                ui.separator();
            }
            if !self.proton_installed() {
                self.proton_note_line(ui);
            }
            self.game_hardware(ui);
            ui.separator();
            self.gamescope_modes(ui);
        });
    }

    #[cfg(target_os = "linux")]
    fn proton_row(&mut self, ui: &mut egui::Ui) {
        setting_row(ui, "Proton", "", |ui| {
            let newest = i18n::tr("settings-playing-proton-newest");
            if !self.proton_installed() {
                let mut none = String::new();
                let reason = i18n::tr("settings-playing-no-proton");
                let not_installed = i18n::tr("settings-playing-proton-not-installed");
                let width = combo_width(ui, &not_installed, 200.0, 300.0);
                available_ui(ui, Some(reason.as_str()), |ui| {
                    egui::ComboBox::from_id_salt("proton")
                        .width(width)
                        .selected_text(not_installed)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut none, String::new(), &newest);
                        })
                });
                return;
            }
            let before = self.proton.clone();
            let selected = if self.proton.is_empty() {
                newest.as_str()
            } else {
                &self.proton
            };
            let width = combo_width(ui, selected, 200.0, 300.0);
            egui::ComboBox::from_id_salt("proton")
                .width(width)
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.proton, String::new(), &newest);
                    for proton in &self.protons {
                        ui.selectable_value(&mut self.proton, proton.clone(), proton);
                    }
                });
            if self.proton != before && !self.set_setting("proton", self.proton.clone().into()) {
                self.proton = before;
            }
        });
    }

    fn gamescope_modes(&mut self, ui: &mut egui::Ui) {
        use crate::runner::PlayDisplay;

        let display = PlayDisplay::from_config(&self.cfg);
        let mut size = display.size;
        let mut refresh = display.refresh;
        let size_label = |(width, height)| format!("{width} × {height}");
        let rate_label = |rate: u32| i18n::tr_args("settings-unit-hz", &[("rate", rate.into())]);
        let installed = self.gamescope_installed();
        let note = if cfg!(target_os = "linux") && !installed {
            i18n::tr("settings-playing-no-gamescope")
        } else if display.native.is_none() {
            i18n::tr("settings-playing-display-unavailable")
        } else {
            String::new()
        };
        setting_row(ui, "Gamescope", &note, |ui| {
            let missing = i18n::tr("settings-playing-gamescope-missing-tooltip");
            ui.horizontal_wrapped(|ui| {
                #[cfg(target_os = "linux")]
                {
                    let mut gamescope = self.gamescope && installed;
                    let gamescope_word = state_word(gamescope);
                    if available(
                        ui,
                        (!installed).then_some(missing.as_str()),
                        egui::Checkbox::new(&mut gamescope, gamescope_word),
                    )
                    .changed()
                        && self.set_setting("gamescope", gamescope.into())
                    {
                        self.gamescope = gamescope;
                    }
                }
                let reason = if cfg!(target_os = "windows") {
                    Some(i18n::tr("settings-playing-gamescope-linux-only"))
                } else if !installed {
                    Some(missing)
                } else {
                    (!self.gamescope).then(|| i18n::tr("settings-playing-gamescope-off"))
                };
                let mut fullscreen = self.gamescope_fullscreen;
                available(
                    ui,
                    reason.as_deref(),
                    egui::Checkbox::new(
                        &mut fullscreen,
                        i18n::tr("settings-playing-gamescope-fullscreen"),
                    ),
                );
                if fullscreen != self.gamescope_fullscreen
                    && self.set_setting("gamescope_fullscreen", fullscreen.into())
                {
                    self.gamescope_fullscreen = fullscreen;
                }
                available_ui(ui, reason.as_deref(), |ui| {
                    ui.label(i18n::tr("settings-playing-gamescope-resolution"));
                    let selected = size_label(size);
                    let width = combo_width(ui, &selected, 115.0, 180.0);
                    egui::ComboBox::from_id_salt("gamescope_size")
                        .width(width)
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            for mode in display.resolutions {
                                ui.selectable_value(&mut size, mode, size_label(mode));
                            }
                        });
                });
                available_ui(ui, reason.as_deref(), |ui| {
                    ui.label(i18n::tr("settings-playing-gamescope-framerate"));
                    let selected = rate_label(refresh);
                    let width = combo_width(ui, &selected, 65.0, 140.0);
                    egui::ComboBox::from_id_salt("gamescope_refresh")
                        .width(width)
                        .selected_text(selected)
                        .show_ui(ui, |ui| {
                            for rate in PlayDisplay::RATES {
                                ui.selectable_value(&mut refresh, rate, rate_label(rate));
                            }
                        });
                });
            });
        });
        if size != display.size {
            let changes = Map::from_iter([
                ("launch_width".into(), size.0.into()),
                ("launch_height".into(), size.1.into()),
            ]);
            #[allow(
                clippy::disallowed_methods,
                reason = "The legacy resolution control commits both dimensions together before updating the selection"
            )]
            match config::save_config(&changes) {
                Ok(()) => {
                    self.cfg.extend(changes);
                    self.settings_error = None;
                }
                Err(error) => {
                    self.settings_error = Some(i18n::tr_args(
                        "settings-playing-gamescope-save-failed",
                        &[("error", format!("{error:#}").into())],
                    ));
                }
            }
        }
        if refresh != display.refresh {
            self.set_setting("launch_refresh", refresh.into());
        }
    }

    pub(super) fn translation_hardware(&mut self, ui: &mut egui::Ui, id: &str) {
        let hardware = self.translator.hardware.clone();
        let preference = crate::runtime::translation_preference(&self.cfg);
        let mut choices = vec![(
            "auto".to_owned(),
            i18n::tr("translator-hardware-automatic-recommended"),
        )];
        if let Some(hardware) = &hardware {
            choices.extend(hardware.gpus.iter().filter_map(|gpu| {
                gpu.backends().next()?;
                Some((gpu.identity()?, gpu.choice_label()))
            }));
        }
        choices.push(("cpu".into(), i18n::tr("translator-hardware-cpu-only")));
        let selected = hardware
            .as_ref()
            .and_then(|hardware| {
                hardware
                    .gpus
                    .iter()
                    .find(|gpu| gpu.backends().next().is_some() && gpu.matches_identity(preference))
            })
            .and_then(crate::runtime::Gpu::identity)
            .unwrap_or_else(|| preference.to_owned());
        ui.horizontal_wrapped(|ui| {
            ui.label(i18n::tr("translator-hardware-device"));
            let mut choice = selected.clone();
            available_ui(ui, self.busy_reason(), |ui| {
                #[cfg(any(debug_assertions, test))]
                self.open_gpu_screenshot_menu(ui, id);
                gpu_menu(ui, id, &choices, &mut choice);
            });
            if choice != selected && self.set_setting("translation_gpu", choice.into()) {
                if let Some(hardware) = hardware.clone() {
                    self.set_detected_hardware(hardware);
                }
                self.reset_managed_session();
            }
            if let Some(device) = self.active_translation_device() {
                ui.label(dim(&i18n::tr_args(
                    "translator-hardware-translating-on",
                    &[("device", device.to_string().into())],
                )));
            } else if let Some(hardware) = self.translator.hardware.as_ref() {
                ui.label(dim(&i18n::tr_args(
                    "translator-hardware-selected-device",
                    &[(
                        "device",
                        hardware.select(self.cpu_only()).label(hardware).into(),
                    )],
                )));
            } else {
                ui.label(dim(&i18n::tr("translator-hardware-detecting")));
            }
        });
        let Some(hardware) = self.translator.hardware.as_ref() else {
            return;
        };
        if hardware.missing_preference().is_some() {
            ui.colored_label(theme::WARN, i18n::tr("translator-hardware-gpu-unavailable"));
        }
        let selected = hardware.select(self.cpu_only());
        if let Some(gpu) = selected.gpu_index.map(|index| &hardware.gpus[index]) {
            if crate::runtime::catalogue_models().is_ok_and(|mut entries| {
                !entries.any(|entry| {
                    !entry.fixture
                        && !entry.cpu_only_option()
                        && matches!(
                            entry.match_hardware(hardware, self.cpu_only()).fit,
                            crate::runtime::Fit::Recommended | crate::runtime::Fit::TightGpu
                        )
                })
            }) {
                ui.colored_label(
                    theme::WARN,
                    i18n::tr_args(
                        "translator-hardware-no-model-fits",
                        &[("gpu", gpu.name.as_str().into())],
                    ),
                );
            }
        }
    }

    fn game_hardware(&mut self, ui: &mut egui::Ui) {
        let mut choices = vec![(
            "auto".to_owned(),
            i18n::tr("settings-playing-gpu-automatic"),
        )];
        let hardware = self.translator.hardware.as_ref();
        if cfg!(target_os = "linux") {
            if let Some(hardware) = hardware {
                choices.extend(
                    hardware
                        .gpus
                        .iter()
                        .filter_map(|gpu| Some((gpu.identity()?, gpu.choice_label()))),
                );
            }
        }
        let before = self.cfg.playing.game_gpu.as_deref().unwrap_or("auto");
        let previous = hardware
            .and_then(|hardware| {
                hardware
                    .gpus
                    .iter()
                    .find(|gpu| gpu.matches_identity(before))
            })
            .and_then(crate::runtime::Gpu::identity)
            .filter(|id| choices.iter().any(|(key, _)| key == id))
            .unwrap_or_else(|| before.to_owned());
        let mut choice = previous.clone();
        let reason = game_gpu_disabled_reason(hardware.is_some(), choices.len() > 1);
        setting_row(ui, &i18n::tr("settings-playing-game-gpu"), "", |ui| {
            ui.horizontal_wrapped(|ui| {
                available_ui(ui, reason.as_deref(), |ui| {
                    #[cfg(any(debug_assertions, test))]
                    self.open_gpu_screenshot_menu(ui, "settings-game-device");
                    gpu_menu(ui, "settings-game-device", &choices, &mut choice);
                });
                if cfg!(target_os = "linux") {
                    let info = ui.label(dim(&i18n::tr("settings-playing-game-gpu-note")));
                    explain_control(info, &i18n::tr("settings-playing-game-gpu-tooltip"));
                }
            });
        });
        if choice != previous {
            self.set_setting("game_gpu", choice.into());
        }
    }

    #[cfg(any(debug_assertions, test))]
    fn open_gpu_screenshot_menu(&self, ui: &egui::Ui, id: &str) {
        if self.screenshot_scene(id) {
            ui.memory_mut(|memory| {
                memory.open_popup(ui.make_persistent_id(egui::Id::new(id)).with("popup"))
            });
        }
    }

    pub(super) fn activity_and_storage_section(&mut self, ui: &mut egui::Ui) {
        self.activity.poll_activity_deletion(ui.ctx());
        section(ui, &i18n::tr("settings-group-activity-and-storage"), |ui| {
            use crate::activity::{session, KEEP_KEY};
            let old = self.cfg.diagnostics.keep_activity_log.unwrap_or(true);
            let mut keep = old;
            let id = egui::Id::new("confirm_delete_saved_activity");
            let mut confirming = ui
                .ctx()
                .data(|data| data.get_temp::<bool>(id))
                .unwrap_or(false);
            setting_row(ui, &i18n::tr("settings-activity-keep"), "", |ui| {
                ui.horizontal_wrapped(|ui| {
                    state_toggle(ui, &mut keep);
                    ui.add_space(12.0);
                    let deleting = self.activity.history.deleting();
                    let reason = deleting
                        .then(|| i18n::tr("settings-activity-deleting-reason"))
                        .or_else(|| {
                            session()
                                .is_none()
                                .then(|| i18n::tr("settings-activity-no-session-reason"))
                        });
                    if available(
                        ui,
                        reason.as_deref(),
                        egui::Button::new(i18n::tr("settings-activity-delete-button")),
                    )
                    .clicked()
                    {
                        confirming = true;
                    }
                });
            });
            if old != keep && self.set_setting(KEEP_KEY, keep.into()) {
                if let Some(log) = session() {
                    log.keep_between_sessions(keep);
                }
            }
            if let Some(notice) = &self.activity.history.delete_notice {
                match notice {
                    Ok(()) => ui.colored_label(ACCENT, i18n::tr("settings-activity-deleted")),
                    Err(error) => ui.colored_label(
                        ERROR,
                        i18n::tr_args(
                            "settings-activity-delete-failed",
                            &[("error", error.as_str().into())],
                        ),
                    ),
                };
            }
            if confirming {
                let modal = egui::Modal::new(id).show(ui.ctx(), |ui| {
                    ui.set_max_width(520.0);
                    ui.heading(i18n::tr("settings-activity-delete-heading"));
                    ui.add(egui::Label::new(i18n::tr("settings-activity-delete-body")).wrap());
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new(i18n::tr("translator-common-cancel"))
                                    .min_size(egui::vec2(0.0, TOUCH)),
                            )
                            .clicked()
                        {
                            confirming = false;
                        }
                        if ui
                            .add(
                                egui::Button::new(i18n::tr("settings-activity-delete-button"))
                                    .min_size(egui::vec2(0.0, TOUCH)),
                            )
                            .clicked()
                        {
                            self.activity.history.delete();
                            confirming = false;
                        }
                    });
                });
                confirming &= !modal.should_close();
            }
            ui.ctx().data_mut(|data| data.insert_temp(id, confirming));
            ui.separator();
            setting_row(ui, &i18n::tr("settings-storage-data"), "", |ui| {
                ui.horizontal(|ui| {
                    if ui.button(i18n::tr("settings-storage-open")).clicked() {
                        let tx = self.tx.clone();
                        #[allow(
                            clippy::disallowed_methods,
                            reason = "The desktop helper runs on a worker"
                        )]
                        std::thread::spawn(move || {
                            let dir = config::app_dir();
                            if let Err(error) =
                                std::fs::create_dir_all(&dir).and_then(|()| reveal_path(&dir))
                            {
                                let _ = tx.send(Msg::SettingsProblem(i18n::tr_args(
                                    "settings-error-open-failed",
                                    &[
                                        ("path", dir.display().to_string().into()),
                                        ("error", error.to_string().into()),
                                    ],
                                )));
                            }
                        });
                    }
                    if self.data_size.is_none() && !self.data_size_requested {
                        self.read_data_size(ui.ctx());
                    }
                    let size = match &self.data_size {
                        Some(Ok(bytes)) => format_size(*bytes),
                        Some(Err(error)) => i18n::tr_args(
                            "settings-storage-size-unavailable",
                            &[("error", error.as_str().into())],
                        ),
                        None => i18n::tr("settings-storage-measuring"),
                    };
                    ui.add(
                        egui::Label::new(mono(&format!(
                            "{} · {size}",
                            config::app_dir().display()
                        )))
                        .truncate(),
                    );
                });
            });
            ui.separator();
            setting_row(ui, &i18n::tr("settings-updates-check"), "", |ui| {
                let before = crate::update::check_for_updates_enabled(&self.cfg);
                let mut on = before;
                state_toggle(ui, &mut on);
                if on != before {
                    self.set_setting(crate::update::CHECK_FOR_UPDATES_KEY, on.into());
                }
            });
        });
    }

    pub(super) fn advanced_settings(&mut self, ui: &mut egui::Ui) {
        theme::card().inner_margin(8).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            setting_row(ui, &i18n::tr("settings-advanced-monitoring"), "", |ui| {
                let before = self.monitor;
                state_toggle(ui, &mut self.monitor);
                if self.monitor != before
                    && !self.set_setting("measure_coverage", self.monitor.into())
                {
                    self.monitor = before;
                }
            });
            ui.separator();
            setting_row(
                ui,
                &i18n::tr("settings-advanced-request-logging"),
                "",
                |ui| {
                    let old = self.tracer;
                    ui.add_sized(
                        [55.0, TOUCH],
                        egui::Checkbox::new(&mut self.tracer, i18n::tr("settings-advanced-on")),
                    )
                    .on_hover_text(i18n::tr("settings-advanced-request-logging-tooltip"));
                    if self.tracer != old && !self.set_setting("trace_api", self.tracer.into()) {
                        self.tracer = old;
                    }
                },
            );
        });
    }

    fn apply_field(&mut self, key: &str, value: Result<Value, String>) {
        save_field(&mut self.cfg, &mut self.settings_error, key, value);
    }

    pub(super) fn read_data_size(&mut self, ctx: &egui::Context) {
        self.data_size_requested = true;
        if self
            .data_size_in_flight
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        #[cfg(test)]
        {
            self.data_size_walks += 1;
        }
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let in_flight = self.data_size_in_flight.clone();
        std::thread::spawn(move || {
            let size = directory_size(&config::app_dir()).map_err(|e| e.to_string());
            let _ = tx.send(Msg::DataSize(size));
            in_flight.store(false, std::sync::atomic::Ordering::Release);
            ctx.request_repaint();
        });
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "Legacy field validation returns its confirmed write to the editing control"
)]
fn save_field(
    cfg: &mut crate::config::Settings,
    error: &mut Option<String>,
    key: &str,
    value: Result<Value, String>,
) {
    match value {
        Ok(value) if cfg.value(key).as_ref() == Some(&value) => *error = None,
        Ok(value) => match config::save_config(&Map::from_iter([(key.into(), value.clone())])) {
            Ok(()) => {
                cfg.insert(key.into(), value);
                *error = None;
            }
            Err(e) => {
                *error = Some(i18n::tr_args(
                    "settings-error-save-failed",
                    &[("key", key.into()), ("error", format!("{e:#}").into())],
                ))
            }
        },
        Err(message) => *error = Some(format!("{key}: {message}")),
    }
}

#[allow(dead_code)]
pub(super) const MONITORING_LABEL: &str = "Active Translation Monitoring";

fn section(ui: &mut egui::Ui, title: &str, content: impl FnOnce(&mut egui::Ui)) {
    ui.label(egui::RichText::new(title).size(13.0).color(ACCENT).strong());
    theme::card().inner_margin(8).show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        content(ui);
    });
    ui.add_space(6.0);
}

fn setting_row(
    ui: &mut egui::Ui,
    title: &str,
    note: &str,
    control: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    ui.horizontal(|ui| {
        caption(ui, title, note);
        control(ui);
    })
    .response
}

fn caption_column_width(ui: &egui::Ui) -> f32 {
    const KEYS: &[&str] = &[
        "settings-translation-language",
        "settings-translation-text-fitting",
        "settings-games-folders",
        "settings-games-auto-fix",
        "settings-games-full-copy",
        "settings-games-unity-il2cpp",
        "settings-playing-game-gpu",
        "settings-activity-keep",
        "settings-storage-data",
        "settings-advanced-monitoring",
        "settings-advanced-request-logging",
    ];
    let font = egui::TextStyle::Body.resolve(ui.style());
    let widest = KEYS
        .iter()
        .map(|key| {
            ui.fonts(|f| {
                f.layout_no_wrap(i18n::tr(key), font.clone(), theme::INK)
                    .size()
                    .x
            })
        })
        .fold(0.0_f32, f32::max);
    // Keep 236px as the English floor; widen up to 340px for longer locales so
    // captions never crowd their controls, and wrap beyond that.
    (widest + 20.0).clamp(236.0, 340.0)
}

fn caption(ui: &mut egui::Ui, title: &str, note: &str) {
    let width = caption_column_width(ui);
    ui.allocate_ui_with_layout(
        egui::vec2(width, TOUCH),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            ui.set_width(width);
            ui.spacing_mut().item_spacing.y = 1.0;
            if note.is_empty() {
                ui.add_space(8.0);
                ui.add(egui::Label::new(egui::RichText::new(title).strong()).wrap());
            } else {
                ui.add(egui::Label::new(egui::RichText::new(title).strong()).wrap());
                ui.add(egui::Label::new(dim(note)).wrap());
            }
        },
    );
}

fn number_field(
    ui: &mut egui::Ui,
    field: &mut String,
    range: std::ops::RangeInclusive<i64>,
) -> Option<Result<Value, String>> {
    entry_field(ui, field, "", 65.0).lost_focus().then(|| {
        let raw = field.trim();
        let result = raw
            .replace(',', "")
            .parse::<i64>()
            .ok()
            .filter(|n| range.contains(n))
            .filter(|n| !raw.contains(',') || format_count(n) == raw);
        match result {
            Some(n) => {
                *field = format_count(n);
                Ok(Value::from(n))
            }
            None => Err(i18n::tr_args(
                "settings-error-number-range",
                &[
                    ("min", format_count(range.start()).into()),
                    ("max", format_count(range.end()).into()),
                ],
            )),
        }
    })
}

pub(super) fn validated_endpoint(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    let valid = raw.parse::<ureq::http::Uri>().is_ok_and(|uri| {
        matches!(uri.scheme_str(), Some("http" | "https"))
            && uri
                .host()
                .is_some_and(|host| !host.is_empty() && !host.contains('@'))
            && uri.query().is_none()
            && uri
                .authority()
                .is_some_and(|authority| !authority.as_str().contains('@'))
    });
    if valid && !raw.contains('#') {
        Ok(raw.to_owned())
    } else {
        Err(i18n::tr("settings-error-invalid-endpoint"))
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "The library folder worker resolves paths"
)]
fn check_library_folder(raw: &str, paths: &[PathBuf]) -> Result<(), String> {
    let folder = library::expand_tilde(raw);
    if raw.is_empty() || !folder.is_dir() {
        return Err(i18n::tr("settings-error-folder-missing"));
    }
    let canonical = folder.canonicalize().map_err(|error| {
        i18n::tr_args(
            "settings-error-open-failed",
            &[
                ("path", folder.display().to_string().into()),
                ("error", error.to_string().into()),
            ],
        )
    })?;
    if paths
        .iter()
        .any(|path| path.canonicalize().is_ok_and(|path| path == canonical))
    {
        return Err(i18n::tr("settings-error-folder-duplicate"));
    }
    Ok(())
}

#[allow(
    clippy::disallowed_methods,
    reason = "The data-size worker walks the directory"
)]
fn directory_size(path: &Path) -> std::io::Result<u64> {
    let mut bytes = 0u64;
    let mut directories = vec![path.to_path_buf()];
    while let Some(dir) = directories.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if dir == path && error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(0)
            }
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let metadata = std::fs::symlink_metadata(entry.path())?;
            if metadata.is_dir() {
                directories.push(entry.path());
            } else if metadata.is_file() {
                bytes = bytes.saturating_add(metadata.len());
            }
        }
    }
    Ok(bytes)
}

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        return i18n::tr_args("settings-size-b", &[("value", format_count(bytes).into())]);
    }
    let mut size = bytes as f64;
    for key in [
        "settings-size-kib",
        "settings-size-mib",
        "settings-size-gib",
        "settings-size-tib",
        "settings-size-pib",
    ] {
        size /= 1024.0;
        if size < 1024.0 || key == "settings-size-pib" {
            return i18n::tr_args(key, &[("value", i18n::format_decimal(size, 1).into())]);
        }
    }
    unreachable!()
}

#[cfg(test)]
mod gpu_tests {
    use super::*;

    #[test]
    fn game_gpu_disabled_reason_explains_platform_and_detection() {
        if cfg!(target_os = "windows") {
            assert_eq!(
                game_gpu_disabled_reason(true, true).as_deref(),
                Some(WINDOWS_GPU_REASON)
            );
            assert!(WINDOWS_GPU_REASON.contains("Windows Graphics settings"));
        } else {
            assert!(game_gpu_disabled_reason(false, false)
                .unwrap()
                .contains("detect"));
            assert_eq!(
                game_gpu_disabled_reason(true, false).as_deref(),
                Some(NO_GAME_GPU)
            );
            assert_eq!(game_gpu_disabled_reason(true, true), None);
        }
    }

    #[test]
    fn translation_gpu_menu_keeps_a_small_gpu_selectable_and_reports_fallback() {
        let mut app = App::default();
        let mut hardware = crate::runtime::Hardware::preview("desktop");
        let mut small = hardware.gpus[0].clone();
        small.name = "Small GPU".into();
        small.pci_bus = Some("0000:03:00.0".into());
        small.cuda_uuid = None;
        small.vulkan_uuid = Some("small-gpu-uuid".into());
        small.vulkan_index = Some(2);
        small.vram_bytes = Some(8 << 20);
        let id = small.identity().unwrap();
        hardware.gpus.push(small);
        app.cfg.insert("translation_gpu".into(), id.into());
        app.set_detected_hardware(hardware.clone().into());
        let ctx = egui::Context::default();
        let draw = |app: &mut App| {
            let out = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    app.translation_hardware(ui, "test-translation-device");
                });
            });
            out.shapes
                .into_iter()
                .filter_map(|shape| match shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        let labels = draw(&mut app);
        assert!(labels.contains("Small GPU"), "{labels}");
        assert!(labels.contains("No catalogue model fits"), "{labels}");
        assert!(
            labels.contains("Selected device · Small GPU (Vulkan)"),
            "{labels}"
        );

        hardware.gpus.pop();
        app.set_detected_hardware(hardware.into());
        let labels = draw(&mut app);
        assert!(labels.contains("Automatic (recommended)"), "{labels}");
        assert!(
            labels.contains("The selected GPU is unavailable"),
            "{labels}"
        );
    }
}
