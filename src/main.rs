// A double-click opens only the window, no console. Started from a terminal,
// the command-line tools attach to that console (`attach_console`).
#![cfg_attr(windows, windows_subsystem = "windows")]
//! rpgt — command-line face of the crate. The GUI (no subcommand) and this
//! CLI share the exact same core; every behaviour here is callable from both.

mod cli;

use clap::Parser;
use cli::{Cli, Command};
use rpgt::{activity, config, gui};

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
    rpgt::set_version(rpgt::VERSION);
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
    cli::run(command)
}
