//! Translation run setup and phase orchestration: scan, source-language
//! detection, cache planning, preflight, batch planning, dispatch, and finish.

use super::dispatch::{self, DispatchInput, DispatchState};
use super::summary::{self, FinishInput};
use super::{
    extract_glossary, mark_started, plan, preflight, progress, publish, report_preflight, scan,
    scene, BatchDependencies, Ctl, ManagedTranslation, ReusableScan, SceneBatch, Stats,
};
use crate::activity::{self, ActivityKind, AppEvent, GameRef};
use crate::cache::TranslationCache;
use crate::characters;
use crate::config::{self, Settings};
use crate::detect::Game;
use crate::engine::{EngineKind, ScanCfg};
use crate::flow as language;
use crate::llm::{self, Llm};
use crate::observe;
use crate::runtime;
use crate::telemetry;
use serde_json::json;
use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

#[allow(clippy::too_many_arguments)]
pub(super) fn translate_game_inner(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    scope: plan::Scope<'_>,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
    managed: Option<ManagedTranslation<'_>>,
    shared_cache: Option<&mut TranslationCache>,
    game: Option<&GameRef>,
) -> anyhow::Result<Stats> {
    let _snapshot = crate::engine::snapshot::enter_for_game(g);
    let only = scope.selected();
    let again = scope.again();
    let _rate_limit_progress = llm::RateLimitProgress::install(ctl);
    let (managed_profile, mut managed_connect, judge) = match managed {
        Some(managed) => (Some(managed.profile), Some(managed.connect), managed.judge),
        None => (None, None, None),
    };
    let connect_seconds = std::cell::Cell::new(0.0);
    let mut connect = |log: &mut dyn FnMut(&str)| {
        let start = Instant::now();
        let result = if let Some(connect) = managed_connect.as_mut() {
            connect(cfg, log)
        } else {
            Llm::new(cfg, log)
        };
        if managed_profile.is_some() && result.is_ok() {
            ctl.switched();
        }
        connect_seconds.set(connect_seconds.get() + start.elapsed().as_secs_f64());
        result.map(|client| client.with_cancellation(ctl))
    };
    let session = telemetry::new_session();
    let _ = session;
    let gpath = g.path.display().to_string();
    if only.is_none() {
        // A stop during the scan must still leave the game started. Without a
        // known source yet, the pair is unknown until detection below.
        if let Ok(Some(src)) = language::effective_source_language(cfg, None, &g.path) {
            let tgt = cfg
                .translation
                .target_language
                .as_deref()
                .unwrap_or("English")
                .trim()
                .to_string();
            let refused =
                managed_profile.is_some_and(|profile| profile.pair_refusal(&src, &tgt).is_some());
            if !language::same_language(&src, &tgt) && !refused {
                mark_started(&src, &tgt, g, log);
            }
        }
    }
    ctl.stage("scanning");
    log(&format!(
        "Scanning game: {}",
        crate::platform::shown_path(&g.path)
    ));
    let t0 = Instant::now();
    let profile_setup = scope.live() && std::env::var_os("RPGMRT_DISPATCH_PROFILE").is_some();
    let mut setup_at = t0;
    let mut profile_stage = |stage: &str, log: &mut dyn FnMut(&str)| {
        if profile_setup {
            let now = Instant::now();
            log(&format!(
                "DISPATCH_SETUP {stage}={:.1} ms",
                now.duration_since(setup_at).as_secs_f64() * 1000.0
            ));
            setup_at = now;
        }
    };
    let unity_scan = if only.is_none() && g.engine == crate::engine::EngineKind::Unity {
        crate::engine::unity::check_setting(g)?;
        // This needs no translator, and can take minutes.
        if let Some(guests) = &ctl.guests {
            guests.open();
        }
        let prepared = crate::engine::unity::shipped::prepare(g, cfg, ctl, log);
        if let Some(guests) = &ctl.guests {
            guests.close();
        }
        let snapshot = prepared?;
        Some(crate::engine::unity::Scan::from_snapshot(g, cfg, snapshot)?)
    } else {
        None
    };
    let scancfg = unity_scan
        .as_ref()
        .map_or(scancfg, |scan| scan as &dyn ScanCfg);
    let assets = g.assets();
    let scanner = scan::Scan { game: g, ctl };
    let scan::Scanned {
        mut ex,
        memo: memo_scan,
    } = scanner.run(
        cfg,
        scancfg,
        assets.as_ref(),
        ctl.scan.as_deref().filter(|_| scope.live()),
        log,
    )?;
    let detached_ex = ex.detached();
    // The files are read, and nothing is translated yet. A full bar would look
    // finished while the translator gets ready.
    ctl.set_progress(0, 0);
    log(&format!(
        "Scan complete: {} strings in {} locations, {} unique",
        ex.total(),
        ex.stats.len(),
        ex.unique.len()
    ));
    let scan_seconds = t0.elapsed().as_secs_f64();
    profile_stage("scan", log);
    let positions = ex.total();
    let scanned = |unique, already_translated, pending| {
        activity::emit(game, || {
            ActivityKind::App(AppEvent::ScanDone {
                positions,
                unique,
                already_translated: Some(already_translated),
                pending: Some(pending),
                seconds: scan_seconds,
            })
        })
    };
    // Honor an explicit or previously detected source before using any model.
    let mut src = match unity_scan.as_ref().and_then(|scan| scan.shipped_source()) {
        Some(source) => source.to_owned(),
        None => language::effective_source_language(cfg, None, &g.path)?.unwrap_or_default(),
    };
    let tgt = cfg
        .translation
        .target_language
        .as_deref()
        .unwrap_or("English")
        .trim()
        .to_string();
    let mut llm = None;
    let mut endpoint_setup = Vec::new();
    if let Some(scan) = &unity_scan {
        if src.is_empty() {
            anyhow::ensure!(
                !scan.has_unselected_tables()
                    && crate::engine::unity::too_little_source_text(&ex.unique),
                "{}",
                language::PICK_SOURCE
            );
        }
        if src.is_empty() || (ex.unique.is_empty() && !language::same_language(&src, &tgt)) {
            scanned(ex.unique.len(), 0, 0);
            log(crate::flow::TRANSLATE_DURING_PLAY);
            return Ok(Stats {
                positions: ex.total(),
                unique: ex.unique.len(),
                source_lang: src,
                target_lang: tgt,
                translate_during_play: true,
                ..Stats::default()
            });
        }
    }
    if unity_scan.is_none()
        && language::game_chosen_source(cfg, None, &g.path).is_none()
        && language::source_language(cfg, None).is_empty()
        && !ex.unique.is_empty()
    {
        ctl.stage("detecting source language");
        log("Detecting source language...");
        let sample = crate::scriptcheck::source_sample(&ex.unique);
        // What play has shown of a Unity game may be a menu in the target
        // language, which says nothing about the rest.
        let partial = g.engine == crate::engine::EngineKind::Unity;
        let found = if partial {
            let mut others = ex.unique.clone();
            others.retain(|text| !crate::scriptcheck::written_in(text, &tgt));
            crate::scriptcheck::source_so_far(&others, &tgt)
        } else {
            crate::scriptcheck::identify_source(&sample)
        };
        if let Some(source) = found {
            if source != src {
                language::save_detected_source(&g.path, &source)?;
                src = source;
            }
            log(&format!("Source: {src} (detected locally)"));
        } else if crate::scriptcheck::lang_scripts(&src).is_none() {
            use language::PICK_SOURCE;
            let translation_only = if let Some(profile) = managed_profile {
                profile.translation_only
            } else {
                cfg.connection.endpoint_translation_only.unwrap_or(false)
                    || runtime::endpoint_translation_only(
                        cfg.connection.model.as_deref().unwrap_or(""),
                    )?
            };
            anyhow::ensure!(!translation_only, "{PICK_SOURCE}");
            let created = if managed_profile.is_some() {
                connect(log)
            } else {
                connect(&mut |line| endpoint_setup.push(line.to_owned()))
            }
            .map_err(|error| anyhow::anyhow!("{PICK_SOURCE} {error:#}"))?;
            if managed_profile.is_none() {
                if let Err(error) = created.health() {
                    report_preflight(g, (false, vec![error.to_string()]), 0.0, log)?;
                }
            }
            anyhow::ensure!(!created.translation_only()?, "{PICK_SOURCE}");
            src = created
                .detect_language(&sample)
                .map_err(|error| anyhow::anyhow!("{PICK_SOURCE} {error:#}"))?;
            anyhow::ensure!(
                crate::scriptcheck::lang_scripts(&src).is_some(),
                "{PICK_SOURCE}"
            );
            if !partial || !language::same_language(&src, &tgt) {
                language::save_detected_source(&g.path, &src)?;
            }
            log(&format!("Source: {src} (detected by the chat model)"));
            llm = Some(created);
        }
    }
    if language::same_language(&src, &tgt) {
        scanned(ex.unique.len(), 0, 0);
        log(&language::already_in_language(&tgt));
        return Ok(Stats {
            positions: ex.total(),
            unique: ex.unique.len(),
            source_lang: src,
            target_lang: tgt,
            ..Stats::default()
        });
    }
    // An empty source here means there is nothing to translate.
    let configured_profile = if managed_profile.is_some() {
        managed_profile
    } else {
        runtime::endpoint_prompt_profile(cfg.connection.model.as_deref().unwrap_or(""))?
    };
    if let Some(refusal) = configured_profile
        .filter(|_| !src.is_empty())
        .and_then(|profile| profile.pair_refusal(&src, &tgt))
    {
        anyhow::bail!(refusal);
    }
    if only.is_none() && !src.is_empty() {
        mark_started(&src, &tgt, g, log);
    }
    let scan::Sources {
        queued,
        draws,
        replayed_draws,
        runtime,
        lookahead,
        lookahead_set,
        lookahead_for_inject,
        lookahead_files,
        lookahead_params,
    } = scanner.sources(
        cfg,
        &mut ex,
        assets.as_ref(),
        memo_scan.as_deref(),
        (&src, &tgt),
        only,
        log,
    )?;
    profile_stage("sources", log);
    let unique: Vec<_> = ex.unique.iter().chain(&runtime).chain(&lookahead).collect();
    // Lines with no file to write: their answers must suit a drawn line.
    // Names a script compares are drawn only through the backstop.
    let display_only: BTreeSet<String> = runtime
        .union(&lookahead_set)
        .cloned()
        .chain(ex.backstop_names.iter().cloned())
        .collect();
    if unique.is_empty() {
        scanned(ex.unique.len(), 0, 0);
        return Ok(Stats {
            reusable: Some(ReusableScan {
                extraction: detached_ex,
                lookahead_pair: lookahead_for_inject
                    .as_ref()
                    .map(|_| (src.clone(), tgt.clone())),
                lookahead: lookahead_for_inject.unwrap_or_default(),
            }),
            ..Default::default()
        });
    }

    let trace_api = cfg.diagnostics.trace_api.unwrap_or(false);

    enum EitherCache<'a> {
        Borrowed(&'a mut TranslationCache),
        Owned(Box<TranslationCache>),
    }
    let mut owned_cache = None;
    let owned_scenes;
    let mut precomputed_locations = None;
    let mut preloaded_resources = None;
    let setup_threads = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let cache: &mut TranslationCache = if memo_scan.is_none() && setup_threads > 1 {
        let (cache_res, scenes_res, res_file, loc_flags) = std::thread::scope(|s| {
            let scenes_handle = s.spawn(|| scene::assemble(g, &ex));
            let loaded_cache = match shared_cache {
                Some(cache) => Ok(EitherCache::Borrowed(cache)),
                None => TranslationCache::for_game(&g.path, &src, &tgt).map(|loaded| {
                    telemetry::log_cache_event(
                        "load",
                        &src,
                        &tgt,
                        None,
                        Some(json!({"entries": loaded.len(), "path": loaded.path.display().to_string()})),
                    );
                    EitherCache::Owned(Box::new(loaded))
                }),
            };
            let res_file = crate::resources::resource_path(g, &src, &tgt)
                .and_then(|path| Ok((path.clone(), crate::resources::read_resource_file(&path)?)));
            let loc_flags = match (&loaded_cache, &res_file) {
                (Ok(either), Ok((_, file))) => {
                    let terms = characters::kept_names(file);
                    let cache_ref = match either {
                        EitherCache::Borrowed(c) => &**c,
                        EitherCache::Owned(c) => c.as_ref(),
                    };
                    Some(super::verify::assess_locations_for_with_threads(
                        cache_ref,
                        &ex,
                        &terms,
                        scope.selected(),
                        setup_threads.saturating_sub(1).max(1),
                    ))
                }
                _ => None,
            };
            let scenes_res = scenes_handle.join().expect("scene assemble worker");
            (loaded_cache, scenes_res, res_file, loc_flags)
        });
        owned_scenes = scenes_res?;
        precomputed_locations = loc_flags;
        preloaded_resources = Some(res_file?);
        match cache_res? {
            EitherCache::Borrowed(c) => c,
            EitherCache::Owned(c) => owned_cache.insert(*c),
        }
    } else {
        let cache: &mut TranslationCache = match shared_cache {
            Some(cache) => cache,
            None => {
                let loaded = TranslationCache::for_game(&g.path, &src, &tgt)?;
                telemetry::log_cache_event(
                    "load",
                    &src,
                    &tgt,
                    None,
                    Some(
                        json!({"entries": loaded.len(), "path": loaded.path.display().to_string()}),
                    ),
                );
                owned_cache.insert(loaded)
            }
        };
        if memo_scan.is_none() {
            owned_scenes = scene::assemble(g, &ex)?;
        } else {
            owned_scenes = Vec::new();
        }
        cache
    };
    let scenes: &[scene::Scene] = match &memo_scan {
        Some(scan) => scan.scenes(g)?,
        None => &owned_scenes,
    };
    let started_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
    profile_stage("cache", log);
    let mut characters = match &memo_scan {
        Some(scan) => scan.characters(g, (&src, &tgt))?,
        None => match preloaded_resources {
            Some((path, file)) => {
                let scanned = std::sync::Arc::new(characters::Scanned::new(
                    g,
                    &src,
                    scenes,
                    &ex.name_box_names,
                )?);
                characters::Index::from_scanned(scanned, path, file)
            }
            None => characters::Index::new(g, (&src, &tgt), scenes, &ex.name_box_names)?,
        },
    };
    characters.configure_exchanges(configured_profile, (&src, &tgt), scenes, scope.selected());
    profile_stage("characters", log);
    let resume = ctl.resume();
    let plan::CachePlan {
        stale,
        stale_sources,
        location_flags,
        flags,
    } = plan::CachePlan::read_with_options(
        cache,
        &ex,
        &unique,
        scenes,
        &characters,
        &display_only,
        resume.as_ref(),
        scope.selected(),
        setup_threads,
        precomputed_locations,
    );
    let usable_flags: Vec<bool> = flags.iter().map(|f| f.0).collect();
    let reviewed_flags: Vec<bool> = flags.iter().map(|f| f.1).collect();
    let cached_before = usable_flags.iter().filter(|u| **u).count();
    scanned(unique.len(), cached_before, unique.len() - cached_before);
    let plan::Priority {
        sources: priority,
        resolved,
        runtime_pending,
    } = plan::Priority::from_queue(
        &unique,
        &flags,
        &runtime,
        &queued,
        replayed_draws,
        scope.selected(),
    );
    if !scope.live() {
        observe::clear_resolved(&g.path, &src, &tgt, &resolved)?;
        observe::enqueue_runtime(&g.path, &src, &tgt, &runtime_pending)?;
    }
    // Live fixes already publish those rows through the play session.
    if let Some(copy) = ctl.live_copy.as_deref().filter(|_| !scope.live()) {
        publish::Live {
            game: g,
            cfg,
            copy,
            extraction: &ex,
        }
        .backstop(cache, draws, &lookahead, &lookahead_set, log)?;
    }
    let plan::Selected {
        pending,
        title,
        ordinary,
        re_ask,
        left_alone,
    } = plan::Selection {
        scope,
        unique: &unique,
        usable_flags: &usable_flags,
        reviewed_flags: &reviewed_flags,
        stale_sources: &stale_sources,
        priority: &priority,
        resume: resume.as_ref(),
    }
    .run(plan::askable_title(g), cache);
    profile_stage("cache_plan", log);
    let no_answer = unique.len() - cached_before;
    if again {
        log(&format!(
            "Translating again: {} already-translated lines ({} had no answer, \
             {} left alone as reviewed)",
            re_ask, no_answer, left_alone
        ));
    } else {
        log(&format!(
            "Cache: {} cached, {} pending",
            cached_before,
            pending.len()
        ));
    }
    let mut stats = Stats {
        positions: ex.total(),
        unique: unique.len(),
        cached_before,
        pending: pending.len(),
        source_lang: src.clone(),
        target_lang: tgt.clone(),
        unity_shipped: unity_scan
            .as_ref()
            .and_then(crate::engine::unity::Scan::snapshot),
        reusable: Some(ReusableScan {
            extraction: detached_ex,
            lookahead_pair: lookahead_for_inject
                .as_ref()
                .map(|_| (src.clone(), tgt.clone())),
            lookahead: lookahead_for_inject.unwrap_or_default(),
        }),
        ..Default::default()
    };
    if pending.is_empty() {
        return Ok(stats);
    }

    // Gather everything that reads game data files (glossary and play order)
    // before releasing the scan snapshot, so the model phase holds zero parsed
    // data files in memory.
    let mut glossary_terms = match &memo_scan {
        Some(scan) => scan.glossary(g).to_vec(),
        None => extract_glossary(g),
    };
    let mut glossary_seen: HashSet<String> = glossary_terms.iter().cloned().collect();
    for term in ex.actor_names.iter().chain(&ex.name_box_names) {
        if !ex.script_literals.contains(term) && glossary_seen.insert(term.clone()) {
            glossary_terms.push(term.clone());
        }
    }
    let glossary_matcher = plan::GlossaryMatcher::new(&glossary_terms);
    let mut owned_play_order = None;
    let play_order = if g.engine.is_mv_mz() || (g.engine == EngineKind::VxAce && !scope.live()) {
        match &memo_scan {
            Some(scan) => scan.play_order(g),
            None => crate::engine::mvmz::play_order::PlayOrder::load(g)
                .map(|order| &*owned_play_order.insert(order)),
        }
    } else {
        None
    };
    crate::engine::snapshot::release_parsed_data();
    profile_stage("glossary_and_play_order", log);

    if managed_profile.is_none() {
        let price = config::active_connection(cfg)?.and_then(|profile| profile.price_per_million);
        let address = cfg.connection.api_url.as_deref().unwrap_or("");
        if price.is_some()
            || (!address.is_empty()
                && crate::connections::Privacy::for_address(address)
                    == crate::connections::Privacy::Internet)
        {
            let estimate = crate::connections::TokenEstimate::for_lines(
                pending.iter().map(String::as_str),
                cfg,
            );
            log(&estimate.label(price));
        }
    }

    if let Some(judge) = judge.filter(|_| characters.needs_inference() && !ctl.cancelled()) {
        // A managed session hosts one model. Complete the small character pass
        // before preparing the translator, then the same session swaps weights.
        drop(llm.take());
        ctl.stage("preparing characters");
        match judge(log) {
            Ok(Some(client)) => characters.prepare(
                Some(&client.with_cancellation(ctl)),
                || ctl.cancelled(),
                log,
            )?,
            Ok(None) => log("Character inference needs an installed general-purpose model."),
            Err(error) => log(&format!("Character judge unavailable: {error:#}")),
        }
    }

    // -- preflight: never start an hour of work on an endpoint that cannot do
    // the job -------------------------------------------------------------
    if ctl.cancelled() {
        anyhow::bail!("cancelled before translation started");
    }
    ctl.stage("getting the translator ready");
    let mut preflight_start = Instant::now();
    let mut preflight_calls = 0;
    let mut preflight_batch_cap_hits = 0;
    let verdict = if ctl.model_checked {
        (true, Vec::new())
    } else if managed_profile.is_some() {
        let client = match llm.as_ref() {
            Some(client) => client,
            None => llm.insert(connect(log)?),
        };
        preflight_start = Instant::now();
        client.start_measurement();
        let verdict = client.preflight(&tgt, log);
        if let Some(metrics) = client.take_measurement() {
            preflight_calls = metrics.http_attempts;
            preflight_batch_cap_hits = metrics.batch_cap_hits;
        }
        verdict
    } else {
        preflight(cfg, log)
    };
    let preflight_seconds = preflight_start.elapsed().as_secs_f64();
    report_preflight(g, verdict, preflight_seconds, log)?;
    for line in &endpoint_setup {
        log(line);
    }
    let llm = match llm {
        Some(client) => client,
        None => connect(log)?,
    };
    if managed_profile.is_none() {
        llm.emit_translator_identity(None);
        ctl.switched();
    }
    llm.start_measurement();
    if !glossary_terms.is_empty() {
        log(&format!(
            "Glossary: {} proper-name terms",
            glossary_terms.len()
        ));
    }
    ctl.stage("preparing characters");
    let judge = (!llm.translation_only()?).then_some(&llm);
    characters.prepare(judge, || ctl.cancelled(), log)?;
    profile_stage("model_and_character_preparation", log);

    // An endpoint can select a served model when the configured name is empty.
    let active_profile = llm.prompt_profile();
    if active_profile.map(|profile| &profile.id) != configured_profile.map(|profile| &profile.id) {
        characters.configure_exchanges(active_profile, (&src, &tgt), scenes, scope.selected());
    }
    let planner = plan::BatchPlanner {
        priority: &priority,
        lookahead: &lookahead_set,
        labels: &ex.name_box_names,
    };
    let plan::BatchPlan {
        batches,
        lookahead_total,
        joined,
    } = planner.run(plan::BatchInput {
        game: g,
        scenes,
        pending: &pending,
        stale: &stale,
        ordinary: &ordinary,
        lookahead_files: &lookahead_files,
        characters: &characters,
        glossary: &glossary_matcher,
        play_order: g.engine.is_mv_mz().then_some(play_order).flatten(),
        title: title.as_deref(),
        limits: llm.batch_limits(),
        with_context: !llm.retry_context("A").is_empty(),
        ctl,
    });
    let kept_names = characters.kept_names();
    if let Some((pieces, packed)) = joined {
        log(&format!(
            "Batches: joined {} scene batches into {} full requests",
            activity::format_count(pieces),
            activity::format_count(packed)
        ));
    }
    let labels = |batch: &SceneBatch<'_>| planner.labels(batch);
    // A previous run's measured throughput makes the estimate honest.
    let est: Option<i64> = llm
        .profile
        .borrow()
        .measured
        .get("last_call")
        .and_then(|lc| {
            let n = lc.get("n").and_then(|v| v.as_i64()).unwrap_or(0);
            let secs = lc.get("seconds").and_then(|v| v.as_f64()).unwrap_or(0.0);
            if n > 0 && secs > 0.0 {
                Some(((secs / n as f64) * pending.len() as f64 / 60.0) as i64)
            } else {
                None
            }
        });
    log(&format!(
        "Translating {} strings in {} batches{}",
        pending.len(),
        batches.len(),
        est.map(|m| format!(", ~{m} min based on last run"))
            .unwrap_or_default()
    ));

    // The bar changes what it counts here: files read becomes batches asked, so
    // both halves are set together — a game with 312 data files and 40 batches
    // would otherwise read a progress of 312/40 until the first batch finished.
    ctl.progress.done.store(0, Relaxed);
    ctl.progress.total.store(batches.len(), Relaxed);
    let dependencies: Vec<_> = batches
        .iter()
        .map(|batch| BatchDependencies::new(batch, &characters, &glossary_matcher, ctl))
        .collect();
    ctl.progress.processed.store(0, Relaxed);
    ctl.progress
        .pending
        .store(batches.iter().map(|batch| batch.texts.len()).sum(), Relaxed);
    // While the game is played, its events move batches forward between
    // rounds. `order` is the dispatch sequence over `batches`; promotion only
    // permutes it, keeping every batch after the batches its prompt reads.
    let mut order: Vec<usize> = (0..batches.len()).collect();
    let mut section_run = progress::Run::new(
        &batches,
        &ex,
        g.engine,
        scope.live(),
        ctl,
        &lookahead_set,
        &lookahead_params,
    );
    if !scope.live() {
        let pending_set: HashSet<&str> = batches
            .iter()
            .flat_map(|batch| batch.texts.iter().map(String::as_str))
            .collect();
        let cached_sections =
            progress::sections_from_extraction(&ex, |text| !pending_set.contains(text));
        section_run.add_already_done(&cached_sections);
    }
    if title.is_some() && !scope.live() {
        section_run.title();
    }
    let fixed = |index: usize| {
        let batch = &batches[index];
        labels(batch) || batch.priority || batch.names
    };
    let mut play_priority = crate::engine::mvmz::play_events::Priority::new(
        batches
            .iter()
            .zip(&dependencies)
            .enumerate()
            .map(
                |(index, (batch, needs))| crate::engine::mvmz::play_events::Batch {
                    fixed: fixed(index),
                    maps: batch.maps(),
                    scenes: batch.scenes.clone(),
                    texts: &batch.texts,
                    reads: needs.reads.iter().copied().collect(),
                    writes: needs.writes.iter().copied().collect(),
                },
            )
            .collect(),
    );
    if !scope.live() {
        let ace_order = (g.engine == EngineKind::VxAce)
            .then_some(play_order)
            .flatten();
        play_priority.reorder_by(&mut order[usize::from(title.is_some())..], |index| {
            let map =
                ace_order.and_then(|order| batches[index].file().map(|file| order.rank(file)));
            (!fixed(index), section_run.key(index), map, index)
        });
        play_priority.set_baseline(&order);
    }
    let play = ctl
        .live_copy
        .as_deref()
        .map(crate::engine::mvmz::play_events::Feed::new);
    let prior_speed = llm
        .profile
        .borrow()
        .measured
        .get("last_call")
        .and_then(|m| {
            let seconds = m.get("seconds")?.as_f64()?;
            (seconds > 0.0).then_some(m.get("n")?.as_f64()? / seconds)
        });
    section_run.working(order.first().copied(), &batches, scenes, cache, prior_speed);
    ctl.set_sections(&section_run.view);
    profile_stage("batch_plan", log);
    let outcome = dispatch::run_batches(
        DispatchInput {
            g,
            cfg,
            scope,
            ctl,
            game,
            src: &src,
            tgt: &tgt,
            ex: &ex,
            scenes,
            characters: &characters,
            display_only: &display_only,
            location_flags: &location_flags,
            started_at: &started_at,
            title: title.as_deref(),
            lookahead_set: &lookahead_set,
            lookahead_total,
            kept_names: &kept_names,
            llm: &llm,
            planner: &planner,
            batches: &batches,
            dependencies: &dependencies,
            prior_speed,
        },
        DispatchState {
            order,
            section_run,
            play_priority,
            play,
        },
        cache,
        &mut stats,
        log,
    )?;
    summary::finish_run(
        FinishInput {
            g,
            src: &src,
            tgt: &tgt,
            gpath: &gpath,
            trace_api,
            scope,
            ctl,
            llm: &llm,
            ex: &ex,
            display_only: &display_only,
            priority: &priority,
            batches: &batches,
            kept_names: &kept_names,
            t0,
            scan_seconds,
            connect_seconds: connect_seconds.get(),
            preflight_seconds,
            preflight_calls,
            preflight_batch_cap_hits,
        },
        outcome,
        cache,
        stats,
        log,
    )
}
