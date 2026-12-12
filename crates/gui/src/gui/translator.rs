//! Translator tab UI for Self Host, Local, and External model selection.
//!
//! Owns `TranslatorPage`, `SourceTab`, and `DownloadRequest`, rendering model
//! catalogue rows, ratings, speed estimates, downloads, and connection setup.
//! Docs: `docs/local-hosting.md`, `docs/model-catalogue.md`, `docs/connections.md`.

use super::theme::{self, ACCENT, ERROR, WARN};
use super::*;
use crate::config::{Translator, TRANSLATOR_KEY};
pub(super) use crate::connections::Service as LocalService;
use crate::connections::{self, Connection, Privacy, PORTS};
use crate::provider::ThinkingSupport;
use crate::runtime::speed::{self, History, Resources};
use crate::runtime::{
    self, CatalogueEntry, DownloadStore, Fit, Hardware, LanguagePair, ManagedSession, ModelState,
    PairMeasurement, PairRating,
};
use egui::{Align, Color32, Layout, RichText};
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum SourceTab {
    #[default]
    SelfHost,
    Local,
    External,
}

#[derive(Clone, Copy)]
pub(super) struct DownloadRequest {
    pub model: &'static CatalogueEntry,
    pub finish_setup: bool,
}

type TestKey = (String, String, LanguagePair);

impl TranslatorPage {
    pub(super) fn pair_result(
        &self,
        service_or_profile: &str,
        model: &str,
        pair: &LanguagePair,
    ) -> Option<&PairMeasurement> {
        self.pair_tests.get(&(
            service_or_profile.to_owned(),
            model.to_owned(),
            pair.clone(),
        ))
    }
}

#[derive(Default)]
pub(super) struct TranslatorPage {
    pub tab: SourceTab,
    pub hardware: Option<Arc<Hardware>>,
    pub local: Option<Vec<LocalService>>,
    pub session: Arc<ManagedSession>,
    pub download: Option<&'static CatalogueEntry>,
    /// The model the last download failed for: what Retry downloads.
    pub failed_download: Option<&'static CatalogueEntry>,
    pub last_speed: Option<usize>,
    pub tested: bool,
    pair_source: Option<String>,
    speed_data: Option<(Instant, Resources, anyhow::Result<History>)>,
    pair_target: Option<String>,
    pair_tests: std::collections::HashMap<TestKey, PairMeasurement>,
    latest_pair_tests: std::collections::HashMap<(String, LanguagePair), String>,
    pub(super) pending_pair: Option<Receiver<(TestKey, PairMeasurement)>>,
    pub(super) own: super::own_models::OwnModels,
    pub connecting: bool,
    pub draft_name: String,
    pub draft_price: String,
    draft_connection: Option<Connection>,
    pub scan: Option<Ctl>,
    pub scan_results: Option<Vec<LocalService>>,
    pub scan_error: Option<String>,
    pub online_connections: std::collections::HashSet<String>,
    pub connection_models: std::collections::HashMap<String, Vec<String>>,
    connection_models_fetched: std::collections::HashSet<String>,
    /// A model drawn as downloaded, for screenshots and GUI tests.
    #[cfg(debug_assertions)]
    pub preview_downloaded: Option<&'static str>,
}

