// A double-click opens only the window, no console. Started from a terminal,
// the command-line tools attach to that console (`attach_console`).
#![cfg_attr(windows, windows_subsystem = "windows")]
//! rpgt — command-line face of the crate. The GUI (no subcommand) and this
//! CLI share the exact same core; every behaviour here is callable from both.

use rpgt::{
    activity, characters, config, detect, extract, flow, gui, library, llm, observe, pipeline,
    runner, runtime, sinks, telemetry, workdir,
};

/// Trim for a fixed table column without splitting a multi-byte name.
fn cut(s: &str, n: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    if c.len() <= n {
        s.to_string()
    } else {
        let mut o: String = c[..n].iter().collect();
        o.push('…');
        o
    }
}
use clap::{Args, Parser, Subcommand};
use rpgt::game_mode::GameMode;

#[derive(Parser)]
#[command(
    name = "rpgt",
    version = rpgt::VERSION,
    about = "RPGT (Role Playing Game Translator)\nTranslate RPG Maker MV, MZ, VX Ace and Unity games and play them"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Internal helper spawned during "Restart now" to apply a staged update.
    #[command(hide = true)]
    ApplyUpdate {
        #[arg(long)]
        app_dir: std::path::PathBuf,
    },
    /// Run headless diagnostics: a shareable report and a local issue log
    #[command(hide = true)]
    Diagnose {
        /// The game folder to run
        #[arg(required_unless_present_any = ["repro", "compare", "batch", "rebuild"])]
        game: Option<String>,
        /// marker: translate a disposable copy with markers (default for
        /// --batch, and for games without a translation); real: check the
        /// translated copy (default when one exists)
        #[arg(long, value_parser = ["marker", "real"])]
        mode: Option<String>,
        /// Run length in minutes (default 20)
        #[arg(long)]
        minutes: Option<u64>,
        /// Explorer seed (default 1)
        #[arg(long)]
        seed: Option<u32>,
        /// play-then-sweep: play the first half, then sweep the maps play
        /// never reached (default); play: play only; sweep: the content sweep
        #[arg(long, value_parser = ["play", "sweep", "play-then-sweep"])]
        driver: Option<String>,
        /// Replay the map of one issue from an earlier run
        #[arg(long, value_name = "ISSUE_ID", conflicts_with_all = ["game", "compare", "batch"])]
        repro: Option<String>,
        /// List fixed, still there and new issues between two runs
        #[arg(long, num_args = 2, value_names = ["RUN_A", "RUN_B"], conflicts_with_all = ["game", "batch"])]
        compare: Vec<String>,
        /// Run every MV/MZ game in a folder and rank mechanisms across games
        #[arg(long, value_name = "FOLDER", conflicts_with = "game")]
        batch: Option<std::path::PathBuf>,
        /// Parallel runs for --batch
        #[arg(long, default_value_t = 1, requires = "batch", value_parser = clap::value_parser!(u64).range(1..=4))]
        jobs: u64,
        #[arg(long, hide = true)]
        rebuild: Option<String>,
    },
    /// Lookahead measurement: runtime-only sightings a batch's games
    /// would have covered, and candidates never drawn. Numbers only.
    #[command(hide = true)]
    LookaheadMeasure { batch: std::path::PathBuf },
    #[command(hide = true)]
    DiagnosticExplorer {
        copy: std::path::PathBuf,
        #[arg(long)]
        proton: Option<String>,
        #[arg(long)]
        visible: bool,
        #[arg(long, default_value_t = 20)]
        minutes: u64,
        #[arg(long, default_value_t = 1)]
        seed: u32,
        #[arg(long, default_value = "sweep")]
        driver: String,
    },
    #[command(hide = true)]
    Explore {
        copy: std::path::PathBuf,
        #[arg(long)]
        source: String,
        #[arg(long)]
        report: std::path::PathBuf,
        #[arg(long)]
        proton: Option<String>,
        #[arg(long, default_value_t = 10)]
        minutes: u64,
        #[arg(long, default_value_t = 45)]
        map_seconds: u64,
        #[arg(long, default_value_t = 20)]
        event_seconds: u64,
        #[arg(long, default_value_t = 8)]
        stall_seconds: u64,
        #[arg(long, default_value_t = 5000)]
        steps: u32,
        #[arg(long, default_value_t = 1)]
        seed: u32,
    },
    /// List or read saved Activity sessions
    Activity(ActivityArgs),
    /// Report hardware and the selected backend for managed local models
    Hardware,
    /// Check for the software RPGT uses (Proton, gamescope, Bubblewrap, …)
    SystemCheck,
    /// List, test, download, or select a translator
    Models {
        /// Show ratings for SOURCE:TARGET (language names or ISO codes).
        #[arg(long, global = true, value_parser = parse_pair)]
        pair: Option<runtime::LanguagePair>,
        #[command(subcommand)]
        action: Option<ModelsCommand>,
    },
    /// List translatable strings in a game
    Scan { path: String },
    /// Report how a game's working copy was built and what it costs on disk
    CopyInfo {
        path: String,
        /// Target language of the copy (default: from config)
        #[arg(long)]
        target: Option<String>,
    },
    /// Report the text typed inside Script commands, by sink and tier
    Literals {
        path: String,
        /// How many example literals to print per sink (default 3)
        #[arg(long, default_value_t = 3)]
        examples: usize,
        /// Print every literal a display sink takes whose text contains this,
        /// as `file · sink · text` — how you check what a run would rewrite.
        #[arg(long)]
        grep: Option<String>,
    },
    /// Translate a game (cached, resumable) and apply it to the working copy
    Translate {
        path: String,
        /// Pin the source language (default: detect it locally from the game text, asking the model only if that fails)
        #[arg(long)]
        lang: Option<String>,
        /// Translation GPU ID from `rpgt hardware`, auto, or cpu
        #[arg(long, value_name = "ID|AUTO|CPU")]
        gpu: Option<String>,
        /// Translate at most N pending strings (trial runs)
        #[arg(long)]
        limit: Option<usize>,
        /// Translate everything again, keeping lines marked reviewed
        #[arg(long)]
        again: bool,
        /// Where translations go: `copy` writes them into the working copy's files;
        /// `load_time` writes the translation file beside the game's executable and
        /// leaves the copy's data files original; `draw_time` uses the same file but
        /// changes nothing in the game's memory and translates text only as it is
        /// drawn. The game remembers it (default: the game's own choice, else load_time)
        #[arg(long, value_parser = ["copy", "load_time", "draw_time"])]
        mode: Option<String>,
    },
    /// Re-check specific extracted lines with their scene context
    Improve {
        game: String,
        #[arg(long, required = true, num_args = 1.., value_name = "LOCATION_OR_HASH")]
        line: Vec<String>,
        /// Save accepted suggestions and apply them to the working copy
        #[arg(long)]
        apply: bool,
        #[arg(long)]
        lang: Option<String>,
        #[arg(long)]
        target: Option<String>,
    },
    /// List characters or set their pronouns for a game and language pair
    Characters {
        game: String,
        #[arg(long, required_unless_present = "set", conflicts_with = "set")]
        list: bool,
        #[arg(long, num_args = 2, value_names = ["NAME", "PRONOUNS"])]
        set: Vec<String>,
        #[arg(long)]
        lang: Option<String>,
        #[arg(long)]
        target: Option<String>,
    },
    /// List or edit extracted translations for the configured pair
    Edit {
        game: String,
        #[arg(long, required_unless_present = "set", conflicts_with = "set")]
        list: bool,
        #[arg(long, requires = "list", value_parser = ["failed", "partly", "unreviewed", "reviewed"])]
        filter: Option<String>,
        #[arg(long, requires = "list")]
        search: Option<String>,
        #[arg(long, num_args = 2, value_names = ["LOCATION_OR_HASH", "TEXT"], allow_hyphen_values = true)]
        set: Vec<String>,
        #[arg(long, requires = "set")]
        only_here: bool,
        #[arg(long, requires = "set")]
        reviewed: bool,
    },
    /// Apply cached translations to a working copy (no API calls)
    Inject {
        path: String,
        /// Rebuild the working copy from the untouched original first
        #[arg(long)]
        fresh: bool,
        /// Back up the copy's saves and replace them with the original's saves
        #[arg(long, requires = "fresh")]
        replace_saves: bool,
        /// Source language of the cache to apply (default: from config)
        #[arg(long)]
        lang: Option<String>,
        /// Target language of the copy and cache (default: from config)
        #[arg(long)]
        target: Option<String>,
        /// Where translations go: `copy` writes them into the working copy's files;
        /// `load_time` writes the translation file beside the game's executable and
        /// leaves the copy's data files original; `draw_time` uses the same file but
        /// changes nothing in the game's memory and translates text only as it is
        /// drawn. The game remembers it (default: the game's own choice, else load_time)
        #[arg(long, value_parser = ["copy", "load_time", "draw_time"])]
        mode: Option<String>,
    },
    /// Launch the translated working copy with Proton
    Launch {
        path: String,
        /// Check startup and the main menu, failing if the game reports an error
        #[arg(long)]
        check: bool,
        /// Seconds to observe after returning from the main menu (default: 5)
        #[arg(long, requires = "check")]
        seconds: Option<u64>,
        /// Target language when launching by original game path (default: from config)
        #[arg(long, visible_alias = "lang")]
        target: Option<String>,
        /// Proton folder name (default: newest installed stable)
        #[arg(long)]
        proton: Option<String>,
        /// Game display GPU ID from `rpgt hardware`, or auto (Linux)
        #[arg(long, value_name = "ID|AUTO")]
        gpu: Option<String>,
        /// Run inside gamescope (needed by a few NW.js builds)
        #[arg(long)]
        gamescope: bool,
        #[arg(long)]
        width: Option<u32>,
        #[arg(long)]
        height: Option<u32>,
        #[arg(long)]
        refresh: Option<u32>,
        /// Run the game in this translation mode from now on (as on translate and
        /// inject); the working copy switches or its plugin is reinstalled first
        #[arg(long, value_parser = ["copy", "load_time", "draw_time"])]
        mode: Option<String>,
    },
    /// List installed Proton versions
    Protons,
    /// List the game library and say what each folder is
    Library {
        /// Library folder (default: from config)
        #[arg(long)]
        path: Option<String>,
    },
    /// Explain what Auto fix does with a play session's untranslated text:
    /// counts and reason codes per stage, never game text
    AutofixExplain {
        /// The original game folder
        game: String,
        /// A screen monitor session file name, or "latest"
        #[arg(long, default_value = "latest")]
        session: String,
    },
    /// Show the latest coverage report for a game
    Coverage {
        path: String,
        #[arg(long, visible_alias = "lang")]
        target: Option<String>,
        /// Save the report to a new file
        #[arg(long)]
        save: Option<std::path::PathBuf>,
    },
    /// Watch a played game's on-screen text (live translation QA feed)
    Observe {
        path: String,
        /// Target language when monitoring by original game path (default: from config)
        #[arg(long, visible_alias = "lang")]
        target: Option<String>,
        /// Learn game-specific Script display literals from rendered evidence
        #[arg(long)]
        learn: bool,
        /// Collector port (default 8732)
        #[arg(long, default_value_t = 8732)]
        port: u16,
    },
}

