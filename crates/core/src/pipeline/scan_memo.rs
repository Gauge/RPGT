//! One scan of a game per play session.
//!
//! Auto fix runs a small batch every few seconds while the game is played.
//! Each batch goes through the normal pipeline, which starts by reading every
//! data file and plugin of the original game. That scan does not change while
//! the game runs, so a [`ScanMemo`] keeps the first one and hands a copy to
//! every later batch. A fingerprint of the files the scan reads (and of the
//! settings that steer it) decides when it must be read again.

use crate::config::Settings;
use crate::detect::Game;
use crate::engine::mvmz::lookahead::Candidate;
use crate::extract::Extraction;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// The settings [`crate::engine::mvmz`]'s scan reads, besides the pair.
const SCAN_KEYS: &[&str] = &[
    "translate_plugin_sources",
    "translate_plugin_params",
    "translate_script_literals",
    "display_sinks",
    "never_sinks",
    "plugin_commands",
    "display_variables",
];

/// Folders whose files no scan reads: images, sound, video, fonts, saves.
const SKIPPED_DIRS: &[&str] = &[
    "img", "audio", "movies", "fonts", "effects", "locales", "save", "icon",
];

/// Files a scan can read: data, plugins and the text files plugins load.
const SCANNED_EXTENSIONS: &[&str] = &[
    "json", "js", "txt", "csv", "tsv", "yaml", "yml", "xml", "ini",
];

struct CachedResource {
    path: PathBuf,
    stamp: Option<(u64, u128)>,
    file: crate::resources::ResourceFile,
}

fn file_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_nanos());
    Some((meta.len(), modified))
}

/// One finished scan.
pub(crate) struct Scan {
    fingerprint: u64,
    pub(crate) ex: Extraction<'static>,
    /// The lookahead candidates that are not extracted lines, for the pair
    /// in the fingerprint. Computed on first use, or seeded by the monitor scan.
    lookahead: OnceLock<Vec<Candidate>>,
    /// Distinct texts of `lookahead`, cached once for O(1) lookup across batches.
    lookahead_texts: OnceLock<HashSet<String>>,
    #[cfg(test)]
    lookahead_runs: AtomicUsize,
    /// Drawn text back to the extracted line it came from.
    pub(crate) resolver: crate::engine::mvmz::resolve::Resolver,
    /// Each location's scene group, read on first use.
    groups: OnceLock<Vec<crate::engine::mvmz::scenes::Group>>,
    /// Incremental screen-monitor sightings for explicit history reads.
    sightings: Mutex<crate::observe::SightingsMemo>,
    /// Assembled scenes for this scan, built once on first use.
    scenes: OnceLock<Vec<super::scene::Scene>>,
    /// Transfer order used to break ties when batching RPG Maker maps.
    play_order: OnceLock<Option<crate::engine::mvmz::play_order::PlayOrder>>,
    /// Character mentions and candidates for this scan, built once on first use.
    characters: OnceLock<Arc<crate::characters::Scanned>>,
    /// Last-loaded character/glossary resource file, reloaded when its
    /// modification time or size changes.
    resource_file: Mutex<Option<CachedResource>>,
    /// Section lookup for every extracted line, built once on first use.
    sections: OnceLock<HashMap<String, super::Section>>,
    /// Proper-name glossary extracted from database JSON files, built once on first use.
    glossary: OnceLock<Vec<String>>,
    #[cfg(test)]
    section_builds: AtomicUsize,
    #[cfg(test)]
    glossary_builds: AtomicUsize,
}

impl Scan {
    pub(crate) fn new(fingerprint: u64, ex: Extraction<'static>) -> Self {
        Self {
            fingerprint,
            resolver: crate::engine::mvmz::resolve::Resolver::new(
                ex.unique.iter().map(String::as_str),
            ),
            ex,
            lookahead: OnceLock::new(),
            lookahead_texts: OnceLock::new(),
            #[cfg(test)]
            lookahead_runs: AtomicUsize::new(0),
            groups: OnceLock::new(),
            sightings: Mutex::new(crate::observe::SightingsMemo::default()),
            scenes: OnceLock::new(),
            play_order: OnceLock::new(),
            characters: OnceLock::new(),
            resource_file: Mutex::new(None),
            sections: OnceLock::new(),
            glossary: OnceLock::new(),
            #[cfg(test)]
            section_builds: AtomicUsize::new(0),
            #[cfg(test)]
            glossary_builds: AtomicUsize::new(0),
        }
    }

