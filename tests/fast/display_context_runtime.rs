use std::{io, path::Path, process::Command};

#[test]
fn display_context_runtime_fixtures() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/display_context_runtime.js");
    let output = Command::new("node")
        .arg(fixture)
        .output()
        .unwrap_or_else(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                panic!("install Node.js to run the display context fixtures");
            }
            panic!("could not start Node.js for the display context fixtures: {error}");
        });

    assert!(
        output.status.success(),
        "display context fixtures exited with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
