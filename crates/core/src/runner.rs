//! Select a working copy and launch it through the host platform.

use crate::activity::{self, GameAnswer, GameNotice, GameNoticeKind, GameRef};
use crate::config::Settings;
use crate::engine::{unity, EngineKind};
use anyhow::{anyhow, Context, Result};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) use crate::platform::InterruptFlag;
pub use crate::platform::{find_exe, find_protons, proton_name, GameProcess};

pub(crate) mod explore;
#[doc(hidden)]
pub use explore::{explore_cli, ExploreOptions};

#[derive(Default)]
pub struct LaunchOptions<'a> {
    /// Proton folder name (`"Proton-9.0"`); the best installed one by default.
    pub proton: Option<&'a str>,
    /// Stable graphics adapter ID or "auto".
    pub game_gpu: Option<&'a str>,
    pub translating_gpu: Option<&'a str>,
    /// Translates a Unity game while it runs.
    pub translator: Option<&'a crate::engine::unity::session::Translator>,
    /// Set to end a start that hasn't opened the game yet.
    pub stop: Option<&'a AtomicBool>,
    /// Run inside gamescope (some NW.js builds never open a window without it).
    pub gamescope: bool,
    pub gamescope_fullscreen: bool,
    pub headless: bool,
    pub(crate) diagnostic: bool,
    pub width: u32,
    pub height: u32,
    pub refresh: u32,
}

impl<'a> LaunchOptions<'a> {
    fn check_stop(&self) -> Result<()> {
        let stopped = self.stop.is_some_and(|stop| stop.load(Ordering::Relaxed));
        anyhow::ensure!(!stopped, "The game's start was stopped.");
        Ok(())
    }

    pub fn from_config(cfg: &'a Settings) -> Self {
        let proton = cfg.playing.proton.as_deref().unwrap_or("");
        let display = PlayDisplay::from_config(cfg);
        Self {
            proton: (!proton.is_empty()).then_some(proton),
            game_gpu: Some(cfg.playing.game_gpu.as_deref().unwrap_or("auto")),
            gamescope: cfg.playing.gamescope.unwrap_or(false),
            gamescope_fullscreen: cfg.playing.gamescope_fullscreen.unwrap_or(false),
            width: display.size.0,
            height: display.size.1,
            refresh: display.refresh,
            ..Self::default()
        }
    }
}

pub struct PlayDisplay {
    pub resolutions: Vec<(u32, u32)>,
    pub size: (u32, u32),
    pub refresh: u32,
    pub native: Option<crate::platform::DisplayMode>,
}

impl PlayDisplay {
    pub const RATES: [u32; 6] = [30, 60, 90, 120, 144, 165];
    const RESOLUTIONS: [(u32, u32); 9] = [
        (1280, 720),
        (1280, 800),
        (1366, 768),
        (1600, 900),
        (1920, 1080),
        (1920, 1200),
        (2560, 1440),
        (2560, 1600),
        (3840, 2160),
    ];

    pub fn from_config(cfg: &Settings) -> Self {
        Self::new(crate::platform::native_display_mode(), cfg)
    }

    fn new(native: Option<crate::platform::DisplayMode>, cfg: &Settings) -> Self {
        let mut resolutions = Self::RESOLUTIONS.to_vec();
        if let Some(native) = native {
            let (width, height) = native.size;
            resolutions.retain(|&(w, h)| w <= width && h <= height);
            if !resolutions.contains(&native.size) {
                resolutions.push(native.size);
            }
        }
        let saved = |value: Option<i64>, default: u32| {
            value
                .and_then(|value| u32::try_from(value).ok())
                .filter(|&value| value > 0)
                .unwrap_or(default)
        };
        let width = saved(cfg.playing.launch_width, 1280);
        let height = saved(cfg.playing.launch_height, 720);
        let size = resolutions
            .iter()
            .copied()
            .min_by_key(|&(w, h)| {
                u128::from(width.abs_diff(w)).pow(2) + u128::from(height.abs_diff(h)).pow(2)
            })
            .expect("the resolution list includes the native mode or all presets");
        let refresh = saved(
            cfg.playing.launch_refresh,
            native.map_or(60, |mode| mode.refresh),
        );
        let refresh = Self::RATES
            .into_iter()
            .min_by_key(|rate| rate.abs_diff(refresh))
            .expect("there are frame rate presets");
        Self {
            resolutions,
            size,
            refresh,
            native,
        }
    }
}

pub fn require_playable(dir: &Path) -> Result<String> {
    #[cfg(target_os = "linux")]
    return crate::platform::linux::launch_executable(dir).map(|exe| exe.name);
    #[cfg(target_os = "windows")]
    crate::platform::choose_exe(dir).map_err(|error| match error {
        crate::platform::ExeChoiceError::Missing => anyhow!(
            "Play requires a Windows .exe or a native Linux build. No playable executable found in {}.{}",
            crate::platform::shown_path(dir),
            crate::platform::macos_release_note(dir)
        ),
        ambiguous => anyhow!("Cannot start the game in {}: {ambiguous}", crate::platform::shown_path(dir)),
    })
}

fn unity_launch_game(copy: &Path, original: &Path) -> Result<Option<crate::detect::Game>> {
    if let Some(mut game) = unity::detect(copy) {
        game.path = original.to_owned();
        return Ok(Some(game));
    }
    if crate::workdir::is_unity_copy(copy)? {
        anyhow::bail!(
            "{}",
            unity::refusal(copy).unwrap_or_else(|| "The Unity working copy cannot start.".into())
        );
    }
    Ok(None)
}

