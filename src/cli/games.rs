//! Game inspection and editing CLI subcommands: library listing, copy info,
//! string scanning, script literals, characters, and translation edits.

use super::cut;
use rpgt::{characters, config, detect, extract, flow, gui, library, sinks, workdir};

pub(super) fn characters(
    game: String,
    list: bool,
    set: Vec<String>,
    lang: Option<String>,
    target: Option<String>,
) -> anyhow::Result<()> {
    let cfg = config::try_load_config()?;
    let game = detect::Game::detect(&game)?;
    let source = flow::effective_source_language(&cfg, lang.as_deref(), &game.path)?
        .ok_or_else(|| anyhow::anyhow!(flow::SOURCE_NOT_DETECTED))?;
    let target = target.unwrap_or_else(|| flow::target_language(&cfg));
    let rows = characters::list(&game, &cfg, &source, &target)?;
    if list {
        for row in rows {
            println!("{}", serde_json::to_string(&row)?);
        }
        Ok(())
    } else {
        let matches: Vec<_> = rows.iter().filter(|row| row.name == set[0]).collect();
        let row = if let Some(row) = matches.first() {
            *row
        } else {
            let matches: Vec<_> = rows
                .iter()
                .filter(|row| row.target_name == set[0])
                .collect();
            anyhow::ensure!(
                matches.len() == 1,
                "Use an unambiguous character name from --list."
            );
            matches[0]
        };
        characters::set(&game, (&source, &target), &row.name, Some(&set[1]), None)
    }
}

pub(super) fn edit(
    game: String,
    list: bool,
    filter: Option<String>,
    search: Option<String>,
    set: Vec<String>,
    only_here: bool,
    reviewed: bool,
) -> anyhow::Result<()> {
    use gui::editor::{EditorModel, Filter};
    let cfg = config::try_load_config()?;
    let game = detect::Game::detect(&game)?;
    let source = flow::effective_source_language(&cfg, None, &game.path)?
        .ok_or_else(|| anyhow::anyhow!(flow::SOURCE_NOT_DETECTED))?;
    let target = flow::target_language(&cfg);
    let model = EditorModel::open(&game, &cfg, source, target)?;
    if list {
        let filter = filter
            .as_deref()
            .map(Filter::from_arg)
            .transpose()?
            .unwrap_or_default();
        for row in model.filtered(filter, search.as_deref().unwrap_or_default()) {
            println!(
                "{}",
                serde_json::json!({
                    "location": row.location,
                    "location_hash": row.location_hash,
                    "source_hash": row.source_hash,
                    "status": row.status_label(),
                    "original": row.original,
                    "translation": row.answer.as_ref().map(|answer| &answer.t),
                })
            );
        }
        Ok(())
    } else {
        model.set(&set[0], &set[1], only_here, reviewed)
    }
}

pub(super) fn library(path: Option<String>) -> anyhow::Result<()> {
    let mut cfgmap = config::try_load_config()?;
    if let Some(p) = path {
        cfgmap.insert("library_paths".into(), serde_json::json!([p]));
    }
    // The same pairing the window makes: a folder counts as translated
    // when a working copy exists or when the cache in use already holds
    // strings for it, which is why `list` — not a bare `list_dir` — is
    // the call a terminal listing has to use too.
    let entries = library::list(&cfgmap);
    for dir in library::library_paths(&cfgmap) {
        println!("{}", dir.display());
    }
    println!("{:<40} {:<7} {:<6} NOTE", "FOLDER", "ENGINE", "STATE");
    let mut games = 0;
    for e in &entries {
        if e.is_game() {
            games += 1;
        }
        let state = match e.status {
            library::Status::Unsupported => "skip",
            library::Status::NeedTranslate => "todo",
            library::Status::Translated => "done",
        };
        let note = if e.status == library::Status::Unsupported {
            e.note.clone()
        } else {
            cut(&e.note, 62)
        };
        println!(
            "{:<40} {:<7} {:<6} {}",
            cut(&e.name, 38),
            e.engine,
            state,
            note
        );
    }
    println!();
    println!("{} folders · {games} translatable games", entries.len());
    Ok(())
}

pub(super) fn copy_info(path: String, target: Option<String>) -> anyhow::Result<()> {
    let g = detect::Game::detect(&path)?;
    let cfgmap = config::try_load_config()?;
    let tgt = target.unwrap_or_else(|| flow::target_language(&cfgmap));
    let original = g.path.canonicalize()?;
    let copy = workdir::copy_path_for(&original, &tgt);
    anyhow::ensure!(
        copy.is_dir(),
        "no working copy at {}",
        rpgt::platform::shown_path(&copy)
    );
    let info = workdir::copy_info(&copy, &original)?;
    let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);
    let layout = match info.layout {
        Some(workdir::Layout::Thin) => "thin",
        Some(workdir::Layout::Full) => "full",
        None => "full (built before layouts were recorded)",
    };
    println!("Copy:     {}", rpgt::platform::shown_path(&copy));
    println!("Layout:   {layout}");
    if let Some(built) = info.built {
        println!(
            "Built:    {} cloned, {} linked, {} copied",
            built.cloned, built.linked, built.copied
        );
    }
    println!(
        "Now:      {} cloned, {} linked, {} copied",
        info.cloned, info.linked, info.copied
    );
    println!("Size:     {:.1} MiB of files", mib(info.apparent_bytes));
    println!(
        "Used:     {:.1} MiB on disk{}",
        mib(info.used_bytes),
        if info.measured {
            ""
        } else {
            " (shared extents not measurable here; own files counted in full)"
        }
    );
    Ok(())
}

