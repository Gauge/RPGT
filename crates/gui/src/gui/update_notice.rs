//! Non-modal update notice card anchored above the status bar in the bottom-right corner.

use super::i18n;
use super::theme::{self, ACCENT, BORDER, INK, MUTED, SURFACE};
use rpgt_core::config::{self, Settings};
use rpgt_core::update::{
    self, AvailableUpdate, DownloadProgress, StageOutcome, UpdateEndpoints, DOWNLOAD_PAGE_URL,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

const CARD_WIDTH: f32 = 258.0;
const ACCENT_FG: egui::Color32 = egui::Color32::from_rgb(6, 35, 31);
const BAR_TRACK: egui::Color32 = egui::Color32::from_rgb(38, 44, 51);

/// Visual state of the update notice card (the 5 states in the approved mockup).
#[derive(Clone, Debug)]
pub(super) enum UpdateNotice {
    Hidden,
    /// State 1: newer release found and this install can self-update.
    Available(AvailableUpdate),
    /// State 2: downloading and verifying the release archive.
    Downloading {
        update: AvailableUpdate,
        received: u64,
        total: Option<u64>,
        cancel: Arc<AtomicBool>,
    },
    /// State 3 (and State 4 when busy): staged and ready to install.
    Ready {
        update: AvailableUpdate,
        staged_dir: PathBuf,
    },
    /// State 5: non-writable folder, dev build, missing asset, or download/checksum/apply failure.
    CantSelfUpdate {
        version: String,
        html_url: String,
    },
}

enum UpdateEvent {
    CheckDone(anyhow::Result<Option<AvailableUpdate>>),
    Progress(DownloadProgress),
    StageDone {
        update: AvailableUpdate,
        result: anyhow::Result<StageOutcome>,
    },
}

#[cfg(test)]
type TestChecker = Arc<dyn Fn() -> anyhow::Result<Option<AvailableUpdate>> + Send + Sync>;

pub(super) struct UpdateController {
    pub(super) state: UpdateNotice,
    endpoints: UpdateEndpoints,
    tx: Sender<UpdateEvent>,
    rx: Receiver<UpdateEvent>,
    cleaned_backup: bool,
    #[cfg(test)]
    test_checker: Option<TestChecker>,
}

impl Default for UpdateController {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            state: UpdateNotice::Hidden,
            endpoints: UpdateEndpoints::production(),
            tx,
            rx,
            cleaned_backup: false,
            #[cfg(test)]
            test_checker: None,
        }
    }
}

impl UpdateController {
    #[cfg(test)]
    pub(super) fn set_test_checker(
        &mut self,
        checker: impl Fn() -> anyhow::Result<Option<AvailableUpdate>> + Send + Sync + 'static,
    ) {
        self.test_checker = Some(Arc::new(checker));
    }

    /// Start the one-shot background update check at GUI start-up.
    /// If `check_for_updates` is false, makes zero network requests.
    pub(super) fn start_check(&mut self, cfg: &Settings, ctx: &egui::Context) {
        if let Some(failed) = update::take_failed(&config::app_dir()) {
            self.state = UpdateNotice::CantSelfUpdate {
                version: failed.target_version,
                html_url: failed
                    .html_url
                    .unwrap_or_else(|| DOWNLOAD_PAGE_URL.to_owned()),
            };
            return;
        }
        if !update::check_for_updates_enabled(cfg) {
            return;
        }
        let endpoints = self.endpoints.clone();
        #[cfg(test)]
        let test_checker = self.test_checker.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        let current = update::current_version().to_owned();
        let exe_path = std::env::current_exe().unwrap_or_default();
        std::thread::Builder::new()
            .name("update-check".into())
            .spawn(move || {
                #[cfg(test)]
                let result = if let Some(checker) = test_checker {
                    checker()
                } else {
                    update::check_latest_with_endpoints(&current, &exe_path, &endpoints)
                };
                #[cfg(not(test))]
                let result = update::check_latest_with_endpoints(&current, &exe_path, &endpoints);
                let _ = tx.send(UpdateEvent::CheckDone(result));
                ctx.request_repaint();
            })
            .ok();
    }

