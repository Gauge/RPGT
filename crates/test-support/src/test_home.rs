use crate::test_dir::TestDir;
use std::path::Path;
use std::process::Command;

pub struct TestHome {
    dir: TestDir,
}

impl Default for TestHome {
    fn default() -> Self {
        Self::new()
    }
}

impl TestHome {
    pub fn new() -> Self {
        let mut dir = TestDir::new();
        dir.0 = dir.0.canonicalize().unwrap();
        Self { dir }
    }

    pub fn path(&self) -> &Path {
        &self.dir.0
    }
}

/// Run this test in a fresh app home. Returns true in the child, where the
/// assertions run, and false in the parent after the child has passed.
pub fn in_isolated_home(test_name: &str) -> bool {
    const CHILD: &str = "RPGT_ISOLATED_HOME_TEST";
    if std::env::var(CHILD).as_deref() == Ok(test_name) {
        return true;
    }

    let home = TestHome::new();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            test_name,
            "--include-ignored",
            "--nocapture",
            "--color",
            "never",
        ])
        .env(CHILD, test_name)
        .env("RPGMRT_HOME", home.path())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed;"),
        "{test_name}: {}\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    false
}
