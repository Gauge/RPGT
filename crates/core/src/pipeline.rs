//! Translation run orchestration: scan, plan, request, verify, publish.
//!
//! The rules that matter here, and why:
//! * Every string that ends up in `pending` produces a result: a real
//!   translation, an explicitly marked partial, or a named failure. Nothing is
//!   dropped silently.
//! * A cached answer is reused only when it is *usable*; a cached answer that
//!   still holds source-language letters is a half-done job, so it is retried
//!   and the cache overwrites it when the better answer arrives.
//! * Batches stay within scene boundaries. Speakers and pronouns are metadata
//!   and never become part of the strings written to the game.

mod assess;
mod ctl;
mod dispatch;
mod dispatch_bg;
pub mod editor_outcomes;
mod guests;
pub(crate) mod plan;
mod progress;
pub(crate) mod publish;
mod request;
mod run;
pub(crate) mod scan;
pub mod scan_memo;
pub(crate) mod scene;
mod summary;
mod verify;

pub use guests::Guests;
pub(crate) use guests::{Guest, TurnWait};
#[cfg(test)]
use plan::dependencies_ready;
pub use plan::{adjacency_context, file_positions, group_pending, make_batches};
use plan::{BatchDependencies, SceneBatch};
pub(crate) use progress::Rank as SectionRank;
pub use progress::{
    section_map, sections_from_extraction, CurrentWork, Section, SectionProgress, Sections,
};
use request::BatchPrompt;
pub(crate) use scan::{session_lookahead, session_scan};
use verify::ShiftCounts;
pub(crate) use verify::{assess, assess_game_locations, assess_locations, assess_locations_for};
pub use verify::{check_batch_answer, CheckedAnswer, NO_FOREIGN_NOTE};

pub(crate) use ctl::{Answered, Switch};
pub use ctl::{Ctl, LiveBatch, LiveProgress, ProgressInner, Snapshot};
pub(crate) use summary::ReusableScan;
pub use summary::{Stats, TranslationSummary};

use crate::activity::{self, GameRef, Severity};
use crate::cache::TranslationCache;
use crate::codes::{codes_ok, mask_codes};
use crate::config::Settings;
use crate::detect::Game;
use crate::engine::{scan_cfg, EngineKind, ScanCfg};
use crate::llm::{self, Llm};
use crate::runtime::{self, ManagedModel, PromptProfile};
use crate::telemetry::log_pipeline_event;
use serde_json::json;
use std::collections::HashSet;

/// The progress line while Translate asks the lookahead pass's plugin
/// text: "Preparing plugin text 340 / 1,200".
pub const LOOKAHEAD_STAGE: &str = "Preparing plugin text";

// ---------------------------------------------------------------------------
// Preflight: go / no-go before spending an hour on an endpoint
// ---------------------------------------------------------------------------

