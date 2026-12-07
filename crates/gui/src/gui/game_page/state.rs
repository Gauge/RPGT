//! Pair disk-snapshot polling and per-game language-pair/progress resolution.
//! Keeps slow sidecar reads off the UI thread while resolving the selected
//! game's active language pair and translation progress.

use super::*;
use std::collections::HashMap;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
#[cfg(test)]
use std::sync::Mutex;
use std::sync::OnceLock;

/// The selected pair's sidecars can grow and live on slow disks. Keep the
/// last complete read while a single persistent worker refreshes it.
pub(in crate::gui) struct PairDisk {
    read: std::time::Instant,
    pub(in crate::gui) pair: PairKey,
    load_time: bool,
    pub(in crate::gui) copy_exists: bool,
    pub(super) seen: Result<(usize, crate::autofix::seen::Stretch), String>,
    pub(super) queued: Result<usize, String>,
    pub(super) recorded: Result<bool, String>,
    pub(super) file: Option<(PathBuf, bool)>,
}

struct PairDiskRequest {
    pair: PairKey,
    load_time: bool,
    unique_legacy: bool,
    reply: Sender<PairDisk>,
    ctx: egui::Context,
}

#[derive(PartialEq, Eq)]
struct PairDiskStamp {
    cache_dir: PathBuf,
    copy_path: PathBuf,
    pair_dir_exists: bool,
    copy_exists: bool,
    queue_path: Option<PathBuf>,
    queue_stamp: Option<(u64, u128)>,
    seen_path: Option<PathBuf>,
    seen_stamp: Option<(u64, u128)>,
    translation_dir_path: PathBuf,
    translation_dir_stamp: Option<(u64, u128)>,
    translation_copy_path: PathBuf,
    translation_copy_stamp: Option<(u64, u128)>,
    games_dir_stamp: Option<(u64, u128)>,
    games_sidecar_stamp: Option<(u64, u128)>,
}

struct CachedPairDisk {
    stamp: PairDiskStamp,
    seen: Result<(usize, crate::autofix::seen::Stretch), String>,
    queued: Result<usize, String>,
    recorded: Result<bool, String>,
    file: Option<(PathBuf, bool)>,
}

#[cfg(test)]
static PAIR_DISK_POLLER_SPAWNS: AtomicUsize = AtomicUsize::new(0);
#[cfg(test)]
static PAIR_DISK_PARSES: OnceLock<Mutex<HashMap<PathBuf, usize>>> = OnceLock::new();

#[allow(
    clippy::disallowed_methods,
    reason = "File metadata stamps are read on the persistent pair-disk poller thread"
)]
fn file_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_nanos());
    Some((meta.len(), modified))
}

