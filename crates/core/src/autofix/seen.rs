//! The seen list: every line Auto fix has queued and not yet put on screen,
//! saved as it is queued so a crash or a restart loses nothing.
//!
//! An entry leaves the list when its answer is on screen (its live row is
//! written) or when it turns out not to need translating. A line that fails
//! is kept with its tries counted: it gets one more try in a later session
//! or after a model switch, and is dropped after that.
//!
//! [`SeenList`] holds the entries; where they are kept is a [`SeenStore`].
//! During play, changes always go to RPGT's own versioned `seen.json`
//! ([`FileStore`]) so load-time mode does not rewrite the translation file on
//! every queued line (which made `RPGMrtLoadTime.js` reload and parse the
//! whole file on the game's main thread 10–40 times a minute). In load-time
//! mode, the translation file's `seen` section
//! (`engine::mvmz::translation_file::TranslationFileStore`) is updated when
//! live answers are published, when the session ends, or when Inject rebuilds
//! the file. On resume, RPGT reads the newer of the two so a crash loses
//! nothing.

use super::Item;
use anyhow::Result;
use std::path::{Path, PathBuf};

/// How many times a line is asked before it is dropped from the list.
pub(crate) const MAX_TRIES: u32 = 2;

/// The file name, beside the coverage `queue.json`.
pub(crate) use crate::game_store::SEEN_FILE as FILE_NAME;

/// One queued line and how it maps to the game.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct SeenEntry {
    /// The text as seen, or the extracted line queued for its area.
    pub text: String,
    /// The extracted line the drawn text resolved to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Drawn text that matches no extracted line.
    #[serde(default)]
    pub runtime_only: bool,
    /// The player saw it, rather than it being queued with its area.
    #[serde(default)]
    pub seen: bool,
    /// Times the model was asked and the answer failed the checks.
    #[serde(default)]
    pub tries: u32,
    /// Where the player saw it: the window kind, the scene, the speaker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<super::shown::Shown>,
}

impl SeenEntry {
    pub(crate) fn item(&self) -> Item {
        Item {
            text: self.text.clone(),
            source: self.source.clone(),
            runtime_only: self.runtime_only,
            seen: self.seen,
            shown: self.shown.clone(),
        }
    }

    /// The line kind as the file records it.
    pub(crate) fn mapping(&self) -> &'static str {
        if self.runtime_only {
            "runtime-only"
        } else if self.source.is_some() {
            "pattern"
        } else {
            "extracted"
        }
    }
}

/// How far the last stretch of work got before it stopped, so a paused card
/// comes back as it was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stretch {
    pub done: usize,
    pub total: usize,
}

/// What a store holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SeenRecord {
    pub entries: Vec<SeenEntry>,
    pub stretch: Option<Stretch>,
}

/// Where a seen list is kept.
pub(crate) trait SeenStore: Send {
    fn load(&self) -> Result<SeenRecord>;
    fn save(&mut self, record: &SeenRecord) -> Result<()>;
    /// Wait until every save is on disk.
    fn flush(&self) {}
}

/// A versioned JSON file, written atomically on every change.
pub(crate) struct FileStore {
    path: PathBuf,
    keep_empty: bool,
}

impl FileStore {
    pub(crate) fn at(path: PathBuf) -> Self {
        Self {
            path,
            keep_empty: false,
        }
    }

    /// The list of one game and pair, in RPGT's data folder.
    pub(crate) fn for_game(game: &Path, source: &str, target: &str) -> Result<Self> {
        Ok(Self::at(crate::game_store::pair_file(
            game, source, target, FILE_NAME,
        )?))
    }

    /// Like [`Self::for_game`], but keeps an empty `seen.json` on disk until
    /// synced to the translation file so crash recovery knows the list was
    /// emptied.
    pub(crate) fn for_game_keep_empty(game: &Path, source: &str, target: &str) -> Result<Self> {
        let mut store = Self::for_game(game, source, target)?;
        store.keep_empty = true;
        Ok(store)
    }
}

