//! Concurrent batch dispatch loop: worker pool, dependency gating, play-event
//! priority promotion, resource checks, and ordered or live publication.

use super::dispatch_bg::{
    committed_cache, BgPublisher, DispatchProfile, CACHE_CHECKPOINT_INTERVAL,
};
use super::{
    editor_outcomes, plan, progress, publish, request, scene, verify, BatchDependencies,
    BatchPrompt, CheckedAnswer, Ctl, SceneBatch, ShiftCounts, Stats, LOOKAHEAD_STAGE,
};
use crate::activity::{self, GameRef};
use crate::cache::TranslationCache;
use crate::characters;
use crate::config::Settings;
use crate::detect::Game;
use crate::llm::{self, Llm};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

pub(super) struct DispatchInput<'a> {
    pub g: &'a Game,
    pub cfg: &'a Settings,
    pub scope: plan::Scope<'a>,
    pub ctl: &'a Ctl,
    pub game: Option<&'a GameRef>,
    pub src: &'a str,
    pub tgt: &'a str,
    pub ex: &'a crate::extract::Extraction<'a>,
    pub scenes: &'a [scene::Scene],
    pub characters: &'a characters::Index,
    pub display_only: &'a BTreeSet<String>,
    pub location_flags: &'a HashMap<&'a str, (bool, bool)>,
    pub started_at: &'a str,
    pub title: Option<&'a str>,
    pub lookahead_set: &'a BTreeSet<String>,
    pub lookahead_total: usize,
    pub kept_names: &'a [&'a str],
    pub llm: &'a Llm,
    pub planner: &'a plan::BatchPlanner<'a>,
    pub batches: &'a [SceneBatch<'a>],
    pub dependencies: &'a [BatchDependencies<'a>],
    pub prior_speed: Option<f64>,
}

pub(super) struct DispatchState<'a> {
    pub order: Vec<usize>,
    pub section_run: progress::Run,
    pub play_priority: crate::engine::mvmz::play_events::Priority<'a>,
    pub play: Option<crate::engine::mvmz::play_events::Feed>,
}

pub(super) struct DispatchOutcome {
    pub section_run: progress::Run,
    pub done: usize,
    pub processed: usize,
    pub translated: usize,
    pub re_asked: usize,
    pub stopped: bool,
    pub switching: bool,
    pub peak_width: usize,
    pub first_reply_code_lines: usize,
    pub first_reply_code_ok: usize,
    pub shift: ShiftCounts,
    pub translating_since: Instant,
    pub scene_edits: BTreeMap<String, crate::cache::SceneEdit>,
    pub editor_outcomes: editor_outcomes::Run,
    pub order: Vec<usize>,
}

/// Minimum interval between progress-bar section view updates (not a user
/// setting, per I6). Keeps the UI fresh at ~10 Hz without cloning the section
/// view on every single batch reply.
const SECTIONS_UPDATE_INTERVAL: Duration = Duration::from_millis(100);

