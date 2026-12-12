//! The work a worker thread does and the report it produces.
//!
//! These four functions are the whole tool. The CLI is a thin parser around
//! them and the GUI is a thin widget tree around them, which is the only way to
//! guarantee that "what the button does" and "what the manual says" stay the
//! same program.

#[cfg(test)]
use crate::cache::TranslationCache;
use crate::config::Settings;
use crate::config::{self};
use crate::detect::Game;
use crate::extract;
use crate::telemetry;
use crate::workdir;
#[cfg(test)]
use serde_json::Value;

mod selection;

pub use crate::engine::scan_cfg;
pub use crate::lang::selection::{already_in_language, same_language};
pub const TRANSLATE_DURING_PLAY: &str = "The game's text will be translated during play.";
pub(crate) use selection::save_detected_source;
pub use selection::{
    effective_source_language, game_chosen_source, game_source_language, pin_game_source,
    source_language, target_language, PICK_SOURCE, SOURCE_NOT_DETECTED,
};

/// What `rpgt literals` answers: every sink a Script command in this game
/// hands a string to, with its tier, its count and one example — the document a
/// person writes `<game>/rpgmrt-text-policy.json` from, and the thing to read
/// before trusting a game's copy.
pub struct LiteralReport {
    pub seen: usize,
    pub display: usize,
    pub refused: usize,
    pub broken: usize,
    /// `(tier, sink) -> count`, biggest first.
    pub sinks: Vec<(String, String, usize, Vec<String>)>,
    /// `(file, literals seen, literals a display sink takes)`, biggest file first.
    pub files: Vec<(String, usize, usize)>,
    /// Literals a display sink takes, per file — what would be rewritten today.
    pub rewrite: Vec<(String, String, String)>,
}

pub fn literal_report(g: &Game, cfg: &Settings) -> anyhow::Result<LiteralReport> {
    // The report is about what a game's sinks *are*, so it classifies even when
    // the game is configured not to rewrite anything: `off` hides the literals
    // from a translate run, and from a person deciding what to allow.
    let mut scfg = scan_cfg(cfg, g)?;
    scfg.classify_script_literals();
    let assets = g.assets();
    let ex = extract::extract(g, scfg.as_ref(), assets.as_ref())?;
    let mut sinks: Vec<(String, String, usize, Vec<String>)> = ex
        .script_sinks
        .iter()
        .map(|(k, v)| {
            let (tier, sink) = k.split_once('\t').unwrap_or(("?", k.as_str()));
            (
                tier.to_string(),
                sink.to_string(),
                *v,
                ex.script_examples.get(k).cloned().unwrap_or_default(),
            )
        })
        .collect();
    sinks.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
    let mut files: Vec<(String, usize, usize)> = ex
        .script_files
        .iter()
        .map(|(f, (seen, display))| (f.clone(), *seen, *display))
        .collect();
    files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let rewrite = ex
        .script_lits
        .iter()
        .map(|l| {
            let file = if l.command.is_some() {
                format!("{}#{}", l.relfile, l.location())
            } else {
                l.relfile.clone()
            };
            (file, l.sink.clone(), l.value.clone())
        })
        .collect();
    Ok(LiteralReport {
        seen: ex.script_seen,
        display: ex.script_display,
        refused: ex.script_refused,
        broken: ex.script_broken,
        sinks,
        files,
        rewrite,
    })
}

pub const LIVE_PENDING: &str =
    "Translations are live now; they'll be built into the game the next time it starts";

/// A GUI translation owns the cache until it hands this request to the game
/// page. The page owns launch admission and knows when the process has exited.
#[derive(Clone)]
pub struct PendingInjection {
    pub cfg: Settings,
    source: String,
    target: String,
    unity_shipped: Option<std::sync::Arc<crate::engine::unity::shipped::Snapshot>>,
}

impl PendingInjection {
    pub fn for_translation(
        g: &Game,
        cfg: Settings,
        stats: &crate::pipeline::Stats,
    ) -> anyhow::Result<Self> {
        let (source, target) = injection_pair(g, &cfg, stats)?;
        let mut pending = Self::for_pair(cfg, source, target);
        pending.unity_shipped = stats.unity_shipped.clone();
        Ok(pending)
    }

    /// A monitored game has a fixed pair even if selection moves to another
    /// game and its language controls before the working copy can be written.
    pub fn for_pair(mut cfg: Settings, source: String, target: String) -> Self {
        if !source.is_empty() {
            cfg.insert("source_language".into(), source.clone().into());
        }
        cfg.insert("target_language".into(), target.clone().into());
        Self {
            cfg,
            source,
            target,
            unity_shipped: None,
        }
    }

