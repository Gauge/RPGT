use std::{io, path::Path, process::Command};

#[test]
fn interpreter_identity_runtime_fixtures() {
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/interpreter_identity_runtime.js");
    let output = Command::new("node")
        .arg(fixture)
        .output()
        .unwrap_or_else(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                panic!("install Node.js to run the interpreter identity fixtures");
            }
            panic!("could not start Node.js for the interpreter identity fixtures: {error}");
        });

    assert!(
        output.status.success(),
        "interpreter identity fixtures exited with {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