impl SeenStore for FileStore {
    fn load(&self) -> Result<SeenRecord> {
        crate::game_store::read_seen(&self.path)
    }

    fn save(&mut self, record: &SeenRecord) -> Result<()> {
        if self.keep_empty {
            crate::game_store::write_seen_keep_empty(&self.path, record)
        } else {
            crate::game_store::write_seen(&self.path, record)
        }
    }
}

fn mtime(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// Read `seen.json` when it is at least as new as the translation file at
/// `translation_path`, or when the translation file has no Auto fix `text`
/// entries and `seen.json` has some. Returns `Ok(None)` when `seen.json` is
/// absent or the translation file is strictly newer with its own entries.
pub(crate) fn pending_file_record(
    game: &Path,
    source: &str,
    target: &str,
    translation_path: Option<&Path>,
    translation_has_entries: bool,
) -> Result<Option<SeenRecord>> {
    let path = crate::game_store::pair_file(game, source, target, FILE_NAME)?;
    if !path.is_file() {
        return Ok(None);
    }
    let trans_strictly_newer = match (mtime(&path), translation_path.and_then(mtime)) {
        (Some(fm), Some(tm)) => tm > fm,
        _ => false,
    };
    if trans_strictly_newer && translation_has_entries {
        return Ok(None);
    }
    let record = crate::game_store::read_seen(&path)?;
    if trans_strictly_newer && record.entries.is_empty() {
        return Ok(None);
    }
    Ok(Some(record))
}

/// Load the newer of `seen.json` and the translation file without writing to
/// either. Returns `(record, file_exists)` so callers know whether `seen.json`
/// still needs syncing to the translation file at session end.
fn load_latest(
    file: &FileStore,
    translation: &crate::engine::mvmz::translation_file::TranslationFileStore,
) -> Result<(SeenRecord, bool)> {
    let file_exists = file.path.is_file();
    let trans_path = translation.existing();
    match (file_exists, trans_path) {
        (false, None) => Ok((SeenRecord::default(), false)),
        (true, None) => Ok((file.load()?, true)),
        (false, Some(_)) => Ok((translation.load()?, false)),
        (true, Some(trans_path)) => {
            let trans_strictly_newer = match (mtime(&file.path), mtime(&trans_path)) {
                (Some(fm), Some(tm)) => tm > fm,
                _ => false,
            };
            if trans_strictly_newer {
                let trans_rec = translation.load()?;
                if !trans_rec.entries.is_empty() {
                    return Ok((trans_rec, true));
                }
                let file_rec = file.load()?;
                if !file_rec.entries.is_empty() {
                    return Ok((file_rec, true));
                }
                Ok((trans_rec, true))
            } else {
                Ok((file.load()?, true))
            }
        }
    }
}

/// `record` with the lines only `old` has after its own, keeping the
/// stretch of whichever has one.
fn merged(mut record: SeenRecord, old: SeenRecord) -> SeenRecord {
    for entry in old.entries {
        if !record.entries.iter().any(|kept| kept.text == entry.text) {
            record.entries.push(entry);
        }
    }
    record.stretch = record.stretch.or(old.stretch);
    record
}

/// A list kept in memory only: previews and tests.
#[derive(Default)]
pub(crate) struct MemoryStore;

impl SeenStore for MemoryStore {
    fn load(&self) -> Result<SeenRecord> {
        Ok(SeenRecord::default())
    }

    fn save(&mut self, _: &SeenRecord) -> Result<()> {
        Ok(())
    }
}

/// A store whose saves run on a worker thread, latest record first: a save
/// returns at once, and saves queued while one is written collapse into one.
/// A failed write is returned by the next save. Dropping the store waits for
/// the last write.
pub(crate) struct Background {
    state: std::sync::Arc<(std::sync::Mutex<Pending>, std::sync::Condvar)>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// Loads read the record the worker will write, not the file behind it.
    latest: Option<SeenRecord>,
    loaded: SeenRecord,
}

#[derive(Default)]
struct Pending {
    record: Option<SeenRecord>,
    error: Option<anyhow::Error>,
    writing: bool,
    closed: bool,
}

impl Background {
    pub(crate) fn new(store: Box<dyn SeenStore>) -> Self {
        let loaded = store.load().unwrap_or_default();
        let state = std::sync::Arc::new((
            std::sync::Mutex::new(Pending::default()),
            std::sync::Condvar::new(),
        ));
        let shared = state.clone();
        let worker = Some(
            std::thread::Builder::new()
                .name("seen-list writer".into())
                .spawn(move || write_loop(store, &shared))
                .expect("could not start the seen list writer"),
        );
        Self {
            state,
            worker,
            latest: None,
            loaded,
        }
    }

    fn wait(&self) {
        let (lock, wake) = &*self.state;
        let mut pending = lock.lock().unwrap_or_else(|error| error.into_inner());
        while pending.record.is_some() || pending.writing {
            pending = wake
                .wait(pending)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
}

fn write_loop(
    mut store: Box<dyn SeenStore>,
    state: &(std::sync::Mutex<Pending>, std::sync::Condvar),
) {
    let (lock, wake) = state;
    let mut pending = lock.lock().unwrap_or_else(|error| error.into_inner());
    loop {
        if let Some(record) = pending.record.take() {
            pending.writing = true;
            drop(pending);
            let result = store.save(&record);
            pending = lock.lock().unwrap_or_else(|error| error.into_inner());
            pending.writing = false;
            pending.error = result.err();
            wake.notify_all();
            continue;
        }
        if pending.closed {
            return;
        }
        pending = wake
            .wait(pending)
            .unwrap_or_else(|error| error.into_inner());
    }
}

impl SeenStore for Background {
    fn flush(&self) {
        self.wait();
    }

    fn load(&self) -> Result<SeenRecord> {
        Ok(self.latest.clone().unwrap_or_else(|| self.loaded.clone()))
    }

    fn save(&mut self, record: &SeenRecord) -> Result<()> {
        self.latest = Some(record.clone());
        let (lock, wake) = &*self.state;
        let mut pending = lock.lock().unwrap_or_else(|error| error.into_inner());
        pending.record = Some(record.clone());
        let error = pending.error.take();
        wake.notify_all();
        match error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        {
            let (lock, wake) = &*self.state;
            let mut pending = lock.lock().unwrap_or_else(|error| error.into_inner());
            pending.closed = true;
            wake.notify_all();
        }
        let error = match self.worker.take().map(std::thread::JoinHandle::join) {
            Some(Err(_)) => Some(anyhow::anyhow!("the seen-list writer stopped unexpectedly")),
            _ => self
                .state
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .error
                .take(),
        };
        if let Some(error) = error {
            let detail = format!("Auto fix: could not save the seen list: {error:#}");
            eprintln!("{detail}");
            crate::activity::problem(
                None,
                crate::activity::Severity::Warning,
                &detail,
                "Some lines may be missing when Auto fix resumes.",
            );
        }
    }
}

struct SyncTarget {
    translation: crate::engine::mvmz::translation_file::TranslationFileStore,
    file_path: PathBuf,
}

/// The seen list of one game and pair.
pub struct SeenList {
    store: Box<dyn SeenStore>,
    entries: Vec<SeenEntry>,
    stretch: Option<Stretch>,
    /// What opening the list took out of it, for the session to report.
    tidied: Option<super::growth::Tidied>,
    /// In load-time mode, where the seen list is flushed when the session ends.
    sync_target: Option<SyncTarget>,
    /// Whether `seen.json` has changes not yet synced to the translation file.
    dirty: bool,
}

impl Default for SeenList {
    fn default() -> Self {
        Self {
            store: Box::new(MemoryStore),
            entries: Vec::new(),
            stretch: None,
            tidied: None,
            sync_target: None,
            dirty: false,
        }
    }
}

impl SeenList {
    #[cfg(test)]
    pub(crate) fn open(store: impl SeenStore + 'static) -> Result<Self> {
        let record = store.load()?;
        Ok(Self {
            store: Box::new(store),
            entries: record.entries,
            stretch: record.stretch,
            tidied: None,
            sync_target: None,
            dirty: false,
        })
    }

    /// The list of one game and pair in the store its mode uses. In copy mode,
    /// what the translation file still holds moves into `seen.json`. In
    /// load-time mode, changes stay in `seen.json` during play and are synced
    /// to the translation file on live publish, session end, or Inject.
    pub fn for_game(game: &Path, source: &str, target: &str, load_time: bool) -> Result<Self> {
        let translation = crate::engine::mvmz::translation_file::TranslationFileStore::for_game(
            game, source, target,
        );
        let mut list = if load_time {
            let mut file = FileStore::for_game_keep_empty(game, source, target)?;
            let file_path = file.path.clone();
            let (mut record, file_exists) = load_latest(&file, &translation)?;
            let tidied = super::growth::tidy(&mut record.entries);
            if tidied.is_some() {
                file.save(&record)?;
            }
            Self {
                store: Box::new(file),
                entries: record.entries,
                stretch: record.stretch,
                tidied,
                sync_target: Some(SyncTarget {
                    translation,
                    file_path,
                }),
                dirty: file_exists || tidied.is_some(),
            }
        } else {
            let file: Box<dyn SeenStore> = Box::new(FileStore::for_game(game, source, target)?);
            let mut translation: Box<dyn SeenStore> = Box::new(translation);
            Self::carried(file, translation.as_mut())?
        };
        // The list is saved on every change while the game plays; the game
        // page changes it on the UI thread, so the writes go to a worker.
        let store = std::mem::replace(&mut list.store, Box::new(MemoryStore));
        list.store = Box::new(Background::new(store));
        Ok(list)
    }

    /// Open `active`, moving into it whatever `other` still holds. Steps
    /// of a growing line and number variants leave the list
    /// ([`super::growth::tidy`]).
    pub(crate) fn carried(
        mut active: Box<dyn SeenStore>,
        other: &mut dyn SeenStore,
    ) -> Result<Self> {
        let mut record = active.load()?;
        let old = other.load()?;
        let moved = !old.entries.is_empty();
        if moved {
            record = merged(record, old);
        }
        let tidied = super::growth::tidy(&mut record.entries);
        if moved || tidied.is_some() {
            active.save(&record)?;
        }
        if moved {
            other.save(&SeenRecord::default())?;
        }
        Ok(Self {
            store: active,
            entries: record.entries,
            stretch: record.stretch,
            tidied,
            sync_target: None,
            dirty: false,
        })
    }

    /// What opening the list took out of it, once.
    pub(crate) fn take_tidied(&mut self) -> Option<super::growth::Tidied> {
        self.tidied.take()
    }

    /// What a game and pair still has, without holding the list: the line
    /// count and the paused stretch, for the game page.
    pub fn peek(
        game: &Path,
        source: &str,
        target: &str,
        load_time: bool,
    ) -> Result<(usize, Stretch)> {
        let file = FileStore::for_game(game, source, target)?;
        let translation = crate::engine::mvmz::translation_file::TranslationFileStore::for_game(
            game, source, target,
        );
        let record = if load_time {
            load_latest(&file, &translation)?.0
        } else {
            merged(file.load()?, translation.load()?)
        };
        let left = record.entries.len();
        let done = record.stretch.map_or(0, |stretch| stretch.done);
        Ok((
            left,
            Stretch {
                done,
                total: done + left,
            },
        ))
    }

    /// Write the current seen list into the translation file (in load-time
    /// mode) and remove `seen.json` once persisted. No-op in copy mode or
    /// when nothing changed since the last sync.
    pub fn sync(&mut self) -> Result<()> {
        self.store.flush();
        let Some(target) = &mut self.sync_target else {
            return Ok(());
        };
        if !self.dirty && !target.file_path.is_file() {
            return Ok(());
        }
        if self.entries.is_empty() {
            self.stretch = None;
        }
        let record = SeenRecord {
            entries: self.entries.clone(),
            stretch: self.stretch,
        };
        // A2: persist into the translation file first; only remove seen.json
        // after that write succeeds.
        target.translation.save(&record)?;
        match std::fs::remove_file(&target.file_path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        self.dirty = false;
        Ok(())
    }

    pub(crate) fn entries(&self) -> &[SeenEntry] {
        &self.entries
    }

    /// The stretch saved when work last stopped.
    pub(crate) fn stretch(&self) -> Option<Stretch> {
        self.stretch
    }

    /// Keep how far the work got, for the paused card.
    pub(crate) fn set_stretch(&mut self, stretch: Option<Stretch>) -> Result<()> {
        if self.stretch == stretch {
            return Ok(());
        }
        self.stretch = stretch;
        self.save()
    }

    fn save(&mut self) -> Result<()> {
        if self.entries.is_empty() {
            self.stretch = None;
        }
        self.dirty = true;
        self.store.save(&SeenRecord {
            entries: self.entries.clone(),
            stretch: self.stretch,
        })
    }

    /// Wait until every change is saved.
    #[cfg(any(test, feature = "gui-test-support"))]
    pub fn flush(&self) {
        self.store.flush();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Record queued lines. A line already listed keeps its tries and
    /// becomes seen when the player saw it. Saves once for the lot.
    pub fn add(&mut self, items: &[Item]) -> Result<()> {
        let mut changed = false;
        for item in items {
            match self
                .entries
                .iter_mut()
                .find(|entry| entry.text == item.text)
            {
                Some(entry) => {
                    if item.seen && !entry.seen {
                        entry.seen = true;
                        changed = true;
                    }
                    if entry.source.is_none() && item.source.is_some() {
                        entry.source = item.source.clone();
                        changed = true;
                    }
                    if entry.shown.is_none() && item.shown.is_some() {
                        entry.shown = item.shown.clone();
                        changed = true;
                    }
                }
                None => {
                    self.entries.push(SeenEntry {
                        text: item.text.clone(),
                        source: item.source.clone(),
                        runtime_only: item.runtime_only,
                        seen: item.seen,
                        tries: 0,
                        shown: item.shown.clone(),
                    });
                    changed = true;
                }
            }
        }
        if changed {
            self.save()?;
        }
        Ok(())
    }

    /// A batch's outcome: lines on screen or not needing translation leave;
    /// failed lines count a try, and those out of tries leave too. Returns
    /// the lines dropped after their last try.
    pub(crate) fn settle(&mut self, done: &[String], failed: &[String]) -> Result<Vec<String>> {
        let before = self.entries.clone();
        self.entries.retain(|entry| !done.contains(&entry.text));
        let mut dropped = Vec::new();
        for entry in &mut self.entries {
            if failed.contains(&entry.text) {
                entry.tries += 1;
                if entry.tries >= MAX_TRIES {
                    dropped.push(entry.text.clone());
                }
            }
        }
        self.entries.retain(|entry| !dropped.contains(&entry.text));
        if self.entries != before {
            self.save()?;
        }
        Ok(dropped)
    }

    /// Take lines out that turned out to be steps of a longer line.
    pub(crate) fn remove(&mut self, texts: &[String]) -> Result<()> {
        let before = self.entries.len();
        self.entries.retain(|entry| !texts.contains(&entry.text));
        if self.entries.len() != before {
            self.save()?;
        }
        Ok(())
    }

    /// Empty the list ("Forget these lines").
    pub fn clear(&mut self) -> Result<()> {
        self.entries.clear();
        self.save()
    }
}
