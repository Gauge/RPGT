//! RPGT library entry point for the command targets and integration tests.

pub use rpgt_core::*;
pub use rpgt_gui::gui;

/// App version, including the Git revision when available.
pub const VERSION: &str = env!("RPGT_VERSION");

#[cfg(test)]
mod tests {
    use super::VERSION;
    use std::process::Command;

    #[test]
    fn version_includes_git_commit_in_checkout_and_propagates_to_core() {
        let base = env!("CARGO_PKG_VERSION");
        let git_short = Command::new("git")
            .args(["rev-parse", "--short", "HEAD"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
            .filter(|hash| !hash.is_empty());

        if let Some(hash) = git_short {
            let suffix = VERSION
                .strip_prefix(&format!("{base}+"))
                .unwrap_or_else(|| panic!("expected VERSION `{VERSION}` to start with `{base}+`"));
            assert!(
                !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_hexdigit()),
                "expected hex commit hash in VERSION `{VERSION}`"
            );
            if std::env::var("RPGMRT_BUILD_COMMIT").is_err() {
                assert_eq!(
                    suffix, hash,
                    "VERSION `{VERSION}` should match HEAD `{hash}`"
                );
            }
        } else {
            assert!(
                VERSION.starts_with(base),
                "expected VERSION `{VERSION}` to start with `{base}`"
            );
        }

        rpgt_core::set_version(VERSION);
        assert_eq!(rpgt_core::version(), VERSION);
    }
}
