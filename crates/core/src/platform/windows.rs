pub(crate) mod desktop;
mod game_job;
mod hardware;
pub(crate) mod runtime;
mod unity_saves;
use super::LaunchCommand;
use crate::runner::LaunchOptions;
use anyhow::{anyhow, bail, ensure, Context, Result};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
pub(crate) use unity_saves::backup_unity_saves;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const DELETE: u32 = 0x0001_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;

pub(super) fn native_display_mode() -> Option<super::DisplayMode> {
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplayDevicesW, EnumDisplaySettingsW, DEVMODEW, DISPLAY_DEVICEW,
        DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_MIRRORING_DRIVER, ENUM_CURRENT_SETTINGS,
    };

    (0..)
        .map_while(|index| {
            let mut device = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..Default::default()
            };
            // A null adapter name enumerates the display devices on this desktop.
            (unsafe { EnumDisplayDevicesW(std::ptr::null(), index, &mut device, 0) } != 0)
                .then_some(device)
        })
        .filter(|device| {
            device.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0
                && device.StateFlags & DISPLAY_DEVICE_MIRRORING_DRIVER == 0
        })
        .filter_map(|device| {
            let mut mode = DEVMODEW {
                dmSize: std::mem::size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            // DeviceName is the null-terminated adapter name from the enumeration.
            let success = unsafe {
                EnumDisplaySettingsW(device.DeviceName.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode)
            };
            (success != 0
                && mode.dmPelsWidth > 0
                && mode.dmPelsHeight > 0
                && mode.dmDisplayFrequency > 1)
                .then_some(super::DisplayMode {
                    size: (mode.dmPelsWidth, mode.dmPelsHeight),
                    refresh: mode.dmDisplayFrequency,
                })
        })
        .max_by_key(|mode| mode.preference())
}

pub(crate) fn game_stderr(path: &Path) -> io::Result<(fs::File, fs::File)> {
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

    let writer = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(path)?;
    let reader = fs::File::open(path)?;
    Ok((writer, reader))
}

#[link(name = "kernel32")]
extern "system" {
    fn CompareStringOrdinal(a: *const u16, a_len: i32, b: *const u16, b_len: i32, fold: i32)
        -> i32;
    fn SetConsoleCtrlHandler(handler: extern "system" fn(u32) -> i32, add: i32) -> i32;
}

pub fn find_protons() -> Vec<PathBuf> {
    Vec::new()
}

pub(super) fn launches_with_proton(_dir: &Path) -> bool {
    false
}

pub(super) fn native_linux_executable(_dir: &Path) -> Option<String> {
    None
}

/// `%LOCALAPPDATA%\RPGMrt`: working copies and models stay on this PC.
pub(super) fn app_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::data_local_dir)
        .expect("no local application data directory")
        .join("RPGMrt")
}

pub(super) const FOLDER_OPENER: &str = "explorer.exe";

pub(super) fn game_command(wd: &Path, opts: &LaunchOptions<'_>) -> Result<LaunchCommand> {
    let exe = super::choose_exe(wd).map_err(|error| match error {
        super::ExeChoiceError::Missing => anyhow!(
            "Play requires a Windows .exe. No Windows executable found in {}.{}",
            super::shown_path(wd),
            super::macos_release_note(wd)
        ),
        ambiguous => anyhow!(
            "Cannot start the game in {}: {ambiguous}",
            super::shown_path(wd)
        ),
    })?;
    // Canonical paths supplied by Windows std carry the extended path prefix.
    let mut cmd = Command::new(wd.join(&exe));
    // spawn_game sets the creation flags when it puts the game in its job.
    cmd.current_dir(wd);
    let nw_storage = super::browser::uses_nw(wd)?;
    if nw_storage {
        let path = Path::new(&exe);
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            if let Some(app) =
                super::browser::app_path(&wd.join(parent)).or_else(|| super::browser::app_path(wd))
            {
                cmd.arg(super::shown_path(&app));
            }
        }
        cmd.arg(super::browser::profile_argument(
            &crate::game_store::copy_path(wd, super::browser::PROFILE),
        ));
        if opts.headless || opts.diagnostic {
            cmd.arg("--mute-audio");
        }
    }
    Ok(LaunchCommand {
        cmd,
        exe,
        label: "Windows".into(),
        manual_game_gpu: None,
        prefix: None,
        proton: None,
        proton_program: None,
        nw_storage,
        wineserver: None,
        fontconfig: false,
    })
}

