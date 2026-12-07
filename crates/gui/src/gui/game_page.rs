//! Per-game detail view in the desktop GUI.
//!
//! Owns `AutoFixSlot`, `AutoFixView`, `Buttons`, `Action`, `PairDisk`, `buttons`,
//! and `launch_label` for Play, Translate, Auto fix, progress bars, and mode menus.
//! Docs: `docs/live-translation.md`, `docs/translation-file.md`.

mod actions;
mod dialogs;
mod mode;
mod progress;
mod state;

pub(super) use state::PairDisk;

use super::theme::{ACCENT, ERROR, WARN};
use super::*;

/// What the Translate slot does for Auto fix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AutoFixSlot {
    /// Nothing to do, or nothing for this game.
    Idle,
    /// Auto fix has lines and is asking for them: the slot is Stop.
    Working,
    /// Stopped with lines left, or lines left from before: the slot is
    /// Continue.
    Stopped,
}

/// Auto fix on the game page: the slot, the card and the Queued tile.
#[derive(Clone, Debug)]
pub(super) struct AutoFixView {
    pub slot: AutoFixSlot,
    pub progress: Option<crate::autofix::Progress>,
    /// Live queued lines, or the seen list on disk when no session runs.
    pub queued: usize,
}

impl Default for AutoFixView {
    fn default() -> Self {
        Self {
            slot: AutoFixSlot::Idle,
            progress: None,
            queued: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    Play,
    CloseGame,
    Translate,
    Stop,
    Continue,
    TranslateAgain,
    ForgetSeen,
}

/// The ▾ menu beside Translate.
const MENU_ACTIONS: [Action; 1] = [Action::TranslateAgain];

impl Action {
    fn label(self) -> String {
        i18n::tr(match self {
            Self::Play => "game-action-play",
            Self::CloseGame => "game-action-close-game",
            Self::Translate => "game-action-translate",
            Self::Stop => "game-action-stop",
            Self::Continue => "game-action-continue",
            Self::TranslateAgain => "game-action-translate-again",
            Self::ForgetSeen => "game-action-clear-queued",
        })
    }

    fn explanation(self) -> Option<String> {
        let key = match self {
            Self::Translate | Self::Play => return None,
            Self::CloseGame => "game-action-close-game-help",
            Self::Stop => "game-action-stop-help",
            Self::Continue => "game-action-continue-help",
            Self::ForgetSeen => "game-action-clear-queued-help",
            Self::TranslateAgain => "game-action-translate-again-help",
        };
        Some(i18n::tr(key))
    }
}

/// Which of the two buttons is filled as the obvious next step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Filled {
    Play,
    Translate,
}

/// The game page's two buttons, **[▶ Play] [Translate ▾]**.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Buttons {
    pub play: Action,
    pub translate: Action,
    pub filled: Filled,
}

pub(super) fn buttons(
    progress: Option<&library::Progress>,
    recorded_copy: bool,
    already_in_language: bool,
    translating: bool,
    playing: bool,
) -> Buttons {
    let started = recorded_copy && progress.is_some_and(|p| p.translated > 0);
    Buttons {
        play: if playing {
            Action::CloseGame
        } else {
            Action::Play
        },
        translate: if translating {
            Action::Stop
        } else {
            Action::Translate
        },
        // While the game runs, Close game stays filled (approved mockup).
        filled: if playing || translating || already_in_language || started {
            Filled::Play
        } else {
            Filled::Translate
        },
    }
}

/// The two buttons' widths. They are fixed because the Play button now carries
/// the launching progress, whose text is longer than "▶ Play" and shorter than
/// "■ Close game": the row must not move while a game starts.
pub(super) const PLAY_WIDTH: f32 = 142.0;
const SPLIT_WIDTH: f32 = 120.0;

fn button_slot_width(ui: &egui::Ui, labels: &[String], floor: f32) -> f32 {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let pad = 2.0 * ui.style().spacing.button_padding.x + 6.0;
    let widest = labels
        .iter()
        .map(|label| {
            ui.fonts(|f| {
                f.layout_no_wrap(label.clone(), font.clone(), theme::INK)
                    .size()
                    .x
            })
        })
        .fold(0.0_f32, f32::max);
    (widest + pad).max(floor)
}

fn play_slot_width(ui: &egui::Ui) -> f32 {
    let labels = [
        Action::Play.label(),
        Action::CloseGame.label(),
        i18n::tr("game-launch-starting"),
        i18n::tr("game-launch-preparing"),
        i18n::tr("game-launch-copying"),
        i18n::tr_args(
            "game-launch-copying-percent",
            &[("percent", format_count(100).into())],
        ),
    ];
    button_slot_width(ui, &labels, PLAY_WIDTH)
}