fn unity_play_info(copy: &Path, game: &crate::detect::Game) -> String {
    // Use the running release's identity for both Proton saves and Player.log.
    unity::save_identity::info(copy, Path::new(&game.data_base))
        .unwrap_or_default()
        .unwrap_or_default()
}

/// The game can be absent from disk while its managed copy is still playable.
pub fn detect_play_original(path: &Path, target: &str) -> Result<crate::detect::Game> {
    let detected = crate::detect::Game::detect(&path.to_string_lossy());
    if detected
        .as_ref()
        .is_ok_and(|game| game.engine == EngineKind::Unity)
    {
        return detected;
    }
    let copy = crate::workdir::copy_path_for(path, target);
    if crate::workdir::has_target_copy(&copy, path, target) {
        let source = crate::workdir::read_source(&copy)?
            .context("The working copy lost its source marker.")?;
        if let Some(game) = unity_launch_game(&copy, &source.original)? {
            return Ok(game);
        }
    }
    detected
}

/// Resolve an original through its selected target. An explicit copy path
/// still works, and its marker is authoritative when it records a target.
pub fn select_launch_copy(
    path: &str,
    target: Option<&str>,
    configured_target: &str,
    log: &mut dyn FnMut(&str),
) -> Result<PathBuf> {
    select_launch_copy_with_check(path, target, false, configured_target, log)
}

pub fn select_launch_copy_with_check(
    path: &str,
    target: Option<&str>,
    check: bool,
    configured_target: &str,
    log: &mut dyn FnMut(&str),
) -> Result<PathBuf> {
    use crate::{detect::Game, workdir};

    let given = PathBuf::from(path);
    let selected = target.unwrap_or(configured_target);
    let source = workdir::read_source(&given)?;
    let managed = given
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .is_some_and(|parent| {
            workdir::copies_dir()
                .canonicalize()
                .is_ok_and(|copies| parent == copies)
        });
    if let Some(source) = &source {
        if let Some(key) = &source.target {
            if target.is_some() && crate::lang::canonical_lang_key(selected) != *key {
                return Err(anyhow!(
                    "{} is a copy for {key}; pass the original game path to select a different target",
                    given.display()
                ));
            }
            workdir::guard_copy(&given, &source.original)?;
            return Ok(given);
        }
    }

    if let Some(source) = source {
        if managed && target.is_none() {
            workdir::guard_copy(&given, &source.original)?;
            return Ok(given);
        }
        let g = Game::detect(&source.original.to_string_lossy())?;
        return workdir::prepare_with_mode(
            &g,
            selected,
            configured_target,
            workdir::CopyMode::Existing,
            log,
        );
    }

    let copy = workdir::copy_path_for(&given, selected);
    if workdir::has_target_copy(&copy, &given, selected) && workdir::is_unity_copy(&copy)? {
        return Ok(copy);
    }
    let g = detect_play_original(&given, selected)?;
    if g.engine == EngineKind::Unknown {
        if let Some(reason) = unity::refusal(&g.path) {
            return Err(anyhow!(reason));
        }
    }
    unity::check_setting(&g)?;
    require_playable(&g.path)?;
    workdir::prepare_with_mode(
        &g,
        selected,
        configured_target,
        // A copy without translated data has nothing to wait for.
        if check || g.engine.caps().untouched_data {
            workdir::CopyMode::Reuse
        } else {
            workdir::CopyMode::Existing
        },
        log,
    )
}

/// Launch in a separate process group so the game outlives the CLI.
pub fn launch(wd: &Path, opts: &LaunchOptions, log: &mut dyn FnMut(&str)) -> Result<GameProcess> {
    Ok(launch_game(wd, opts, None, log)?.process)
}

pub fn launch_game(
    wd: &Path,
    opts: &LaunchOptions,
    capture: Option<&crate::observe::Capture>,
    log: &mut dyn FnMut(&str),
) -> Result<RunningGame> {
    let (opts, fell_back) = without_missing_gamescope(opts, crate::platform::gamescope_installed());
    let refreshed;
    let (wd, current_build) = if opts.diagnostic {
        (wd, false)
    } else {
        let (path, current_build) = crate::workdir::refresh_unity_for_play(wd, log)?;
        refreshed = path;
        (refreshed.as_path(), current_build)
    };
    if needs_preparing(wd) && !unity_loader_failed(wd)? {
        log("Preparing the game for its first start. This can take a few minutes.");
        prepare_first_start(wd, &opts, |opts| {
            launch_game_inner(wd, opts, current_build, None, None, log)
        })?;
    }
    let run = launch_with_gpu_recovery(&opts, log, |opts, log| {
        launch_game_inner(wd, opts, current_build, capture, None, log)
    })?;
    // Said after the launch, since the notice says the game opened.
    if fell_back {
        log(crate::requirements::GAMESCOPE_FALLBACK);
    }
    Ok(run)
}

/// Whether a Unity game's first start has to be made ready. That takes a
/// minute or more and shows nothing, so it happens before the player's start.
pub fn needs_preparing(wd: &Path) -> bool {
    unity::needs_preparing(wd)
}

fn unity_loader_failed(copy: &Path) -> Result<bool> {
    let original = crate::workdir::read_source(copy)?
        .context("The working copy lost its source marker.")?
        .original;
    let game = rpgt_unity::detect(copy)?;
    unity::failures::LoaderBuild::new(&game, &original)?.failed()
}