impl App {
    pub(super) fn discover_translators(&self, ctx: &egui::Context) {
        let ctx = ctx.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Hardware(Arc::new(Hardware::detect())));
            ctx.request_repaint();
        });
        self.check_local();
    }

    pub(super) fn check_local(&self) {
        let tx = self.tx.clone();
        // After a click, or while waiting on first-run discovery, the page
        // requests periodic repaints until this result arrives.
        std::thread::spawn(move || {
            let _ = tx.send(Msg::Local(connections::local_services()));
        });
    }

    pub(super) fn managed_entry(&self) -> anyhow::Result<Option<&'static CatalogueEntry>> {
        match config::translator(&self.cfg)? {
            Translator::Managed(id) => runtime::catalogue_model(id).map(Some),
            Translator::Endpoint => Ok(None),
        }
    }

    pub(super) fn model_state(&self, model: &CatalogueEntry) -> anyhow::Result<ModelState> {
        #[cfg(debug_assertions)]
        if self.translator.preview_downloaded == Some(&model.id) {
            return Ok(ModelState::Downloaded);
        }
        DownloadStore::new(config::app_dir()).model_state(model)
    }

    pub(super) fn model_pending(&self) -> anyhow::Result<Option<&'static CatalogueEntry>> {
        self.managed_entry()?
            .map(|entry| Ok((self.model_state(entry)? != ModelState::Downloaded).then_some(entry)))
            .transpose()
            .map(Option::flatten)
    }

    pub(super) fn managed_fit_issue(&self) -> Option<String> {
        let entry = self.managed_entry().ok().flatten()?;
        let hardware = self.translator.hardware.as_ref()?;
        self.model_fit_reason(entry, hardware)
    }

    /// Why the selected Self Host model cannot translate `source` into
    /// `target`, naming the pairs it does. `None` for an unknown source.
    pub(super) fn managed_pair_issue(&self, source: &str, target: &str) -> Option<String> {
        if source.trim().is_empty() {
            return None;
        }
        let entry = self.managed_entry().ok().flatten()?;
        let profile = runtime::prompt_profile(&entry.prompt_profile).ok()?;
        if profile.supports(source, target) {
            return None;
        }
        let from = llm::detect_display_name(source);
        let to = llm::detect_display_name(target);
        if profile.directions.is_empty() {
            Some(i18n::tr_args(
                "translator-pair-refusal-generic",
                &[("source", from.into()), ("target", to.into())],
            ))
        } else {
            Some(i18n::tr_args(
                "translator-pair-refusal-only",
                &[
                    ("pairs", profile.pairs_label().into()),
                    ("source", from.into()),
                    ("target", to.into()),
                ],
            ))
        }
    }

    /// The pair the Translator page's picker shows.
    pub(super) fn picker_pair(&self) -> (String, String) {
        (
            self.translator
                .pair_source
                .clone()
                .unwrap_or_else(|| default_pair_source(&self.entries, &self.source)),
            self.translator
                .pair_target
                .clone()
                .unwrap_or_else(|| self.target.clone()),
        )
    }

    pub(super) fn model_fit_reason(
        &self,
        model: &CatalogueEntry,
        hardware: &Hardware,
    ) -> Option<String> {
        let cpu_only = self.cpu_only();
        let fit = model.match_hardware(hardware, cpu_only);
        (fit.fit == Fit::WontFit).then(|| {
            let fits_on_gpu = cpu_only && {
                let mut automatic = hardware.clone();
                automatic.gpu_preference = None;
                can_download(model, &automatic, false)
            };
            let key = if fits_on_gpu {
                "translator-fit-wont-fit-try-gpu"
            } else {
                "translator-fit-wont-fit-smaller"
            };
            i18n::tr_args(key, &[("reason", fit.reason.as_str().into())])
        })
    }

    pub(super) fn cpu_only(&self) -> bool {
        runtime::cpu_only(&self.cfg)
    }

    pub(super) fn reset_managed_session(&mut self) {
        self.update_auto_fix_config(true);
        self.translator.last_speed = None;
        self.translator.speed_data = None;
        self.translator.tested = false;
        self.model_selection_revision
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.switch_running_jobs();
        self.stop_managed_server();
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "Server cleanup waits for the translator turn on a worker"
    )]
    fn stop_managed_server(&self) {
        use std::sync::atomic::Ordering;
        let wanted = match config::translator(&self.cfg) {
            Ok(Translator::Managed(id)) => Some(id.to_owned()),
            _ => None,
        };
        let revision = self.model_selection_revision.clone();
        let requested = revision.load(Ordering::Relaxed);
        let session = self.translator.session.clone();
        let guests = self.translate_guests.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let Some(_turn) =
                guests.lock_turn_cancellable(|| revision.load(Ordering::Relaxed) != requested)
            else {
                return;
            };
            let Some(active) = session.active_model_id() else {
                return;
            };
            if wanted.as_deref() != Some(active) {
                if let Err(error) = session.stop() {
                    let line = format!("Could not stop managed translator: {error:#}");
                    crate::activity::problem(None, crate::activity::Severity::Error, &line, "");
                    let _ = tx.send(Msg::Line(line));
                }
            }
        });
    }

    /// Hand the newly selected model to every running Translate. Auto fix
    /// reads the selection when its next batch starts.
    fn switch_running_jobs(&mut self) {
        let cfg = self.cfg_form();
        let name = self.translator_name();
        let mut switching = self
            .auto_fix
            .as_ref()
            .and_then(jobs::AutoFixLoop::snapshot)
            .is_some_and(|s| s.running);
        for job in self.game_jobs.values() {
            match job.kind {
                JobKind::Translate => {
                    job.ctl.request_switch(cfg.clone(), name.clone());
                    switching = true;
                }
                JobKind::AutoFix => switching = true,
                _ => {}
            }
        }
        if switching {
            self.push_log(&format!(
                "Switching to {name} once the lines being translated finish"
            ));
        }
    }

    /// After the last Translate or Auto fix ends, stop a Self Host server the
    /// selection no longer uses (a switch to a connection, or one asked for
    /// after the last batch).
    pub(super) fn release_unused_server(&mut self) {
        if self
            .auto_fix
            .as_ref()
            .and_then(jobs::AutoFixLoop::snapshot)
            .is_some_and(|s| s.running)
            || self
                .game_jobs
                .values()
                .any(|job| matches!(job.kind, JobKind::Translate | JobKind::AutoFix))
        {
            return;
        }
        let wanted = match config::translator(&self.cfg) {
            Ok(Translator::Managed(id)) => Some(id.to_owned()),
            _ => None,
        };
        let Some(active) = self.translator.session.active_model_id() else {
            return;
        };
        if wanted.as_deref() != Some(active) {
            self.stop_managed_server();
        }
    }

    pub(super) fn select_managed(&mut self, model: &'static CatalogueEntry) -> bool {
        let selection = Translator::Managed(&model.id).setting();
        let changed = config::translator(&self.cfg)
            .map(Translator::setting)
            .ok()
            .as_ref()
            != Some(&selection);
        if self.set_setting(TRANSLATOR_KEY, selection) {
            if changed {
                self.reset_managed_session();
            }
            true
        } else {
            false
        }
    }

    pub(super) fn apply_connection(&mut self, changes: Map<String, Value>) {
        self.cfg.remove("api_key");
        self.cfg.remove("connection_key_warning");
        self.cfg.extend(changes);
        self.settings_error = None;
        self.reset_managed_session();
        self.translator.tested = config::active_connection(&self.cfg)
            .ok()
            .flatten()
            .is_some_and(|profile| self.translator.online_connections.contains(&profile.id));
        self.load_model_choices();
        self.refresh_models();
    }

    pub(super) fn text_leaves_machine(&self) -> Option<Privacy> {
        let address = self.cfg.connection.api_url.as_deref().unwrap_or("");
        if address.is_empty() || !matches!(config::translator(&self.cfg), Ok(Translator::Endpoint))
        {
            return None;
        }
        let privacy = Privacy::for_address(address);
        (privacy != Privacy::ThisMachine).then_some(privacy)
    }

    pub(super) fn download_model(&mut self, model: &'static CatalogueEntry) {
        self.request_model_download(DownloadRequest {
            model,
            finish_setup: false,
        });
    }

    pub(super) fn request_model_download(&mut self, request: DownloadRequest) {
        let model = request.model;
        let Some(hardware) = self.translator.hardware.clone() else {
            return;
        };
        let cpu_only = self.cpu_only();
        if !can_download(model, &hardware, cpu_only) {
            return;
        }
        // Licence conditions are accepted before selecting a setup model or
        // fetching its file.
        if !config::licence_accepted(&self.cfg, &model.licence) {
            self.licence_prompt = Some(request);
            return;
        }
        if self.busy() || (request.finish_setup && !self.select_managed(model)) {
            return;
        }
        self.translator.download = Some(model);
        self.spawn(JobKind::Download, move |_tx, ctl, log| {
            ctl.stage(&i18n::tr("translator-download-stage"));
            log(&format!("Downloading {}", model.display_name));
            DownloadStore::new(config::app_dir())
                .download_model(model, &hardware, cpu_only, |progress| {
                    download_progress(&ctl, progress)
                })
                .map_err(|error| format!("{error:#}"))?;
            Ok(format!("Verified {}", model.display_name))
        });
        if request.finish_setup {
            self.tab = Tab::Translator;
            self.advance(first_run::Step::Translator);
        }
    }

    pub(super) fn translator_location(&self) -> (SourceTab, String) {
        if let Ok(Some(model)) = self.managed_entry() {
            if let Some(device) = self.active_translation_device() {
                return (
                    SourceTab::SelfHost,
                    i18n::tr_args(
                        "translator-hardware-translating-on",
                        &[("device", device.to_string().into())],
                    ),
                );
            }
            let location = self.translator.hardware.as_ref().map_or_else(
                || i18n::tr("translator-location-this-pc"),
                |hardware| model.device_label(hardware, self.cpu_only()),
            );
            return (SourceTab::SelfHost, location);
        }
        let url = self.cfg.connection.api_url.as_deref().unwrap_or("");
        if url.is_empty() {
            (SourceTab::External, String::new())
        } else if Privacy::for_address(url) != Privacy::ThisMachine {
            (SourceTab::External, provider::normalize_base(url))
        } else {
            (SourceTab::Local, provider::normalize_base(url))
        }
    }

    pub(super) fn active_translation_device(&self) -> Option<crate::activity::TranslatorDevice> {
        self.game_jobs
            .values()
            .any(|job| job.kind == JobKind::Translate)
            .then(|| self.translator.session.active_device())
            .flatten()
    }

    pub(super) fn set_detected_hardware(&mut self, hardware: Arc<Hardware>) {
        let hardware = hardware.as_ref().clone().with_preference(&self.cfg);
        hardware.report_missing_preference();
        let hardware = Arc::new(hardware);
        self.translator.hardware = Some(hardware.clone());
        self.update_auto_fix_hardware(hardware);
        // Windows reports GPU driver status once detection finishes; the
        // check has run only in a real session (never in tests).
        if cfg!(target_os = "windows") && self.system.checked.is_some() {
            self.run_system_check();
        }
    }

    pub(super) fn translator_summary(&self) -> String {
        let (source, place) = self.translator_location();
        let name = self.translator_name();
        let speed = self.translator.last_speed.map(format_count);
        match (!place.is_empty(), speed) {
            (true, Some(speed)) => i18n::tr_args(
                "translator-summary-place-speed",
                &[
                    ("name", name.into()),
                    ("source", source.label().into()),
                    ("place", place.into()),
                    ("speed", speed.into()),
                ],
            ),
            (true, None) => i18n::tr_args(
                "translator-summary-place",
                &[
                    ("name", name.into()),
                    ("source", source.label().into()),
                    ("place", place.into()),
                ],
            ),
            (false, Some(speed)) => i18n::tr_args(
                "translator-summary-speed",
                &[("name", name.into()), ("speed", speed.into())],
            ),
            (false, None) => name,
        }
    }

    pub(super) fn test_active(&mut self) {
        let model = match self.managed_entry() {
            Ok(Some(model)) => model,
            Ok(None) => {
                self.probe();
                return;
            }
            Err(error) => {
                self.settings_error = Some(format!("{error:#}"));
                return;
            }
        };
        let Some(hardware) = self.translator.hardware.clone() else {
            return;
        };
        let session = self.translator.session.clone();
        let cpu_only = self.cpu_only();
        self.spawn(JobKind::Probe, move |tx, ctl, _log| {
            let active = session
                .ensure(
                    &config::app_dir(),
                    &model.id,
                    &hardware,
                    cpu_only,
                    |progress| download_progress(&ctl, progress),
                )
                .map_err(|error| format!("{error:#}"))?;
            active
                .health(Duration::from_secs(2))
                .map_err(|error| format!("{error:#}"))?;
            let _ = tx.send(Msg::EndpointReady);
            Ok(format!("{} is ready", model.display_name))
        });
    }

    pub(super) fn translator_tab(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing.y = 9.0;
        if let Some(result) = self.translator.pending_pair.as_ref() {
            match result.try_recv() {
                Ok((key, measurement)) => {
                    self.translator
                        .latest_pair_tests
                        .insert((key.0.clone(), key.2.clone()), key.1.clone());
                    self.translator.pair_tests.insert(key, measurement);
                    self.translator.pending_pair = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.translator.pending_pair = None;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        ui.heading(i18n::tr("translator-heading"));
        self.in_use_strip(ui);
        ui.horizontal(|ui| {
            for tab in [SourceTab::SelfHost, SourceTab::Local, SourceTab::External] {
                let label = match tab {
                    SourceTab::SelfHost => {
                        let store = DownloadStore::new(config::app_dir());
                        let catalogue = runtime::catalogue_models()
                            .map_or(0, |models| models.filter(|m| store.offered(m)).count());
                        match self.translator.own.models().as_ref().map_or(0, Vec::len) {
                            0 => i18n::tr_args(
                                "translator-tab-self-host",
                                &[("catalogue", format_count(catalogue).into())],
                            ),
                            own => i18n::tr_args(
                                "translator-tab-self-host-own",
                                &[
                                    ("catalogue", format_count(catalogue).into()),
                                    ("own", format_count(own).into()),
                                ],
                            ),
                        }
                    }
                    SourceTab::Local => i18n::tr_args(
                        "translator-tab-local",
                        &[(
                            "count",
                            format_count(self.translator.local.as_ref().map_or(0, Vec::len)).into(),
                        )],
                    ),
                    SourceTab::External => i18n::tr_args(
                        "translator-tab-external",
                        &[(
                            "count",
                            format_count(
                                self.external_connections()
                                    .map_or(0, |profiles| profiles.len()),
                            )
                            .into(),
                        )],
                    ),
                };
                tab_button(ui, tab, label, &mut self.translator.tab);
            }
        });
        ui.separator();
        match self.translator.tab {
            SourceTab::SelfHost => self.self_host(ui),
            SourceTab::Local => self.local_tab(ui),
            SourceTab::External => self.external_tab(ui),
        }
        if let Some(warning) = config::connection_key_warning_kind(&self.cfg) {
            let text = match warning {
                config::KeychainWarning::SessionOnly => {
                    i18n::tr("translator-keychain-session-only")
                }
                config::KeychainWarning::ReadFailed => i18n::tr("translator-keychain-read-failed"),
                config::KeychainWarning::DeferredMigration => {
                    i18n::tr("translator-keychain-deferred-migration")
                }
            };
            ui.colored_label(WARN, text);
        } else if let Some(warning) = config::connection_key_warning(&self.cfg) {
            ui.colored_label(WARN, warning);
        }
        if let Some(error) = &self.settings_error {
            ui.colored_label(ERROR, error);
        }
        if let Some((error, JobKind::Probe | JobKind::Download)) = &self.error {
            ui.colored_label(ERROR, error);
        }
        if self.translator.tab != SourceTab::SelfHost {
            let address = if self.translator.connecting {
                &self.api_url
            } else {
                self.cfg.connection.api_url.as_deref().unwrap_or("")
            };
            if let Some((base, error)) = &self.model_list_error {
                if *base == provider::normalize_base(address) {
                    ui.colored_label(ERROR, error);
                }
            }
        }
    }

    fn in_use_strip(&mut self, ui: &mut egui::Ui) {
        let (source, place) = self.translator_location();
        theme::card().show(ui, |ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), theme::TOUCH),
                Layout::right_to_left(Align::Center),
                |ui| {
                    let status = i18n::tr(if place.is_empty() {
                        "translator-status-setup"
                    } else if self.managed_fit_issue().is_some() {
                        "translator-status-cant-run"
                    } else if self.model_pending().is_ok_and(|model| model.is_some()) {
                        "translator-status-download-needed"
                    } else if self.translator.tested || self.translator.last_speed.is_some() {
                        "translator-status-ready"
                    } else {
                        "translator-status-selected"
                    });
                    let setup = self.translation_setup_reason();
                    let choose_first = place
                        .is_empty()
                        .then(|| i18n::tr("translator-in-use-choose-first"));
                    if available(
                        ui,
                        setup
                            .as_deref()
                            .or(choose_first.as_deref())
                            .or_else(|| self.busy_reason()),
                        egui::Button::new(i18n::tr("translator-common-test")),
                    )
                    .clicked()
                    {
                        self.test_active();
                    }
                    compact_pill(ui, &status, self.status_color());
                    // Draw the actions first so long model names and addresses
                    // can only use the space left over on the strip.
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.colored_label(ACCENT, i18n::tr("translator-in-use-label"));
                        let max_text = ui.available_width() / 3.0;
                        let name = self.translator_name();
                        ui.scope(|ui| {
                            ui.set_max_width(max_text);
                            ui.add(
                                egui::Label::new(RichText::new(&name).strong().color(theme::INK))
                                    .truncate(),
                            )
                            .on_hover_text(name);
                        });
                        if !place.is_empty() {
                            pill(ui, &source.label(), theme::MUTED);
                            ui.scope(|ui| {
                                ui.set_max_width(max_text);
                                ui.add(egui::Label::new(dim(&place)).truncate())
                                    .on_hover_text(&place);
                            });
                        }
                        if let Some(speed) = self.translator.last_speed {
                            ui.add(
                                egui::Label::new(dim(&i18n::tr_args(
                                    "translator-in-use-last-speed",
                                    &[("speed", format_count(speed).into())],
                                )))
                                .truncate(),
                            );
                        }
                    });
                },
            );
            // Inside the same card: the page must still fit the smallest window.
            ui.spacing_mut().item_spacing.y = 4.0;
            let (source, target) = self.picker_pair();
            if let Some(issue) = self.managed_pair_issue(&source, &target) {
                ui.colored_label(WARN, issue);
            }
        });
    }

    fn save_row_thinking(&mut self, profile: Connection, choice: &str) {
        match config::save_connection_thinking(profile, choice) {
            Ok(changes) => {
                self.cfg.extend(changes);
                self.settings_error = None;
            }
            Err(error) => {
                self.settings_error = Some(i18n::tr_args(
                    "translator-error-save-thinking",
                    &[("error", format!("{error:#}").into())],
                ))
            }
        }
    }

    fn effective_thinking<'a>(&'a self, profile: Option<&'a Connection>, in_use: bool) -> &'a str {
        if let Some(level) = profile.and_then(|p| p.thinking.as_deref()) {
            return level;
        }
        if in_use && self.cfg.translation.no_thinking == Some(false) {
            return config::thinking_level(&self.cfg);
        }
        "off"
    }

    fn select_local_model(&mut self, service: &LocalService, model: &str) -> bool {
        let profile = Connection {
            id: config::connection_id("", &service.address, model),
            name: service.name.into(),
            address: service.address.clone(),
            model: model.to_owned(),
            price_per_million: None,
            has_key: false,
            thinking: None,
        };
        match config::save_connection(profile, "") {
            Ok(changes) => {
                self.apply_connection(changes);
                true
            }
            Err(error) => {
                self.settings_error = Some(format!("{error:#}"));
                false
            }
        }
    }

    fn select_external_model(&mut self, mut profile: Connection, model: String) {
        profile.model = model;
        match config::save_connection(profile, "") {
            Ok(changes) => {
                self.apply_connection(changes);
            }
            Err(error) => {
                self.settings_error = Some(format!("{error:#}"));
            }
        }
    }

    fn fetch_connection_models(&mut self, profile: &Connection, ctx: &egui::Context) {
        if !self
            .translator
            .connection_models_fetched
            .insert(profile.id.clone())
        {
            return;
        }
        #[cfg(any(debug_assertions, test))]
        if self.screenshot.is_some() {
            return;
        }
        let profile = profile.clone();
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let key = config::connection_key(&profile).unwrap_or_default();
            if let Ok(models) = provider::list_models(&profile.address, &key) {
                let ids = models.into_iter().map(|m| m.id).collect();
                let _ = tx.send(Msg::ConnectionModels(profile.id, ids));
                ctx.request_repaint();
            }
        });
    }

    fn pair_picker(&mut self, ui: &mut egui::Ui) -> Result<LanguagePair, String> {
        let mut source = self
            .translator
            .pair_source
            .clone()
            .unwrap_or_else(|| default_pair_source(&self.entries, &self.source));
        let mut target = self
            .translator
            .pair_target
            .clone()
            .unwrap_or_else(|| self.target.clone());
        let initial_source = source.clone();
        let initial_target = target.clone();
        ui.label(dim(&i18n::tr("translator-pair-label")));
        language_combo(ui, "translator_pair_source", &mut source);
        ui.label(dim("→"));
        language_combo(ui, "translator_pair_target", &mut target);
        if source != initial_source {
            self.translator.pair_source = Some(source.clone());
        }
        if target != initial_target {
            self.translator.pair_target = Some(target.clone());
        }
        if source.is_empty() {
            return Err(i18n::tr("translator-pair-choose-source"));
        }
        LanguagePair::new(&source, &target).map_err(|error| error.to_string())
    }

    fn self_host(&mut self, ui: &mut egui::Ui) {
        let Some(hardware) = self.translator.hardware.clone() else {
            ui.label(dim(&i18n::tr("translator-hardware-detecting")));
            return;
        };
        self.translation_hardware(ui, "self-host-device");
        let hardware = self.translator.hardware.clone().unwrap_or(hardware);
        let cpu_only = self.cpu_only();
        let pair = ui.horizontal(|ui| self.pair_picker(ui)).inner;
        if let Err(reason) = &pair {
            ui.label(dim(reason));
        }
        // Keep the inventory fast while drawing repeatedly, and refresh it
        // after Translate updates the rolling measurement on the worker thread.
        const SPEED_REFRESH: Duration = Duration::from_secs(3);
        if self
            .translator
            .speed_data
            .as_ref()
            .is_none_or(|(at, _, _)| at.elapsed() >= SPEED_REFRESH)
        {
            self.translator.speed_data = Some((
                Instant::now(),
                Resources::detect(&hardware),
                History::load(&config::app_dir()),
            ));
        }
        ui.ctx().request_repaint_after(SPEED_REFRESH);
        let (_, resources, history) = self
            .translator
            .speed_data
            .as_ref()
            .expect("speed data refreshed");
        let empty = History::default();
        let history = match history {
            Ok(history) => history,
            Err(error) => {
                ui.colored_label(
                    WARN,
                    i18n::tr_args(
                        "translator-error-read-speeds",
                        &[("error", format!("{error:#}").into())],
                    ),
                );
                &empty
            }
        };
        let mut rows =
            match speed::ranked_models(pair.as_ref().ok(), &hardware, cpu_only, resources, history)
            {
                Ok(rows) => rows,
                Err(error) => {
                    ui.colored_label(ERROR, format!("{error:#}"));
                    return;
                }
            };
        let store = DownloadStore::new(config::app_dir());
        rows.retain(|row| store.offered(row.entry));
        let recommended = match pair
            .as_ref()
            .ok()
            .map(|pair| runtime::recommendation_for_pair(pair, &hardware, cpu_only))
            .transpose()
        {
            Ok(recommended) => recommended.flatten(),
            Err(error) => {
                ui.colored_label(ERROR, format!("{error:#}"));
                return;
            }
        };
        let active = self.managed_entry().ok().flatten();
        let show_quality = rows.iter().any(|row| row.quality_score().is_some());
        theme::card().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            let width = ui.available_width();
            const COLS_WITH_QUALITY: [f32; 6] = [0.31, 0.12, 0.11, 0.12, 0.12, 0.22];
            const COLS_NO_QUALITY: [f32; 5] = [0.35, 0.14, 0.12, 0.17, 0.22];
            if show_quality {
                let headers = [
                    i18n::tr("translator-col-model"),
                    i18n::tr("translator-col-rating"),
                    i18n::tr("translator-col-size"),
                    i18n::tr("translator-col-speed"),
                    i18n::tr("translator-col-quality"),
                    String::new(),
                ];
                table_row(ui, width, COLS_WITH_QUALITY, 24.0, |column, ui| {
                    ui.label(dim(&headers[column]));
                });
            } else {
                let headers = [
                    i18n::tr("translator-col-model"),
                    i18n::tr("translator-col-rating"),
                    i18n::tr("translator-col-size"),
                    i18n::tr("translator-col-speed"),
                    String::new(),
                ];
                table_row(ui, width, COLS_NO_QUALITY, 24.0, |column, ui| {
                    ui.label(dim(&headers[column]));
                });
            }
            for row in rows {
                ui.separator();
                let model = row.entry;
                let fit = &row.fit;
                let selected = active.is_some_and(|active| active.id == model.id);
                let state = self.model_state(model);
                let download_now = self
                    .translator
                    .download
                    .is_some_and(|active| active.id == model.id);
                let evidence = row.evidence;
                let speed = row.speed;
                let unsupported = row.unsupported.as_ref().map(|fallback| {
                    runtime::prompt_profile(&model.prompt_profile)
                        .ok()
                        .filter(|profile| !profile.directions.is_empty())
                        .map_or_else(
                            || fallback.clone(),
                            |profile| {
                                i18n::tr_args(
                                    "translator-pair-only",
                                    &[("pairs", profile.pairs_label().into())],
                                )
                            },
                        )
                });
                let unsupported = unsupported.as_deref();
                let mut draw_cell = |column: usize, ui: &mut egui::Ui| match column {
                    0 => {
                        let name = ui
                            .add(
                                egui::Label::new(
                                    RichText::new(&model.display_name).strong().color(
                                        if unsupported.is_some() {
                                            theme::MUTED
                                        } else {
                                            theme::INK
                                        },
                                    ),
                                )
                                .truncate(),
                            )
                            .on_hover_text(&model.display_name);
                        if let Some(reason) = unsupported {
                            name.on_hover_text(reason);
                        }
                        if fit.fit != Fit::Recommended {
                            let color = if fit.fit == Fit::WontFit { ERROR } else { WARN };
                            compact_pill(ui, "!", color).on_hover_text(&fit.reason);
                        } else if speed.is_some_and(|speed| speed.low_vram) {
                            compact_pill(ui, "!", WARN)
                                .on_hover_text(i18n::tr("translator-speed-low-vram"));
                        }
                        if model.cpu_only_option() && unsupported.is_none() {
                            compact_pill(ui, &i18n::tr("translator-badge-fastest-cpu"), ACCENT);
                        }
                        if recommended.is_some_and(|entry| entry.id == model.id) {
                            compact_pill(ui, &i18n::tr("translator-badge-best-pair"), ACCENT)
                                .on_hover_text(licence_notice_text(&model.licence));
                        }
                    }
                    1 => {
                        if let Some(reason) = unsupported {
                            ui.label(dim(&i18n::tr("translator-rating-other-pair")))
                                .on_hover_text(reason);
                        } else if let Some(row) = evidence {
                            let mut details = i18n::tr_args(
                                "translator-rating-synthetic-detail",
                                &[("detail", localized_rating_detail(&row.synthetic).into())],
                            );
                            if let Some(human) = row.human {
                                details.push('\n');
                                details.push_str(&i18n::tr_args(
                                    "translator-rating-human-detail",
                                    &[("detail", localized_rating_detail(&human).into())],
                                ));
                            }
                            rating_pill(ui, row.rating()).on_hover_text(&details);
                            if row.rating() == PairRating::Poor {
                                compact_pill(ui, "!", WARN).on_hover_text(details);
                            }
                        } else {
                            ui.label(dim(&i18n::tr("translator-rating-unrated")));
                        }
                    }
                    2 => {
                        ui.label(dim(&file_size(model.download_bytes())));
                    }
                    3 => {
                        if let Some(speed) = speed {
                            let filled = [30.0, 120.0, 300.0, 700.0]
                                .into_iter()
                                .filter(|&cutoff| speed.lines_per_minute >= cutoff)
                                .count()
                                + 1;
                            let speed_value =
                                i18n::format_count(speed.lines_per_minute.max(1.0).round() as u64);
                            let speed_label = i18n::tr_args(
                                if speed.measured {
                                    "translator-speed-measured"
                                } else {
                                    "translator-speed-estimated"
                                },
                                &[("speed", speed_value.into())],
                            );
                            metric_meter(ui, filled, &speed_label, speed.tooltip());
                        } else {
                            ui.label(dim("—"))
                                .on_hover_text(if fit.fit == Fit::WontFit {
                                    fit.reason.clone()
                                } else {
                                    i18n::tr("translator-speed-no-benchmark")
                                });
                        }
                    }
                    4 if show_quality => {
                        if let Some(quality) = row.quality_score() {
                            metric_meter(
                                ui,
                                (quality / 20.0).round() as usize,
                                &i18n::format_decimal(quality, 1),
                                &i18n::tr("translator-quality-tooltip"),
                            );
                        } else {
                            ui.label(dim("—"));
                        }
                    }
                    _ => {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if download_now {
                                pill(ui, &i18n::tr("translator-status-downloading"), ACCENT);
                            } else {
                                self.model_actions(
                                    ui,
                                    model,
                                    selected,
                                    &state,
                                    &hardware,
                                    unsupported,
                                );
                            }
                        });
                    }
                };
                if show_quality {
                    table_row(ui, width, COLS_WITH_QUALITY, 48.0, &mut draw_cell);
                } else {
                    table_row(ui, width, COLS_NO_QUALITY, 48.0, &mut draw_cell);
                }
            }
        });
        // The pair captures show the end of the table, where pair-specific
        // models are listed.
        #[cfg(any(debug_assertions, test))]
        if self.screenshot_scene("translator-pair-ja-en")
            || self.screenshot_scene("translator-pair-ja-fr")
        {
            ui.scroll_to_cursor(Some(Align::BOTTOM));
        }
        if let Some(model) = self.translator.download {
            let snapshot = self.snapshot();
            let fraction = snapshot.done as f32 / snapshot.total.max(1) as f32;
            theme::card().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(i18n::tr_args(
                            "translator-download-heading",
                            &[("model", model.display_name.as_str().into())],
                        ))
                        .strong(),
                    );
                    ui.label(dim(&i18n::tr_args(
                        "translator-download-progress",
                        &[
                            ("done", file_size(snapshot.done as u64).into()),
                            ("total", file_size(model.download_bytes()).into()),
                        ],
                    )));
                    if ui.button(i18n::tr("translator-common-cancel")).clicked() {
                        if let Some(cancel) = &self.cancel {
                            cancel();
                        }
                    }
                });
                ui.add(egui::ProgressBar::new(fraction).show_percentage());
                licence_notice(ui, &model.licence);
            });
        }
        self.your_models(ui, &hardware, pair.as_ref().ok());
    }

    fn model_actions(
        &mut self,
        ui: &mut egui::Ui,
        model: &'static CatalogueEntry,
        selected: bool,
        state: &anyhow::Result<ModelState>,
        hardware: &Hardware,
        unsupported: Option<&str>,
    ) {
        let state = match state {
            Ok(state) => *state,
            Err(error) => {
                pill(ui, &i18n::tr("translator-common-file-error"), ERROR)
                    .on_hover_text(format!("{error:#}"));
                return;
            }
        };
        if state != ModelState::Missing {
            available_ui(ui, self.busy_reason(), |ui| {
                ui.menu_button("⋯", |ui| {
                    if ui.button(i18n::tr("translator-common-remove")).clicked() {
                        if selected {
                            self.reset_managed_session();
                        }
                        if let Err(error) =
                            DownloadStore::new(config::app_dir()).remove_catalogue_model(model)
                        {
                            self.settings_error = Some(i18n::tr_args(
                                "translator-common-remove-failed",
                                &[("error", format!("{error:#}").into())],
                            ));
                        }
                        ui.close_menu();
                    }
                });
            });
        }
        if state == ModelState::Downloaded {
            if selected {
                pill(ui, &i18n::tr("translator-common-in-use"), theme::OK);
            } else if available(
                ui,
                unsupported
                    .map(str::to_owned)
                    .or_else(|| self.model_fit_reason(model, hardware))
                    .as_deref()
                    .or_else(|| self.switch_reason()),
                egui::Button::new(i18n::tr("translator-common-use")),
            )
            .clicked()
            {
                self.select_managed(model);
            }
        } else {
            let label = i18n::tr(if matches!(state, ModelState::Partial(_)) {
                "translator-model-resume"
            } else {
                "translator-model-download"
            });
            let notice = licence_notice_text(&model.licence);
            if available(
                ui,
                unsupported
                    .map(str::to_owned)
                    .or_else(|| self.model_action_reason(model, hardware))
                    .as_deref(),
                egui::Button::new(label),
            )
            .on_hover_text(&notice)
            .on_disabled_hover_text(&notice)
            .clicked()
            {
                self.download_model(model);
            }
        }
    }

    fn model_action_reason(&self, model: &CatalogueEntry, hardware: &Hardware) -> Option<String> {
        self.model_fit_reason(model, hardware)
            .or_else(|| self.busy_reason().map(str::to_owned))
    }

    fn local_tab(&mut self, ui: &mut egui::Ui) {
        let pair = ui
            .horizontal(|ui| {
                let pair = self.pair_picker(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let checking = self
                        .translator
                        .local
                        .is_none()
                        .then(|| i18n::tr("translator-local-checking-reason"));
                    if available(
                        ui,
                        checking.as_deref(),
                        egui::Button::new(i18n::tr_args(
                            "translator-local-check-again",
                            &[("icon", "↻".into())],
                        ))
                        .min_size(egui::vec2(0.0, theme::TOUCH)),
                    )
                    .clicked()
                    {
                        self.translator.local = None;
                        self.check_local();
                        self.refresh_models();
                    }
                });
                pair
            })
            .inner;
        let Some(services) = self.translator.local.clone() else {
            ui.label(dim(&i18n::tr("translator-local-checking")));
            return;
        };
        let saved_connections = config::connections(&self.cfg).unwrap_or_default();
        let active = config::active_connection(&self.cfg).ok().flatten();
        let endpoint_active = matches!(config::translator(&self.cfg), Ok(Translator::Endpoint));
        theme::card().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            let width = ui.available_width();
            const COLUMNS: [f32; 5] = [0.23, 0.28, 0.16, 0.18, 0.15];
            let headers = [
                i18n::tr("translator-col-service"),
                i18n::tr("translator-col-model"),
                i18n::tr("translator-col-thinking"),
                i18n::tr("translator-col-pair-test"),
                String::new(),
            ];
            table_row(ui, width, COLUMNS, 24.0, |column, ui| {
                ui.label(dim(&headers[column]));
            });
            for &(expected, port) in PORTS {
                let address = format!("http://127.0.0.1:{port}");
                let service = services.iter().find(|service| service.address == address);
                let in_use = endpoint_active
                    && active
                        .as_ref()
                        .is_some_and(|current| current.address == address);
                let current_model = if in_use {
                    active
                        .as_ref()
                        .map(|current| current.model.clone())
                        .unwrap_or_default()
                } else {
                    saved_connections
                        .iter()
                        .find(|saved| saved.address == address && !saved.model.is_empty())
                        .map(|saved| saved.model.clone())
                        .or_else(|| service.and_then(|service| service.models.first()).cloned())
                        .unwrap_or_default()
                };
                let saved_profile = saved_connections
                    .iter()
                    .find(|saved| saved.id == config::connection_id("", &address, &current_model));
                ui.separator();
                table_row(ui, width, COLUMNS, 36.0, |column, ui| match column {
                    0 => {
                        let name = service.map_or(expected, |service| service.name);
                        ui.label(RichText::new(name).strong().color(theme::INK))
                            .on_hover_text(&address);
                        let (label, color) = if service.is_some() {
                            (i18n::tr("translator-local-running"), theme::OK)
                        } else {
                            (i18n::tr("translator-local-not-running"), theme::MUTED)
                        };
                        pill(ui, &label, color);
                    }
                    1 => {
                        if let Some(service) = service {
                            if service.models.is_empty() && current_model.is_empty() {
                                ui.label(dim(&i18n::tr("translator-local-no-models")));
                            } else {
                                let chosen = model_dropdown(
                                    ui,
                                    (&service.address, "local_model"),
                                    &current_model,
                                    &service.models,
                                    self.switch_reason(),
                                );
                                if let Some(model) = chosen {
                                    self.select_local_model(service, &model);
                                }
                            }
                        } else {
                            ui.label(dim(&i18n::tr_args(
                                "translator-local-start-service",
                                &[("service", expected.into())],
                            )));
                        }
                    }
                    2 => {
                        if let Some(service) = service.filter(|_| !current_model.is_empty()) {
                            let support =
                                provider::cached_thinking_support(&service.address, &current_model)
                                    .unwrap_or(ThinkingSupport::None);
                            let level = self.effective_thinking(saved_profile, in_use).to_owned();
                            if let Some(choice) = thinking_dropdown(
                                ui,
                                (&service.address, "local_thinking"),
                                &level,
                                support,
                                self.busy_reason(),
                            ) {
                                let profile = Connection {
                                    id: config::connection_id("", &service.address, &current_model),
                                    name: service.name.into(),
                                    address: service.address.clone(),
                                    model: current_model.clone(),
                                    price_per_million: None,
                                    has_key: false,
                                    thinking: Some(choice.into()),
                                };
                                self.save_row_thinking(profile, choice);
                            } else if support == ThinkingSupport::None {
                                ui.label(dim("—"));
                            }
                        } else {
                            ui.label(dim("—"));
                        }
                    }
                    3 => {
                        if let Some(service) = service {
                            self.local_pair_test(ui, service, &pair);
                        } else {
                            ui.label(dim("—"));
                        }
                    }
                    _ => {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if in_use {
                                pill(ui, &i18n::tr("translator-common-in-use"), theme::OK);
                            } else if let Some(service) = service {
                                let load_reason = current_model
                                    .is_empty()
                                    .then(|| i18n::tr("translator-local-load-model-reason"));
                                if available(
                                    ui,
                                    load_reason.as_deref().or_else(|| self.switch_reason()),
                                    egui::Button::new(i18n::tr("translator-common-use"))
                                        .min_size(egui::vec2(0.0, theme::TOUCH)),
                                )
                                .clicked()
                                {
                                    self.select_local_model(service, &current_model);
                                }
                            } else {
                                ui.label(dim("—"));
                            }
                        });
                    }
                });
            }
        });
    }

    pub(super) fn service_picker(&mut self, ui: &mut egui::Ui, service: &LocalService) -> bool {
        let mut selected = false;
        let load_reason = service
            .models
            .is_empty()
            .then(|| i18n::tr("translator-local-load-model-reason"));
        available_ui(
            ui,
            load_reason.as_deref().or_else(|| self.switch_reason()),
            |ui| {
                ui.push_id(&service.address, |ui| {
                    ui.menu_button(i18n::tr("translator-local-use-menu"), |ui| {
                        for model in &service.models {
                            if ui.button(model).clicked() {
                                selected = self.select_local_model(service, model);
                                ui.close_menu();
                            }
                        }
                    });
                });
            },
        );
        selected
    }

    fn external_connections(&self) -> anyhow::Result<Vec<Connection>> {
        let mut profiles = config::connections(&self.cfg)?;
        profiles.retain(|profile| {
            profile.id != config::connection_id("", &profile.address, &profile.model)
        });
        Ok(profiles)
    }

    fn external_tab(&mut self, ui: &mut egui::Ui) {
        let profiles = match self.external_connections() {
            Ok(profiles) => profiles,
            Err(error) => {
                ui.colored_label(ERROR, format!("{error:#}"));
                return;
            }
        };
        let active = config::active_connection(&self.cfg).ok().flatten();
        let pair = ui
            .horizontal(|ui| {
                let pair = self.pair_picker(ui);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let add_label = i18n::tr("translator-external-add-button");
                    if available(ui, self.busy_reason(), primary_button(&add_label)).clicked() {
                        self.begin_connection("", "", "");
                    }
                    let scan_busy = self
                        .translator
                        .scan
                        .is_some()
                        .then(|| i18n::tr("translator-external-scan-busy"));
                    if available(
                        ui,
                        scan_busy.as_deref(),
                        egui::Button::new(i18n::tr("translator-external-scan-button"))
                            .min_size(egui::vec2(0.0, theme::TOUCH)),
                    )
                    .clicked()
                    {
                        self.start_network_scan(ui.ctx().clone());
                    }
                });
                pair
            })
            .inner;
        for profile in &profiles {
            self.fetch_connection_models(profile, ui.ctx());
        }
        theme::card().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 5.0;
            let width = ui.available_width();
            const COLUMNS: [f32; 7] = [0.15, 0.17, 0.19, 0.13, 0.10, 0.13, 0.13];
            let headers = [
                i18n::tr("translator-col-connection"),
                i18n::tr("translator-col-address"),
                i18n::tr("translator-col-model"),
                i18n::tr("translator-col-thinking"),
                i18n::tr("translator-col-privacy"),
                i18n::tr("translator-col-pair-test"),
                String::new(),
            ];
            table_row(ui, width, COLUMNS, 24.0, |column, ui| {
                ui.label(dim(&headers[column]));
            });
            if profiles.is_empty() {
                ui.separator();
                ui.label(dim(&i18n::tr("translator-external-empty")));
            }
            for profile in profiles {
                let in_use = matches!(config::translator(&self.cfg), Ok(Translator::Endpoint))
                    && active
                        .as_ref()
                        .is_some_and(|current| current.id == profile.id);
                let available_models = self
                    .translator
                    .connection_models
                    .get(&profile.id)
                    .cloned()
                    .unwrap_or_default();
                ui.separator();
                table_row(ui, width, COLUMNS, 36.0, |column, ui| match column {
                    0 => {
                        ui.add(egui::Label::new(RichText::new(&profile.name).strong()).truncate());
                        if self.translator.online_connections.contains(&profile.id) {
                            pill(ui, &i18n::tr("translator-external-online"), theme::OK);
                        }
                    }
                    1 => {
                        ui.add(egui::Label::new(mono(&profile.address)).truncate())
                            .on_hover_text(&profile.address);
                    }
                    2 => {
                        if let Some(model) = model_dropdown(
                            ui,
                            (&profile.id, "external_model"),
                            &profile.model,
                            &available_models,
                            self.switch_reason(),
                        ) {
                            self.select_external_model(profile.clone(), model);
                        }
                    }
                    3 => {
                        let support =
                            provider::cached_thinking_support(&profile.address, &profile.model)
                                .unwrap_or(ThinkingSupport::None);
                        let level = self.effective_thinking(Some(&profile), in_use).to_owned();
                        if let Some(choice) = thinking_dropdown(
                            ui,
                            (&profile.id, "external_thinking"),
                            &level,
                            support,
                            self.busy_reason(),
                        ) {
                            self.save_row_thinking(profile.clone(), choice);
                        } else if support == ThinkingSupport::None {
                            ui.label(dim("—"));
                        }
                    }
                    4 => {
                        let privacy = profile.privacy();
                        let color = if privacy == Privacy::Internet {
                            WARN
                        } else {
                            theme::MUTED
                        };
                        pill(ui, &privacy_label(privacy), color);
                    }
                    5 => {
                        self.connection_pair_test(ui, &profile, &pair);
                    }
                    _ => {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.push_id(&profile.id, |ui| {
                                ui.menu_button("⋯", |ui| {
                                    if ui
                                        .button(i18n::tr("translator-external-copy-address"))
                                        .clicked()
                                    {
                                        ui.ctx().copy_text(profile.address.clone());
                                        ui.close_menu();
                                    }
                                    if available(
                                        ui,
                                        self.busy_reason(),
                                        egui::Button::new(i18n::tr(
                                            "translator-external-edit-connection",
                                        )),
                                    )
                                    .clicked()
                                    {
                                        self.begin_connection(
                                            &profile.name,
                                            &profile.address,
                                            &profile.model,
                                        );
                                        self.translator.draft_connection = Some(profile.clone());
                                        self.refresh_models();
                                        self.translator.draft_price = profile
                                            .price_per_million
                                            .map_or_else(String::new, |price| price.to_string());
                                        ui.close_menu();
                                    }
                                });
                            });
                            if in_use {
                                pill(ui, &i18n::tr("translator-common-in-use"), theme::OK);
                            } else {
                                let no_address = profile
                                    .address
                                    .is_empty()
                                    .then(|| i18n::tr("translator-external-no-address-reason"));
                                if available(
                                    ui,
                                    no_address.as_deref().or_else(|| self.switch_reason()),
                                    egui::Button::new(i18n::tr("translator-common-use"))
                                        .min_size(egui::vec2(0.0, theme::TOUCH)),
                                )
                                .clicked()
                                {
                                    self.use_connection(profile.id.clone(), profile.name.clone());
                                }
                            }
                        });
                    }
                });
            }
        });
        self.network_scan_results(ui);
        if self.translator.connecting {
            self.external_form(ui);
        }
    }

    fn start_pair_test(&mut self, connection: Connection, pair: LanguagePair) {
        let subject = if connection.id.is_empty() {
            &connection.address
        } else {
            &connection.id
        };
        let key = (subject.clone(), connection.model.clone(), pair.clone());
        let (send, receive) = channel();
        let cfg = self.cfg.clone();
        self.translator.pending_pair = Some(receive);
        self.spawn(JobKind::Probe, move |_, ctl, log| {
            let stats = runtime::test_connection_pair(&cfg, Some(&connection), &pair, &ctl, log)
                .map_err(|error| format!("{error:#}"))?;
            send.send((key, stats))
                .map_err(|_| i18n::tr("translator-pair-test-closed"))?;
            Ok(format!(
                "{} · {pair} · {}",
                connection.model,
                stats.rating()
            ))
        });
    }

    fn connection_pair_test(
        &mut self,
        ui: &mut egui::Ui,
        connection: &Connection,
        pair: &Result<LanguagePair, String>,
    ) {
        let reason = pair
            .as_ref()
            .err()
            .cloned()
            .or_else(|| {
                connection
                    .model
                    .trim()
                    .is_empty()
                    .then(|| i18n::tr("translator-external-test-no-model"))
            })
            .or_else(|| {
                connection
                    .address
                    .trim()
                    .is_empty()
                    .then(|| i18n::tr("translator-external-test-no-address"))
            })
            .or_else(|| self.busy_reason().map(str::to_owned));
        if let Ok(pair) = pair {
            if let Some(stats) =
                self.translator
                    .pair_result(&connection.id, &connection.model, pair)
            {
                rating_pill(ui, stats.rating()).on_hover_text(stats.rating_detail());
            }
        }
        if available(
            ui,
            reason.as_deref(),
            egui::Button::new(i18n::tr("translator-common-test")),
        )
        .on_hover_text(i18n::tr("translator-external-test-tooltip"))
        .clicked()
        {
            if let Ok(pair) = pair {
                self.start_pair_test(connection.clone(), pair.clone());
            }
        }
    }

    fn local_pair_test(
        &mut self,
        ui: &mut egui::Ui,
        service: &LocalService,
        pair: &Result<LanguagePair, String>,
    ) {
        let reason = pair
            .as_ref()
            .err()
            .cloned()
            .or_else(|| {
                service
                    .models
                    .is_empty()
                    .then(|| i18n::tr("translator-local-load-model-reason"))
            })
            .or_else(|| self.busy_reason().map(str::to_owned));
        let mut test = None;
        if let Ok(pair) = pair {
            if let Some(model) = self
                .translator
                .latest_pair_tests
                .get(&(service.address.clone(), pair.clone()))
            {
                if let Some(stats) = self
                    .translator
                    .pair_result(&service.address, model, pair)
                    .filter(|_| service.models.contains(model))
                {
                    rating_pill(ui, stats.rating())
                        .on_hover_text(format!("{model}\n{}", stats.rating_detail()));
                }
            }
        }
        available_ui(ui, reason.as_deref(), |ui| {
            ui.menu_button(i18n::tr("translator-local-test-menu"), |ui| {
                for model in &service.models {
                    ui.horizontal(|ui| {
                        if let Ok(pair) = pair {
                            if let Some(stats) =
                                self.translator.pair_result(&service.address, model, pair)
                            {
                                rating_pill(ui, stats.rating())
                                    .on_hover_text(stats.rating_detail());
                            }
                            if ui.button(model).clicked() {
                                test = Some((model.clone(), pair.clone()));
                                ui.close_menu();
                            }
                        }
                    });
                }
            });
        });
        if let Some((model, pair)) = test {
            self.start_pair_test(
                Connection {
                    id: String::new(),
                    name: service.name.into(),
                    address: service.address.clone(),
                    model,
                    price_per_million: None,
                    has_key: false,
                    thinking: None,
                },
                pair,
            );
        }
    }

    fn start_network_scan(&mut self, ctx: egui::Context) {
        let ctl = Ctl::default();
        self.translator.scan = Some(ctl.clone());
        self.translator.scan_results = None;
        self.translator.scan_error = None;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = connections::scan_network(&ctl).map_err(|error| format!("{error:#}"));
            let _ = tx.send(Msg::NetworkScan(result, ctl.cancelled()));
            ctx.request_repaint();
        });
    }

    fn network_scan_results(&mut self, ui: &mut egui::Ui) {
        if let Some(ctl) = &self.translator.scan {
            let snapshot = ctl.snapshot();
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            theme::card().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong(i18n::tr(if ctl.cancelled() {
                        "translator-scan-cancelling"
                    } else {
                        "translator-scan-scanning"
                    }));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let stopping = ctl
                            .cancelled()
                            .then(|| i18n::tr("translator-scan-stopping-reason"));
                        if available(
                            ui,
                            stopping.as_deref(),
                            egui::Button::new(i18n::tr("translator-common-cancel")),
                        )
                        .clicked()
                        {
                            ctl.cancel_trigger()();
                        }
                    });
                });
                ui.add(
                    egui::ProgressBar::new(snapshot.done as f32 / snapshot.total.max(1) as f32)
                        .text(i18n::tr_args(
                            "translator-scan-progress",
                            &[
                                ("done", format_count(snapshot.done).into()),
                                ("total", format_count(snapshot.total).into()),
                            ],
                        )),
                );
            });
        }
        if let Some(error) = &self.translator.scan_error {
            ui.colored_label(ERROR, error);
        }
        if let Some(results) = self.translator.scan_results.clone() {
            theme::card().show(ui, |ui| {
                ui.strong(i18n::tr("translator-scan-results-heading"));
                if results.is_empty() {
                    ui.label(dim(&i18n::tr("translator-scan-results-empty")));
                }
                for service in results {
                    ui.horizontal(|ui| {
                        ui.strong(service.name);
                        ui.label(mono(&service.address));
                        pill(ui, &i18n::tr("translator-privacy-network"), theme::MUTED);
                        if ui
                            .button(i18n::tr("translator-external-add-connection"))
                            .clicked()
                        {
                            self.begin_connection(
                                service.name,
                                &service.address,
                                service.models.first().map_or("", String::as_str),
                            );
                            self.refresh_models();
                        }
                    });
                }
            });
        }
    }

    fn begin_connection(&mut self, name: &str, address: &str, model: &str) {
        self.translator.connecting = true;
        self.translator.draft_name = name.into();
        self.translator.draft_price.clear();
        self.translator.draft_connection = None;
        self.model_list_error = None;
        self.model_list_request += 1;
        self.model_list_pending = false;
        self.api_url = address.into();
        self.api_key.clear();
        self.model = model.into();
        self.model_filter.clear();
    }

    pub(super) fn draft_endpoint_settings(&self) -> Result<config::Settings, String> {
        let address = settings::validated_endpoint(self.api_url.trim())?;
        let base = provider::normalize_base(&address);
        let mut cfg = self.cfg.clone();
        let active = config::active_connection(&cfg).map_err(|error| error.to_string())?;
        let draft = self
            .translator
            .draft_connection
            .as_ref()
            .filter(|profile| provider::normalize_base(&profile.address) == base);
        let use_config_key =
            provider::normalize_base(cfg.connection.api_url.as_deref().unwrap_or("")) == base
                && active.as_ref().map(|profile| &profile.id) == draft.map(|profile| &profile.id);
        if !use_config_key {
            cfg.connection.api_key = None;
        }
        if !self.api_key.trim().is_empty() {
            cfg.connection.api_key = Some(self.api_key.trim().to_owned());
        }
        cfg.connection.active_connection = draft.map(|profile| profile.id.clone());
        cfg.connection.api_url = Some(base);
        cfg.connection.model = Some(self.model.trim().to_owned());
        Ok(cfg)
    }

    pub(super) fn external_form(&mut self, ui: &mut egui::Ui) {
        theme::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(i18n::tr(if self.translator.draft_connection.is_some() {
                        "translator-external-edit-connection"
                    } else {
                        "translator-external-add-connection"
                    }))
                    .strong(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(dim(&i18n::tr("translator-external-form-subtitle")));
                });
            });
            available_ui(ui, self.busy_reason(), |ui| {
                let optional = i18n::tr("translator-external-field-optional");
                egui::Grid::new("external_fields")
                    .num_columns(2)
                    .spacing([16.0, 10.0])
                    .show(ui, |ui| {
                        ui.label(dim(&i18n::tr("translator-external-field-name")));
                        let name_hint = i18n::tr("translator-external-field-name-hint");
                        entry_field(ui, &mut self.translator.draft_name, &name_hint, 480.0);
                        ui.end_row();
                        ui.label(dim(&i18n::tr("translator-external-field-address")));
                        let address_hint = i18n::tr("translator-external-field-address-hint");
                        if entry_field(ui, &mut self.api_url, &address_hint, 480.0).changed() {
                            self.api_key.clear();
                            self.model_list_request += 1;
                            self.model_list_pending = false;
                        }
                        ui.end_row();
                        ui.label(dim(&i18n::tr("translator-external-field-api-key")));
                        ui.add(
                            egui::TextEdit::singleline(&mut self.api_key)
                                .password(true)
                                .hint_text(&optional)
                                .desired_width(480.0)
                                .min_size(egui::vec2(0.0, theme::TOUCH)),
                        );
                        ui.end_row();
                        ui.label(dim(&i18n::tr("translator-external-field-model")));
                        let base = provider::normalize_base(&self.api_url);
                        let (served, verdicts) = if self.models_at == base {
                            (&self.models[..], provider::thinking_verdicts(&base))
                        } else {
                            (&[][..], Vec::new())
                        };
                        let rows = model_menu(&self.model, served, &verdicts);
                        let list_clicked = ui
                            .horizontal(|ui| {
                                model_combo(ui, &mut self.model, &mut self.model_filter, &rows);
                                let list_reason = if base.is_empty() {
                                    Some(i18n::tr("translator-external-form-no-address"))
                                } else {
                                    self.model_list_pending
                                        .then(|| i18n::tr("translator-external-form-listing-busy"))
                                };
                                available(
                                    ui,
                                    list_reason.as_deref(),
                                    egui::Button::new(i18n::tr(if self.model_list_pending {
                                        "translator-external-form-listing"
                                    } else {
                                        "translator-external-form-list-models"
                                    })),
                                )
                                .clicked()
                            })
                            .inner;
                        ui.end_row();
                        if !self.model.trim().is_empty()
                            && !served.is_empty()
                            && !served.iter().any(|model| model.id == self.model.trim())
                        {
                            ui.label("");
                            ui.colored_label(WARN, unlisted_model_note(self.model.trim(), &base));
                            ui.end_row();
                        }
                        if list_clicked {
                            self.refresh_models();
                        }
                        ui.label(dim(&i18n::tr("translator-external-field-price")));
                        entry_field(ui, &mut self.translator.draft_price, &optional, 160.0);
                        ui.end_row();
                    });
                ui.horizontal_wrapped(|ui| {
                    let save_reason = self
                        .api_url
                        .trim()
                        .is_empty()
                        .then(|| i18n::tr("translator-external-form-no-address"))
                        .or_else(|| {
                            self.translator
                                .draft_name
                                .trim()
                                .is_empty()
                                .then(|| i18n::tr("translator-external-form-no-name"))
                        });
                    let save_label = i18n::tr("translator-external-form-save");
                    if available(ui, save_reason.as_deref(), primary_button(&save_label)).clicked()
                    {
                        self.test_and_save();
                    }
                    if ui.button(i18n::tr("translator-common-cancel")).clicked() {
                        self.translator.connecting = false;
                        self.api_key.clear();
                        self.model_list_error = None;
                        self.model_list_request += 1;
                        self.model_list_pending = false;
                    }
                });
            });
        });
    }

    /// Make a saved connection the translator. A running Translate or Auto
    /// fix takes it between batches, so it is chosen without waiting.
    fn use_connection(&mut self, id: String, name: String) {
        let select = move || config::select_connection(&id).map_err(|error| format!("{error:#}"));
        if self.busy() && self.switch_reason().is_none() {
            let tx = self.tx.clone();
            std::thread::spawn(move || {
                let message = match select() {
                    Ok(changes) => Msg::ConnectionSelected(changes),
                    Err(error) => Msg::Line(format!("Could not use {name}: {error}")),
                };
                let _ = tx.send(message);
            });
            return;
        }
        self.spawn(JobKind::Probe, move |tx, _, _| {
            let changes = select()?;
            let _ = tx.send(Msg::ConnectionSelected(changes));
            Ok(format!("Using {name}"))
        });
    }

    pub(super) fn test_and_save(&mut self) {
        let cfg = match self.draft_endpoint_settings() {
            Ok(cfg) => cfg,
            Err(error) => {
                self.settings_error = Some(error);
                return;
            }
        };
        let base = cfg.connection.api_url.clone().unwrap_or_default();
        if base.is_empty() {
            return;
        }
        let price = self.translator.draft_price.trim();
        let price_per_million = if price.is_empty() {
            None
        } else if let Some(price) = price
            .parse::<f64>()
            .ok()
            .filter(|price| price.is_finite() && *price >= 0.0)
        {
            Some(price)
        } else {
            self.settings_error = Some(i18n::tr("translator-external-error-price"));
            return;
        };
        let name = self.translator.draft_name.trim().to_owned();
        // The typed key stays in the form until the connection is saved.
        let explicit_key = !self.api_key.trim().is_empty();
        let model = self.model.trim().to_owned();
        let saved_id = cfg.connection.active_connection.clone();
        self.settings_error = None;
        self.model_list_error = None;
        self.spawn(JobKind::Probe, move |tx, _, _| {
            let key = config::endpoint_key(&cfg).map_err(|error| error.to_string())?;
            let model = provider::test_connection(&base, &model, &key)
                .map_err(|error| format!("{error:#}"))?;
            let key_to_store = if saved_id.is_some() && !explicit_key {
                ""
            } else {
                &key
            };
            let profile = Connection {
                id: saved_id.unwrap_or_else(|| config::connection_id(&name, &base, &model)),
                name,
                address: base,
                model: model.clone(),
                price_per_million,
                has_key: !key.is_empty(),
                thinking: None,
            };
            let changes = config::save_connection(profile, key_to_store)
                .map_err(|error| format!("{error:#}"))?;
            let _ = tx.send(Msg::ConnectionSaved(changes));
            Ok(format!("{model} answered the connection test"))
        });
    }
}