/// Windows keeps one set of saves per game, which the copy uses as well.
pub(crate) fn bring_unity_saves(
    _original: &Path,
    _copy: &Path,
    _info: &str,
    _game: (&Path, &std::process::Command),
    _log: &mut dyn FnMut(&str),
) -> Result<()> {
    Ok(())
}

/// Where a game started from this copy keeps its data.
pub(crate) fn unity_data(_copy: &Path) -> Vec<PathBuf> {
    let home = dirs::home_dir().into_iter();
    home.map(|home| home.join("AppData/LocalLow")).collect()
}

pub(crate) fn note_unity_saves(_copy: &Path, _info: &str) -> Result<()> {
    Ok(())
}

/// Windows builds use the system's fonts; there is nothing to write.
pub(crate) fn install_font_config(_copy: &Path, _log: &mut dyn FnMut(&str)) -> Result<()> {
    Ok(())
}

pub(super) type CheckJob = game_job::GameJob;

pub(super) fn spawn_game(
    cmd: &mut Command,
    check: bool,
) -> Result<(std::process::Child, Option<CheckJob>)> {
    game_job::spawn(cmd, check)
}

/// Keep the Windows lease outside the game directory: an open file
/// inside a directory can prevent renaming that directory on NTFS.
fn reserve_copy(copy: &Path) -> Result<fs::File> {
    let home = crate::config::app_dir();
    let locks = Path::new("state/locks/play");
    let relative = locks.join(copy.file_name().context("working copy has no name")?);
    super::verify_write(&home, &relative)?;
    fs::create_dir_all(home.join(locks))?;
    super::verify_write(&home, &relative)?;
    let lease = fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join(relative))?;
    lease.try_lock().context(
        "This working copy is in use. Close the game or wait for the rebuild to finish.",
    )?;
    Ok(lease)
}

/// Play in 2.0.1 uses the inner lease. Check it before staging, then
/// close that handle so it will not prevent renaming the directory.
pub(crate) fn reserve_rebuild(copy: &Path) -> Result<fs::File> {
    let lease = reserve_copy(copy)?;
    if copy.is_dir() {
        drop(super::reserve_play(copy)?);
    }
    Ok(lease)
}

/// The job tracks the processes. Hold the lease until the waiter finishes
/// recording the exit, so a second Play cannot change the copy mid-session.
pub(crate) struct GameSession {
    _copy_lease: fs::File,
    _lease: fs::File,
}

impl GameSession {
    pub(crate) fn start(
        copy: &Path,
        _run: &str,
        _exe: &str,
        _under_proton: bool,
        _wineserver: Option<PathBuf>,
        _nested: bool,
    ) -> Result<Self> {
        Ok(Self {
            _copy_lease: reserve_copy(copy)?,
            _lease: super::reserve_play(copy)?,
        })
    }
}

pub(super) fn wait_game(
    child: &mut std::process::Child,
    stop: &AtomicBool,
    _session: Option<&GameSession>,
    job: Option<&CheckJob>,
) -> (io::Result<std::process::ExitStatus>, bool) {
    game_job::wait(child, stop, job)
}

pub(crate) fn exit_signal(_status: std::process::ExitStatus) -> Option<i32> {
    None
}

pub(crate) fn is_game_close_signal(_status: std::process::ExitStatus) -> bool {
    false
}

pub(super) fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    place_file(from, to, false).map(drop)
}

/// Create `to` from `from`: ReFS block cloning when the volume supports it,
/// else a hard link when `may_link` (NTFS needs both on one volume), else a
/// byte copy.
pub(super) fn place_file(from: &Path, to: &Path, may_link: bool) -> io::Result<super::Placed> {
    let mut source = fs::File::open(from)?;
    let mut dest = fs::File::options().write(true).create_new(true).open(to)?;
    let size = source.metadata()?.len();
    if size != 0 {
        // Block cloning requires a destination with a large enough EOF.
        // Reset it before streaming if the volume or file pair cannot clone.
        if dest.set_len(size).is_ok() && clone_extents(&source, &dest, size) {
            return Ok(super::Placed::Cloned);
        }
        dest.set_len(0)?;
    }
    if may_link {
        drop(dest);
        fs::remove_file(to)?;
        if fs::hard_link(from, to).is_ok() {
            return Ok(super::Placed::Linked);
        }
        dest = fs::File::options().write(true).create_new(true).open(to)?;
    }
    io::copy(&mut source, &mut dest)?;
    Ok(super::Placed::Copied)
}

