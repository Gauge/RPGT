//! Progress cards, section breakdowns, error banners, and untranslated-line
//! prompts shown on the game page.

use super::super::theme::{self, ERROR, WARN};
use super::*;

impl App {
    fn coverage_queue(&self, ui: &mut egui::Ui, pair: &PairKey) -> usize {
        #[cfg(any(debug_assertions, test))]
        if self.screenshot_scene("coverage") {
            return 7;
        }
        match self
            .pair_snapshot(pair, self.load_time_mode())
            .map_or(Ok(0), |disk| disk.queued.clone())
        {
            Ok(queued) => queued,
            Err(error) => {
                ui.colored_label(
                    WARN,
                    i18n::tr_args(
                        "game-error-read-coverage",
                        &[("error", format!("{error:#}").into())],
                    ),
                );
                0
            }
        }
    }

    fn base_sections(progress: Option<&library::Progress>) -> crate::pipeline::Sections {
        let mut sections = progress
            .map(|p| p.sections.clone())
            .unwrap_or_else(crate::pipeline::Sections::standard);
        if sections.progress.is_empty() {
            sections = crate::pipeline::Sections::standard();
            if let Some(p) = progress.filter(|p| p.total > 0) {
                let story = sections.count(crate::pipeline::Section::Story);
                story.done = p.translated;
                story.total = p.total;
            }
        }
        sections
    }

    fn merge_auto_fix_sections(
        sections: &mut crate::pipeline::Sections,
        auto: &crate::pipeline::Sections,
    ) {
        for row in &auto.progress {
            let target = sections.count(row.section);
            if row.section == crate::pipeline::Section::OnScreen {
                target.done = target.done.max(row.done);
                target.total = target.total.max(row.total);
            } else {
                target.done = target.done.saturating_add(row.done).min(target.total);
            }
            target.queued = target.queued.max(row.queued);
            target.failed = target.failed.saturating_add(row.failed);
        }
    }

    /// Time left for everything remaining across all sections at the measured
    /// speed, falling back to the section estimate only while no speed is known.
    fn total_eta(
        sections: &crate::pipeline::Sections,
        lines_per_minute: Option<usize>,
    ) -> Option<std::time::Duration> {
        let left: usize = sections
            .progress
            .iter()
            .map(|p| p.total.saturating_sub(p.done + p.failed))
            .sum();
        if let (Some(lpm), true) = (lines_per_minute.filter(|&lpm| lpm > 0), left > 0) {
            Some(std::time::Duration::from_secs_f64(
                left as f64 / (lpm as f64 / 60.0),
            ))
        } else {
            sections.current.as_ref().and_then(|work| work.time_left)
        }
    }

