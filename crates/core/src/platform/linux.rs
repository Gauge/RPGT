//! Linux platform layer for game launches, Proton discovery, and session cleanup.
//!
//! Owns `find_protons`, `game_command`, `spawn_game`, `wait_game`, `InterruptFlag`,
//! and Linux-specific gamescope, execstack, fontconfig, and isolation helpers.
//! Docs: `docs/platforms.md`.

mod display;
mod execstack;
mod fontconfig;
mod game_session;
pub(crate) mod runtime;
mod unity_saves;
use super::{browser, LaunchCommand};
use crate::runner::LaunchOptions;
use anyhow::{anyhow, Context, Result};
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};

use super::proton_name;
pub(super) use display::native_display_mode;
pub(crate) use game_session::GameSession;
pub(crate) use unity_saves::{
    bring_unity_saves, note_unity_saves, stage_unity_replacement, unity_data,
    unity_replacement_pending,
};

/// Open both handles before unlinking, so even a detached game cannot leave
/// its raw stderr on disk. Separate opens give the reader its own offset.
pub(crate) fn game_stderr(path: &Path) -> std::io::Result<(fs::File, fs::File)> {
    let writer = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)?;
    let reader = fs::File::open(path);
    fs::remove_file(path)?;
    Ok((writer, reader?))
}

/// Every `Proton*` directory in the standard Steam library locations, best
/// first: stable releases (newest first), then betas, then experimental.
pub fn find_protons() -> Vec<PathBuf> {
    dirs::home_dir().map_or_else(Vec::new, |home| find_protons_in(&steam_roots(&home)))
}

fn find_protons_in(clients: &[PathBuf]) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let mut custom = HashSet::new();
    for client in clients {
        roots.push(client.join("steamapps/common"));
        let tools = client.join("compatibilitytools.d");
        custom.insert(tools.clone());
        roots.push(tools);
        if let Ok(vdf) = fs::read_to_string(client.join("steamapps/libraryfolders.vdf")) {
            roots.extend(steam_libraries(&vdf).map(|library| library.join("steamapps/common")));
        }
    }
    let mut seen = HashSet::new();
    let (mut stable, mut beta, mut experimental) = (Vec::new(), Vec::new(), Vec::new());
    for root in roots {
        let Ok(rd) = std::fs::read_dir(&root) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_string();
            // The `proton` script inside is what makes it runnable; a folder
            // named Proton without it (a download in progress) is not.
            if (!custom.contains(&root) && !name.to_ascii_lowercase().starts_with("proton"))
                || !p.is_dir()
            {
                continue;
            }
            if !p.join("proton").is_file() {
                continue;
            }
            let canon = std::fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
            if !seen.insert(canon.clone()) {
                continue;
            }
            let low = name.to_lowercase();
            if low.contains("experimental") {
                experimental.push(canon);
            } else if low.contains("beta") {
                beta.push(canon);
            } else {
                stable.push(canon);
            }
        }
    }
    for lst in [&mut stable, &mut beta, &mut experimental] {
        lst.sort_by_cached_key(|p| std::cmp::Reverse(version_key(&proton_name(p))));
    }
    let mut all = stable;
    all.extend(beta);
    all.extend(experimental); // least predictable build, tried last
    all
}

/// `(major, minor)` parsed out of a Proton folder name, for ranking:
/// `Proton-9.0`, `Proton 8.2-GE`, `Proton_10` all yield their numbers.
fn version_key(name: &str) -> (u32, u32) {
    let mut numbers = Vec::new();
    let mut current = String::new();
    for c in name.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() {
            current.push(c);
        } else if !current.is_empty() {
            numbers.push(current.parse::<u32>().unwrap_or(0));
            current.clear();
        }
    }
    (
        numbers.first().copied().unwrap_or(0),
        numbers.get(1).copied().unwrap_or(0),
    )
}