fn handle_information(
    path: &Path,
) -> io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let file = fs::File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut record = BY_HANDLE_FILE_INFORMATION::default();
    // The file handle and writable record live through the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut record) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(record)
}

/// How many directory entries name this file.
pub(super) fn link_count(path: &Path) -> io::Result<u64> {
    Ok(handle_information(path)?.nNumberOfLinks.into())
}

/// Whether two existing paths sit on the same volume (NTFS hard links need it).
pub(super) fn same_volume(a: &Path, b: &Path) -> io::Result<bool> {
    Ok(handle_information(a)?.dwVolumeSerialNumber == handle_information(b)?.dwVolumeSerialNumber)
}

/// The volume and file index of a file, without following a link.
pub(super) fn inode(path: &Path) -> io::Result<(u64, u64)> {
    let record = handle_information(path)?;
    Ok((
        record.dwVolumeSerialNumber.into(),
        (u64::from(record.nFileIndexHigh) << 32) | u64::from(record.nFileIndexLow),
    ))
}

/// Windows has no cheap per-file query for cloned extents; callers fall back
/// to the file's allocated size.
pub(super) fn unshared_bytes(_path: &Path) -> Option<u64> {
    None
}

fn clone_extents(source: &fs::File, dest: &fs::File, size: u64) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Ioctl::{
        DUPLICATE_EXTENTS_DATA, FSCTL_DUPLICATE_EXTENTS_TO_FILE,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    let Ok(size) = i64::try_from(size) else {
        return false;
    };
    let request = DUPLICATE_EXTENTS_DATA {
        FileHandle: source.as_raw_handle(),
        SourceFileOffset: 0,
        TargetFileOffset: 0,
        ByteCount: size,
    };
    let mut returned = 0;
    // Both handles and the request remain live for this synchronous call.
    unsafe {
        DeviceIoControl(
            dest.as_raw_handle(),
            FSCTL_DUPLICATE_EXTENTS_TO_FILE,
            (&raw const request).cast(),
            size_of::<DUPLICATE_EXTENTS_DATA>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        ) != 0
    }
}

pub(crate) fn is_link(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

pub(super) fn copy_link(from: &Path, _to: &Path, _root: &Path) -> Result<()> {
    bail!("refusing to copy a game reparse point: {}", from.display())
}

fn comparable_name(name: &OsStr) -> Vec<u16> {
    // Unprefixed Win32 paths silently normalize a trailing dot or space.
    let mut wide: Vec<_> = name.encode_wide().collect();
    while matches!(wide.last(), Some(32 | 46)) {
        wide.pop();
    }
    wide
}

fn compare(a: &[u16], b: &[u16]) -> std::cmp::Ordering {
    // Each wide slice is passed with its exact length and remains live for the call.
    let ordering =
        unsafe { CompareStringOrdinal(a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, 1) };
    match ordering {
        1 => std::cmp::Ordering::Less,
        2 => std::cmp::Ordering::Equal,
        3 => std::cmp::Ordering::Greater,
        _ => a.cmp(b),
    }
}

fn validate_names(dir: &Path, names: impl IntoIterator<Item = std::ffi::OsString>) -> Result<()> {
    let mut names: Vec<_> = names
        .into_iter()
        .map(|name| (comparable_name(&name), name))
        .collect();
    names.sort_by(|(a, _), (b, _)| compare(a, b));
    for pair in names.windows(2) {
        let [(a, first), (b, second)] = pair else {
            unreachable!()
        };
        ensure!(
            compare(a, b).is_ne(),
            "case-insensitive name collision in {}: {first:?} and {second:?}",
            super::shown_path(dir)
        );
    }
    Ok(())
}

pub(super) fn validate_entries(entries: &[fs::DirEntry]) -> Result<()> {
    if let Some(entry) = entries.first() {
        let path = entry.path();
        validate_names(
            path.parent().expect("directory entry has a parent"),
            entries.iter().map(fs::DirEntry::file_name),
        )?;
    }
    Ok(())
}

pub(super) fn verify_component(dir: &Path, name: &OsStr) -> Result<()> {
    let desired = comparable_name(name);
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let other = entry?.file_name();
        ensure!(
            name == other || compare(&desired, &comparable_name(&other)).is_ne(),
            "case-insensitive name collision in {}: {name:?} and {other:?}",
            super::shown_path(dir)
        );
    }
    Ok(())
}

