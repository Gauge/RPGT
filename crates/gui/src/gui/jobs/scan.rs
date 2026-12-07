//! Library refresh, game scanning, and translator/model discovery workers.
//! Runs filesystem scans and endpoint probes on background threads and streams
//! updated entries back to the GUI.

use super::*;
use crate::config::Settings;

impl App {
    /// Refresh the library on a background worker.
    pub(in crate::gui) fn refresh_library(&mut self) {
        if let Some(ctl) = &self.library_ctl {
            self.library_dirty = true;
            ctl.cancel_trigger()();
            return;
        }
        self.library_dirty = false;
        self.library_progress = Some((0, 0));
        self.library_error = None;
        let cfg = self.cfg.clone();
        let pairs = self.pairs.clone();
        let tx = self.tx.clone();
        let ctl = Ctl::default();
        self.library_ctl = Some(ctl.clone());
        std::thread::spawn(move || {
            let mut log = |line: &str| {
                let _ = tx.send(Msg::Line(line.to_owned()));
            };
            if let Err(error) = crate::platform::lower_thread_priority() {
                log(&format!(
                    "could not lower library refresh priority: {error}"
                ));
            }
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                refresh_entries(&cfg, &pairs, &tx, &ctl, &mut log)
            }));
            let _ = tx.send(Msg::LibraryDone(
                result.map_err(|_| i18n::tr("game-error-library-panicked")),
            ));
        });
    }

    pub(in crate::gui) fn scan_selected(&mut self) {
        self.refresh_library();
    }
}

pub(super) fn translating(jobs: &std::collections::HashMap<PathBuf, GameJob>, path: &Path) -> bool {
    jobs.get(path)
        .is_some_and(|job| job.kind == JobKind::Translate)
}

/// A refresh that read the disk before Translate recorded its start must not
/// take the game out of Translated.
pub(super) fn keep_started(entry: &mut Entry, shown: &Entry) {
    entry.started |= shown.started;
    entry.last_started = entry.last_started.max(shown.last_started);
}

pub(in crate::gui) fn refresh_entries(
    cfg: &Settings,
    pairs: &std::collections::HashMap<PathBuf, (String, String)>,
    tx: &Sender<Msg>,
    ctl: &Ctl,
    log: &mut dyn FnMut(&str),
) {
    let mut entries = library::discover(cfg);
    for (entry, _) in &mut entries {
        let saved = cache::game_key(&entry.path)
            .ok()
            .and_then(|key| cfg.game(&key));
        let pair = pairs.get(&entry.path).cloned().or_else(|| {
            saved
                .filter(|g| g.source_language.is_some() || g.target_language.is_some())
                .map(|g| {
                    (
                        g.source_language.clone().unwrap_or_default(),
                        g.target_language
                            .clone()
                            .unwrap_or_else(|| flow::target_language(cfg)),
                    )
                })
        });
        if let Some((source, target)) = pair {
            if !source.trim().is_empty() && !source.eq_ignore_ascii_case("auto") {
                match flow::game_source_language(cfg, Some(&source), &entry.path) {
                    Ok(source) => entry.source = source,
                    Err(error) => log(&format!(
                        "could not read the source language for {}: {error:#}",
                        entry.path.display()
                    )),
                }
            }
            if !target.trim().is_empty() {
                entry.target.clone_from(&target);
                let copy = workdir::copy_path_for(&entry.path, &target);
                entry.copy = workdir::has_target_copy(&copy, &entry.path, &target).then_some(copy);
            }
        }
    }
    let _ = tx.send(Msg::Library(
        entries.iter().map(|(entry, _)| entry.clone()).collect(),
    ));
    library::check_progress(entries, cfg, ctl, |update| {
        let message = match update {
            library::CheckUpdate::Count(done, total) => Msg::LibraryProgress(done, total),
            library::CheckUpdate::Game(entry) => Msg::EntryProgress(entry),
            library::CheckUpdate::Error(error) => {
                log(&error);
                return;
            }
        };
        let _ = tx.send(message);
    });
}