fn model_dropdown(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash,
    selected: &str,
    models: &[String],
    disabled: Option<&str>,
) -> Option<String> {
    let mut options: Vec<&str> = Vec::with_capacity(models.len() + 1);
    if !selected.is_empty() && !models.iter().any(|m| m == selected) {
        options.push(selected);
    }
    for model in models {
        options.push(model.as_str());
    }
    let choose = i18n::tr("translator-model-choose");
    let display = if selected.is_empty() {
        choose.as_str()
    } else {
        selected
    };
    let width = (ui.available_width() - 8.0).clamp(110.0, 220.0);
    available_ui(ui, disabled, |ui| {
        egui::ComboBox::from_id_salt(id_salt)
            .width(width)
            .selected_text(display)
            .show_ui(ui, |ui| {
                let mut chosen = None;
                for model in options {
                    if ui.selectable_label(selected == model, model).clicked() && selected != model
                    {
                        chosen = Some(model.to_owned());
                    }
                }
                chosen
            })
            .inner
            .flatten()
    })
    .inner
}

impl SourceTab {
    fn label(self) -> String {
        i18n::tr(match self {
            Self::SelfHost => "translator-source-self-host",
            Self::Local => "translator-source-local",
            Self::External => "translator-source-external",
        })
    }
}

