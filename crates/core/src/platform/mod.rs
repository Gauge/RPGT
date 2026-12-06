//! Desktop-specific launch, filesystem and process integration.

use anyhow::{Context, Result};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Child, ExitStatus};
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
// Only Windows has an earlier data folder to move; Linux runs the tests.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) mod browser;
pub mod diagnostic;
pub mod exe;
pub use exe::{ambiguous_reason, choose_exe, ExeChoiceError};
pub(crate) mod requirements;
pub(crate) mod steam;
mod unity_backups;

#[cfg(target_os = "linux")]
pub(crate) mod linux;
#[cfg(target_os = "linux")]
use linux as os;
#[cfg(target_os = "windows")]
pub(crate) mod windows;
#[cfg(target_os = "windows")]
use windows as os;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DisplayMode {
    pub size: (u32, u32),
    pub refresh: u32,
}

impl DisplayMode {
    fn preference(self) -> (u64, u32) {
        (
            u64::from(self.size.0) * u64::from(self.size.1),
            self.refresh,
        )
    }
}

pub(crate) fn native_display_mode() -> Option<DisplayMode> {
    static MODE: std::sync::OnceLock<Option<DisplayMode>> = std::sync::OnceLock::new();
    *MODE.get_or_init(os::native_display_mode)
}

pub use os::find_protons;
pub(crate) use os::runtime::free_space;
pub(crate) use os::{GameSession, InterruptFlag};

/// Lower only the current worker's CPU priority.
#[cfg(target_os = "linux")]
pub fn lower_thread_priority() -> std::io::Result<()> {
    // Linux applies nice to the calling thread when the ID is zero.
    rustix::process::nice(5).map(|_| ()).map_err(Into::into)
}

#[cfg(target_os = "windows")]
pub fn lower_thread_priority() -> std::io::Result<()> {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
    };
    // The pseudo-handle is valid for the calling thread and needs no close.
    if unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub fn proton_name(path: &Path) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("?")
        .to_string()
}

/// The game executable in a folder, when one can be chosen safely. See
/// [`exe::choose_exe`] for the rules and the reason when none is chosen.
pub fn find_exe(dir: &Path) -> Option<String> {
    crate::runner::require_playable(dir).ok()
}

fn open_play_lease(copy: &Path) -> Result<File> {
    let relative = Path::new(crate::game_store::PLAY_LOCK);
    verify_write(copy, relative)?;
    Ok(File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(copy.join(relative))?)
}

pub(crate) fn reserve_play(copy: &Path) -> Result<File> {
    let lease = open_play_lease(copy)?;
    lease.try_lock().context(
        "could not reserve this working copy for Play; close any game already running from it",
    )?;
    Ok(lease)
}

/// A detached game whose child is reaped independently of its caller.
pub struct GameProcess {
    pid: u32,
    stop: Arc<AtomicBool>,
    waiter: std::thread::JoinHandle<()>,
}

impl GameProcess {
    pub(crate) fn spawn(
        cmd: &mut Command,
        check: bool,
        session: Option<GameSession>,
        on_exit: impl FnOnce(std::io::Result<ExitStatus>, bool) + Send + 'static,
    ) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_requested = Arc::clone(&stop);
        // Allocate the waiter before starting the game.
        let (send, recv) = std::sync::mpsc::channel::<(Child, Option<os::CheckJob>)>();
        let waiter = std::thread::Builder::new()
            .name("game-reaper".into())
            .spawn(move || {
                if let Ok((mut child, job)) = recv.recv() {
                    let (status, stopped) =
                        os::wait_game(&mut child, &stop_requested, session.as_ref(), job.as_ref());
                    on_exit(status, stopped);
                }
            })?;
        let (child, job) = os::spawn_game(cmd, check)?;
        let pid = child.id();
        send.send((child, job))
            .expect("game waiter receives one child");
        Ok(Self { pid, stop, waiter })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn is_running(&self) -> bool {
        !self.waiter.is_finished()
    }

    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.waiter.thread().unpark();
    }

    pub(crate) fn wait(self) -> Result<()> {
        self.waiter
            .join()
            .map_err(|_| anyhow::anyhow!("game waiter failed"))
    }
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{stage_unity_replacement, unity_replacement_pending};
pub(crate) use os::{
    bring_unity_saves, exit_signal, game_stderr, install_font_config, is_game_close_signal,
    note_unity_saves, unity_data,
};
#[cfg(target_os = "windows")]
pub(crate) use windows::backup_unity_saves;

