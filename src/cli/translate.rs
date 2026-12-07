//! Translation, injection, launch, and line-improvement CLI subcommands,
//! together with the shared `--mode` switching helper.

use rpgt::game_mode::GameMode;
use rpgt::{config, detect, flow, llm, pipeline, runner, telemetry, workdir};

pub(super) fn improve(
    game: String,
    line: Vec<String>,
    apply: bool,
    lang: Option<String>,
    target: Option<String>,
) -> anyhow::Result<()> {
    use rpgt::improve::{self, Outcome, Request};
    let mut cfg = config::try_load_config()?;
    let game = detect::Game::detect(&game)?;
    if let Some(lang) = lang {
        cfg.insert("source_language".into(), lang.clone().into());
        flow::pin_game_source(&mut cfg, &game.path, &lang);
    } else if flow::game_source_language(&cfg, None, &game.path)?.is_none() {
        let fallback = flow::source_language(&cfg, None);
        flow::pin_game_source(&mut cfg, &game.path, &fallback);
    }
    if let Some(target) = target {
        cfg.insert("target_language".into(), target.into());
    }
    let requests: Vec<_> = line
        .into_iter()
        .map(|selector| Request {
            selector,
            window: None,
        })
        .collect();
    let results = improve::cli(&game, &cfg, &requests, apply, &mut |message| {
        eprintln!("{message}")
    })?;
    let mut failed = 0;
    for result in results {
        let message = match result.outcome {
            Outcome::Suggestion(suggestion) => format!(
                "{} → {} · {}",
                result.current, suggestion.entry.t, suggestion.reason
            ),
            Outcome::Kept(reason) => format!("{} · kept · {reason}", result.current),
            Outcome::Failed(reason) => {
                failed += 1;
                format!("{} · failed · {reason}", result.current)
            }
        };
        println!("{} · {message}", result.location);
    }
    anyhow::ensure!(failed == 0, "Improve failed for {failed} line(s)");
    Ok(())
}

pub(super) fn translate(
    path: String,
    lang: Option<String>,
    limit: Option<usize>,
    again: bool,
    gpu: Option<String>,
    mode: Option<String>,
) -> anyhow::Result<()> {
    let g = detect::Game::detect(&path)?;
    let mut cfgmap = config::try_load_config()?;
    if let Some(mode) = mode.as_deref().map(GameMode::parse).transpose()? {
        switch_mode(&cfgmap, &g, mode, lang.as_deref(), true)?;
        cfgmap.playing.translation_mode = Some(mode);
    }
    if let Some(gpu) = gpu {
        cfgmap.insert("translation_gpu".into(), gpu.into());
    }
    if let Some(l) = lang {
        flow::pin_game_source(&mut cfgmap, &g.path, &l);
        cfgmap.insert("source_language".into(), serde_json::Value::String(l));
    } else if flow::game_source_language(&cfgmap, None, &g.path)?.is_none() {
        let fallback = flow::source_language(&cfgmap, None);
        flow::pin_game_source(&mut cfgmap, &g.path, &fallback);
    }
    let mut log = |m: &str| println!("{m}");
    // The same per-call ledger the window shows: one line for what was
    // sent — with the thinking level and the wait ceiling, which is
    // what a long call is actually waiting on — and one for the answer.
    llm::install_wire(|l| println!("{l}"));
    // A terminal has no bar to poll, so the control handle is the silent
    // one: same job, same stages, nothing listening.
    let (stats, injected) = flow::translate_and_inject(
        &g,
        &mut cfgmap,
        limit,
        again,
        false,
        &mut log,
        &pipeline::Ctl::silent(),
        || {},
    )?;
    let Some(injected) = injected else {
        return Ok(());
    };
    println!();
    println!("Source: {} -> {}", stats.source_lang, stats.target_lang);
    println!(
        "Strings: {} positions, {} unique; {} cached, {} pending",
        stats.positions, stats.unique, stats.cached_before, stats.pending
    );
    println!(
        "Translated: {} ({} passthrough), failed: {}, partial: {}",
        stats.translated,
        stats.passthrough,
        stats.failed.len(),
        stats.partial.len()
    );
    let m = telemetry::snapshot();
    println!(
        "API: {} calls, {} ok, {} failed, {:.0}s, {} tokens; cache {} hits / {} misses",
        m.api_calls, m.api_ok, m.api_failed, m.api_seconds, m.tokens, m.cache_hits, m.cache_misses
    );
    if let Some(notice) = rpgt::flow::left_notice(&stats) {
        println!("{notice}");
    }
    if !stats.refused.is_empty() {
        println!(
            "Refused by the service (retry pending): {}",
            stats.refused.len()
        );
    }
    if !stats.failed.is_empty() {
        println!("First failures:");
        for f in stats.failed.iter().take(10) {
            println!("  {:?}", f.chars().take(100).collect::<String>());
        }
    }
    if let Some(notice) = &injected.notice {
        println!("{notice}");
    }
    println!("Working copy: {}", injected.workdir.display());
    Ok(())
}