fn privacy_label(privacy: Privacy) -> String {
    i18n::tr(match privacy {
        Privacy::ThisMachine | Privacy::Network => "translator-privacy-network",
        Privacy::Internet => "translator-privacy-internet",
    })
}

pub(super) fn primary_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(theme::BACKGROUND).strong())
        .fill(ACCENT)
        .min_size(egui::vec2(0.0, theme::TOUCH))
}

fn tab_button(ui: &mut egui::Ui, tab: SourceTab, label: String, selected: &mut SourceTab) {
    let response = ui.add(
        egui::Button::new(RichText::new(label).strong())
            .frame(false)
            .min_size(egui::vec2(94.0, 36.0)),
    );
    if response.clicked() {
        *selected = tab;
    }
    if *selected == tab {
        ui.painter().hline(
            response.rect.x_range(),
            response.rect.bottom(),
            (2.0, ACCENT),
        );
    }
}

fn thinking_dropdown(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash,
    level: &str,
    support: ThinkingSupport,
    busy: Option<&str>,
) -> Option<&'static str> {
    const LEVELS: &[(&str, &str)] = &[
        ("off", "translator-thinking-off"),
        ("low", "translator-thinking-low"),
        ("medium", "translator-thinking-medium"),
        ("high", "translator-thinking-high"),
        ("xhigh", "translator-thinking-xhigh"),
    ];
    const SWITCH: &[(&str, &str)] = &[
        ("off", "translator-thinking-off"),
        ("on", "translator-thinking-on"),
    ];
    let (current, options) = match support {
        ThinkingSupport::None => return None,
        ThinkingSupport::OnOff => (if level == "off" { "off" } else { "on" }, SWITCH),
        ThinkingSupport::Levels => (level, LEVELS),
    };
    let label = i18n::tr(match current {
        "minimal" => "translator-thinking-minimal",
        "max" => "translator-thinking-max",
        _ => options
            .iter()
            .find(|(value, _)| *value == current)
            .map_or("translator-thinking-off", |(_, key)| *key),
    });
    let width = (ui.available_width() - 8.0).clamp(80.0, 116.0);
    available_ui(ui, busy, |ui| {
        egui::ComboBox::from_id_salt(id_salt)
            .width(width)
            .selected_text(label)
            .show_ui(ui, |ui| {
                let mut choice = None;
                for &(value, key) in options {
                    if ui
                        .selectable_label(current == value, i18n::tr(key))
                        .clicked()
                        && current != value
                    {
                        choice = Some(value);
                    }
                }
                choice
            })
            .inner
            .flatten()
    })
    .inner
}