pub(crate) struct LaunchCommand {
    pub cmd: Command,
    pub exe: String,
    pub label: String,
    pub manual_game_gpu: Option<String>,
    pub prefix: Option<PathBuf>,
    pub proton: Option<String>,
    pub proton_program: Option<PathBuf>,
    pub nw_storage: bool,
    pub wineserver: Option<PathBuf>,
    /// The command points at the copy's plain font configuration, which the
    /// launcher writes once the copy has been checked.
    pub fontconfig: bool,
}

/// The explorer requires an isolated Linux network namespace even when
/// invoked directly, outside the batch wrapper.
pub(crate) fn require_explorer_isolation() -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::require_explorer_isolation();
    #[cfg(not(target_os = "linux"))]
    anyhow::bail!("the explorer requires the Linux headless test harness");
}

pub(crate) fn launch_command(
    wd: &Path,
    opts: &crate::runner::LaunchOptions<'_>,
) -> Result<LaunchCommand> {
    let wd = wd.canonicalize()?;
    let launch = os::game_command(&wd, opts)?;
    let exe = wd.join(&launch.exe);
    anyhow::ensure!(
        exe.canonicalize()?.starts_with(&wd),
        "the game executable points outside the working copy: {}",
        exe.display()
    );
    Ok(launch)
}

pub fn native_linux_executable(dir: &Path) -> Option<String> {
    os::native_linux_executable(dir)
}

/// Classify the executable already chosen by detection without another search.
#[cfg(target_os = "linux")]
pub(crate) fn selected_program_is_native(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0; 2];
    File::open(path).is_ok_and(|mut file| file.read_exact(&mut magic).is_ok() && magic != *b"MZ")
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn selected_program_is_native(_path: &Path) -> bool {
    false
}

/// Whether `gamescope` is on PATH. Windows has no gamescope.
pub(crate) fn gamescope_installed() -> bool {
    #[cfg(target_os = "linux")]
    return diagnostic::has_program("gamescope");
    #[cfg(target_os = "windows")]
    return false;
}

pub fn launches_with_proton(dir: &Path) -> bool {
    os::launches_with_proton(dir)
}

/// Connect a GUI-subsystem program to its parent's console, so the
/// command-line tools print in the terminal they were started from. Returns
/// whether printed text reaches anyone. Only Windows has to ask.
pub fn attach_console() -> bool {
    #[cfg(target_os = "windows")]
    return os::desktop::attach_console();
    #[cfg(not(target_os = "windows"))]
    true
}

/// Raise the soft open-file-descriptor limit to `min(hard, 65536)` on Linux.
/// Logs once to stderr if the syscall fails.
pub fn raise_nofile_limit() {
    #[cfg(target_os = "linux")]
    os::raise_nofile_limit();
}

/// Show an error that stops RPGT before or instead of its window in a
/// message box. Only Windows needs one: a double-click there has no
/// terminal, so the error would otherwise be lost. Elsewhere it goes to
/// stderr through the caller.
pub fn show_error_box(text: &str) {
    #[cfg(target_os = "windows")]
    os::desktop::show_error("RPGT", text);
    #[cfg(not(target_os = "windows"))]
    let _ = text;
}