pub(super) fn verify_access(path: &Path, rebuilding: bool) -> io::Result<()> {
    let mut opts = fs::File::options();
    opts.access_mode(if rebuilding {
        DELETE
    } else {
        GENERIC_WRITE | DELETE
    });
    // Include directories during rebuild. Opening the handle never truncates
    // the file and tests both kinds of sharing needed to replace it.
    opts.custom_flags(0x0200_0000);
    match opts.open(path) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn rebuilding_check(path: &Path) -> Result<()> {
    super::write_result(path, verify_access(path, true))?;
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() && !is_link(&meta) {
        for entry in fs::read_dir(path)? {
            rebuilding_check(&entry?.path())?;
        }
    }
    Ok(())
}

pub(crate) fn is_sharing_error(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(32 | 33))
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "system" fn mark_interrupted(event: u32) -> i32 {
    if matches!(event, 0 | 1) {
        INTERRUPTED.store(true, Ordering::Relaxed);
        1
    } else {
        0
    }
}

pub(crate) struct InterruptFlag;

impl InterruptFlag {
    pub(crate) fn install() -> Result<Self> {
        INTERRUPTED.store(false, Ordering::Relaxed);
        // The handler only sets a lock-free atomic flag and has static lifetime.
        if unsafe { SetConsoleCtrlHandler(mark_interrupted, 1) } == 0 {
            return Err(io::Error::last_os_error()).context("setting up Ctrl-C for observe");
        }
        Ok(Self)
    }

    pub(crate) fn is_set(&self) -> bool {
        INTERRUPTED.load(Ordering::Relaxed)
    }
}

impl Drop for InterruptFlag {
    fn drop(&mut self) {
        if unsafe { SetConsoleCtrlHandler(mark_interrupted, 0) } == 0 {
            eprintln!(
                "could not restore Ctrl-C handling: {}",
                io::Error::last_os_error()
            );
        }
    }
}

pub(super) fn browser_roots(_game: &Path, name: &str) -> Result<Vec<PathBuf>> {
    Ok(std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(dirs::data_local_dir)
        .map(|root| root.join(name))
        .into_iter()
        .collect())
}

pub(super) fn legacy_browser_roots(_copy: &Path, _name: &str) -> Result<Vec<PathBuf>> {
    Ok(Vec::new())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FileRevision {
    volume_serial: u32,
    file_index: u64,
    len: u64,
    created: u64,
    modified: u64,
}

impl FileRevision {
    /// NTFS and ReFS assign a non-zero volume serial and MFT file index
    /// (carrying a sequence number in its upper bits). A zero value means the
    /// filesystem does not provide a stable file ID, so callers fall back to a
    /// full re-read.
    pub(crate) fn is_reliable(self) -> bool {
        self.volume_serial != 0 && self.file_index != 0
    }

    pub(crate) fn len(self) -> u64 {
        self.len
    }

    pub(crate) fn same_file(self, other: Self) -> bool {
        self.is_reliable()
            && other.is_reliable()
            && self.volume_serial == other.volume_serial
            && self.file_index == other.file_index
    }
}

pub(crate) fn file_revision_of(file: &fs::File) -> io::Result<FileRevision> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let mut record = BY_HANDLE_FILE_INFORMATION::default();
    // The file handle and writable record live through the call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut record) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let join = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
    Ok(FileRevision {
        volume_serial: record.dwVolumeSerialNumber,
        file_index: join(record.nFileIndexHigh, record.nFileIndexLow),
        len: join(record.nFileSizeHigh, record.nFileSizeLow),
        created: join(
            record.ftCreationTime.dwHighDateTime,
            record.ftCreationTime.dwLowDateTime,
        ),
        modified: join(
            record.ftLastWriteTime.dwHighDateTime,
            record.ftLastWriteTime.dwLowDateTime,
        ),
    })
}

pub(crate) fn file_revision(path: &Path) -> io::Result<Option<FileRevision>> {
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
    let file = match fs::File::options()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    file_revision_of(&file).map(Some)
}

/// Lower the calling thread's CPU and I/O priority to Windows background mode
/// so maintenance passes never starve gameplay or translation.
pub(crate) fn set_background_thread_priority() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    };
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