fn split_slot_width(ui: &egui::Ui) -> f32 {
    let labels = [
        Action::Translate.label(),
        Action::Stop.label(),
        Action::Continue.label(),
        i18n::tr("game-action-configure"),
    ];
    button_slot_width(ui, &labels, SPLIT_WIDTH)
}

/// The words the Play button says while a launch job runs. The panel
/// that used to report this is gone, so the button names the half of the start
/// the job is in — and the percent only when the pipeline counts something to
/// take a percent from, because a bar that invents one is worse than a label
/// that admits it does not know yet.
///
/// The word has to be short: the button is `PLAY_WIDTH` wide whatever it says,
/// and a label that does not fit loses its end to an ellipsis — which is
/// exactly the digit the user is watching. The test
/// `the_play_button_never_cuts_the_percentage` keeps the longest thing this can
/// return inside the button.
pub(super) fn launch_label(snapshot: &pipeline::Snapshot) -> String {
    if snapshot.stage == flow::STARTING_GAME {
        return i18n::tr("game-launch-starting");
    }
    if snapshot.stage == flow::PREPARING_GAME {
        return i18n::tr("game-launch-preparing");
    }
    if snapshot.total == 0 {
        return i18n::tr("game-launch-copying");
    }
    let percent = (snapshot.done * 100 / snapshot.total).clamp(0, 100);
    i18n::tr_args(
        "game-launch-copying-percent",
        &[("percent", format_count(percent).into())],
    )
}