#[derive(Subcommand)]
enum ModelsCommand {
    /// Download and verify a catalogue model
    Download {
        id: String,
        /// Accept the model's licence conditions without asking
        #[arg(long)]
        accept_licence: bool,
    },
    /// Select a downloaded catalogue model
    Use { id: String },
    /// Removed after 1.0.0: the selected model does everything. Kept so old
    /// scripts get an explanation instead of "unrecognized subcommand"
    #[command(hide = true)]
    Improve { id: String },
    /// Check a GGUF file of your own and add it to Self Host
    Add { file: std::path::PathBuf },
    /// Forget an added GGUF file (the file itself stays on disk)
    Remove { id: String },
    /// Show what RPGT reads from a GGUF file and how it recognises it, without loading it
    Inspect { file: std::path::PathBuf },
    /// Test a downloaded or added model, a saved connection ID or name, or
    /// `connection` for the active connection
    Test {
        /// A model ID, a saved connection ID or name, or `connection`
        #[arg(value_name = "ID|connection")]
        id: String,
        /// Translation GPU ID from `rpgt hardware`, auto, or cpu
        #[arg(long, value_name = "ID|AUTO|CPU")]
        gpu: Option<String>,
    },
}

/// Ask on the terminal whether to accept a model's licence; a closed or
/// redirected input declines.
fn ask_licence() -> bool {
    use std::io::{IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return false;
    }
    print!("Accept these licence conditions? [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).is_ok()
        && matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

fn parse_pair(value: &str) -> Result<runtime::LanguagePair, String> {
    runtime::LanguagePair::parse(value).map_err(|error| error.to_string())
}

fn models(
    action: Option<ModelsCommand>,
    pair: Option<runtime::LanguagePair>,
) -> anyhow::Result<()> {
    let mut cfg = config::try_load_config()?;
    if let Some(ModelsCommand::Test { gpu: Some(gpu), .. }) = &action {
        cfg.insert("translation_gpu".into(), gpu.clone().into());
    }
    let hardware = runtime::Hardware::detect().with_preference(&cfg);
    let cpu_only = runtime::cpu_only(&cfg);
    let store = runtime::DownloadStore::new(config::app_dir());
    match action {
        None => {
            use runtime::speed::{self, History, Resources};
            if let Some(pair) = &pair {
                println!("Language pair {pair}");
            }
            let history = match History::load(&config::app_dir()) {
                Ok(history) => history,
                Err(error) => {
                    eprintln!("Could not read this PC's model speeds: {error:#}");
                    History::default()
                }
            };
            let mut rows = speed::ranked_models(
                pair.as_ref(),
                &hardware,
                cpu_only,
                &Resources::detect(&hardware),
                &history,
            )?;
            rows.retain(|row| store.offered(row.entry));
            let (recommended, fast) = if let Some(pair) = &pair {
                (
                    runtime::recommendation_for_pair(pair, &hardware, cpu_only)?,
                    None,
                )
            } else {
                runtime::recommendation(&hardware, cpu_only)?
            };
            let selected = config::translator(&cfg)?;
            for row in rows {
                let entry = row.entry;
                let fit = &row.fit;
                let status = store.model_state(entry)?;
                let active = selected == config::Translator::Managed(&entry.id);
                let badge = match (
                    recommended.is_some_and(|model| model.id == entry.id),
                    fast.is_some_and(|model| model.id == entry.id),
                ) {
                    (true, true) => " · recommended · fast",
                    (true, false) if pair.is_some() => " · best for this pair",
                    (true, false) => " · recommended",
                    (false, true) => " · fast",
                    (false, false) => "",
                };
                println!(
                    "{} · {} · {:.2} GB · {} · {}{}{}",
                    entry.id,
                    entry.display_name,
                    entry.download_bytes() as f64 / 1_000_000_000.0,
                    fit.fit,
                    status,
                    badge,
                    if active { " · in use" } else { "" },
                );
                if entry.cpu_only_option() && row.unsupported.is_none() {
                    println!("  Fastest CPU choice");
                }
                if let Some(reason) = &row.unsupported {
                    println!("  {reason}: not for this pair");
                } else if pair.is_none() {
                    if let Some(only) = runtime::prompt_profile(&entry.prompt_profile)?.only_label()
                    {
                        println!("  {only}");
                    }
                }
                if pair.is_some() && row.unsupported.is_none() {
                    match row.evidence {
                        Some(evidence) => println!("  {}", evidence.rating()),
                        None => println!("  Unrated for this pair"),
                    }
                    if let Some(quality) = row.quality_score() {
                        println!("  {quality:.1}");
                    }
                }
                if let Some(speed) = row.speed {
                    println!("  {}", speed.absolute());
                    if speed.low_vram {
                        println!("  {}", speed::LOW_VRAM_WARNING);
                    }
                }
                if fit.fit != runtime::Fit::Recommended {
                    println!("  {}", fit.reason);
                }
            }
            for model in runtime::user_model::list(&config::app_dir())? {
                let entry = runtime::catalogue_model(&model.id)?;
                let fit = entry.match_hardware(&hardware, cpu_only);
                let active = selected == config::Translator::Managed(&model.id);
                println!(
                    "{} · {} · {:.2} GB · {} · {}{}",
                    model.id,
                    model.display_name(),
                    model.bytes as f64 / 1_000_000_000.0,
                    fit.fit,
                    model.recognition.label(),
                    if active { " · in use" } else { "" },
                );
                println!("  {}", model.path.display());
                if let Some(only) = runtime::prompt_profile(&entry.prompt_profile)?.only_label() {
                    println!("  {only}");
                }
                if fit.fit != runtime::Fit::Recommended {
                    println!("  {}", fit.reason);
                }
            }
            println!("{ONE_MODEL}");
        }
        Some(ModelsCommand::Add { file }) => {
            let model = runtime::user_model::add(
                &config::app_dir(),
                &file,
                &hardware,
                cpu_only,
                &mut |step| {
                    use runtime::user_model::AddStep;
                    match step {
                        AddStep::Reading => eprintln!("Reading GGUF metadata"),
                        AddStep::Hashing { done, total } if done == total => {
                            eprintln!("Computed SHA-256")
                        }
                        AddStep::Hashing { .. } => {}
                        AddStep::Loading { device } => {
                            eprintln!("Checking that llama.cpp loads it on {device}")
                        }
                        AddStep::LoadingOnCpu { reason } => {
                            eprintln!("The GPU could not load it ({reason}). Trying the CPU.")
                        }
                    }
                    std::ops::ControlFlow::Continue(())
                },
            )?;
            print_user_model(&model);
            println!(
                "Added as {}. Test it with `rpgt models test {} --pair SOURCE:TARGET`.",
                model.id, model.id
            );
        }
        Some(ModelsCommand::Remove { id }) => {
            let model = runtime::user_model::remove(&config::app_dir(), &id)?;
            if config::translator(&cfg)? == config::Translator::Managed(&id) {
                println!("It was in use; select another translator before translating.");
            }
            println!(
                "Removed {} from the list. The file stays at {}.",
                model.id,
                model.path.display()
            );
        }
        Some(ModelsCommand::Inspect { file }) => {
            let info = runtime::user_model::inspect(&file)?;
            println!("{}", serde_json::to_string_pretty(&info)?);
        }
        Some(ModelsCommand::Test { id, .. }) => {
            let pair = pair
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Set --pair SOURCE:TARGET to run a model test"))?;
            let ctl = pipeline::Ctl::silent();
            let mut log = |line: &str| eprintln!("{line}");
            let measurement = if let Ok(entry) = runtime::catalogue_model(&id) {
                hardware.report_missing_preference();
                if let Some(id) = hardware.missing_preference() {
                    eprintln!("Translation GPU {id} unavailable; using Automatic.");
                }
                eprintln!(
                    "Testing {} on {}",
                    entry.display_name,
                    entry.device_label(&hardware, cpu_only)
                );
                runtime::ensure_supported(runtime::prompt_profile(&entry.prompt_profile)?, pair)?;
                anyhow::ensure!(
                    store.model_state(entry)? == runtime::ModelState::Downloaded,
                    "Download {} first with `rpgt models download {id}`",
                    entry.display_name
                );
                let model = runtime::ManagedModel::start(
                    &config::app_dir(),
                    entry,
                    &hardware,
                    cpu_only,
                    |_| std::ops::ControlFlow::Continue(()),
                )?;
                runtime::test_managed_pair(&model, pair, &ctl, &mut log)?
            } else {
                let connection = if id == "connection" {
                    config::active_connection(&cfg)?
                } else {
                    let mut matches = config::connections(&cfg)?
                        .into_iter()
                        .filter(|c| c.id == id || c.name == id);
                    let connection = matches.next().ok_or_else(|| {
                        anyhow::anyhow!("Unknown model or saved connection '{id}'")
                    })?;
                    anyhow::ensure!(
                        matches.next().is_none(),
                        "Several connections share that name. Use a connection ID."
                    );
                    Some(connection)
                };
                let address = connection.as_ref().map_or_else(
                    || cfg.connection.api_url.as_deref().unwrap_or(""),
                    |c| &c.address,
                );
                if !address.is_empty() {
                    eprintln!(
                        "Synthetic test text will be sent to the selected endpoint ({})",
                        rpgt::connections::Privacy::for_address(address).label()
                    );
                }
                runtime::test_connection_pair(&cfg, connection.as_ref(), pair, &ctl, &mut log)?
            };
            println!(
                "{id} · {pair} · {} · {}",
                measurement.rating(),
                measurement.summary()
            );
        }
        Some(ModelsCommand::Download { id, accept_licence }) => {
            let entry = runtime::catalogue_model(&id)?;
            let fit = entry.match_hardware(&hardware, cpu_only);
            if matches!(fit.fit, runtime::Fit::WillBeSlow | runtime::Fit::TightGpu) {
                println!("{}", fit.reason);
            }
            // A model this PC cannot run is refused before its licence is asked.
            anyhow::ensure!(
                fit.fit != runtime::Fit::WontFit,
                "Can't run {} on this PC. {}",
                entry.display_name,
                fit.reason
            );
            println!("{}", entry.licence.notice());
            if !config::licence_accepted(&cfg, &entry.licence) {
                anyhow::ensure!(
                    accept_licence || ask_licence(),
                    "Accept the licence to download {}: run again and answer yes, or pass \
                     --accept-licence.",
                    entry.display_name
                );
                config::save_config(&serde_json::Map::from_iter([(
                    config::ACCEPTED_LICENCES_KEY.into(),
                    config::with_accepted_licence(&cfg, &entry.licence),
                )]))?;
                println!("Licence accepted: {}", entry.licence.id);
            }
            let mut bucket = None;
            let model = store.download_model(entry, &hardware, cpu_only, |progress| {
                let percent = progress.received.saturating_mul(100) / progress.total.max(1);
                if bucket != Some(percent / 5) {
                    println!(
                        "{} · {percent}% · {} / {} bytes",
                        entry.display_name, progress.received, progress.total
                    );
                    bucket = Some(percent / 5);
                }
                std::ops::ControlFlow::Continue(())
            })?;
            println!("Verified {}", rpgt::platform::shown_path(model.path()));
        }
        Some(ModelsCommand::Use { id }) => {
            let entry = runtime::catalogue_model(&id)?;
            let fit = entry.match_hardware(&hardware, cpu_only);
            anyhow::ensure!(fit.fit != runtime::Fit::WontFit, "{}", fit.reason);
            anyhow::ensure!(
                store.model_state(entry)? == runtime::ModelState::Downloaded,
                "Download {} first with `rpgt models download {id}`",
                entry.display_name
            );
            config::save_config(&serde_json::Map::from_iter([(
                config::TRANSLATOR_KEY.into(),
                config::Translator::Managed(&id).setting(),
            )]))?;
            println!("In use: {}", entry.display_name);
        }
        Some(ModelsCommand::Improve { id: _ }) => {
            anyhow::bail!(
                "There is no separate Improve model any more. {ONE_MODEL} Choose it with \
                 `rpgt models use <ID>` or a connection in the Translator page."
            );
        }
    }
    Ok(())
}

fn print_user_model(model: &runtime::user_model::UserModel) {
    println!("{} · {}", model.display_name(), model.recognition.label());
    println!("  {}", model.recognition.explanation());
    println!("  File: {}", model.path.display());
    println!(
        "  Architecture: {} · {} parameters · {:.2} GB",
        model.gguf.architecture,
        model.gguf.parameters,
        model.bytes as f64 / 1_000_000_000.0
    );
    if let Some(tokenizer) = &model.gguf.tokenizer {
        println!(
            "  Tokenizer: {} · {} tokens",
            tokenizer.model, tokenizer.tokens
        );
    }
    println!(
        "  Chat template: {} · thinking switch: {}",
        if model.gguf.chat_template {
            "from the file"
        } else {
            "none in the file"
        },
        match model.gguf.thinking {
            runtime::ThinkingSwitch::Template => "enable_thinking (turned off)",
            runtime::ThinkingSwitch::Tags => "reasoning tags (budget set to zero)",
            runtime::ThinkingSwitch::None => "none found",
        }
    );
    println!("  Loaded on: {}", model.loaded_on);
    if let Some(reason) = &model.cpu_fallback {
        println!("  The GPU could not load it: {reason}");
    }
}

#[derive(Args)]
struct ActivityArgs {
    /// List saved sessions, newest first
    #[arg(long, required_unless_present = "show", conflicts_with = "show")]
    list: bool,
    /// Print a session by ID, or use "last" for the newest saved session
    #[arg(long, value_name = "SESSION", required_unless_present = "list")]
    show: Option<String>,
    /// Filter by event type
    #[arg(long = "type", value_enum, requires = "show")]
    category: Option<activity::Category>,
    /// Filter by game title or original game path
    #[arg(long, requires = "show")]
    game: Option<String>,
    /// Search readable messages, ignoring case
    #[arg(long, requires = "show")]
    search: Option<String>,
}

fn saved_activity(args: ActivityArgs) -> anyhow::Result<()> {
    use std::io::Write;

    let store = activity::Store::new(&config::app_dir());
    let mut warnings = activity::Warnings::default();
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let result = (|| {
        if args.list {
            for session in store.list(&mut warnings)? {
                writeln!(out, "{}  {}", session.id, session.label())?;
            }
        } else {
            let mut id = args.show.expect("clap requires --list or --show");
            if id == "last" {
                id = store
                    .list(&mut warnings)?
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("No saved Activity sessions."))?
                    .id;
            }
            let game = args.game.as_deref().map(str::to_lowercase);
            let game_path = args
                .game
                .as_ref()
                .and_then(|game| std::fs::canonicalize(game).ok());
            let needle = args.search.as_deref().unwrap_or_default().to_lowercase();
            store.read_events(&id, &mut warnings, |event| {
                if args
                    .category
                    .is_some_and(|category| category != event.kind.category())
                {
                    return Ok(());
                }
                if let Some(game) = &game {
                    if !event.game.as_ref().is_some_and(|candidate| {
                        candidate.title.to_lowercase() == *game
                            || Some(&candidate.path) == game_path.as_ref()
                            || args
                                .game
                                .as_deref()
                                .is_some_and(|path| candidate.path == std::path::Path::new(path))
                    }) {
                        return Ok(());
                    }
                }
                let line = event.to_string();
                if needle.is_empty() || line.to_lowercase().contains(&needle) {
                    writeln!(out, "{line}")?;
                }
                Ok(())
            })?;
        }
        out.flush()?;
        Ok(())
    })();
    if let Some(warning) = warnings.message() {
        eprintln!("{warning}");
    }
    result
}

/// The window. Nothing that stops it is silent: on Windows a double-click
/// has no terminal, so errors and panics also go to a message box.
fn run_gui() -> anyhow::Result<()> {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        if std::thread::current().name() == Some("main") {
            rpgt::platform::show_error_box(&format!(
                "RPGT stopped because of an internal error.\n\n{info}\n\nRPGT's data folder: {}",
                config::app_dir().display()
            ));
        }
    }));
    let result = (|| {
        let app_dir = config::app_dir();
        if rpgt::update::apply_pending_on_startup(&app_dir)
            == rpgt::update::StartupUpdateAction::ExitForRestart
        {
            return Ok(());
        }
        let _instance_lock = rpgt::update::acquire_instance_shared_lock(&app_dir);
        let cfg = config::try_load_config()?;
        let _activity = activity::start_session(&cfg);
        gui::run()
    })();
    if let Err(error) = &result {
        rpgt::platform::show_error_box(&format!(
            "RPGT could not open its window.\n\n{error:#}\n\nRPGT's data folder: {}\n\n\
             The command-line tools still work: run rpgt.exe --help in a terminal.",
            config::app_dir().display()
        ));
    }
    result
}