/// Resolve `--proton`: a value containing a slash is an explicit install path
/// (Proton-GE and friends often live outside Steam), a bare name is looked up
/// among the installs Steam knows about.
fn resolve_proton(want: &str, scanned: &[PathBuf]) -> Result<PathBuf> {
    if want.contains('/') || want.contains('\\') {
        let p = std::path::absolute(want)?;
        return if p.join("proton").is_file() {
            Ok(p)
        } else {
            Err(anyhow!(
                "{} contains no runnable `proton` script",
                p.display()
            ))
        };
    }
    scanned
        .iter()
        .find(|p| proton_name(p) == want)
        .cloned()
        .ok_or_else(|| {
            anyhow!(
                "Proton version not found: {want}\nAvailable: {}",
                scanned
                    .iter()
                    .map(|p| proton_name(p))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
}

// Only the foreground CLI observer handles Ctrl-C. Its detached game is in
// its own process group, and this flag asks the collector to flush and close.
static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const SIGINT: std::ffi::c_int = 2;

unsafe extern "C" {
    fn signal(sig: std::ffi::c_int, handler: usize) -> usize;
}

extern "C" fn mark_interrupted(_: std::ffi::c_int) {
    INTERRUPTED.store(true, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) struct InterruptFlag {
    previous: usize,
}

impl InterruptFlag {
    pub(crate) fn install() -> Result<Self> {
        INTERRUPTED.store(false, std::sync::atomic::Ordering::Relaxed);
        // The handler only stores a lock-free atomic flag. The previous
        // disposition (including SIG_DFL/SIG_IGN) is restored on scope exit.
        let previous = unsafe { signal(SIGINT, mark_interrupted as *const () as usize) };
        if previous == usize::MAX {
            return Err(std::io::Error::last_os_error()).context("setting up Ctrl-C for observe");
        }
        Ok(Self { previous })
    }

    pub(crate) fn is_set(&self) -> bool {
        INTERRUPTED.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Drop for InterruptFlag {
    fn drop(&mut self) {
        if unsafe { signal(SIGINT, self.previous) } == usize::MAX {
            eprintln!(
                "could not restore Ctrl-C handling: {}",
                std::io::Error::last_os_error()
            );
        }
    }
}

pub(super) fn require_explorer_isolation() -> Result<()> {
    let devices =
        fs::read_to_string("/proc/net/dev").context("checking explorer network isolation")?;
    let names: Vec<_> = devices
        .lines()
        .skip(2)
        .filter_map(|line| line.split_once(':').map(|(name, _)| name.trim()))
        .collect();
    anyhow::ensure!(
        names == ["lo"],
        "the explorer requires a loopback-only network namespace (use tools/explore.sh)"
    );
    Ok(())
}

fn game_gpu(
    hardware: &crate::runtime::Hardware,
    choice: Option<&str>,
    translating: Option<&str>,
    light: bool,
    free_vram: impl FnOnce(&crate::runtime::Gpu) -> Option<u64>,
) -> Option<crate::runtime::Gpu> {
    use crate::runtime::DeviceKind;
    if let Some(id) = choice.filter(|&id| id != "auto") {
        if let Some(gpu) = hardware.gpus.iter().find(|gpu| gpu.matches_identity(id)) {
            return Some(gpu.clone());
        }
        crate::activity::problem(
            None,
            crate::activity::Severity::Warning,
            &format!("The selected game display GPU ({id}) is unavailable."),
            "Using Automatic game display GPU.",
        );
    }
    if !light {
        return None;
    }
    let translator =
        translating.and_then(|id| hardware.gpus.iter().find(|gpu| gpu.matches_identity(id)))?;
    if translator.kind != DeviceKind::Discrete
        || !free_vram(translator).is_some_and(|free| tight_game_vram(free, translator.vram_bytes))
    {
        return None;
    }
    hardware
        .gpus
        .iter()
        .filter(|gpu| {
            gpu.kind == DeviceKind::Integrated
                && gpu.pci_bus.is_some()
                && gpu
                    .backends()
                    .any(|backend| backend == crate::runtime::Backend::Vulkan)
        })
        .max_by_key(|gpu| (gpu.usable_vram(), std::cmp::Reverse(gpu.identity())))
        .cloned()
}

fn tight_game_vram(free: u64, total: Option<u64>) -> bool {
    free < total.map_or(4 << 30, |total| (total / 4).min(4 << 30))
}

fn gpu_pci_model(gpu: &crate::runtime::Gpu) -> Option<String> {
    gpu.pci_ids
        .map(|(vendor, device)| format!("{vendor:04x}:{device:04x}"))
}

fn apply_game_gpu(cmd: &mut Command, gpu: &crate::runtime::Gpu) {
    // Clear an inherited PRIME preference before installing the user's choice.
    for key in [
        "DRI_PRIME",
        "MESA_VK_DEVICE_SELECT",
        "MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE",
        "__NV_PRIME_RENDER_OFFLOAD",
        "__NV_PRIME_RENDER_OFFLOAD_PROVIDER",
        "__GLX_VENDOR_LIBRARY_NAME",
        "__VK_LAYER_NV_optimus",
        "DXVK_FILTER_DEVICE_UUID",
        "DXVK_FILTER_DEVICE_NAME",
    ] {
        cmd.env_remove(key);
    }
    if let Some(pci) = &gpu.pci_bus {
        cmd.env("DRI_PRIME", format!("pci-{}", pci.replace([':', '.'], "_")));
    } else if let Some(model) = gpu_pci_model(gpu) {
        cmd.env("MESA_VK_DEVICE_SELECT", model);
    }
    if gpu.vendor == "NVIDIA" && !uses_nouveau(gpu) {
        cmd.env("__NV_PRIME_RENDER_OFFLOAD", "1")
            .env("__GLX_VENDOR_LIBRARY_NAME", "nvidia");
    }
    if let Some(uuid) = &gpu.vulkan_uuid {
        cmd.env("DXVK_FILTER_DEVICE_UUID", uuid);
    }
}

fn uses_nouveau(gpu: &crate::runtime::Gpu) -> bool {
    gpu.pci_bus
        .as_ref()
        .and_then(|pci| {
            fs::read_link(Path::new("/sys/bus/pci/devices").join(pci).join("driver")).ok()
        })
        .is_some_and(|driver| driver.file_name() == Some(OsStr::new("nouveau")))
}

fn desktop_gamescope_model(opts: &LaunchOptions<'_>) -> Option<String> {
    if opts.headless
        || !opts.gamescope
        || !["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET"]
            .iter()
            .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
        || [
            "DRI_PRIME",
            "MESA_VK_DEVICE_SELECT",
            "__NV_PRIME_RENDER_OFFLOAD",
            "VK_LOADER_DEVICE_SELECT",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
    {
        return None;
    }
    let (vendor, device) = runtime::display_gpu_pci_ids(Path::new("/sys/class/drm"))?;
    Some(format!("{vendor:04x}:{device:04x}"))
}

fn prefer_gamescope_gpu(args: &mut Vec<OsString>, model: Option<&str>) {
    if let Some(model) = model {
        args.extend(["--prefer-vk-device".into(), model.into()]);
    }
}

const NOFILE_TARGET: libc::rlim_t = 65_536;

pub(super) fn raise_nofile_limit() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `limit` is a valid writable `rlimit` struct.
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
            eprintln!(
                "Could not read RLIMIT_NOFILE: {}",
                std::io::Error::last_os_error()
            );
            return;
        }
        let target = if limit.rlim_max == libc::RLIM_INFINITY {
            NOFILE_TARGET
        } else {
            limit.rlim_max.min(NOFILE_TARGET)
        };
        if limit.rlim_cur >= target {
            return;
        }
        limit.rlim_cur = target;
        // SAFETY: `limit` holds a valid soft limit `<= rlim_max`.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) } != 0 {
            eprintln!(
                "Could not raise RLIMIT_NOFILE to {target}: {}",
                std::io::Error::last_os_error()
            );
        }
    });
}

pub(super) fn game_command(wd: &Path, opts: &LaunchOptions<'_>) -> Result<LaunchCommand> {
    let Executable { name: exe, backend } = launch_executable(wd)?;
    let nw_storage = matches!(backend, Backend::Native(_)) || browser::has_nw_app(wd)?;
    let gpu = if opts.game_gpu.is_some_and(|id| id != "auto") || opts.translating_gpu.is_some() {
        let hardware = crate::runtime::Hardware::detect();
        let light = crate::detect::Game::detect(&wd.to_string_lossy())
            .is_ok_and(|game| game.engine.is_mv_mz());
        game_gpu(
            &hardware,
            opts.game_gpu,
            opts.translating_gpu,
            light,
            crate::runtime::Gpu::available_vram,
        )
    } else {
        None
    };
    let gamescope_model = match &gpu {
        Some(gpu) => gpu_pci_model(gpu),
        None => desktop_gamescope_model(opts),
    };
    let manual_game_gpu = opts
        .game_gpu
        .zip(gpu.as_ref())
        .filter(|(id, gpu)| *id != "auto" && gpu.matches_identity(id))
        .map(|(_, gpu)| gpu.name.clone());
    if let Backend::Native(compatibility) = backend {
        let executable = wd.join(&exe);
        let bin_dir = executable.parent().unwrap_or(wd);
        let mut argv = Vec::new();
        if let Some(app) = browser::app_path(bin_dir).or_else(|| browser::app_path(wd)) {
            argv.push(app.into_os_string());
        }
        argv.push(browser::profile_argument(&crate::game_store::copy_path(
            wd,
            browser::PROFILE,
        )));
        if opts.headless || opts.diagnostic {
            argv.push("--mute-audio".into());
        }
        let mut cmd = Command::new(game_program(
            executable.clone(),
            opts,
            gamescope_model.as_deref(),
            &mut argv,
        )?);
        cmd.current_dir(wd).process_group(0).args(argv);
        // Native NW.js already fills gamescope; only Wine draws a caption.
        cmd.env_remove(GAMESCOPE_FILL_ENV);
        if let Some(gpu) = &gpu {
            apply_game_gpu(&mut cmd, gpu);
        }
        if opts.headless || opts.diagnostic {
            mute_test_audio(&mut cmd);
        }
        // An old bundled fontconfig cannot read this system's
        // configuration; a setting of the person's own is kept. The file
        // itself is written by the launcher after the copy is checked.
        let fonts =
            std::env::var_os(fontconfig::ENV).is_none() && fontconfig::needed(wd, &executable);
        if fonts {
            cmd.env(fontconfig::ENV, fontconfig::file(wd));
        }
        if compatibility == execstack::Compatibility::Enable {
            cmd.env(
                "GLIBC_TUNABLES",
                execstack::tunables(std::env::var_os("GLIBC_TUNABLES").as_deref()),
            );
        }
        return Ok(LaunchCommand {
            cmd,
            exe,
            label: game_gpu_label("native Linux build".into(), gpu.as_ref()),
            manual_game_gpu,
            prefix: None,
            proton: None,
            proton_program: None,
            nw_storage,
            wineserver: None,
            fontconfig: fonts,
        });
    }

    let protons = find_protons();
    if protons.is_empty() && opts.proton.is_none() {
        return Err(anyhow!(crate::requirements::NO_PROTON));
    }
    let proton = match opts.proton {
        Some(want) => resolve_proton(want, &protons)?,
        None => protons[0].clone(),
    };
    let proton_bin = proton.join("proton");
    if !proton_bin.is_file() {
        return Err(anyhow!("{} is not executable", proton_bin.display()));
    }

    // Build the command: `proton run <exe>`, optionally nested inside
    // gamescope, which is how Steam itself runs builds that never open a
    // window under a bare display.
    let mut argv: Vec<std::ffi::OsString> = vec!["run".into(), wd.join(&exe).into_os_string()];
    if nw_storage {
        let devices = wd.join(".proton/pfx/dosdevices");
        if devices.is_dir() {
            let drive = devices.join("z:");
            anyhow::ensure!(
                drive
                    .canonicalize()
                    .is_ok_and(|path| path == Path::new("/")),
                "Proton's Z: drive must point to / to use the working copy's NW.js profile"
            );
        }
        let wine_path = |path: &Path| -> Result<PathBuf> {
            let path = path
                .to_str()
                .context("NW.js cannot use a non-Unicode path under Proton")?;
            anyhow::ensure!(
                !path.contains('\\'),
                "NW.js cannot use a folder with a backslash in its name under Proton"
            );
            Ok(PathBuf::from(format!("Z:{}", path.replace('/', "\\"))))
        };
        if let Some(parent) = Path::new(&exe)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            if let Some(app) = browser::app_path(&wd.join(parent)).or_else(|| browser::app_path(wd))
            {
                argv.push(wine_path(&app)?.into_os_string());
            }
        }
        let profile = crate::game_store::copy_path(wd, browser::PROFILE);
        argv.push(browser::profile_argument(&wine_path(&profile)?));
        if opts.headless || opts.diagnostic {
            argv.push("--mute-audio".into());
        }
    }
    let program = game_program(proton_bin, opts, gamescope_model.as_deref(), &mut argv)?;

    let client = dirs::home_dir()
        .map(|home| steam_roots(&home))
        .and_then(|roots| {
            roots
                .iter()
                .find(|root| proton.starts_with(root))
                .cloned()
                .or_else(|| roots.iter().find(|root| root.is_dir()).cloned())
                .or_else(|| roots.into_iter().next())
        })
        .context("no home directory")?;
    let compat = wd.join(".proton");
    let mut cmd = Command::new(program);
    cmd.args(argv)
        .current_dir(wd)
        .env("STEAM_COMPAT_DATA_PATH", &compat)
        .env("STEAM_RUNTIME", "0")
        .env(
            "STEAM_COMPAT_CLIENT_INSTALL_PATH",
            std::env::var_os("STEAM_COMPAT_CLIENT_INSTALL_PATH")
                .unwrap_or_else(|| client.clone().into_os_string()),
        )
        .env(
            "STEAM_COMPAT_LIBRARY_PATHS",
            std::env::var_os("STEAM_COMPAT_LIBRARY_PATHS")
                .unwrap_or_else(|| client.join("steamapps").into_os_string()),
        )
        .process_group(0);
    apply_gamescope_fill(&mut cmd, opts);
    if let Some(gpu) = &gpu {
        apply_game_gpu(&mut cmd, gpu);
    }
    if opts.headless || opts.diagnostic {
        mute_test_audio(&mut cmd);
        cmd.env(
            "WINEDLLOVERRIDES",
            mute_wine_audio(std::env::var_os("WINEDLLOVERRIDES").as_deref()),
        );
    }
    let label = proton_name(&proton);
    Ok(LaunchCommand {
        cmd,
        exe,
        proton: Some(label.clone()),
        proton_program: Some(proton.join("proton")),
        label: game_gpu_label(backend.proton_label(&label), gpu.as_ref()),
        manual_game_gpu,
        prefix: Some(compat),
        nw_storage,
        wineserver: ["files/bin/wineserver", "dist/bin/wineserver"]
            .into_iter()
            .map(|path| proton.join(path))
            .find(|path| path.is_file()),
        fontconfig: false,
    })
}

fn game_gpu_label(label: String, gpu: Option<&crate::runtime::Gpu>) -> String {
    match gpu {
        Some(gpu) => format!("{label} · game GPU {}", gpu.name),
        None => label,
    }
}

fn mute_test_audio(cmd: &mut Command) {
    cmd.env("PULSE_SERVER", "unix:/dev/null")
        .env("PIPEWIRE_REMOTE", "/dev/null")
        .env("ALSA_CONFIG_PATH", "/dev/null");
}

fn mute_wine_audio(existing: Option<&OsStr>) -> OsString {
    let mut updated = Vec::new();
    for clause in existing
        .unwrap_or_default()
        .as_encoded_bytes()
        .split(|u| *u == b';')
    {
        if clause.is_empty() {
            continue;
        }
        let Some(eq) = clause.iter().position(|u| *u == b'=') else {
            updated.extend_from_slice(clause);
            updated.push(b';');
            continue;
        };
        let start = updated.len();
        for name in clause[..eq].split(|u| *u == b',') {
            let trimmed = name.trim_ascii();
            let name_key = trimmed.strip_prefix(b"*").unwrap_or(trimmed);
            if [
                b"winepulse".as_slice(),
                b"winepulse.drv",
                b"winealsa",
                b"winealsa.drv",
            ]
            .iter()
            .any(|driver| name_key.eq_ignore_ascii_case(driver))
            {
                continue;
            }
            if updated.len() > start {
                updated.push(b',');
            }
            updated.extend_from_slice(name);
        }
        if updated.len() > start {
            updated.extend_from_slice(&clause[eq..]);
            updated.push(b';');
        }
    }
    updated.extend_from_slice(b"winepulse.drv=d;winealsa.drv=d");
    OsString::from_vec(updated)
}

pub(super) struct CheckJob;

pub(super) fn spawn_game(cmd: &mut Command, _check: bool) -> Result<(Child, Option<CheckJob>)> {
    Ok((cmd.spawn()?, None))
}

/// Linux tracks the session through [`GameSession`]; there is no job.
pub(super) fn wait_game(
    child: &mut Child,
    stop: &std::sync::atomic::AtomicBool,
    session: Option<&GameSession>,
    _job: Option<&CheckJob>,
) -> (std::io::Result<ExitStatus>, bool) {
    game_session::wait_game(child, stop, session)
}

pub(crate) fn exit_signal(status: ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt as _;
    status.signal()
}

pub(crate) fn is_game_close_signal(status: ExitStatus) -> bool {
    matches!(
        exit_signal(status),
        Some(libc::SIGHUP | libc::SIGINT | libc::SIGTERM)
    )
}

/// Read by the boot guard plugin, which then enters NW.js fullscreen.
pub(crate) const GAMESCOPE_FILL_ENV: &str = "RPGMRT_GAMESCOPE_FILL";

/// Under Proton, Wine draws a Windows caption on the NW.js window, and
/// gamescope then shows that caption above a game that no longer fits its
/// output. Only a windowed gamescope launch asks the game to go fullscreen;
/// plain windowed play and headless checks keep the game's own window.
fn apply_gamescope_fill(cmd: &mut Command, opts: &LaunchOptions<'_>) {
    if opts.gamescope && !opts.headless {
        cmd.env(GAMESCOPE_FILL_ENV, "1");
    } else {
        cmd.env_remove(GAMESCOPE_FILL_ENV);
    }
}

fn game_program(
    program: PathBuf,
    opts: &LaunchOptions<'_>,
    gamescope_model: Option<&str>,
    argv: &mut Vec<std::ffi::OsString>,
) -> Result<PathBuf> {
    if !opts.gamescope && !opts.headless {
        return Ok(program);
    }
    let gamescope = which("gamescope")
        .ok_or_else(|| anyhow!("gamescope is required for this launch but is not on PATH"))?;
    let mut wrapper = Vec::new();
    prefer_gamescope_gpu(&mut wrapper, gamescope_model);
    if opts.headless {
        wrapper.extend(["--backend".into(), "headless".into()]);
    }
    if opts.gamescope_fullscreen && !opts.headless {
        wrapper.push("-f".into());
    }
    wrapper.extend([
        "--force-windows-fullscreen".into(),
        "-S".into(),
        "fit".into(),
        "-w".into(),
        opts.width.to_string().into(),
        "-h".into(),
        opts.height.to_string().into(),
        "-W".into(),
        opts.width.to_string().into(),
        "-H".into(),
        opts.height.to_string().into(),
        "-r".into(),
        opts.refresh.to_string().into(),
        "--".into(),
        program.into_os_string(),
    ]);
    wrapper.append(argv);
    *argv = wrapper;
    Ok(gamescope)
}

pub(crate) fn install_font_config(copy: &Path, log: &mut dyn FnMut(&str)) -> Result<()> {
    fontconfig::install(copy, log).context("writing the game's font configuration")
}

pub(crate) fn make_executable(copy: &Path, relative: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = copy.join(relative);
    let mode = path.metadata()?.permissions().mode();
    if mode & 0o100 == 0 {
        super::verify_write(copy, relative)?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode | 0o100))?;
    }
    Ok(())
}

