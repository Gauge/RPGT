//! Translation, rebuild, mode-switch, cache-clear, and retry job launchers.
//! Prepares per-game configuration and hands long-running pipeline work to
//! background game workers.

use super::*;

impl App {
    /// Translate, then write. There is no separate Inject button on purpose: a
    /// run that ended with cached text nobody injected is the failure a player
    /// could not see coming, so the step is not offered and cannot be skipped.
    pub(in crate::gui) fn translate_selected(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let path = entry.path.clone();
        self.untranslated.retain(|key, _| key.path != path);
        let mut cfg = self.cfg_form();
        let again = self.again;
        let session = self.translator.session.clone();
        let hardware = self.translator.hardware.clone();
        let guests = self.translate_guests.clone();
        let default_target = flow::target_language(&cfg);
        let title_targets: Vec<flow::LibraryTitleTarget> = self
            .entries
            .iter()
            .filter(|e| {
                e.is_game()
                    && !e.is_copy
                    && e.progress
                        .as_ref()
                        .and_then(|p| p.title.as_deref())
                        .is_none()
            })
            .filter_map(|e| {
                let title = library_panel::original_title(e).to_owned();
                if title.trim().is_empty() {
                    return None;
                }
                let (source_lang, target_lang) = match self.pairs.get(&e.path) {
                    Some((s, t)) => (s.clone(), t.clone()),
                    None => (
                        e.source.clone().unwrap_or_default(),
                        if e.target.is_empty() {
                            default_target.clone()
                        } else {
                            e.target.clone()
                        },
                    ),
                };
                if source_lang.is_empty() || source_lang.eq_ignore_ascii_case("auto") {
                    return None;
                }
                Some(flow::LibraryTitleTarget {
                    path: e.path.clone(),
                    title,
                    source_lang,
                    target_lang,
                })
            })
            .collect();
        // Pressing Translate starts the game for this pair: it
        // moves to the top of Translated now, while it may still be queued.
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.path == path) {
            entry.started = true;
            entry.last_started = Some(std::time::SystemTime::now());
        }
        self.spawn_game(path.clone(), JobKind::Translate, move |tx, mut ctl, log| {
            let g = detect_on_worker(&path)?;
            // Persist it before waiting for the translator. A first run whose
            // source is still undetected is marked once detection finishes.
            if let Ok(Some(src)) = flow::effective_source_language(&cfg, None, &g.path) {
                let tgt = flow::target_language(&cfg);
                if !flow::same_language(&src, &tgt) {
                    crate::pipeline::mark_started(&src, &tgt, &g, log);
                }
            }
            // Every game can request a translation independently. A single
            // turn through the translator preserves the shared endpoint's
            // concurrency limit and the managed session's one active model.
            ctl.stage("Waiting for translator");
            let Some(_turn) = guests.lock_turn_cancellable(|| ctl.cancelled()) else {
                return Ok("Stopped while waiting for translator".into());
            };
            let hardware =
                hardware.unwrap_or_else(|| std::sync::Arc::new(crate::runtime::Hardware::detect()));
            if !title_targets.is_empty() && !ctl.cancelled() {
                for (game_path, title) in flow::translate_library_titles(
                    &title_targets,
                    &cfg,
                    log,
                    &ctl,
                    Some((&session, &hardware)),
                ) {
                    let _ = tx.send(Msg::LibraryTitle(game_path, title));
                }
            }
            ctl.guests = Some(guests.clone());
            flow::enable_live_translation(&g, &cfg, &mut ctl, log)
                .map_err(|error| format!("{error:#}"))?;
            let started = std::time::Instant::now();
            let stats = flow::translate_drafts_with_session(
                &g,
                &mut cfg,
                None,
                again,
                log,
                &ctl,
                Some((&session, &hardware)),
            );
            flow::end_live_translation(&ctl);
            let stats = stats.map_err(|error| format!("{error:#}"))?;
            if stats.already_in_language() {
                refresh_after_translate(&g, &cfg, &tx, log, &ctl);
                return Ok(flow::already_in_language(&stats.target_lang));
            }
            if stats.translate_during_play {
                refresh_after_translate(&g, &cfg, &tx, log, &ctl);
                return Ok(flow::TRANSLATE_DURING_PLAY.into());
            }
            let _ = tx.send(Msg::Speed(flow::lines_per_minute(
                stats.translated,
                started.elapsed(),
            )));
            let pair = PairKey::new(g.path.clone(), &stats.source_lang, &stats.target_lang);
            let left = flow::untranslated_lines(&stats);
            if !left.is_empty() && !ctl.cancelled() {
                let _ = tx.send(Msg::Untranslated(pair, left));
            }
            queue_injection(&g, cfg, &stats, &tx)?;
            Ok(flow::summary_line(&stats))
        });
    }
}