fn pill(ui: &mut egui::Ui, label: &str, color: Color32) -> egui::Response {
    egui::Frame::new()
        .fill(theme::POPUP_FILL)
        .corner_radius(5)
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(label).color(color).size(12.0))
        })
        .response
}

pub(super) fn file_size(bytes: u64) -> String {
    if bytes < 1_000_000_000 {
        i18n::tr_args(
            "translator-size-mb",
            &[(
                "value",
                i18n::format_decimal(bytes as f64 / 1_000_000.0, 1).into(),
            )],
        )
    } else {
        i18n::tr_args(
            "translator-size-gb",
            &[(
                "value",
                i18n::format_decimal(bytes as f64 / 1_000_000_000.0, 2).into(),
            )],
        )
    }
}

fn table_row<const N: usize>(
    ui: &mut egui::Ui,
    width: f32,
    columns: [f32; N],
    height: f32,
    mut cell: impl FnMut(usize, &mut egui::Ui),
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (column, fraction) in columns.into_iter().enumerate() {
            ui.allocate_ui_with_layout(
                egui::vec2(width * fraction, height),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_size(egui::vec2(width * fraction, height));
                    ui.set_max_width(width * fraction);
                    ui.spacing_mut().item_spacing.x = 6.0;
                    cell(column, ui);
                },
            );
        }
    });
}

