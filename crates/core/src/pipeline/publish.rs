//! Apply checked answers and publish them to the app's delivery surfaces.

use super::plan::{SceneBatch, Scope};
use super::verify::VerifiedBatch;
use super::{assess, editor_outcomes, CheckedAnswer};
use crate::activity::{
    self, ActivityKind, GameRef, Location, Problem, RejectedLine, Severity, Translation,
    TranslationResult,
};
use crate::cache::{Entry, Override, Pass, Provenance, SceneEdit, TranslationCache};
use crate::config::Settings;
use crate::detect::Game;
use crate::engine::mvmz::{loadtime, textfit};
use crate::engine::scan_cfg;
use crate::extract::{self, Extraction};
use crate::flow::{target_language, SOURCE_NOT_DETECTED};
use crate::llm::ServiceRefusal;
use crate::workdir;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

fn activity_locations<'a>(ex: &'a Extraction<'_>) -> HashMap<&'a str, Vec<Location>> {
    let location = |file: &str, path: String, script_offset| Location {
        file: file.into(),
        path,
        script_offset,
    };
    let mut locations: HashMap<&str, Vec<Location>> = HashMap::new();
    for (file, path, text) in &ex.locations {
        locations.entry(text).or_default().push(location(
            file,
            extract::format_location(path, None),
            None,
        ));
    }
    for literal in &ex.script_lits {
        locations.entry(&literal.value).or_default().push(location(
            &literal.relfile,
            literal.location(),
            literal.command.is_none().then_some(literal.start),
        ));
    }
    locations
}

fn emit_translation(
    game: Option<&GameRef>,
    locations: &[Location],
    source: &str,
    translation: Option<&str>,
    result: TranslationResult,
) {
    for location in locations {
        activity::emit(game, || {
            ActivityKind::Translation(Translation {
                location: location.clone(),
                source: source.into(),
                translation: translation.map(str::to_owned),
                result: result.clone(),
            })
        });
    }
}

enum BatchLocation<'a> {
    Borrowed(&'a [Location]),
    Scene(Location),
}

impl BatchLocation<'_> {
    fn as_slice(&self) -> &[Location] {
        match self {
            Self::Scene(location) => std::slice::from_ref(location),
            Self::Borrowed(locations) => locations,
        }
    }
}

pub(super) struct Locations<'a> {
    locations: Option<HashMap<&'a str, Vec<Location>>>,
    runtime_location: Location,
    /// The game title when it is asked without an extracted location.
    title: Option<&'a str>,
    title_location: Location,
    lookahead: &'a BTreeSet<String>,
    lookahead_location: Location,
}

impl<'a> Locations<'a> {
    pub(super) fn new(
        activity: Option<&GameRef>,
        ex: &'a Extraction<'_>,
        title: Option<&'a str>,
        lookahead: &'a BTreeSet<String>,
    ) -> Self {
        let fallback = |path: &str| Location {
            file: String::new(),
            path: path.into(),
            script_offset: None,
        };
        Self {
            locations: activity.map(|_| activity_locations(ex)),
            runtime_location: fallback("On screen (runtime backstop)"),
            title,
            title_location: fallback("Game title"),
            lookahead,
            lookahead_location: fallback("Plugin text (lookahead backstop)"),
        }
    }