fn main() -> anyhow::Result<()> {
    // No subcommand: open the window. The GUI is the intended way to use this
    // tool; the subcommands below are the same operations for scripts and for
    // people ssh'd in.
    rpgt::platform::attach_console();
    rpgt::platform::raise_nofile_limit();
    let cli = Cli::parse();
    let Some(command) = cli.command else {
        return run_gui();
    };
    let _activity = if matches!(
        &command,
        Command::Activity(_)
            | Command::ApplyUpdate { .. }
            | Command::Explore { .. }
            | Command::DiagnosticExplorer { .. }
    ) {
        None
    } else {
        match config::try_load_config() {
            Ok(cfg) => activity::start_session(&cfg),
            Err(error) => {
                eprintln!("Could not read Activity settings: {error:#}");
                None
            }
        }
    };
    match command {
        Command::ApplyUpdate { app_dir } => rpgt::update::run_apply_update_helper(&app_dir),
        Command::Diagnose {
            game,
            mode,
            minutes,
            seed,
            driver,
            repro,
            compare,
            batch,
            jobs,
            rebuild,
        } => rpgt::diagnostics::diagnose_cli(rpgt::diagnostics::DiagnoseArgs {
            game,
            mode,
            minutes,
            seed,
            driver,
            repro,
            compare,
            batch,
            jobs: jobs as usize,
            rebuild,
        }),
        Command::LookaheadMeasure { batch } => rpgt::diagnostics::lookahead_measure(batch),
        Command::DiagnosticExplorer {
            copy,
            proton,
            visible,
            minutes,
            seed,
            driver,
        } => rpgt::diagnostics::diagnostic_explorer(copy, proton, visible, minutes, seed, &driver),
        Command::Explore {
            copy,
            source,
            report,
            proton,
            minutes,
            map_seconds,
            event_seconds,
            stall_seconds,
            steps,
            seed,
        } => runner::explore_cli(&runner::ExploreOptions {
            copy,
            source,
            report,
            proton,
            minutes,
            map_seconds,
            event_seconds,
            stall_seconds,
            steps,
            seed,
        }),
        Command::Activity(args) => saved_activity(args),
        Command::Models { action, pair } => models(action, pair),
        Command::Improve {
            game,
            line,
            apply,
            lang,
            target,
        } => {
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
        Command::Characters {
            game,
            list,
            set,
            lang,
            target,
        } => {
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
        Command::Edit {
            game,
            list,
            filter,
            search,
            set,
            only_here,
            reviewed,
        } => {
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
        Command::SystemCheck => {
            let hardware = cfg!(target_os = "windows").then(runtime::Hardware::detect);
            print!(
                "{}",
                rpgt::requirements::report(
                    &rpgt::requirements::check(&config::app_dir(), hardware.as_ref()),
                    &rpgt::requirements::guide_location()
                )
            );
            Ok(())
        }
        Command::Hardware => {
            let cfg = config::load_config();
            print!(
                "{}",
                runtime::Hardware::detect()
                    .with_preference(&cfg)
                    .report(runtime::cpu_only(&cfg))
            );
            Ok(())
        }
        Command::AutofixExplain { game, session } => rpgt::autofix::explain::run(&game, &session),
        Command::Coverage { path, target, save } => {
            observe::report_game(&path, target.as_deref(), save.as_deref())
        }
        Command::Observe {
            path,
            target,
            port,
            learn,
        } => observe::run(&path, target.as_deref(), port, learn, &mut |m| {
            println!("{m}")
        }),
        Command::Library { path } => {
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
        Command::Protons => {
            let ps = runner::find_protons();
            if ps.is_empty() {
                println!("No Proton installations found.");
            }
            for p in ps {
                println!("{}", runner::proton_name(&p));
            }
            Ok(())
        }
        Command::CopyInfo { path, target } => {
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
        Command::Scan { path } => {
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
        Command::Literals {
            path,
            examples,
            grep,
        } => {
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
        Command::Translate {
            path,
            lang,
            limit,
            again,
            gpu,
            mode,
        } => {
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
                m.api_calls,
                m.api_ok,
                m.api_failed,
                m.api_seconds,
                m.tokens,
                m.cache_hits,
                m.cache_misses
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
        Command::Inject {
            path,
            fresh,
            replace_saves,
            lang,
            target,
            mode,
        } => {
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

        Command::Launch {
            path,
            check,
            seconds,
            target,
            proton,
            gpu,
            gamescope,
            width,
            height,
            refresh,
            mode,
        } => {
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
    }
}

/// What `rpgt models` says about the single model.
const ONE_MODEL: &str = "The selected model does everything: Translate, Auto fix and the \
                         editor's Improve and judge.";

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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn diagnose_is_hidden_from_help_but_still_parses() {
        let help = Cli::command().render_help().to_string();
        assert!(!help.contains("\n  diagnose"), "{help}");
        let parsed =
            Cli::try_parse_from(["rpgt", "diagnose", "some-game", "--minutes", "5"]).unwrap();
        assert!(matches!(
            parsed.command,
            Some(Command::Diagnose {
                game: Some(ref game),
                minutes: Some(5),
                ..
            }) if game == "some-game"
        ));
    }

    #[test]
    fn cli_has_no_pack_subcommand() {
        let help = Cli::command().render_help().to_string();
        assert!(!help.contains("\n  pack"), "{help}");
        for args in [
            ["rpgt", "pack", "export", "game", "out.rpgmrt"].as_slice(),
            ["rpgt", "pack", "import", "game", "in.rpgmrt"].as_slice(),
        ] {
            let err = Cli::try_parse_from(args)
                .err()
                .expect("pack subcommand should be rejected");
            assert_eq!(
                err.kind(),
                clap::error::ErrorKind::InvalidSubcommand,
                "{err}"
            );
        }
    }
}