fn compact_pill(ui: &mut egui::Ui, label: &str, color: Color32) -> egui::Response {
    let text = egui::WidgetText::from(RichText::new(label).size(12.0));
    let galley = text.into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Small,
    );
    let (rect, response) =
        ui.allocate_exact_size(galley.size() + egui::vec2(14.0, 4.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 5, theme::POPUP_FILL);
    ui.painter()
        .galley(rect.center() - galley.size() / 2.0, galley, color);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, label));
    response
}

pub(super) fn rating_label(rating: PairRating) -> String {
    i18n::tr(match rating {
        PairRating::Good => "translator-rating-good",
        PairRating::Ok => "translator-rating-ok",
        PairRating::Poor => "translator-rating-poor",
    })
}

fn rating_pill(ui: &mut egui::Ui, rating: PairRating) -> egui::Response {
    let color = match rating {
        PairRating::Good => theme::OK,
        PairRating::Ok => theme::MUTED,
        PairRating::Poor => ERROR,
    };
    compact_pill(ui, &rating_label(rating), color)
}

fn metric_meter(ui: &mut egui::Ui, filled: usize, label: &str, description: &str) {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(53.0, 16.0), egui::Sense::hover());
    for segment in 0..5 {
        let start = egui::pos2(rect.left() + segment as f32 * 11.0, rect.center().y - 3.0);
        let color = if segment < filled {
            ACCENT
        } else {
            theme::POPUP_FILL
        };
        ui.painter().rect_filled(
            egui::Rect::from_min_size(start, egui::vec2(9.0, 6.0)),
            2,
            color,
        );
    }
    response
        .union(ui.label(dim(label)))
        .on_hover_text(description);
}