    pub(super) fn draw_progress_card(
        &self,
        ui: &mut egui::Ui,
        entry: &Entry,
        progress: Option<&library::Progress>,
        pair: Option<&PairKey>,
        auto_fix: &AutoFixView,
    ) {
        let mut sections = Self::base_sections(progress);
        let (headline, speed, stopped) = if self
            .visible_job()
            .is_some_and(|kind| !matches!(kind, JobKind::AutoFix | JobKind::Launch))
        {
            let snapshot = self.snapshot();
            if !snapshot.sections.progress.is_empty() {
                sections = snapshot.sections.clone();
            }
            if let Some(auto) = auto_fix
                .progress
                .as_ref()
                .filter(|_| auto_fix.slot == AutoFixSlot::Working)
            {
                Self::merge_auto_fix_sections(&mut sections, &auto.sections);
            }
            let lpm = self
                .visible_progress()
                .estimate(std::time::Instant::now(), &snapshot)
                .map(|s| s.lines_per_minute);
            let speed = lpm
                .map(|s| i18n::tr_args("game-progress-speed", &[("speed", format_count(s).into())]))
                .unwrap_or_default();
            let eta = Self::total_eta(&sections, lpm);
            let stopped = snapshot.stage.starts_with("Paused");
            let headline = if let Some(model) = snapshot
                .stage
                .strip_prefix("Switching to ")
                .and_then(|s| s.strip_suffix('…'))
            {
                i18n::tr_args(
                    "game-progress-translating-switching",
                    &[("model", model.into())],
                )
            } else if snapshot.stage.starts_with("Switching") {
                i18n::tr_args(
                    "game-progress-translating-stage",
                    &[("stage", snapshot.stage.as_str().into())],
                )
            } else if stopped {
                localize_paused_stage(&snapshot.stage)
            } else if let Some(eta) = eta {
                i18n::tr_args(
                    "game-progress-translating-eta",
                    &[("eta", super::game_sections::format_eta(eta).into())],
                )
            } else {
                i18n::tr("game-progress-translating")
            };
            (headline, speed, stopped)
        } else if let Some(auto) = auto_fix
            .progress
            .as_ref()
            .filter(|_| auto_fix.slot != AutoFixSlot::Idle)
        {
            Self::merge_auto_fix_sections(&mut sections, &auto.sections);
            let lpm = (!auto.stopped).then_some(auto.lines_per_minute).flatten();
            let speed = lpm
                .map(|s| i18n::tr_args("game-progress-speed", &[("speed", format_count(s).into())]))
                .unwrap_or_default();
            let eta = (!auto.stopped)
                .then(|| Self::total_eta(&sections, lpm))
                .flatten();
            let headline = if auto.stopped {
                i18n::tr("game-progress-autofix-stopped")
            } else if let Some(eta) = eta {
                i18n::tr_args(
                    "game-progress-autofix-eta",
                    &[("eta", super::game_sections::format_eta(eta).into())],
                )
            } else {
                i18n::tr("game-progress-autofix")
            };
            (headline, speed, auto.stopped)
        } else if let Some(batch) = self
            .running
            .iter()
            .find(|game| game.path == entry.path)
            .and_then(|game| game.process.live.as_ref())
            .and_then(crate::pipeline::LiveProgress::read)
        {
            Self::merge_auto_fix_sections(&mut sections, &batch.sections);
            if batch.failed > 0 {
                let screen = sections.count(crate::pipeline::Section::OnScreen);
                screen.failed = screen.failed.max(batch.failed);
            }
            (i18n::tr("game-progress-autofix"), String::new(), false)
        } else {
            let queued = auto_fix
                .queued
                .max(pair.map_or(0, |pair| self.coverage_queue(ui, pair)));
            if queued > 0 {
                let screen = sections.count(crate::pipeline::Section::OnScreen);
                screen.queued = screen.queued.max(queued);
                screen.total = screen
                    .total
                    .max(screen.done + screen.queued + screen.failed);
            }
            let pct = progress.map_or(0, library::Progress::percent);
            (
                i18n::tr_args(
                    "game-progress-percent-translated",
                    &[("percent", format_count(pct).into())],
                ),
                String::new(),
                false,
            )
        };

        super::game_sections::Card {
            id: ui.id().with(&entry.path),
            headline: &headline,
            speed: &speed,
            sections: &sections,
            stopped,
        }
        .draw(ui);
    }

    pub(in crate::gui) fn error_banner(&mut self, ui: &mut egui::Ui, kind: JobKind) {
        ui.add_space(10.0);
        let title_key = match kind {
            JobKind::AutoFix => "game-error-autofix",
            JobKind::Translate | JobKind::Inject => "game-error-translate",
            JobKind::Launch => "game-error-launch",
            JobKind::Rebuild => "game-error-rebuild",
            JobKind::Scan => "game-error-scan",
            JobKind::ClearCache => "game-error-clear-cache",
            JobKind::Probe => "game-error-probe",
            JobKind::Download => "game-error-download",
            JobKind::AddModel => "game-error-add-model",
            JobKind::Switch => "game-error-switch",
        };
        theme::card()
            .fill(egui::Color32::from_rgb(53, 29, 34))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let message = self.error.as_ref().map(|(message, _)| message.as_str());
                    let source_unsure =
                        message.is_some_and(|message| message.starts_with(flow::PICK_SOURCE));
                    // Why Play refused to pick a program is the useful part,
                    // so it is on the error line itself.
                    let ambiguous = message
                        .filter(|_| kind == JobKind::Launch)
                        .and_then(crate::platform::ambiguous_reason);
                    let headline = if source_unsure {
                        i18n::tr("game-error-source-unsure")
                    } else if let Some(reason) = ambiguous {
                        i18n::tr_args("game-error-launch-reason", &[("reason", reason.into())])
                    } else {
                        i18n::tr(title_key)
                    };
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // These need every game's jobs to be done, not only
                        // this game's.
                        let reason = if matches!(
                            kind,
                            JobKind::ClearCache
                                | JobKind::Probe
                                | JobKind::Download
                                | JobKind::AddModel
                        ) {
                            self.busy_reason()
                        } else {
                            self.game_busy_reason()
                        };
                        if available(ui, reason, egui::Button::new(i18n::tr("game-banner-retry")))
                            .clicked()
                        {
                            self.retry(kind);
                        }
                        if ui.button(i18n::tr("game-banner-details")).clicked() {
                            self.error_details = !self.error_details;
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.add(
                                egui::Label::new(egui::RichText::new(headline).color(ERROR)).wrap(),
                            );
                        });
                    });
                });
                if self.error_details {
                    if let Some((message, _)) = &self.error {
                        ui.label(mono(message));
                    }
                }
            });
    }
}

