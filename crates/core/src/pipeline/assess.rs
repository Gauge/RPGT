//! Parallel assessment of cached answers across extracted game locations.

use crate::cache::{location_key, TranslationCache};
use crate::characters;
use crate::detect::Game;
use crate::extract::{self, Extraction};
use crate::scriptcheck::can_keep_unchanged;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

/// Whether a cache entry is usable and whether a person signed it off.
pub(crate) fn assess(entry: Option<(&str, &Map<String, Value>)>, s: &str) -> (bool, bool) {
    assess_with(
        entry,
        s,
        &crate::codes::EscapeBoundaries::default(),
        ("", ""),
        &[],
    )
}

pub(super) fn assess_with(
    entry: Option<(&str, &Map<String, Value>)>,
    s: &str,
    boundaries: &crate::codes::EscapeBoundaries,
    pair: (&str, &str),
    terms: &[&str],
) -> (bool, bool) {
    let Some((v, meta)) = entry else {
        return (false, false);
    };
    let reviewed = meta
        .get("reviewed")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
        || crate::cache::explicit_keep(meta);
    let partial = meta
        .get("partial")
        .and_then(|x| x.as_bool())
        .unwrap_or(false);
    let kept = meta.get("kept").and_then(|x| x.as_bool()).unwrap_or(false);
    let usable = !partial
        && boundaries.safe(s, v)
        && (reviewed
            || if kept {
                s == v && can_keep_unchanged(s, pair.0, pair.1, terms)
            } else {
                !is_echo(s, v)
            });
    (usable, reviewed)
}

/// Cache status per unique source whose game has overrides. When a source
/// occurs more than once, every occurrence must have a usable (or reviewed)
/// answer before the corresponding flag can be true.
pub(crate) fn assess_game_locations<'a>(
    game: &Game,
    cache: &TranslationCache,
    ex: &'a Extraction<'_>,
) -> anyhow::Result<HashMap<&'a str, (bool, bool)>> {
    let file = characters::keep_resources(game, (&cache.source_lang, &cache.target_lang))?;
    Ok(assess_locations(cache, ex, &characters::kept_names(&file)))
}

pub(crate) fn assess_locations<'a>(
    cache: &TranslationCache,
    ex: &'a Extraction<'_>,
    terms: &[&str],
) -> HashMap<&'a str, (bool, bool)> {
    assess_locations_for(cache, ex, terms, None)
}

/// Assess cached answers for extracted locations. When `only` is `Some`, only
/// sources in `only` are assessed, avoiding O(whole game) work on live rounds.
pub(crate) fn assess_locations_for<'a>(
    cache: &TranslationCache,
    ex: &'a Extraction<'_>,
    terms: &[&str],
    only: Option<&HashSet<String>>,
) -> HashMap<&'a str, (bool, bool)> {
    let threads = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    assess_locations_for_with_threads(cache, ex, terms, only, threads)
}