/// The sentence a "no executable" error ends with when the folder is a
/// macOS release: its `.app` bundle can be translated but not started here.
pub(crate) fn macos_release_note(dir: &Path) -> &'static str {
    let bundle = std::fs::read_dir(dir).ok().is_some_and(|entries| {
        entries.flatten().any(|entry| {
            entry.path().is_dir()
                && entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
        })
    });
    if bundle {
        " This is a macOS release (a .app bundle): play the Windows or Linux release of the game instead."
    } else {
        ""
    }
}

/// A path as the user should read it. Canonical paths on Windows carry the
/// verbatim prefix (`\\?\C:\games`, `\\?\UNC\server\share`), which means
/// nothing to a reader and isn't what Explorer shows.
pub fn shown_path(path: &Path) -> String {
    let text = path.display().to_string();
    if cfg!(windows) {
        strip_verbatim(&text).into_owned()
    } else {
        text
    }
}

fn strip_verbatim(text: &str) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}").into()
    } else if let Some(rest) = text
        .strip_prefix(r"\\?\")
        .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
    {
        rest.into()
    } else {
        text.into()
    }
}

/// The game folder to scan when none is configured.
pub(crate) fn default_library() -> Option<String> {
    #[cfg(target_os = "windows")]
    return os::desktop::steam_library().map(|path| path.display().to_string());
    #[cfg(not(target_os = "windows"))]
    Some("~/.steam/steam/steamapps/common/RPGM_games".to_owned())
}

pub(crate) fn app_dir() -> PathBuf {
    std::env::var_os("RPGMRT_HOME")
        .filter(|value| !value.is_empty())
        .map_or_else(os::app_dir, PathBuf::from)
}

pub fn reveal_path(dir: &Path) -> std::io::Result<()> {
    let mut child = Command::new(os::FOLDER_OPENER)
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || {
        if let Err(error) = child.wait() {
            eprintln!("could not wait for the folder opener: {error}");
        }
    });
    Ok(())
}

/// Create a new tree. Every regular file gets its own inode.
pub(crate) fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    let from = from.canonicalize()?;
    copy_directory(&from, to, &from, &mut None, &mut None)?;
    Ok(())
}

/// How one file of a thin copy was made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Placed {
    /// A reflink or block clone: its own file, sharing extents copy-on-write.
    Cloned,
    /// A hard link: the original's own file under a second name.
    Linked,
    /// A byte-for-byte copy.
    Copied,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PlacedCounts {
    pub cloned: u64,
    pub linked: u64,
    pub copied: u64,
}

impl PlacedCounts {
    fn add(&mut self, placed: Placed) {
        match placed {
            Placed::Cloned => self.cloned += 1,
            Placed::Linked => self.linked += 1,
            Placed::Copied => self.copied += 1,
        }
    }
}

struct ThinRules<'a> {
    /// Receives the path relative to the tree root.
    may_link: &'a dyn Fn(&Path) -> bool,
    skip_root: &'a [&'a str],
    counts: PlacedCounts,
    /// The hard-linked files, relative to the tree root.
    linked: Vec<PathBuf>,
}

/// What a thin copy made: the counts and every hard-linked file.
pub(crate) struct ThinTree {
    pub counts: PlacedCounts,
    pub linked: Vec<PathBuf>,
}

/// Create a new tree, cloning every file the file system can clone and hard
/// linking the files `may_link` allows when it cannot. Hard links are only
/// tried when both trees sit on one volume. The source is only read.
pub(crate) fn thin_copy_tree(
    from: &Path,
    to: &Path,
    may_link: &dyn Fn(&Path) -> bool,
) -> Result<ThinTree> {
    thin_copy_tree_skipping(from, to, may_link, &[])
}

