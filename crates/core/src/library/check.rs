//! Parallel background progress checking for discovered library games.

use super::scan_summary::{directory, Check, PairCaches};
use super::{CheckUpdate, DiscoveredEntry, Entry};
use crate::config::Settings;
use crate::detect::Game;
use crate::engine::EngineKind;

fn default_check_workers() -> usize {
    std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .max(1)
}

/// Read each matching summary before rescanning stale games in recency order.
/// Call from a background thread. The caller owns cancellation and priority.
pub fn check_progress(
    entries: Vec<DiscoveredEntry>,
    cfg: &Settings,
    ctl: &crate::pipeline::Ctl,
    emit: impl FnMut(CheckUpdate),
) {
    check_progress_with_workers(entries, cfg, ctl, default_check_workers(), emit);
}

pub(super) fn check_progress_with_workers(
    entries: Vec<DiscoveredEntry>,
    cfg: &Settings,
    ctl: &crate::pipeline::Ctl,
    max_workers: usize,
    mut emit: impl FnMut(CheckUpdate),
) {
    let root = directory();
    let candidates: Vec<(Entry, Game)> = entries
        .into_iter()
        .filter_map(|(entry, game)| game.map(|game| (entry, game)))
        .collect();
    let games = candidates.len();
    emit(CheckUpdate::Count(0, games));
    if games == 0 || ctl.cancelled() {
        return;
    }

    let workers = max_workers.max(1).min(games);
    let mut done = 0usize;

    // Phase 1: detect missing source languages and read any existing scan summaries.
    enum Phase1 {
        Prepared {
            item: Box<(Entry, Check)>,
            previous: Option<String>,
            updates: Vec<CheckUpdate>,
        },
        Finished {
            updates: Vec<CheckUpdate>,
        },
        Cancelled,
    }

    let phase1_one = |(mut entry, game): (Entry, Game), caches: &mut PairCaches| -> Phase1 {
        if ctl.cancelled() {
            return Phase1::Cancelled;
        }
        let mut updates = Vec::new();
        let mut detected_now = false;
        if entry.source.is_none() {
            match detect_game_source(&game, cfg, ctl) {
                Ok(Some(source)) => {
                    if let Err(error) = crate::flow::save_detected_source(&game.path, &source) {
                        updates.push(CheckUpdate::Error(format!(
                            "could not save detected source language for {}: {error:#}",
                            entry.path.display()
                        )));
                    }
                    entry.source = Some(source);
                    let suffix = format!(" · {}", crate::flow::SOURCE_NOT_DETECTED);
                    if entry.note.ends_with(&suffix) {
                        let new_len = entry.note.len() - suffix.len();
                        entry.note.truncate(new_len);
                    }
                    detected_now = true;
                }
                Ok(None) => {}
                Err(_) if ctl.cancelled() => return Phase1::Cancelled,
                Err(error) => updates.push(CheckUpdate::Error(format!(
                    "could not detect source language for {}: {error:#}",
                    entry.path.display()
                ))),
            }
        }
        if game.engine == EngineKind::Unity
            && !crate::engine::unity::shipped_file(&game).is_ok_and(|path| path.is_file())
            && !crate::engine::unity::scanned_file(&game).is_ok_and(|path| path.is_file())
        {
            if detected_now {
                updates.push(CheckUpdate::Game(Box::new(entry)));
            }
            return Phase1::Finished { updates };
        }
        let mut scan_cfg = cfg.clone();
        scan_cfg.insert("target_language".into(), entry.target.clone().into());
        scan_cfg.insert(
            "source_language".into(),
            entry.source.as_deref().unwrap_or("auto").into(),
        );
        let check = match Check::new(
            &root,
            game,
            scan_cfg,
            entry.source.clone(),
            entry.target.clone(),
        ) {
            Ok(check) => check,
            Err(error) => {
                updates.push(CheckUpdate::Error(format!(
                    "could not prepare scan summary for {}: {error:#}",
                    entry.path.display()
                )));
                if detected_now {
                    updates.push(CheckUpdate::Game(Box::new(entry)));
                }
                return Phase1::Finished { updates };
            }
        };
        let previous = match check.read() {
            Ok(Some(summary)) => {
                // Paint existing results before touching possibly slow game
                // storage. A changed fingerprint will replace them below.
                match check.progress(&summary, caches) {
                    Ok(progress) => {
                        entry.progress = Some(progress);
                        updates.push(CheckUpdate::Game(Box::new(entry.clone())));
                    }
                    Err(error) => {
                        updates.push(CheckUpdate::Error(format!(
                            "could not read translations for {}: {error:#}",
                            entry.path.display()
                        )));
                        if detected_now {
                            updates.push(CheckUpdate::Game(Box::new(entry.clone())));
                        }
                    }
                }
                Some(summary.fingerprint)
            }
            Ok(None) => {
                if detected_now {
                    updates.push(CheckUpdate::Game(Box::new(entry.clone())));
                }
                None
            }
            Err(error) => {
                updates.push(CheckUpdate::Error(format!(
                    "could not read scan summary for {}: {error:#}",
                    entry.path.display()
                )));
                if detected_now {
                    updates.push(CheckUpdate::Game(Box::new(entry.clone())));
                }
                None
            }
        };
        Phase1::Prepared {
            item: Box::new((entry, check)),
            previous,
            updates,
        }
    };

    let mut prepared = Vec::new();
    if workers <= 1 {
        let mut caches = PairCaches::default();
        for item in candidates {
            match phase1_one(item, &mut caches) {
                Phase1::Cancelled => return,
                Phase1::Finished { updates } => {
                    for u in updates {
                        emit(u);
                    }
                    done += 1;
                    emit(CheckUpdate::Count(done, games));
                }
                Phase1::Prepared {
                    item,
                    previous,
                    updates,
                } => {
                    for u in updates {
                        emit(u);
                    }
                    let (entry, check) = *item;
                    prepared.push((entry, check, previous));
                }
            }
        }
    } else {
        let queue = std::sync::Mutex::new(candidates.into_iter());
        let (tx, rx) = std::sync::mpsc::channel::<Phase1>();
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let tx = tx.clone();
                let queue = &queue;
                let phase1_one = &phase1_one;
                scope.spawn(move || {
                    let mut caches = PairCaches::default();
                    loop {
                        if ctl.cancelled() {
                            break;
                        }
                        let next = queue.lock().unwrap_or_else(|e| e.into_inner()).next();
                        let Some(item) = next else {
                            break;
                        };
                        let res = phase1_one(item, &mut caches);
                        if matches!(res, Phase1::Cancelled) || tx.send(res).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(tx);
            for res in rx {
                if ctl.cancelled() {
                    break;
                }
                match res {
                    Phase1::Cancelled => break,
                    Phase1::Finished { updates } => {
                        for u in updates {
                            emit(u);
                        }
                        done += 1;
                        emit(CheckUpdate::Count(done, games));
                    }
                    Phase1::Prepared {
                        item,
                        previous,
                        updates,
                    } => {
                        for u in updates {
                            emit(u);
                        }
                        let (entry, check) = *item;
                        prepared.push((entry, check, previous));
                    }
                }
            }
        });
        if ctl.cancelled() {
            return;
        }
    }

    // Phase 2: check fingerprints in parallel so unchanged summaries finish fast.
    enum Phase2 {
        Unchanged,
        Error(String),
        Pending(Box<(Entry, Check)>),
        Cancelled,
    }

    let phase2_one = |(entry, check, previous): (Entry, Check, Option<String>)| -> Phase2 {
        if ctl.cancelled() {
            return Phase2::Cancelled;
        }
        if let Some(previous) = previous {
            match check.fingerprint() {
                Ok(current) if current == previous => return Phase2::Unchanged,
                Ok(_) => (),
                Err(error) => {
                    return Phase2::Error(format!(
                        "could not check scan inputs for {}: {error:#}",
                        entry.path.display()
                    ));
                }
            }
        }
        Phase2::Pending(Box::new((entry, check)))
    };

    let mut pending = Vec::new();
    let p2_workers = max_workers.max(1).min(prepared.len());
    if p2_workers <= 1 {
        for item in prepared {
            match phase2_one(item) {
                Phase2::Cancelled => return,
                Phase2::Unchanged => {
                    done += 1;
                    emit(CheckUpdate::Count(done, games));
                }
                Phase2::Error(err) => {
                    emit(CheckUpdate::Error(err));
                    done += 1;
                    emit(CheckUpdate::Count(done, games));
                }
                Phase2::Pending(item) => pending.push(*item),
            }
        }
    } else {
        let queue = std::sync::Mutex::new(prepared.into_iter());
        let (tx, rx) = std::sync::mpsc::channel::<Phase2>();
        std::thread::scope(|scope| {
            for _ in 0..p2_workers {
                let tx = tx.clone();
                let queue = &queue;
                let phase2_one = &phase2_one;
                scope.spawn(move || loop {
                    if ctl.cancelled() {
                        break;
                    }
                    let next = queue.lock().unwrap_or_else(|e| e.into_inner()).next();
                    let Some(item) = next else {
                        break;
                    };
                    let res = phase2_one(item);
                    if matches!(res, Phase2::Cancelled) || tx.send(res).is_err() {
                        break;
                    }
                });
            }
            drop(tx);
            for res in rx {
                if ctl.cancelled() {
                    break;
                }
                match res {
                    Phase2::Cancelled => break,
                    Phase2::Unchanged => {
                        done += 1;
                        emit(CheckUpdate::Count(done, games));
                    }
                    Phase2::Error(err) => {
                        emit(CheckUpdate::Error(err));
                        done += 1;
                        emit(CheckUpdate::Count(done, games));
                    }
                    Phase2::Pending(item) => pending.push(*item),
                }
            }
        });
        if ctl.cancelled() {
            return;
        }
    }

    // Phase 3: scan stale/missing games in recency order, bounded to `max_workers`.
    pending.sort_by_key(|(_, check)| std::cmp::Reverse(check.recent));
    let p3_workers = max_workers.max(1).min(pending.len());
    if p3_workers <= 1 {
        let mut caches = PairCaches::default();
        for (mut entry, check) in pending {
            if ctl.cancelled() {
                return;
            }
            match check.scan(ctl, &mut caches) {
                Ok(progress) => {
                    entry.progress = Some(progress);
                    emit(CheckUpdate::Game(Box::new(entry)));
                }
                Err(_) if ctl.cancelled() => return,
                Err(error) => emit(CheckUpdate::Error(format!(
                    "could not measure {}: {error:#}",
                    entry.path.display()
                ))),
            }
            done += 1;
            emit(CheckUpdate::Count(done, games));
        }
    } else {
        let queue = std::sync::Mutex::new(pending.into_iter());
        let (tx, rx) = std::sync::mpsc::channel::<CheckUpdate>();
        std::thread::scope(|scope| {
            for _ in 0..p3_workers {
                let tx = tx.clone();
                let queue = &queue;
                scope.spawn(move || {
                    let mut caches = PairCaches::default();
                    loop {
                        if ctl.cancelled() {
                            break;
                        }
                        let next = queue.lock().unwrap_or_else(|e| e.into_inner()).next();
                        let Some((mut entry, check)) = next else {
                            break;
                        };
                        let update = match check.scan(ctl, &mut caches) {
                            Ok(progress) => {
                                entry.progress = Some(progress);
                                CheckUpdate::Game(Box::new(entry))
                            }
                            Err(_) if ctl.cancelled() => break,
                            Err(error) => CheckUpdate::Error(format!(
                                "could not measure {}: {error:#}",
                                entry.path.display()
                            )),
                        };
                        if tx.send(update).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(tx);
            for update in rx {
                if ctl.cancelled() {
                    break;
                }
                emit(update);
                done += 1;
                emit(CheckUpdate::Count(done, games));
            }
        });
    }
}

/// Detect a game's source language locally from a bounded sample of its text,
/// without running a model or extracting the whole game.
fn detect_game_source(
    game: &Game,
    cfg: &Settings,
    ctl: &crate::pipeline::Ctl,
) -> anyhow::Result<Option<String>> {
    const SAMPLE_LIMIT: usize = 120;
    if game.engine == EngineKind::Unity {
        let lines = crate::engine::unity::shipped::sample_lines(game, SAMPLE_LIMIT, ctl)?;
        return Ok(crate::scriptcheck::detect_source_from_sample(&lines));
    }
    let engine = crate::engine::data_for(game);
    engine.check_scan(game)?;
    let scan = crate::engine::scan_cfg(cfg, game)?;
    let assets = game.assets();
    let mut ex = crate::extract::Extraction::new(assets.as_ref());
    for fname in engine.data_files(game) {
        anyhow::ensure!(!ctl.cancelled(), "scan cancelled");
        scan.scan_file(game, &fname, &mut ex);
        if ex.unique.len() >= SAMPLE_LIMIT {
            break;
        }
    }
    anyhow::ensure!(!ctl.cancelled(), "scan cancelled");
    Ok(crate::scriptcheck::detect_source_from_sample(&ex.unique))
}
