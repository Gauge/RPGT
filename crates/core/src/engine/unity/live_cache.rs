use crate::cache::{
    commit_dirty_batch, file_revision, game_cache_files, CacheVal, DisplacedBackup, FileRevision,
    TranslationCache,
};
use anyhow::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Maximum frequency of background shared-cache writes during a Unity live
/// play session. Answers are still delivered to the game bridge immediately
/// from memory; exit, Stop, and model switches flush synchronously.
const FLUSH_INTERVAL: Duration = Duration::from_secs(2);

/// A play worker keeps one in-memory session cache per language pair, serves
/// answers immediately to the game bridge, and persists dirty entries on a
/// debounced background writer (at most once per `FLUSH_INTERVAL`) with
/// synchronous flushes on exit, Stop, model switch, and pair switch.
pub(super) struct LiveCache {
    pair: Option<Pair>,
    writer: DebouncedWriter,
}

impl Default for LiveCache {
    fn default() -> Self {
        Self::with_interval(FLUSH_INTERVAL)
    }
}

impl LiveCache {
    pub(super) fn with_interval(interval: Duration) -> Self {
        Self {
            pair: None,
            writer: DebouncedWriter::new(interval),
        }
    }

    fn ensure_pair(
        &mut self,
        game: &Path,
        source: &str,
        target: &str,
    ) -> Result<&mut TranslationCache> {
        let pair_changed = self
            .pair
            .as_ref()
            .is_some_and(|p| p.source != source || p.target != target);
        if pair_changed {
            self.flush_sync()?;
            self.pair = None;
        }
        if self.pair.is_none() {
            self.pair = Some(Pair {
                paths: game_cache_files(game, source, target)?,
                source: source.to_owned(),
                target: target.to_owned(),
                read: None,
            });
        }
        let pair = self.pair.as_mut().expect("pair chosen");
        let current: Vec<_> = pair
            .paths
            .iter()
            .map(|path| file_revision(path))
            .collect::<Result<_>>()?;
        match &mut pair.read {
            None => {
                let mut cache = TranslationCache::for_game(game, source, target)?;
                cache.set_deferred_flush(true);
                pair.read = Some((current, cache));
            }
            Some((prev, cache)) if *prev != current => {
                cache.reload_base(game)?;
                *prev = current;
            }
            Some(_) => {}
        }
        Ok(&mut pair.read.as_mut().expect("cache opened").1)
    }

    pub(super) fn read(
        &mut self,
        game: &Path,
        source: &str,
        target: &str,
    ) -> Result<&TranslationCache> {
        Ok(self.ensure_pair(game, source, target)?)
    }

    pub(super) fn session_mut(
        &mut self,
        game: &Path,
        source: &str,
        target: &str,
    ) -> Result<&mut TranslationCache> {
        self.ensure_pair(game, source, target)
    }

    /// Hand any newly staged dirty entries to the debounced background writer
    /// without blocking the game bridge.
    pub(super) fn schedule_flush(&mut self) -> Result<()> {
        let Some(cache) = self
            .pair
            .as_mut()
            .and_then(|p| p.read.as_mut())
            .map(|(_, cache)| cache)
        else {
            return Ok(());
        };
        if !cache.has_dirty() {
            return Ok(());
        }
        let mutations = cache.take_dirty_mutations();
        self.writer.enqueue(
            &cache.path,
            &cache.source_lang,
            &cache.target_lang,
            mutations,
        )
    }

    /// Persist all pending in-memory answers to disk synchronously.
    pub(super) fn flush_sync(&mut self) -> Result<()> {
        self.schedule_flush()?;
        self.writer.flush_sync()
    }
}

impl Drop for LiveCache {
    fn drop(&mut self) {
        let _ = self.flush_sync();
    }
}

struct Pair {
    paths: Vec<PathBuf>,
    source: String,
    target: String,
    read: Option<(Vec<Option<FileRevision>>, TranslationCache)>,
}

type DirtyMutations = HashMap<String, (Option<CacheVal>, Option<CacheVal>)>;

struct PendingBatch {
    path: PathBuf,
    source_lang: String,
    target_lang: String,
    mutations: DirtyMutations,
}

#[derive(Default)]
struct WriterState {
    pending: Option<PendingBatch>,
    next_write_at: Option<Instant>,
    flush_now: bool,
    requested_gen: u64,
    flushed_gen: u64,
    shutdown: bool,
    last_error: Option<String>,
}