const EXECSTACK_UNAVAILABLE: &str =
    "the bundled libnode.so requires an executable stack that glibc 2.41 cannot enable";

enum Backend {
    Native(execstack::Compatibility),
    Proton { execstack_fallback: bool },
}

impl Backend {
    fn proton_label(&self, label: &str) -> String {
        if matches!(
            self,
            Self::Proton {
                execstack_fallback: true
            }
        ) {
            format!("{label} (Windows build because {EXECSTACK_UNAVAILABLE})")
        } else {
            label.to_owned()
        }
    }
}

pub(crate) struct Executable {
    pub(crate) name: String,
    backend: Backend,
}

pub(crate) fn launch_executable(dir: &Path) -> Result<Executable> {
    executable_for(dir, execstack::for_bundle)
}

fn executable_for(
    dir: &Path,
    compatibility: impl FnOnce(&Path, &Path) -> std::io::Result<execstack::Compatibility>,
) -> Result<Executable> {
    use super::{
        exe::{self, Format, Inventory},
        ExeChoiceError,
    };
    if let Some(name) = crate::engine::unity::program(dir) {
        return Ok(Executable {
            name,
            backend: Backend::Proton {
                execstack_fallback: false,
            },
        });
    }
    let inventory = std::cell::OnceCell::new();
    let select = |format| {
        inventory
            .get_or_init(|| Inventory::read(dir))
            .as_ref()
            .map_err(Clone::clone)?
            .select(format)
    };
    let native = if dir
        .canonicalize()
        .is_ok_and(|root| exe::legacy_native(&root))
    {
        Ok("nw".to_owned())
    } else {
        select(Format::Linux)
    };
    let mut blocked = false;
    if let Ok(name) = &native {
        let path = dir.join(name);
        let bundle = path.parent().unwrap_or(dir);
        let compatibility =
            compatibility(bundle, dir).context("checking the bundled libnode.so")?;
        blocked = compatibility == execstack::Compatibility::Unavailable;
        if !blocked {
            return Ok(Executable {
                name: name.clone(),
                backend: Backend::Native(compatibility),
            });
        }
    }
    match select(Format::Windows) {
        Ok(name) => Ok(Executable {
            name,
            backend: Backend::Proton {
                execstack_fallback: blocked,
            },
        }),
        Err(error) => {
            if let Err(tie @ ExeChoiceError::NativeAmbiguous(_)) = native {
                return Err(anyhow!("Cannot start the game in {}: {tie}", dir.display()));
            }
            if blocked {
                return Err(anyhow!("Cannot launch the native build because {EXECSTACK_UNAVAILABLE}. Windows fallback: {error}"));
            }
            if error == ExeChoiceError::Missing {
                return Err(anyhow!(
                    "Play requires a Windows .exe or a native Linux build. No playable executable found in {}.{}",
                    dir.display(), super::macos_release_note(dir)
                ));
            }
            Err(anyhow!(
                "Cannot start the game in {}: {error}",
                dir.display()
            ))
        }
    }
}

