//! Background live/cache publisher and optional dispatch profiler used by
//! `pipeline::dispatch`.

use super::{publish, Stats};
use crate::cache::TranslationCache;
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

/// Periodic shared-cache checkpoint interval (not a user setting, per I6).
/// Bounding full-cache rewrites to once per 10 s avoids quadratic write
/// amplification on large games while capping abrupt-crash loss to ~10 s of
/// answers.
pub(super) const CACHE_CHECKPOINT_INTERVAL: Duration = Duration::from_secs(10);

/// Minimum interval between coalesced live publishes in Translate mode (not a
/// user setting, per I6). Just under the load-time plugin's 2.5 s reload poll
/// so a running game stays fresh while fast batches coalesce into one write.
pub(super) const LIVE_PUBLISH_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct DispatchProfile {
    pub enabled: bool,
    pub refill_calls: usize,
    pub refill_underfilled_calls: usize,
    pub empty_resource_check: usize,
    pub empty_cooling_down: usize,
    pub empty_guests: usize,
    pub empty_first_title: usize,
    pub empty_ramp_or_backoff: usize,
    pub empty_window_end: usize,
    pub empty_dep_gate: usize,
    pub skipped_dep_earlier_undispatched: usize,
    pub skipped_dep_earlier_active: usize,
    pub skipped_dep_earlier_completed: usize,
    pub skipped_dep_active: usize,
    pub recv_waits: usize,
    pub recv_waits_with_empty_slot: usize,
    pub ns_play_events: u64,
    pub ns_dep_scan: u64,
    pub ns_batch_prompt: u64,
    pub ns_dispatch_other: u64,
    pub ns_sections_dispatch: u64,
    pub ns_recv_wait: u64,
    pub ns_recv_wait_with_empty_slot: u64,
    pub ns_publish_one: u64,
    pub ns_bg_dispatch: u64,
    pub ns_sections_reply: u64,
    active_slot_ns: u128,
    wall_ns: u128,
    steady_active_slot_ns: u128,
    steady_wall_ns: u128,
    last_sample: Option<Instant>,
    max_width: usize,
    pub dispatches: usize,
    pub replies: usize,
}

impl DispatchProfile {
    pub(super) fn new(max_width: usize) -> Self {
        let enabled = std::env::var_os("RPGMRT_DISPATCH_PROFILE").is_some();
        Self {
            enabled,
            last_sample: enabled.then(Instant::now),
            max_width: max_width.max(1),
            ..Self::default()
        }
    }

    pub(super) fn sample_active(&mut self, active_len: usize, steady: bool) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        if let Some(prev) = self.last_sample.replace(now) {
            let dt = now.duration_since(prev).as_nanos();
            self.wall_ns += dt;
            self.active_slot_ns += dt * active_len as u128;
            if steady {
                self.steady_wall_ns += dt;
                self.steady_active_slot_ns += dt * active_len as u128;
            }
        }
    }

    pub(super) fn report(&self, log: &mut dyn FnMut(&str)) {
        if !self.enabled {
            return;
        }
        let avg = if self.wall_ns > 0 {
            self.active_slot_ns as f64 / self.wall_ns as f64
        } else {
            0.0
        };
        let steady_avg = if self.steady_wall_ns > 0 {
            self.steady_active_slot_ns as f64 / self.steady_wall_ns as f64
        } else {
            0.0
        };
        let util = avg / self.max_width as f64 * 100.0;
        let steady_util = steady_avg / self.max_width as f64 * 100.0;
        let ms = |ns: u64| ns as f64 / 1_000_000.0;
        log(&format!(
            "DISPATCH_PROFILE util={util:.1}% ({avg:.2}/{}) steady={steady_util:.1}% ({steady_avg:.2}/{}) wall_s={:.2} steady_s={:.2} dispatches={} replies={}",
            self.max_width,
            self.max_width,
            self.wall_ns as f64 / 1e9,
            self.steady_wall_ns as f64 / 1e9,
            self.dispatches,
            self.replies,
        ));
        log(&format!(
            "DISPATCH_IDLE refill_calls={} underfilled={} empty_window_end={} empty_dep_gate={} empty_ramp_backoff={} empty_resource={} empty_cooldown={} empty_guests={} empty_title={} recv_waits={} recv_waits_empty={}",
            self.refill_calls,
            self.refill_underfilled_calls,
            self.empty_window_end,
            self.empty_dep_gate,
            self.empty_ramp_or_backoff,
            self.empty_resource_check,
            self.empty_cooling_down,
            self.empty_guests,
            self.empty_first_title,
            self.recv_waits,
            self.recv_waits_with_empty_slot,
        ));
        log(&format!(
            "DISPATCH_DEPS skip_earlier_undisp={} skip_earlier_active={} skip_earlier_completed={} skip_active={}",
            self.skipped_dep_earlier_undispatched,
            self.skipped_dep_earlier_active,
            self.skipped_dep_earlier_completed,
            self.skipped_dep_active,
        ));
        log(&format!(
            "DISPATCH_TIME_MS play_events={:.1} dep_scan={:.1} batch_prompt={:.1} dispatch_other={:.1} sections_disp={:.1} publish_one={:.1} bg_disp={:.1} sections_reply={:.1} recv_wait={:.1} recv_wait_empty={:.1}",
            ms(self.ns_play_events),
            ms(self.ns_dep_scan),
            ms(self.ns_batch_prompt),
            ms(self.ns_dispatch_other),
            ms(self.ns_sections_dispatch),
            ms(self.ns_publish_one),
            ms(self.ns_bg_dispatch),
            ms(self.ns_sections_reply),
            ms(self.ns_recv_wait),
            ms(self.ns_recv_wait_with_empty_slot),
        ));
    }
}

