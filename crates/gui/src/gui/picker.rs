//! Non-blocking native file/folder picker via `rfd` (XDG Desktop Portal on
//! Linux, native COM dialog on Windows).

use std::path::PathBuf;

/// Whether a native file picker can be opened on this machine.
///
/// On Windows, the native COM dialog is always available. On Linux, `rfd` uses
/// the XDG Desktop Portal over the session D-Bus by dynamically loading
/// `libdbus-1`; if neither `libdbus-1` nor a session bus and portal service are
/// available (e.g. headless sessions or minimal WMs), fall back to the manual
/// path input field.
pub(super) fn detect_available() -> bool {
    #[cfg(target_os = "windows")]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        linux_portal_available()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
fn linux_portal_available() -> bool {
    linux_portal_available_with(libdbus_available, linux_portal_bus_available)
}

#[cfg(target_os = "linux")]
fn linux_portal_available_with(
    has_libdbus: impl FnOnce() -> bool,
    has_bus: impl FnOnce() -> bool,
) -> bool {
    has_libdbus() && has_bus()
}

#[cfg(target_os = "linux")]
fn libdbus_available() -> bool {
    can_dlopen_any(&[c"libdbus-1.so.3", c"libdbus-1.so"])
}

#[cfg(target_os = "linux")]
fn can_dlopen_any(names: &[&std::ffi::CStr]) -> bool {
    names.iter().any(|name| {
        // SAFETY: `name` is a valid NUL-terminated C string. On success,
        // `handle` is non-null and immediately closed with `dlclose`.
        unsafe {
            let handle = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
            if handle.is_null() {
                false
            } else {
                libc::dlclose(handle);
                true
            }
        }
    })
}

#[cfg(target_os = "linux")]
#[allow(
    clippy::disallowed_methods,
    reason = "Called on a background worker thread by App::probe_picker"
)]
fn linux_portal_bus_available() -> bool {
    let has_bus = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty())
        || std::env::var_os("XDG_RUNTIME_DIR")
            .is_some_and(|dir| PathBuf::from(dir).join("bus").exists());
    if !has_bus {
        return false;
    }
    if let Ok(output) = std::process::Command::new("busctl")
        .args(["--user", "status", "org.freedesktop.portal.Desktop"])
        .output()
    {
        return output.status.success();
    }
    if let Ok(output) = std::process::Command::new("gdbus")
        .args([
            "call",
            "--session",
            "--dest",
            "org.freedesktop.DBus",
            "--object-path",
            "/org/freedesktop/DBus",
            "--method",
            "org.freedesktop.DBus.NameHasOwner",
            "org.freedesktop.portal.Desktop",
        ])
        .output()
    {
        return output.status.success() && String::from_utf8_lossy(&output.stdout).contains("true");
    }
    false
}

/// Open the native folder picker for a game library folder. Run on a worker
/// thread so the UI stays responsive while the dialog is open.
pub(super) fn pick_folder() -> Option<PathBuf> {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    {
        rfd::FileDialog::new()
            .set_title(super::i18n::tr("picker-game-folder-title"))
            .pick_folder()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

/// Open the native file picker for a `.gguf` model file. Run on a worker
/// thread so the UI stays responsive while the dialog is open.
pub(super) fn pick_gguf_file() -> Option<PathBuf> {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    {
        rfd::FileDialog::new()
            .set_title(super::i18n::tr("picker-gguf-file-title"))
            .add_filter(super::i18n::tr("picker-gguf-filter-label"), &["gguf"])
            .pick_file()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn portal_unavailable_when_libdbus_fails_to_load() {
        assert!(!linux_portal_available_with(|| false, || true));
    }

    #[test]
    fn portal_keeps_bus_check_when_libdbus_loads() {
        assert!(linux_portal_available_with(|| true, || true));
        assert!(!linux_portal_available_with(|| true, || false));
    }

    #[test]
    fn can_dlopen_any_returns_false_for_missing_library() {
        assert!(!can_dlopen_any(&[c"libnonexistent-portal-probe.so.99"]));
    }
}
