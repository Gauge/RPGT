//! Launching translated copies and following running game processes.
//! Tracks child process output, link checks on exit, and working-copy updates
//! queued while a game is open.

use super::*;

/// A launched game, held by a thread of its own: its error log is read again
/// every second, and once more with the link check after it exits, which the
/// window must not wait for.
pub(in crate::gui) struct FollowedGame {
    pub copy: PathBuf,
    pub pid: u32,
    pub live: Option<pipeline::LiveProgress>,
    pub(super) stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) thread: std::thread::Thread,
}

impl FollowedGame {
    pub(super) fn start(path: PathBuf, mut process: runner::RunningGame, tx: Sender<Msg>) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};
        let (copy, pid) = (process.copy().to_owned(), process.pid());
        let live = process.live_progress();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut next_report = Instant::now();
            loop {
                if stopping.swap(false, Ordering::Relaxed) {
                    process.stop();
                }
                let exited = !process.is_running();
                if exited || Instant::now() >= next_report {
                    next_report = Instant::now() + Duration::from_secs(1);
                    // The game must always be reported as exited, even when
                    // its log cannot be read.
                    let report =
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| process.report()))
                            .unwrap_or_else(|_| {
                                Err(anyhow::anyhow!("reading it stopped unexpectedly"))
                            })
                            .unwrap_or_else(|error| {
                                let mut report = runner::BootReport::default();
                                report.problems.push(i18n::tr_args(
                                    "game-error-read-boot-log",
                                    &[("error", format!("{error:#}").into())],
                                ));
                                report
                            });
                    let message = Msg::BootReport {
                        path: path.clone(),
                        report,
                        exited,
                    };
                    if tx.send(message).is_err() || exited {
                        break;
                    }
                }
                std::thread::park_timeout(Duration::from_millis(100));
            }
        });
        Self {
            copy,
            pid,
            live,
            stop,
            thread: thread.thread().clone(),
        }
    }

    pub(in crate::gui) fn stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.thread.unpark();
    }
}