pub(super) struct BgPublishJob {
    pub cache_entries: Vec<(String, String, serde_json::Map<String, serde_json::Value>)>,
    pub scene_edits: BTreeMap<String, crate::cache::SceneEdit>,
    pub live_answers: Vec<(String, String)>,
    pub flush_cache: bool,
    pub flush_scene: bool,
    pub flush_live: bool,
    pub sync_done: Option<std::sync::mpsc::SyncSender<()>>,
}

#[derive(Default)]
pub(super) struct BgPublishOutcome {
    pub live_published: publish::LivePublished,
    pub scene_translated: usize,
}

pub(super) struct BgPublishDone {
    pub result: anyhow::Result<BgPublishOutcome>,
    pub logs: Vec<String>,
}

pub(super) fn committed_cache(
    path: std::path::PathBuf,
    (source, target): (&str, &str),
    game: &std::path::Path,
) -> anyhow::Result<TranslationCache> {
    let mut cache = TranslationCache::at(path, source, target)?;
    cache.read_game_overrides(game)?;
    Ok(cache)
}

#[allow(clippy::too_many_arguments)]
fn run_bg_publisher(
    live: publish::Live<'_>,
    cache_path: std::path::PathBuf,
    source_lang: String,
    target_lang: String,
    fast_live: bool,
    rx: std::sync::mpsc::Receiver<BgPublishJob>,
    done_tx: std::sync::mpsc::Sender<BgPublishDone>,
    wake_dispatch: impl Fn(),
) {
    // Keep parsed original data files for the duration of the run so repeated
    // live publishes never re-read or re-parse the same file from disk.
    let _snapshot = crate::engine::snapshot::enter_for_game(live.game);
    let mut last_disk_rev = crate::cache::file_revision(&cache_path).ok().flatten();
    let mut pub_cache = match committed_cache(
        cache_path.clone(),
        (&source_lang, &target_lang),
        &live.game.path,
    ) {
        Ok(cache) => cache,
        Err(error) => {
            if let Ok(job) = rx.recv() {
                let _ = done_tx.send(BgPublishDone {
                    result: Err(error),
                    logs: Vec::new(),
                });
                wake_dispatch();
                if let Some(sync) = job.sync_done {
                    let _ = sync.send(());
                }
            }
            return;
        }
    };
    let mut pending_scene_edits = BTreeMap::new();
    let mut pending_live: Vec<(String, String)> = Vec::new();
    while let Ok(job) = rx.recv() {
        let mut logs = Vec::new();
        let mut log_line = |line: &str| logs.push(line.to_owned());
        let result = (|| -> anyhow::Result<BgPublishOutcome> {
            let mut outcome = BgPublishOutcome::default();
            for (source, answer, meta) in job.cache_entries {
                pub_cache.put_with_meta(&source, &answer, meta);
            }
            pending_scene_edits.extend(job.scene_edits);
            pending_live.extend(job.live_answers);
            if job.flush_cache && job.flush_scene && !pending_scene_edits.is_empty() {
                outcome.scene_translated += publish::checkpoint(
                    live.game,
                    &mut pub_cache,
                    &mut pending_scene_edits,
                    &mut log_line,
                )?;
                if !fast_live {
                    last_disk_rev = crate::cache::file_revision(&cache_path)?;
                }
            } else {
                if job.flush_cache && (!fast_live || pub_cache.has_dirty()) {
                    pub_cache.flush()?;
                    if !fast_live {
                        last_disk_rev = crate::cache::file_revision(&cache_path)?;
                    }
                }
                if job.flush_scene && !pending_scene_edits.is_empty() {
                    outcome.scene_translated += publish::publish_scene_edits(
                        live.game,
                        &mut pub_cache,
                        &mut pending_scene_edits,
                        &mut log_line,
                    )?;
                }
            }
            if job.flush_live && !pending_live.is_empty() {
                let answers = std::mem::take(&mut pending_live);
                if fast_live {
                    // Resolve the pending overlay against the current shared
                    // cache before showing it. A checkpoint persists the same
                    // mutations through the same precedence rule under lock.
                    let revision = crate::cache::file_revision(&cache_path)?;
                    if revision != last_disk_rev
                        || revision.is_some_and(|revision| !revision.is_reliable())
                    {
                        pub_cache.reload_base(&live.game.path)?;
                        // Record the revision sampled before loading so a
                        // subsequent concurrent commit is still detected.
                        last_disk_rev = revision;
                    }
                } else if !job.flush_cache {
                    publish::sync_disk_higher_rank(
                        &mut pub_cache,
                        &cache_path,
                        &source_lang,
                        &target_lang,
                        &answers,
                        &mut last_disk_rev,
                    )?;
                }
                let borrowed: Vec<(&str, String)> = answers
                    .iter()
                    .map(|(source, answer)| (source.as_str(), answer.clone()))
                    .collect();
                live.batch(
                    &pub_cache,
                    &borrowed,
                    &mut outcome.live_published,
                    &mut log_line,
                )?;
            }
            Ok(outcome)
        })();
        let _ = done_tx.send(BgPublishDone { result, logs });
        wake_dispatch();
        if let Some(sync) = job.sync_done {
            let _ = sync.send(());
        }
    }
}

