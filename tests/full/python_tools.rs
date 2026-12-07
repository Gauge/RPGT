//! The Python unit tests of the kept tools: the explorer's fake translator.
//! It uses only the standard library and temporary folders. Python 3 is already a
//! Linux test prerequisite (the launch tests run it).
use std::path::Path;
use std::process::Command;

fn unittest(dir: &str, module: &str) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = Command::new("python3")
        // -B: no __pycache__ in the checkout.
        .args(["-B", "-m", "unittest", "-q", module])
        .current_dir(root.join(dir))
        .output()
        .expect("python3 is a test prerequisite on Linux");
    assert!(
        output.status.success(),
        "{module}:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn explorer_fake_translator() {
    unittest("tests", "explorer_marker");
}

#[test]
fn download_page_release_assets() {
    unittest("tools", "test_site_release");
}