    pub(crate) fn drawn_sightings(
        &self,
        game: &Game,
        src: &str,
        tgt: &str,
    ) -> anyhow::Result<std::collections::BTreeSet<String>> {
        self.sightings
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .read(game, src, tgt)
    }

    pub(crate) fn groups(
        &self,
        game: &Game,
    ) -> anyhow::Result<&[crate::engine::mvmz::scenes::Group]> {
        if let Some(groups) = self.groups.get() {
            return Ok(groups);
        }
        let groups = super::scene::groups(game, &self.ex)?;
        Ok(self.groups.get_or_init(|| groups))
    }

    pub(crate) fn scenes(&self, game: &Game) -> anyhow::Result<&[super::scene::Scene]> {
        if let Some(scenes) = self.scenes.get() {
            return Ok(scenes);
        }
        let assembled = super::scene::assemble_from(&self.ex, self.groups(game)?);
        Ok(self.scenes.get_or_init(|| assembled))
    }

    pub(crate) fn play_order(
        &self,
        game: &Game,
    ) -> Option<&crate::engine::mvmz::play_order::PlayOrder> {
        self.play_order
            .get_or_init(|| crate::engine::mvmz::play_order::PlayOrder::load(game))
            .as_ref()
    }

    pub(crate) fn resource_file(
        &self,
        game: &Game,
        pair: (&str, &str),
    ) -> anyhow::Result<(PathBuf, crate::resources::ResourceFile)> {
        let path = crate::resources::resource_path(game, pair.0, pair.1)?;
        let stamp = file_stamp(&path);
        {
            let guard = self
                .resource_file
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if let Some(cached) = guard
                .as_ref()
                .filter(|cached| cached.path == path && cached.stamp == stamp)
            {
                return Ok((path, cached.file.clone()));
            }
        }
        let file = crate::resources::read_resource_file(&path)?;
        let mut guard = self
            .resource_file
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *guard = Some(CachedResource {
            path: path.clone(),
            stamp,
            file: file.clone(),
        });
        Ok((path, file))
    }

    pub(crate) fn characters(
        &self,
        game: &Game,
        pair: (&str, &str),
    ) -> anyhow::Result<crate::characters::Index> {
        let scanned = if let Some(scanned) = self.characters.get() {
            scanned.clone()
        } else {
            let scenes = self.scenes(game)?;
            let built = Arc::new(crate::characters::Scanned::new(
                game,
                pair.0,
                scenes,
                &self.ex.name_box_names,
            )?);
            self.characters.get_or_init(|| built).clone()
        };
        let (path, file) = self.resource_file(game, pair)?;
        Ok(crate::characters::Index::from_scanned(scanned, path, file))
    }

    pub(crate) fn section_map(&self) -> &HashMap<String, super::Section> {
        self.sections.get_or_init(|| {
            #[cfg(test)]
            self.section_builds.fetch_add(1, Ordering::Relaxed);
            super::section_map(&self.ex)
        })
    }

    #[cfg(test)]
    pub(crate) fn section_builds(&self) -> usize {
        self.section_builds.load(Ordering::Relaxed)
    }

    pub(crate) fn glossary(&self, game: &Game) -> &[String] {
        self.glossary.get_or_init(|| {
            #[cfg(test)]
            self.glossary_builds.fetch_add(1, Ordering::Relaxed);
            super::extract_glossary(game)
        })
    }

    #[cfg(test)]
    pub(crate) fn glossary_builds(&self) -> usize {
        self.glossary_builds.load(Ordering::Relaxed)
    }

    pub(crate) fn seed_lookahead(&self, candidates: Vec<Candidate>) {
        let _ = self.lookahead.set(candidates);
    }

    pub(crate) fn lookahead(&self, compute: impl FnOnce() -> Vec<Candidate>) -> &[Candidate] {
        self.lookahead.get_or_init(|| {
            #[cfg(test)]
            self.lookahead_runs.fetch_add(1, Ordering::Relaxed);
            compute()
        })
    }

    pub(crate) fn lookahead_texts(&self, candidates: &[Candidate]) -> &HashSet<String> {
        self.lookahead_texts.get_or_init(|| {
            candidates
                .iter()
                .map(|candidate| candidate.text.clone())
                .collect()
        })
    }

