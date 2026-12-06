//! Run-scoped, read-only snapshot of a game's parsed data files, plugin
//! sources, and VX Ace Marshal documents.
//!
//! Created once at the start of a Translate scan phase or Inject pass and
//! entered on the run's thread so read-only passes read and parse each
//! original game file at most once, up to a fixed 256 MiB memory budget.
//! Files that would exceed the budget are parsed for that use and dropped
//! immediately without being retained.

use crate::detect::Game;
use crate::engine::mvmz::plugins_meta::Plugin;
use crate::engine::vxace::marshal::Doc as VxAceDoc;
use anyhow::Result;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

/// Fixed memory budget for cached parsed game data, plugin sources, and VX Ace
/// documents within one snapshot (256 MiB). Not user-configurable (I6).
pub(crate) const DEFAULT_BUDGET_BYTES: usize = 256 << 20;

/// Measured heap-expansion factor for `serde_json::Value` with `preserve_order`
/// and `arbitrary_precision` on tile-heavy MV/MZ data files (~33-35x on a
/// 200-map MZ game; 36x keeps the 256 MiB budget conservative).
pub(crate) const JSON_PARSED_FACTOR: usize = 36;

/// Estimated parsed multiplier for lexed plugin JS (`jslex::Doc` + `Metadata`).
const PLUGIN_PARSED_FACTOR: usize = 4;

/// Estimated parsed multipliers for VX Ace Marshal `Doc` and JSON `Value` views.
const VXACE_DOC_FACTOR: usize = 6;
const VXACE_JSON_FACTOR: usize = 12;

static LIVE_PARSED_FILES: AtomicUsize = AtomicUsize::new(0);

/// A parsed MV/MZ data file cached in [`GameSnapshot`].
pub(crate) struct CachedDataFile {
    pub value: Value,
    pub var_name: Option<String>,
    /// SHA-256 digest of the original raw bytes as read from disk.
    pub sha256: [u8; 32],
}

/// A VX Ace `.rvdata2` file cached in [`GameSnapshot`].
pub(crate) struct CachedVxAce {
    pub bytes: Arc<Vec<u8>>,
    doc: OnceLock<Arc<VxAceDoc>>,
    json: OnceLock<Arc<Value>>,
}

impl CachedVxAce {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes: Arc::new(bytes),
            doc: OnceLock::new(),
            json: OnceLock::new(),
        }
    }
}

pub(crate) type LoadedPlugins = Vec<(Value, Option<Arc<Plugin>>)>;

/// Read-only, lazily populated, memory-bounded cache for one game's original
/// files during a single phase. Never serves paths outside `root` (such as a
/// working copy).
pub(crate) struct GameSnapshot {
    root: PathBuf,
    budget_bytes: usize,
    used_bytes: AtomicUsize,
    parsed_data_bytes: AtomicUsize,
    data_files: RwLock<HashMap<PathBuf, Arc<CachedDataFile>>>,
    plugins_js_raw: RwLock<Option<Option<Arc<String>>>>,
    plugins_js: RwLock<Option<Option<Arc<Vec<Value>>>>>,
    plugin_sources: RwLock<HashMap<String, Option<Arc<String>>>>,
    loaded_plugins: RwLock<Option<Arc<LoadedPlugins>>>,
    vxace_files: RwLock<HashMap<String, Arc<CachedVxAce>>>,
    vxace_data_names: OnceLock<Arc<Vec<String>>>,
}

impl GameSnapshot {
    pub(crate) fn for_game(game: &Game) -> Arc<Self> {
        let budget_bytes = BUDGET_OVERRIDE.with(|c| c.borrow().unwrap_or(DEFAULT_BUDGET_BYTES));
        Arc::new(Self {
            root: game.path.clone(),
            budget_bytes,
            used_bytes: AtomicUsize::new(0),
            parsed_data_bytes: AtomicUsize::new(0),
            data_files: RwLock::new(HashMap::new()),
            plugins_js_raw: RwLock::new(None),
            plugins_js: RwLock::new(None),
            plugin_sources: RwLock::new(HashMap::new()),
            loaded_plugins: RwLock::new(None),
            vxace_files: RwLock::new(HashMap::new()),
            vxace_data_names: OnceLock::new(),
        })
    }

