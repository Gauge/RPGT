use std::process::Command;

#[test]
fn explorer_drives_mv_mz_interfaces_headlessly() {
    let result = Command::new("node")
        .arg("tests/explorer.js")
        .output()
        .expect("Node.js is required for the explorer runtime fixture");
    assert!(
        result.status.success(),
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn play_driver_pieces_work_without_a_game() {
    let result = Command::new("node")
        .arg("tests/player.js")
        .output()
        .expect("Node.js is required for the play driver fixture");
    assert!(
        result.status.success(),
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn explorer_is_hidden_from_normal_cli_help() {
    let output = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(!String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .any(|line| line.trim_start().starts_with("explore")));
}

#[test]
fn expanded_marker_survives_translation_validation_for_both_source_scripts() {
    let marker = "⟦EN⟧FNFFDOIDJNDJ QVXKZJ QZJXVK QVXKZJ QZJXVK";
    for (original, source, target) in [
        ("The lantern by the door is lit.", "English", "Spanish"),
        ("庭にある扉が開いた。", "Japanese", "English"),
    ] {
        assert!(rpgt::scriptcheck::translation_ok(
            original, marker, source, target
        ));
    }
}