impl App {
    pub(super) fn game_tab(&mut self, ui: &mut egui::Ui) {
        let Some(entry) = self.selected_entry().cloned() else {
            ui.heading(i18n::tr("game-empty-heading"));
            return;
        };
        let progress = self.selected_progress(&entry);
        let cfg = self.cfg_form();
        let target = flow::target_language(&cfg);
        let source = self.selected_source(&entry);
        let pair = source
            .as_deref()
            .map(|source| PairKey::new(entry.path.clone(), source, &target));
        let copy = workdir::copy_path_for(&entry.path, &target);
        let has_copy = workdir::has_target_copy(&copy, &entry.path, &target);
        // Shared matches can exist before this game has ever been
        // translated. The pair's game list records translation or injection
        // for this game, including runs stopped after saving some answers.
        if let Some(pair) = &pair {
            self.refresh_pair_disk(ui, pair);
        }
        let recorded_copy = pair
            .as_ref()
            .filter(|_| has_copy && progress.as_ref().is_some_and(|p| p.translated > 0))
            .map_or(Ok(false), |pair| {
                self.pair_snapshot(pair, self.load_time_mode()).map_or_else(
                    || {
                        // The library already has a pair-specific record
                        // while the fresh game-page snapshot is in flight.
                        Ok(entry.started
                            && entry.source.as_deref().is_some_and(|source| {
                                PairKey::new(entry.path.clone(), source, &entry.target) == *pair
                            }))
                    },
                    |disk| disk.recorded.clone(),
                )
            });
        let translated = recorded_copy.as_ref().is_ok_and(|recorded| *recorded);
        if has_copy {
            self.remember_mode(
                &entry,
                &target,
                source
                    .as_deref()
                    .filter(|_| progress.as_ref().is_some_and(|p| p.translated > 0)),
            );
        }
        #[cfg(any(debug_assertions, test))]
        let translated = translated
            || [
                "autofix-translating",
                "autofix-playing",
                "autofix-done",
                "autofix-working",
                "autofix-stopped",
                "autofix-finishing",
                "autofix-later",
                "autofix-together",
                "autofix-finished",
                "mode-menu",
                "mode-menu-draw-time",
                "mode-menu-copy",
                "mode-load-time",
                "mode-draw-time",
                "mode-copy",
                "mode-read-only",
                "mode-switching",
                "mode-switch-confirm",
            ]
            .iter()
            .any(|scene| self.screenshot_scene(scene));
        self.header(ui, &entry, progress.as_ref());
        ui.separator();
        let translating = matches!(self.visible_job(), Some(JobKind::Translate));
        let auto_fix = pair
            .as_ref()
            .map(|pair| self.auto_fix_view(ui, pair))
            .unwrap_or_default();
        self.action_bar(
            ui,
            &entry,
            progress.as_ref(),
            translating,
            &copy,
            has_copy,
            translated,
            source.as_deref(),
            &target,
            &auto_fix,
        );
        if let Some(pair) = &pair {
            self.translation_file_note(ui, pair);
        }
        if let Err(error) = recorded_copy {
            ui.colored_label(
                ERROR,
                i18n::tr_args(
                    "game-error-read-pair",
                    &[("error", format!("{error:#}").into())],
                ),
            );
        }
        self.proton_note(ui, &entry.path);
        if self.il2cpp_off(&entry) {
            ui.add_space(6.0);
            theme::card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(WARN, "!");
                    ui.label(i18n::tr("game-notice-il2cpp-off"));
                });
            });
        }
        // One unified progress bar card for every state (Translate, Auto fix,
        // switching models, starting, and idle).
        self.draw_progress_card(
            ui,
            &entry,
            progress.as_ref().filter(|p| !p.unscanned),
            pair.as_ref(),
            &auto_fix,
        );
        if !translating {
            if let Some(left) = pair.as_ref().and_then(|p| self.untranslated.get(p)) {
                let left = left.clone();
                self.untranslated_card(ui, &entry, &left, source.as_deref(), &target);
            }
        }
        let price = config::active_connection(&self.cfg)
            .ok()
            .flatten()
            .and_then(|profile| profile.price_per_million);
        if matches!(
            config::translator(&self.cfg),
            Ok(config::Translator::Endpoint)
        ) && (price.is_some()
            || self.text_leaves_machine() == Some(crate::connections::Privacy::Internet))
        {
            if let Some(progress) = progress.as_ref().filter(|p| !p.unscanned) {
                let input = progress.tokens.input.to_string();
                let output = progress.tokens.output.to_string();
                let label =
                    if let Some(price) = price.filter(|price| price.is_finite() && *price >= 0.0) {
                        let cost = price * (progress.tokens.input + progress.tokens.output) as f64
                            / 1_000_000.0;
                        i18n::tr_args(
                            "game-tokens-estimate-cost",
                            &[
                                ("input", input.into()),
                                ("output", output.into()),
                                ("cost", i18n::format_decimal(cost, 4).into()),
                            ],
                        )
                    } else {
                        i18n::tr_args(
                            "game-tokens-estimate",
                            &[("input", input.into()), ("output", output.into())],
                        )
                    };
                ui.label(dim(&label))
                    .on_hover_text(i18n::tr("game-tokens-estimate-help"));
            } else if entry.engine != crate::engine::EngineKind::Unity {
                ui.label(dim(&i18n::tr("game-tokens-estimating")));
            }
        }
        if let Some((_, kind)) = &self.error {
            self.error_banner(ui, *kind);
        }
        if let Some(report) = self
            .boot_reports
            .get(&copy)
            .filter(|report| report.has_errors() || !report.notices.is_empty())
        {
            ui.add_space(10.0);
            let mut card = theme::card();
            if report.has_errors() {
                card = card.fill(egui::Color32::from_rgb(53, 29, 34));
            }
            let details_id = ui.id().with(("boot_report_details", &copy));
            let mut show_details = ui
                .ctx()
                .data(|data| data.get_temp::<bool>(details_id))
                .unwrap_or(false);
            card.show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button(i18n::tr("game-banner-details")).clicked() {
                            show_details = !show_details;
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            if report.has_errors() {
                                let raw = report.summary();
                                let summary = raw
                                    .strip_prefix("The game reported ")
                                    .and_then(|s| s.strip_suffix(" during play."))
                                    .and_then(|s| {
                                        s.strip_suffix(" errors")
                                            .or_else(|| s.strip_suffix(" error"))
                                    })
                                    .and_then(|n| n.parse::<usize>().ok())
                                    .map_or(raw, |errors| {
                                        i18n::tr_args(
                                            "game-boot-errors",
                                            &[
                                                ("count", errors.into()),
                                                ("formatted", format_count(errors).into()),
                                            ],
                                        )
                                    });
                                ui.add(
                                    egui::Label::new(egui::RichText::new(summary).color(ERROR))
                                        .wrap(),
                                );
                            } else {
                                ui.add(egui::Label::new(i18n::tr("game-boot-warnings")).wrap());
                            }
                        });
                    });
                });
                if show_details {
                    for problem in &report.problems {
                        ui.add(egui::Label::new(mono(problem)).wrap());
                    }
                    for entry in &report.notices {
                        ui.add(egui::Label::new(mono(&entry.notice.to_string())).wrap());
                    }
                }
            });
            ui.ctx()
                .data_mut(|data| data.insert_temp(details_id, show_details));
        }
        self.confirmations(ui.ctx(), source.as_deref(), &target);
    }
}

#[cfg(test)]
mod menu_tests {
    use super::*;

    #[test]
    fn translate_menu_excludes_diagnostics() {
        assert_eq!(
            MENU_ACTIONS.map(Action::label),
            ["Translate everything again"]
        );
    }
}