pub(super) struct BgPublisher {
    pub tx: std::sync::mpsc::Sender<BgPublishJob>,
    pub done_rx: std::sync::mpsc::Receiver<BgPublishDone>,
    pub in_flight: usize,
    pub staged_cache: HashMap<String, (String, serde_json::Map<String, serde_json::Value>)>,
    pub staged_live: Vec<(String, String)>,
    pub last_live_publish: Option<Instant>,
    pub sync_first_live: bool,
    pub fast_live: bool,
}

impl BgPublisher {
    pub(super) fn receive_event<T>(
        publisher: Option<&Self>,
        replies: &std::sync::mpsc::Receiver<T>,
        now: Instant,
        last_checkpoint: Instant,
    ) -> Result<T, std::sync::mpsc::RecvTimeoutError> {
        if publisher.is_some_and(|bg| bg.fast_live && bg.in_flight == 0) {
            replies.recv_timeout(
                (last_checkpoint + CACHE_CHECKPOINT_INTERVAL).saturating_duration_since(now),
            )
        } else {
            replies
                .recv()
                .map_err(|_| std::sync::mpsc::RecvTimeoutError::Disconnected)
        }
    }

    pub(super) fn spawn<'scope, 'env>(
        threads: &'scope std::thread::Scope<'scope, 'env>,
        live: publish::Live<'scope>,
        cache: &TranslationCache,
        fast_live: bool,
        wake_dispatch: impl Fn() + Send + 'scope,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let cache_path = cache.path.clone();
        let source_lang = cache.source_lang.clone();
        let target_lang = cache.target_lang.clone();
        let sync_first_live =
            !fast_live && !crate::engine::mvmz::translation_file::load_time(live.game, live.cfg);
        threads.spawn(move || {
            run_bg_publisher(
                live,
                cache_path,
                source_lang,
                target_lang,
                fast_live,
                rx,
                done_tx,
                || {
                    if fast_live {
                        wake_dispatch();
                    }
                },
            );
        });
        Self {
            tx,
            done_rx,
            in_flight: 0,
            staged_cache: HashMap::new(),
            staged_live: Vec::new(),
            last_live_publish: None,
            sync_first_live,
            fast_live,
        }
    }

    pub(super) fn stage(
        &mut self,
        cache: &TranslationCache,
        cache_updates: &[&str],
        live_answers: Vec<(&str, String)>,
    ) {
        for &source in cache_updates {
            if let Some((text, meta)) = cache.get_with_meta(source) {
                self.staged_cache
                    .insert(source.to_owned(), (text.to_owned(), meta.clone()));
            }
        }
        self.staged_live.extend(
            live_answers
                .into_iter()
                .map(|(source, answer)| (source.to_owned(), answer)),
        );
    }

