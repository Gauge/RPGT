//! Command-line argument definitions and subcommand dispatch for `rpgt`.
//! Each command group lives in its own submodule so the CLI surface stays easy
//! to inspect and maintain without changing any subcommand behaviour.

mod games;
mod misc;
mod models;
mod translate;

use clap::{Args, Parser, Subcommand};
use rpgt::{activity, runner, runtime};

/// Trim for a fixed table column without splitting a multi-byte name.
pub(super) fn cut(s: &str, n: usize) -> String {
    let c: Vec<char> = s.chars().collect();
    if c.len() <= n {
        s.to_string()
    } else {
        let mut o: String = c[..n].iter().collect();
        o.push('…');
        o
    }
}

#[derive(Parser)]
#[command(
    name = "rpgt",
    version = rpgt::VERSION,
    about = "RPGT (Role Playing Game Translator)\nTranslate RPG Maker MV, MZ, VX Ace and Unity games and play them"
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[derive(Subcommand)]
pub(crate) enum Command {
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
pub(crate) enum ModelsCommand {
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

#[derive(Args)]
pub(crate) struct ActivityArgs {
    /// List saved sessions, newest first
    #[arg(long, required_unless_present = "show", conflicts_with = "show")]
    pub(super) list: bool,
    /// Print a session by ID, or use "last" for the newest saved session
    #[arg(long, value_name = "SESSION", required_unless_present = "list")]
    pub(super) show: Option<String>,
    /// Filter by event type
    #[arg(long = "type", value_enum, requires = "show")]
    pub(super) category: Option<activity::Category>,
    /// Filter by game title or original game path
    #[arg(long, requires = "show")]
    pub(super) game: Option<String>,
    /// Search readable messages, ignoring case
    #[arg(long, requires = "show")]
    pub(super) search: Option<String>,
}

fn parse_pair(value: &str) -> Result<runtime::LanguagePair, String> {
    runtime::LanguagePair::parse(value).map_err(|error| error.to_string())
}

pub(crate) fn run(command: Command) -> anyhow::Result<()> {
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
        Command::Activity(args) => misc::saved_activity(args),
        Command::Models { action, pair } => models::models(action, pair),
        Command::Improve {
            game,
            line,
            apply,
            lang,
            target,
        } => translate::improve(game, line, apply, lang, target),
        Command::Characters {
            game,
            list,
            set,
            lang,
            target,
        } => games::characters(game, list, set, lang, target),
        Command::Edit {
            game,
            list,
            filter,
            search,
            set,
            only_here,
            reviewed,
        } => games::edit(game, list, filter, search, set, only_here, reviewed),
        Command::SystemCheck => misc::system_check(),
        Command::Hardware => misc::hardware(),
        Command::AutofixExplain { game, session } => rpgt::autofix::explain::run(&game, &session),
        Command::Coverage { path, target, save } => {
            rpgt::observe::report_game(&path, target.as_deref(), save.as_deref())
        }
        Command::Observe {
            path,
            target,
            port,
            learn,
        } => rpgt::observe::run(&path, target.as_deref(), port, learn, &mut |m| {
            println!("{m}")
        }),
        Command::Library { path } => games::library(path),
        Command::Protons => misc::protons(),
        Command::CopyInfo { path, target } => games::copy_info(path, target),
        Command::Scan { path } => games::scan(path),
        Command::Literals {
            path,
            examples,
            grep,
        } => games::literals(path, examples, grep),
        Command::Translate {
            path,
            lang,
            limit,
            again,
            gpu,
            mode,
        } => translate::translate(path, lang, limit, again, gpu, mode),
        Command::Inject {
            path,
            fresh,
            replace_saves,
            lang,
            target,
            mode,
        } => translate::inject(path, fresh, replace_saves, lang, target, mode),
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
        } => translate::launch(
            path, check, seconds, target, proton, gpu, gamescope, width, height, refresh, mode,
        ),
    }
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