    pub fn when_closed(
        &self,
        game: &Game,
        running_or_launching: bool,
        log: &mut dyn FnMut(&str),
        ctl: &crate::pipeline::Ctl,
    ) -> anyhow::Result<Option<InjectReport>> {
        if running_or_launching {
            return Ok(None);
        }
        let report = crate::pipeline::publish::inject_game_with_reuse(
            game,
            &self.cfg,
            &self.source,
            &self.target,
            workdir::CopyMode::Reuse,
            self.unity_shipped.clone(),
            None,
            log,
            ctl,
        )?;
        // The accepted answers are already durable in the cache. Retire the
        // derived feed after injection so stale rows cannot override later edits.
        let table = std::path::Path::new(crate::game_store::LIVE_TABLE);
        crate::platform::verify_write(&report.workdir, table)?;
        match std::fs::remove_file(report.workdir.join(table)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        crate::engine::mvmz::play_events::end(&report.workdir);
        Ok(Some(report))
    }
}

pub fn enable_live_translation(
    game: &Game,
    cfg: &Settings,
    ctl: &mut crate::pipeline::Ctl,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<()> {
    // Unity's bridge checks the shared cache on every request. It does not
    // use RPG Maker's live table or play-event feed.
    if game.engine == crate::engine::EngineKind::Unity {
        return Ok(());
    }
    let target = target_language(cfg);
    let copy = workdir::copy_path_for(&game.path, &target);
    ctl.live_copy = Some(if workdir::has_target_copy(&copy, &game.path, &target) {
        copy
    } else {
        ctl.stage("Preparing working copy");
        workdir::prepare_with_mode(game, &target, &target, workdir::CopyMode::Reuse, log)?
    });
    // The game's events are advisory: without the file, Translate keeps its order.
    if let Some(copy) = &ctl.live_copy {
        if let Err(error) = crate::engine::mvmz::play_events::begin(game, copy) {
            log(&format!("Play order will not follow the game: {error:#}"));
        }
    }
    Ok(())
}

/// End the session's game events; the plugin stops reporting.
pub fn end_live_translation(ctl: &crate::pipeline::Ctl) {
    if let Some(copy) = &ctl.live_copy {
        crate::engine::mvmz::play_events::end(copy);
    }
}

/// The two phases of a launch, named for the Play button to show: the
/// panel that used to say them is gone, so the button carries them and needs
/// words it can match on rather than a stage string it has to guess at.
pub use crate::workdir::PREPARING_COPY;
pub const STARTING_GAME: &str = "starting the game";
/// Only before the first start of some Unity games.
pub const PREPARING_GAME: &str = "preparing the game";

pub fn prepare_for_play(
    game: &Game,
    cfg: &Settings,
    source: Option<&str>,
    complete: bool,
    translating: bool,
    ctl: &crate::pipeline::Ctl,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<std::path::PathBuf> {
    ctl.stage(PREPARING_COPY);
    let target = target_language(cfg);
    let copy = workdir::copy_path_for(&game.path, &target);
    let exists = workdir::has_target_copy(&copy, &game.path, &target);
    if game.engine == crate::engine::EngineKind::Unity && exists {
        // The launcher checks and, if necessary, refreshes this copy once.
        return Ok(copy);
    }
    let copy = if complete && !exists && !translating {
        let source = source.ok_or_else(|| anyhow::anyhow!("{SOURCE_NOT_DETECTED}"))?;
        inject_game(game, cfg, source, &target, false, log, ctl)?.workdir
    } else {
        workdir::prepare_with_mode(game, &target, &target, workdir::CopyMode::Reuse, log)?
    };
    ctl.stage(PREPARING_COPY);
    // `inject_game` names each of its own phases on the bar; from the Play
    // button's side they are all one thing, and the text-fit install that
    // follows belongs to the copy too.
    if let Some(runtime) = crate::engine::runtime_for(game) {
        log(&runtime.install_text_fit(game, &copy, cfg, &target, None)?);
        if let Some(note) =
            runtime.install_translation_for_play(game, &copy, cfg, source, &target)?
        {
            log(&note);
        }
    } else if let Some(note) = crate::engine::data_for(game).inject_wrap_note(game) {
        log(&note);
    }
    crate::engine::unity::session::download(game, ctl, log)?;
    Ok(copy)
}

/// Copy the game (if needed) and write every cached translation into the copy.
///
/// An inject has three slow parts and the bar names the one it is in: reading the
/// game to learn what to write, copying gigabytes with the game's own art in
/// tow, and rewriting the data files. All of it runs on the ORIGINAL — the copy
/// is the only thing written.
pub fn inject_game(
    g: &Game,
    cfg: &Settings,
    src: &str,
    tgt: &str,
    fresh: bool,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
) -> anyhow::Result<InjectReport> {
    let mode = if fresh {
        workdir::CopyMode::Rebuild
    } else {
        workdir::CopyMode::Reuse
    };
    inject_game_with_mode(g, cfg, src, tgt, mode, log, ctl)
}

pub use crate::pipeline::publish::{inject_game_with_mode, InjectReport};

/// Translate into the cache, then apply that run's language pair to a copy.
// Keep the shared CLI and GUI entry point compatible with existing library callers.
#[allow(clippy::too_many_arguments)]
pub fn translate_and_inject(
    g: &Game,
    cfg: &mut Settings,
    limit: Option<usize>,
    again: bool,
    fresh: bool,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
    on_inject: impl FnOnce(),
) -> anyhow::Result<(crate::pipeline::Stats, Option<InjectReport>)> {
    translate_with_session(g, cfg, limit, again, fresh, log, ctl, on_inject, None)
}

/// Keep a managed server between GUI jobs. The CLI's transient session drops
/// its server when this command exits.
#[allow(clippy::too_many_arguments)]
pub fn translate_with_session(
    g: &Game,
    cfg: &mut Settings,
    limit: Option<usize>,
    again: bool,
    fresh: bool,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
    on_inject: impl FnOnce(),
    session: Option<(&crate::runtime::ManagedSession, &crate::runtime::Hardware)>,
) -> anyhow::Result<(crate::pipeline::Stats, Option<InjectReport>)> {
    let started = std::time::Instant::now();
    let mut stats = translate_drafts_with_session(g, cfg, limit, again, log, ctl, session)?;
    if stats.already_in_language() || stats.translate_during_play {
        return Ok((stats, None));
    }
    on_inject();
    let (src, tgt) = injection_pair(g, cfg, &stats)?;
    let mode = if fresh {
        workdir::CopyMode::Rebuild
    } else {
        workdir::CopyMode::Reuse
    };
    let injected = crate::pipeline::publish::inject_game_with_reuse(
        g,
        cfg,
        &src,
        &tgt,
        mode,
        stats.unity_shipped.take(),
        stats.reusable.as_ref(),
        log,
        ctl,
    )?;
    if let Some(summary) = &mut stats.summary {
        summary.seconds = started.elapsed().as_secs_f64();
        summary.injection_seconds = Some(injected.seconds);
        summary.publish(g, log);
    }
    Ok((stats, Some(injected)))
}

fn injection_pair(
    g: &Game,
    cfg: &Settings,
    stats: &crate::pipeline::Stats,
) -> anyhow::Result<(String, String)> {
    // An empty scan returns before selecting a pair. It still gets a working copy.
    if stats.unique == 0 {
        Ok((
            effective_source_language(cfg, None, &g.path)?.unwrap_or_default(),
            target_language(cfg),
        ))
    } else {
        Ok((stats.source_lang.clone(), stats.target_lang.clone()))
    }
}

pub(crate) type TranslationSession<'a> = (
    &'a crate::runtime::ManagedSession,
    &'a crate::runtime::Hardware,
);

/// Take in a translation file beside the game that RPGT didn't write
/// (shared by another player). A file that can't be read is reported and
/// left alone; scanning and translating carry on.
pub fn take_in_translation_files(g: &Game, cfg: &Settings, log: &mut dyn FnMut(&str)) {
    match crate::engine::mvmz::translation_file::take_in(g, cfg) {
        Ok(0) => {}
        Ok(lines) => log(&format!(
            "Translation file found beside the game: {lines} lines taken in"
        )),
        Err(error) => log(&format!(
            "A translation file beside the game could not be taken in: {error:#}"
        )),
    }
}

/// Translate with the selected model. When the user picks another model,
/// the batches in flight finish, the old Self Host server stops and the
/// remaining lines go to the new model. If the new model cannot start,
/// Translate pauses until the user chooses a model or presses Stop.
pub fn translate_drafts_with_session(
    g: &Game,
    cfg: &mut Settings,
    limit: Option<usize>,
    again: bool,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
    session: Option<TranslationSession<'_>>,
) -> anyhow::Result<crate::pipeline::Stats> {
    use crate::pipeline::Switch;
    take_in_translation_files(g, cfg, log);
    ctl.clear_resume();
    let mut total: Option<crate::pipeline::Stats> = None;
    let mut limit = limit;
    let result = loop {
        let mut stats = match translate_main(g, cfg, limit, again, log, ctl, session) {
            Ok(stats) => stats,
            Err(_) if ctl.cancelled() && total.is_some() => {
                log("  stopped - strings translated so far are already cached");
                break Ok(());
            }
            Err(error) => {
                let Some(done) = total.take() else {
                    break Err(error);
                };
                // The new model could not start or stopped answering. The
                // lines the old one finished are cached; nothing half-runs.
                let message = format!(
                    "Paused: {} could not translate ({error:#}). Choose another model in \
                     Translator to continue, or press Stop.",
                    translator_name(cfg)
                );
                log(&message);
                if let Some((session, _)) = session {
                    if let Err(error) = session.stop() {
                        log(&format!("Could not stop the local translator: {error:#}"));
                    }
                }
                ctl.pause_switch(message);
                while !ctl.cancelled() && !ctl.switch_wanted(cfg) {
                    if matches!(ctl.switch(), Switch::None) {
                        // The model in use was chosen again: try it once more.
                        break;
                    }
                    std::thread::park_timeout(std::time::Duration::from_millis(100));
                }
                total = Some(done);
                if ctl.cancelled() {
                    log("  stopped while paused - strings translated so far are already cached");
                    break Ok(());
                }
                begin_switch(cfg, ctl, session, log);
                continue;
            }
        };
        let switching = stats.remaining.take().is_some();
        absorb(&mut total, stats);
        if !switching || ctl.cancelled() {
            break Ok(());
        }
        limit = None;
        begin_switch(cfg, ctl, session, log);
    };
    ctl.clear_resume();
    // A switch asked for after the last batch: the next job uses it. A Self
    // Host server the new choice does not need is not left running.
    if ctl.switch_wanted(cfg) {
        if let (Some((session, _)), Ok(config::Translator::Managed(_))) =
            (session, config::translator(cfg))
        {
            session.stop()?;
        }
    }
    ctl.set_switch(Switch::None);
    result?;
    let stats = total.expect("a translation run");
    if !ctl.cancelled() {
        if let Some(notice) = left_notice(&stats) {
            log(&notice);
        }
    }
    Ok(stats)
}

/// Take the requested model into `cfg`. The old Self Host server stops
/// first, so two are never running; a connection needs no server work.
fn begin_switch(
    cfg: &mut Settings,
    ctl: &crate::pipeline::Ctl,
    session: Option<TranslationSession<'_>>,
    log: &mut dyn FnMut(&str),
) {
    let Some((chosen, name)) = ctl.start_switch(translator_name(cfg)) else {
        return;
    };
    log(&format!("Switching to {name}…"));
    let was_managed = matches!(config::translator(cfg), Ok(config::Translator::Managed(_)));
    config::apply_translator_selection(cfg, &chosen);
    if was_managed {
        if let Some((session, _)) = session {
            if let Err(error) = session.stop() {
                log(&format!("Could not stop the local translator: {error:#}"));
            }
        }
    }
}

/// Add one part of a switched run to the whole.
fn absorb(total: &mut Option<crate::pipeline::Stats>, part: crate::pipeline::Stats) {
    let Some(total) = total else {
        *total = Some(part);
        return;
    };
    total.translated += part.translated;
    total.passthrough += part.passthrough;
    total.failed.extend(part.failed);
    total.refused.extend(part.refused);
    total.partial.extend(part.partial);
    if part.unity_shipped.is_some() {
        total.unity_shipped = part.unity_shipped;
    }
    if part.reusable.is_some() {
        total.reusable = part.reusable;
    }
    match (&mut total.summary, part.summary) {
        (Some(sum), Some(part)) => {
            sum.lines += part.lines;
            sum.failed += part.failed;
            sum.refused += part.refused;
            sum.partial += part.partial;
            sum.seconds += part.seconds;
            sum.scan_seconds += part.scan_seconds;
            sum.connect_seconds += part.connect_seconds;
            sum.preflight_seconds += part.preflight_seconds;
            sum.calls += part.calls;
            sum.preflight_calls += part.preflight_calls;
            sum.prompt_tokens = sum.prompt_tokens.saturating_add(part.prompt_tokens);
            sum.cached_prompt_tokens = sum
                .cached_prompt_tokens
                .saturating_add(part.cached_prompt_tokens);
            sum.completion_tokens = sum.completion_tokens.saturating_add(part.completion_tokens);
            sum.prompt_seconds += part.prompt_seconds;
            sum.completion_seconds += part.completion_seconds;
            sum.http_retries += part.http_retries;
            sum.numbered_retries += part.numbered_retries;
            sum.tail_retries += part.tail_retries;
            sum.splits += part.splits;
            sum.single_requests += part.single_requests;
            sum.loop_guard_retries += part.loop_guard_retries;
            sum.batch_cap_hits += part.batch_cap_hits;
            sum.tokenizer_requests += part.tokenizer_requests;
            sum.tokenizer_seconds += part.tokenizer_seconds;
            sum.parallelism = sum.parallelism.max(part.parallelism);
            sum.first_reply_code_lines += part.first_reply_code_lines;
            sum.first_reply_code_ok += part.first_reply_code_ok;
            sum.shift_reasks += part.shift_reasks;
            sum.shift_reasks_changed += part.shift_reasks_changed;
            if part.slot_memory_limit.is_some() {
                sum.slot_memory_limit = part.slot_memory_limit;
            }
        }
        (slot @ None, part) => *slot = part,
        (Some(_), None) => {}
    }
}

/// The lines a finished Translate left without a usable answer, counted once.
pub fn untranslated_lines(stats: &crate::pipeline::Stats) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    stats
        .failed
        .iter()
        .chain(&stats.refused)
        .chain(&stats.partial)
        .filter(|line| seen.insert(line.as_str()))
        .cloned()
        .collect()
}

/// What the end of Translate says about the lines still left. Translate
/// retries them with the selected model on every run.
pub fn left_notice(stats: &crate::pipeline::Stats) -> Option<String> {
    match untranslated_lines(stats).len() {
        0 => None,
        n => Some(format!(
            "{} {} still untranslated. Switch to a larger model and press Translate to retry \
             them.",
            crate::activity::format_count(n),
            if n == 1 { "line is" } else { "lines are" }
        )),
    }
}

/// A readable name for the model `cfg` translates with.
pub(crate) fn translator_name(cfg: &Settings) -> String {
    match config::translator(cfg) {
        Ok(config::Translator::Managed(id)) => crate::runtime::catalogue_model(id)
            .map_or_else(|_| id.to_owned(), |entry| entry.display_name.clone()),
        _ => {
            let model = cfg.connection.model.as_deref().unwrap_or("").trim();
            if model.is_empty() {
                "the translator".into()
            } else {
                model.to_owned()
            }
        }
    }
}

/// Translate only `only` with the selected model (Auto fix). Lines that
/// failed before are retried with it too: there is no other model.
#[allow(clippy::too_many_arguments)]
pub(crate) fn translate_set_with_cache(
    g: &Game,
    cfg: &Settings,
    (source, target): (&str, &str),
    only: &std::collections::HashSet<String>,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
    session: Option<TranslationSession<'_>>,
    shared_cache: Option<&mut crate::cache::TranslationCache>,
) -> anyhow::Result<crate::pipeline::Stats> {
    translate_set_with_scan(
        g,
        cfg,
        (source, target),
        only,
        None,
        log,
        ctl,
        session,
        shared_cache,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn translate_set_with_scan(
    g: &Game,
    cfg: &Settings,
    (source, target): (&str, &str),
    only: &std::collections::HashSet<String>,
    prebuilt_scan: Option<&dyn crate::engine::ScanCfg>,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
    session: Option<TranslationSession<'_>>,
    shared_cache: Option<&mut crate::cache::TranslationCache>,
) -> anyhow::Result<crate::pipeline::Stats> {
    use crate::{pipeline, runtime};
    let mut chosen = cfg.clone();
    // The session settled the pair; the batch must not detect it again.
    chosen.insert("source_language".into(), source.into());
    chosen.insert("target_language".into(), target.into());
    // Auto fix holds the play session's scan; only a run without one reads
    // the game, and only that run needs the scan settings.
    let owned_scfg: Option<Box<dyn crate::engine::ScanCfg>> = if prebuilt_scan.is_some() {
        None
    } else if g.engine == crate::engine::EngineKind::Unity {
        Some(Box::new(crate::engine::unity::Scan::live(g, only)?))
    } else if ctl
        .scan
        .as_ref()
        .is_some_and(|memo| memo.current().is_some())
    {
        Some(Box::new(crate::pipeline::scan_memo::Reused))
    } else {
        Some(scan_cfg(&chosen, g)?)
    };
    let scfg: &dyn crate::engine::ScanCfg =
        prebuilt_scan.unwrap_or_else(|| owned_scfg.as_deref().expect("scan cfg built"));
    let id = match config::translator(cfg)? {
        config::Translator::Endpoint => {
            return pipeline::translate_only(
                g,
                &mut chosen,
                scfg,
                only,
                log,
                ctl,
                None,
                shared_cache,
            );
        }
        config::Translator::Managed(id) => id.to_owned(),
    };
    let (temporary, detected);
    let (session, hardware) = match session {
        Some(session) => session,
        None => {
            temporary = runtime::ManagedSession::default();
            detected = runtime::Hardware::detect();
            (&temporary, &detected)
        }
    };
    let hardware = &hardware.clone().with_preference(&chosen);
    let entry = runtime::catalogue_model(&id)?;
    let profile = runtime::prompt_profile(&entry.prompt_profile)
        .map_err(|error| error.context("The model has no prompt profile"))?;
    let id = &entry.id;
    // Self Host hosts one model: `ensure` stops another model's server
    // before this one starts.
    let mut connect = |cfg: &Settings, log: &mut dyn FnMut(&str)| {
        let model = ensure_managed_model(cfg, (session, hardware), id, log, ctl)?;
        pipeline::connect_managed(cfg, &model, log)
    };
    pipeline::translate_only(
        g,
        &mut chosen,
        scfg,
        only,
        log,
        ctl,
        Some((profile, &mut connect)),
        shared_cache,
    )
}

#[allow(clippy::too_many_arguments)]
fn translate_main(
    g: &Game,
    cfg: &mut Settings,
    limit: Option<usize>,
    again: bool,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
    session: Option<TranslationSession<'_>>,
) -> anyhow::Result<crate::pipeline::Stats> {
    use crate::{pipeline, runtime};
    let _snapshot = crate::engine::snapshot::enter_for_game(g);
    let scfg = if g.engine == crate::engine::EngineKind::Unity {
        // The Unity pipeline prepares and then opens the shipped snapshot.
        Box::new(crate::pipeline::scan_memo::Reused) as Box<dyn crate::engine::ScanCfg>
    } else {
        scan_cfg(cfg, g)?
    };
    match config::translator(cfg)? {
        config::Translator::Endpoint => {
            pipeline::translate_game_ctl(g, cfg, scfg.as_ref(), limit, again, log, ctl)
        }
        config::Translator::Managed(id) => {
            let (temporary, detected);
            let (session, hardware) = match session {
                Some(session) => session,
                None => {
                    temporary = runtime::ManagedSession::default();
                    detected = runtime::Hardware::detect();
                    (&temporary, &detected)
                }
            };
            let hardware = &hardware.clone().with_preference(cfg);
            hardware.report_missing_preference();
            let entry = runtime::catalogue_model(id)?;
            let id = &entry.id;
            let profile = runtime::prompt_profile(&entry.prompt_profile)?;
            let mut translation_device = None;
            let mut connect = |cfg: &Settings, log: &mut dyn FnMut(&str)| {
                let model = ensure_managed_model(cfg, (session, hardware), id, log, ctl)?;
                translation_device = Some(model.activity_identity().2);
                pipeline::connect_managed(cfg, &model, log)
            };
            let judge_cfg = cfg.clone();
            let mut judge = |log: &mut dyn FnMut(&str)| {
                let cpu_only = runtime::cpu_only(&judge_cfg);
                let store = runtime::DownloadStore::new(config::app_dir());
                let mut candidates = runtime::catalogue_models()?
                    .filter(|entry| {
                        !entry.fixture
                            && entry.match_hardware(hardware, cpu_only).fit != runtime::Fit::WontFit
                    })
                    .collect::<Vec<_>>();
                candidates.sort_by_key(|entry| entry.download.bytes);
                for entry in candidates {
                    if !runtime::prompt_profile(&entry.prompt_profile)?.translation_only
                        && store.model_state(entry)? == runtime::ModelState::Downloaded
                    {
                        log(&format!("Character inference uses {}", entry.display_name));
                        return connect_managed_session(
                            &judge_cfg,
                            (session, hardware),
                            &entry.id,
                            log,
                            ctl,
                        )
                        .map(Some);
                    }
                }
                Ok(None)
            };
            let stats = pipeline::translate_game_managed_lazy(
                g,
                cfg,
                scfg.as_ref(),
                limit,
                again,
                log,
                ctl,
                profile,
                &mut connect,
                profile.translation_only.then_some(&mut judge),
            )?;
            if !ctl.cancelled() && limit.is_none() {
                if let (Some(device), Some(summary)) = (translation_device, &stats.summary) {
                    let pair = runtime::LanguagePair::new(&stats.source_lang, &stats.target_lang);
                    if let Err(error) = runtime::speed::record_translation(
                        &config::app_dir(),
                        entry,
                        hardware,
                        &device,
                        pair.as_ref().ok().and_then(|pair| entry.evidence_for(pair)),
                        summary,
                    ) {
                        log(&format!("Could not save this PC's model speed: {error:#}"));
                    }
                }
            }
            Ok(stats)
        }
    }
}

pub(crate) fn connect_managed_session(
    cfg: &Settings,
    (session, hardware): TranslationSession<'_>,
    id: &str,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
) -> anyhow::Result<crate::llm::Llm> {
    let hardware = hardware.clone().with_preference(cfg);
    hardware.report_missing_preference();
    let model = ensure_managed_model(cfg, (session, &hardware), id, log, ctl)?;
    crate::pipeline::connect_managed(cfg, &model, log)
}

pub(crate) fn ensure_managed_model(
    cfg: &Settings,
    (session, hardware): TranslationSession<'_>,
    id: &str,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
) -> anyhow::Result<std::sync::Arc<crate::runtime::ManagedModel>> {
    let cpu_only = crate::runtime::cpu_only(cfg);
    anyhow::ensure!(!ctl.cancelled(), "translation cancelled");
    ctl.stage("Preparing local translator");
    let mut last_update = None;
    let model = session.ensure_cancellable(
        &config::app_dir(),
        id,
        hardware,
        cpu_only,
        &ctl.cancellation(),
        |progress| {
            ctl.set_progress(
                usize::try_from(progress.received).unwrap_or(usize::MAX),
                usize::try_from(progress.total).unwrap_or(usize::MAX),
            );
            if last_update.is_none_or(|time: std::time::Instant| {
                time.elapsed() >= std::time::Duration::from_secs(3)
            }) {
                log(&format!(
                    "Preparing local translator · {:.1} / {:.1} MB",
                    progress.received as f64 / 1_000_000.0,
                    progress.total as f64 / 1_000_000.0,
                ));
                last_update = Some(std::time::Instant::now());
            }
            if ctl.cancelled() {
                std::ops::ControlFlow::Break(())
            } else {
                std::ops::ControlFlow::Continue(())
            }
        },
    )?;
    anyhow::ensure!(!ctl.cancelled(), "translation cancelled");
    Ok(model)
}

/// Clear translations for one game and pair: its translation file(s), its
/// applied translations in a full working copy, and its lines, overrides,
/// Auto fix tally, and started marker in the cache. Other games keep their
/// translation files and cache entries. Backups are kept on the same filesystem.
pub fn clear_game_translations(
    game_path: &std::path::Path,
    cfg: &Settings,
    source_lang: &str,
    target_lang: &str,
) -> anyhow::Result<usize> {
    use anyhow::Context as _;
    anyhow::ensure!(
        crate::lang::canonical_lang_key(source_lang) != "unknown",
        "{SOURCE_NOT_DETECTED}"
    );
    let mut hashes =
        crate::game_store::clear_translation_files(game_path, source_lang, target_lang)?;
    let detected = game_path.to_str().and_then(|p| Game::detect(p).ok());
    if let Some(g) = &detected {
        if let Ok(scfg) = scan_cfg(cfg, g) {
            let assets = g.assets();
            if let Ok(ex) = crate::extract::extract(g, scfg.as_ref(), assets.as_ref()) {
                for line in &ex.unique {
                    hashes.insert(crate::rpgmaker::text_key(line));
                }
            }
        }
    }
    let cleared = crate::cache::clear_game(game_path, source_lang, target_lang, &hashes)?;
    if let Some(g) = &detected {
        let copy = crate::workdir::copy_path_for(&g.path, target_lang);
        if crate::workdir::has_target_copy(&copy, &g.path, target_lang) {
            crate::workdir::restore_data_shared(g, &copy).with_context(|| {
                format!(
                    "could not restore the working copy's data files in {}",
                    copy.display()
                )
            })?;
        }
    }
    Ok(cleared)
}

/// A library game whose title still needs a translation.
#[derive(Clone, Debug)]
pub struct LibraryTitleTarget {
    pub path: std::path::PathBuf,
    pub title: String,
    pub source_lang: String,
    pub target_lang: String,
}

/// Translate the titles of library games that have no translated title yet, as
/// one small batch per language pair, using the configured translator and normal
/// answer checks. Failures are logged and never stop the game's own translation.
pub fn translate_library_titles(
    targets: &[LibraryTitleTarget],
    cfg: &Settings,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
    session: Option<TranslationSession<'_>>,
) -> Vec<(std::path::PathBuf, String)> {
    use crate::cache::{Entry, Pass, Provenance, TranslationCache};
    use crate::codes::EscapeBoundaries;
    use crate::pipeline::{check_batch_answer, CheckedAnswer};
    use std::collections::{BTreeMap, HashMap};

    if targets.is_empty() || ctl.cancelled() {
        return Vec::new();
    }
    let mut groups: BTreeMap<(String, String), (String, String, Vec<&LibraryTitleTarget>)> =
        BTreeMap::new();
    for target in targets {
        if target.title.trim().is_empty()
            || target.source_lang.trim().is_empty()
            || target.source_lang.eq_ignore_ascii_case("auto")
            || same_language(&target.source_lang, &target.target_lang)
        {
            continue;
        }
        let key = (
            crate::lang::canonical_lang_key(&target.source_lang),
            crate::lang::canonical_lang_key(&target.target_lang),
        );
        groups
            .entry(key)
            .or_insert_with(|| {
                (
                    target.source_lang.clone(),
                    target.target_lang.clone(),
                    Vec::new(),
                )
            })
            .2
            .push(target);
    }
    let mut resolved = Vec::new();
    let mut llm: Option<crate::llm::Llm> = None;
    for (_, (source_lang, target_lang, items)) in groups {
        if ctl.cancelled() {
            break;
        }
        let mut cache = match TranslationCache::new(&source_lang, &target_lang) {
            Ok(cache) => cache,
            Err(error) => {
                log(&format!(
                    "Could not open title cache for {source_lang} → {target_lang}: {error:#}"
                ));
                continue;
            }
        };
        let mut uncached = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut answers: HashMap<String, String> = HashMap::new();
        for item in &items {
            if let Some(hit) = cache.get(&item.title).filter(|t| !t.trim().is_empty()) {
                answers.insert(item.title.clone(), hit.to_owned());
            } else if seen.insert(item.title.clone()) {
                uncached.push(item.title.clone());
            }
        }
        if !uncached.is_empty() {
            let client = match llm.as_ref() {
                Some(client) => client,
                None => {
                    let connected = match config::translator(cfg) {
                        Ok(config::Translator::Endpoint) => crate::llm::Llm::new(cfg, log),
                        Ok(config::Translator::Managed(id)) => {
                            let (temporary, detected);
                            let pair = match session {
                                Some(session) => session,
                                None => {
                                    temporary = crate::runtime::ManagedSession::default();
                                    detected = crate::runtime::Hardware::detect();
                                    (&temporary, &detected)
                                }
                            };
                            connect_managed_session(cfg, pair, id, log, ctl)
                        }
                        Err(error) => Err(error),
                    };
                    match connected {
                        Ok(client) => {
                            llm = Some(client);
                            llm.as_ref().expect("just set")
                        }
                        Err(error) => {
                            log(&format!(
                                "Could not connect to translate library titles: {error:#}"
                            ));
                            break;
                        }
                    }
                }
            };
            let prepared: Vec<_> = uncached
                .iter()
                .map(|t| client.prepare_line_with_boundaries(t, EscapeBoundaries::default()))
                .collect();
            let masked: Vec<String> = prepared.iter().map(|p| p.masked.clone()).collect();
            let contexts = vec!["game title".to_owned(); masked.len()];
            match client.translate_batch(
                &masked,
                &source_lang,
                &target_lang,
                Some(&contexts),
                &[],
                &[],
                0,
            ) {
                Ok(replies) => {
                    let mut changed = false;
                    for (item, reply) in prepared.iter().zip(replies.iter()) {
                        let (checked, _) = check_batch_answer(
                            client,
                            item,
                            Some(reply.as_str()),
                            None,
                            &source_lang,
                            &target_lang,
                            "game title",
                        );
                        if let CheckedAnswer::Translated(text) = checked {
                            cache.put_entry(
                                item.source(),
                                Entry::new(
                                    &text,
                                    Provenance::new(Pass::Fast, Some(&client.model), false),
                                ),
                            );
                            answers.insert(item.source().to_owned(), text);
                            changed = true;
                        }
                    }
                    if changed {
                        if let Err(error) = cache.flush() {
                            log(&format!(
                                "Could not save library titles to cache: {error:#}"
                            ));
                        }
                    }
                }
                Err(error) => {
                    log(&format!("Could not translate library titles: {error:#}"));
                }
            }
        }
        for item in items {
            if let Some(title) = answers.get(&item.title) {
                resolved.push((item.path.clone(), title.clone()));
            }
        }
    }
    resolved
}

pub fn lines_per_minute(lines: usize, elapsed: std::time::Duration) -> usize {
    (60.0 * lines as f64 / elapsed.as_secs_f64().max(0.001)).round() as usize
}

/// The numbers of a finished run, formatted the same way everywhere.
pub fn summary_line(s: &crate::pipeline::Stats) -> String {
    let m = telemetry::snapshot();
    format!(
        "{} → {} · {} translated ({} cached, {} failed, {} partial, {} refused) · {} API calls, {} tokens",
        s.source_lang,
        s.target_lang,
        s.translated,
        s.cached_before,
        s.failed.len(),
        s.partial.len(),
        s.refused.len(),
        m.api_calls,
        m.tokens,
    ) + &left_notice(s)
        .map(|notice| format!(" · {notice}"))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::Game;

    fn door(n: usize) -> (String, String) {
        (
            format!("第{n}の扉を開けてください。"),
            format!("Please open door number {n}."),
        )
    }

    /// A connection answers JSON batches by the door table, and echoes the
    /// preflight and probe samples. `on_game` runs on its first game batch.
    fn connection(mut on_game: impl FnMut() + Send + 'static) -> crate::test_server::Server {
        use crate::test_server::{Reply, Script};
        let mut script = Script::default();
        script.chat(Reply::chat(r#"["uno","dos","tres","cuatro"]"#));
        script.chat(Reply::chat(r#"{"a":"ok"}"#));
        let mut first = true;
        script.respond(move |request| {
            let user = request.user();
            if user.starts_with("Reply with exactly: OK") {
                return Reply::chat("OK");
            }
            let last = user.lines().last().unwrap_or_default();
            let items: Vec<Value> = serde_json::from_str(last).unwrap_or_default();
            let answers: Vec<Value> = items
                .iter()
                .map(|item| {
                    let text = item
                        .as_str()
                        .or_else(|| item["t"].as_str())
                        .unwrap_or_default();
                    (1..=40)
                        .map(door)
                        .find(|(source, _)| source == text)
                        .map_or_else(|| text.to_owned(), |(_, answer)| answer)
                        .into()
                })
                .collect();
            if first
                && answers.iter().any(|answer| {
                    answer
                        .as_str()
                        .is_some_and(|a| a.starts_with("Please open door"))
                })
            {
                first = false;
                on_game();
            }
            Reply::json(
                200,
                serde_json::json!({
                    "choices": [{"message": {"content": Value::Array(answers).to_string()}, "finish_reason": "stop"}],
                    "usage": {
                        "prompt_tokens": u64::MAX,
                        "prompt_tokens_details": {"cached_tokens": u64::MAX},
                        "completion_tokens": u64::MAX,
                    },
                }),
            )
        });
        script.start()
    }

    #[test]
    fn a_newly_saved_connection_takes_the_next_batch_without_server_work() {
        let home = crate::runtime::tests::TestHome::new();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "flow::tests::connection_switch_child",
                "--nocapture",
            ])
            .env("RPGMRT_HOME", home.path())
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "runs as a child with an isolated app home"]
    fn connection_switch_child() {
        use crate::test_server::CHAT;
        let home = config::app_dir();
        let ctl = crate::pipeline::Ctl::silent();
        let b = connection(|| {});
        let mut chosen = Settings::default();
        chosen.insert(
            config::TRANSLATOR_KEY.into(),
            config::Translator::Endpoint.setting(),
        );
        chosen.insert("active_connection".into(), "b".into());
        chosen.insert("api_url".into(), b.url().into());
        chosen.insert("model".into(), "model-b".into());
        chosen.insert(
            "connections".into(),
            serde_json::json!([
                {"id": "b", "name": "B", "address": b.url(), "model": "model-b"},
            ]),
        );
        let switch = ctl.clone();
        let a = connection(move || switch.request_switch(chosen.clone(), "model-b".into()));
        let game = home.join("Doors");
        std::fs::create_dir_all(game.join("data")).unwrap();
        std::fs::create_dir_all(game.join("js")).unwrap();
        std::fs::write(game.join("js/rmmz_core.js"), "// MZ core stub").unwrap();
        for map in 1..=8 {
            let list: Vec<Value> = [map, map + 20]
                .into_iter()
                .map(|n| serde_json::json!({"code": 401, "parameters": [door(n).0]}))
                .collect();
            let data = serde_json::json!({"events": [null, {"pages": [{"list": list}]}]});
            std::fs::write(
                game.join(format!("data/Map{map:03}.json")),
                data.to_string(),
            )
            .unwrap();
        }
        let game = Game::detect(game.to_str().unwrap()).unwrap();
        let mut cfg = config::defaults();
        cfg.extend([
            (
                config::TRANSLATOR_KEY.into(),
                config::Translator::Endpoint.setting(),
            ),
            (
                "connections".into(),
                serde_json::json!([
                    {"id": "a", "name": "A", "address": a.url(), "model": "model-a"},
                ]),
            ),
            ("active_connection".into(), "a".into()),
            ("api_url".into(), a.url().into()),
            ("model".into(), "model-a".into()),
            ("source_language".into(), "Japanese".into()),
            ("target_language".into(), "English".into()),
            // One two-line map per request, so the switch lands between batches.
            ("batch_strings".into(), 2.into()),
        ]);
        let mut log = Vec::new();
        let stats = translate_drafts_with_session(
            &game,
            &mut cfg,
            None,
            false,
            &mut |line| {
                println!("{line}");
                log.push(line.to_owned());
                if line.starts_with("Paused: ") {
                    ctl.cancel_trigger()();
                }
            },
            &ctl,
            None,
        )
        .unwrap();
        assert_eq!(stats.translated, 16);
        assert!(stats.failed.is_empty());
        let summary = stats.summary.unwrap();
        assert_eq!(summary.prompt_tokens, u64::MAX);
        assert_eq!(summary.cached_prompt_tokens, u64::MAX);
        assert_eq!(summary.completion_tokens, u64::MAX);
        assert!(log.iter().any(|line| line == "Switching to model-b…"));
        let asked = |server: crate::test_server::Server| -> Vec<String> {
            server
                .finish()
                .into_iter()
                .filter(|request| request.path == CHAT)
                .flat_map(|request| {
                    let last = request.user().lines().last().unwrap_or_default().to_owned();
                    serde_json::from_str::<Vec<Value>>(&last)
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|item| {
                            item.as_str()
                                .or_else(|| item["t"].as_str())
                                .map(str::to_owned)
                        })
                        .filter(|text| text.starts_with('第'))
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        let (on_a, on_b) = (asked(a), asked(b));
        assert!(!on_a.is_empty() && !on_b.is_empty(), "{on_a:?} {on_b:?}");
        let mut all: Vec<_> = on_a.iter().chain(&on_b).cloned().collect();
        all.sort();
        let total = all.len();
        all.dedup();
        assert_eq!(total, all.len(), "a line was asked twice");
        assert_eq!(all.len(), 16);
        let cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
        for line in &on_b {
            assert_eq!(cache.get_with_meta(line).unwrap().1["model"], "model-b");
        }
        for line in &on_a {
            assert_eq!(cache.get_with_meta(line).unwrap().1["model"], "model-a");
        }
    }

    #[test]
    fn pending_screen_injection_uses_the_monitored_pair_after_selection_changes() {
        let settings = Settings::from_iter([
            ("source_language".into(), "French".into()),
            ("target_language".into(), "Spanish".into()),
        ]);
        let pending = PendingInjection::for_pair(settings, "Japanese".into(), "English".into());
        assert_eq!(
            (&*pending.source, &*pending.target),
            ("Japanese", "English")
        );
        assert_eq!(source_language(&pending.cfg, None), "Japanese");
        assert_eq!(target_language(&pending.cfg), "English");
    }

    #[test]
    fn translate_library_titles_batches_uncached_titles_and_ignores_failures() {
        if !rpgt_test_support::test_home::in_isolated_home(
            "flow::tests::translate_library_titles_batches_uncached_titles_and_ignores_failures",
        ) {
            return;
        }
        // When the endpoint is unreachable, translate_library_titles returns empty without failing.
        let bad_cfg = Settings::from_iter([
            ("translator".into(), "endpoint".into()),
            ("api_url".into(), "http://127.0.0.1:1/v1".into()),
            ("model".into(), "test-model".into()),
        ]);
        let title_a = "星降る夜の物語".to_owned();
        let title_b = "古びた灯台の秘密".to_owned();
        let targets = vec![
            LibraryTitleTarget {
                path: std::path::PathBuf::from("/games/A"),
                title: title_a.clone(),
                source_lang: "Japanese".into(),
                target_lang: "English".into(),
            },
            LibraryTitleTarget {
                path: std::path::PathBuf::from("/games/B"),
                title: title_b.clone(),
                source_lang: "Japanese".into(),
                target_lang: "English".into(),
            },
        ];
        let ctl = crate::pipeline::Ctl::default();
        let mut logs = Vec::new();
        let failed = translate_library_titles(
            &targets,
            &bad_cfg,
            &mut |l| logs.push(l.to_owned()),
            &ctl,
            None,
        );
        assert!(failed.is_empty());

        // With a working endpoint, both uncached titles are translated in one batch and cached.
        let mut script = crate::test_server::Script::default();
        script.respond(|request| {
            if request.user().starts_with("Reply with exactly: OK") {
                return crate::test_server::Reply::chat("OK");
            }
            crate::test_server::Reply::chat(
                &serde_json::json!(["Story of the Starry Night", "Secret of the Old Lighthouse"])
                    .to_string(),
            )
        });
        let server = script.start();
        let ok_cfg = Settings::from_iter([
            ("translator".into(), "endpoint".into()),
            ("api_url".into(), server.url().into()),
            ("model".into(), "test-model".into()),
            ("thinking".into(), "off".into()),
        ]);
        let done = translate_library_titles(
            &targets,
            &ok_cfg,
            &mut |l| logs.push(l.to_owned()),
            &ctl,
            None,
        );
        assert_eq!(done.len(), 2, "{logs:?}");
        assert_eq!(done[0].1, "Story of the Starry Night");
        assert_eq!(done[1].1, "Secret of the Old Lighthouse");
        let cache = crate::cache::TranslationCache::new("Japanese", "English").unwrap();
        assert_eq!(cache.get(&title_a), Some("Story of the Starry Night"));
        assert_eq!(cache.get(&title_b), Some("Secret of the Old Lighthouse"));
    }
}