    /// Write `started.json`, clean up `.rpgt-update-backup/` and manifest-listed
    /// `.old` siblings, and prune old `updates/<v>/` downloads once the new
    /// version has rendered its first frame.
    pub(super) fn cleanup_after_first_frame(&mut self) {
        if self.cleaned_backup {
            return;
        }
        self.cleaned_backup = true;
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent().map(PathBuf::from) {
                let app_dir = config::app_dir();
                let ver = update::current_version().to_owned();
                std::thread::Builder::new()
                    .name("update-cleanup".into())
                    .spawn(move || update::record_successful_start(&app_dir, &dir, &ver))
                    .ok();
            }
        }
    }

    /// Cancel any active download when the window closes.
    pub(super) fn cancel_on_exit(&self) {
        if let UpdateNotice::Downloading { cancel, .. } = &self.state {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Drain background events from the check/download threads.
    pub(super) fn poll(&mut self, log: &mut impl FnMut(&str)) {
        while let Ok(event) = self.rx.try_recv() {
            match event {
                UpdateEvent::CheckDone(Ok(Some(release))) => {
                    if release.can_self_update {
                        self.state = UpdateNotice::Available(release);
                    } else {
                        self.state = UpdateNotice::CantSelfUpdate {
                            version: release.version,
                            html_url: release.html_url,
                        };
                    }
                }
                UpdateEvent::CheckDone(Ok(None)) => {}
                UpdateEvent::CheckDone(Err(err)) => {
                    log(&format!("Update check skipped: {err:#}"));
                }
                UpdateEvent::Progress(p) => {
                    if let UpdateNotice::Downloading {
                        received, total, ..
                    } = &mut self.state
                    {
                        *received = p.received;
                        if p.total.is_some() {
                            *total = p.total;
                        }
                    }
                }
                UpdateEvent::StageDone { update, result } => match result {
                    Ok(StageOutcome::Ready(staged_dir)) => {
                        self.state = UpdateNotice::Ready { update, staged_dir };
                    }
                    Ok(StageOutcome::Cancelled) => {
                        self.state = UpdateNotice::Hidden;
                    }
                    Err(err) => {
                        log(&format!("Update download failed: {err:#}"));
                        self.state = UpdateNotice::CantSelfUpdate {
                            version: update.version,
                            html_url: update.html_url,
                        };
                    }
                },
            }
        }
    }

    fn start_download(&mut self, release: AvailableUpdate, ctx: &egui::Context) {
        let cancel = Arc::new(AtomicBool::new(false));
        let total = release.archive.as_ref().and_then(|a| a.size);
        self.state = UpdateNotice::Downloading {
            update: release.clone(),
            received: 0,
            total,
            cancel: Arc::clone(&cancel),
        };
        let endpoints = self.endpoints.clone();
        let app_dir = config::app_dir();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("update-download".into())
            .spawn(move || {
                let progress_tx = tx.clone();
                let progress_ctx = ctx.clone();
                let result =
                    update::download_and_stage(&app_dir, &release, &endpoints, &cancel, |p| {
                        let _ = progress_tx.send(UpdateEvent::Progress(p));
                        progress_ctx.request_repaint();
                    });
                let _ = tx.send(UpdateEvent::StageDone {
                    update: release,
                    result,
                });
                ctx.request_repaint();
            })
            .ok();
    }

    /// Render the bottom-right update notice card above the status bar.
    /// Never modal and never steals focus.
    pub(super) fn draw(
        &mut self,
        ctx: &egui::Context,
        body: egui::Rect,
        busy: bool,
        open_url: &mut impl FnMut(&str),
        log: &mut impl FnMut(&str),
    ) {
        if matches!(self.state, UpdateNotice::Hidden) {
            return;
        }
        if matches!(self.state, UpdateNotice::Downloading { .. }) {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }

        let bottom_offset = -(ctx.screen_rect().bottom() - body.bottom() + 8.0);
        let mut next_action = Action::None;

        egui::Area::new(egui::Id::new("update_notice"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-10.0, bottom_offset))
            .interactable(true)
            .show(ctx, |ui| {
                let frame = egui::Frame::new()
                    .fill(SURFACE)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER))
                    .corner_radius(7)
                    .inner_margin(egui::Margin {
                        left: 11,
                        right: 10,
                        top: 9,
                        bottom: 9,
                    })
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 4],
                        blur: 14,
                        spread: 0,
                        color: egui::Color32::from_black_alpha(90),
                    });

                frame.show(ui, |ui| {
                    ui.set_width(CARD_WIDTH - 21.0);
                    ui.spacing_mut().item_spacing = egui::vec2(6.0, 2.0);
                    ui.spacing_mut().button_padding = egui::vec2(9.0, 3.0);
                    ui.spacing_mut().interact_size = egui::vec2(0.0, 24.0);

                    match &self.state {
                        UpdateNotice::Hidden => {}
                        UpdateNotice::Available(release) => {
                            let title = i18n::tr_args(
                                "update-available-title",
                                &[("version", release.version.as_str().into())],
                            );
                            let sub = i18n::tr_args(
                                "update-available-subtitle",
                                &[("current", update::current_version().into())],
                            );
                            if header_row(ui, &title, &sub) {
                                next_action = Action::Dismiss;
                            }
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if primary_button(ui, &i18n::tr("update-action-install"), None)
                                    .clicked()
                                {
                                    next_action = Action::Install(release.clone());
                                }
                                if secondary_button(ui, &i18n::tr("update-action-later")).clicked()
                                {
                                    next_action = Action::Dismiss;
                                }
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let link = ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(i18n::tr(
                                                    "update-action-whats-new",
                                                ))
                                                .size(11.5)
                                                .color(ACCENT),
                                            )
                                            .sense(egui::Sense::click()),
                                        );
                                        if link.hovered() {
                                            ui.ctx()
                                                .set_cursor_icon(egui::CursorIcon::PointingHand);
                                        }
                                        if link.clicked() {
                                            next_action = Action::OpenUrl(release.html_url.clone());
                                        }
                                    },
                                );
                            });
                        }
                        UpdateNotice::Downloading {
                            update: release,
                            received,
                            total,
                            cancel,
                        } => {
                            let title = i18n::tr_args(
                                "update-downloading-title",
                                &[("version", release.version.as_str().into())],
                            );
                            let recv_mb = (*received as f64 / 1_000_000.0).round() as u64;
                            let sub = match total {
                                Some(t) if *t > 0 => {
                                    let total_mb =
                                        ((*t as f64 / 1_000_000.0).round() as u64).max(1);
                                    i18n::tr_args(
                                        "update-downloading-progress",
                                        &[("received", recv_mb.into()), ("total", total_mb.into())],
                                    )
                                }
                                _ => i18n::tr_args(
                                    "update-downloading-progress-unknown",
                                    &[("received", recv_mb.into())],
                                ),
                            };
                            if header_row(ui, &title, &sub) {
                                cancel.store(true, Ordering::Relaxed);
                                next_action = Action::Dismiss;
                            }
                            ui.add_space(6.0);
                            let frac = match total {
                                Some(t) if *t > 0 => (*received as f32 / *t as f32).clamp(0.0, 1.0),
                                _ => 0.0,
                            };
                            progress_bar(ui, frac);
                        }
                        UpdateNotice::Ready {
                            update: release,
                            staged_dir,
                        } => {
                            let title = i18n::tr_args(
                                "update-ready-title",
                                &[("version", release.version.as_str().into())],
                            );
                            let sub = if busy {
                                i18n::tr("update-ready-subtitle-busy")
                            } else {
                                i18n::tr("update-ready-subtitle")
                            };
                            if header_row(ui, &title, &sub) {
                                next_action = Action::Dismiss;
                            }
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                let busy_reason = busy.then(|| i18n::tr("update-busy-tooltip"));
                                let restart_btn = primary_button(
                                    ui,
                                    &i18n::tr("update-action-restart-now"),
                                    busy_reason.as_deref(),
                                );
                                if !busy && restart_btn.clicked() {
                                    next_action =
                                        Action::RestartNow(release.clone(), staged_dir.clone());
                                }
                                if secondary_button(ui, &i18n::tr("update-action-on-next-start"))
                                    .clicked()
                                {
                                    next_action =
                                        Action::OnNextStart(release.clone(), staged_dir.clone());
                                }
                            });
                        }
                        UpdateNotice::CantSelfUpdate { version, html_url } => {
                            let title = i18n::tr_args(
                                "update-available-title",
                                &[("version", version.as_str().into())],
                            );
                            let sub = i18n::tr("update-cant-self-update-subtitle");
                            if header_row(ui, &title, &sub) {
                                next_action = Action::Dismiss;
                            }
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if primary_button(
                                    ui,
                                    &i18n::tr("update-action-open-download-page"),
                                    None,
                                )
                                .clicked()
                                {
                                    next_action = Action::OpenUrl(DOWNLOAD_PAGE_URL.to_owned());
                                }
                                if secondary_button(ui, &i18n::tr("update-action-later")).clicked()
                                {
                                    next_action = Action::Dismiss;
                                }
                                let _ = html_url;
                            });
                        }
                    }
                });
            });

        match next_action {
            Action::None => {}
            Action::Dismiss => {
                self.state = UpdateNotice::Hidden;
            }
            Action::OpenUrl(url) => {
                open_url(&url);
            }
            Action::Install(release) => {
                self.start_download(release, ctx);
            }
            Action::OnNextStart(release, staged_dir) => {
                match update::make_pending_update(
                    &release.version,
                    staged_dir,
                    Some(release.html_url.clone()),
                )
                .and_then(|p| update::write_pending(&config::app_dir(), &p))
                {
                    Ok(()) => {
                        self.state = UpdateNotice::Hidden;
                    }
                    Err(err) => {
                        log(&format!(
                            "Could not schedule update for next start: {err:#}"
                        ));
                        self.state = UpdateNotice::CantSelfUpdate {
                            version: release.version,
                            html_url: release.html_url,
                        };
                    }
                }
            }
            Action::RestartNow(release, staged_dir) => {
                match update::make_pending_update(
                    &release.version,
                    staged_dir,
                    Some(release.html_url.clone()),
                )
                .and_then(|p| update::spawn_apply_step(&config::app_dir(), &p))
                {
                    Ok(()) => {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    Err(err) => {
                        log(&format!("Could not start update installer: {err:#}"));
                        self.state = UpdateNotice::CantSelfUpdate {
                            version: release.version,
                            html_url: release.html_url,
                        };
                    }
                }
            }
        }
    }
}