pub(super) fn file_identity(path: &Path) -> io::Result<Option<(u32, u64)>> {
    Ok(file_revision(path)?.map(|rev| (rev.volume_serial, rev.file_index)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::tests::TestDir;
    use crate::platform::{copy_tree, launch_command, verify_write};

    #[test]
    fn windows_copy_and_command_support_extended_paths() {
        let dir = TestDir::new();
        let deep = (0..5).fold(dir.0.clone(), |path, _| path.join("a".repeat(60)));
        fs::create_dir_all(&deep).unwrap();
        let source = deep.join("source");
        fs::create_dir(&source).unwrap();
        let executable = include_bytes!("../../../../tests/fixtures/windows_program.bin");
        fs::write(source.join("Game.exe"), executable).unwrap();
        let copy = deep.join("copy");
        copy_tree(&source, &copy).unwrap();
        assert_eq!(
            fs::read(copy.join("Game.exe")).unwrap(),
            executable.as_slice()
        );
        let command = launch_command(&copy, &LaunchOptions::default()).unwrap();
        let program = command.cmd.get_program().to_string_lossy();
        assert!(program.starts_with(r"\\?\"), "{program}");
        assert!(program.ends_with(r"\copy\Game.exe"), "{program}");
        assert!(command.proton.is_none());
        fs::write(
            copy.join("package.json"),
            r#"{"name":"SyntheticNW","main":"index.html"}"#,
        )
        .unwrap();
        let nw = launch_command(&copy, &LaunchOptions::default()).unwrap();
        let expected = super::super::browser::profile_argument(
            &copy
                .canonicalize()
                .unwrap()
                .join(super::super::browser::PROFILE),
        );
        assert_eq!(
            nw.cmd.get_args().collect::<Vec<_>>(),
            [expected.as_os_str()]
        );
    }

    #[test]
    fn copy_and_injection_reject_case_insensitive_names() {
        let dir = TestDir::new();
        // A case-insensitive filesystem cannot create this source pair, so
        // drive the copy validator directly with names from a case-sensitive tree.
        let error = validate_names(&dir.0, ["map.json".into(), "Map.json".into()]).unwrap_err();
        assert!(error
            .to_string()
            .contains("case-insensitive name collision"));
        // Canonical folders carry the verbatim prefix; the message must not.
        let canonical = dir.0.canonicalize().unwrap();
        let error = validate_names(&canonical, ["map.json".into(), "Map.json".into()])
            .unwrap_err()
            .to_string();
        assert!(!error.contains(r"\\?\"), "{error}");
        assert!(
            error.contains(&super::super::shown_path(&canonical)),
            "{error}"
        );
        fs::write(dir.0.join("Map.json"), "original").unwrap();
        let error = verify_write(&dir.0, Path::new("map.json")).unwrap_err();
        assert!(error
            .to_string()
            .contains("case-insensitive name collision"));
        assert_eq!(fs::read(dir.0.join("Map.json")).unwrap(), b"original");
    }

    #[test]
    fn play_sessions_reserve_the_copy_until_the_waiter_releases_it() {
        let copy = crate::platform::tests::TestDir::new();
        let launch = || GameSession::start(&copy.0, "run", "Game.exe", false, None, false);
        let first = launch().unwrap();
        assert!(launch().is_err());
        drop(first);
        assert!(launch().is_ok());
    }

    #[test]
    fn injection_and_rebuild_require_game_to_release_open_files() {
        let dir = TestDir::new();
        let path = dir.0.join("Map.json");
        fs::write(&path, "original").unwrap();
        let held = fs::File::options()
            .read(true)
            .share_mode(1)
            .open(&path)
            .unwrap();
        let error = verify_write(&dir.0, Path::new("Map.json")).unwrap_err();
        assert!(
            error.to_string().contains("close the game first"),
            "{error:#}"
        );
        let error = rebuilding_check(&dir.0).unwrap_err();
        assert!(
            error.to_string().contains("close the game first"),
            "{error:#}"
        );
        assert_eq!(fs::read(&path).unwrap(), b"original");
        drop(held);
        verify_write(&dir.0, Path::new("Map.json")).unwrap();
        rebuilding_check(&dir.0).unwrap();
    }
}

#[cfg(test)]
mod app_dir_tests {
    use super::*;

    #[test]
    fn data_folder_defaults_to_local_app_data() {
        let local = std::env::var_os("LOCALAPPDATA").expect("Windows sets LOCALAPPDATA");
        assert_eq!(app_dir(), PathBuf::from(local).join("RPGMrt"));
        // RPGMRT_HOME (set for tests) still wins.
        assert_eq!(
            crate::platform::app_dir(),
            PathBuf::from(std::env::var_os("RPGMRT_HOME").unwrap())
        );
    }
}