/// Starts the game until its mod loader is ready, then closes it.
fn prepare_first_start(
    wd: &Path,
    opts: &LaunchOptions,
    launch: impl FnOnce(&LaunchOptions) -> Result<RunningGame>,
) -> Result<()> {
    // An empty full screen would look like a hang.
    let opts = LaunchOptions {
        gamescope: opts.headless && opts.gamescope,
        gamescope_fullscreen: false,
        translator: None,
        ..*opts
    };
    let started = std::time::SystemTime::now();
    let game = launch(&opts)?;
    // On the command line, Ctrl-C must not leave the hidden game running.
    let interrupt = match opts.stop {
        Some(_) => None,
        None => InterruptFlag::install().ok(),
    };
    let interrupted = || interrupt.as_ref().is_some_and(InterruptFlag::is_set);
    let ready = unity::wait_prepared(wd, started, || {
        game.is_running() && !interrupted() && opts.check_stop().is_ok()
    });
    game.stop();
    game.finish()?;
    opts.check_stop()?;
    anyhow::ensure!(!interrupted(), "The game's start was stopped.");
    ready
}

/// The Gamescope setting with no gamescope installed launches a normal
/// window instead of failing. A headless check still needs
/// gamescope and keeps the setting, so it fails with the plain reason.
pub(crate) fn without_missing_gamescope<'a>(
    opts: &LaunchOptions<'a>,
    installed: bool,
) -> (LaunchOptions<'a>, bool) {
    if opts.gamescope && !opts.headless && !installed {
        let opts = LaunchOptions {
            gamescope: false,
            gamescope_fullscreen: false,
            ..*opts
        };
        (opts, true)
    } else {
        (LaunchOptions { ..*opts }, false)
    }
}

fn launch_with_gpu_recovery<'a>(
    opts: &LaunchOptions<'a>,
    log: &mut dyn FnMut(&str),
    mut launch: impl FnMut(&LaunchOptions<'a>, &mut dyn FnMut(&str)) -> Result<RunningGame>,
) -> Result<RunningGame> {
    let run = launch(opts, log)?;
    let Some(gpu) = run.manual_game_gpu.as_deref() else {
        return Ok(run);
    };
    if opts.headless || opts.diagnostic {
        return Ok(run);
    }
    match run.wait_for_webgl_failure() {
        Ok(true) => {}
        Ok(false) => return Ok(run),
        Err(error) => {
            log(&format!("Could not check graphics startup: {error:#}"));
            return Ok(run);
        }
    }
    let message = format!("The game could not start WebGL on {gpu}.");
    let remedy = "Retrying with the desktop's default game GPU.";
    log(&format!("{message} {remedy}"));
    activity::problem(
        Some(&run.activity_game),
        activity::Severity::Warning,
        &message,
        remedy,
    );
    run.stop();
    run.finish()?;
    // Allow one retry and use the desktop default even if a translation
    // would cause Automatic to choose the same GPU again.
    let default = LaunchOptions {
        game_gpu: None,
        translating_gpu: None,
        ..*opts
    };
    launch(&default, log)
}