    fn apply_done(
        &mut self,
        done: BgPublishDone,
        stats: &mut Stats,
        translated: &mut usize,
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<()> {
        for line in done.logs {
            log(&line);
        }
        let outcome = done.result?;
        stats.live_published.merge(outcome.live_published);
        *translated += outcome.scene_translated;
        Ok(())
    }

    fn poll_done(
        &mut self,
        stats: &mut Stats,
        translated: &mut usize,
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<()> {
        while let Ok(done) = self.done_rx.try_recv() {
            self.in_flight = self.in_flight.saturating_sub(1);
            self.apply_done(done, stats, translated, log)?;
        }
        Ok(())
    }

    fn wait_all(
        &mut self,
        stats: &mut Stats,
        translated: &mut usize,
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<()> {
        let mut result = Ok(());
        while self.in_flight > 0 {
            let done = self
                .done_rx
                .recv()
                .map_err(|_| anyhow::anyhow!("background live publisher exited unexpectedly"))?;
            self.in_flight -= 1;
            let completed = self.apply_done(done, stats, translated, log);
            result = result.and(completed);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn maybe_dispatch(
        &mut self,
        now: Instant,
        done: usize,
        total_batches: usize,
        last_checkpoint: &mut Instant,
        scene_checkpoint_done: &mut usize,
        scene_edits: &mut BTreeMap<String, crate::cache::SceneEdit>,
        stats: &mut Stats,
        translated: &mut usize,
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<()> {
        self.poll_done(stats, translated, log)?;
        let cache_due = done < total_batches
            && now.saturating_duration_since(*last_checkpoint) >= CACHE_CHECKPOINT_INTERVAL;
        let scene_due = cache_due
            || (done < total_batches
                && !scene_edits.is_empty()
                && done.saturating_sub(*scene_checkpoint_done) >= 3);
        let live_due = !self.staged_live.is_empty()
            && (self.fast_live
                || self.last_live_publish.is_none_or(|last| {
                    now.saturating_duration_since(last) >= LIVE_PUBLISH_INTERVAL
                }));
        if !(cache_due || scene_due || live_due) || self.in_flight > 0 {
            return Ok(());
        }
        let sync_now = live_due && self.last_live_publish.is_none() && self.sync_first_live;
        let cache_entries: Vec<_> = self
            .staged_cache
            .drain()
            .map(|(source, (answer, meta))| (source, answer, meta))
            .collect();
        let live_answers = std::mem::take(&mut self.staged_live);
        let edits = if scene_due {
            std::mem::take(scene_edits)
        } else {
            BTreeMap::new()
        };
        if cache_due {
            *last_checkpoint = now;
        }
        if scene_due {
            *scene_checkpoint_done = done;
        }
        if live_due {
            self.last_live_publish = Some(now);
        }
        let (sync_done, sync_rx) = if sync_now {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        self.tx
            .send(BgPublishJob {
                cache_entries,
                scene_edits: edits,
                live_answers,
                flush_cache: cache_due,
                flush_scene: scene_due,
                flush_live: live_due,
                sync_done,
            })
            .map_err(|_| anyhow::anyhow!("background live publisher exited unexpectedly"))?;
        self.in_flight += 1;
        if let Some(rx) = sync_rx {
            let _ = rx.recv();
            self.wait_all(stats, translated, log)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn flush_sync(
        &mut self,
        now: Instant,
        done: usize,
        last_checkpoint: &mut Instant,
        scene_checkpoint_done: &mut usize,
        scene_edits: &mut BTreeMap<String, crate::cache::SceneEdit>,
        stats: &mut Stats,
        translated: &mut usize,
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<()> {
        let prior = self.poll_done(stats, translated, log);
        let cache_entries: Vec<_> = self
            .staged_cache
            .drain()
            .map(|(source, (answer, meta))| (source, answer, meta))
            .collect();
        let live_answers = std::mem::take(&mut self.staged_live);
        let edits = std::mem::take(scene_edits);
        let (sync_tx, sync_rx) = std::sync::mpsc::sync_channel(1);
        self.tx
            .send(BgPublishJob {
                cache_entries,
                scene_edits: edits,
                live_answers,
                flush_cache: true,
                flush_scene: true,
                flush_live: true,
                sync_done: Some(sync_tx),
            })
            .map_err(|_| anyhow::anyhow!("background live publisher exited unexpectedly"))?;
        self.in_flight += 1;
        *last_checkpoint = now;
        *scene_checkpoint_done = done;
        self.last_live_publish = Some(now);
        let _ = sync_rx.recv();
        prior.and(self.wait_all(stats, translated, log))
    }
}