    fn location(&self, batch: &SceneBatch<'_>, idx: usize) -> Option<BatchLocation<'_>> {
        let locations = self.locations.as_ref()?;
        if batch.local[idx] {
            return Some(BatchLocation::Scene(
                batch.lines[idx].expect("scene line").location(),
            ));
        }
        let text = batch.texts[idx].as_str();
        Some(BatchLocation::Borrowed(locations.get(text).map_or_else(
            || match self.title {
                Some(title) if title == text => std::slice::from_ref(&self.title_location),
                _ if self.lookahead.contains(text) => {
                    std::slice::from_ref(&self.lookahead_location)
                }
                _ => std::slice::from_ref(&self.runtime_location),
            },
            Vec::as_slice,
        )))
    }

    pub(super) fn request_failed(&self, game: Option<&GameRef>, reason: &str) {
        if self.locations.is_some() {
            activity::problem(
                game,
                Severity::Error,
                reason,
                "leaving this batch for the next Translate",
            );
        }
    }

    pub(super) fn rejected(
        &self,
        game: Option<&GameRef>,
        batch: &SceneBatch<'_>,
        idx: usize,
        reason: &str,
        answer: Option<&str>,
    ) {
        if let Some(location) = self.location(batch, idx) {
            for location in location.as_slice() {
                activity::emit(game, || {
                    ActivityKind::Problem(Problem {
                        severity: Severity::Warning,
                        detail: reason.into(),
                        next: "re-asking the line alone".into(),
                        line: Some(RejectedLine {
                            source: batch.texts[idx].clone(),
                            answer: answer.map(str::to_owned),
                            location: location.clone(),
                        }),
                    })
                });
            }
        }
    }
}

/// What `Live::batch` already published during a translation run, so Auto fix's
/// final publish step only writes rows not yet sent to the game.
#[derive(Default)]
pub(crate) struct LivePublished {
    /// Sources published by `Live::batch`, mapped to the answer text published.
    pub sources: HashMap<String, String>,
    /// Serialized drawn rows published by `Live::batch`.
    pub rows: HashSet<String>,
    /// Whether any `Live::batch` call saw live updates paused.
    pub paused: bool,
}

impl LivePublished {
    pub(super) fn merge(&mut self, other: Self) {
        self.sources.extend(other.sources);
        self.rows.extend(other.rows);
        self.paused |= other.paused;
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Live<'a> {
    pub game: &'a Game,
    pub cfg: &'a Settings,
    pub copy: &'a Path,
    pub extraction: &'a Extraction<'a>,
}

impl Live<'_> {
    pub(crate) fn run(
        &self,
        cache: &TranslationCache,
        answered: &BTreeSet<&str>,
        rows: &[Value],
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<bool> {
        crate::engine::mvmz::translation_file::publish_live(
            self.game,
            self.cfg,
            self.copy,
            self.extraction,
            cache,
            answered,
            rows,
            log,
        )
    }

    pub(super) fn backstop(
        &self,
        cache: &TranslationCache,
        mut draws: BTreeSet<String>,
        lookahead: &[String],
        lookahead_set: &BTreeSet<String>,
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<()> {
        // A prior answer may already be cached. A game that starts before
        // injection still needs the draw rows while its original data is live.
        textfit::retain_backstop_sources(&mut draws, cache);
        // Plugin text answered by an earlier run is live from the start too.
        let rows = draws
            .iter()
            .chain(lookahead.iter().filter(|text| !draws.contains(*text)))
            .chain(
                self.extraction
                    .backstop_names
                    .iter()
                    .filter(|text| !draws.contains(*text) && !lookahead_set.contains(*text)),
            )
            .filter_map(|text| {
                let entry = cache.get_with_meta(text);
                entry
                    .filter(|_| assess(entry, text).0)
                    .map(|(answer, _)| (text, answer))
            })
            .flat_map(|(text, answer)| textfit::live_rows(text, answer))
            .collect::<Vec<_>>();
        // The translation file already holds the data answers of an
        // earlier run; only the drawn rows are new here.
        self.run(cache, &BTreeSet::new(), &rows, log)?;
        Ok(())
    }

    pub(super) fn batch(
        &self,
        cache: &TranslationCache,
        live_answers: &[(&str, String)],
        published: &mut LivePublished,
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<()> {
        // Flush merges concurrent cache updates. Only show answers that
        // survived that merge, keeping reviewed entries authoritative.
        let kept: Vec<_> = live_answers
            .iter()
            .filter(|(source, answer)| {
                cache
                    .get_with_meta(source)
                    .is_some_and(|(saved, _)| saved == answer)
            })
            .collect();
        if kept.is_empty() {
            return Ok(());
        }
        let live_rows: Vec<_> = kept
            .iter()
            .flat_map(|(source, answer)| textfit::live_rows(source, answer))
            .collect();
        let answered = kept.iter().map(|(source, _)| *source).collect();
        if self.run(cache, &answered, &live_rows, log)? {
            for (source, answer) in kept {
                published
                    .sources
                    .insert((*source).to_owned(), answer.clone());
            }
            for row in &live_rows {
                published.rows.insert(row.to_string());
            }
        } else {
            published.paused = true;
        }
        Ok(())
    }
}

pub(super) struct Batch<'a> {
    pub game: &'a Game,
    pub activity_game: Option<&'a GameRef>,
    pub locations: &'a Locations<'a>,
    pub location_flags: &'a HashMap<&'a str, (bool, bool)>,
    pub model: &'a str,
    pub started_at: &'a str,
    pub scope: Scope<'a>,
    pub live: bool,
    pub answered: Option<&'a super::Answered>,
}

pub(super) struct Flush<'a> {
    /// The run checkpoint requires a flush even if there are no live answers.
    pub checkpoint: bool,
    pub title: Option<&'a str>,
    pub scene_edits: &'a mut BTreeMap<String, SceneEdit>,
    pub publish_scene: bool,
}

#[derive(Default)]
pub(super) struct PublishedBatch<'a> {
    pub translated: usize,
    pub re_asked: usize,
    pub passthrough: usize,
    pub failed: Vec<String>,
    pub partial: Vec<String>,
    pub refused: Vec<String>,
    pub editor_outcomes: editor_outcomes::Run,
    pub title: Option<String>,
    pub live_answers: Vec<(&'a str, String)>,
    pub cache_updates: Vec<&'a str>,
    pub flushed_cache: bool,
}

impl Batch<'_> {
    pub(super) fn run<'a>(
        &self,
        scene_batch: &'a SceneBatch<'_>,
        result: VerifiedBatch,
        cache: &mut TranslationCache,
        flush: Flush<'_>,
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<PublishedBatch<'a>> {
        let Self {
            game,
            activity_game,
            locations,
            location_flags,
            model,
            started_at,
            scope,
            live,
            answered,
        } = *self;
        let mut published = PublishedBatch::default();
        let batch = &scene_batch.texts;
        for (idx, (answer, retried, spaces)) in result.answers.into_iter().enumerate() {
            let s = &batch[idx];
            let local = scene_batch.local[idx].then(|| scene_batch.lines[idx].expect("scene line"));
            if let Some(locations) = locations.location(scene_batch, idx) {
                let (translation, result) = match &answer {
                    CheckedAnswer::Translated(text) if text == s => (
                        Some(text.as_str()),
                        TranslationResult::KeptUnchanged {
                            reason: "no translatable letters".into(),
                        },
                    ),
                    CheckedAnswer::Translated(text) if retried => {
                        (Some(text.as_str()), TranslationResult::FixedOnRetry)
                    }
                    CheckedAnswer::Translated(text) => {
                        (Some(text.as_str()), TranslationResult::Accepted)
                    }
                    CheckedAnswer::Kept(text) => (
                        Some(text.as_str()),
                        TranslationResult::KeptUnchanged {
                            reason: "the model confirmed the original after a recheck".into(),
                        },
                    ),
                    CheckedAnswer::Partial(text) => {
                        (Some(text.as_str()), TranslationResult::Partial)
                    }
                    CheckedAnswer::Refused => (None, TranslationResult::Refused),
                    CheckedAnswer::Stopped => continue,
                    CheckedAnswer::Failed(reason) => (
                        None,
                        TranslationResult::Failed {
                            reason: reason.clone(),
                        },
                    ),
                };
                emit_translation(activity_game, locations.as_slice(), s, translation, result);
            }
            published.editor_outcomes.record(
                s,
                &answer,
                retried,
                local.map(|line| (line.key.as_str(), started_at)),
            );
            published.re_asked += usize::from(retried);
            let mut provenance = Provenance::new(Pass::Fast, Some(model), false);
            provenance.escape_spaces = spaces;
            match answer {
                CheckedAnswer::Stopped => continue,
                CheckedAnswer::Translated(text) => {
                    if let Some(local) = local {
                        // A scene-specific replacement must not change other
                        // occurrences or other games' shared translations.
                        provenance.pass = Pass::Improved;
                        provenance.time = Some(started_at.to_owned());
                        flush.scene_edits.insert(
                            local.key.clone(),
                            SceneEdit {
                                expected: cache.location_entry(&local.key, s),
                                value: Override {
                                    source: crate::rpgmaker::text_key(s),
                                    entry: Entry::new(&text, provenance),
                                },
                            },
                        );
                        continue;
                    }
                    let mut meta = Map::from_iter([
                        ("model".into(), json!(model)),
                        ("batch_checked".into(), Value::Bool(true)),
                    ]);
                    if spaces > 0 {
                        meta.insert("escape_spaces".into(), json!(spaces));
                    }
                    cache.put_with_meta(s, &text, meta);
                    published.cache_updates.push(s.as_str());
                    published.translated += 1;
                    if !retried && text == *s {
                        published.passthrough += 1;
                    }
                    if live && text != *s {
                        published.live_answers.push((s.as_str(), text));
                    }
                }
                CheckedAnswer::Kept(text) => {
                    if local.is_some() {
                        published.failed.push(s.clone());
                        continue;
                    }
                    // Auto fix never swaps a partial best attempt for
                    // the untranslated original.
                    let finishing_partial = scope.live() && cache.get_with_meta(s).is_some();
                    if !finishing_partial
                        && !cache.get_with_meta(s).is_some_and(|(old, _)| {
                            old != s && location_flags.get(s.as_str()).is_some_and(|flags| flags.0)
                        })
                    {
                        provenance.kept = true;
                        cache.put_entry(s, Entry::new(&text, provenance));
                        published.cache_updates.push(s.as_str());
                    }
                    published.passthrough += 1;
                    published.translated += 1;
                }
                CheckedAnswer::Partial(text) => {
                    // Auto fix applies only answers that pass every
                    // check. A partial best attempt is left out.
                    if !scope.live()
                        && local.is_none()
                        && !cache
                            .get_with_meta(s)
                            .is_some_and(|entry| assess(Some(entry), s).0)
                    {
                        provenance.partial = true;
                        cache.put_entry(s, Entry::new(&text, provenance));
                        published.cache_updates.push(s.as_str());
                    }
                    published.partial.push(s.clone());
                    log(&format!(
                        "  PARTIAL (source-language text left): {:?}",
                        s.chars().take(110).collect::<String>()
                    ));
                }
                CheckedAnswer::Refused => {
                    published.refused.push(s.clone());
                    log(&format!(
                        "  REFUSED ({ServiceRefusal}, retry pending): {:?}",
                        s.chars().take(120).collect::<String>()
                    ));
                }
                CheckedAnswer::Failed(reason) => {
                    published.failed.push(s.clone());
                    log(&format!(
                        "  FAILED ({reason}): {:?}",
                        s.chars().take(120).collect::<String>()
                    ));
                }
            }
        }
        if let Some(answered) = answered {
            answered(cache);
        }
        let flush_cache = flush.checkpoint || flush.title.is_some();
        published.flushed_cache = flush_cache;
        if flush_cache && flush.publish_scene && !flush.scene_edits.is_empty() {
            published.translated += checkpoint(game, cache, flush.scene_edits, log)?;
        } else {
            if flush_cache {
                cache.flush()?;
            }
            if flush.publish_scene && !flush.scene_edits.is_empty() {
                published.translated += publish_scene_edits(game, cache, flush.scene_edits, log)?;
            }
        }
        // Only an answer that passed the checks and survived the flush is shown.
        published.title = checked_title(cache, flush.title);
        Ok(published)
    }
}