pub(super) fn native_linux_executable(dir: &Path) -> Option<String> {
    let executable = launch_executable(dir).ok()?;
    matches!(executable.backend, Backend::Native(_)).then_some(executable.name)
}

/// Whether this copy uses Proton, including the glibc fallback.
pub(super) fn launches_with_proton(dir: &Path) -> bool {
    launch_executable(dir).is_ok_and(|exe| matches!(exe.backend, Backend::Proton { .. }))
}

pub(super) fn app_dir() -> PathBuf {
    dirs::home_dir()
        .expect("no home directory")
        .join(".rpg-translator")
}

pub(super) const FOLDER_OPENER: &str = "xdg-open";

pub(super) fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
    place_file(from, to, false).map(drop)
}

/// Create `to` from `from`: a reflink when the file system can share the
/// extents, else a hard link when `may_link`, else a byte copy.
pub(super) fn place_file(from: &Path, to: &Path, may_link: bool) -> std::io::Result<super::Placed> {
    let source = fs::File::open(from)?;
    let mut dest = fs::File::options().write(true).create_new(true).open(to)?;
    if rustix::fs::ioctl_ficlone(&dest, &source).is_ok() {
        return Ok(super::Placed::Cloned);
    }
    if may_link {
        drop(dest);
        fs::remove_file(to)?;
        if fs::hard_link(from, to).is_ok() {
            return Ok(super::Placed::Linked);
        }
        dest = fs::File::options().write(true).create_new(true).open(to)?;
    }
    std::io::copy(&mut &source, &mut dest)?;
    Ok(super::Placed::Copied)
}