fn launch_game_inner(
    wd: &Path,
    opts: &LaunchOptions,
    current_build: bool,
    capture: Option<&crate::observe::Capture>,
    explorer: Option<&str>,
    log: &mut dyn FnMut(&str),
) -> Result<RunningGame> {
    if !wd.is_dir() {
        return Err(anyhow!(
            "working copy not found: {} (run `rpgt inject` first)",
            wd.display()
        ));
    }
    let crate::platform::LaunchCommand {
        mut cmd,
        exe,
        label,
        manual_game_gpu,
        prefix,
        proton,
        proton_program,
        nw_storage,
        wineserver,
        fontconfig,
    } = crate::platform::launch_command(wd, opts)?;

    let source = crate::workdir::read_source(wd)?
        .context("Play requires a working copy with a source marker. Run rpgt inject first.")?;
    crate::workdir::guard_copy(wd, &source.original)?;
    let run = format!(
        "{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    );
    let nested = opts.gamescope || opts.headless;
    let session =
        crate::platform::GameSession::start(wd, &run, &exe, prefix.is_some(), wineserver, nested)?;
    #[cfg(target_os = "linux")]
    if prefix.is_none() {
        crate::platform::linux::make_executable(wd, Path::new(&exe))?;
    }
    // The diagnostics copy is aliased before its sandbox starts, where the
    // original is still visible; every other copy is checked here.
    let copied_unity = unity_launch_game(wd, &source.original)?;
    if !opts.diagnostic {
        if let Some(game) = &copied_unity {
            if source.original.is_dir() {
                crate::workdir::alias_unicode_names(game, wd, &source.original, log)?;
            }
        } else {
            crate::workdir::alias_launch_copy(wd, &source.original, log)?;
        }
    }
    // The previous monitor may be stopping after its game released Play.
    // Serialize plugin-list and token edits before starting the process.
    let capture_edit = crate::observe::lock_capture_edit(wd)?;
    let mut has_boot_guard = false;
    let mut unity = None;
    let mut unity_info = None;
    let game = match copied_unity {
        Some(game) => Some(game),
        None if source.original.is_dir() => Some(crate::detect::Game::detect(
            &source.original.to_string_lossy(),
        )?),
        None => None,
    };
    let activity_game = if let Some(game) = game {
        if crate::engine::data_for(&game).can_scan(&game) {
            if let Some(runtime) = crate::engine::runtime_for(&game) {
                runtime.install_boot_guard(&game, wd)?;
            }
            has_boot_guard = game.engine != EngineKind::Unity;
            if !has_boot_guard {
                #[cfg(target_os = "windows")]
                crate::platform::backup_unity_saves(
                    &game.path,
                    wd,
                    Path::new(&game.data_base),
                    false,
                    log,
                );
                let info = unity_play_info(wd, &game);
                match unity::session::Session::start(&game, wd, opts.translator, opts.stop, log)? {
                    unity::session::Play::Translated(session, launch, build) => {
                        if prefix.is_some() {
                            let overrides =
                                cmd.get_envs().find(|(name, _)| *name == "WINEDLLOVERRIDES");
                            let overrides = match overrides {
                                Some((_, value)) => value.map(ToOwned::to_owned),
                                None => std::env::var_os("WINEDLLOVERRIDES"),
                            };
                            let overrides = overrides.unwrap_or_default();
                            cmd.env(
                                "WINEDLLOVERRIDES",
                                launch.wine_dll_overrides(&overrides.to_string_lossy()),
                            );
                        }
                        for name in launch.remove_env {
                            cmd.env_remove(name);
                        }
                        unity = Some((session, build));
                    }
                    unity::session::Play::Plain(reason) => {
                        log(reason);
                        activity::problem(
                            Some(&GameRef::from(&game)),
                            activity::Severity::Warning,
                            reason,
                            "",
                        );
                    }
                }
                unity_info = Some((game.path.clone(), info));
            }
            if explorer.is_some() {
                crate::engine::mvmz::explorer::install(&game, wd, true)?;
            }
            crate::engine::mvmz::retired_patches::remove_logged(&game, wd, log);
        }
        GameRef::from(&game)
    } else {
        GameRef {
            title: source
                .original
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            path: source.original,
        }
    };
    if let Some(capture) = capture {
        capture.activate(wd)?;
    } else {
        crate::observe::disable_stale_plugin(wd, log);
    }
    drop(capture_edit);
    if nw_storage {
        crate::platform::browser::initialize_existing(wd, log)?;
        crate::platform::browser::isolate_manifest(wd)?;
    }
    if fontconfig {
        crate::platform::install_font_config(wd, log)?;
    }
    if let Some(prefix) = &prefix {
        std::fs::create_dir_all(prefix)?;
    }
    if let (Some((original, info)), Some(proton)) = (&unity_info, &proton_program) {
        let command = (proton.as_path(), &cmd);
        if let Err(error) = crate::platform::bring_unity_saves(original, wd, info, command, log) {
            #[cfg(target_os = "linux")]
            if crate::platform::unity_replacement_pending(wd)? {
                return Err(error).context("The original Proton saves could not be restored. The previous saves are backed up.");
            }
            activity::problem(
                Some(&activity_game),
                activity::Severity::Warning,
                &format!("The game's earlier saves were not copied: {error:#}"),
                "The game starts without them. The original saves are unchanged.",
            );
        }
    }
    if let Some((original, _)) = &unity_info {
        crate::platform::steam::identify(
            &mut cmd,
            original,
            wd,
            &wd.join(&exe),
            current_build,
            log,
        );
    }
    opts.check_stop()?;
    crate::platform::verify_write(wd, Path::new("translator_launch.log"))?;
    let log_path = crate::game_store::copy_path(wd, crate::game_store::LAUNCH_LOG);
    let mut logf = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .with_context(|| format!("cannot write {}", log_path.display()))?;
    writeln!(
        logf,
        "\n===== launch: {exe} with {} at {} [v1] =====",
        label,
        chrono::Utc::now().to_rfc3339()
    )?;
    logf.flush()?;

    crate::platform::verify_write(wd, Path::new(GAME_ERRORS))?;
    let error_path = crate::game_store::copy_path(wd, GAME_ERRORS);
    append_event(
        &error_path,
        &run,
        "start",
        serde_json::json!({"managed": true}),
    )?;
    if unity_info.is_some() {
        // No scene is watched in a Unity game: it has started, or it crashes.
        append_event(&error_path, &run, "unwatched", serde_json::json!({}))?;
    }
    let capture_output = (crate::config::try_load_config()?)
        .diagnostics
        .trace_api
        .unwrap_or(false);
    let proton_logs = if prefix.is_some()
        && std::env::var_os("PROTON_LOG").is_some_and(|value| !value.is_empty() && value != "0")
    {
        let relative = crate::game_store::proton_logs(Path::new(""), &run);
        crate::platform::verify_write(wd, &relative)?;
        let dir = wd.join(&relative);
        std::fs::create_dir_all(dir.parent().context("Proton log directory has no parent")?)?;
        std::fs::create_dir(&dir)?;
        cmd.env("PROTON_LOG_DIR", dir.canonicalize()?);
        Some((dir, relative))
    } else {
        None
    };
    let under_proton = prefix.is_some();
    let mut read_stderr = None;
    if under_proton || capture_output || opts.diagnostic {
        let (writer, reader) =
            crate::platform::game_stderr(&crate::game_store::stderr_path(wd, &run))?;
        cmd.stderr(Stdio::from(writer));
        read_stderr = Some(reader);
    } else {
        cmd.stderr(Stdio::null());
    }
    if capture_output {
        cmd.stdout(Stdio::from(logf.try_clone()?));
    } else {
        cmd.stdout(Stdio::null());
    }
    cmd.stdin(Stdio::null())
        .env(RUN_ENV, &run)
        .env(
            "RPGMRT_BOOT_CHECK",
            if opts.headless && explorer.is_none() {
                "1"
            } else {
                "0"
            },
        )
        .env_remove("RPGMRT_EXPLORER");
    if let Some(explorer) = explorer {
        cmd.env("RPGMRT_EXPLORER", explorer);
    }

    cmd.env_remove(crate::observe::CAPTURE_ENV);
    cmd.env_remove("RPGMRT_DIAGNOSTIC");
    if opts.diagnostic {
        cmd.env("RPGMRT_DIAGNOSTIC", "1");
    }
    if let Some(capture) = capture {
        cmd.env(crate::observe::CAPTURE_ENV, capture.token());
    }

    let check = opts.headless;
    let diagnostic = opts.diagnostic;
    let errors = error_path.clone();
    let run_id = run.clone();
    let (unity, failures) = match (unity, &unity_info) {
        (Some((session, build)), Some((_, info))) => {
            let watch =
                unity::failures::Watch::new(wd, info, session.asked.clone()).track_loader(build);
            (
                Some(session),
                Some(std::sync::Arc::new(std::sync::Mutex::new(watch))),
            )
        }
        _ => (None, None),
    };
    let exit_watch = failures.clone();
    let copy = wd.to_owned();
    let unity_info = unity_info.map(|(_, info)| info);
    let on_exit = move |status: std::io::Result<std::process::ExitStatus>, stopped| {
        if let Some(watch) = exit_watch {
            if let Ok(mut watch) = watch.lock() {
                watch.finish();
            }
        }
        if let Some(info) = unity_info {
            // Read again before the next start if this fails.
            let _ = crate::platform::note_unity_saves(&copy, &info);
        }
        let result = {
            let mut bytes = Vec::new();
            let mut captured_bytes = 0;
            let mut seen = HashSet::new();
            let mut proton_log = Vec::new();
            let mut stderr_tail = None;
            let diagnostics = (|| -> Result<()> {
                if let Some(stderr) = &mut read_stderr {
                    let size = stderr.metadata()?.len();
                    captured_bytes = size.min(64 * 1024);
                    if capture_output {
                        Read::by_ref(stderr)
                            .take(captured_bytes)
                            .read_to_end(&mut bytes)?;
                        logf.write_all(&bytes)?;
                        stderr.rewind()?;
                    }
                    if diagnostic {
                        // Keep the last 64 KiB for a run that fails to start.
                        let mut tail = Vec::new();
                        stderr.seek(std::io::SeekFrom::Start(size.saturating_sub(64 * 1024)))?;
                        Read::by_ref(stderr)
                            .take(64 * 1024)
                            .read_to_end(&mut tail)?;
                        stderr_tail = Some(crate::diagnostics::error_lines(
                            &String::from_utf8_lossy(&tail),
                        ));
                        stderr.rewind()?;
                    }
                    if under_proton {
                        // Scan only the bytes present at the end of the launch.
                        record_wine_errors(stderr.take(size), &errors, &run_id, &mut seen)?;
                    }
                }
                if let Some((dir, relative)) = proton_logs {
                    for entry in std::fs::read_dir(dir)? {
                        let entry = entry?;
                        let name = entry.file_name();
                        let name = name.to_string_lossy();
                        if !entry.file_type()?.is_file()
                            || !name.starts_with("steam-")
                            || !name.ends_with(".log")
                        {
                            continue;
                        }
                        let result = (|| -> Result<()> {
                            let file = std::fs::File::open(entry.path())?;
                            let size = file.metadata()?.len();
                            record_wine_errors(file.take(size), &errors, &run_id, &mut seen)
                        })();
                        if capture_output {
                            proton_log.push(relative.join(entry.file_name()));
                        } else {
                            // PROTON_LOG can contain the same raw output as stderr.
                            std::fs::remove_file(entry.path())?;
                        }
                        if let Err(error) = result {
                            eprintln!("could not read Proton diagnostics: {error:#}");
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = diagnostics {
                eprintln!("could not read game process diagnostics: {error:#}");
            }
            let (kind, message, code, signal) = match status {
                Ok(status)
                    if stopped
                        || status.success()
                        || nested && crate::platform::is_game_close_signal(status) =>
                {
                    (
                        "exit",
                        match (stopped, check) {
                            (true, true) => "Boot check ended the game",
                            (true, _) => "Game stopped",
                            _ => "Game exited",
                        }
                        .into(),
                        status.code(),
                        None,
                    )
                }
                Ok(status) => (
                    "crash",
                    format!("Game process exited with {status}"),
                    status.code(),
                    crate::platform::exit_signal(status),
                ),
                Err(error) => (
                    "crash",
                    format!("Could not wait for the game: {error}"),
                    None,
                    None,
                ),
            };
            let output = capture_output.then(|| String::from_utf8_lossy(&bytes).into_owned());
            append_event(
                &errors,
                &run_id,
                kind,
                serde_json::json!({
                    "message": message, "code": code, "signal": signal, "stderr": output,
                    "stderr_bytes_captured": captured_bytes, "proton_logs": proton_log,
                    "stderr_tail": stderr_tail,
                }),
            )
        };
        if let Err(error) = result {
            eprintln!("could not record game exit: {error:#}");
        }
    };
    let process = GameProcess::spawn(
        &mut cmd,
        opts.headless || opts.diagnostic,
        Some(session),
        on_exit,
    );
    let process = match process {
        Ok(process) => process,
        Err(error) => {
            append_event(
                &error_path,
                &run,
                "crash",
                serde_json::json!({
                    "message": format!("Could not start game: {error}")
                }),
            )?;
            return Err(error).with_context(|| format!("could not start {exe} with {label}"));
        }
    };
    let pid = process.pid();

    crate::telemetry::log_pipeline_event(
        "game_launch",
        Some(&wd.to_string_lossy()),
        None,
        None,
        Some(serde_json::json!({
            "proton": proton,
            "exe": exe,
            "pid": pid,
            "gamescope": opts.gamescope,
        })),
        None,
        true,
        None,
    );

    log(&format!("Launched {exe} with {} (pid {pid})", label));
    log(&format!("Game log: {}", log_path.display()));
    if let Some(prefix) = prefix {
        log(&format!("Proton data directory: {}", prefix.display()));
    }
    crate::game_store::resume_live(wd);
    Ok(RunningGame {
        process,
        activity_game,
        errors: error_path,
        run,
        started: Instant::now(),
        emitted: HashSet::new(),
        manual_game_gpu: manual_game_gpu.filter(|_| has_boot_guard),
        link_problems: None,
        unity,
        failures,
    })
}

pub use crate::game_store::GAME_ERRORS;
pub(crate) const RUN_ENV: &str = "RPGMRT_BOOT_RUN";
const BOOT_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, serde::Deserialize)]
struct GameEvent {
    v: u32,
    run: String,
    kind: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    scene: String,
    #[serde(default)]
    at: String,
    dialog: Option<String>,
    answer: Option<serde_json::Value>,
    repeat: Option<u32>,
}

pub struct ReportedNotice {
    pub notice: GameNotice,
    dialog_open: bool,
}

impl GameEvent {
    fn into_notice(self) -> Option<ReportedNotice> {
        let kind = match self.kind.as_str() {
            "alert" => GameNoticeKind::Alert,
            "confirm" => GameNoticeKind::Confirm,
            "prompt" => GameNoticeKind::Prompt,
            "beforeunload" => GameNoticeKind::BeforeUnload,
            "console_warn" => GameNoticeKind::ConsoleWarn,
            "console_error" => GameNoticeKind::ConsoleError,
            "engine_error" => GameNoticeKind::EngineError,
            "node_exception" => GameNoticeKind::NodeException,
            "wine_error" => GameNoticeKind::WineError,
            "wine_exception" => GameNoticeKind::WineException,
            _ => return None,
        };
        Some(ReportedNotice {
            notice: GameNotice {
                kind,
                message: self.message,
                path: self.path,
                scene: self.scene,
                at: self.at,
                answer: None,
                repeat: self.repeat,
            },
            dialog_open: self.dialog.is_some(),
        })
    }
}

#[derive(Default)]
pub struct BootReport {
    /// The engine has no scene to watch.
    pub unwatched: bool,
    pub title_started: bool,
    pub(crate) menu_complete: bool,
    /// The game had turned its main menu off, so the check did not open it.
    pub(crate) menu_off: bool,
    pub problems: Vec<String>,
    /// What went wrong, in one sentence.
    failure: Option<&'static str>,
    pub notices: Vec<ReportedNotice>,
}

type UnityWatch = std::sync::Arc<std::sync::Mutex<unity::failures::Watch>>;

impl BootReport {
    fn add_failure(&mut self, watch: Option<&UnityWatch>) {
        if let Some(failure) = watch
            .and_then(|watch| watch.lock().ok())
            .and_then(|mut watch| watch.check())
        {
            self.failure = Some(failure.sentence);
            self.problems.push(failure.details);
        }
    }

    fn webgl_unsupported_at_startup(&self) -> bool {
        !self.title_started
            && self.notices.iter().any(|entry| {
                entry.notice.kind == GameNoticeKind::EngineError
                    && entry.notice.message.lines().any(|line| {
                        line.trim().trim_end_matches('.') == "Your browser does not support WebGL"
                    })
            })
    }

    fn record_activity(
        &self,
        game: &GameRef,
        copy: &Path,
        emitted: &mut HashSet<usize>,
        finished: bool,
    ) {
        for (index, entry) in self.notices.iter().enumerate() {
            if (finished || !entry.dialog_open || entry.notice.kind == GameNoticeKind::Alert)
                && emitted.insert(index)
            {
                activity::game_notice(game, copy, &entry.notice);
            }
        }
    }

    fn blocked_on_popup(&self) -> bool {
        !self.title_started && self.has_open_popup()
    }

    fn has_open_popup(&self) -> bool {
        self.notices.iter().any(|entry| entry.dialog_open)
    }

    pub fn has_errors(&self) -> bool {
        !self.problems.is_empty()
            || self
                .notices
                .iter()
                .any(|entry| entry.notice.kind.is_error())
    }

    fn has_blocking_error(&self) -> bool {
        !self.problems.is_empty()
            || self.notices.iter().any(|entry| {
                let kind = entry.notice.kind;
                kind.is_error() && kind != GameNoticeKind::ConsoleError
            })
    }

    pub fn summary(&self) -> String {
        let errors = self.problems.len()
            + self
                .notices
                .iter()
                .filter(|entry| entry.notice.kind.is_error())
                .count();
        if let Some(failure) = self.failure {
            failure.into()
        } else if errors == 0 {
            if self.unwatched {
                "The game ran without reporting an error.".into()
            } else if self.menu_off {
                "The game reached its first playable scene without reporting an error. It has the main menu turned off, so the menu was not opened.".into()
            } else if self.menu_complete {
                "The game opened the main menu, checked its direct scene commands, and returned without reporting an error.".into()
            } else {
                "The game reached its first playable scene without reporting an error.".into()
            }
        } else {
            format!(
                "The game reported {} error{} during play.",
                errors,
                if errors == 1 { "" } else { "s" }
            )
        }
    }
}

fn append_event(path: &Path, run: &str, kind: &str, fields: serde_json::Value) -> Result<()> {
    let mut fields = fields
        .as_object()
        .context("game event must be an object")?
        .clone();
    fields.insert("v".into(), 1.into());
    fields.insert("run".into(), run.into());
    fields.insert("kind".into(), kind.into());
    fields.insert("at".into(), chrono::Utc::now().to_rfc3339().into());
    let mut line = serde_json::to_vec(&fields)?;
    line.push(b'\n');
    let mut log = OpenOptions::new()
        .read(kind == "start")
        .create(kind == "start")
        .append(true)
        .open(path)?;
    if kind == "start" && log.metadata()?.len() > 0 {
        // This launch holds the copy lease. Keep an interrupted record intact
        // and put the new run on its own line before starting any writers.
        log.seek(std::io::SeekFrom::End(-1))?;
        let mut last = [0];
        log.read_exact(&mut last)?;
        if last[0] != b'\n' {
            line.insert(0, b'\n');
        }
    }
    log.write_all(&line)?;
    Ok(())
}

fn record_wine_errors(
    reader: impl Read,
    path: &Path,
    run: &str,
    seen: &mut HashSet<String>,
) -> Result<()> {
    static WINE_LINE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^\s*(?:[0-9A-Fa-f]+(?:\.[0-9]+)?:)*\s*(err:|wine:\s+Unhandled exception\b)",
        )
        .expect("fixed Wine diagnostic pattern")
    });
    let mut reader = BufReader::new(reader);
    let mut bytes = Vec::new();
    while reader.read_until(b'\n', &mut bytes)? != 0 {
        let line = String::from_utf8_lossy(&bytes);
        let line = line.trim_end_matches(['\r', '\n']);
        if let Some(class) = WINE_LINE.captures(line).and_then(|matches| matches.get(1)) {
            // The same line may occur in stderr and the Proton log, with
            // different Wine time and thread prefixes.
            if seen.insert(line[class.start()..].to_owned()) {
                let kind = if class.as_str() == "err:" {
                    "wine_error"
                } else {
                    "wine_exception"
                };
                append_event(path, run, kind, serde_json::json!({"message": line}))?;
            }
        }
        bytes.clear();
    }
    Ok(())
}

fn report(path: &Path, run: &str, finished: bool) -> Result<BootReport> {
    let mut result = BootReport::default();
    let mut ended = false;
    let mut dialogs = HashMap::new();
    let file = std::fs::File::open(path)
        .with_context(|| format!("reading the game error log {}", path.display()))?;
    let mut current = false;
    for line in BufReader::new(file).split(b'\n') {
        let line = line?;
        let entry: GameEvent = match serde_json::from_slice(&line) {
            Ok(entry) => entry,
            // A concurrent writer can have a partial last record, and a
            // past run may have left a torn record before this run began.
            Err(_) if !finished || !current || ended => continue,
            Err(error) => return Err(error).context("invalid game error log entry"),
        };
        if entry.run != run {
            continue;
        }
        current = true;
        anyhow::ensure!(entry.v == 1, "unsupported game error record v{}", entry.v);
        ended |= matches!(entry.kind.as_str(), "exit" | "crash");
        if entry.kind == "boot" {
            result.title_started = true;
        } else if entry.kind == "menu-complete" {
            result.menu_complete = true;
        } else if entry.kind == "unwatched" {
            result.title_started = true;
            result.menu_complete = true;
            result.unwatched = true;
        } else if entry.kind == "menu-off" {
            // Nothing for the check to open: the scene check is complete.
            result.menu_complete = true;
            result.menu_off = true;
        } else if entry.kind == "dialog_closed" {
            if let Some(index) = entry.dialog.and_then(|id| dialogs.remove(&id)) {
                let row: &mut ReportedNotice = &mut result.notices[index];
                let answer = entry.answer.unwrap_or(serde_json::Value::Null);
                row.notice.answer = match row.notice.kind {
                    GameNoticeKind::Confirm => answer.as_bool().map(GameAnswer::Confirm),
                    GameNoticeKind::Prompt => {
                        Some(GameAnswer::Prompt(answer.as_str().map(str::to_owned)))
                    }
                    _ => None,
                };
                row.dialog_open = false;
            }
        } else if matches!(entry.kind.as_str(), "resource" | "error" | "crash") {
            let text = if entry.path.is_empty() {
                entry.message
            } else {
                format!("{} ({})", entry.message, entry.path)
            };
            if !result.problems.contains(&text) {
                result.problems.push(text);
            }
        } else {
            let dialog = entry.dialog.clone();
            if let Some(notice) = entry.into_notice() {
                if let Some(id) = dialog {
                    dialogs.insert(id, result.notices.len());
                }
                result.notices.push(notice);
            }
        }
    }
    if finished && !ended {
        result
            .problems
            .push("Could not record how the game process exited.".into());
    }
    if finished && !result.title_started && !result.blocked_on_popup() {
        result
            .problems
            .push("The game did not reach its first playable scene.".into());
    }
    Ok(result)
}

/// The offset of a Play session is identified by a unique run token, including
/// when two targets launch at once or a copy has previously crashed.
pub struct RunningGame {
    process: GameProcess,
    activity_game: GameRef,
    errors: PathBuf,
    run: String,
    started: Instant,
    emitted: HashSet<usize>,
    manual_game_gpu: Option<String>,
    /// What the after-session link check found, once the game has exited.
    link_problems: Option<Vec<String>>,
    /// Answers a Unity game until it exits.
    unity: Option<Box<unity::session::Session>>,
    failures: Option<UnityWatch>,
}

impl RunningGame {
    fn after_session(found: &mut Option<Vec<String>>, errors: &Path, report: &mut BootReport) {
        let copy = errors.parent().expect("the game log lives in a copy");
        let problems =
            found.get_or_insert_with(|| crate::workdir::report_links_after_session(copy));
        report.problems.extend(problems.iter().cloned());
    }

    fn wait_for_webgl_failure(&self) -> Result<bool> {
        let deadline = self.started + Duration::from_secs(20);
        loop {
            let current = report(&self.errors, &self.run, false)?;
            if current.webgl_unsupported_at_startup() {
                return Ok(true);
            }
            if current.title_started || !self.is_running() || Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn live_progress(&self) -> Option<crate::pipeline::LiveProgress> {
        self.unity.as_ref().map(|session| session.live_progress())
    }

    pub fn copy(&self) -> &Path {
        self.errors.parent().expect("the game log lives in a copy")
    }

    pub fn pid(&self) -> u32 {
        self.process.pid()
    }

    pub fn is_running(&self) -> bool {
        self.process.is_running()
    }

    pub fn stop(&self) {
        self.process.stop();
    }

    pub fn report(&mut self) -> Result<BootReport> {
        let running = self.is_running();
        let mut report = report(&self.errors, &self.run, !running)?;
        report.add_failure(self.failures.as_ref());
        if !running {
            self.unity = None;
            Self::after_session(&mut self.link_problems, &self.errors, &mut report);
        }
        let copy = self.errors.parent().expect("the game log lives in a copy");
        report.record_activity(&self.activity_game, copy, &mut self.emitted, !running);
        if running
            && !report.title_started
            && !report.blocked_on_popup()
            && self.started.elapsed() >= BOOT_TIMEOUT
        {
            report
                .problems
                .push("The game did not reach its first playable scene.".into());
        }
        Ok(report)
    }

    fn finish(mut self) -> Result<BootReport> {
        // It has to see when the game's logs stop.
        while let Some(watch) = self.failures.as_ref().filter(|_| self.process.is_running()) {
            if let Ok(mut watch) = watch.lock() {
                watch.check();
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        self.process.wait()?;
        self.unity = None;
        let mut report = report(&self.errors, &self.run, true)?;
        report.add_failure(self.failures.as_ref());
        Self::after_session(&mut self.link_problems, &self.errors, &mut report);
        let copy = self.errors.parent().expect("the game log lives in a copy");
        report.record_activity(&self.activity_game, copy, &mut self.emitted, true);
        Ok(report)
    }

    pub(crate) fn check(mut self, seconds: u64) -> Result<BootReport> {
        let interrupt = match InterruptFlag::install() {
            Ok(interrupt) => interrupt,
            Err(error) => {
                self.process.stop();
                self.process.wait()?;
                return Err(error);
            }
        };
        let deadline = self.started + BOOT_TIMEOUT;
        let settle = Duration::from_secs(seconds);
        let mut menu_done_at = None;
        let mut completed = false;
        while self.is_running() {
            let now = Instant::now();
            if interrupt.is_set() || menu_done_at.is_none() && now >= deadline {
                self.process.stop();
                break;
            }
            let current = match self.report() {
                Ok(current) => current,
                Err(error) => {
                    self.process.stop();
                    self.process.wait()?;
                    return Err(error);
                }
            };
            // A plugin can catch an error, log it, and continue the game.
            // Keep recording it, but let the scene checks establish whether
            // startup actually failed.
            if current.has_blocking_error() {
                self.process.stop();
                break;
            }
            if current.menu_complete {
                let began = *menu_done_at.get_or_insert(now);
                if now.duration_since(began) >= settle {
                    completed = true;
                    self.process.stop();
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        let mut result = self.finish()?;
        if !completed
            && result.title_started
            && !result.has_errors()
            && (result.menu_complete || !result.has_open_popup())
        {
            result.problems.push(if result.menu_complete {
                "The boot check ended before the requested observation period.".into()
            } else {
                "The game did not complete the main menu check.".into()
            });
        }
        Ok(result)
    }
}

pub fn play_cli(
    copy: &Path,
    opts: &LaunchOptions<'_>,
    seconds: Option<u64>,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let process = launch_game(copy, opts, None, log)?;
    let game = process.activity_game.clone();
    let report = if let Some(seconds) = seconds {
        process.check(seconds)
    } else {
        process.finish()
    };
    if let Err(error) = &report {
        crate::activity::game_boot_problems(
            &game,
            copy,
            &BootReport {
                problems: vec![format!("Could not read the game error log: {error:#}")],
                ..Default::default()
            },
        );
    }
    let report = report?;
    crate::activity::game_boot_problems(&game, copy, &report);
    let blocked = seconds.is_some() && report.has_open_popup() && !report.menu_complete;
    if (report.blocked_on_popup() || blocked) && !report.has_errors() {
        if report.title_started {
            log("A game popup was still open before the menu check completed.");
        } else {
            log("A game popup was still open before the first playable scene.");
        }
    } else {
        log(&report.summary());
    }
    if report.title_started && report.has_errors() {
        log("The game reached its first playable scene.");
    }
    for problem in &report.problems {
        log(&format!("  {problem}"));
    }
    let kinds: std::collections::BTreeSet<_> = report
        .notices
        .iter()
        .map(|entry| entry.notice.kind)
        .filter(|kind| kind.is_error())
        .collect();
    for kind in kinds {
        log(&format!("  {kind} recorded in the working copy."));
    }
    let popups = report
        .notices
        .iter()
        .filter(|entry| !entry.notice.kind.is_error())
        .count();
    if popups > 0 {
        log(&format!("Game popups and warnings recorded: {popups}"));
    }
    anyhow::ensure!(
        !blocked || report.has_errors(),
        "game boot check blocked by an open popup"
    );
    anyhow::ensure!(
        seconds.is_none() || !report.has_errors(),
        "game boot check failed"
    );
    Ok(())
}

#[cfg(test)]
mod tests;
