use rpgt_test_support::test_dir;

use std::fs;
use std::process::Command;

#[test]
fn windows_cli_injects_then_launches_the_game_executable_from_the_copy() {
    let root = std::env::temp_dir().join(format!("rpgt-windows-launch-{}", std::process::id()));
    let original = root.join("Fixture");
    let home = root.join("home");
    fs::create_dir_all(original.join("js")).unwrap();
    fs::write(
        original.join("js/rmmz_core.js"),
        "// synthetic engine marker",
    )
    .unwrap();
    fs::create_dir_all(original.join("data")).unwrap();
    fs::write(original.join("data/System.json"), "{}").unwrap();
    let shell =
        std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/cmd.exe");
    fs::copy(shell, original.join("Game.exe")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(
        home.join("config.json"),
        r#"{"source_language":"Japanese","target_language":"English"}"#,
    )
    .unwrap();
    for command in ["inject", "launch"] {
        let output = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .env("RPGMRT_HOME", &home)
            .arg(command)
            .arg(&original)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{command}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let copy = home.join("games/Fixture.english");
    let log = fs::read_to_string(copy.join("translator_launch.log")).unwrap();
    assert!(log.contains("launch: Game.exe with Windows"), "{log}");
    assert!(!copy.join(".proton").exists());
    assert!(!original.join("translator_launch.log").exists());
    // The console fixture exits on EOF but is detached from the parent CLI.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match fs::remove_dir_all(&root) {
            Ok(()) => break,
            Err(error) if std::time::Instant::now() >= deadline => panic!("{error}"),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(25)),
        }
    }
}

#[test]
fn windows_uses_local_app_data_leaves_roaming_data_and_respects_the_override() {
    let root = std::env::temp_dir().join(format!("rpgt-windows-appdir-{}", std::process::id()));
    let roaming = root.join("roaming");
    let local = root.join("local");
    let override_dir = root.join("custom");
    let original = root.join("Fixture");
    fs::create_dir_all(original.join("js")).unwrap();
    fs::write(original.join("js/rmmz_core.js"), "// synthetic engine").unwrap();
    fs::create_dir_all(original.join("data")).unwrap();
    fs::write(original.join("data/System.json"), "{}").unwrap();
    // An earlier version's roaming data folder with user data in it.
    fs::create_dir_all(roaming.join("RPGMrt/cache")).unwrap();
    fs::write(roaming.join("RPGMrt/cache/sample.json"), "earlier cache").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_rpgt"));
    command
        .env("APPDATA", &roaming)
        .env("LOCALAPPDATA", &local)
        .arg("inject")
        .arg(&original)
        .args(["--lang", "Japanese"]);
    let first = command.env_remove("RPGMRT_HOME").output().unwrap();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(local.join("RPGMrt/games/Fixture.english").is_dir());
    // The roaming folder is left alone: there is no migration.
    assert!(!local.join("RPGMrt/cache/sample.json").exists());
    assert_eq!(
        fs::read(roaming.join("RPGMrt/cache/sample.json")).unwrap(),
        b"earlier cache"
    );
    assert!(!roaming.join("RPGMrt/games").exists());
    let second = command.env("RPGMRT_HOME", &override_dir).output().unwrap();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert!(override_dir.join("games/Fixture.english").is_dir());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn rebuild_and_play_respect_the_stable_copy_lease() {
    let root = test_dir::TestDir::new();
    let original = root.0.join("Fixture");
    let home = root.0.join("home");
    fs::create_dir_all(original.join("js")).unwrap();
    fs::create_dir_all(original.join("data")).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(original.join("js/rmmz_core.js"), "// synthetic layout").unwrap();
    fs::write(original.join("data/System.json"), "{}").unwrap();
    let shell =
        std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/cmd.exe");
    fs::copy(shell, original.join("Game.exe")).unwrap();
    fs::write(
        home.join("config.json"),
        r#"{"source_language":"Japanese","target_language":"English"}"#,
    )
    .unwrap();
    let run = |action, options: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .env("RPGMRT_HOME", &home)
            .arg(action)
            .arg(&original)
            .args(options)
            .output()
            .unwrap()
    };
    let first = run("inject", &[]);
    assert!(first.status.success(), "{first:?}");
    let copy = home.join("games/Fixture.english");
    let save = copy.join("save/file1.rmmzsave");
    fs::create_dir_all(save.parent().unwrap()).unwrap();
    fs::write(&save, b"save to preserve").unwrap();
    let locked_path = home.join("state/locks/play/Fixture.english");
    fs::create_dir_all(locked_path.parent().unwrap()).unwrap();
    let locked = fs::File::create(locked_path).unwrap();
    locked.try_lock().unwrap();
    for (action, options) in [("inject", &["--fresh"][..]), ("launch", &[][..])] {
        let output = run(action, options);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("working copy is in use"),
            "{output:?}"
        );
        assert_eq!(fs::read(&save).unwrap(), b"save to preserve");
        assert!(!fs::read_dir(home.join("games"))
            .unwrap()
            .flatten()
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with(".rpgmrt-rebuild-")));
    }
    drop(locked);
    let rebuilt = run("inject", &["--fresh"]);
    assert!(rebuilt.status.success(), "{rebuilt:?}");
    assert_eq!(fs::read(save).unwrap(), b"save to preserve");
}
