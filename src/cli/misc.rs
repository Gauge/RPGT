//! Miscellaneous CLI subcommands: saved Activity logs, hardware and system
//! checks, and installed Proton listing.

use super::ActivityArgs;
use rpgt::{activity, config, runner, runtime};

pub(super) fn saved_activity(args: ActivityArgs) -> anyhow::Result<()> {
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

pub(super) fn system_check() -> anyhow::Result<()> {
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

pub(super) fn hardware() -> anyhow::Result<()> {
    let cfg = config::load_config();
    print!(
        "{}",
        runtime::Hardware::detect()
            .with_preference(&cfg)
            .report(runtime::cpu_only(&cfg))
    );
    Ok(())
}

pub(super) fn protons() -> anyhow::Result<()> {
    let ps = runner::find_protons();
    if ps.is_empty() {
        println!("No Proton installations found.");
    }
    for p in ps {
        println!("{}", runner::proton_name(&p));
    }
    Ok(())
}