#[allow(
    clippy::disallowed_methods,
    reason = "Directory existence checks run on the persistent pair-disk poller thread"
)]
fn capture_pair_disk_stamp(pair: &PairKey) -> PairDiskStamp {
    let PairKey {
        path,
        source,
        target,
    } = pair;
    let cache_dir = config::cache_dir();
    let copy_path = workdir::copy_path_for(path, target);
    let pair_dir_exists = path.is_dir();
    let copy_exists = copy_path.is_dir();
    let queue_path = crate::autofix::seen::SeenList::queue_path(path, source, target).ok();
    let queue_stamp = queue_path.as_deref().and_then(file_stamp);
    let seen_path = crate::autofix::seen::SeenList::file_path(path, source, target).ok();
    let seen_stamp = seen_path.as_deref().and_then(file_stamp);
    let place = crate::game_store::GameStore::for_path(path, source, target);
    let translation_dir_path = place.dir.join(&place.name);
    let translation_copy_path = place.copy.join(&place.name);
    let translation_dir_stamp = file_stamp(&translation_dir_path);
    let translation_copy_stamp = file_stamp(&translation_copy_path);
    let pair_cache = cache_dir.join(crate::lang::cache_file_name(source, target));
    let mut sidecar = pair_cache.into_os_string();
    sidecar.push(".games");
    let games_sidecar_stamp = file_stamp(Path::new(&sidecar));
    let games_dir_stamp = file_stamp(&cache_dir);
    PairDiskStamp {
        cache_dir,
        copy_path,
        pair_dir_exists,
        copy_exists,
        queue_path,
        queue_stamp,
        seen_path,
        seen_stamp,
        translation_dir_path,
        translation_dir_stamp,
        translation_copy_path,
        translation_copy_stamp,
        games_dir_stamp,
        games_sidecar_stamp,
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "Persistent background poller reads sidecars off the UI thread"
)]
fn pair_disk_poller() -> &'static Sender<PairDiskRequest> {
    static POLLER: OnceLock<Sender<PairDiskRequest>> = OnceLock::new();
    POLLER.get_or_init(|| {
        let (tx, rx) = channel::<PairDiskRequest>();
        #[cfg(test)]
        PAIR_DISK_POLLER_SPAWNS.fetch_add(1, Ordering::Relaxed);
        let _ = std::thread::Builder::new()
            .name("pair-disk-poller".into())
            .spawn(move || {
                let mut cache: HashMap<(PairKey, bool, bool), CachedPairDisk> = HashMap::new();
                while let Ok(req) = rx.recv() {
                    let stamp = capture_pair_disk_stamp(&req.pair);
                    let copy_exists = stamp.copy_exists;
                    let key = (req.pair.clone(), req.load_time, req.unique_legacy);
                    let (seen, queued, recorded, file) = if let Some(cached) =
                        cache.get(&key).filter(|c| c.stamp == stamp)
                    {
                        (
                            cached.seen.clone(),
                            cached.queued.clone(),
                            cached.recorded.clone(),
                            cached.file.clone(),
                        )
                    } else {
                        #[cfg(test)]
                        {
                            *PAIR_DISK_PARSES
                                .get_or_init(|| Mutex::new(HashMap::new()))
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .entry(req.pair.path.clone())
                                .or_default() += 1;
                        }
                        let (mut seen, mut queued, mut recorded, mut file) =
                            (Ok(Default::default()), Ok(0), Ok(false), None);
                        if stamp.pair_dir_exists {
                            let PairKey {
                                path,
                                source,
                                target,
                            } = &req.pair;
                            let error = |error: anyhow::Error| format!("{error:#}");
                            queued = observe::queued(path, source, target)
                                .map(|queue| queue.len())
                                .map_err(error);
                            recorded = cache::games_seen(source, target)
                                .map(|games| games.matches(path, req.unique_legacy))
                                .map_err(error);
                            if req.load_time {
                                let place =
                                    crate::game_store::GameStore::for_path(path, source, target);
                                let existing = place.existing();
                                let in_copy = existing.as_ref().is_some_and(|file| {
                                    file.parent() == Some(place.copy.as_path())
                                });
                                file = Some((
                                    existing.unwrap_or_else(|| place.dir.join(&place.name)),
                                    in_copy,
                                ));
                            }
                            seen = crate::autofix::seen::SeenList::peek(
                                path,
                                source,
                                target,
                                req.load_time,
                            )
                            .map_err(error);
                        }
                        if cache.len() >= 64 {
                            cache.clear();
                        }
                        cache.insert(
                            key,
                            CachedPairDisk {
                                stamp,
                                seen: seen.clone(),
                                queued: queued.clone(),
                                recorded: recorded.clone(),
                                file: file.clone(),
                            },
                        );
                        (seen, queued, recorded, file)
                    };
                    let _ = req.reply.send(PairDisk {
                        read: std::time::Instant::now(),
                        pair: req.pair,
                        load_time: req.load_time,
                        copy_exists,
                        seen,
                        queued,
                        recorded,
                        file,
                    });
                    req.ctx.request_repaint();
                }
            });
        tx
    })
}

impl App {
    pub(in crate::gui) fn invalidate_pair_disk(&mut self) {
        self.pair_disk = None;
        self.pair_read = None;
    }