pub(super) fn inject(
    path: String,
    fresh: bool,
    replace_saves: bool,
    lang: Option<String>,
    target: Option<String>,
    mode: Option<String>,
) -> anyhow::Result<()> {
    let g = detect::Game::detect(&path)?;
    let mut cfgmap = config::try_load_config()?;
    let mut log = |m: &str| println!("{m}");
    if let Some(mode) = mode.as_deref().map(GameMode::parse).transpose()? {
        let plain = !fresh && !replace_saves && target.is_none();
        if switch_mode(&cfgmap, &g, mode, lang.as_deref(), plain)? {
            return Ok(());
        }
        cfgmap.playing.translation_mode = Some(mode);
    }
    let src = flow::effective_source_language(&cfgmap, lang.as_deref(), &g.path)?
        .ok_or_else(|| anyhow::anyhow!(flow::SOURCE_NOT_DETECTED))?;
    let tgt = target.unwrap_or_else(|| flow::target_language(&cfgmap));
    let mode = match (fresh, replace_saves) {
        (_, true) => workdir::CopyMode::ReplaceSaves,
        (true, false) => workdir::CopyMode::Rebuild,
        (false, false) => workdir::CopyMode::Reuse,
    };
    let r = flow::inject_game_with_mode(
        &g,
        &cfgmap,
        &src,
        &tgt,
        mode,
        &mut log,
        &pipeline::Ctl::silent(),
    )?;
    println!();
    if let Some(notice) = &r.notice {
        println!("{notice}");
    }
    println!("Working copy: {}", r.workdir.display());
    println!(
        "Applied {} string(s) and {} Script-command literal(s) across {} file(s); \
         {} unique string(s) still untranslated",
        r.applied, r.applied_script, r.files, r.untranslated
    );
    println!(
        "Done in {:.1}s. Launch with: rpgt launch <{}>",
        r.seconds,
        r.workdir.display()
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn launch(
    path: String,
    check: bool,
    seconds: Option<u64>,
    target: Option<String>,
    proton: Option<String>,
    gpu: Option<String>,
    gamescope: bool,
    width: Option<u32>,
    height: Option<u32>,
    refresh: Option<u32>,
    mode: Option<String>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        cfg!(target_os = "linux") || gpu.as_deref().is_none_or(|id| id == "auto"),
        "Choose a GPU for the game in Windows Graphics settings."
    );
    let mut cfg = config::try_load_config()?;
    let configured = flow::target_language(&cfg);
    let mut log = |m: &str| println!("{m}");
    if let Some(mode) = mode.as_deref().map(GameMode::parse).transpose()? {
        let g = detect::Game::detect(&path)?;
        switch_mode(&cfg, &g, mode, None, true)?;
        cfg.playing.translation_mode = Some(mode);
        // The plugin's mode parameter follows the choice.
        let source = flow::effective_source_language(&cfg, None, &g.path)?;
        let mut g_cfg = cfg.clone();
        rpgt::game_mode::apply(&mut g_cfg, &g);
        flow::prepare_for_play(
            &g,
            &g_cfg,
            source.as_deref(),
            false,
            false,
            &pipeline::Ctl::silent(),
            &mut log,
        )?;
    }
    let copy = runner::select_launch_copy_with_check(
        &path,
        target.as_deref(),
        check,
        &configured,
        &mut log,
    )?;
    let mut opts = runner::LaunchOptions::from_config(&cfg);
    opts.proton = proton.as_deref().or(opts.proton);
    opts.game_gpu = gpu.as_deref().or(opts.game_gpu);
    opts.gamescope |= gamescope;
    opts.headless = check;
    opts.width = width.unwrap_or(opts.width);
    opts.height = height.unwrap_or(opts.height);
    opts.refresh = refresh.unwrap_or(opts.refresh);
    runner::play_cli(&copy, &opts, check.then(|| seconds.unwrap_or(5)), &mut log)
}

/// `--mode` is the game's choice from now on, and a game whose working copy
/// is in the other mode switches (when `switch` allows), as the game page's
/// toggle does, keeping saves. Returns whether it switched. With
/// `translation_mode` set in the config file, `--mode` only overrides it for
/// this run, as before.
fn switch_mode(
    cfg: &config::Settings,
    game: &detect::Game,
    mode: GameMode,
    lang: Option<&str>,
    switch: bool,
) -> anyhow::Result<bool> {
    if rpgt::game_mode::set_by_hand(cfg)? {
        return Ok(false);
    }
    let to_copy = mode == GameMode::GameCopy;
    let target = flow::target_language(cfg);
    let copy = workdir::copy_path_for(&game.path, &target);
    let switching = rpgt::game_mode::wants_copy(cfg, game) != to_copy
        && workdir::has_target_copy(&copy, &game.path, &target);
    if !switch || !switching {
        rpgt::game_mode::save_mode(&game.path, mode)?;
        return Ok(false);
    }
    let source = flow::effective_source_language(cfg, lang, &game.path)?;
    let mut cfg = cfg.clone();
    cfg.playing.translation_mode = Some(mode);
    let done = rpgt::game_mode::switch(
        game,
        &cfg,
        to_copy,
        source.as_deref(),
        &mut |line: &str| println!("{line}"),
        &pipeline::Ctl::silent(),
    )?;
    rpgt::game_mode::save_mode(&game.path, mode)?;
    println!();
    if let Some(backup) = &done.backup {
        println!(
            "Data files changed outside RPGT were backed up to {}",
            backup.display()
        );
    }
    if let Some(notice) = &done.notice {
        println!("{notice}");
    }
    println!(
        "Switched to {}. Working copy: {}",
        match mode {
            GameMode::GameCopy => "a game copy",
            GameMode::ScreenOnly => "on-screen translation",
            GameMode::LoadTime => "load-time translation",
        },
        done.copy.display()
    );
    Ok(true)
}
