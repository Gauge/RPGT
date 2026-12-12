//! Remove settled screen sightings at the two session close boundaries.

use super::{growth, plan, BatchResult, Collector, Item, Session};
use crate::detect::Game;
use crate::game_store::{pair_file, read_queue, update_queue, QUEUE_FILE};
use crate::pipeline::scan_memo::Scan;
use crate::rpgmaker::text_key;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(super) struct CoverageQueue {
    // Protect current work from the old-cache sweep, including aliases
    // and lines that will no longer be in the Auto fix queue at close.
    current: HashSet<String>,
    settled: BTreeSet<String>,
    monitor: Option<Arc<Mutex<BTreeSet<String>>>>,
    settled_families: HashSet<String>,
    number_variants: HashMap<String, Vec<String>>,
    checked_stale: bool,
}

impl CoverageQueue {
    pub(super) fn attach(&mut self, collector: &Collector) {
        self.monitor = collector.queue_settlements();
        self.checked_stale = false;
    }

    pub(super) fn note(&mut self, item: &Item) {
        if !self.checked_stale {
            self.current.insert(item.text.clone());
            self.current.extend(item.source.iter().cloned());
        }
    }

    fn settle(&mut self, item: &Item, source: Option<&str>) {
        // Ledger keys hash the drawn argument or the extracted source
        // verbatim. One sighting can have a key from either route.
        self.settled.insert(text_key(&item.text));
        self.settled.extend(source.map(text_key));
        if let Some(family) = item
            .runtime_only
            .then(|| growth::number_family(&item.text))
            .flatten()
        {
            self.settled
                .extend(self.number_variants.remove(&family).into_iter().flatten());
            self.settled_families.insert(family);
        }
    }

    pub(super) fn skip_number_variant(&mut self, family: &str, text: &str) {
        if self.settled_families.contains(family) {
            self.settled.insert(text_key(text));
        } else {
            // A variant still needs its family's answer if the round fails
            // or the session stops before it runs.
            self.number_variants
                .entry(family.to_owned())
                .or_default()
                .push(text_key(text));
        }
    }

    pub(super) fn finish_batch(&mut self, items: &[Item], result: &BatchResult) {
        if !self.checked_stale {
            self.current
                .extend(result.resolved_sources.values().cloned());
        }
        let done: HashSet<_> = result.fixed.iter().chain(&result.not_needed).collect();
        for item in items {
            if done.contains(&item.text) {
                let source = result
                    .resolved_sources
                    .get(&item.text)
                    .or(item.source.as_ref())
                    .map(String::as_str);
                self.settle(item, source);
            }
        }
    }
}

impl Session {
    pub(super) fn flush_coverage_queue(&mut self, log: &mut dyn FnMut(&str)) {
        if let Err(error) = self.prune_coverage_queue() {
            let detail = format!("Auto fix: could not save the screen queue: {error:#}");
            log(&detail);
            crate::activity::problem(
                None,
                crate::activity::Severity::Warning,
                &detail,
                "The screen queue stays in RPGT's data folder for the next run.",
            );
        }
    }

    fn prune_coverage_queue(&mut self) -> anyhow::Result<()> {
        let scan = if std::mem::replace(&mut self.coverage_queue.checked_stale, true) {
            None
        } else {
            self.scan.current()
        };
        let coverage = &mut self.coverage_queue;
        if scan.is_none() && coverage.settled.is_empty() {
            coverage.current.clear();
            return Ok(());
        }

        let pair = (&*self.source, &*self.target);
        let path = pair_file(&self.game, pair.0, pair.1, QUEUE_FILE)?;
        if let Some((scan, game)) = scan.as_deref().zip(self.detected.as_ref()) {
            coverage.settled.extend(stale_answered_keys(
                &path,
                game,
                scan,
                pair,
                &coverage.current,
            )?);
        }
        coverage.current.clear();
        if coverage.settled.is_empty() {
            return Ok(());
        }
        if let Some(monitor) = &coverage.monitor {
            monitor
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .extend(coverage.settled.iter().cloned());
        }
        update_queue(&path, |pending| {
            pending.retain(|key| !coverage.settled.contains(key))
        })?;
        coverage.settled.clear();
        Ok(())
    }
}

fn stale_answered_keys(
    path: &Path,
    game: &Game,
    scan: &Scan,
    pair: (&str, &str),
    current: &HashSet<String>,
) -> anyhow::Result<BTreeSet<String>> {
    let pending = read_queue(path)?;
    if pending.is_empty() {
        return Ok(BTreeSet::new());
    }
    let candidates: HashSet<_> = scan
        .ex
        .unique
        .iter()
        .filter(|text| !current.contains(*text) && pending.contains(&text_key(text)))
        .cloned()
        .collect();
    if candidates.is_empty() {
        return Ok(BTreeSet::new());
    }
    let cache = crate::cache::TranslationCache::for_game(&game.path, pair.0, pair.1)?;
    let locations = plan::locations_for(game, scan, &cache, pair, Some(&candidates));
    let characters = candidates
        .iter()
        .any(|text| scan.ex.name_box_names.contains(text))
        .then(|| scan.characters(game, pair))
        .transpose()?;
    // Translate's queue priority treats both usable and reviewed answers
    // as resolved. Use its source assessment for the extracted subset.
    Ok(candidates
        .iter()
        .filter(|text| {
            let (usable, reviewed) = crate::pipeline::plan::assess_source(
                &cache,
                &locations,
                text,
                scan.ex.backstop_names.contains(*text),
            );
            usable
                || reviewed
                || (scan.ex.name_box_names.contains(*text)
                    && characters
                        .as_ref()
                        .and_then(|index| index.explicit_name(text, &cache))
                        .is_some_and(crate::engine::mvmz::text_codes::is_name_box_label))
        })
        .map(|text| text_key(text))
        .collect())
}