/// How many directory entries name this file's inode.
pub(super) fn link_count(path: &Path) -> std::io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::symlink_metadata(path)?.nlink())
}

/// Whether two existing paths sit on the same file system.
pub(super) fn same_volume(a: &Path, b: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::metadata(a)?.dev() == fs::metadata(b)?.dev())
}

/// The inode identity of a regular file, without following a link.
pub(super) fn inode(path: &Path) -> std::io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

/// Bytes of the file's extents that no other file shares, read with FIEMAP.
/// `None` when the file system cannot say (FUSE, tmpfs).
pub(super) fn unshared_bytes(path: &Path) -> Option<u64> {
    const FS_IOC_FIEMAP: libc::c_ulong = 0xC020_660B;
    const FIEMAP_FLAG_SYNC: u32 = 1;
    const FIEMAP_EXTENT_LAST: u32 = 1;
    const FIEMAP_EXTENT_SHARED: u32 = 0x2000;
    const BATCH: usize = 64;
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Extent {
        logical: u64,
        physical: u64,
        length: u64,
        reserved64: [u64; 2],
        flags: u32,
        reserved: [u32; 3],
    }
    #[repr(C)]
    struct Request {
        start: u64,
        length: u64,
        flags: u32,
        mapped_extents: u32,
        extent_count: u32,
        reserved: u32,
        extents: [Extent; BATCH],
    }
    use std::os::fd::AsRawFd;
    let file = fs::File::open(path).ok()?;
    let mut total = 0u64;
    let mut start = 0u64;
    loop {
        let mut request = Request {
            start,
            length: u64::MAX - start,
            flags: FIEMAP_FLAG_SYNC,
            mapped_extents: 0,
            extent_count: BATCH as u32,
            reserved: 0,
            extents: [Extent::default(); BATCH],
        };
        // The descriptor and the request buffer stay live for this synchronous call.
        if unsafe { libc::ioctl(file.as_raw_fd(), FS_IOC_FIEMAP as _, &raw mut request) } != 0 {
            return None;
        }
        let mapped = request.mapped_extents as usize;
        if mapped == 0 {
            return Some(total);
        }
        for extent in &request.extents[..mapped.min(BATCH)] {
            if extent.flags & FIEMAP_EXTENT_SHARED == 0 {
                total += extent.length;
            }
            if extent.flags & FIEMAP_EXTENT_LAST != 0 {
                return Some(total);
            }
            start = extent.logical + extent.length;
        }
    }
}

pub(super) fn copy_link(from: &Path, to: &Path, root: &Path) -> Result<()> {
    let target = from.canonicalize()?;
    let target = target
        .strip_prefix(root)
        .with_context(|| format!("refusing to copy an external game link: {}", from.display()))?;
    let parent = from
        .parent()
        .context("game link has no parent")?
        .strip_prefix(root)?;
    let mut relative = PathBuf::new();
    for _ in parent.components() {
        relative.push("..");
    }
    relative.push(target);
    if relative.as_os_str().is_empty() {
        relative.push(".");
    }
    std::os::unix::fs::symlink(relative, to)?;
    Ok(())
}

pub(super) fn validate_entries(_entries: &[fs::DirEntry]) -> Result<()> {
    Ok(())
}

pub(crate) fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}
fn which(prog: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(prog))
        .find(|p| p.is_file())
        // The child starts in the copy, while PATH was checked here.
        .and_then(|path| std::path::absolute(path).ok())
}

pub(super) fn steam_roots(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".steam/steam"),
        home.join(".local/share/Steam"),
        home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
    ]
}