fn default_pair_source(entries: &[Entry], configured: &str) -> String {
    let mut counts = std::collections::BTreeMap::new();
    for entry in entries.iter().filter(|entry| entry.supported) {
        if let Some(source) = &entry.source {
            let key = crate::lang::canonical_lang_key(source);
            counts.entry(key).or_insert((0, source.as_str())).0 += 1;
        }
    }
    counts
        .into_values()
        .max_by_key(|(count, _)| *count)
        .map(|(_, source)| source)
        .or_else(|| (!configured.eq_ignore_ascii_case("auto")).then_some(configured))
        .unwrap_or_default()
        .to_owned()
}

impl App {
    /// The licence confirmation a download waits for, in the style of the
    /// other confirmations: the licence, its conditions and link, then
    /// Cancel or accept and download.
    pub(super) fn licence_overlay(&mut self, ctx: &egui::Context) {
        let Some(request) = self.licence_prompt else {
            return;
        };
        let model = request.model;
        egui::Modal::new(egui::Id::new("licence_confirm")).show(ctx, |ui| {
            ui.heading(i18n::tr("translator-licence-heading"));
            ui.set_max_width(510.0);
            ui.label(
                RichText::new(&model.display_name)
                    .strong()
                    .color(theme::INK),
            );
            licence_notice(ui, &model.licence);
            ui.add(egui::Label::new(dim(&localized_licence_reason(&model.licence))).wrap());
            if let Some(error) = &self.settings_error {
                ui.colored_label(ERROR, error);
            }
            ui.horizontal(|ui| {
                if ui.button(i18n::tr("translator-common-cancel")).clicked() {
                    self.licence_prompt = None;
                }
                if available(
                    ui,
                    self.busy_reason(),
                    egui::Button::new(i18n::tr("translator-licence-accept")),
                )
                .clicked()
                {
                    self.accept_licence();
                }
            });
        });
    }