enum Action {
    None,
    Dismiss,
    OpenUrl(String),
    Install(AvailableUpdate),
    OnNextStart(AvailableUpdate, PathBuf),
    RestartNow(AvailableUpdate, PathBuf),
}

fn header_row(ui: &mut egui::Ui, title: &str, subtitle: &str) -> bool {
    let mut dismissed = false;
    ui.horizontal_top(|ui| {
        let text_width = (ui.available_width() - 20.0).max(120.0);
        ui.vertical(|ui| {
            ui.set_max_width(text_width);
            ui.add(
                egui::Label::new(egui::RichText::new(title).size(12.5).color(INK).strong()).wrap(),
            );
            ui.add(egui::Label::new(egui::RichText::new(subtitle).size(11.5).color(MUTED)).wrap());
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            let x = ui.add(
                egui::Button::new(egui::RichText::new("✕").size(13.0).color(MUTED))
                    .frame(false)
                    .min_size(egui::vec2(16.0, 16.0)),
            );
            if x.clicked() {
                dismissed = true;
            }
        });
    });
    dismissed
}

fn primary_button(ui: &mut egui::Ui, label: &str, disabled_reason: Option<&str>) -> egui::Response {
    let enabled = disabled_reason.is_none();
    let fill = if enabled {
        ACCENT
    } else {
        ACCENT.gamma_multiply(0.45)
    };
    let text_color = if enabled {
        ACCENT_FG
    } else {
        ACCENT_FG.gamma_multiply(0.65)
    };
    let button = egui::Button::new(
        egui::RichText::new(label)
            .size(12.0)
            .color(text_color)
            .strong(),
    )
    .fill(fill)
    .stroke(egui::Stroke::new(1.0_f32, fill))
    .corner_radius(5);
    super::widgets::available(ui, disabled_reason, button)
}

fn secondary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let button = egui::Button::new(egui::RichText::new(label).size(12.0).color(INK))
        .fill(egui::Color32::TRANSPARENT)
        .stroke(egui::Stroke::new(1.0_f32, theme::BORDER))
        .corner_radius(5);
    ui.add(button)
}

fn progress_bar(ui: &mut egui::Ui, fraction: f32) {
    let (rect, _) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 5.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 3.0, BAR_TRACK);
    if fraction > 0.0 {
        let mut fill = rect;
        fill.max.x = rect.min.x + rect.width() * fraction.clamp(0.0, 1.0);
        ui.painter().rect_filled(fill, 3.0, ACCENT);
    }
}
