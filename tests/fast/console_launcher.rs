//! `rpgt.com` (built as `rpgt-console`) runs `rpgt.exe` beside it,
//! waits for it and returns its output and exit code.
use std::process::Command;

#[test]
fn the_console_launcher_waits_and_passes_output_and_exit_codes_through() {
    let launcher = env!("CARGO_BIN_EXE_rpgt-console");
    let out = Command::new(launcher).arg("--version").output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let version = String::from_utf8_lossy(&out.stdout);
    assert!(version.starts_with("rpgt "), "{version}");
    // An unknown subcommand is clap's usage error: exit code 2 and stderr.
    let out = Command::new(launcher)
        .arg("no-such-command")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("no-such-command"));
}