pub(super) fn scan(path: String) -> anyhow::Result<()> {
    let g = detect::Game::detect(&path)?;
    let cfgmap = config::try_load_config()?;
    flow::take_in_translation_files(&g, &cfgmap, &mut |line| println!("{line}"));
    let cfg = flow::scan_cfg(&cfgmap, &g)?;
    let assets = g.assets();
    let t0 = std::time::Instant::now();
    let ex = extract::extract(&g, cfg.as_ref(), assets.as_ref())?;
    let secs = t0.elapsed().as_secs_f64();
    println!("Game:    {}", rpgt::platform::shown_path(&g.path));
    println!("Engine:  {}", g.engine);
    println!("Exe:     {}", g.exe.as_deref().unwrap_or("(none)"));
    println!("Title:   {}", g.title);
    println!();
    println!(
        "Translatable strings: {} total, {} unique  ({secs:.1}s; {} asset refs, \
         {} code values, {} machine plugin params, {} script-referenced values refused)",
        ex.total(),
        ex.unique.len(),
        ex.skipped_assets,
        ex.skipped_code,
        ex.skipped_params,
        ex.skipped_scripts,
    );
    if ex.plugin_params_typed_accepted
        + ex.plugin_params_typed_refused
        + ex.plugin_command_args
        + ex.actor_changes
        > 0
    {
        println!(
            "Annotated plugin parameters: {} accepted, {} refused; \
             {} plugin command arguments, {} actor changes",
            ex.plugin_params_typed_accepted,
            ex.plugin_params_typed_refused,
            ex.plugin_command_args,
            ex.actor_changes,
        );
    }
    if ex.script_seen > 0 {
        println!(
            "Script-command literals: {} seen, {} a display sink takes, {} refused  \
             (`rpgt literals` lists them by sink)",
            ex.script_seen, ex.script_display, ex.script_refused
        );
    }
    if flow::effective_source_language(&cfgmap, None, &g.path)?.is_none() {
        println!("{}", flow::SOURCE_NOT_DETECTED);
    }
    for (file, n) in &ex.stats {
        println!("  {file:<30} {n}");
    }
    if let Some((categories, scripts)) = rpgt::engine::scan_report(&g) {
        println!("By category:");
        for (label, n) in categories {
            println!("  {label:<34} {n}");
        }
        println!("Script sections (not translated): {scripts}");
    }
    Ok(())
}

pub(super) fn literals(path: String, examples: usize, grep: Option<String>) -> anyhow::Result<()> {
    let g = detect::Game::detect(&path)?;
    let cfgmap = config::try_load_config()?;
    let r = flow::literal_report(&g, &cfgmap)?;
    if let Some(needle) = grep {
        let hits: Vec<_> = r
            .rewrite
            .iter()
            .filter(|(_, _, text)| text.contains(needle.as_str()))
            .collect();
        println!(
            "{} literal(s) a display sink takes contain {needle:?}:",
            hits.len()
        );
        for (file, sink, text) in hits {
            println!("  {file} · {sink}\n      {text}");
        }
        return Ok(());
    }
    println!("Game:   {}", rpgt::platform::shown_path(&g.path));
    println!(
        "Literals inside Script commands: {} seen · {} a proven display sink takes · {} \
         refused · {} in JavaScript this tool could not lex",
        r.seen, r.display, r.refused, r.broken
    );
    println!();
    println!("  {:<10} {:<44} {:>6}  example", "tier", "sink", "count");
    for (tier, sink, count, examples_seen) in &r.sinks {
        let one = examples_seen
            .first()
            .map(|s| s.replace('\\', "\\\\"))
            .unwrap_or_default();
        println!(
            "  {:<10} {:<44} {:>6}  {}",
            tier,
            cut(sink, 44),
            count,
            cut(&one, 60)
        );
    }
    if examples > 1 {
        println!("\n  Up to {examples} example(s) per sink:");
        for (tier, sink, _, seen) in &r.sinks {
            if seen.is_empty() {
                continue;
            }
            println!("  [{tier}] {sink}");
            for e in seen.iter().take(examples) {
                println!("      {e}");
            }
        }
    }
    println!(
        "\n  A sink named `unknown` is a call this tool cannot prove shows text. When \
         playing the game proves it does, add it to\n  \"display_sinks\" in config.json, or \
         to {} in the game folder — never_sinks and\n  unknown_sinks there are read the \
         same way, and a refusal always beats an allow-list.\n  A sink named \
         `this.plugincommand <name> arg[i]` is a plugin-command element the stock table\n  \
         does not know; when the game proves args[i] is drawn, add a {{\"command\": \
         \"…\", \"display_args\": [i]}}\n  row to \"plugin_commands\" (either file) — the \
         dispatch name, arg[0], is never text.\n  A sink named `variable:<id>` is a \
         Control-Variables Script operand feeding a variable listed\n  in \
         \"display_variables\" (either file): the label a popup draws through \\v[id]. \
         Only an\n  operand that is exactly one string literal is ever rewritten.",
        sinks::POLICY_FILE
    );
    for (file, seen, display) in r.files.iter().take(20) {
        println!("  {file:<30} {display:>5}/{seen:<5} display/literal");
    }
    Ok(())
}