struct DebouncedWriter {
    interval: Duration,
    state: Arc<(Mutex<WriterState>, Condvar)>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl DebouncedWriter {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            state: Arc::new((Mutex::new(WriterState::default()), Condvar::new())),
            thread: None,
        }
    }

    fn ensure_started(&mut self) {
        if self.thread.is_some() {
            return;
        }
        let state = Arc::clone(&self.state);
        self.thread = Some(
            std::thread::Builder::new()
                .name("rpgt-unity-cache-writer".into())
                .spawn(move || writer_loop(state))
                .expect("spawn unity cache writer"),
        );
    }

    fn enqueue(
        &mut self,
        path: &Path,
        source_lang: &str,
        target_lang: &str,
        mutations: DirtyMutations,
    ) -> Result<()> {
        if mutations.is_empty() {
            return Ok(());
        }
        self.ensure_started();
        let needs_flush_other = {
            let (lock, _) = &*self.state;
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .pending
                .as_ref()
                .is_some_and(|pending| pending.path != path)
        };
        if needs_flush_other {
            self.flush_sync()?;
        }
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let batch = guard.pending.get_or_insert_with(|| PendingBatch {
            path: path.to_path_buf(),
            source_lang: source_lang.to_owned(),
            target_lang: target_lang.to_owned(),
            mutations: HashMap::new(),
        });
        for (key, (before, desired)) in mutations {
            match batch.mutations.entry(key) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert((before, desired));
                }
                std::collections::hash_map::Entry::Occupied(mut slot) => {
                    let (_, current_desired) = slot.get_mut();
                    match (&*current_desired, desired) {
                        (Some(old), Some(new)) if new.rank() < old.rank() => {}
                        (_, next) => *current_desired = next,
                    }
                }
            }
        }
        if guard.next_write_at.is_none() {
            guard.next_write_at = Some(Instant::now() + self.interval);
            cv.notify_all();
        }
        Ok(())
    }

    fn flush_sync(&mut self) -> Result<()> {
        if self.thread.is_none() {
            return Ok(());
        }
        let (lock, cv) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if guard.pending.is_none() && guard.flushed_gen >= guard.requested_gen {
            if let Some(error) = guard.last_error.take() {
                anyhow::bail!("{error}");
            }
            return Ok(());
        }
        guard.requested_gen += 1;
        let target = guard.requested_gen;
        guard.flush_now = true;
        cv.notify_all();
        while guard.flushed_gen < target {
            guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        if let Some(error) = guard.last_error.take() {
            anyhow::bail!("{error}");
        }
        Ok(())
    }
}

impl Drop for DebouncedWriter {
    fn drop(&mut self) {
        if let Some(handle) = self.thread.take() {
            let (lock, cv) = &*self.state;
            {
                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                guard.shutdown = true;
                guard.flush_now = true;
                cv.notify_all();
            }
            let _ = handle.join();
        }
    }
}

fn writer_loop(state: Arc<(Mutex<WriterState>, Condvar)>) {
    let mut displaced_backup: Option<(PathBuf, Option<DisplacedBackup>)> = None;
    let (lock, cv) = &*state;
    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if guard.pending.is_some() {
            let now = Instant::now();
            let due =
                guard.flush_now || guard.shutdown || guard.next_write_at.is_none_or(|at| now >= at);
            if !due {
                let wait = guard
                    .next_write_at
                    .map(|at| at.saturating_duration_since(now))
                    .unwrap_or_default();
                let (next_guard, _) = cv
                    .wait_timeout(guard, wait)
                    .unwrap_or_else(|e| e.into_inner());
                guard = next_guard;
                continue;
            }
            let batch = guard.pending.take().expect("checked pending");
            let gen = guard.requested_gen;
            guard.next_write_at = None;
            guard.flush_now = false;
            drop(guard);

            let backup_slot = match &mut displaced_backup {
                Some((path, slot)) if *path == batch.path => slot,
                slot => {
                    *slot = Some((batch.path.clone(), None));
                    &mut slot.as_mut().expect("initialized").1
                }
            };
            let result = commit_dirty_batch(
                &batch.path,
                &batch.source_lang,
                &batch.target_lang,
                &batch.mutations,
                backup_slot,
            );

            guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if let Err(error) = result {
                guard.last_error = Some(format!("{error:#}"));
            }
            if guard.pending.is_none() {
                guard.flushed_gen = guard.flushed_gen.max(gen);
                cv.notify_all();
            }
            continue;
        }
        if guard.flushed_gen < guard.requested_gen {
            guard.flushed_gen = guard.requested_gen;
            cv.notify_all();
        }
        if guard.shutdown {
            break;
        }
        guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
    }
}
