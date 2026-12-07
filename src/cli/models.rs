//! `rpgt models` subcommand implementation: listing, downloading, selecting,
//! testing, adding, removing, and inspecting managed or user-supplied models.

use super::ModelsCommand;
use rpgt::{config, pipeline, runtime};

/// What `rpgt models` says about the single model.
const ONE_MODEL: &str = "The selected model does everything: Translate, Auto fix and the \
                         editor's Improve and judge.";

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

pub(super) fn models(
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