impl App {
    pub(in crate::gui) fn rebuild_selected(&mut self) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let path = entry.path.clone();
        if self.playing(&path) {
            return;
        }
        self.confirm_rebuild = false;
        let mode = if self.replace_saves {
            workdir::CopyMode::ReplaceSaves
        } else {
            workdir::CopyMode::Rebuild
        };
        let cfg = self.cfg_form();
        self.spawn_game(path.clone(), JobKind::Rebuild, move |tx, ctl, log| {
            let game = detect_on_worker(&path)?;
            let target = flow::target_language(&cfg);
            let source = flow::effective_source_language(&cfg, None, &game.path)
                .map_err(|e| format!("{e:#}"))?;
            let copy = if let Some(source) = source {
                let report =
                    flow::inject_game_with_mode(&game, &cfg, &source, &target, mode, log, &ctl)
                        .map_err(|e| format!("{e:#}"))?;
                let _ = tx.send(Msg::TranslationNotice(path.clone(), report.notice.clone()));
                report.workdir
            } else {
                workdir::prepare_with_mode(&game, &target, &target, mode, log)
                    .map_err(|e| format!("{e:#}"))?
            };
            Ok(format!("Rebuilt {}", copy.display()))
        });
    }

    /// Switch a game's working copy to the recorded mode. The Play button
    /// says "Copying… N%" while it runs; saves are kept either way.
    pub(in crate::gui) fn switch_selected(&mut self, path: PathBuf, to_copy: bool) {
        let mut cfg = self.cfg_form();
        if to_copy {
            cfg.playing.translation_mode = Some(crate::game_mode::GameMode::GameCopy);
        } else if cfg.playing.translation_mode != Some(crate::game_mode::GameMode::ScreenOnly) {
            cfg.playing.translation_mode = Some(crate::game_mode::GameMode::LoadTime);
        }
        let game_path = path.clone();
        self.spawn_game(path.clone(), JobKind::Switch, move |tx, ctl, log| {
            let path = game_path;
            let game = detect_on_worker(&path)?;
            let source = flow::effective_source_language(&cfg, None, &game.path)
                .map_err(|e| format!("{e:#}"))?;
            let done = crate::game_mode::switch(&game, &cfg, to_copy, source.as_deref(), log, &ctl)
                .map_err(|e| format!("{e:#}"))?;
            let _ = tx.send(Msg::TranslationNotice(path.clone(), done.notice.clone()));
            let mut summary = if to_copy {
                format!(
                    "translations written into the game copy {}",
                    done.copy.display()
                )
            } else {
                format!("{} now uses load-time translation", done.copy.display())
            };
            if let Some(backup) = &done.backup {
                summary.push_str(&format!(
                    "; data files changed outside RPGT backed up to {}",
                    backup.display()
                ));
            }
            Ok(summary)
        });
        if !self.game_jobs.contains_key(&path) {
            // It could not start: the toggle goes back.
            if let Some(before) = self.switching.remove(&path) {
                self.save_mode(&path, before);
            }
        }
    }

    /// Clear translations for the selected game and its active language pair.
    /// Other games keep their translation files and cache entries.
    pub(in crate::gui) fn clear_cache(&mut self) {
        if self.busy() {
            return;
        }
        self.confirm_clear = false;
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let path = entry.path.clone();
        let cfg = self.cfg_form();
        let tgt = flow::target_language(&cfg);
        self.spawn(JobKind::ClearCache, move |tx, _ctl, log| {
            let src = flow::effective_source_language(&cfg, None, &path)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| flow::SOURCE_NOT_DETECTED.to_owned())?;
            let n = format_count(
                flow::clear_game_translations(&path, &cfg, &src, &tgt)
                    .map_err(|e| e.to_string())?,
            );
            let _ = tx.send(Msg::GameCleared(path.clone(), src.clone(), tgt.clone()));
            log(&format!(
                "cleared {n} cached translation(s) for {src} → {tgt}"
            ));
            Ok(format!("cache cleared — {n} string(s) for {src} → {tgt}"))
        });
    }

    /// The error card's Retry: the same job again, not a guess at a smaller one.
    pub(in crate::gui) fn retry(&mut self, kind: JobKind) {
        match kind {
            JobKind::Scan => self.scan_selected(),
            JobKind::Translate => self.translate_selected(),
            JobKind::AutoFix => {}
            JobKind::Inject => {
                if let Some(path) = self.selected_entry().map(|entry| entry.path.clone()) {
                    if let Some(request) = self.retry_injections.remove(&path) {
                        self.pending_injections.insert(path, request);
                        self.apply_ready_translations();
                    }
                }
            }
            JobKind::Launch => self.play_selected(),
            JobKind::Probe => self.test_active(),
            JobKind::Download => {
                let failed = self.translator.failed_download;
                if let Some(model) = failed.or_else(|| self.model_pending().ok().flatten()) {
                    self.download_model(model);
                }
            }
            JobKind::ClearCache => self.clear_cache(),
            JobKind::Rebuild => self.rebuild_selected(),
            JobKind::AddModel => self.start_add_model(),
            JobKind::Switch => {
                if let Some(entry) = self.selected_entry().cloned() {
                    let on = !self.game_copy(&entry);
                    self.set_game_copy(&entry, on, true);
                }
            }
        }
    }
}