    /// Record the waiting download's licence as accepted, then download.
    pub(super) fn accept_licence(&mut self) {
        let Some(request) = self.licence_prompt else {
            return;
        };
        let accepted = config::with_accepted_licence(&self.cfg, &request.model.licence);
        if self.set_setting(config::ACCEPTED_LICENCES_KEY, accepted) {
            self.licence_prompt = None;
            self.request_model_download(request);
        }
    }
}

/// Localized licence terms for known catalogue licences, falling back to the
/// raw text for custom/test licences.
fn localized_licence_terms(licence: &runtime::Licence) -> Option<String> {
    let raw = licence.terms.as_deref()?;
    Some(match raw {
        "Free for personal and non-commercial use; commercial use needs registration with Preferred Networks first, and a separate licence above JPY 1 billion yearly revenue" => {
            i18n::tr("translator-licence-terms-plamo")
        }
        "Credit the original quickmt ja-en model authors (huggingface.co/quickmt/quickmt-ja-en) and Yokii2 for the quickmt-ja-en-v2 fine-tune (huggingface.co/Yokii2/quickmt-ja-en-v2) when sharing the model." => {
            i18n::tr("translator-licence-terms-cc-by-4")
        }
        _ => raw.to_owned(),
    })
}

fn localized_licence_reason(licence: &runtime::Licence) -> String {
    match licence.reason.as_str() {
        "The upstream weights and this GGUF are Apache-2.0, permitting local use and redistribution under the licence and notice terms." => {
            i18n::tr("translator-licence-reason-apache-weights")
        }
        "Both the upstream weights and pinned GGUF specify Apache-2.0." => {
            i18n::tr("translator-licence-reason-apache-both")
        }
        "Preferred Networks' custom licence for the upstream weights and this official GGUF; local use is free, with conditions for commercial use." => {
            i18n::tr("translator-licence-reason-plamo")
        }
        "The model card licenses this community fine-tune under CC BY 4.0." => {
            i18n::tr("translator-licence-reason-cc-by-4")
        }
        other => other.to_owned(),
    }
}

fn licence_notice_text(licence: &runtime::Licence) -> String {
    let terms = localized_licence_terms(licence);
    match (terms.as_deref(), licence.url.as_deref()) {
        (Some(terms), Some(url)) => i18n::tr_args(
            "translator-licence-notice-terms-url",
            &[
                ("id", licence.id.as_str().into()),
                ("terms", terms.into()),
                ("url", url.into()),
            ],
        ),
        (Some(terms), None) => i18n::tr_args(
            "translator-licence-notice-terms",
            &[("id", licence.id.as_str().into()), ("terms", terms.into())],
        ),
        (None, Some(url)) => i18n::tr_args(
            "translator-licence-notice-url",
            &[("id", licence.id.as_str().into()), ("url", url.into())],
        ),
        (None, None) => i18n::tr_args(
            "translator-licence-notice",
            &[("id", licence.id.as_str().into())],
        ),
    }
}

fn localized_rating_detail(measurement: &PairMeasurement) -> String {
    let mut summary = i18n::tr_args(
        "translator-benchmark-summary",
        &[
            ("chrf", i18n::format_decimal(measurement.chrf, 1).into()),
            ("accepted", measurement.accepted.to_string().into()),
            ("strings", measurement.strings.to_string().into()),
            ("complete", measurement.complete.to_string().into()),
            (
                "codes_intact",
                (measurement.code_checks - measurement.code_failures)
                    .to_string()
                    .into(),
            ),
            ("code_checks", measurement.code_checks.to_string().into()),
            (
                "lpm",
                i18n::format_count(measurement.lines_per_minute.round() as u64).into(),
            ),
        ],
    );
    if let Some(reference) = measurement
        .reference_complete
        .filter(|&count| count != measurement.strings)
    {
        summary = i18n::tr_args(
            "translator-benchmark-reference-complete",
            &[
                ("summary", summary.into()),
                ("reference", reference.to_string().into()),
                ("strings", measurement.strings.to_string().into()),
            ],
        );
        if reference > 0 {
            summary = i18n::tr_args(
                "translator-benchmark-calibrated-complete",
                &[
                    ("summary", summary.into()),
                    (
                        "percent",
                        i18n::format_decimal(measurement.completeness_percent(), 1).into(),
                    ),
                ],
            );
        }
    }
    let Some((next, misses)) = measurement.threshold_misses() else {
        return summary;
    };
    let misses: Vec<String> = misses
        .into_iter()
        .map(|(metric, value, minimum)| {
            let key = match metric {
                runtime::PairMetric::Chrf2 => "translator-benchmark-metric-chrf2",
                runtime::PairMetric::AcceptancePercent => "translator-benchmark-metric-acceptance",
                runtime::PairMetric::CompletenessPercent => {
                    "translator-benchmark-metric-completeness"
                }
            };
            i18n::tr_args(
                key,
                &[
                    ("value", i18n::format_decimal(value, 1).into()),
                    ("minimum", i18n::format_count(minimum.round() as u64).into()),
                ],
            )
        })
        .collect();
    let below = i18n::tr_args(
        "translator-benchmark-below",
        &[
            ("rating", rating_label(next).into()),
            ("misses", misses.join(" · ").into()),
        ],
    );
    format!("{summary}\n{below}")
}

/// The model's licence with the download, with a link when it has one.
fn licence_notice(ui: &mut egui::Ui, licence: &runtime::Licence) {
    ui.horizontal_wrapped(|ui| {
        let text = match localized_licence_terms(licence) {
            Some(terms) => i18n::tr_args(
                "translator-licence-label-terms",
                &[("id", licence.id.as_str().into()), ("terms", terms.into())],
            ),
            None => i18n::tr_args(
                "translator-licence-label",
                &[("id", licence.id.as_str().into())],
            ),
        };
        ui.label(dim(&text));
        if let Some(url) = &licence.url {
            ui.hyperlink_to(i18n::tr("translator-licence-terms-link"), url);
        }
    });
}

fn can_download(entry: &CatalogueEntry, hardware: &Hardware, cpu_only: bool) -> bool {
    entry.match_hardware(hardware, cpu_only).fit != Fit::WontFit
}

fn download_progress(ctl: &Ctl, progress: runtime::DownloadProgress) -> ControlFlow<()> {
    ctl.set_progress(
        usize::try_from(progress.received).unwrap_or(usize::MAX),
        usize::try_from(progress.total).unwrap_or(usize::MAX),
    );
    if ctl.cancelled() {
        ControlFlow::Break(())
    } else {
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests;
