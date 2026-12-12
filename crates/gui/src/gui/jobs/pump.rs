//! Main-thread message pump and live watch/boot-report plumbing.
//! Drains worker messages each frame, updates live titles, and applies ready
//! translations to running or recently closed games.

use super::*;

impl App {
    /// Take everything the workers have sent since the last frame.
    pub(in crate::gui) fn pump(&mut self, ctx: &egui::Context) {
        if let Some(editor) = &mut self.editor {
            editor.pump(ctx);
        }
        let mut update_logs = Vec::new();
        self.update
            .poll(&mut |line| update_logs.push(line.to_owned()));
        for line in update_logs {
            self.push_log(&line);
        }
        self.finish_copy_work();
        let mut received: Vec<_> = self.rx.try_iter().map(|msg| (None, msg)).collect();
        for (path, job) in self.game_jobs.iter().chain(&self.launch_jobs) {
            received.extend(job.messages.try_iter().map(|msg| (Some(path.clone()), msg)));
        }
        let mut cleared_game: Option<PathBuf> = None;
        for (game, m) in received {
            match m {
                Msg::Line(l) => self.push_log(&l),
                Msg::SettingsProblem(error) => self.settings_error = Some(error),
                Msg::LibraryFolderChecked(raw, result) => self.finish_library_folder(raw, result),
                Msg::BootReport {
                    path,
                    report,
                    exited,
                } => self.boot_report(&path, report, exited),
                Msg::ModeKept(path, before, error) => {
                    // The toggle goes back.
                    self.save_mode(&path, before);
                    self.play_after_switch.remove(&path);
                    self.report_problem(
                        self.entries.iter().find(|entry| entry.path == path),
                        &format!("could not switch the working copy's translation mode: {error}"),
                    );
                }
                Msg::OutsideChanges(path, changes) => self.outside_changes(path, changes),
                Msg::ExistingMode(path, copy) => {
                    if crate::game_mode::recorded(&self.cfg, &path).is_none() {
                        self.save_game_copy(&path, copy);
                    }
                }
                Msg::GameCleared(path, source, target) => {
                    cleared_game = Some(path.clone());
                    self.invalidate_pair_disk();
                    let pair = PairKey::new(path.clone(), &source, &target);
                    self.untranslated.retain(|key, _| *key != pair);
                    self.editor_undo.retain(|key, _| *key != pair);
                    if let Some(entry) = self.entries.iter_mut().find(|e| e.path == path) {
                        entry.started = false;
                        entry.last_started = None;
                        entry.progress = None;
                    }
                    if self.scan.as_ref().is_some_and(|scan| scan.path == path) {
                        self.scan = None;
                    }
                }
                Msg::AutoFixChanged => self.invalidate_pair_disk(),
                Msg::AutoFixError(path, error) => {
                    let row = self.entries.iter().find(|entry| entry.path == path);
                    self.report_problem(
                        row,
                        &format!("{} failed: {error}", JobKind::AutoFix.label()),
                    );
                    if self
                        .selected_entry()
                        .is_some_and(|entry| entry.path == path)
                    {
                        self.error = Some((error.clone(), JobKind::AutoFix));
                        self.error_details = false;
                    }
                    self.game_errors.insert(path, (error, JobKind::AutoFix));
                }
                Msg::HandedDone(path, done) => self.handed_done = Some((path, done)),
                Msg::TranslationReady(request) => {
                    if let Some(path) = game {
                        self.pending_injections.insert(path, *request);
                    }
                }
                Msg::LibraryProgress(done, total) => self.library_progress = Some((done, total)),
                Msg::LibraryDone(result) => {
                    self.library_progress = None;
                    self.library_ctl = None;
                    if let Err(error) = result {
                        self.report_problem(None, &error);
                        self.library_error = Some(error);
                    }
                }
                Msg::Library(entries) if !self.library_dirty => {
                    // A re-list must not lose the game someone is looking at, so
                    // the selection is kept by path rather than by index.
                    let keep = self
                        .selected
                        .and_then(|i| self.entries.get(i))
                        .map(|e| e.path.clone());
                    let previous: std::collections::HashMap<_, _> = self
                        .entries
                        .iter()
                        .map(|entry| (entry.path.as_path(), entry))
                        .collect();
                    self.entries = entries
                        .into_iter()
                        .map(|mut entry| {
                            if let Some(old) = previous.get(entry.path.as_path()) {
                                if old.source == entry.source && old.target == entry.target {
                                    entry.progress.clone_from(&old.progress);
                                }
                                if translating(&self.game_jobs, &entry.path) {
                                    keep_started(&mut entry, old);
                                }
                            }
                            entry
                        })
                        .collect();
                    self.selected = keep
                        .as_ref()
                        .and_then(|p| self.entries.iter().position(|e| &e.path == p));
                }
                Msg::Library(_) => {}
                Msg::Scan(info) => {
                    if let Some(entry) = self.entries.iter_mut().find(|e| e.path == info.path) {
                        entry.source.clone_from(&info.source);
                        entry.target.clone_from(&info.target);
                        entry.progress = Some(library::Progress {
                            total: info.unique,
                            translated: info.cached,
                            title: info.translated_title.clone(),
                            refused: info.refused,
                            unscanned: info.unscanned,
                            tokens: info.tokens.clone(),
                            sections: info.sections.clone(),
                        });
                    }
                    if self
                        .selected_entry()
                        .is_some_and(|entry| entry.path == info.path)
                    {
                        if self.source.trim().is_empty() || self.source.eq_ignore_ascii_case("auto")
                        {
                            if let Some(src) = &info.source {
                                self.source = display_language(src);
                            }
                        }
                        self.scan = Some(info);
                    }
                }
                Msg::EntryProgress(mut entry) if !self.library_dirty => {
                    let entry_path = entry.path.clone();
                    let detected_source = entry.source.clone();
                    if let Some(current) = self.entries.iter_mut().find(|e| e.path == entry_path) {
                        if translating(&self.game_jobs, &entry_path) {
                            keep_started(&mut entry, current);
                        }
                        *current = *entry;
                    }
                    if self
                        .selected_entry()
                        .is_some_and(|selected| selected.path == entry_path)
                        && (self.source.trim().is_empty()
                            || self.source.eq_ignore_ascii_case("auto"))
                    {
                        if let Some(src) = detected_source {
                            self.source = display_language(&src);
                        }
                    }
                }
                Msg::EntryProgress(_) => {}
                Msg::LibraryTitle(path, title) => {
                    if let Some(entry) = self.entries.iter_mut().find(|e| e.path == path) {
                        let progress = entry.progress.get_or_insert_with(Default::default);
                        progress.title = Some(title.clone());
                    }
                    if let Some(scan) = self.scan.as_mut().filter(|scan| scan.path == path) {
                        scan.translated_title = Some(title);
                    }
                }
                Msg::Untranslated(pair, left) => {
                    self.untranslated.insert(pair, left);
                }
                Msg::DataSize(size) => self.data_size = Some(size),
                Msg::Hardware(hardware) => self.set_detected_hardware(hardware),
                Msg::Local(services) => self.translator.local = Some(services),
                Msg::ConnectionSelected(changes) => self.apply_connection(changes),
                Msg::ConnectionModels(id, models) => {
                    self.translator.online_connections.insert(id.clone());
                    self.translator.connection_models.insert(id, models);
                }
                Msg::PickerAvailability(available) => {
                    self.picker_available = Some(available);
                }
                Msg::FolderPicked(path) => {
                    self.picking_folder = false;
                    if let Some(path) = path {
                        self.start_library_folder(path.to_string_lossy().into_owned(), ctx);
                    }
                }
                Msg::GgufPicked(path) => {
                    self.picking_gguf = false;
                    if let Some(path) = path {
                        self.translator.own.input = path.to_string_lossy().into_owned();
                        self.start_add_model();
                    }
                }
                Msg::EndpointReady => {
                    self.translator.tested = true;
                    if !self.translator.connecting {
                        self.load_model_choices();
                    }
                }
                Msg::ConnectionSaved(changes) => {
                    if let Ok(Some(profile)) = config::active_connection(&changes.clone().into()) {
                        self.translator.online_connections.insert(profile.id);
                    }
                    self.translator.connecting = false;
                    self.api_key.clear();
                    self.apply_connection(changes);
                    self.translator.tested = true;
                }
                Msg::NetworkScan(result, cancelled) => {
                    self.translator.scan = None;
                    match result {
                        Ok(services) if !cancelled || !services.is_empty() => {
                            self.translator.scan_results = Some(services);
                        }
                        Ok(_) => {}
                        Err(error) => self.translator.scan_error = Some(error),
                    }
                }
                Msg::Speed(speed) => self.translator.last_speed = Some(speed),
                Msg::TranslationNotice(path, notice) => match notice {
                    Some(notice) => {
                        self.translation_notices.insert(path, notice);
                    }
                    None => {
                        self.translation_notices.remove(&path);
                    }
                },
                Msg::Models {
                    request,
                    base,
                    result,
                } if request == self.model_list_request => {
                    self.model_list_pending = false;
                    match result {
                        Ok(models) => {
                            self.models = models;
                            self.models_at = base;
                        }
                        Err(error) => self.model_list_error = Some((base, error)),
                    }
                }
                Msg::Models { .. } => {}
                Msg::Launched {
                    process,
                    game,
                    path,
                    watch,
                } => {
                    // The game is recorded first: Auto fix starts with the
                    // watch and needs the running copy.
                    if watch.is_some() {
                        self.stop_watch();
                    }
                    self.boot_reports.remove(process.copy());
                    let process = FollowedGame::start(path.clone(), process, self.tx.clone());
                    self.running.push(Running {
                        game,
                        path: path.clone(),
                        process,
                    });
                    if let Some(watch) = watch {
                        self.start_watch(path, *watch);
                    }
                }
                Msg::Done(kind, result) => {
                    if let Some(path) = game {
                        if kind == JobKind::Translate {
                            self.handed_done = None;
                        }
                        if kind == JobKind::Launch {
                            self.launch_jobs.remove(&path)
                        } else {
                            self.game_jobs.remove(&path)
                        };
                        if matches!(kind, JobKind::Translate | JobKind::AutoFix) {
                            self.release_unused_server();
                        }
                        if kind == JobKind::Switch {
                            let before = self.switching.remove(&path);
                            let play = self.play_after_switch.remove(&path);
                            match (&result, before) {
                                (Err(_), Some(before)) => {
                                    // The switch failed: the toggle goes back.
                                    self.save_mode(&path, before);
                                }
                                (Ok(_), _)
                                    if play
                                        && self
                                            .selected_entry()
                                            .is_some_and(|entry| entry.path == path) =>
                                {
                                    self.play_after_switch.insert(path.clone());
                                }
                                _ => {}
                            }
                        }
                        let selected = self
                            .selected_entry()
                            .is_some_and(|entry| entry.path == path);
                        let refresh_path = path.clone();
                        match result {
                            Ok(summary) => {
                                if kind == JobKind::Inject {
                                    self.retry_injections.remove(&path);
                                }
                                self.push_log(&format!("{}: {summary}", kind.past()));
                            }
                            Err(error) => {
                                let row = self.entries.iter().find(|entry| entry.path == path);
                                self.report_problem(
                                    row,
                                    &format!("{} failed: {error}", kind.label()),
                                );
                                if selected {
                                    self.error = Some((error.clone(), kind));
                                    self.error_details = false;
                                }
                                self.game_errors.insert(path, (error, kind));
                            }
                        }
                        // Even a failed run may have saved answers before it
                        // stopped, so recompute this game's row from the cache.
                        // Auto fix batches run every few seconds while the game
                        // plays; the row is recomputed once its session ends.
                        if kind != JobKind::AutoFix {
                            self.refresh_game(refresh_path);
                        }
                        continue;
                    }
                    self.job = None;
                    self.ctl = None;
                    self.cancel = None;
                    self.started = None;
                    if kind == JobKind::Download {
                        let model = self.translator.download.take();
                        self.translator.failed_download = model.filter(|_| result.is_err());
                    }
                    if kind == JobKind::AddModel {
                        self.translator.own.refresh();
                        if result.is_ok() {
                            self.translator.own.input.clear();
                        }
                    }
                    match result {
                        Ok(summary) => {
                            if kind == JobKind::ClearCache {
                                self.scan = None;
                            }
                            self.push_log(&format!("{}: {summary}", kind.past()));
                            // Cached strings and a new working copy both move a
                            // game between the two groups, so refresh that game
                            // from disk without rescanning the whole library.
                            if matches!(
                                kind,
                                JobKind::Translate
                                    | JobKind::ClearCache
                                    | JobKind::Launch
                                    | JobKind::Rebuild
                            ) {
                                let target_game = if kind == JobKind::ClearCache {
                                    cleared_game
                                        .take()
                                        .or_else(|| self.selected_entry().map(|e| e.path.clone()))
                                } else {
                                    self.selected_entry().map(|e| e.path.clone())
                                };
                                if let Some(path) = target_game {
                                    self.refresh_game(path);
                                } else {
                                    self.refresh_library();
                                }
                            }
                        }
                        Err(e) => {
                            let game = matches!(
                                kind,
                                JobKind::Translate
                                    | JobKind::Scan
                                    | JobKind::Inject
                                    | JobKind::Launch
                                    | JobKind::ClearCache
                                    | JobKind::Rebuild
                            )
                            .then(|| self.selected_entry())
                            .flatten();
                            self.report_problem(game, &format!("{} failed: {e}", kind.label()));
                            self.error = Some((e, kind));
                            self.error_details = false;
                        }
                    }
                }
            }
        }
        // Play pressed during a switch starts the game once the switch ends.
        if let Some(path) = self.selected_entry().map(|entry| entry.path.clone()) {
            if self.play_after_switch.contains(&path)
                && !self.switching.contains_key(&path)
                && !self.copy_work.contains_key(&path)
            {
                self.play_after_switch.remove(&path);
                self.play_selected();
            }
        }
        self.finish_auto_fix_io();
        self.update_auto_fix_config(false);
        self.apply_ready_translations();
        self.apply_live_titles();
        if let Some(job) = self
            .active_game_job_mut()
            .filter(|job| job.kind == JobKind::Translate)
        {
            job.progress
                .observe(std::time::Instant::now(), &job.ctl.snapshot());
        }
        if self.phase == JobKind::Translate && self.job == Some(JobKind::Translate) {
            let snapshot = self.snapshot();
            self.run_progress
                .observe(std::time::Instant::now(), &snapshot);
        }
        if self.library_dirty && self.library_progress.is_none() {
            self.refresh_library();
        }
        // A job's bar and a running game's clock only move if the window is
        // asked to draw again; egui would otherwise sleep until the next click.
        if self.busy()
            || self.library_progress.is_some()
            || !self.running.is_empty()
            || self.watch.is_some()
            || self.auto_fix_io.is_some()
            || self.auto_fix.is_some()
            || (self.translator.hardware.is_some() && self.translator.local.is_none())
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }

    /// Refresh a single game's library entry on a background worker without
    /// re-discovering the rest of the library.
    pub(in crate::gui) fn refresh_game(&mut self, path: PathBuf) {
        let cfg = self.cfg.clone();
        let pairs = self.pairs.clone();
        let tx = self.tx.clone();
        let unique_started = library::unique_started_name(&path, self.entries.iter());
        let previous = self
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .map(|entry| {
                (
                    entry.source.clone(),
                    entry.target.clone(),
                    entry.progress.clone(),
                )
            });
        std::thread::spawn(move || {
            let log = |line: &str| {
                let _ = tx.send(Msg::Line(line.to_owned()));
            };
            if let Err(error) = crate::platform::lower_thread_priority() {
                log(&format!(
                    "could not lower library refresh priority: {error}"
                ));
            }
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut discovered = library::discover_game(&path, &cfg, unique_started);
                {
                    let entry = &mut discovered.0;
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
                                        .unwrap_or_else(|| flow::target_language(&cfg)),
                                )
                            })
                    });
                    if let Some((source, target)) = pair {
                        if !source.trim().is_empty() && !source.eq_ignore_ascii_case("auto") {
                            match flow::game_source_language(&cfg, Some(&source), &entry.path) {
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
                            entry.copy = workdir::has_target_copy(&copy, &entry.path, &target)
                                .then_some(copy);
                        }
                    }
                    if let Some((old_source, old_target, old_progress)) = previous {
                        if old_source == entry.source && old_target == entry.target {
                            entry.progress = old_progress;
                        }
                    }
                }
                let _ = tx.send(Msg::EntryProgress(Box::new(discovered.0.clone())));
                let ctl = Ctl::default();
                library::check_progress(vec![discovered], &cfg, &ctl, |update| match update {
                    library::CheckUpdate::Game(entry) => {
                        let _ = tx.send(Msg::EntryProgress(entry));
                    }
                    library::CheckUpdate::Error(error) => log(&error),
                    library::CheckUpdate::Count(_, _) => {}
                });
            }));
        });
    }

    /// Show a running Translate's title answer and live line progress as soon
    /// as they arrive, so Library rows update in real time.
    fn apply_live_titles(&mut self) {
        let updates: Vec<_> = self
            .game_jobs
            .iter()
            .filter(|(_, job)| job.kind == JobKind::Translate)
            .map(|(path, job)| {
                (
                    path.clone(),
                    job.base_translated,
                    job.base_total,
                    job.ctl.snapshot(),
                )
            })
            .collect();
        for (path, base_translated, base_total, snapshot) in updates {
            let (sec_done, sec_total): (usize, usize) = snapshot
                .sections
                .progress
                .iter()
                .fold((0, 0), |(d, t), r| (d + r.done.min(r.total), t + r.total));
            let (live_translated, live_total) = if sec_total > 0 {
                (sec_done, sec_total)
            } else {
                let translated = base_translated.saturating_add(snapshot.translated);
                let total = base_total
                    .max(base_translated.saturating_add(snapshot.pending))
                    .max(translated);
                (translated, total)
            };
            if let Some(entry) = self.entries.iter_mut().find(|entry| entry.path == path) {
                let progress = entry.progress.get_or_insert_with(Default::default);
                if let Some(title) = snapshot.title.as_deref() {
                    if progress.title.as_deref() != Some(title) {
                        progress.title = Some(title.to_owned());
                    }
                }
                if sec_total > 0 {
                    progress.sections = snapshot.sections.clone();
                }
                if live_total > 0
                    && (sec_total > 0 || snapshot.translated > 0 || snapshot.pending > 0)
                {
                    progress.total = live_total;
                    progress.translated = live_translated.min(live_total);
                    progress.unscanned = false;
                }
            }
            if let Some(scan) = self.scan.as_mut().filter(|scan| scan.path == path) {
                if let Some(title) = snapshot.title {
                    scan.translated_title = Some(title);
                }
                if sec_total > 0 {
                    scan.sections = snapshot.sections;
                }
                if live_total > 0
                    && (sec_total > 0 || snapshot.translated > 0 || snapshot.pending > 0)
                {
                    scan.unique = live_total;
                    scan.cached = live_translated.min(live_total);
                    scan.pending = live_total.saturating_sub(scan.cached);
                    scan.unscanned = false;
                }
            }
        }
    }

    /// Start the screen-text collector for a game this window is launching.
    pub(in crate::gui) fn start_watch(&mut self, path: PathBuf, watch: WatchLaunch) {
        let WatchLaunch {
            auto_fix,
            game_key,
            capture,
            session: started,
            src,
            tgt,
        } = watch;
        match started {
            Ok(session) => {
                // A saved toggle can arrive while the launch worker is out.
                // Use that explicit choice rather than the Play snapshot.
                let auto_fix = game_key
                    .as_deref()
                    .and_then(|key| self.cfg.game(key))
                    .and_then(|settings| settings.auto_fix)
                    .unwrap_or(auto_fix);
                let key = PairKey::new(path.clone(), &src, &tgt);
                self.watch = Some(WatchState {
                    path,
                    auto_fix,
                    session,
                    capture,
                    key,
                });
                self.start_auto_fix();
            }
            Err(e) => self.report_problem(
                self.entries.iter().find(|entry| entry.path == path),
                &format!("monitor could not start: {e}"),
            ),
        }
    }

    /// Stop the monitor. Reading the last of its feed and taking its plugin
    /// out of the working copy happen on a thread.
    pub(in crate::gui) fn stop_watch(&mut self) {
        let Some(mut watch) = self.watch.take() else {
            return;
        };
        self.cancel_auto_fix_restart(&watch.path);
        struct FinishedMonitoring(Option<auto_fix::AutoFixSignal>);
        impl Drop for FinishedMonitoring {
            #[allow(
                clippy::disallowed_methods,
                reason = "The monitor worker waits for Auto fix to close its readers"
            )]
            fn drop(&mut self) {
                if let Some(signal) = &self.0 {
                    let (drained, done) = channel();
                    signal.send(auto_fix::AutoFixCommand::GameClosed(drained));
                    let _ = done.recv();
                }
            }
        }
        let finished = FinishedMonitoring(self.auto_fix_game_closing(&watch.path));
        let path = watch.path.clone();
        let game = self.game_ref(&path);
        let tx = self.tx.clone();
        let access = self.auto_fix_access.clone();
        let game_path = path.clone();
        let work = std::thread::spawn(move || {
            let _access = access.job(Some(game_path), None);
            // Keep copy work registered until the final Auto fix reads close.
            let _finished = finished;
            let problem = |line: String| {
                crate::activity::problem(Some(&game), crate::activity::Severity::Error, &line, "");
                let _ = tx.send(Msg::Line(line));
            };
            if let Err(error) = watch.capture.stop() {
                problem(format!("could not disable the monitor: {error:#}"));
            }
            match watch.session.finish() {
                // The measurement is on disk for the coverage report and
                // Activity; the game page no longer holds it in memory, because
                // the tile that showed it became "Auto fixed".
                Ok(measurement) => {
                    let _ = tx.send(Msg::Line(measurement.summary()));
                    observe::compact_all_in_background();
                }
                Err(error) => problem(format!("could not finish the coverage session: {error:#}")),
            }
        });
        self.copy_work.insert(path, work);
    }

    /// Release the games whose short working-copy work has finished. Runs
    /// before the messages are read, so what that work sent is handled in the
    /// same frame, before anything else uses the copy.
    fn finish_copy_work(&mut self) {
        let selected = self.selected_entry().map(|entry| entry.path.clone());
        let finished: Vec<_> = self
            .copy_work
            .iter()
            .filter(|(_, work)| work.is_finished())
            .map(|(path, _)| path.clone())
            .collect();
        for path in finished {
            self.copy_work.remove(&path);
            if selected.as_ref() != Some(&path) {
                self.play_after_switch.remove(&path);
            }
        }
    }

    /// What the game's error log says now. With the last report the game has
    /// exited: `Play` comes back and the collector stops with it.
    pub(super) fn boot_report(&mut self, path: &Path, report: runner::BootReport, exited: bool) {
        let Some(index) = self.running.iter().position(|game| game.path == path) else {
            return;
        };
        let running = &self.running[index];
        let copy = running.process.copy.clone();
        if self
            .boot_reports
            .get(&copy)
            .is_none_or(|previous| previous.problems != report.problems)
        {
            crate::activity::game_boot_problems(
                &crate::activity::GameRef {
                    path: path.to_owned(),
                    title: running.game.clone(),
                },
                &copy,
                &report,
            );
        }
        self.boot_reports.insert(copy, report);
        if exited {
            let running = self.running.remove(index);
            if self.watch.as_ref().is_some_and(|watch| watch.path == path) {
                self.stop_watch();
            }
            self.push_log(&format!(
                "{} exited (pid {})",
                running.game, running.process.pid
            ));
            let played = self.entries.iter().find(|entry| entry.path == path);
            if played.is_some_and(|entry| entry.engine == crate::engine::EngineKind::Unity) {
                // Playing is what finds its lines.
                self.scan = None;
                self.refresh_library();
            }
        }
    }

    pub(super) fn apply_ready_translations(&mut self) {
        if self.job.is_some() || self.editor_working() {
            return;
        }
        let ready: Vec<_> = self
            .pending_injections
            .keys()
            .filter(|path| {
                !self.game_jobs.contains_key(*path)
                    && !self.copy_work.contains_key(*path)
                    && !self.launch_jobs.contains_key(*path)
                    && !self.running.iter().any(|running| &running.path == *path)
                    && self
                        .auto_fix_io
                        .as_ref()
                        .is_none_or(|job| job.path != **path)
                    && self
                        .auto_fix
                        .as_ref()
                        .is_none_or(|active| active.path != **path)
            })
            .cloned()
            .collect();
        for path in ready {
            let Some(request) = self.pending_injections.remove(&path) else {
                continue;
            };
            self.retry_injections.insert(path.clone(), request.clone());
            self.spawn_game(path.clone(), JobKind::Inject, move |tx, ctl, log| {
                let game = detect_on_worker(&path)?;
                let report = request
                    .when_closed(&game, false, log, &ctl)
                    .map_err(|error| format!("{error:#}"))?
                    .expect("launch stays blocked by the injection job");
                let _ = tx.send(Msg::TranslationNotice(path.clone(), report.notice.clone()));
                refresh_after_translate(&game, &request.cfg, &tx, log, &ctl);
                Ok(format!(
                    "injected {} strings into {} file(s) at {}",
                    format_count(report.applied),
                    format_count(report.files),
                    report.workdir.display()
                ))
            });
        }
    }
}
