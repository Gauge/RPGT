//! Synthetic MV fixtures for the stock JSON layout and the older custom wrapper.

use std::fs;
use std::path::Path;
use std::process::Command;

fn rpgt(dir: &Path, command: &str, game: &Path) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .env("RPGMRT_HOME", dir.join("home"))
        .arg(command)
        .arg(game)
        .output()
        .expect("binary");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn make_mv(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rpgt-mv-{tag}-{}", std::process::id()));
    let game = dir.join("Fixture");
    fs::create_dir_all(game.join("www/js")).unwrap();
    fs::create_dir_all(game.join("www/data")).unwrap();
    fs::write(game.join("www/js/rpg_core.js"), "// MV core stub").unwrap();
    dir
}

#[test]
fn mv_www_game_end_to_end_scan() {
    let dir = make_mv("json");
    let game = dir.join("Fixture");
    let data = game.join("www/data");
    let map = "\u{feff}{\"displayName\":\"テストマップ\",\"events\":[null,{\"name\":\"ed\",\"pages\":[{\"list\":[\
        {\"code\":101,\"parameters\":[\"\",0,0,0,\"スピーカー\"]},\
        {\"code\":401,\"parameters\":[\"こんにちは、テスト。\"]},\
        {\"code\":356,\"parameters\":[\"SomePlugin cmd arg\"]},\
        {\"code\":118,\"parameters\":[false]}]}]}]}\n";
    fs::write(data.join("Map001.json"), map).unwrap();
    fs::write(
        data.join("System.json"),
        "\u{feff}{\"gameTitle\":\"テストMV\",\"switches\":[\"\",\"やめる\"]}",
    )
    .unwrap();
    fs::write(
        data.join("Extra.js"),
        "var Extra = {\"displayName\":\"余分です\"};",
    )
    .unwrap();

    let stdout = rpgt(&dir, "scan", &game);
    assert!(stdout.contains("Engine:  MV"), "{stdout}");
    let has = |file: &str, n: &str| {
        stdout
            .lines()
            .any(|l| l.trim_start().starts_with(file) && l.trim_end().ends_with(n))
    };
    // Display name and dialogue only. The extra 101 parameter is MZ-only.
    assert!(has("Map001.json", "2"), "{stdout}");
    assert!(has("System.json", "1"), "{stdout}");
    assert!(!stdout.contains("Extra.js"), "{stdout}");

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn mv_wrapped_data_injection_keeps_one_assignment() {
    let dir = make_mv("wrapper");
    let game = dir.join("Fixture");
    let raw = "\u{feff}var Map001 = {\"displayName\":\"テストマップ\",\"events\":[]};\n";
    let rel = "www/data/Map001.js";
    fs::write(game.join(rel), raw).unwrap();
    fs::create_dir_all(dir.join("home/cache")).unwrap();
    fs::write(
        dir.join("home/config.json"),
        r#"{"source_language":"Japanese","target_language":"English"}"#,
    )
    .unwrap();
    let key = rpgt::rpgmaker::text_key("テストマップ");
    fs::write(
        dir.join("home/cache/japanese_english.json"),
        serde_json::json!({key: "Test map"}).to_string(),
    )
    .unwrap();

    let stdout = rpgt(&dir, "inject", &game);
    assert!(stdout.contains("Applied 1 string(s)"), "{stdout}");
    let copy = dir.join("home/games/Fixture.english").join(rel);
    let rewritten = fs::read_to_string(&copy).unwrap();
    assert!(rewritten.starts_with("var Map001 = {"), "{rewritten}");
    let (data, var_name) = rpgt::engine::mvmz::data::load_data_file(&copy).unwrap();
    assert_eq!(var_name.as_deref(), Some("Map001"));
    assert_eq!(data["displayName"], "Test map");
    assert_eq!(fs::read_to_string(game.join(rel)).unwrap(), raw);
    rpgt(&dir, "inject", &game);
    assert_eq!(fs::read_to_string(copy).unwrap(), rewritten);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn retired_scan_settings_are_absent_from_defaults_and_legacy_configs_load() {
    let defaults = rpgt::config::defaults();
    assert!(!defaults.contains_key("translate_comments"));
    assert!(!defaults.contains_key("translate_inert_params"));

    let dir = make_mv("legacy-scan-config");
    let game = dir.join("Fixture");
    fs::create_dir_all(dir.join("home")).unwrap();
    let config =
        r#"{"source_language":"Korean","translate_comments":true,"translate_inert_params":true}"#;
    fs::write(dir.join("home/config.json"), config).unwrap();
    let map = r#"{"list":[{"code":108,"parameters":["An editor comment."]},
                         {"code":401,"parameters":["A line of dialogue."]}]}"#;
    fs::write(game.join("www/data/Map001.json"), map).unwrap();

    let stdout = rpgt(&dir, "scan", &game);
    assert!(
        stdout.contains("Translatable strings: 1 total, 1 unique"),
        "{stdout}"
    );
    assert!(
        !stdout.contains(rpgt::flow::SOURCE_NOT_DETECTED),
        "{stdout}"
    );
    assert_eq!(
        fs::read_to_string(dir.join("home/config.json")).unwrap(),
        config
    );
    fs::remove_dir_all(&dir).unwrap();
}