    fn try_reserve(&self, bytes: usize, is_parsed_data: bool) -> bool {
        let mut current = self.used_bytes.load(Ordering::Relaxed);
        loop {
            let Some(next) = current.checked_add(bytes) else {
                return false;
            };
            if next > self.budget_bytes {
                return false;
            }
            match self.used_bytes.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    if is_parsed_data {
                        self.parsed_data_bytes.fetch_add(bytes, Ordering::Relaxed);
                    }
                    return true;
                }
                Err(actual) => current = actual,
            }
        }
    }

    pub(crate) fn owns_path(&self, path: &Path) -> bool {
        path.starts_with(&self.root)
    }

    pub(crate) fn owns_root(&self, root: &Path) -> bool {
        root == self.root
    }

    pub(crate) fn get_data_file(&self, path: &Path) -> Option<Arc<CachedDataFile>> {
        self.data_files.read().ok()?.get(path).cloned()
    }

    pub(crate) fn insert_data_file(
        &self,
        path: PathBuf,
        file: Arc<CachedDataFile>,
        raw_bytes: usize,
    ) -> Arc<CachedDataFile> {
        if let Ok(mut map) = self.data_files.write() {
            if let Some(existing) = map.get(&path) {
                return Arc::clone(existing);
            }
            let est = raw_bytes.saturating_mul(JSON_PARSED_FACTOR);
            if !self.try_reserve(est, true) {
                return file;
            }
            return match map.entry(path) {
                Entry::Occupied(entry) => Arc::clone(entry.get()),
                Entry::Vacant(entry) => {
                    LIVE_PARSED_FILES.fetch_add(1, Ordering::Relaxed);
                    Arc::clone(entry.insert(file))
                }
            };
        }
        file
    }

    pub(crate) fn data_file_sha256(&self, path: &Path) -> Option<[u8; 32]> {
        self.data_files.read().ok()?.get(path).map(|f| f.sha256)
    }

    pub(crate) fn plugins_js_raw(
        &self,
        load: impl FnOnce() -> Option<String>,
    ) -> Option<Arc<String>> {
        if let Ok(guard) = self.plugins_js_raw.read() {
            if let Some(cached) = guard.as_ref() {
                return cached.as_ref().map(Arc::clone);
            }
        }
        let loaded = load().map(Arc::new);
        let est = loaded.as_ref().map_or(0, |s| s.len());
        if self.try_reserve(est, false) {
            if let Ok(mut guard) = self.plugins_js_raw.write() {
                if guard.is_none() {
                    *guard = Some(loaded.clone());
                }
                return guard.as_ref().and_then(|c| c.as_ref().map(Arc::clone));
            }
        }
        loaded
    }

    pub(crate) fn plugins_js(
        &self,
        raw_len: usize,
        load: impl FnOnce() -> Option<Vec<Value>>,
    ) -> Option<Arc<Vec<Value>>> {
        if let Ok(guard) = self.plugins_js.read() {
            if let Some(cached) = guard.as_ref() {
                return cached.as_ref().map(Arc::clone);
            }
        }
        let loaded = load().map(Arc::new);
        let est = if loaded.is_some() {
            raw_len.saturating_mul(JSON_PARSED_FACTOR)
        } else {
            0
        };
        if self.try_reserve(est, false) {
            if let Ok(mut guard) = self.plugins_js.write() {
                if guard.is_none() {
                    *guard = Some(loaded.clone());
                }
                return guard.as_ref().and_then(|c| c.as_ref().map(Arc::clone));
            }
        }
        loaded
    }

    pub(crate) fn plugin_source(
        &self,
        name: &str,
        load: impl FnOnce() -> Option<String>,
    ) -> Option<Arc<String>> {
        if let Ok(map) = self.plugin_sources.read() {
            if let Some(found) = map.get(name) {
                return found.as_ref().map(Arc::clone);
            }
        }
        let loaded = load().map(Arc::new);
        let est = loaded.as_ref().map_or(0, |s| s.len());
        if self.try_reserve(est, false) {
            if let Ok(mut map) = self.plugin_sources.write() {
                let entry = map.entry(name.to_owned()).or_insert_with(|| loaded.clone());
                return entry.as_ref().map(Arc::clone);
            }
        }
        loaded
    }

    pub(crate) fn loaded_plugins(
        &self,
        load: impl FnOnce() -> LoadedPlugins,
    ) -> Arc<LoadedPlugins> {
        if let Ok(guard) = self.loaded_plugins.read() {
            if let Some(cached) = guard.as_ref() {
                return Arc::clone(cached);
            }
        }
        let built = Arc::new(load());
        let est: usize = built
            .iter()
            .filter_map(|(_, plugin)| plugin.as_ref())
            .map(|plugin| plugin.source.len().saturating_mul(PLUGIN_PARSED_FACTOR))
            .sum();
        if self.try_reserve(est, false) {
            if let Ok(mut guard) = self.loaded_plugins.write() {
                if guard.is_none() {
                    *guard = Some(Arc::clone(&built));
                }
                if let Some(cached) = guard.as_ref() {
                    return Arc::clone(cached);
                }
            }
        }
        built
    }

    pub(crate) fn vxace_entry(
        &self,
        name: &str,
        load: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Result<Arc<CachedVxAce>> {
        let key = name.to_ascii_lowercase();
        if let Ok(map) = self.vxace_files.read() {
            if let Some(found) = map.get(&key) {
                return Ok(Arc::clone(found));
            }
        }
        let bytes = load()?;
        let est = bytes.len();
        let entry = Arc::new(CachedVxAce::new(bytes));
        if let Ok(mut map) = self.vxace_files.write() {
            if let Some(existing) = map.get(&key) {
                return Ok(Arc::clone(existing));
            }
            if !self.try_reserve(est, true) {
                return Ok(entry);
            }
            return Ok(match map.entry(key) {
                Entry::Occupied(existing) => Arc::clone(existing.get()),
                Entry::Vacant(vacant) => {
                    LIVE_PARSED_FILES.fetch_add(1, Ordering::Relaxed);
                    Arc::clone(vacant.insert(entry))
                }
            });
        }
        Ok(entry)
    }

    pub(crate) fn vxace_doc(&self, entry: &CachedVxAce) -> Result<Arc<VxAceDoc>> {
        if let Some(doc) = entry.doc.get() {
            return Ok(Arc::clone(doc));
        }
        let parsed = Arc::new(VxAceDoc::parse(&entry.bytes)?);
        let est = entry.bytes.len().saturating_mul(VXACE_DOC_FACTOR);
        if self.try_reserve(est, true) {
            let _ = entry.doc.set(Arc::clone(&parsed));
            return Ok(entry.doc.get().map_or(parsed, Arc::clone));
        }
        Ok(parsed)
    }

    pub(crate) fn vxace_json(&self, entry: &CachedVxAce) -> Result<Arc<Value>> {
        if let Some(json) = entry.json.get() {
            return Ok(Arc::clone(json));
        }
        let doc = self.vxace_doc(entry)?;
        let value = Arc::new(doc.to_json()?);
        let est = entry.bytes.len().saturating_mul(VXACE_JSON_FACTOR);
        if self.try_reserve(est, true) {
            let _ = entry.json.set(Arc::clone(&value));
            return Ok(entry.json.get().map_or(value, Arc::clone));
        }
        Ok(value)
    }

    pub(crate) fn vxace_data_names(&self, load: impl FnOnce() -> Vec<String>) -> Arc<Vec<String>> {
        Arc::clone(self.vxace_data_names.get_or_init(|| Arc::new(load())))
    }

    /// Release all cached parsed data files and VX Ace documents/JSON views so
    /// the model phase does not hold hundreds of megabytes of parsed game data.
    pub(crate) fn release_parsed_data(&self) {
        let mut released = 0usize;
        if let Ok(mut map) = self.data_files.write() {
            released += map.len();
            map.clear();
            map.shrink_to_fit();
        }
        if let Ok(mut map) = self.vxace_files.write() {
            released += map.len();
            map.clear();
            map.shrink_to_fit();
        }
        let freed_bytes = self.parsed_data_bytes.swap(0, Ordering::Relaxed);
        if freed_bytes > 0 {
            let _ = self
                .used_bytes
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |u| {
                    Some(u.saturating_sub(freed_bytes))
                });
        }
        if released > 0 {
            LIVE_PARSED_FILES.fetch_sub(released, Ordering::Relaxed);
            crate::platform::trim_heap();
        }
    }
}