pub(in crate::gui) fn scan_on_worker(
    g: &crate::detect::Game,
    cfg: &Settings,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
) -> Result<ScanInfo, String> {
    if ctl.cancelled() {
        return Err("scan cancelled".into());
    }
    if !crate::engine::can_scan(g) {
        return Err(format!("Unsupported engine: {}", g.engine));
    }
    ctl.stage("Scanning game data");
    flow::take_in_translation_files(g, cfg, log);
    let source =
        flow::effective_source_language(cfg, None, &g.path).map_err(|e| format!("{e:#}"))?;
    if source.is_none() {
        log(flow::SOURCE_NOT_DETECTED);
    }
    let target = flow::target_language(cfg);
    let mut positions = None;
    let progress = library::measure_and_retain(g, cfg, source.as_deref(), &target, ctl, |scan| {
        positions = Some(std::sync::Arc::new(editor::Sources::remember(scan)));
    })
    .map_err(|e| e.to_string())?;
    Ok(ScanInfo {
        positions,
        path: g.path.clone(),
        source,
        target,
        translated_title: progress.title,
        unique: progress.total,
        cached: progress.translated,
        pending: progress.total.saturating_sub(progress.translated),
        refused: progress.refused,
        unscanned: progress.unscanned,
        tokens: progress.tokens,
        sections: progress.sections,
    })
}

pub(in crate::gui) fn refresh_after_translate(
    g: &crate::detect::Game,
    cfg: &Settings,
    tx: &Sender<Msg>,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
) {
    match scan_on_worker(g, cfg, log, ctl) {
        Ok(scan) => {
            let _ = tx.send(Msg::Scan(scan));
        }
        Err(e) => log(&format!("could not refresh the scan after injection: {e}")),
    }
}

/// One game folder, detected on the worker (detection touches the disk, and a
/// cold Steam library of 105 folders is not instant).
pub(super) fn detect_on_worker(path: &Path) -> Result<crate::detect::Game, String> {
    crate::detect::Game::detect(&path.display().to_string()).map_err(|e| e.to_string())
}

impl App {
    /// Show the last successful discovery while the live request runs.
    pub(in crate::gui) fn load_model_choices(&mut self) {
        let base = provider::normalize_base(self.cfg.connection.api_url.as_deref().unwrap_or(""));
        self.models = provider::cached_models(&base);
        self.models_at = base;
    }

    pub(in crate::gui) fn refresh_models(&mut self) {
        let cfg = if self.translator.connecting {
            match self.draft_endpoint_settings() {
                Ok(cfg) => cfg,
                Err(error) => {
                    self.settings_error = Some(error);
                    return;
                }
            }
        } else if matches!(
            config::translator(&self.cfg),
            Ok(config::Translator::Endpoint)
        ) {
            self.cfg.clone()
        } else {
            return;
        };
        let base = provider::normalize_base(cfg.connection.api_url.as_deref().unwrap_or(""));
        if base.is_empty() {
            return;
        }
        if self.models_at != base {
            self.models = provider::cached_models(&base);
            self.models_at.clone_from(&base);
        }
        self.model_list_request += 1;
        self.model_list_pending = true;
        self.model_list_error = None;
        let request = self.model_list_request;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let result = provider::refresh_models(&cfg).map_err(|error| error.to_string());
            let _ = tx.send(Msg::Models {
                request,
                base,
                result,
            });
        });
    }

    pub(in crate::gui) fn probe(&mut self) {
        let cfg = self.cfg_form();
        self.model_list_error = None;
        self.spawn(JobKind::Probe, move |tx, _ctl, log| {
            let prof = provider::probe_configured(&cfg, log).map_err(|error| error.to_string())?;
            if prof.base.is_empty() {
                return Err(config::NO_ENDPOINT.into());
            }
            if !prof.probed_ok {
                return Err(format!("{} did not answer", prof.base));
            }
            let _ = tx.send(Msg::EndpointReady);
            let thinks = match prof.thinking {
                Some(true) => "thinks",
                Some(false) => "does not think",
                None => "thinking unknown",
            };
            Ok(format!("{} · {} · {thinks}", prof.dialect, prof.model))
        });
    }
}