    #[cfg(test)]
    pub(in crate::gui) fn pair_disk_poller_spawns() -> usize {
        PAIR_DISK_POLLER_SPAWNS.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    #[allow(
        clippy::disallowed_methods,
        reason = "Test counter lookup for per-path pair-disk parse count"
    )]
    pub(in crate::gui) fn pair_disk_parses_for(path: &Path) -> usize {
        PAIR_DISK_PARSES
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
            .copied()
            .unwrap_or(0)
    }

    #[cfg(test)]
    pub(in crate::gui) fn set_pair_disk_copy_exists_for_test(
        &mut self,
        pair: PairKey,
        copy_exists: bool,
    ) {
        self.pair_disk = Some(PairDisk {
            read: std::time::Instant::now(),
            pair,
            load_time: self.load_time_mode(),
            copy_exists,
            seen: Ok(Default::default()),
            queued: Ok(0),
            recorded: Ok(false),
            file: None,
        });
    }

    fn poll_pair_disk(&mut self) {
        if let Some(read) = &self.pair_read {
            match read.try_recv() {
                Ok(snapshot) => {
                    self.pair_disk = Some(snapshot);
                    self.pair_read = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pair_read = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    pub(in crate::gui) fn refresh_pair_disk(&mut self, ui: &egui::Ui, pair: &PairKey) {
        self.poll_pair_disk();
        let load_time = self.load_time_mode();
        if self.auto_fix_io.is_some() || self.pair_read.is_some() {
            return;
        }
        let interval = std::time::Duration::from_millis(500);
        if let Some(snapshot) = self.pair_snapshot(pair, load_time) {
            if let Some(left) = interval.checked_sub(snapshot.read.elapsed()) {
                ui.ctx().request_repaint_after(left);
                return;
            }
        }
        let unique_legacy = crate::library::unique_started_name(&pair.path, self.entries.iter());
        let (tx, rx) = channel();
        self.pair_read = Some(rx);
        let _ = pair_disk_poller().send(PairDiskRequest {
            pair: pair.clone(),
            load_time,
            unique_legacy,
            reply: tx,
            ctx: ui.ctx().clone(),
        });
    }

    pub(super) fn pair_snapshot(&self, pair: &PairKey, load_time: bool) -> Option<&PairDisk> {
        self.pair_disk
            .as_ref()
            .filter(|snapshot| snapshot.pair == *pair && snapshot.load_time == load_time)
    }

    #[cfg(test)]
    pub(in crate::gui) fn await_pair_disk(&mut self) {
        if let Some(read) = self.pair_read.take() {
            self.pair_disk = Some(
                read.recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap(),
            );
        }
    }

    #[cfg(test)]
    pub(in crate::gui) fn refresh_pair_disk_now_for_test(&mut self, pair: &PairKey) {
        let load_time = self.load_time_mode();
        let unique_legacy = crate::library::unique_started_name(&pair.path, self.entries.iter());
        let (tx, rx) = channel();
        self.pair_read = Some(rx);
        let _ = pair_disk_poller().send(PairDiskRequest {
            pair: pair.clone(),
            load_time,
            unique_legacy,
            reply: tx,
            ctx: egui::Context::default(),
        });
        self.await_pair_disk();
    }
}

impl App {
    /// The selected game's launch job, for the Play button to report on.
    pub(in crate::gui) fn launching(&self) -> Option<pipeline::Snapshot> {
        let path = &self.selected_entry()?.path;
        #[cfg(any(debug_assertions, test))]
        if self.screenshot_scene("mode-switching") {
            let ctl = pipeline::Ctl::default();
            ctl.stage(flow::PREPARING_COPY);
            ctl.set_progress(42, 104);
            return Some(ctl.snapshot());
        }
        // A mode switch rebuilds the working copy: the Play button says
        // "Copying… N%" for it as it does when Play builds a copy.
        self.launch_jobs
            .get(path)
            .or_else(|| {
                self.game_jobs
                    .get(path)
                    .filter(|job| job.kind == JobKind::Switch)
            })
            .map(|job| job.ctl.snapshot())
    }

    /// The selected game is switching mode: which way, to a game copy or not.
    pub(super) fn switching_to(&self) -> Option<bool> {
        let entry = self.selected_entry()?;
        #[cfg(any(debug_assertions, test))]
        if self.screenshot_scene("mode-switching") {
            return Some(true);
        }
        self.switching
            .contains_key(&entry.path)
            .then(|| self.game_copy(entry))
    }
}

impl App {
    pub(in crate::gui) fn selected_progress(&self, entry: &Entry) -> Option<library::Progress> {
        if let Some(scan) = self
            .scan
            .as_ref()
            .filter(|scan| self.scan_matches(scan, entry))
        {
            Some(library::Progress {
                total: scan.unique,
                translated: scan.cached,
                title: scan.translated_title.clone(),
                refused: scan.refused,
                unscanned: scan.unscanned,
                tokens: scan.tokens.clone(),
                sections: scan.sections.clone(),
            })
        } else if self.entry_pair_matches(entry) {
            entry.progress.clone()
        } else {
            None
        }
    }

    pub(super) fn scan_matches(&self, scan: &ScanInfo, entry: &Entry) -> bool {
        scan.path == entry.path
            && crate::lang::canonical_lang_key(&scan.target)
                == crate::lang::canonical_lang_key(&self.target)
            && (self.source.eq_ignore_ascii_case("auto")
                || self.source.is_empty()
                || scan.source.as_deref().is_some_and(|source| {
                    crate::lang::canonical_lang_key(source)
                        == crate::lang::canonical_lang_key(&self.source)
                }))
    }

    fn entry_pair_matches(&self, entry: &Entry) -> bool {
        crate::lang::canonical_lang_key(&entry.target)
            == crate::lang::canonical_lang_key(&self.target)
            && (self.source.eq_ignore_ascii_case("auto")
                || self.source.is_empty()
                || entry.source.as_deref().is_some_and(|source| {
                    crate::lang::canonical_lang_key(source)
                        == crate::lang::canonical_lang_key(&self.source)
                }))
    }

    /// Resolve the `(source, target)` shown in the pickers for `entry`:
    /// remembered per-game choice, else in-session choice, else detected
    /// source / Language setting. Empty source means "Choose…" (never Auto).
    pub(in crate::gui) fn resolved_pair(&self, entry: &Entry) -> (String, String) {
        let saved = cache::game_key(&entry.path)
            .ok()
            .and_then(|key| self.cfg.game(&key));
        let in_session = self.pairs.get(&entry.path);
        let source = saved
            .and_then(|g| g.source_language.as_deref())
            .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("auto"))
            .map(display_language)
            .or_else(|| {
                in_session
                    .map(|(s, _)| s.as_str())
                    .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("auto"))
                    .map(str::to_owned)
            })
            .or_else(|| {
                entry
                    .source
                    .as_deref()
                    .filter(|s| !s.trim().is_empty() && !s.eq_ignore_ascii_case("auto"))
                    .map(display_language)
            })
            .unwrap_or_default();
        let target = saved
            .and_then(|g| g.target_language.as_deref())
            .filter(|t| !t.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| {
                in_session
                    .map(|(_, t)| t.as_str())
                    .filter(|t| !t.trim().is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| flow::target_language(&self.cfg));
        (source, target)
    }

    /// Persist a player's per-game source and/or target language choice.
    pub(in crate::gui) fn save_game_pair(
        &mut self,
        game: &Path,
        source: Option<String>,
        target: Option<String>,
    ) {
        if source.is_none() && target.is_none() {
            return;
        }
        let Ok(key) = cache::game_key(game) else {
            return;
        };
        let entry = self
            .cfg
            .playing
            .games
            .get_or_insert_default()
            .entry(key.clone())
            .or_default();
        if let Some(src) = &source {
            entry.source_language = Some(src.clone());
        }
        if let Some(tgt) = &target {
            entry.target_language = Some(tgt.clone());
        }
        #[allow(
            clippy::disallowed_methods,
            reason = "Per-game language choice is persisted on a worker thread"
        )]
        std::thread::spawn(move || {
            let _ = config::update_game(&key, |settings| {
                if let Some(src) = &source {
                    settings.source_language = Some(src.clone());
                }
                if let Some(tgt) = &target {
                    settings.target_language = Some(tgt.clone());
                }
            });
        });
    }

    pub(in crate::gui) fn has_usable_model(&self) -> bool {
        !self.translator_location().1.is_empty()
            && matches!(self.model_pending(), Ok(None))
            && self.managed_fit_issue().is_none()
    }

    pub(in crate::gui) fn selected_source(&self, entry: &Entry) -> Option<String> {
        if !self.source.is_empty() && !self.source.eq_ignore_ascii_case("auto") {
            return Some(crate::lang::lang_normalize(&self.source));
        }
        self.scan
            .as_ref()
            .filter(|scan| self.scan_matches(scan, entry))
            .and_then(|scan| scan.source.clone())
            .or_else(|| entry.source.clone())
    }

    /// Why the selected game's language pair can't change.
    pub(in crate::gui) fn pair_reason(&self) -> Option<&'static str> {
        self.game_busy_reason().or_else(|| {
            self.playing_this()
                .then(|| tr_static("game-wait-close-game"))
        })
    }
}