pub(crate) fn thin_copy_tree_skipping(
    from: &Path,
    to: &Path,
    may_link: &dyn Fn(&Path) -> bool,
    skip_root: &[&str],
) -> Result<ThinTree> {
    let from = from.canonicalize()?;
    let parent = to
        .parent()
        .context("a thin copy needs a parent directory")?;
    let same = os::same_volume(&from, parent).with_context(|| {
        format!(
            "comparing the volumes of {} and {}",
            from.display(),
            parent.display()
        )
    })?;
    let never = |_: &Path| false;
    let mut rules = Some(ThinRules {
        may_link: if same { may_link } else { &never },
        skip_root,
        counts: PlacedCounts::default(),
        linked: Vec::new(),
    });
    copy_directory(&from, to, &from, &mut None, &mut rules)?;
    let rules = rules.expect("the rules outlive the walk");
    Ok(ThinTree {
        counts: rules.counts,
        linked: rules.linked,
    })
}

pub(crate) fn same_volume(a: &Path, b: &Path) -> std::io::Result<bool> {
    os::same_volume(a, b)
}

/// Replace `to` with a file made from `from` (a clone, else a hard link when
/// `may_link`, else a copy), through a temporary name beside it and a rename,
/// so `to` is never half written and a hard link at `to` is never written
/// through.
pub(crate) fn replace_from(from: &Path, to: &Path, may_link: bool) -> Result<Placed> {
    let name = to.file_name().context("a replaced file has a name")?;
    let mut temporary = std::ffi::OsString::from(".");
    temporary.push(name);
    temporary.push(format!(".rpgmrt-place-{}", std::process::id()));
    let temporary = to.with_file_name(temporary);
    let _ = fs::remove_file(&temporary);
    let outcome = (|| -> Result<Placed> {
        let placed = write_result(to, os::place_file(from, &temporary, may_link))
            .with_context(|| format!("placing {} at {}", from.display(), to.display()))?;
        write_result(to, fs::rename(&temporary, to))?;
        Ok(placed)
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    outcome
}

pub(crate) fn link_count(path: &Path) -> std::io::Result<u64> {
    os::link_count(path)
}

pub(crate) fn file_inode(path: &Path) -> std::io::Result<(u64, u64)> {
    os::inode(path)
}

pub(crate) fn unshared_bytes(path: &Path) -> Option<u64> {
    os::unshared_bytes(path)
}

/// Give a hard-linked file its own inode in place, so a write that follows
/// cannot reach the other names. Copy beside it, then rename over it.
pub(crate) fn break_link(path: &Path) -> Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    if !meta.is_file() || os::is_link(&meta) || os::link_count(path)? < 2 {
        return Ok(false);
    }
    let name = path.file_name().context("a linked file has a name")?;
    let mut temporary = std::ffi::OsString::from(".");
    temporary.push(name);
    temporary.push(format!(".rpgmrt-unlink-{}", std::process::id()));
    let temporary = path.with_file_name(temporary);
    let _ = fs::remove_file(&temporary);
    let outcome = (|| -> Result<()> {
        write_result(path, os::copy_file(path, &temporary))
            .with_context(|| format!("copying {} before writing it", path.display()))?;
        let mut times = fs::FileTimes::new();
        if let Ok(modified) = meta.modified() {
            times = times.set_modified(modified);
        }
        fs::File::options()
            .write(true)
            .open(&temporary)?
            .set_times(times)?;
        fs::set_permissions(&temporary, meta.permissions())?;
        write_result(path, fs::rename(&temporary, path))
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    outcome.map(|()| true)
}

pub(crate) fn copy_diagnostic_tree(
    from: &Path,
    to: &Path,
    cancelled: &dyn Fn() -> bool,
    update: &mut dyn FnMut(u64, u64),
) -> Result<bool> {
    let from = from.canonicalize()?;
    let total = count_diagnostic_entries(&from, &from, cancelled)?;
    if cancelled() {
        return Ok(false);
    }
    update(0, total);
    copy_directory(
        &from,
        to,
        &from,
        &mut Some(CopyProgress {
            done: 0,
            total,
            shown: 0,
            cancelled,
            update,
        }),
        &mut None,
    )
}

fn skip_diagnostic_entry(root: &Path, path: &Path) -> bool {
    let parent = path.parent();
    let name = path.file_name().and_then(|name| name.to_str());
    if parent == Some(root) {
        return matches!(
            name,
            Some(
                ".proton"
                    | crate::game_store::PLAY_LOCK
                    | crate::game_store::CAPTURE_FILE
                    | crate::runner::GAME_ERRORS
                    | crate::observe::FEED_FILE
                    | crate::game_store::LAUNCH_LOG
            )
        );
    }
    // Chromium lock and socket links refer to the session that created the
    // profile. IndexedDB, Local Storage and the copied save data can be reused.
    matches!(
        name,
        Some("SingletonLock" | "SingletonCookie" | "SingletonSocket")
    ) && parent.is_some_and(|parent| parent == crate::game_store::copy_path(root, browser::PROFILE))
}

fn count_diagnostic_entries(
    directory: &Path,
    root: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(directory)? {
        if cancelled() {
            break;
        }
        let path = entry?.path();
        if skip_diagnostic_entry(root, &path) {
            continue;
        }
        total += 1;
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_dir() && !os::is_link(&meta) {
            total += count_diagnostic_entries(&path, root, cancelled)?;
        }
    }
    Ok(total)
}

struct CopyProgress<'a> {
    done: u64,
    total: u64,
    shown: u64,
    cancelled: &'a dyn Fn() -> bool,
    update: &'a mut dyn FnMut(u64, u64),
}

impl CopyProgress<'_> {
    fn advanced(&mut self) {
        self.done += 1;
        let percent = self.done.saturating_mul(100) / self.total.max(1);
        if percent > self.shown {
            self.shown = percent;
            (self.update)(self.done, self.total.max(self.done));
        }
    }
}

fn copy_directory(
    from: &Path,
    to: &Path,
    root: &Path,
    observer: &mut Option<CopyProgress<'_>>,
    thin: &mut Option<ThinRules<'_>>,
) -> Result<bool> {
    let entries = fs::read_dir(from)?.collect::<std::io::Result<Vec<_>>>()?;
    os::validate_entries(&entries)?;
    fs::create_dir(to).with_context(|| format!("creating {}", to.display()))?;
    for entry in entries {
        let from = entry.path();
        if from.parent() == Some(root)
            && thin.as_ref().is_some_and(|rules| {
                rules
                    .skip_root
                    .iter()
                    .any(|name| entry.file_name() == *name)
            })
        {
            continue;
        }
        if let Some(observer) = observer {
            if (observer.cancelled)() {
                return Ok(false);
            }
            if skip_diagnostic_entry(root, &from) {
                continue;
            }
        }
        let to = to.join(entry.file_name());
        let meta = fs::symlink_metadata(&from)?;
        if os::is_link(&meta) {
            os::copy_link(&from, &to, root)?;
        } else if meta.is_dir() {
            if !copy_directory(&from, &to, root, observer, thin)? {
                return Ok(false);
            }
        } else if meta.is_file() {
            let may_link = thin.as_ref().is_some_and(|rules| {
                from.strip_prefix(root)
                    .is_ok_and(|relative| (rules.may_link)(relative))
            });
            let placed = write_result(&from, os::place_file(&from, &to, may_link))
                .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
            if let Some(rules) = thin {
                rules.counts.add(placed);
                if placed == Placed::Linked {
                    rules.linked.push(from.strip_prefix(root)?.to_path_buf());
                }
            }
            if placed == Placed::Linked {
                // Times and permissions belong to the shared inode: setting
                // them here would change the original's.
                if let Some(observer) = observer {
                    observer.advanced();
                }
                continue;
            }
            let mut times = fs::FileTimes::new();
            if let Ok(modified) = meta.modified() {
                times = times.set_modified(modified);
            }
            if let Ok(accessed) = meta.accessed() {
                times = times.set_accessed(accessed);
            }
            fs::File::options()
                .write(true)
                .open(&to)?
                .set_times(times)?;
            fs::set_permissions(&to, meta.permissions())?;
        } else {
            anyhow::bail!("unsupported game file type: {}", from.display());
        }
        if let Some(observer) = observer {
            observer.advanced();
        }
    }
    fs::set_permissions(to, from.metadata()?.permissions())?;
    Ok(true)
}

pub(crate) use os::rebuilding_check;
pub(crate) use os::{
    file_revision, file_revision_of, is_link, is_sharing_error, set_background_thread_priority,
    FileRevision,
};

pub(crate) fn write_result<T>(path: &Path, result: std::io::Result<T>) -> Result<T> {
    match result {
        Err(error) if os::is_sharing_error(&error) => Err(error)
            .with_context(|| format!("close the game first: {} is in use", path.display())),
        result => result.with_context(|| format!("accessing {}", path.display())),
    }
}

/// Recognize aliases of the same existing file before moving user data.
pub(crate) fn same_file(a: &Path, b: &Path) -> std::io::Result<bool> {
    if a == b {
        return Ok(true);
    }
    let Some(first) = os::file_identity(a)? else {
        return Ok(false);
    };
    Ok(os::file_identity(b)?.is_some_and(|second| first == second))
}

/// Check all path components before any injection writes run.
pub(crate) fn verify_write(root: &Path, relative: &Path) -> Result<()> {
    let mut path = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            anyhow::bail!("invalid injection path: {}", relative.display());
        };
        os::verify_component(&path, name)?;
        path.push(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) => anyhow::ensure!(
                !os::is_link(&meta),
                "refusing to write through a game link: {}",
                path.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
    }
    write_result(&path, os::verify_access(&path, false))?;
    // A thin copy shares some files with the original by hard link. Whatever
    // is about to be written gets its own inode first.
    break_link(&path)?;
    Ok(())
}

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