impl App {
    pub(super) fn open_editor(
        &mut self,
        ctx: &egui::Context,
        entry: &Entry,
        source: &str,
        target: &str,
    ) {
        let key = PairKey::new(entry.path.clone(), source, target);
        let undo = self.editor_undo.remove(&key).unwrap_or_default();
        let mut editor = super::editor::Editor::start(
            ctx,
            entry,
            source.into(),
            target.into(),
            self.cfg_form(),
            self.scan
                .as_ref()
                .filter(|scan| self.scan_matches(scan, entry))
                .and_then(|scan| scan.positions.clone()),
            undo,
        );
        editor.coordinate_auto_fix(self.auto_fix_access.clone());
        self.editor = Some(editor);
    }

    /// The end-of-Translate report on the lines still untranslated.
    pub(super) fn untranslated_card(
        &mut self,
        ui: &mut egui::Ui,
        entry: &Entry,
        left: &[String],
        source: Option<&str>,
        target: &str,
    ) {
        ui.add_space(10.0);
        theme::card()
            .stroke(egui::Stroke::new(1.0_f32, WARN.gamma_multiply(0.5)))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.colored_label(
                    WARN,
                    egui::RichText::new(i18n::tr_args(
                        "game-untranslated-heading",
                        &[
                            ("count", left.len().into()),
                            ("formatted", format_count(left.len()).into()),
                        ],
                    ))
                    .strong(),
                );
                for line in left.iter().take(3) {
                    ui.add(egui::Label::new(mono(line)).truncate());
                }
                if left.len() > 3 {
                    let more = left.len() - 3;
                    ui.label(dim(&i18n::tr_args(
                        "game-untranslated-more",
                        &[
                            ("count", more.into()),
                            ("formatted", format_count(more).into()),
                        ],
                    )));
                }
                ui.horizontal(|ui| {
                    if ui
                        .button(i18n::tr("game-untranslated-translator-settings"))
                        .clicked()
                    {
                        self.tab = Tab::Translator;
                    }
                    let reason = source
                        .is_none()
                        .then(|| tr_static("game-more-choose-source"))
                        .or_else(|| {
                            self.editor
                                .is_some()
                                .then(|| tr_static("game-untranslated-editor-open"))
                        });
                    if available(
                        ui,
                        reason,
                        egui::Button::new(i18n::tr("game-untranslated-open-editor")),
                    )
                    .clicked()
                    {
                        if let Some(source) = source {
                            self.open_editor(ui.ctx(), entry, source, target);
                        }
                    }
                });
            });
    }
}

fn localize_paused_stage(stage: &str) -> String {
    if let Some(rest) = stage.strip_prefix("Paused: ") {
        if let Some((model, tail)) = rest.split_once(" could not translate (") {
            if let Some(error) = tail
                .strip_suffix("). Choose another model in Translator to continue, or press Stop.")
            {
                return i18n::tr_args(
                    "game-progress-paused-switch",
                    &[("model", model.into()), ("error", error.into())],
                );
            }
        }
    }
    stage.to_owned()
}