impl Drop for GameSnapshot {
    fn drop(&mut self) {
        self.release_parsed_data();
    }
}

type DiskReadCounter = Arc<Mutex<HashMap<PathBuf, usize>>>;

thread_local! {
    static ACTIVE: RefCell<Option<Arc<GameSnapshot>>> = const { RefCell::new(None) };
    static READ_COUNTER: RefCell<Option<DiskReadCounter>> = const { RefCell::new(None) };
    static BUDGET_OVERRIDE: RefCell<Option<usize>> = const { RefCell::new(None) };
}

/// Guard that restores the previous active snapshot when dropped.
pub(crate) struct ScopeGuard {
    previous: Option<Arc<GameSnapshot>>,
}

impl Drop for ScopeGuard {
    fn drop(&mut self) {
        ACTIVE.with(|cell| *cell.borrow_mut() = self.previous.take());
    }
}

/// Activate `snapshot` on the current thread until the returned guard drops.
/// If an outer snapshot for the same game root is already active, it is kept.
pub(crate) fn enter(snapshot: Arc<GameSnapshot>) -> ScopeGuard {
    let previous = ACTIVE.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot
            .as_ref()
            .is_some_and(|existing| existing.root == snapshot.root)
        {
            return slot.clone();
        }
        slot.replace(snapshot)
    });
    ScopeGuard { previous }
}