/// VDF quotes paths and escapes backslashes. Old library lists pair a
/// numeric key directly with the path. Current ones use a nested "path" key.
fn steam_libraries(text: &str) -> impl Iterator<Item = PathBuf> + '_ {
    static PAIR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?m)^\s*"(path|[0-9]+)"\s+"((?:\\.|[^"\\])*)""#).unwrap()
    });
    PAIR.captures_iter(text).filter_map(|pair| {
        let path = PathBuf::from(pair[2].replace(r"\\", r"\").replace(r#"\""#, "\""));
        path.is_absolute().then_some(path)
    })
}

pub(super) fn verify_component(_dir: &Path, _name: &std::ffi::OsStr) -> Result<()> {
    Ok(())
}

pub(super) fn verify_access(_path: &Path, _rebuilding: bool) -> std::io::Result<()> {
    Ok(())
}

pub(crate) fn rebuilding_check(_path: &Path) -> Result<()> {
    Ok(())
}

pub(crate) fn is_sharing_error(_error: &std::io::Error) -> bool {
    false
}

fn wine_browser_roots(prefix: &Path, name: &str) -> Result<Vec<PathBuf>> {
    let users = prefix.join("drive_c/users");
    let entries = match fs::read_dir(&users) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", users.display())),
    };
    let mut roots = Vec::new();
    for entry in entries {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            roots.push(entry.path().join("AppData/Local").join(name));
        }
    }
    Ok(roots)
}

pub(super) fn legacy_browser_roots(copy: &Path, name: &str) -> Result<Vec<PathBuf>> {
    wine_browser_roots(&copy.join(".proton/pfx"), name)
}

pub(super) fn browser_roots(game: &Path, name: &str) -> Result<Vec<PathBuf>> {
    if native_linux_executable(game).is_some() {
        return Ok(dirs::config_dir()
            .map(|root| root.join(name))
            .into_iter()
            .collect());
    }
    let mut roots = legacy_browser_roots(game, name)?;
    if let Some(prefix) = std::env::var_os("WINEPREFIX")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".wine")))
    {
        roots.extend(wine_browser_roots(&prefix, name)?);
    }
    // Locate Steam compatdata from this game's install directory. This covers
    // extra and Flatpak libraries without inspecting other games' profiles.
    for prefix in steam_game_prefixes(game)? {
        roots.extend(wine_browser_roots(&prefix, name)?);
    }
    Ok(roots)
}