    #[cfg(test)]
    pub(crate) fn lookahead_runs(&self) -> usize {
        self.lookahead_runs.load(Ordering::Relaxed)
    }
}

/// The scan a play session reuses. Shared by the session's batches.
///
/// `scan` is only held to swap or clone the `Arc`, never while the game is
/// read: the game page asks for [`ScanMemo::current`] on the UI thread while a
/// batch may be scanning on a worker. `building` keeps two workers from
/// scanning at once.
#[derive(Default)]
pub struct ScanMemo {
    scan: Mutex<Option<Arc<Scan>>>,
    building: Mutex<()>,
    extractions: AtomicUsize,
}

impl ScanMemo {
    /// The session's scan, or a new one when the files or settings changed.
    /// Returns the scan and whether it was reused.
    pub(crate) fn get_or_scan(
        &self,
        game: &Game,
        cfg: &Settings,
        scan: impl FnOnce() -> anyhow::Result<Extraction<'static>>,
    ) -> anyhow::Result<(Arc<Scan>, bool)> {
        let _building = self
            .building
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let fingerprint = fingerprint(game, cfg);
        if let Some(scan) = self
            .current()
            .filter(|scan| scan.fingerprint == fingerprint)
        {
            return Ok((scan, true));
        }
        let ex = scan()?;
        self.extractions.fetch_add(1, Ordering::Relaxed);
        let scan = Arc::new(Scan::new(fingerprint, ex));
        *self.scan.lock().unwrap_or_else(|error| error.into_inner()) = Some(scan.clone());
        Ok((scan, false))
    }

    #[cfg(test)]
    pub(crate) fn seed_for_test(&self, ex: Extraction<'static>) {
        *self.scan.lock().unwrap_or_else(|error| error.into_inner()) =
            Some(Arc::new(Scan::new(0, ex)));
    }

    /// Start from a scan made elsewhere this session (the screen monitor's).
    pub(crate) fn seed(&self, scan: Arc<Scan>) {
        let mut held = self.scan.lock().unwrap_or_else(|error| error.into_inner());
        if held.is_none() {
            *held = Some(scan);
        }
    }

    /// The session's scan, if one was made. Never reads the game and never
    /// waits for a scan in progress: safe on the UI thread.
    pub(crate) fn current(&self) -> Option<Arc<Scan>> {
        self.scan
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// How many times this memo read the game.
    pub fn extractions(&self) -> usize {
        self.extractions.load(Ordering::Relaxed)
    }
}

use crate::game_store::written_by_rpgt;

thread_local! {
    static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many folder walks this thread has made: tests assert the UI thread
/// makes none.
#[doc(hidden)]
pub fn test_walks_on_this_thread() -> usize {
    WALKS.with(std::cell::Cell::get)
}

/// Settings stamped with the session's pair so `observe::start_session` and
/// every Auto fix round compute the same [`fingerprint`].
pub(crate) fn paired_settings(cfg: &Settings, game: &Path, src: &str, tgt: &str) -> Settings {
    let mut paired = cfg.clone();
    paired.insert("source_language".into(), src.into());
    paired.insert("target_language".into(), tgt.into());
    crate::flow::pin_game_source(&mut paired, game, src);
    paired
}

/// The scan's inputs: every file it can read, by size and modification time,
/// the settings above and the language pair. Files RPGT writes are left
/// out, so its own writes during play never make the scan stale.
pub(crate) fn fingerprint(game: &Game, cfg: &Settings) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for key in SCAN_KEYS
        .iter()
        .chain(&["source_language", "target_language"])
    {
        key.hash(&mut hasher);
        cfg.value(key)
            .map(|value| value.to_string())
            .hash(&mut hasher);
    }
    let mut files = Vec::new();
    walk(&game.path, &game.path, &mut files);
    files.sort();
    files.hash(&mut hasher);
    // A source detected and saved later also changes the scan.
    crate::flow::effective_source_language(cfg, None, &game.path)
        .ok()
        .flatten()
        .hash(&mut hasher);
    hasher.finish()
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, u64, u128)>) {
    WALKS.with(|walks| walks.set(walks.get() + 1));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if written_by_rpgt(&name) {
            continue;
        }
        if kind.is_dir() {
            if !SKIPPED_DIRS
                .iter()
                .any(|skip| name.eq_ignore_ascii_case(skip))
            {
                walk(root, &path, out);
            }
            continue;
        }
        let scanned = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                SCANNED_EXTENSIONS
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known))
            });
        if !scanned {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let modified = meta
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |time| time.as_nanos());
        let relative = path.strip_prefix(root).unwrap_or(&path);
        out.push((
            relative.to_string_lossy().into_owned(),
            meta.len(),
            modified,
        ));
    }
}

