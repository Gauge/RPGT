use super::*;
use serde_json::json;

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rpgt-mode-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn game(root: &Path, engine: crate::engine::EngineKind) -> Game {
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::create_dir_all(root.join("js")).unwrap();
    std::fs::write(root.join("js/plugins.js"), "var $plugins =\n[\n];\n").unwrap();
    Game {
        path: root.canonicalize().unwrap(),
        engine,
        exe: None,
        title: "Example".into(),
        js_base: "js".into(),
        data_base: "data".into(),
    }
}

fn cfg(value: Value) -> Settings {
    serde_json::from_value(value).unwrap()
}

#[test]
fn a_new_game_is_translated_as_it_loads_in_a_thin_copy() {
    let dir = Scratch::new("defaults");
    let game = game(&dir.0.join("Game"), crate::engine::EngineKind::Mz);
    let defaults = config::defaults();
    assert!(!default_copy(&defaults));
    assert!(!defaults.contains_key("translation_mode"));
    assert!(!defaults.contains_key("working_copy"));
    assert_eq!(mode(&defaults, &game), GameMode::LoadTime);
    assert_eq!(layout(&defaults, &game), Layout::Thin);
}

#[test]
fn the_settings_default_puts_new_games_in_a_full_game_copy() {
    let dir = Scratch::new("default-on");
    let game = game(&dir.0.join("Game"), crate::engine::EngineKind::Mv);
    let settings = cfg(json!({ DEFAULT_KEY: true }));
    assert_eq!(mode(&settings, &game), GameMode::GameCopy);
    assert_eq!(layout(&settings, &game), Layout::Full);
}

#[test]
fn a_game_keeps_its_own_choice_whatever_the_default() {
    let dir = Scratch::new("per-game");
    let game = game(&dir.0.join("Game"), crate::engine::EngineKind::Mz);
    let mut settings = cfg(json!({ DEFAULT_KEY: false }));
    record_fixture(&mut settings, &game.path, copy_choice(true));
    assert_eq!(recorded(&settings, &game.path), Some(GameMode::GameCopy));
    assert_eq!(mode(&settings, &game), GameMode::GameCopy);
    // Changing the default never switches a game that has a choice.
    settings.insert(DEFAULT_KEY.into(), true.into());
    record_fixture(&mut settings, &game.path, copy_choice(false));
    assert_eq!(mode(&settings, &game), GameMode::LoadTime);
    assert_eq!(layout(&settings, &game), Layout::Thin);
    // Set by hand, translation_mode and working_copy win.
    settings.insert("translation_mode".into(), "copy".into());
    settings.insert("working_copy".into(), "thin".into());
    assert_eq!(mode(&settings, &game), GameMode::GameCopy);
    assert_eq!(layout(&settings, &game), Layout::Thin);
}

#[test]
fn other_engines_are_always_in_a_game_copy() {
    let dir = Scratch::new("engine");
    let game = game(&dir.0.join("Game"), crate::engine::EngineKind::VxAce);
    let mut settings = config::defaults();
    record_fixture(&mut settings, &game.path, copy_choice(false));
    assert!(wants_copy(&settings, &game));
    assert_eq!(layout(&settings, &game), Layout::Full);
}

#[test]
fn a_game_without_a_plugin_list_is_written_into_a_game_copy() {
    let dir = Scratch::new("no-plugins");
    let game = game(&dir.0.join("Game"), crate::engine::EngineKind::Mz);
    std::fs::remove_file(game.path.join("js/plugins.js")).unwrap();
    assert_eq!(mode(&config::defaults(), &game), GameMode::GameCopy);
}

#[test]
fn apply_writes_the_games_mode_into_its_settings() {
    let dir = Scratch::new("apply");
    let game = game(&dir.0.join("Game"), crate::engine::EngineKind::Mz);
    let mut settings = config::defaults();
    apply(&mut settings, &game);
    assert_eq!(settings.value("translation_mode").unwrap(), "load_time");
    assert_eq!(settings.value("working_copy").unwrap(), "thin");
}