pub(super) fn run_batches(
    input: DispatchInput<'_>,
    state: DispatchState<'_>,
    cache: &mut TranslationCache,
    stats: &mut Stats,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<DispatchOutcome> {
    let DispatchInput {
        g,
        cfg,
        scope,
        ctl,
        game,
        src,
        tgt,
        ex,
        scenes,
        characters,
        display_only,
        location_flags,
        started_at,
        title,
        lookahead_set,
        lookahead_total,
        kept_names,
        llm,
        planner,
        batches,
        dependencies,
        prior_speed,
    } = input;
    let DispatchState {
        mut order,
        mut section_run,
        mut play_priority,
        mut play,
    } = state;
    let lookahead_batch = |batch: &SceneBatch<'_>| planner.lookahead_batch(batch);
    let mut translated = 0usize;
    // Strings whose batch answer failed and had to be re-asked alone. Worth a
    // number in the log: each one is 1-6 extra API calls, and a run that reports
    // only its failures hides the calls it made to try to fix them.
    let mut re_asked = 0usize;
    let mut stopped = false;
    let mut switching = false;
    let mut processed = 0;
    let mut editor_outcomes = editor_outcomes::Run::default();

    let cooldown = llm.batch_cooldown();
    let mut dispatch = llm.dispatch_width();
    // Auto fix sends a few requests per run: they start at every slot the
    // server has instead of ramping up from one.
    if scope.live() {
        dispatch.start_wide();
    }
    let context = publish::Locations::new(game, ex, title, lookahead_set);
    let live = ctl.live_copy.as_deref().map(|copy| publish::Live {
        game: g,
        cfg,
        copy,
        extraction: ex,
    });
    let publisher = publish::Batch {
        game: g,
        activity_game: game,
        locations: &context,
        location_flags,
        model: &llm.model,
        started_at,
        scope,
        live: live.is_some(),
        answered: ctl.answered.as_deref(),
    };
    let request = request::Request {
        pair: (src, tgt),
        escape_scopes: &ex.escape_scopes,
    };
    let verify = verify::Verify {
        pair: (src, tgt),
        kept_names,
        runtime: display_only,
    };
    let mut done = 0;
    let mut lookahead_done = 0usize;
    let mut peak_width = 1;
    let mut first_reply_code_lines = 0;
    let mut first_reply_code_ok = 0;
    let mut shift = ShiftCounts::default();
    let translating_since = Instant::now();
    // Publish immediately during Auto fix and play-while-translating so live
    // rows reach the game as soon as each batch is checked; normal Translate
    // publishes strictly in scan order (docs/harness.md Decision 1).
    let publish_immediately = scope.live() || live.is_some();
    // Live writes and shared-cache checkpoints run alongside the model.
    let coalesce_live = live.is_some();
    let mut last_checkpoint = ctl.now();
    let mut scene_checkpoint_done = 0;
    let mut scene_edits = BTreeMap::new();
    let max_width = dispatch.max_width().max(1);
    let pipeline_verify_enabled = max_width > 2;
    let pool_threads = if pipeline_verify_enabled {
        max_width + 8
    } else {
        max_width
    };
    let pool = std::sync::Arc::new(crate::harness::WorkPool::new(dispatch.width()));
    let pending_jobs: std::sync::Mutex<HashMap<usize, (Llm, BatchPrompt, bool)>> =
        std::sync::Mutex::new(HashMap::new());
    llm.set_work_pool(Some(std::sync::Arc::clone(&pool)));
    enum WorkerEvent {
        HttpDone(usize),
        LivePublished,
        BatchDone(
            usize,
            Box<std::thread::Result<(Llm, verify::VerifiedBatch, f64)>>,
        ),
    }
    let loop_result = std::thread::scope(|threads| -> anyhow::Result<()> {
        struct ShutdownGuard<'a>(&'a crate::harness::WorkPool);
        impl Drop for ShutdownGuard<'_> {
            fn drop(&mut self) {
                self.0.shutdown();
            }
        }
        let _shutdown = ShutdownGuard(&pool);
        let (finished, replies) = std::sync::mpsc::channel();
        let mut bg_publisher = live.map(|live| {
            let finished = finished.clone();
            BgPublisher::spawn(threads, live, cache, scope.live(), move || {
                let _ = finished.send(WorkerEvent::LivePublished);
            })
        });
        for _ in 0..pool_threads {
            let pool = std::sync::Arc::clone(&pool);
            let pending_jobs = &pending_jobs;
            let batches = &batches;
            let (context, request, verify) = (&context, &request, &verify);
            let finished = finished.clone();
            let run = llm::inherit_wire(move || {
                activity::for_game(game, || {
                    let _rate_limit_progress = llm::RateLimitProgress::install(ctl);
                    loop {
                        let (item, guard) = pool.next_work();
                        match item {
                            crate::harness::PoolItem::Subtask(task) => task(),
                            crate::harness::PoolItem::Batch(index) => {
                                let (worker, prompt, release_before_verify) = pending_jobs
                                    .lock()
                                    .expect("pending jobs lock")
                                    .remove(&index)
                                    .expect("queued batch job");
                                let scene_batch = &batches[index];
                                let mut slot_guard = Some(guard);
                                let result =
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                        let started = Instant::now();
                                        let requested = request.run(
                                            scene_batch,
                                            &worker,
                                            &prompt,
                                            || ctl.cancelled(),
                                            |reason| {
                                                context.request_failed(game, reason);
                                            },
                                        );
                                        // Release the model slot before local CPU verification
                                        // (lingua + scriptcheck) on wide steady-state pools so
                                        // the next HTTP request can start immediately.
                                        // Dependencies stay held until BatchDone.
                                        if release_before_verify {
                                            drop(slot_guard.take());
                                            let _ = finished.send(WorkerEvent::HttpDone(index));
                                        }
                                        let answers = verify.run(
                                            scene_batch,
                                            &worker,
                                            &prompt,
                                            requested,
                                            release_before_verify,
                                            |idx, reason, answer| {
                                                context.rejected(
                                                    game,
                                                    scene_batch,
                                                    idx,
                                                    reason,
                                                    answer,
                                                );
                                            },
                                        );
                                        (worker, answers, started.elapsed().as_secs_f64())
                                    }));
                                drop(slot_guard);
                                let _ =
                                    finished.send(WorkerEvent::BatchDone(index, Box::new(result)));
                            }
                            crate::harness::PoolItem::Shutdown => break,
                        }
                    }
                });
            });
            #[cfg(test)]
            let run = activity::inherit_test_session(run);
            threads.spawn(run);
        }

        const LOOKAHEAD: usize = 2048;
        let mut active: HashMap<
            usize,
            (usize, std::sync::Arc<std::sync::atomic::AtomicBool>, bool),
        > = HashMap::new();
        let mut active_http = 0usize;
        let mut dispatched = vec![false; batches.len()];
        let mut published = vec![false; batches.len()];
        let mut pos_of = vec![0usize; batches.len()];
        for (pos, &idx) in order.iter().enumerate() {
            pos_of[idx] = pos;
        }
        let mut active_writes: HashMap<&str, usize> = HashMap::new();
        let mut completed_writes: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut first_undispatched = 0usize;
        let mut undispatched = batches.len();
        let mut next_publish = 0usize;
        let mut completed: HashMap<usize, verify::VerifiedBatch> = HashMap::new();
        let mut observe = None;
        let mut pressure_epoch = 0;
        const RESOURCE_CHECK_INTERVAL: Duration = Duration::from_secs(2);
        const PLAY_EVENTS_POLL_INTERVAL: Duration = Duration::from_millis(50);
        let mut last_attention_check = Instant::now();
        let mut last_play_events_poll: Option<Instant> = None;
        let mut last_sections_update: Option<Instant> = None;
        let mut resource_check = false;
        let mut force_resource_check = false;
        let mut prof = DispatchProfile::new(dispatch.max_width());

        #[allow(clippy::too_many_arguments)]
        let publish_one = |index: usize,
                           result: verify::VerifiedBatch,
                           cache: &mut TranslationCache,
                           bg_publisher: &mut Option<BgPublisher>,
                           log: &mut dyn FnMut(&str),
                           done: &mut usize,
                           processed: &mut usize,
                           lookahead_done: &mut usize,
                           translated: &mut usize,
                           re_asked: &mut usize,
                           scene_checkpoint_done: &mut usize,
                           last_checkpoint: &mut Instant,
                           scene_edits: &mut BTreeMap<String, crate::cache::SceneEdit>,
                           section_run: &mut progress::Run,
                           stats: &mut Stats,
                           editor_outcomes: &mut editor_outcomes::Run,
                           first_reply_code_lines: &mut usize,
                           first_reply_code_ok: &mut usize,
                           shift: &mut ShiftCounts,
                           published: &mut [bool],
                           order: &[usize],
                           next_publish: &mut usize|
         -> anyhow::Result<()> {
            let first_title = title.is_some() && *done == 0;
            let scene_batch = &batches[index];
            *first_reply_code_lines += result.first_reply_code_lines;
            *first_reply_code_ok += result.first_reply_code_ok;
            shift.reasked += result.shift.reasked;
            shift.changed += result.shift.changed;
            let batch = &scene_batch.texts;
            *processed += batch.len();
            if lookahead_batch(scene_batch) {
                *lookahead_done += batch.len();
            }
            let next = *done + 1;
            let now = ctl.now();
            if scene_edits.is_empty() {
                *scene_checkpoint_done = *done;
            }
            let checkpoint = if coalesce_live {
                false
            } else if !publish_immediately {
                next < batches.len()
                    && now.saturating_duration_since(*last_checkpoint) >= CACHE_CHECKPOINT_INTERVAL
            } else {
                next.is_multiple_of(3) || next == batches.len()
            };
            // Bound pending scene edits to three batches without forcing a
            // full shared-cache rewrite: scene edits live in their own small
            // per-game overrides file.
            let publish_scene = if coalesce_live {
                false
            } else if publish_immediately {
                true
            } else {
                checkpoint
                    || (next < batches.len()
                        && !scene_edits.is_empty()
                        && next - *scene_checkpoint_done >= 3)
            };
            let title_flush = title.filter(|_| first_title);
            let outcome = publisher.run(
                scene_batch,
                result,
                cache,
                publish::Flush {
                    checkpoint,
                    title: title_flush.filter(|_| !scope.live() || !coalesce_live),
                    scene_edits,
                    publish_scene,
                },
                log,
            )?;
            if checkpoint || title_flush.is_some() {
                *last_checkpoint = now;
            }
            if publish_scene {
                *scene_checkpoint_done = next;
            }
            if let Some(title) = &outcome.title {
                ctl.set_title(title);
            }
            if let Some(bg) = bg_publisher.as_mut() {
                let updates = if outcome.flushed_cache {
                    &[][..]
                } else {
                    outcome.cache_updates.as_slice()
                };
                bg.stage(cache, updates, outcome.live_answers);
                if title_flush.is_some() {
                    bg.flush_sync(
                        now,
                        next,
                        last_checkpoint,
                        scene_checkpoint_done,
                        scene_edits,
                        stats,
                        translated,
                        log,
                    )?;
                    if scope.live() {
                        *cache = committed_cache(cache.path.clone(), (src, tgt), &g.path)?;
                        if let Some(title) = publish::checked_title(cache, title_flush) {
                            ctl.set_title(&title);
                        }
                    }
                }
            }
            *translated += outcome.translated;
            *re_asked += outcome.re_asked;
            stats.passthrough += outcome.passthrough;
            let failed_in_batch: HashSet<&str> = outcome
                .failed
                .iter()
                .chain(&outcome.partial)
                .chain(&outcome.refused)
                .map(String::as_str)
                .collect();
            section_run.finish(index, &batches[index].texts, &failed_in_batch);
            stats.failed.extend(outcome.failed);
            stats.partial.extend(outcome.partial);
            stats.refused.extend(outcome.refused);
            editor_outcomes.merge(outcome.editor_outcomes);
            published[index] = true;
            while *next_publish < order.len() && published[order[*next_publish]] {
                *next_publish += 1;
            }
            *done = next;
            ctl.batch_published(batch.len(), *done, *translated, stats.failed.len());
            log(&format!("  {done}/{} batches", batches.len()));
            Ok(())
        };

        let mut first_wave_sent = false;
        let dispatch_result = 'dispatch: loop {
            // Route errors through the same synchronous flush as Stop.
            macro_rules! dispatch_try {
                ($result:expr) => {
                    match $result {
                        Ok(value) => value,
                        Err(error) => break 'dispatch Err(error),
                    }
                };
            }
            if done >= batches.len() {
                break Ok(());
            }
            if let Some(bg) = bg_publisher.as_mut().filter(|bg| bg.fast_live) {
                dispatch_try!(bg.maybe_dispatch(
                    ctl.now(),
                    done,
                    batches.len(),
                    &mut last_checkpoint,
                    &mut scene_checkpoint_done,
                    &mut scene_edits,
                    stats,
                    &mut translated,
                    log,
                ));
            }
            if !stopped && ctl.cancelled() {
                stopped = true;
                switching = false;
                log("  stopped by user - strings translated so far are already cached");
            } else if !stopped && !switching && ctl.switch_wanted(cfg) {
                switching = true;
                log("  model switch requested - the batches in flight finished on this model");
            }
            let guests = ctl.guests.as_ref().filter(|guests| guests.waiting());
            // Setup can be preempted on every round while play keeps producing
            // new lines. Always give this round a wave before yielding.
            let preempted = scope.live() && first_wave_sent && ctl.preempted();
            if !stopped && !switching && !preempted && undispatched > 0 {
                if let Some(guests) = guests.filter(|_| active.is_empty()) {
                    // They may be waiting for lines that are done.
                    if let Some(bg) = bg_publisher.as_mut() {
                        dispatch_try!(bg.flush_sync(
                            ctl.now(),
                            done,
                            &mut last_checkpoint,
                            &mut scene_checkpoint_done,
                            &mut scene_edits,
                            stats,
                            &mut translated,
                            log,
                        ));
                    } else {
                        translated +=
                            dispatch_try!(publish::checkpoint(g, cache, &mut scene_edits, log));
                        last_checkpoint = ctl.now();
                        scene_checkpoint_done = done;
                    }
                    guests.serve(|| ctl.cancelled());
                }
                if active.is_empty() {
                    let due = ctl
                        .progress
                        .last_resource_check
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .is_none_or(|last| last.elapsed() >= RESOURCE_CHECK_INTERVAL);
                    if resource_check || force_resource_check || due {
                        if let Err(error) = llm.check_resources() {
                            if let Some(bg) = bg_publisher.as_mut() {
                                dispatch_try!(bg.flush_sync(
                                    ctl.now(),
                                    done,
                                    &mut last_checkpoint,
                                    &mut scene_checkpoint_done,
                                    &mut scene_edits,
                                    stats,
                                    &mut translated,
                                    log,
                                ));
                            } else {
                                dispatch_try!(publish::checkpoint(g, cache, &mut scene_edits, log));
                            }
                            dispatch_try!(
                                std::mem::take(&mut editor_outcomes).publish(&g.path, src, tgt)
                            );
                            break Err(error);
                        }
                        resource_check = false;
                        force_resource_check = false;
                        *ctl.progress
                            .last_resource_check
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(Instant::now());
                    }
                } else if !resource_check
                    && last_attention_check.elapsed() >= Duration::from_millis(250)
                {
                    resource_check = llm.resources_need_attention();
                    last_attention_check = Instant::now();
                }
                // Check play events and promoted lines on every completion so
                // newly seen screen lines jump to the front without waiting for
                // slow in-flight batches to drain.
                {
                    let t_pe = prof.enabled.then(Instant::now);
                    use crate::engine::mvmz::{play_events, play_order};
                    let poll_feed = last_play_events_poll
                        .is_none_or(|last| last.elapsed() >= PLAY_EVENTS_POLL_INTERVAL);
                    let mut events = if poll_feed {
                        last_play_events_poll = Some(Instant::now());
                        play.as_mut().map_or_else(Vec::new, play_events::Feed::read)
                    } else {
                        Vec::new()
                    };
                    events.extend(
                        ctl.take_promoted()
                            .into_iter()
                            .map(play_events::Event::Line),
                    );
                    if !events.is_empty() {
                        let mut fixed_head = Vec::new();
                        let mut pending_tail = Vec::new();
                        for &idx in &order[next_publish..] {
                            if dispatched[idx] || published[idx] {
                                fixed_head.push(idx);
                            } else {
                                pending_tail.push(idx);
                            }
                        }
                        let visible = events.iter().filter_map(|event| match event {
                            play_events::Event::Line(text) => Some(text.as_str()),
                            _ => None,
                        });
                        section_run.promote(&pending_tail, batches, &visible.collect());
                        let mut neighbours = |id| play_order::neighbours(g, id);
                        if let Some(moved) =
                            play_priority.absorb(events, &mut pending_tail, &mut neighbours)
                        {
                            let mut why = Vec::new();
                            if let Some(map) = moved.map {
                                why.push(format!("entered map {map}"));
                            }
                            if moved.lines > 0 {
                                let plural = if moved.lines == 1 { "" } else { "s" };
                                why.push(format!(
                                    "{} untranslated line{plural} on screen",
                                    moved.lines
                                ));
                            }
                            log(&format!(
                                "  Playing: {}; {} batches moved forward",
                                why.join(", "),
                                moved.moved
                            ));
                        }
                        order.truncate(next_publish);
                        order.extend(fixed_head);
                        order.extend(pending_tail);
                        for (pos, &idx) in order.iter().enumerate().skip(next_publish) {
                            pos_of[idx] = pos;
                        }
                        first_undispatched = next_publish;
                    }
                    if let Some(t) = t_pe {
                        prof.ns_play_events += t.elapsed().as_nanos() as u64;
                    }
                }
                // A retry can be sleeping while another worker finishes.
                // Apply pressure before giving that slot to another batch.
                if active
                    .values()
                    .any(|(epoch, pressure, _)| *epoch == pressure_epoch && pressure.load(Relaxed))
                {
                    dispatch.back_off();
                    pressure_epoch += 1;
                    observe = None;
                }
                // Let the worker that saw Retry-After finish and report
                // pressure before assigning new slots.
                let cooling_down = !active.is_empty()
                    && cooldown
                        .as_ref()
                        .and_then(|cooldown| cooldown.remaining())
                        .is_some();
                let refill = guests.is_none();
                if prof.enabled {
                    prof.refill_calls += 1;
                }
                if !resource_check && !cooling_down && (refill || active.is_empty()) {
                    let limit = llm.managed_slot_limit().unwrap_or(usize::MAX);
                    if dispatch.width() > limit {
                        dispatch.back_off();
                        pressure_epoch += 1;
                        observe = None;
                    }
                    let width = dispatch.width().min(limit);
                    let first_title = title.is_some() && done == 0;
                    let width = if first_title { 1 } else { width };
                    if prof.enabled && width < dispatch.max_width() {
                        let gap = dispatch.max_width() - width;
                        if first_title {
                            prof.empty_first_title += gap;
                        } else {
                            prof.empty_ramp_or_backoff += gap;
                        }
                    }
                    pool.set_limit(width);
                    if first_undispatched < next_publish {
                        first_undispatched = next_publish;
                    }
                    while first_undispatched < order.len()
                        && (dispatched[order[first_undispatched]]
                            || published[order[first_undispatched]])
                    {
                        first_undispatched += 1;
                    }
                    let window_end = if first_title {
                        (next_publish + 1).min(order.len())
                    } else if publish_immediately {
                        order.len()
                    } else {
                        (next_publish + LOOKAHEAD).min(order.len())
                    };
                    let pipeline_verify = pipeline_verify_enabled && width > 2 && done > 0;
                    let mut dispatched_now = Vec::new();
                    let mut dep_skipped_in_window = 0usize;
                    let mut undispatched_in_window = 0usize;
                    let mut earlier_undispatched_writes: HashSet<&str> = HashSet::new();
                    for (pos, &index) in order
                        .iter()
                        .enumerate()
                        .take(window_end)
                        .skip(first_undispatched)
                    {
                        let in_flight = if pipeline_verify {
                            pool.in_flight()
                        } else {
                            active.len()
                        };
                        if in_flight >= width
                            || (pipeline_verify && active.len() >= pool_threads.saturating_sub(2))
                        {
                            break;
                        }
                        if dispatched[index] || published[index] {
                            continue;
                        }
                        undispatched_in_window += 1;
                        let t_dep = prof.enabled.then(Instant::now);
                        let needs = &dependencies[index];
                        let mut blocked_active = false;
                        let mut blocked_earlier_undisp = false;
                        let mut blocked_earlier_completed = false;
                        for &read in &needs.reads {
                            if active_writes.contains_key(read) {
                                blocked_active = true;
                                break;
                            }
                            if !earlier_undispatched_writes.is_empty()
                                && earlier_undispatched_writes.contains(read)
                            {
                                blocked_earlier_undisp = true;
                                break;
                            }
                            if !completed_writes.is_empty()
                                && completed_writes
                                    .get(read)
                                    .is_some_and(|cs| cs.iter().any(|&c| pos_of[c] < pos))
                            {
                                blocked_earlier_completed = true;
                                break;
                            }
                        }
                        if let Some(t) = t_dep {
                            prof.ns_dep_scan += t.elapsed().as_nanos() as u64;
                        }
                        if blocked_active || blocked_earlier_undisp || blocked_earlier_completed {
                            dep_skipped_in_window += 1;
                            if prof.enabled {
                                if blocked_earlier_undisp {
                                    prof.skipped_dep_earlier_undispatched += 1;
                                } else if blocked_earlier_completed {
                                    prof.skipped_dep_earlier_completed += 1;
                                } else {
                                    prof.skipped_dep_active += 1;
                                }
                            }
                            earlier_undispatched_writes.extend(needs.writes.iter().copied());
                            continue;
                        }
                        let scene_batch = &batches[index];
                        let t_other = prof.enabled.then(Instant::now);
                        let worker = llm.batch_worker(cooldown.clone());
                        let pressure = worker.pressure_signal();
                        if let Some(t) = t_other {
                            prof.ns_dispatch_other += t.elapsed().as_nanos() as u64;
                        }
                        let t_bp = prof.enabled.then(Instant::now);
                        let prompt =
                            BatchPrompt::new(scene_batch, characters, cache, &needs.terms, ctl);
                        if let Some(t) = t_bp {
                            prof.ns_batch_prompt += t.elapsed().as_nanos() as u64;
                        }
                        let t_other2 = prof.enabled.then(Instant::now);
                        pending_jobs
                            .lock()
                            .expect("pending jobs lock")
                            .insert(index, (worker, prompt, pipeline_verify));
                        let steady = !(title.is_some() && done == 0) && undispatched > 0;
                        let sampled = if pipeline_verify {
                            pool.in_flight().min(width)
                        } else {
                            active_http.min(width)
                        };
                        prof.sample_active(sampled, steady);
                        active.insert(index, (pressure_epoch, pressure, false));
                        active_http += 1;
                        for &w in &needs.writes {
                            *active_writes.entry(w).or_insert(0) += 1;
                        }
                        dispatched[index] = true;
                        undispatched -= 1;
                        dispatched_now.push(index);
                        pool.push_batch(index);
                        if prof.enabled {
                            prof.dispatches += 1;
                        }
                        if let Some(t) = t_other2 {
                            prof.ns_dispatch_other += t.elapsed().as_nanos() as u64;
                        }
                    }
                    let current_in_flight = if pipeline_verify {
                        pool.in_flight().min(width)
                    } else {
                        active_http.min(width)
                    };
                    first_wave_sent |= batches.len() - undispatched >= width;
                    if prof.enabled && current_in_flight < width && undispatched > 0 {
                        let empty = width - current_in_flight;
                        prof.refill_underfilled_calls += 1;
                        if window_end < order.len() && undispatched > dep_skipped_in_window {
                            prof.empty_window_end += empty;
                        } else if dep_skipped_in_window > 0 {
                            prof.empty_dep_gate += empty;
                        } else if undispatched_in_window == 0 && window_end < order.len() {
                            prof.empty_window_end += empty;
                        }
                    }
                    if let Some(&first_index) = dispatched_now.first() {
                        let now_sec = Instant::now();
                        if last_sections_update.is_none_or(|last| {
                            now_sec.duration_since(last) >= SECTIONS_UPDATE_INTERVAL
                        }) {
                            let t_sec = prof.enabled.then(Instant::now);
                            let speed = (processed != 0)
                                .then(|| {
                                    processed as f64 / translating_since.elapsed().as_secs_f64()
                                })
                                .or(prior_speed);
                            section_run.working(Some(first_index), batches, scenes, cache, speed);
                            ctl.set_sections(&section_run.view);
                            last_sections_update = Some(now_sec);
                            if let Some(t) = t_sec {
                                prof.ns_sections_dispatch += t.elapsed().as_nanos() as u64;
                            }
                        }
                        let shown_width = if pipeline_verify {
                            pool.in_flight().min(width)
                        } else {
                            active_http.min(width)
                        };
                        peak_width = peak_width.max(shown_width);
                        ctl.progress.parallelism.store(shown_width, Relaxed);
                        if dispatched_now
                            .iter()
                            .any(|&index| lookahead_batch(&batches[index]))
                        {
                            ctl.stage(&format!(
                                "{LOOKAHEAD_STAGE} {} / {}",
                                crate::activity::format_count(lookahead_done),
                                crate::activity::format_count(lookahead_total)
                            ));
                        } else {
                            ctl.stage(&format!("batch {}/{}", done + 1, batches.len()));
                        }
                    }
                    if active.len() >= dispatch.width() {
                        if observe.is_none() {
                            observe = Some((
                                Instant::now(),
                                0,
                                crate::harness::DispatchSample {
                                    width: dispatch.width(),
                                    rows: 0,
                                    output_chars: 0,
                                    failures: 0,
                                    elapsed: 0.0,
                                    request_seconds: 0.0,
                                    pressure: false,
                                },
                            ));
                        }
                    } else if refill {
                        observe = None;
                    }
                } else {
                    if prof.enabled && active_http < dispatch.width() {
                        let empty = dispatch.width() - active_http;
                        prof.refill_underfilled_calls += 1;
                        if resource_check {
                            prof.empty_resource_check += empty;
                        } else if cooling_down {
                            prof.empty_cooling_down += empty;
                        } else if !refill {
                            prof.empty_guests += empty;
                        }
                    }
                    if refill {
                        observe = None;
                    }
                }
            }
            if active.is_empty() {
                // Drain any completed out-of-order batches before stopping so
                // accepted answers are never lost on Stop or model switch.
                if !completed.is_empty() {
                    let remaining_indices: Vec<usize> = order[next_publish..]
                        .iter()
                        .copied()
                        .filter(|idx| completed.contains_key(idx))
                        .collect();
                    for idx in remaining_indices {
                        if let Some(result) = completed.remove(&idx) {
                            dispatch_try!(publish_one(
                                idx,
                                result,
                                cache,
                                &mut bg_publisher,
                                log,
                                &mut done,
                                &mut processed,
                                &mut lookahead_done,
                                &mut translated,
                                &mut re_asked,
                                &mut scene_checkpoint_done,
                                &mut last_checkpoint,
                                &mut scene_edits,
                                &mut section_run,
                                stats,
                                &mut editor_outcomes,
                                &mut first_reply_code_lines,
                                &mut first_reply_code_ok,
                                &mut shift,
                                &mut published,
                                &order,
                                &mut next_publish,
                            ));
                        }
                    }
                }
                if preempted && undispatched > 0 {
                    for (idx, batch) in batches.iter().enumerate() {
                        if !dispatched[idx] && !published[idx] {
                            stats.deferred.extend(batch.texts.iter().cloned());
                        }
                    }
                }
                break Ok(());
            }
            let t_recv = prof.enabled.then(Instant::now);
            let recv_in_flight = if pipeline_verify_enabled {
                pool.in_flight()
            } else {
                active_http
            };
            let has_empty_slot = !stopped
                && !switching
                && !preempted
                && undispatched > 0
                && recv_in_flight < dispatch.width();
            let event = BgPublisher::receive_event(
                bg_publisher.as_ref(),
                &replies,
                ctl.now(),
                last_checkpoint,
            );
            if let Some(t) = t_recv {
                let dt = t.elapsed().as_nanos() as u64;
                prof.recv_waits += 1;
                prof.ns_recv_wait += dt;
                if has_empty_slot {
                    prof.recv_waits_with_empty_slot += 1;
                    prof.ns_recv_wait_with_empty_slot += dt;
                }
            }
            let first_reply = match event {
                Ok(event) => event,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(error) => break Err(error.into()),
            };
            let mut ready_replies = vec![first_reply];
            while let Ok(more) = replies.try_recv() {
                ready_replies.push(more);
            }
            let mut batch_completed = false;
            for event in ready_replies {
                let (index, result) = match event {
                    WorkerEvent::LivePublished => continue,
                    WorkerEvent::HttpDone(index) => {
                        if let Some((_, _, http_done)) = active.get_mut(&index) {
                            if !*http_done {
                                let steady = !(title.is_some() && done == 0) && undispatched > 0;
                                prof.sample_active(active_http, steady);
                                *http_done = true;
                                active_http = active_http.saturating_sub(1);
                            }
                        }
                        continue;
                    }
                    WorkerEvent::BatchDone(index, result) => (index, *result),
                };
                batch_completed = true;
                let (worker_epoch, _, http_done) = active.remove(&index).expect("active worker");
                if !http_done {
                    let steady = !(title.is_some() && done == 0) && undispatched > 0;
                    prof.sample_active(active_http, steady);
                    active_http = active_http.saturating_sub(1);
                }
                for &w in &dependencies[index].writes {
                    if let Some(count) = active_writes.get_mut(w) {
                        *count -= 1;
                        if *count == 0 {
                            active_writes.remove(w);
                        }
                    }
                }
                if prof.enabled {
                    prof.replies += 1;
                }
                let (worker, result, seconds) =
                    result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
                let pressure = llm.absorb_worker(&worker);
                let batch_rows = batches[index].texts.len();
                let batch_output_chars: usize = result
                    .answers
                    .iter()
                    .filter_map(|(answer, _, _)| answer.text())
                    .map(|text| text.chars().count())
                    .sum();
                let batch_failures = result
                    .answers
                    .iter()
                    .filter(|(answer, _, _)| {
                        matches!(
                            answer,
                            CheckedAnswer::Failed(_)
                                | CheckedAnswer::Refused
                                | CheckedAnswer::Partial(_)
                        )
                    })
                    .count();

                let t_pub = prof.enabled.then(Instant::now);
                if publish_immediately {
                    dispatch_try!(publish_one(
                        index,
                        result,
                        cache,
                        &mut bg_publisher,
                        log,
                        &mut done,
                        &mut processed,
                        &mut lookahead_done,
                        &mut translated,
                        &mut re_asked,
                        &mut scene_checkpoint_done,
                        &mut last_checkpoint,
                        &mut scene_edits,
                        &mut section_run,
                        stats,
                        &mut editor_outcomes,
                        &mut first_reply_code_lines,
                        &mut first_reply_code_ok,
                        &mut shift,
                        &mut published,
                        &order,
                        &mut next_publish,
                    ));
                } else {
                    completed.insert(index, result);
                    for &w in &dependencies[index].writes {
                        completed_writes.entry(w).or_default().push(index);
                    }
                    while next_publish < order.len() {
                        let head = order[next_publish];
                        let Some(ready) = completed.remove(&head) else {
                            break;
                        };
                        for &w in &dependencies[head].writes {
                            if let Some(list) = completed_writes.get_mut(w) {
                                list.retain(|&c| c != head);
                                if list.is_empty() {
                                    completed_writes.remove(w);
                                }
                            }
                        }
                        dispatch_try!(publish_one(
                            head,
                            ready,
                            cache,
                            &mut bg_publisher,
                            log,
                            &mut done,
                            &mut processed,
                            &mut lookahead_done,
                            &mut translated,
                            &mut re_asked,
                            &mut scene_checkpoint_done,
                            &mut last_checkpoint,
                            &mut scene_edits,
                            &mut section_run,
                            stats,
                            &mut editor_outcomes,
                            &mut first_reply_code_lines,
                            &mut first_reply_code_ok,
                            &mut shift,
                            &mut published,
                            &order,
                            &mut next_publish,
                        ));
                    }
                }
                if let Some(t) = t_pub {
                    prof.ns_publish_one += t.elapsed().as_nanos() as u64;
                }

                if pressure {
                    force_resource_check = true;
                    if worker_epoch == pressure_epoch {
                        dispatch.back_off();
                        pressure_epoch += 1;
                    }
                    observe = None;
                } else if let Some((started, completed_samples, sample)) = &mut observe {
                    *completed_samples += 1;
                    sample.rows += batch_rows;
                    sample.output_chars += batch_output_chars;
                    sample.failures += batch_failures;
                    sample.request_seconds += seconds;
                    if *completed_samples == sample.width {
                        sample.elapsed = started.elapsed().as_secs_f64();
                        dispatch.observe(observe.take().expect("measurement").2);
                    }
                }
            }
            if !batch_completed {
                continue;
            }
            if let Some(bg) = bg_publisher.as_mut() {
                let t_bg = prof.enabled.then(Instant::now);
                dispatch_try!(bg.maybe_dispatch(
                    ctl.now(),
                    done,
                    batches.len(),
                    &mut last_checkpoint,
                    &mut scene_checkpoint_done,
                    &mut scene_edits,
                    stats,
                    &mut translated,
                    log,
                ));
                if let Some(t) = t_bg {
                    prof.ns_bg_dispatch += t.elapsed().as_nanos() as u64;
                }
            }
            let now_sec = Instant::now();
            if done >= batches.len()
                || last_sections_update
                    .is_none_or(|last| now_sec.duration_since(last) >= SECTIONS_UPDATE_INTERVAL)
            {
                let t_sec = prof.enabled.then(Instant::now);
                let current = active
                    .keys()
                    .copied()
                    .min_by_key(|&index| (section_run.key(index), index))
                    .or_else(|| {
                        order[next_publish..]
                            .iter()
                            .copied()
                            .find(|&idx| !dispatched[idx] && !published[idx])
                    });
                let speed = processed as f64 / translating_since.elapsed().as_secs_f64();
                section_run.working(current, batches, scenes, cache, Some(speed));
                ctl.set_sections(&section_run.view);
                last_sections_update = Some(now_sec);
                if let Some(t) = t_sec {
                    prof.ns_sections_reply += t.elapsed().as_nanos() as u64;
                }
            }
        };
        {
            let speed = (processed != 0)
                .then(|| processed as f64 / translating_since.elapsed().as_secs_f64());
            section_run.working(None, batches, scenes, cache, speed);
            ctl.set_sections(&section_run.view);
        }
        prof.sample_active(0, false);
        prof.report(log);
        let finishing_at = prof.enabled.then(Instant::now);
        let flush_result = if let Some(bg) = bg_publisher.as_mut() {
            bg.flush_sync(
                ctl.now(),
                done,
                &mut last_checkpoint,
                &mut scene_checkpoint_done,
                &mut scene_edits,
                stats,
                &mut translated,
                log,
            )
        } else {
            Ok(())
        };
        if let Some(at) = finishing_at {
            log(&format!(
                "DISPATCH_FINISH flush={:.1} ms",
                at.elapsed().as_secs_f64() * 1000.0
            ));
        }
        dispatch_result.and(flush_result)
    });
    llm.set_work_pool(None);
    loop_result?;
    if scope.live() && coalesce_live {
        *cache = committed_cache(cache.path.clone(), (src, tgt), &g.path)?;
    }
    Ok(DispatchOutcome {
        section_run,
        done,
        processed,
        translated,
        re_asked,
        stopped,
        switching,
        peak_width,
        first_reply_code_lines,
        first_reply_code_ok,
        shift,
        translating_since,
        scene_edits,
        editor_outcomes,
        order,
    })
}