impl App {
    /// Launch. A game with no working copy gets one first — a straight copy of
    /// the untouched original into the translation directory — so `Play` means
    /// "let me see this game" whether or not anything has been translated. The
    /// original folder is never launched (it still holds only source text) and
    /// never written.
    pub(in crate::gui) fn play_selected(&mut self) {
        if self.playing_this() || self.selected_entry().is_none() {
            return;
        }
        let gamescope = self.gamescope_for_launch();
        let gamescope_fullscreen = self.gamescope_fullscreen && gamescope;
        let Some(entry) = self.selected_entry() else {
            return;
        };
        let path = entry.path.clone();
        let complete = self.selected_progress(entry).is_some_and(|p| p.complete());
        let game = entry.name.clone();
        let proton = self.proton.clone();
        let cfg = self.cfg_form();
        // Auto fix needs the screen monitor and turns it on for the session.
        let translated = self
            .selected_progress(entry)
            .is_some_and(|p| p.translated > 0);
        let auto_fix = self.auto_fix_on(entry, translated);
        let monitor = self.monitor || auto_fix;
        // Start loading a Self Host model and warming the session's ScanMemo
        // immediately when Play is pressed, so both overlap with preparing
        // and launching the game.
        if auto_fix {
            self.prewarm_auto_fix();
            if entry.engine.caps().observer {
                self.prewarm_auto_fix_scan(&path, &cfg, self.selected_source(entry));
            }
        }
        #[cfg(test)]
        let scan_gate = self.scan_gate.clone();
        let translating = self
            .active_game_job()
            .is_some_and(|job| job.kind == JobKind::Translate);
        // The monitor outlives this job and its channel.
        let monitor_log = self.tx.clone();
        let translator = crate::engine::unity::session::Translator {
            source: cfg.translation.source_language.clone(),
            target: cfg.translation.target_language.clone(),
            guests: self.translate_guests.clone(),
            session: self.translator.session.clone(),
            hardware: self.translator.hardware.clone(),
        };
        let translating_gpu = match self.active_translation_device() {
            Some(crate::activity::TranslatorDevice::Gpu { id, .. }) => id,
            _ => None,
        };
        self.spawn_game(path.clone(), JobKind::Launch, move |tx, ctl, log| {
            let tgt = flow::target_language(&cfg);
            let g = runner::detect_play_original(&path, &tgt).map_err(|e| e.to_string())?;
            if g.engine != crate::engine::EngineKind::Unity {
                runner::require_playable(&g.path).map_err(|e| e.to_string())?;
            }
            let source =
                flow::effective_source_language(&cfg, None, &g.path).map_err(|e| e.to_string())?;
            let wd = flow::prepare_for_play(
                &g,
                &cfg,
                source.as_deref(),
                complete,
                translating,
                &ctl,
                log,
            )
            .map_err(|error| format!("{error:#}"))?;
            let watch = if monitor && g.engine.caps().observer {
                let src = source.unwrap_or_else(|| {
                    log(flow::SOURCE_NOT_DETECTED);
                    String::new()
                });
                let capture = observe::Capture::start(&g, &wd).map_err(|e| e.to_string())?;
                Some((capture, src, tgt))
            } else {
                None
            };
            let mut opts = runner::LaunchOptions::from_config(&cfg);
            opts.proton = (!proton.is_empty()).then_some(proton.as_str());
            opts.gamescope = gamescope;
            opts.gamescope_fullscreen = gamescope_fullscreen;
            opts.translating_gpu = translating_gpu.as_deref();
            opts.translator = Some(&translator);
            let stop = ctl.cancellation();
            opts.stop = Some(&stop);
            // From here the Play button says "Starting…" instead of naming the
            // copy, because there is nothing left of the copy to build.
            ctl.stage(if runner::needs_preparing(&wd) {
                flow::PREPARING_GAME
            } else {
                flow::STARTING_GAME
            });
            let process = match runner::launch_game(&wd, &opts, watch.as_ref().map(|w| &w.0), log) {
                Err(error) if ctl.cancelled() => return Ok(format!("{error:#}")),
                Err(error) if g.engine == crate::engine::EngineKind::Unity => {
                    return Err(format!("{error:#}"));
                }
                process => process.map_err(|e| e.to_string())?,
            };
            let pid = process.pid();
            // The collector reads the whole game as it starts, so it starts
            // here rather than on the window's thread.
            let watch = watch.map(|(capture, src, tgt)| {
                let (feed, dir) = (
                    crate::game_store::copy_path(wd.as_ref(), observe::FEED_FILE),
                    observe::feed_dir(&g),
                );
                log(&format!(
                    "monitor: feed {} → {}",
                    feed.display(),
                    dir.display()
                ));
                #[cfg(test)]
                if let Some(gate) = &scan_gate {
                    gate();
                }
                let session = observe::start_session(
                    &feed,
                    &dir,
                    &cfg,
                    &src,
                    &tgt,
                    observe::DEFAULT_PORT,
                    move |m: &str| {
                        let _ = monitor_log.send(Msg::Line(m.to_string()));
                    },
                )
                .map_err(|error| format!("{error:#}"));
                Box::new(WatchLaunch {
                    auto_fix,
                    game_key: cache::game_key(&g.path).ok(),
                    capture,
                    session,
                    src,
                    tgt,
                })
            });
            let _ = tx.send(Msg::Launched {
                process,
                game,
                path: g.path,
                watch,
            });
            Ok(format!("launched {} (pid {pid})", g.title))
        });
    }
}

pub(super) fn queue_injection(
    game: &crate::detect::Game,
    cfg: Settings,
    stats: &pipeline::Stats,
    tx: &Sender<Msg>,
) -> Result<(), String> {
    let request = flow::PendingInjection::for_translation(game, cfg, stats)
        .map_err(|error| format!("{error:#}"))?;
    tx.send(Msg::TranslationReady(Box::new(request)))
        .map_err(|_| "The game page closed before the working copy could be updated".into())
}