pub(super) fn checked_title(cache: &TranslationCache, title: Option<&str>) -> Option<String> {
    let title = title?;
    let entry = cache.get_with_meta(title)?;
    (entry.0 != title && assess(Some(entry), title).0).then(|| entry.0.to_owned())
}

pub(super) fn publish_scene_edits(
    game: &Game,
    cache: &mut TranslationCache,
    pending: &mut BTreeMap<String, SceneEdit>,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<usize> {
    if pending.is_empty() {
        return Ok(0);
    }
    let expected = pending.len();
    let accepted = cache
        .publish_scene(&game.path, std::mem::take(pending))?
        .len();
    if accepted != expected {
        log("Some character lines changed while Translate was running. Reopen the editor to see the saved answers.");
    }
    Ok(accepted)
}

pub(super) fn checkpoint(
    game: &Game,
    cache: &mut TranslationCache,
    pending: &mut BTreeMap<String, SceneEdit>,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<usize> {
    cache.flush()?;
    publish_scene_edits(game, cache, pending, log)
}

#[cfg(test)]
static BG_DISK_CACHE_RELOADS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(super) fn bg_disk_cache_reloads() -> usize {
    BG_DISK_CACHE_RELOADS.load(std::sync::atomic::Ordering::SeqCst)
}

/// Overlay any higher-rank (reviewed/edited) entries written to `cache_path`
/// since `last_disk_rev` onto `pub_cache`, skipping the reload altogether when
/// the file revision is unchanged.
pub(super) fn sync_disk_higher_rank(
    pub_cache: &mut TranslationCache,
    cache_path: &Path,
    source_lang: &str,
    target_lang: &str,
    answers: &[(String, String)],
    last_disk_rev: &mut Option<crate::cache::FileRevision>,
) -> anyhow::Result<()> {
    let current_rev = crate::cache::file_revision(cache_path)?;
    let unchanged = match (&current_rev, last_disk_rev.as_ref()) {
        (None, None) => true,
        (Some(now), Some(prev)) => now.is_reliable() && now == prev,
        _ => false,
    };
    if unchanged {
        return Ok(());
    }
    #[cfg(test)]
    BG_DISK_CACHE_RELOADS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let disk = TranslationCache::at(cache_path.to_path_buf(), source_lang, target_lang)?;
    for (source, _) in answers {
        if let Some((disk_text, disk_meta)) = disk.get_with_meta(source) {
            if crate::cache::outranks_fast(disk_meta) {
                pub_cache.put_with_meta(source, disk_text, disk_meta.clone());
            }
        }
    }
    *last_disk_rev = current_rev;
    Ok(())
}

/// What an inject did.
pub struct InjectReport {
    pub workdir: PathBuf,
    pub applied: usize,
    /// Literal rewrites inside Script commands, counted apart from `applied`
    /// because they are not whole data values (`workdir::apply_script_lits`).
    pub applied_script: usize,
    pub files: usize,
    pub untranslated: usize,
    pub seconds: f64,
    /// One line for the game page, such as the translation file being kept
    /// in the working copy because the game folder can't be written.
    pub notice: Option<String>,
}

pub fn inject_game_with_mode(
    g: &Game,
    cfg: &Settings,
    src: &str,
    tgt: &str,
    mode: workdir::CopyMode,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
) -> anyhow::Result<InjectReport> {
    inject_game_with_reuse(g, cfg, src, tgt, mode, None, None, log, ctl)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn inject_game_with_reuse(
    g: &Game,
    cfg: &Settings,
    src: &str,
    tgt: &str,
    mode: workdir::CopyMode,
    unity_shipped: Option<std::sync::Arc<crate::engine::unity::shipped::Snapshot>>,
    reuse: Option<&crate::pipeline::ReusableScan>,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
) -> anyhow::Result<InjectReport> {
    let _snapshot = crate::engine::snapshot::enter_for_game(g);
    let t0 = std::time::Instant::now();
    let owned_assets;
    let owned_ex;
    let ex: &crate::extract::Extraction<'_> = match reuse {
        Some(reused) => &reused.extraction,
        None => {
            ctl.stage("scanning");
            let scfg = match &unity_shipped {
                Some(snapshot) if g.engine == crate::engine::EngineKind::Unity => {
                    Box::new(crate::engine::unity::Scan::from_snapshot(
                        g,
                        cfg,
                        std::sync::Arc::clone(snapshot),
                    )?) as Box<dyn crate::engine::ScanCfg>
                }
                _ => scan_cfg(cfg, g)?,
            };
            owned_assets = g.assets();
            owned_ex = (super::scan::Scan { game: g, ctl })
                .read(scfg.as_ref(), owned_assets.as_ref())
                .inspect_err(|error| {
                    crate::activity::game_problem(g, error, "ending injection before copying")
                })?;
            &owned_ex
        }
    };
    anyhow::ensure!(
        !src.is_empty() || ex.unique.is_empty(),
        "{SOURCE_NOT_DETECTED}"
    );
    let cache = (!src.is_empty())
        .then(|| TranslationCache::for_game(&g.path, src, tgt))
        .transpose()?;
    // A first inject of a big game spends most of its time here, inside a
    // recursive copy that cannot report anything, so the stage name is the only
    // honest thing the bar has to show.
    ctl.stage("copying the game");
    let wd = workdir::prepare_with_mode(g, tgt, &target_language(cfg), mode, log)?;
    let runtime = crate::engine::runtime_for(g);
    if let Some(runtime) = runtime {
        runtime.verify_inject_paths(g, &wd)?;
    }
    ctl.stage("writing data");
    // The step count is the list `apply` walks: every file holding a translatable
    // value, plus the files whose only content is Script-command literals. It is
    // counted here rather than returned from `apply` so the bar can be drawn at
    // 0% before the first file is opened.
    let total = {
        use std::collections::BTreeSet;
        let mut files: BTreeSet<&str> = ex.locations.iter().map(|(f, _, _)| f.as_str()).collect();
        files.extend(ex.script_lits.iter().map(|l| l.relfile.as_str()));
        files.extend(
            ex.name_box_locations
                .iter()
                .map(|(file, _, _)| file.as_str()),
        );
        files.len()
    };
    let mut done = 0usize;
    loadtime::TranslationMode::explicit(cfg)?;
    let game_mode = crate::game_mode::mode(cfg, g);
    let load_time = game_mode.uses_file();
    let mut visited = std::collections::BTreeSet::new();
    let ((changed, applied_script), captured) = if let Some(cache) = &cache {
        let log = &mut *log;
        let mut run = || {
            workdir::apply_with_progress(
                g,
                ex,
                cache,
                &wd,
                src,
                tgt,
                log,
                Some(&mut |relfile: &str, _written: usize| {
                    visited.insert(relfile.to_owned());
                    done += 1;
                    ctl.set_progress(done, total);
                }),
            )
        };
        if load_time {
            crate::engine::mvmz::data::capture_data_files(run)
        } else if g.engine.caps().load_time {
            // Copy mode writes the files and captures the translated values in
            // the same pass so the shareable translation file needs no second
            // apply_with_progress walk.
            crate::engine::mvmz::data::capture_and_write_data_files(run)
        } else {
            run().map(|applied| (applied, Default::default()))
        }
        .inspect_err(|error| crate::activity::game_problem(g, error, "stopping injection"))?
    } else {
        Default::default()
    };
    if load_time {
        crate::game_mode::forget_written(&wd)?;
    } else if g.engine.caps().load_time {
        crate::game_mode::record_written(g, &wd, &visited)?;
    }
    if load_time {
        let restored = loadtime::restore_data_files(g, &wd)?;
        if restored > 0 {
            log(&format!(
                "  load-time: restored {restored} data file(s) in the copy to the original"
            ));
        }
    }
    // Overflow control follows the game plugins so its wrappers install
    // after theirs.
    ctl.stage("overflow control");
    let mut notice = None;
    if let Some(runtime) = runtime {
        let reused_lookahead = reuse.and_then(|r| {
            (r.lookahead_pair
                .as_ref()
                .map(|(s, t)| (s.as_str(), t.as_str()))
                == Some((src, tgt)))
            .then_some(&r.lookahead)
        });
        let note = runtime.install_text_fit(
            g,
            &wd,
            cfg,
            tgt,
            Some(crate::engine::TextFitInput {
                cache: cache.as_ref(),
                extraction: ex,
                lookahead: reused_lookahead,
            }),
        )?;
        log(&format!("  {note}"));
        runtime.install_boot_guard(g, &wd)?;
        if !load_time {
            runtime.uninstall_translation(g, &wd)?;
        }
        let install_mode = load_time.then_some(game_mode);
        if let Some(cache) = &cache {
            if load_time || g.engine.caps().load_time {
                let translation = crate::engine::RuntimeTranslation {
                    extraction: ex,
                    cache,
                    captured: &captured,
                };
                notice = runtime.write_translation(g, &wd, translation, install_mode, log)?;
            }
        }
    } else if let Some(note) = crate::engine::data_for(g).inject_wrap_note(g) {
        log(&format!("  {note}"));
    }
    if g.engine == crate::engine::EngineKind::Unity && !ex.unique.is_empty() {
        ctl.stage("Writing Unity translations");
        match &unity_shipped {
            Some(snapshot) => {
                crate::engine::unity::shipped::with_in_memory_snapshot(&g.path, snapshot, || {
                    crate::engine::unity::session::publish(g, &wd, cfg, src, tgt, log)
                })?
            }
            None => crate::engine::unity::session::publish(g, &wd, cfg, src, tgt, log)?,
        }
    }
    let applied: usize = changed.values().sum();
    let location_flags = cache
        .as_ref()
        .map(|cache| crate::pipeline::assess_game_locations(g, cache, ex))
        .transpose()?
        .unwrap_or_default();
    let names = cache
        .as_ref()
        .map(|cache| crate::characters::name_box_translations(g, cache, ex))
        .transpose()?
        .unwrap_or_default();
    let untranslated = ex
        .unique
        .iter()
        .filter(|s| {
            !names.contains_key(s.as_str())
                && location_flags.get(s.as_str()).map_or_else(
                    || cache.as_ref().and_then(|c| c.get_with_meta(s)).is_none(),
                    |flags| !flags.0,
                )
        })
        .count();
    // Only an inject that actually wrote something has earned the game a line in
    // the pair's game list: the list is the library's answer to "does this game
    // have translated content?", and a copy of a game whose cache was empty has
    // none.
    if applied + applied_script > 0 {
        crate::pipeline::note_game(src, tgt, g, log);
    }
    crate::game_store::resume_live(&wd);
    Ok(InjectReport {
        workdir: wd,
        applied,
        applied_script,
        files: changed.len(),
        untranslated,
        seconds: t0.elapsed().as_secs_f64(),
        notice,
    })
}

#[cfg(test)]
mod tests {
    use super::super::Ctl;
    use super::*;
    use crate::runtime::tests::TestHome;
    use std::collections::HashSet;

    #[test]
    fn reloading_identical_pending_answer_does_not_delete_it_at_checkpoint() {
        let home = TestHome::new();
        let path = home.path().join("cache.json");
        let mut cache = TranslationCache::at(path.clone(), "Japanese", "English").unwrap();
        cache.put("source", "saved answer");
        cache.flush().unwrap();

        let (answer, meta) = cache.get_with_meta("source").unwrap();
        let (answer, meta) = (answer.to_owned(), meta.clone());
        cache.put_with_meta("source", &answer, meta);
        cache.reload_base(home.path()).unwrap();
        cache.flush().unwrap();

        let saved = TranslationCache::at(path, "Japanese", "English").unwrap();
        assert_eq!(saved.get("source"), Some("saved answer"));
    }

    #[test]
    fn a_failed_main_cache_write_holds_back_scene_edits() {
        let home = TestHome::new();
        let game = Game {
            path: home.path().to_path_buf(),
            engine: crate::engine::EngineKind::Mz,
            exe: None,
            title: String::new(),
            js_base: "js".into(),
            data_base: "data".into(),
        };
        let cache_path = home.path().join("cache.json");
        let mut cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
        cache.put("source", "shared");
        let mut pending = BTreeMap::from([(
            "scene".to_owned(),
            SceneEdit {
                expected: None,
                value: Override {
                    source: crate::rpgmaker::text_key("source"),
                    entry: Entry::new(
                        "scene-specific",
                        Provenance::new(Pass::Improved, None, false),
                    ),
                },
            },
        )]);
        std::fs::create_dir(&cache_path).unwrap();
        assert!(checkpoint(&game, &mut cache, &mut pending, &mut |_| {}).is_err());
        assert_eq!(pending.len(), 1);
        assert!(cache.location_entry("scene", "source").is_none());

        std::fs::remove_dir(&cache_path).unwrap();
        assert_eq!(
            checkpoint(&game, &mut cache, &mut pending, &mut |_| {}).unwrap(),
            1
        );
        let saved = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
        assert_eq!(saved.get("source"), Some("shared"));
        assert_eq!(
            cache.location_entry("scene", "source").unwrap().t,
            "scene-specific"
        );
    }

    #[test]
    fn a_live_batch_publishes_checked_answers_and_advances_progress() {
        let home = TestHome::new();
        let game = Game {
            path: home.path().to_path_buf(),
            engine: crate::engine::EngineKind::Mz,
            exe: None,
            title: String::new(),
            js_base: "js".into(),
            data_base: "data".into(),
        };
        let mut cache =
            TranslationCache::at(home.path().join("cache.json"), "Japanese", "English").unwrap();
        let ctl = Ctl::default();
        let assets = game.assets();
        let ex = Extraction::new(assets.as_ref());
        let lookahead = BTreeSet::new();
        let locations = Locations::new(None, &ex, None, &lookahead);
        let accepted = "扉を開けた。";
        let rejected = "鍵を探してください。";
        let stopped = "ここで待ってください。";
        let batch = SceneBatch::unlocated(
            vec![accepted.into(), rejected.into(), stopped.into()],
            None,
            false,
        );
        let checked = VerifiedBatch {
            answers: vec![
                (
                    CheckedAnswer::Translated("The door opened.".into()),
                    false,
                    0,
                ),
                (CheckedAnswer::Partial("Find the 鍵.".into()), true, 0),
                (CheckedAnswer::Stopped, false, 0),
            ],
            first_reply_code_lines: 0,
            first_reply_code_ok: 0,
            shift: Default::default(),
        };
        let published = Batch {
            game: &game,
            activity_game: None,
            locations: &locations,
            location_flags: &HashMap::new(),
            model: "fixture",
            started_at: "",
            scope: Scope::Live(&HashSet::new()),
            live: false,
            answered: None,
        }
        .run(
            &batch,
            checked,
            &mut cache,
            Flush {
                checkpoint: true,
                title: None,
                scene_edits: &mut BTreeMap::new(),
                publish_scene: true,
            },
            &mut |_| {},
        )
        .unwrap();

        let saved = TranslationCache::at(cache.path.clone(), "Japanese", "English").unwrap();
        assert_eq!(saved.get(accepted), Some("The door opened."));
        assert_eq!(saved.get(rejected), None);
        assert_eq!(saved.get(stopped), None);
        assert!(published.failed.is_empty());
        assert_eq!(published.partial, [rejected]);
        ctl.batch_published(
            batch.texts.len(),
            1,
            published.translated,
            published.failed.len(),
        );
        let progress = ctl.snapshot();
        assert_eq!(
            (progress.done, progress.processed, progress.translated),
            (1, 3, 1)
        );
    }

    #[test]
    fn publishing_scene_edits_does_not_rewrite_shared_cache() {
        let home = TestHome::new();
        let game = Game {
            path: home.path().to_path_buf(),
            engine: crate::engine::EngineKind::Mz,
            exe: None,
            title: String::new(),
            js_base: "js".into(),
            data_base: "data".into(),
        };
        let cache_path = home.path().join("cache.json");
        let mut cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
        let assets = game.assets();
        let ex = Extraction::new(assets.as_ref());
        let lookahead = BTreeSet::new();
        let locations = Locations::new(None, &ex, None, &lookahead);
        let shared_line = "扉を開けた。";
        let batch = SceneBatch::unlocated(vec![shared_line.into()], None, false);
        let checked = VerifiedBatch {
            answers: vec![(
                CheckedAnswer::Translated("The door opened.".into()),
                false,
                0,
            )],
            first_reply_code_lines: 0,
            first_reply_code_ok: 0,
            shift: Default::default(),
        };
        let mut pending = BTreeMap::from([(
            "scene-loc".to_owned(),
            SceneEdit {
                expected: None,
                value: Override {
                    source: crate::rpgmaker::text_key("別の行。"),
                    entry: Entry::new(
                        "Another line.",
                        Provenance::new(Pass::Improved, None, false),
                    ),
                },
            },
        )]);
        let published = Batch {
            game: &game,
            activity_game: None,
            locations: &locations,
            location_flags: &HashMap::new(),
            model: "fixture",
            started_at: "",
            scope: Scope::Translate {
                again: false,
                limit: None,
            },
            live: false,
            answered: None,
        }
        .run(
            &batch,
            checked,
            &mut cache,
            Flush {
                checkpoint: false,
                title: None,
                scene_edits: &mut pending,
                publish_scene: true,
            },
            &mut |_| {},
        )
        .unwrap();

        assert!(pending.is_empty(), "scene edit should be published");
        assert_eq!(published.translated, 2);
        assert_eq!(
            crate::cache::body_write_count(&cache_path),
            0,
            "publishing scene edits alone must not rewrite the shared cache"
        );
        assert_eq!(
            cache.location_entry("scene-loc", "別の行。").unwrap().t,
            "Another line."
        );
        assert_eq!(cache.get(shared_line), Some("The door opened."));
    }
}