type NvmlFind = unsafe extern "C" fn(*const std::ffi::c_char, *mut *mut std::ffi::c_void) -> i32;
type NvmlMemoryFn = unsafe extern "C" fn(*mut std::ffi::c_void, *mut NvmlMemory) -> i32;

/// Process-lifetime NVML handle. Loaded and initialized once per process so
/// repeated VRAM queries do not reload `libnvidia-ml` / `nvml.dll` or re-run
/// `nvmlInit_v2` (which leaks an eventfd per load on Linux).
pub(crate) struct Nvml {
    _library: libloading::Library,
    find: NvmlFind,
    memory: NvmlMemoryFn,
}

impl Nvml {
    pub(crate) fn init(library: libloading::Library) -> Option<Self> {
        // SAFETY: `find` and `memory` are resolved from `library`, which stays
        // alive inside `Self` for the remainder of the process.
        unsafe {
            let init = *library
                .get::<unsafe extern "C" fn() -> i32>(b"nvmlInit_v2")
                .ok()?;
            let find = *library.get::<NvmlFind>(b"nvmlDeviceGetHandleByUUID").ok()?;
            let memory = *library
                .get::<NvmlMemoryFn>(b"nvmlDeviceGetMemoryInfo")
                .ok()?;
            if init() != 0 {
                return None;
            }
            Some(Self {
                _library: library,
                find,
                memory,
            })
        }
    }