/// The scan settings of a run whose scan the session already holds: the
/// run never reads the game, so nothing loads the plugins for it.
pub(crate) struct Reused;

impl crate::engine::ScanCfg for Reused {
    fn classify_script_literals(&mut self) {}
    fn scan_file(&self, _game: &Game, _file: &str, _ex: &mut Extraction) {}
    fn finish_scan(&self, _game: &Game, _ex: &mut Extraction) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    struct NoAssets;
    impl crate::engine::AssetIndex for NoAssets {
        fn is_asset(&self, _value: &str) -> bool {
            false
        }
    }
    static NO_ASSETS: NoAssets = NoAssets;

    fn empty() -> Extraction<'static> {
        Extraction::new(&NO_ASSETS)
    }

    fn fixture(name: &str) -> Game {
        let root =
            std::env::temp_dir().join(format!("rpgt-scan-memo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::create_dir_all(root.join("js/plugins")).unwrap();
        std::fs::write(root.join("js/rmmz_core.js"), "// synthetic MZ core").unwrap();
        std::fs::write(root.join("js/plugins.js"), "var $plugins = [];").unwrap();
        std::fs::write(root.join("data/Map001.json"), r#"{"events":[]}"#).unwrap();
        Game::detect(root.to_str().unwrap()).unwrap()
    }

    #[test]
    fn map_edits_invalidate_memoized_play_order() {
        let game = fixture("play-order");
        let map = game.path.join("data/Map001.json");
        std::fs::write(game.path.join("data/System.json"), r#"{"startMapId":1}"#).unwrap();
        std::fs::write(game.path.join("data/Map002.json"), r#"{"events":[]}"#).unwrap();
        let memo = ScanMemo::default();
        let cfg = Settings::default();
        let (before, _) = memo.get_or_scan(&game, &cfg, || Ok(empty())).unwrap();
        let order = before.play_order(&game).unwrap();
        assert_eq!(order.rank("Map002.json"), (3, 2));
        assert!(std::ptr::eq(order, before.play_order(&game).unwrap()));

        std::fs::write(
            &map,
            r#"{"events":[null,{"pages":[{"list":[{"code":201,"parameters":[0,2,0,0,0,0]}]}]}]}"#,
        )
        .unwrap();
        let (after, reused) = memo.get_or_scan(&game, &cfg, || Ok(empty())).unwrap();
        assert!(!reused);
        assert_eq!(after.play_order(&game).unwrap().rank("Map002.json"), (2, 1));
    }

    #[test]
    fn files_rpgmrt_writes_during_play_keep_the_session_scan() {
        let game = fixture("writes");
        let cfg = Settings::default();
        let memo = ScanMemo::default();
        let (_, reused) = memo.get_or_scan(&game, &cfg, || Ok(empty())).unwrap();
        assert!(!reused);
        // The translation file, its backup, the live table, the monitor feed
        // and RPGT's own plugins, written beside the game while it plays.
        for name in [
            "rpgmrt-translation.japanese-english.json",
            "rpgmrt-translation.japanese-english.json.bak",
            "rpgmrt-live.jsonl",
            "rpgmrt-observe.jsonl",
            ".rpgmrt-observe-active",
            "js/plugins/TranslatorTextFit.js",
            "js/plugins/RPGMrtLoadTime.js",
        ] {
            std::fs::write(game.path.join(name), "{}").unwrap();
        }
        std::fs::create_dir_all(game.path.join("save")).unwrap();
        std::fs::write(game.path.join("save/file1.rpgsave"), "x").unwrap();
        // A live write rewrites the translation file again.
        std::thread::sleep(Duration::from_millis(20));
        std::fs::write(
            game.path
                .join(crate::game_store::file_name("Japanese", "English")),
            r#"{"live": [1]}"#,
        )
        .unwrap();
        let (_, reused) = memo.get_or_scan(&game, &cfg, || Ok(empty())).unwrap();
        assert!(reused, "a live write must not make the scan stale");
        assert_eq!(memo.extractions(), 1);
        // A changed data file still does.
        std::fs::write(game.path.join("data/Map001.json"), r#"{"events":[null]}"#).unwrap();
        let (_, reused) = memo.get_or_scan(&game, &cfg, || Ok(empty())).unwrap();
        assert!(!reused);
        assert_eq!(memo.extractions(), 2);
        let _ = std::fs::remove_dir_all(&game.path);
    }

    #[test]
    fn the_ui_side_never_walks_or_waits_for_a_scan() {
        let game = fixture("current");
        let cfg = Settings::default();
        let memo = Arc::new(ScanMemo::default());
        memo.get_or_scan(&game, &cfg, || Ok(empty())).unwrap();
        // A data file changes; the next batch's scan is slow.
        std::fs::write(game.path.join("data/Map001.json"), r#"{"events":[null]}"#).unwrap();
        let (started_tx, started) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel::<()>();
        let worker = {
            let (memo, cfg) = (memo.clone(), cfg.clone());
            let path = game.path.to_str().unwrap().to_owned();
            std::thread::spawn(move || {
                let game = Game::detect(&path).unwrap();
                memo.get_or_scan(&game, &cfg, || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(empty())
                })
                .unwrap();
            })
        };
        started.recv().unwrap();
        // The UI side, on a thread of its own so a wait fails the test
        // instead of hanging it.
        let (done_tx, done) = std::sync::mpsc::channel();
        {
            let memo = memo.clone();
            std::thread::spawn(move || {
                let at = Instant::now();
                let served = (0..100).all(|_| memo.current().is_some());
                done_tx
                    .send((served, test_walks_on_this_thread(), at.elapsed()))
                    .unwrap();
            });
        }
        let outcome = done.recv_timeout(Duration::from_secs(5));
        release.send(()).unwrap();
        let (served, walks, took) = outcome.expect("current() waited for the scan");
        assert!(served, "the earlier scan serves meanwhile");
        assert_eq!(walks, 0, "current() walked the game");
        assert!(took < Duration::from_millis(500), "{took:?}");
        worker.join().unwrap();
        assert_eq!(memo.extractions(), 2);
        let _ = std::fs::remove_dir_all(&game.path);
    }

    #[test]
    fn concurrent_batches_before_scan_finishes_run_one_scan_only() {
        let game = fixture("concurrent");
        let cfg = Settings::default();
        let memo = Arc::new(ScanMemo::default());
        let scan_calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        let t1 = {
            let (memo, cfg, calls) = (memo.clone(), cfg.clone(), scan_calls.clone());
            let path = game.path.to_str().unwrap().to_owned();
            std::thread::spawn(move || {
                let game = Game::detect(&path).unwrap();
                memo.get_or_scan(&game, &cfg, || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(empty())
                })
                .unwrap()
            })
        };

        entered_rx.recv().unwrap();

        let spawn_waiter = || {
            let (memo, cfg, calls) = (memo.clone(), cfg.clone(), scan_calls.clone());
            let path = game.path.to_str().unwrap().to_owned();
            std::thread::spawn(move || {
                let game = Game::detect(&path).unwrap();
                memo.get_or_scan(&game, &cfg, || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(empty())
                })
                .unwrap()
            })
        };
        let t2 = spawn_waiter();
        let t3 = spawn_waiter();

        // Give both waiters time to reach the scan lock before releasing t1.
        std::thread::sleep(Duration::from_millis(30));
        release_tx.send(()).unwrap();

        let (scan1, reused1) = t1.join().unwrap();
        let (scan2, reused2) = t2.join().unwrap();
        let (scan3, reused3) = t3.join().unwrap();

        assert!(!reused1, "first caller builds the scan");
        assert!(reused2, "second caller must reuse the in-flight scan");
        assert!(reused3, "third caller must reuse the in-flight scan");
        assert!(Arc::ptr_eq(&scan1, &scan2));
        assert!(Arc::ptr_eq(&scan1, &scan3));
        assert_eq!(scan_calls.load(Ordering::SeqCst), 1);
        assert_eq!(memo.extractions(), 1);
        let _ = std::fs::remove_dir_all(&game.path);
    }
}