/// Enter a snapshot for `game` if none for `game.path` is already active.
pub(crate) fn enter_for_game(game: &Game) -> ScopeGuard {
    let existing = ACTIVE.with(|cell| {
        cell.borrow()
            .as_ref()
            .filter(|s| s.root == game.path)
            .cloned()
    });
    match existing {
        Some(snap) => enter(snap),
        None => enter(GameSnapshot::for_game(game)),
    }
}

/// Borrow the active snapshot if one is installed for `path`'s game root.
pub(crate) fn for_path(path: &Path) -> Option<Arc<GameSnapshot>> {
    ACTIVE.with(|cell| {
        cell.borrow()
            .as_ref()
            .filter(|snap| snap.owns_path(path))
            .cloned()
    })
}

/// Borrow the active snapshot if one is installed for `root`.
pub(crate) fn for_root(root: &Path) -> Option<Arc<GameSnapshot>> {
    ACTIVE.with(|cell| {
        cell.borrow()
            .as_ref()
            .filter(|snap| snap.owns_root(root))
            .cloned()
    })
}

/// Release all parsed data files (MV/MZ JSON and VX Ace Marshal/JSON) held by
/// the active snapshot on this thread. Call before starting the model phase.
pub(crate) fn release_parsed_data() {
    ACTIVE.with(|cell| {
        if let Some(snap) = cell.borrow().as_ref() {
            snap.release_parsed_data();
        }
    });
}

/// Number of parsed data files (MV/MZ + VX Ace) currently held in live
/// snapshots across the process. Used by tests to prove the model phase holds
/// zero parsed data files.
pub fn live_parsed_data_files() -> usize {
    LIVE_PARSED_FILES.load(Ordering::Relaxed)
}

/// Override the snapshot memory budget for snapshots created on this thread
/// during `f`. Used by tests to verify eviction/non-retention past the budget.
pub fn with_budget<T>(budget_bytes: usize, f: impl FnOnce() -> T) -> T {
    struct Reset(Option<usize>);
    impl Drop for Reset {
        fn drop(&mut self) {
            BUDGET_OVERRIDE.with(|cell| *cell.borrow_mut() = self.0.take());
        }
    }
    let previous = BUDGET_OVERRIDE.with(|cell| cell.borrow_mut().replace(budget_bytes));
    let _reset = Reset(previous);
    f()
}

/// Record a physical disk read of `path` when a counting scope is active.
pub(crate) fn record_disk_read(path: &Path) {
    READ_COUNTER.with(|cell| {
        if let Some(counter) = cell.borrow().as_ref() {
            if let Ok(mut map) = counter.lock() {
                *map.entry(path.to_path_buf()).or_insert(0) += 1;
            }
        }
    });
}

/// Run `f` while counting every physical disk read recorded through
/// [`record_disk_read`]. Used by integration tests to prove read-once.
pub fn count_disk_reads<T>(f: impl FnOnce() -> T) -> (T, HashMap<PathBuf, usize>) {
    struct Reset(Option<DiskReadCounter>);
    impl Drop for Reset {
        fn drop(&mut self) {
            READ_COUNTER.with(|cell| *cell.borrow_mut() = self.0.take());
        }
    }
    let counts = Arc::new(Mutex::new(HashMap::new()));
    let previous = READ_COUNTER.with(|cell| cell.borrow_mut().replace(Arc::clone(&counts)));
    let _reset = Reset(previous);
    let result = f();
    let map = counts.lock().map(|guard| guard.clone()).unwrap_or_default();
    (result, map)
}