    pub(crate) fn free_vram(&self, uuid: &str) -> Option<u64> {
        let uuid = std::ffi::CString::new(uuid).ok()?;
        let mut handle = std::ptr::null_mut();
        let mut info = NvmlMemory::default();
        // SAFETY: `_library` is loaded and initialized; `uuid` is a valid
        // NUL-terminated string and `handle`/`info` are writable outputs.
        unsafe {
            ((self.find)(uuid.as_ptr(), &mut handle) == 0 && (self.memory)(handle, &mut info) == 0)
                .then_some(info.free)
        }
    }
}

/// Return freed heap pages to the OS after dropping a large transient cache
/// (such as the scan-phase parsed data snapshot before the model phase).
pub(crate) fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: `malloc_trim(0)` is thread-safe in glibc and only advises the
    // allocator to return free pages to the OS.
    unsafe {
        libc::malloc_trim(0);
    }
}

/// Initialize a process-lifetime optional handle once and reuse it on every
/// subsequent lookup.
pub(crate) fn cached_once<T>(
    cell: &std::sync::OnceLock<Option<T>>,
    open: impl FnOnce() -> Option<T>,
) -> Option<&T> {
    cell.get_or_init(open).as_ref()
}

#[cfg(test)]
#[path = "../../../../tests/support/test_dir.rs"]
mod test_dir;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn nvml_loader_runs_once_and_reuses_the_cached_instance() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            OnceLock,
        };

        let cell: OnceLock<Option<u64>> = OnceLock::new();
        let loads = AtomicUsize::new(0);
        let load = || {
            let n = loads.fetch_add(1, Ordering::SeqCst) + 1;
            Some(n as u64)
        };
        let first = cached_once(&cell, load);
        let second = cached_once(&cell, load);
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        assert_eq!(first, Some(&1));
        assert!(std::ptr::eq(first.unwrap(), second.unwrap()));

        let missing: OnceLock<Option<u64>> = OnceLock::new();
        let failed_loads = AtomicUsize::new(0);
        let miss = || {
            failed_loads.fetch_add(1, Ordering::SeqCst);
            None
        };
        assert_eq!(cached_once(&missing, miss), None);
        assert_eq!(cached_once(&missing, miss), None);
        assert_eq!(failed_loads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_folder_with_an_app_bundle_is_named_a_macos_release() {
        let dir = std::env::temp_dir().join(format!("rpgt-macos-release-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Notes")).unwrap();
        assert_eq!(macos_release_note(&dir), "");
        std::fs::create_dir_all(dir.join("Game.app/Contents/Resources/app.nw")).unwrap();
        assert!(macos_release_note(&dir).contains("macOS release"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shown_paths_drop_the_verbatim_prefix() {
        assert_eq!(strip_verbatim(r"\\?\C:\games\Sample"), r"C:\games\Sample");
        assert_eq!(
            strip_verbatim(r"\\?\UNC\server\share\Sample"),
            r"\\server\share\Sample"
        );
        // Device paths and plain paths stay as they are.
        assert_eq!(
            strip_verbatim(r"\\?\Volume{1234}\games"),
            r"\\?\Volume{1234}\games"
        );
        assert_eq!(strip_verbatim("/home/user/games"), "/home/user/games");
        #[cfg(windows)]
        assert_eq!(
            shown_path(Path::new(r"\\?\C:\games\Sample")),
            r"C:\games\Sample"
        );
    }

    pub(crate) use super::test_dir::TestDir;

    #[test]
    fn game_executable_is_absent_in_an_empty_directory_and_skips_helpers() {
        let dir = TestDir::new();
        assert_eq!(find_exe(&dir.0), None);
        fs::write(
            dir.0.join("notification_helper.exe"),
            include_bytes!("../../../../tests/fixtures/windows_program.bin"),
        )
        .unwrap();
        assert_eq!(find_exe(&dir.0), None);
        fs::write(
            dir.0.join("Launcher.exe"),
            include_bytes!("../../../../tests/fixtures/windows_program.bin"),
        )
        .unwrap();
        fs::write(
            dir.0.join("Game.EXE"),
            include_bytes!("../../../../tests/fixtures/windows_program.bin"),
        )
        .unwrap();
        assert_eq!(find_exe(&dir.0).as_deref(), Some("Game.EXE"));
    }

    #[test]
    fn tree_copy_never_preserves_hardlinks() {
        let dir = TestDir::new();
        let source = dir.0.join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("first"), "original").unwrap();
        fs::hard_link(source.join("first"), source.join("second")).unwrap();
        let copy = dir.0.join("copy");
        copy_tree(&source, &copy).unwrap();
        fs::write(copy.join("first"), "changed").unwrap();
        assert_eq!(fs::read(copy.join("second")).unwrap(), b"original");
        assert_eq!(fs::read(source.join("first")).unwrap(), b"original");
    }
}