#[test]
fn changes_outside_rpgmrt_are_told_from_what_inject_wrote_and_backed_up() {
    let dir = Scratch::new("outside");
    let game = game(&dir.0.join("Game"), crate::engine::EngineKind::Mz);
    let copy = dir.0.join("copy");
    std::fs::create_dir_all(copy.join("data")).unwrap();
    for (name, original, ours) in [
        ("Map001.json", "{\"a\":1}", "{\"a\":\"written\"}"),
        ("Map002.json", "{\"b\":1}", "{\"b\":1}"),
        ("System.json", "{\"c\":1}", "{\"c\":\"written\"}"),
    ] {
        std::fs::write(game.path.join("data").join(name), original).unwrap();
        std::fs::write(copy.join("data").join(name), ours).unwrap();
    }
    // No record (a copy from an older version): RPGT can't tell.
    let changes = outside_changes(&game, &copy).unwrap();
    assert!(changes.outside.is_empty());
    assert_eq!(changes.unrecorded, ["data/Map001.json", "data/System.json"]);

    let visited: BTreeSet<String> = ["Map001.json", "System.json"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    record_written(&game, &copy, &visited).unwrap();
    assert_eq!(outside_changes(&game, &copy).unwrap(), Changes::default());

    // A change by hand is found, and a later Inject that doesn't visit the
    // file never takes it for its own.
    std::fs::write(copy.join("data/System.json"), "{\"c\":\"by hand\"}").unwrap();
    std::fs::write(copy.join("data/Map002.json"), "{\"b\":\"by hand\"}").unwrap();
    let only_map: BTreeSet<String> = ["Map001.json".to_owned()].into();
    record_written(&game, &copy, &only_map).unwrap();
    let changes = outside_changes(&game, &copy).unwrap();
    assert_eq!(changes.outside, ["data/Map002.json", "data/System.json"]);
    assert!(changes.unrecorded.is_empty());

    let paths = outside_data_paths(&game, &copy).unwrap();
    let backup = back_up(&copy, &paths.outside).unwrap().unwrap();
    assert!(backup.starts_with(crate::game_store::copy_path(copy.as_ref(), BACKUP_DIR)));
    assert!(backup
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("data-"));
    assert_eq!(
        std::fs::read_to_string(backup.join("data/System.json")).unwrap(),
        "{\"c\":\"by hand\"}"
    );
    assert!(!backup.join("data/Map001.json").exists());
    // A second backup in the same second gets its own folder.
    let again = back_up(&copy, &paths.outside).unwrap().unwrap();
    assert_ne!(again, backup);
    assert_eq!(back_up(&copy, &[]).unwrap(), None);

    forget_written(&copy).unwrap();
    assert!(!crate::game_store::copy_path(copy.as_ref(), WRITTEN).exists());
    forget_written(&copy).unwrap();
}

#[test]
#[cfg(unix)]
fn a_mode_switch_backup_cannot_write_through_a_link() {
    let dir = Scratch::new("backup-link");
    let copy = dir.0.join("copy");
    let original = dir.0.join("original");
    std::fs::create_dir_all(copy.join("data")).unwrap();
    std::fs::create_dir(&original).unwrap();
    std::fs::write(copy.join("data/System.json"), "edited").unwrap();
    std::os::unix::fs::symlink(&original, copy.join(BACKUP_DIR)).unwrap();

    let error = back_up(&copy, &["data/System.json".into()]).unwrap_err();
    assert!(
        format!("{error:#}").contains("refusing to write through a game link"),
        "{error:#}"
    );
    assert!(std::fs::read_dir(original).unwrap().next().is_none());
    assert_eq!(
        std::fs::read_to_string(copy.join("data/System.json")).unwrap(),
        "edited"
    );
}

#[test]
fn a_game_can_be_translated_on_screen_only() {
    let dir = Scratch::new("draw-time");
    let game = game(&dir.0.join("Game"), crate::engine::EngineKind::Mz);
    let mut settings = config::defaults();
    record_fixture(
        &mut settings,
        &game.path,
        GameMode::parse("draw_time").unwrap(),
    );
    assert_eq!(recorded(&settings, &game.path), Some(GameMode::ScreenOnly));
    assert_eq!(mode(&settings, &game), GameMode::ScreenOnly);
    assert_eq!(layout(&settings, &game), Layout::Thin);
    let mut job = settings.clone();
    apply(&mut job, &game);
    assert_eq!(job.value("translation_mode").unwrap(), "draw_time");
    assert_eq!(job.value("working_copy").unwrap(), "thin");
    // Set by hand, translation_mode wins.
    let mut by_hand = settings.clone();
    by_hand.insert("translation_mode".into(), "load_time".into());
    assert_eq!(mode(&by_hand, &game), GameMode::LoadTime);
    // Choosing a game copy, then load-time, clears the on-screen choice.
    record_fixture(&mut settings, &game.path, GameMode::parse("copy").unwrap());
    assert_ne!(recorded(&settings, &game.path), Some(GameMode::ScreenOnly));
    assert_eq!(mode(&settings, &game), GameMode::GameCopy);
    record_fixture(
        &mut settings,
        &game.path,
        GameMode::parse("load_time").unwrap(),
    );
    assert_eq!(mode(&settings, &game), GameMode::LoadTime);
    assert!(GameMode::parse("thin").is_err());
}

#[test]
#[cfg(unix)]
fn a_mode_switch_preserves_native_data_names() {
    use std::os::unix::ffi::OsStrExt;

    let dir = Scratch::new("backup-native");
    let game = game(&dir.0.join("Game"), crate::engine::EngineKind::Mz);
    let copy = dir.0.join("copy");
    std::fs::create_dir_all(copy.join("data")).unwrap();
    let paths = [b"file\\name.json".as_slice(), b"file\xff.json"]
        .map(|name| Path::new("data").join(std::ffi::OsStr::from_bytes(name)));
    for path in &paths {
        std::fs::write(game.path.join(path), b"original").unwrap();
        std::fs::write(copy.join(path), b"edited").unwrap();
    }
    let changes = outside_data_paths(&game, &copy).unwrap();
    assert_eq!(changes.unrecorded, paths);
    let backup = back_up(&copy, &changes.unrecorded).unwrap().unwrap();
    for path in paths {
        assert_eq!(std::fs::read(backup.join(path)).unwrap(), b"edited");
    }
}

#[test]
fn a_mode_switch_aborts_when_data_in_the_copy_cannot_be_read() {
    let dir = Scratch::new("unreadable-data");
    let game = game(&dir.0.join("Game"), crate::engine::EngineKind::Mz);
    let copy = dir.0.join("copy");
    std::fs::create_dir_all(copy.join("data/System.json")).unwrap();
    std::fs::write(game.path.join("data/System.json"), "{}").unwrap();
    assert!(outside_changes(&game, &copy).is_err());
    assert!(record_written(&game, &copy, &BTreeSet::new()).is_err());
}

#[test]
fn read_written_pins_version_and_parse_errors() {
    let dir = Scratch::new("written-pin");
    let copy = dir.0.join("copy");
    let path = crate::game_store::copy_path(&copy, WRITTEN);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();

    // Valid v1 — parsed once without an intermediate Value map
    std::fs::write(&path, br#"{"v":1,"files":{"Map001.json":"abc"}}"#).unwrap();
    let (written, parses, map_parses) =
        crate::config::count_json_record_parses(|| read_written(&copy));
    let written = written.unwrap();
    assert_eq!((parses, map_parses), (1, 0));
    assert_eq!(written.v, 1);
    assert_eq!(
        written.files.get("Map001.json").map(String::as_str),
        Some("abc")
    );

    // Missing version -> None
    std::fs::write(&path, br#"{"files":{"Map001.json":"abc"}}"#).unwrap();
    assert!(read_written(&copy).is_none());

    // Newer format version (same schema and changed schema) -> None
    for payload in [
        br#"{"v":2,"files":{"Map001.json":"abc"}}"#.as_slice(),
        br#"{"v":2}"#.as_slice(),
    ] {
        std::fs::write(&path, payload).unwrap();
        assert!(read_written(&copy).is_none());
    }

    // Corrupt JSON -> None
    std::fs::write(&path, b"{not json").unwrap();
    assert!(read_written(&copy).is_none());

    // Empty file -> None
    std::fs::write(&path, b"").unwrap();
    assert!(read_written(&copy).is_none());
}