/// The language and samples of the model check before Translate: English,
/// unless the model's profile translates only from other languages into
/// `target` (a pair-specific model is checked in its own direction).
fn preflight_samples(llm: &Llm, target: &str) -> (String, [&'static str; 2]) {
    let english = || {
        let samples = runtime::preflight_samples("english").expect("English preflight samples");
        ("English".to_owned(), samples)
    };
    if llm.supports_pair("english", target) {
        return english();
    }
    runtime::TESTED_LANGUAGES
        .iter()
        .filter(|source| llm.supports_pair(source, target))
        .find_map(|source| {
            runtime::preflight_samples(source)
                .map(|samples| (llm::detect_display_name(source), samples))
        })
        .unwrap_or_else(english)
}

pub(crate) fn profile_preflight(llm: &Llm, target: &str) -> (bool, Vec<String>) {
    let (source, samples) = preflight_samples(llm, target);
    let source = source.as_str();
    let masked: Vec<_> = samples.iter().map(|sample| mask_codes(sample).0).collect();
    let (max_n, max_chars) = llm.batch_limits();
    let checked = (|| {
        let mut answers = Vec::new();
        for batch in make_batches(&masked, max_n, max_chars) {
            llm::note_next_call("preflight");
            answers.extend(llm.translate_batch(&batch, source, target, None, &[], &[], 0)?);
        }
        anyhow::ensure!(
            answers.len() == samples.len(),
            "wrong number of preflight translations"
        );
        anyhow::ensure!(
            !answers
                .iter()
                .any(|answer| crate::codes::is_request_wrapper(answer)),
            "model echoed the translation request wrapper"
        );
        anyhow::ensure!(
            samples
                .iter()
                .zip(&answers)
                .all(|(source, answer)| codes_ok(source, answer)),
            "control codes not preserved in preflight output"
        );
        Ok::<(), anyhow::Error>(())
    })();
    match checked {
        Ok(()) => (true, vec!["translation check: OK".into()]),
        Err(error) => (false, vec![format!("mini-translation failed: {error}")]),
    }
}

/// Probe the selected endpoint and try a short translation.
pub fn preflight(cfg: &Settings, log: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
    Llm::endpoint_preflight(cfg, log)
}

fn report_preflight(
    game: &Game,
    (ok, report): (bool, Vec<String>),
    seconds: f64,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<()> {
    for line in &report {
        log(&format!("  preflight: {line}"));
    }
    if !ok {
        let why = report.last().cloned().unwrap_or_else(|| "unknown".into());
        log_pipeline_event(
            "preflight",
            Some(&game.path.display().to_string()),
            Some(&game.title),
            Some(EngineKind::as_str(game.engine)),
            Some(json!({"report": report})),
            Some(seconds),
            false,
            Some(&why),
        );
        anyhow::bail!("Preflight failed - not starting translation: {why}");
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Glossary: proper names from the game's own database
// ---------------------------------------------------------------------------

/// Canonical proper-name terms for this game (actors, classes, enemies,
/// skills, items, weapons, armors). Consistent renderings of these are what
/// makes thousands of separately translated lines read as one game.
pub fn extract_glossary(g: &Game) -> Vec<String> {
    crate::engine::data_for(g).glossary(g)
}

// ---------------------------------------------------------------------------
// The pipeline
// ---------------------------------------------------------------------------

pub fn folder_name(g: &Game) -> String {
    g.path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| g.path.display().to_string())
}

/// Note that this language pair now covers `g`, without letting the bookkeeping
/// fail the job it describes: the list answers "does this game have translated
/// content?", and a lost line in it is worth far less than a run whose answers
/// are already on disk.
pub fn note_game(src: &str, tgt: &str, g: &Game, log: &mut dyn FnMut(&str)) {
    let _ = note_game_checked(src, tgt, g, log);
}

fn note_game_checked(src: &str, tgt: &str, g: &Game, log: &mut dyn FnMut(&str)) -> bool {
    match crate::cache::note_game(src, tgt, &g.path) {
        Ok(()) => true,
        Err(e) => {
            log(&format!(
                "  (could not record this game in the pair's game list: {e})"
            ));
            false
        }
    }
}

/// Translate was pressed on `g` for this pair: the game belongs
/// under Translated from now on, even if the run stops before its first
/// answer. The mark lives in the pair's game list, so Clear translations
/// removes it with the cache. The start time only orders the list.
pub fn mark_started(src: &str, tgt: &str, g: &Game, log: &mut dyn FnMut(&str)) {
    note_game(src, tgt, g, log);
    let summaries = crate::library::scan_summary::directory();
    if let Err(e) = crate::library::scan_summary::note_started(&summaries, &g.path) {
        log(&format!(
            "  (could not record when this game was started: {e:#})"
        ));
    }
}

pub fn translate_game(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    limit: Option<usize>,
    again: bool,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<Stats> {
    translate_game_ctl(g, cfg, scancfg, limit, again, log, &Ctl::silent())
}

/// Translate the game, or re-translate it.
///
/// `again` selects the strings that already have a usable answer instead of
/// the ones that have none (see [`plan::select_pending`]); everything after the
/// selection is the same run, including the flush on cancel.
pub fn translate_game_ctl(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    limit: Option<usize>,
    again: bool,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
) -> anyhow::Result<Stats> {
    translate_game_with(
        g,
        cfg,
        scancfg,
        plan::Scope::Translate { again, limit },
        log,
        ctl,
        None,
        None,
    )
}

/// Use the managed translation pipeline and recovery ladder against a
/// benchmark's verified local server.
pub struct LabExecution {
    pub slots: usize,
    pub fixed_seed: Option<u32>,
    /// On-screen lines with the window class and scene that drew them, sent
    /// with their place the way Auto fix sends them.
    pub on_screen: Vec<(String, String, Option<String>)>,
    /// Screening a model whose preflight verdict is recorded separately.
    pub skip_preflight: bool,
}

/// A managed replay's outcome and every scene batch it sent, in order.
pub struct LabOutcome {
    pub stats: Stats,
    pub batches: Vec<crate::llm::LabBatch>,
}

pub fn translate_game_with_lab_profile(
    g: &Game,
    cfg: &mut Settings,
    endpoint: Option<&str>,
    model: &str,
    profile: &'static PromptProfile,
    execution: &LabExecution,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<LabOutcome> {
    anyhow::ensure!(
        (1..=64).contains(&execution.slots),
        "invalid lab slot count"
    );
    anyhow::ensure!(
        execution.fixed_seed.is_none() || execution.slots == 1,
        "fixed managed replays require one slot"
    );
    let scancfg = scan_cfg(cfg, g)?;
    let batches = crate::llm::LabBatchLog::default();
    let session = crate::runtime::ManagedSession::default();
    let mut connect = |cfg: &Settings, log: &mut dyn FnMut(&str)| {
        let mut llm = if let Some(endpoint) = endpoint {
            Llm::with_prompt_profile(cfg, endpoint, model, profile, log)?
        } else {
            let entry = crate::runtime::catalogue_model(model)?;
            anyhow::ensure!(
                entry.prompt_profile == profile.id
                    && profile.layout.server == crate::runtime::RequestServer::Ctranslate2
                    && execution.slots == 1,
                "CTranslate2 replay requires the catalogue profile and one request slot"
            );
            let model = session.ensure(
                &crate::config::app_dir(),
                model,
                &crate::runtime::Hardware::default(),
                true,
                |_| std::ops::ControlFlow::Continue(()),
            )?;
            connect_managed(cfg, &model, log)?
        };
        llm.set_lab_dispatch(execution.slots, execution.fixed_seed);
        llm.set_lab_skip_preflight(execution.skip_preflight);
        llm.set_lab_batch_log(batches.clone());
        Ok(llm)
    };
    let ctl = Ctl::silent();
    ctl.set_shown(
        execution
            .on_screen
            .iter()
            .filter_map(|(text, whence, scene)| {
                crate::engine::mvmz::shown::Shown::of(whence, scene.as_deref(), None)
                    .map(|shown| (text.clone(), shown))
            })
            .collect(),
    );
    let stats = translate_game_managed_lazy(
        g,
        cfg,
        scancfg.as_ref(),
        None,
        false,
        log,
        &ctl,
        profile,
        &mut connect,
        None,
    )?;
    let batches = std::mem::take(
        &mut *batches
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    Ok(LabOutcome { stats, batches })
}

type ManagedConnect<'a> = dyn FnMut(&Settings, &mut dyn FnMut(&str)) -> anyhow::Result<Llm> + 'a;

pub(crate) fn connect_managed(
    cfg: &Settings,
    model: &ManagedModel,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<Llm> {
    let llm = Llm::new_managed(cfg, model, log)?;
    let (name, _, device) = model.activity_identity();
    log(&format!("Using {name} on {device}"));
    llm.emit_translator_identity(Some(model));
    Ok(llm)
}

pub(crate) type CharacterJudge<'a> =
    dyn FnMut(&mut dyn FnMut(&str)) -> anyhow::Result<Option<Llm>> + 'a;

struct ManagedTranslation<'a> {
    profile: &'static PromptProfile,
    connect: &'a mut ManagedConnect<'a>,
    judge: Option<&'a mut CharacterJudge<'a>>,
}

/// Defer loading weights until the scan actually needs a model.
#[allow(clippy::too_many_arguments)]
pub(crate) fn translate_game_managed_lazy<'a>(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    limit: Option<usize>,
    again: bool,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
    profile: &'static PromptProfile,
    connect: &'a mut ManagedConnect<'a>,
    judge: Option<&'a mut CharacterJudge<'a>>,
) -> anyhow::Result<Stats> {
    translate_game_with(
        g,
        cfg,
        scancfg,
        plan::Scope::Translate { again, limit },
        log,
        ctl,
        Some(ManagedTranslation {
            profile,
            connect,
            judge,
        }),
        None,
    )
}

/// Translate only `only`, through the same scan, checks and recovery ladder as
/// a normal run. Auto fix uses it with the selected model for the lines the
/// player saw untranslated. A line in `only` that has gained a usable answer
/// in the meantime is not asked again, so an existing translation is never
/// replaced here.
#[allow(clippy::too_many_arguments)]
pub(crate) fn translate_only<'a>(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    only: &HashSet<String>,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
    managed: Option<(&'static PromptProfile, &'a mut ManagedConnect<'a>)>,
    shared_cache: Option<&mut TranslationCache>,
) -> anyhow::Result<Stats> {
    translate_game_with(
        g,
        cfg,
        scancfg,
        plan::Scope::Live(only),
        log,
        ctl,
        managed.map(|(profile, connect)| ManagedTranslation {
            profile,
            connect,
            judge: None,
        }),
        shared_cache,
    )
}

#[allow(clippy::too_many_arguments)]
fn translate_game_with(
    g: &Game,
    cfg: &mut Settings,
    scancfg: &dyn ScanCfg,
    scope: plan::Scope<'_>,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
    managed: Option<ManagedTranslation<'_>>,
    shared_cache: Option<&mut TranslationCache>,
) -> anyhow::Result<Stats> {
    if let Some(guests) = ctl.guests.as_ref() {
        if let Ok(mut base) = ctl.progress.guest_base.lock() {
            *base = guests.completed();
        }
    }
    let game = activity::session().map(|_| GameRef::from(g));
    activity::for_game(game.as_ref(), || {
        let result = run::translate_game_inner(
            g,
            cfg,
            scancfg,
            scope,
            log,
            ctl,
            managed,
            shared_cache,
            game.as_ref(),
        );
        if let (Some(game), Err(err)) = (&game, &result) {
            activity::problem(
                Some(game),
                Severity::Error,
                &format!("{err:#}"),
                "ending the translation run",
            );
        }
        result
    })
}

#[cfg(test)]
use run::translate_game_inner;
#[cfg(test)]
use std::collections::{BTreeMap, HashMap};
#[cfg(test)]
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;