fn steam_game_prefixes(game: &Path) -> Result<Vec<PathBuf>> {
    Ok(super::steam::installs(game)?
        .into_iter()
        .map(|install| install.prefix)
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileRevision {
    dev: u64,
    inode: u64,
    len: u64,
    mtime_sec: i64,
    mtime_nsec: i64,
    ctime_sec: i64,
    ctime_nsec: i64,
}

impl FileRevision {
    pub(crate) fn is_reliable(self) -> bool {
        true
    }

    pub(crate) fn len(self) -> u64 {
        self.len
    }

    pub(crate) fn same_file(self, other: Self) -> bool {
        self.dev == other.dev && self.inode == other.inode
    }

    fn from_metadata(meta: &fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        Self {
            dev: meta.dev(),
            inode: meta.ino(),
            len: meta.len(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime_sec: meta.ctime(),
            ctime_nsec: meta.ctime_nsec(),
        }
    }
}

pub(crate) fn file_revision(path: &Path) -> std::io::Result<Option<FileRevision>> {
    let meta = match fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    Ok(Some(FileRevision::from_metadata(&meta)))
}

pub(crate) fn file_revision_of(file: &fs::File) -> std::io::Result<FileRevision> {
    Ok(FileRevision::from_metadata(&file.metadata()?))
}

/// Lower the calling thread's CPU and I/O priority to background/idle so
/// maintenance passes never starve gameplay or translation. Best-effort:
/// container or kernel policies may refuse either call.
pub(crate) fn set_background_thread_priority() {
    // On Linux, `setpriority(PRIO_PROCESS, 0, 19)` lowers only the calling
    // thread's nice value because NPTL threads have distinct TIDs.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
    }
    const IOPRIO_WHO_PROCESS: libc::c_int = 1;
    const IOPRIO_CLASS_IDLE: libc::c_int = 3;
    const IOPRIO_CLASS_SHIFT: u32 = 13;
    let ioprio = IOPRIO_CLASS_IDLE << IOPRIO_CLASS_SHIFT;
    unsafe {
        libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, ioprio);
    }
}

pub(super) fn file_identity(path: &Path) -> std::io::Result<Option<PathBuf>> {
    match path.canonicalize() {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether a process is running: it exists and is not a zombie waiting to
/// be reaped. The model-switch tests use it to prove two fake servers never
/// run at once.
#[cfg(test)]
pub(crate) fn process_running(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(") ")
            .is_some_and(|(_, rest)| !rest.starts_with('Z'))
    })
}

#[cfg(test)]
mod tests {
    use super::super::{tests::TestDir, GameProcess};
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn automatic_game_gpu_only_offloads_light_games_under_vram_pressure() {
        use crate::runtime::{DeviceKind, Hardware};
        let mut hardware = Hardware::preview("desktop");
        let mut integrated = hardware.gpus[0].clone();
        integrated.vendor = "AMD".into();
        integrated.name = "Radeon 610M".into();
        integrated.kind = DeviceKind::Integrated;
        integrated.pci_bus = Some("0000:7a:00.0".into());
        integrated.pci_ids = Some((0x1002, 0x164e));
        integrated.cuda_uuid = None;
        integrated.vulkan_uuid = Some("000000007a0000000000000000000000".into());
        integrated.vulkan_index = Some(1);
        hardware.gpus.push(integrated.clone());
        let nvidia = &hardware.gpus[0];
        let nvidia_id = nvidia.identity().unwrap();
        let integrated_id = integrated.identity().unwrap();
        let choose =
            |id, translating, light, free| game_gpu(&hardware, id, translating, light, |_| free);
        assert_eq!(choose(None, None, true, Some(1 << 30)), None);
        assert_eq!(choose(None, Some(&nvidia_id), false, Some(1 << 30)), None);
        assert_eq!(choose(None, Some(&nvidia_id), true, Some(5 << 30)), None);
        assert_eq!(choose(None, Some(&nvidia_id), true, None), None);
        assert_eq!(
            choose(None, Some(&nvidia_id), true, Some(1 << 30)),
            Some(integrated.clone())
        );
        assert_eq!(
            choose(Some(&nvidia_id), Some(&nvidia_id), true, Some(1 << 30)).as_ref(),
            Some(nvidia)
        );
        assert_eq!(
            choose(Some(&integrated_id), None, false, None),
            Some(integrated.clone())
        );

        for (gpu, prime, pci_model, vendor) in [
            (&integrated, "pci-0000_7a_00_0", "1002:164e", None),
            (nvidia, "pci-0000_01_00_0", "10de:2c02", Some("nvidia")),
        ] {
            let mut cmd = Command::new("proton");
            apply_game_gpu(&mut cmd, gpu);
            let env: std::collections::HashMap<_, _> = cmd
                .get_envs()
                .map(|(key, val)| (key.to_str().unwrap(), val.and_then(OsStr::to_str)))
                .collect();
            assert_eq!(env["DRI_PRIME"], Some(prime));
            assert_eq!(env["__GLX_VENDOR_LIBRARY_NAME"], vendor);
            assert_eq!(env["__NV_PRIME_RENDER_OFFLOAD"], vendor.map(|_| "1"));
            assert_eq!(env["DXVK_FILTER_DEVICE_UUID"], gpu.vulkan_uuid.as_deref());
            let mut args = Vec::new();
            prefer_gamescope_gpu(&mut args, gpu_pci_model(gpu).as_deref());
            assert_eq!(args, ["--prefer-vk-device", pci_model]);
        }
        let mut gpu_without_pci_bus = integrated;
        gpu_without_pci_bus.pci_bus = None;
        let mut cmd = Command::new("proton");
        apply_game_gpu(&mut cmd, &gpu_without_pci_bus);
        assert!(cmd.get_envs().any(
            |(key, val)| key == "MESA_VK_DEVICE_SELECT" && val == Some(OsStr::new("1002:164e"))
        ));
    }

    #[test]
    fn completed_children_are_reaped_while_the_app_is_still_running() {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", "exit 0"]);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let game = GameProcess::spawn(&mut cmd, false, None, move |status, _| {
            status.unwrap();
            let _ = done_tx.send(());
        })
        .unwrap();
        done_rx
            .recv_timeout(std::time::Duration::from_secs(15))
            .expect("a completed process was still marked as running");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while game.is_running() && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            !game.is_running(),
            "a completed process was still marked as running"
        );
        assert!(
            !Path::new(&format!("/proc/{}", game.pid())).exists(),
            "a zombie remained"
        );
    }

    #[test]
    fn proton_discovery_includes_flatpak_custom_and_extra_libraries_in_order() {
        let dir = TestDir::new();
        let roots = steam_roots(&dir.0);
        let extra = dir.0.join("Extra library");
        let legacy = dir.0.join("legacy");
        for p in [
            roots[0].join("steamapps/common/Proton 9.0"),
            roots[0].join("steamapps/common/Proton 11.0 Beta"),
            roots[1].join("compatibilitytools.d/GE-Proton8-2"),
            roots[2].join("steamapps/common/Proton Experimental"),
            extra.join("steamapps/common/Proton 10.0"),
            legacy.join("steamapps/common/Proton 7.0"),
        ] {
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("proton"), "#!/bin/sh").unwrap();
        }
        fs::create_dir_all(roots[0].join("steamapps/common/Proton 99")).unwrap();
        fs::write(
            roots[0].join("steamapps/libraryfolders.vdf"),
            format!(
                "\"libraryfolders\"\n{{\n \"1\"\n {{\n \"path\" \"{}\"\n }}\n \"2\" \"{}\"\n}}",
                extra.display(),
                legacy.display()
            ),
        )
        .unwrap();
        let all = find_protons_in(&roots);
        assert_eq!(
            all.iter().map(|p| proton_name(p)).collect::<Vec<_>>(),
            [
                "Proton 10.0",
                "Proton 9.0",
                "GE-Proton8-2",
                "Proton 7.0",
                "Proton 11.0 Beta",
                "Proton Experimental"
            ]
        );
    }

    #[test]
    fn renamed_nw_launchers_use_evidence_and_share_an_app_only_when_it_matches() {
        let root = TestDir::new();
        let dir = &root.0;
        fs::create_dir(dir.join("lib")).unwrap();
        fs::write(dir.join("lib/libnw.so"), b"fixture runtime").unwrap();
        fs::write(
            dir.join("package.json"),
            r#"{"name":"fixture","main":"index.html"}"#,
        )
        .unwrap();
        // An ELF64 PIE with a .dynamic section linked to a dynamic string table.
        let executable = |name, dependency: &[u8]| {
            let mut bytes = vec![0; 376];
            bytes[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
            bytes[16..20].copy_from_slice(&[3, 0, 62, 0]);
            bytes[24] = 1;
            bytes[32..40].copy_from_slice(&320u64.to_le_bytes());
            bytes[40] = 64;
            bytes[52] = 64;
            bytes[54] = 56;
            bytes[56] = 1;
            bytes[58] = 64;
            bytes[60] = 3;
            bytes[132] = 6; // SHT_DYNAMIC
            bytes[152..160].copy_from_slice(&256u64.to_le_bytes());
            bytes[160] = 32;
            bytes[168] = 2; // String-table section index.
            bytes[196] = 3; // SHT_STRTAB
            bytes[216..224].copy_from_slice(&288u64.to_le_bytes());
            bytes[224] = 32;
            bytes[256] = 1; // DT_NEEDED
            bytes[264] = 1;
            bytes[289..289 + dependency.len()].copy_from_slice(dependency);
            bytes[320] = 3; // PT_INTERP
            fs::write(dir.join(name), bytes).unwrap();
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        };
        executable("crashpad_handler", b"libnw.so");
        executable("unrelated", b"libc.so.6");
        executable("Asset.json", b"libnw.so");
        assert!(native_linux_executable(dir).is_none());
        executable("Game Settings", b"libnw.so");
        assert_eq!(
            crate::runner::require_playable(dir).unwrap(),
            "Game Settings"
        );
        fs::remove_file(dir.join("Game Settings")).unwrap();
        executable("Sample Launcher", b"libnw.so");
        let launcher = dir.join("Sample Launcher");
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            crate::runner::require_playable(dir).unwrap(),
            "Sample Launcher"
        );
        assert_eq!(
            launcher.metadata().unwrap().permissions().mode() & 0o777,
            0o644
        );
        let linked = dir.join("fixture-linked-original");
        fs::hard_link(&launcher, &linked).unwrap();
        make_executable(dir, Path::new("Sample Launcher")).unwrap();
        assert_eq!(
            linked.metadata().unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(
            launcher.metadata().unwrap().permissions().mode() & 0o777,
            0o744
        );
        fs::remove_file(linked).unwrap();
        assert!(!launches_with_proton(dir));
        let launch = super::super::launch_command(dir, &LaunchOptions::default()).unwrap();
        assert_eq!(launch.cmd.get_program(), dir.join("Sample Launcher"));
        assert!(launch.proton.is_none());
        executable("Second Launcher", b"libnw.so");
        assert_eq!(
            crate::runner::require_playable(dir).unwrap(),
            "Sample Launcher"
        );
        fs::write(
            dir.join("Launch.desktop"),
            "[Desktop Entry]\nExec=\"./Second Launcher\"",
        )
        .unwrap();
        assert_eq!(
            crate::runner::require_playable(dir).unwrap(),
            "Second Launcher"
        );
        fs::remove_file(dir.join("Launch.desktop")).unwrap();
        for (folder, name) in [("One", "Sample Launcher"), ("Two", "Second Launcher")] {
            fs::create_dir(dir.join(folder)).unwrap();
            fs::rename(dir.join(name), dir.join(folder).join(name)).unwrap();
            fs::copy(
                dir.join("package.json"),
                dir.join(folder).join("package.json"),
            )
            .unwrap();
        }
        let error = crate::runner::require_playable(dir)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("several programs")
                && error.contains("One/Sample Launcher, Two/Second Launcher"),
            "{error}"
        );
        fs::write(
            dir.join("Game.exe"),
            include_bytes!("../../../../tests/fixtures/windows_program.bin"),
        )
        .unwrap();
        assert_eq!(crate::runner::require_playable(dir).unwrap(), "Game.exe");
        assert!(launches_with_proton(dir));
    }

    #[test]
    fn proton_label_explains_execstack_fallback() {
        let root = TestDir::new();
        let dir = &root.0;
        fs::write(dir.join("Game.desktop"), b"[Desktop Entry]").unwrap();
        fs::write(dir.join("nw"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(dir.join("nw"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(
            dir.join("Game.exe"),
            include_bytes!("../../../../tests/fixtures/windows_program.bin"),
        )
        .unwrap();
        let selected =
            executable_for(dir, |_, _| Ok(execstack::Compatibility::Unavailable)).unwrap();
        assert_eq!(selected.name, "Game.exe");
        assert_eq!(
            selected.backend.proton_label("Proton"),
            format!("Proton (Windows build because {EXECSTACK_UNAVAILABLE})")
        );
    }

    #[test]
    fn native_build_command_uses_executable_in_copy_without_proton() {
        // Each layout, in folders whose names have a space and non-ASCII text.
        for (layout, package) in [
            ("bare", None),
            ("json", Some("package.json")),
            ("packed", Some("package.nw/")),
        ] {
            let root = TestDir::new();
            let dir = root.0.join(format!("Spaced {layout} ゲーム"));
            fs::create_dir_all(&dir).unwrap();
            let nw = dir.join("nw");
            fs::write(&nw, "#!/bin/sh").unwrap();
            fs::set_permissions(&nw, fs::Permissions::from_mode(0o755)).unwrap();
            fs::write(dir.join("Game.desktop"), "[Desktop Entry]").unwrap();
            match package {
                Some(folder) if folder.ends_with('/') => {
                    fs::create_dir_all(dir.join(folder).join("www")).unwrap();
                    fs::write(dir.join(folder).join("package.json"), "{}").unwrap();
                }
                Some(file) => fs::write(dir.join(file), "{}").unwrap(),
                None => {}
            }
            let before = listing(&dir);

            let launch = super::super::launch_command(
                &dir,
                &LaunchOptions {
                    proton: Some("Not installed"),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(launch.cmd.get_program(), nw.canonicalize().unwrap());
            assert_eq!(launch.cmd.get_current_dir(), Some(dir.as_path()));
            let app = dir.canonicalize().unwrap();
            let argument = browser::profile_argument(&app.join(browser::PROFILE));
            let expected: Vec<std::ffi::OsString> = match package {
                None => vec![argument],
                Some("package.json") => vec![app.clone().into_os_string(), argument],
                Some(_) => vec![app.join("package.nw").into_os_string(), argument],
            };
            assert_eq!(
                launch.cmd.get_args().collect::<Vec<_>>(),
                expected
                    .iter()
                    .map(|arg| arg.as_os_str())
                    .collect::<Vec<_>>(),
                "{layout}"
            );
            assert!(launch.proton.is_none());
            assert!(launch.prefix.is_none());
            assert_eq!(fill_env(&launch.cmd), Some(None));
            // Planning a launch writes nothing, and a bundle without its own
            // fontconfig keeps the system's configuration.
            assert_eq!(listing(&dir), before, "{layout}");
            assert!(!launch.fontconfig);
            assert!(!launch
                .cmd
                .get_envs()
                .any(|(key, _)| key == "FONTCONFIG_FILE"));
        }
    }

    fn listing(dir: &Path) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut queue = vec![dir.to_path_buf()];
        while let Some(next) = queue.pop() {
            for entry in fs::read_dir(next).unwrap().flatten() {
                if entry.file_type().unwrap().is_dir() {
                    queue.push(entry.path());
                }
                found.push(entry.path());
            }
        }
        found.sort();
        found
    }

    fn fill_env(cmd: &Command) -> Option<Option<&OsStr>> {
        cmd.get_envs()
            .find(|(key, _)| *key == OsStr::new(GAMESCOPE_FILL_ENV))
            .map(|(_, value)| value)
    }

    #[test]
    fn only_windowed_gamescope_launches_ask_proton_games_to_fill() {
        let cases = [
            (false, false, false, None),
            (true, false, false, Some(Some(OsStr::new("1")))),
            (true, true, false, Some(Some(OsStr::new("1")))),
            (false, false, true, None),
            (true, false, true, None),
        ];
        for (gamescope, gamescope_fullscreen, headless, want) in cases {
            let mut cmd = Command::new("proton");
            apply_gamescope_fill(
                &mut cmd,
                &LaunchOptions {
                    gamescope,
                    gamescope_fullscreen,
                    headless,
                    ..Default::default()
                },
            );
            // Cleared rather than inherited when the launch must not fill.
            assert_eq!(
                fill_env(&cmd),
                want.or(Some(None)),
                "gamescope={gamescope} headless={headless}"
            );
        }
    }
}