pub(crate) fn assess_locations_for_with_threads<'a>(
    cache: &TranslationCache,
    ex: &'a Extraction<'_>,
    terms: &[&str],
    only: Option<&HashSet<String>>,
    threads: usize,
) -> HashMap<&'a str, (bool, bool)> {
    let workers = threads.clamp(1, 16);
    let assess_entry = |entry: Option<(&str, &Map<String, Value>)>, source: &str| {
        let (mut usable, reviewed) = assess_with(
            entry,
            source,
            ex.escape_scopes.for_source(source),
            (&cache.source_lang, &cache.target_lang),
            terms,
        );
        if !reviewed
            && entry.is_some_and(|(answer, meta)| {
                let answer = answer.trim();
                meta.get("batch_checked") != Some(&Value::Bool(true))
                    && source.trim() != answer
                    && ex.seen.contains(answer)
            })
        {
            usable = false;
        }
        (usable, reviewed)
    };
    let mut location_flags = match only {
        Some(wanted) => {
            let mut map = HashMap::<&'a str, (bool, bool)>::with_capacity(wanted.len());
            for source in wanted {
                if let Some(source) = ex.seen.get(source) {
                    let entry = cache.get_with_meta(source);
                    if entry.is_some() {
                        map.insert(source.as_str(), assess_entry(entry, source));
                    }
                }
            }
            map
        }
        None if workers <= 1 || ex.unique.len() < 512 => {
            let mut map = HashMap::<&'a str, (bool, bool)>::with_capacity(ex.unique.len());
            for source in &ex.unique {
                let entry = cache.get_with_meta(source);
                if entry.is_some() {
                    map.insert(source.as_str(), assess_entry(entry, source));
                }
            }
            map
        }
        None => {
            let chunk_size = ex.unique.len().div_ceil(workers);
            let assess_ref = &assess_entry;
            let parts: Vec<Vec<(&'a str, (bool, bool))>> = std::thread::scope(|scope| {
                let handles: Vec<_> = ex
                    .unique
                    .chunks(chunk_size)
                    .map(|chunk| {
                        scope.spawn(move || {
                            let mut out = Vec::with_capacity(chunk.len());
                            for source in chunk {
                                let entry = cache.get_with_meta(source);
                                if entry.is_some() {
                                    out.push((source.as_str(), assess_ref(entry, source)));
                                }
                            }
                            out
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("assess_locations worker"))
                    .collect()
            });
            let total: usize = parts.iter().map(Vec::len).sum();
            let mut map = HashMap::with_capacity(total);
            for part in parts {
                map.extend(part);
            }
            map
        }
    };
    if cache.has_overrides() {
        let assess_at = |file: &str, path: &[extract::Seg], offset, source: &str| {
            assess_entry(
                cache
                    .override_at(&location_key(file, path, offset), source)
                    .or_else(|| cache.get_with_meta(source)),
                source,
            )
        };
        let total_locs = ex.locations.len() + ex.script_lits.len();
        if workers <= 1 || total_locs < 512 {
            let mut overrides = HashMap::new();
            for (file, path, source) in &ex.locations {
                if only.is_some_and(|wanted| !wanted.contains(source.as_str())) {
                    continue;
                }
                let flags = overrides.entry(source.as_str()).or_insert((true, true));
                let (usable, reviewed) = assess_at(file, path, None, source);
                *flags = (flags.0 && usable, flags.1 && reviewed);
            }
            for lit in &ex.script_lits {
                if only.is_some_and(|wanted| !wanted.contains(lit.value.as_str())) {
                    continue;
                }
                let flags = overrides.entry(lit.value.as_str()).or_insert((true, true));
                let (usable, reviewed) =
                    assess_at(&lit.relfile, &lit.path, Some(lit.start), &lit.value);
                *flags = (flags.0 && usable, flags.1 && reviewed);
            }
            location_flags.extend(overrides);
        } else {
            let assess_at_ref = &assess_at;
            let loc_chunk = ex.locations.len().div_ceil(workers).max(1);
            let lit_chunk = ex.script_lits.len().div_ceil(workers).max(1);
            let parts: Vec<HashMap<&'a str, (bool, bool)>> = std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for chunk in ex.locations.chunks(loc_chunk) {
                    handles.push(scope.spawn(move || {
                        let mut local = HashMap::new();
                        for (file, path, source) in chunk {
                            if only.is_some_and(|wanted| !wanted.contains(source.as_str())) {
                                continue;
                            }
                            let flags = local.entry(source.as_str()).or_insert((true, true));
                            let (usable, reviewed) = assess_at_ref(file, path, None, source);
                            *flags = (flags.0 && usable, flags.1 && reviewed);
                        }
                        local
                    }));
                }
                for chunk in ex.script_lits.chunks(lit_chunk) {
                    handles.push(scope.spawn(move || {
                        let mut local = HashMap::new();
                        for lit in chunk {
                            if only.is_some_and(|wanted| !wanted.contains(lit.value.as_str())) {
                                continue;
                            }
                            let flags = local.entry(lit.value.as_str()).or_insert((true, true));
                            let (usable, reviewed) =
                                assess_at_ref(&lit.relfile, &lit.path, Some(lit.start), &lit.value);
                            *flags = (flags.0 && usable, flags.1 && reviewed);
                        }
                        local
                    }));
                }
                handles
                    .into_iter()
                    .map(|h| h.join().expect("assess_locations overrides worker"))
                    .collect()
            });
            let mut overrides: HashMap<&'a str, (bool, bool)> = HashMap::new();
            for part in parts {
                for (source, (usable, reviewed)) in part {
                    let flags = overrides.entry(source).or_insert((true, true));
                    *flags = (flags.0 && usable, flags.1 && reviewed);
                }
            }
            location_flags.extend(overrides);
        }
    }
    location_flags
}

pub(super) fn is_echo(source: &str, answer: &str) -> bool {
    source == answer && crate::rpgmaker::has_letter(&crate::codes::display_text(source))
}
