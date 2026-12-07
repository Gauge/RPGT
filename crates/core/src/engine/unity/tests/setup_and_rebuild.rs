//! Unity setup, build sharing, rebuilds, and save preservation tests.

use super::*;

#[test]
fn unity_codes_become_codes_the_pipeline_protects() {
    let coded = Coded::new(KEY);
    assert_eq!(coded.text, r"鍵\C[1]を\C[2]\V[3]個\C[4]持っています。");
    assert_eq!(coded.restore(&coded.text), KEY);
    assert_eq!(
        coded.restore(r"Key\C[1]: \C[2]\V[3]\C[4] held"),
        "<b>Key</b>: <color=red>ZMCZ</color> held"
    );
    assert_eq!(Coded::new("<b><i>扉</i></b>").text, "扉");
    assert_eq!(Coded::new(r"\C[1]扉<b>鍵").text, r"\C[1]扉\C[2]鍵");
}

#[test]
fn a_line_with_more_numbers_than_xunity_tells_apart_is_left_alone() {
    let line = |numbers: u8| {
        let code = |n| format!("ZM{}Z ", char::from(b'C' + n));
        Coded::new(&format!(
            "鍵 {}",
            (0..numbers).map(code).collect::<String>()
        ))
        .text
    };
    assert!(lines::is_translatable(&line(32)));
    assert!(!lines::is_translatable(&line(33)));
}

#[test]
fn only_files_of_the_engines_build_are_shared_with_the_original() {
    let data = "Game_Data";
    let shared = |name: &str| files::is_built(Path::new(name), data);
    for name in [
        "Game.exe",
        "MonoBleedingEdge/a.dll",
        "Game_Data/level12",
        "game_data/globalgamemanagers.assets",
        "Game_Data/il2cpp_data/Metadata/global-metadata.dat",
        "Game_Data/StreamingAssets/a.bundle",
    ] {
        assert!(shared(name), "{name}");
    }
    for name in [
        "save1",
        "x.ini",
        "Saves/level3",
        "Save_Data/level3",
        "Saves/globalgamemanagers",
        "Saves/global-metadata.dat",
        "Saves/a.bundle",
        "Saves/a.assets",
        "a.resource",
        ".saves/slot1",
        "Game_Data/level",
        "Game_Data/Saves/level3",
        "Game_Data/StreamingAssets/a.json",
    ] {
        assert!(!shared(name), "{name}");
        assert!(files::is_games(Path::new(name)), "{name}");
    }
    for name in [
        "../save1",
        ".proton/pfx/user.reg",
        ".rpgmrt-source",
        "BepInEx/core/a.txt",
        ".doorstop_version",
    ] {
        assert!(!files::is_games(Path::new(name)), "{name}");
    }
}

#[test]
fn unity_games_are_listed_with_a_reason_when_they_cannot_be_played() {
    child("setup_and_rebuild::library_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn library_child() {
    let home = crate::config::app_dir();
    let library = home.join("library");
    game(&library.join("Playable"));
    game(&library.join("Outer/Inner"));
    game(&library.join("Guarded"));
    put(&library, &[("Guarded/EasyAntiCheat/a.dll", b"MZ")]);
    game(&library.join("Modded"));
    put(&library, &[("Modded/BepInEx/core/a.dll", b"MZ")]);
    game(&library.join("Native"));
    let metadata = [0xAF, 0x1B, 0xB1, 0xFA, 31, 0, 0, 0];
    put(
        &library,
        &[
            ("Native/GameAssembly.dll", b"MZ"),
            (
                "Native/Game_Data/il2cpp_data/Metadata/global-metadata.dat",
                &metadata,
            ),
        ],
    );
    let row = |name: &str| {
        let cfg = crate::config::load_config();
        let rows = crate::library::list_dir_with_config(&library, &cfg);
        rows.into_iter().find(|row| row.name == name).unwrap()
    };
    let playable = row("Playable");
    assert!(playable.supported, "{}", playable.note);
    assert_eq!(
        (playable.engine, playable.title.as_str()),
        (EngineKind::Unity, "A Small Game")
    );
    assert!(row("Outer").supported);
    for (name, reason) in [("Guarded", "Easy Anti-Cheat"), ("Modded", "mod loader")] {
        let row = row(name);
        assert!(
            !row.supported && row.note.contains(reason),
            "{name}: {}",
            row.note
        );
        assert_eq!(row.engine, EngineKind::Unity);
    }
    // This one has a page, which names the setting it needs.
    let native = row("Native");
    assert!(native.supported && native.il2cpp && !playable.il2cpp);
    let start = || {
        let path = native.path.to_str().unwrap();
        crate::runner::select_launch_copy(path, None, "English", &mut |_| {})
    };
    assert_eq!(start().unwrap_err().to_string(), super::IL2CPP_OFF);
    assert!(!crate::workdir::copies_dir().exists());
    let game = Game::detect(native.path.to_str().unwrap()).unwrap();
    let opened = super::session::Session::start(&game, &home, None, None, &mut |_| {});
    assert_eq!(opened.err().unwrap().to_string(), super::IL2CPP_OFF);
    fs::write(home.join("config.json"), r#"{"unity_il2cpp": true}"#).unwrap();
    super::check_setting(&game).unwrap();
}

#[test]
fn play_and_rebuild_handle_a_remembered_loader_failure() {
    child("setup_and_rebuild::loader_retry_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn loader_retry_child() {
    let home = crate::config::app_dir();
    let original = home.join("original");
    game(&original);
    put(
        &original,
        &[("Game_Data/Managed/mscorlib.dll", b"invalid metadata")],
    );
    let game = Game::detect(original.to_str().unwrap()).unwrap();
    let prepare = |mode| workdir::prepare_with_mode(&game, "English", "English", mode, &mut |_| {});
    let copy = prepare(CopyMode::Reuse).unwrap();
    let player = rpgt_unity::detect(&copy).unwrap();
    assert!(
        player.has_mono_loader_api(),
        "unreadable metadata cannot establish stripping"
    );
    let first = super::failures::LoaderBuild::new(&player, &original).unwrap();
    first.remember().unwrap();
    let other = home.join("other");
    fs::create_dir(&other).unwrap();
    let unrelated = super::failures::LoaderBuild::new(&player, &other).unwrap();
    unrelated.remember().unwrap();

    let guard = |path: &Path| crate::platform::verify_write(&copy, path);
    let guarded = rpgt_unity::GameCopy::new(&copy, &guard);
    let install = || {
        rpgt_unity::install::install(
            &guarded,
            &rpgt_unity::packages::Files::from([(
                "winhttp.dll".into(),
                b"stand-in proxy".to_vec(),
            )]),
        )
        .unwrap()
    };
    install();
    let start = || Session::start(&game, &copy, None, None, &mut |_| {});
    let super::session::Play::Plain(message) = start().unwrap() else {
        panic!("Play must disable a loader with a confirmed startup failure");
    };
    assert!(message.contains("opens without translation"));
    assert!(message.contains("Rebuild"));
    assert!(!copy.join("winhttp.dll").exists());

    install();
    put(&copy, &[("winhttp.dll", b"modified proxy")]);
    let problem = start()
        .err()
        .expect("Play must not load the modified proxy");
    assert!(problem.to_string().contains("was changed"));
    assert!(problem.to_string().contains("Choose Rebuild"));
    assert_eq!(
        fs::read(copy.join("winhttp.dll")).unwrap(),
        b"modified proxy"
    );

    put(&original, &[("Game_Data/level1", b"new scene")]);
    workdir::refresh_unity_for_play(&copy, &mut |_| {}).unwrap();
    assert!(
        first.failed().unwrap(),
        "automatic updates leave previous failures alone"
    );
    let updated =
        super::failures::LoaderBuild::new(&rpgt_unity::detect(&copy).unwrap(), &original).unwrap();
    updated.remember().unwrap();

    assert_eq!(prepare(CopyMode::Rebuild).unwrap(), copy);
    assert!(!first.failed().unwrap());
    assert!(!updated.failed().unwrap());
    assert!(unrelated.failed().unwrap());
    assert!(!copy.join("winhttp.dll").exists());
    assert_eq!(
        fs::read(original.join("Game_Data/Managed/mscorlib.dll")).unwrap(),
        b"invalid metadata"
    );
}

#[test]
fn an_il2cpp_game_is_prepared_before_its_first_start() {
    let dir = crate::runtime::tests::TestHome::new();
    let copy = dir.path();
    assert!(!super::needs_preparing(copy), "Mono needs nothing");
    put(copy, &[("GameAssembly.dll", b"MZ")]);
    assert!(super::needs_preparing(copy));

    let before = std::time::SystemTime::now() - std::time::Duration::from_secs(5);
    let after = before + std::time::Duration::from_secs(60);
    let failed =
        |started, running: &dyn Fn() -> bool| super::wait_prepared(copy, started, running).is_err();
    assert!(failed(before, &|| false), "the game closed");
    put(copy, &[("BepInEx/LogOutput.log", b"")]);
    assert!(failed(before, &|| true), "the loader went on without it");

    // An older log says nothing about this start.
    let polls = std::cell::Cell::new(0);
    let running = || {
        polls.set(polls.get() + 1);
        if polls.get() == 2 {
            put(copy, &[(rpgt_unity::install::PREPARED, b"x")]);
        }
        true
    };
    super::wait_prepared(copy, after, running).unwrap();
    assert_eq!(polls.get(), 2);
    assert!(!super::needs_preparing(copy));
}

#[test]
fn a_rebuild_keeps_saves_made_in_the_game_folder() {
    child("setup_and_rebuild::saves_child");
}

#[cfg(windows)]
#[test]
fn a_rebuild_leaves_a_junctions_target_alone() {
    child("setup_and_rebuild::junction_rebuild_child");
}

#[cfg(windows)]
#[test]
#[ignore = "runs as a child with an isolated app home"]
fn junction_rebuild_child() {
    let home = crate::config::app_dir();
    let original = home.join("library/Game");
    game(&original);
    let detected = Game::detect(&original.to_string_lossy()).unwrap();
    let prepare =
        |mode| workdir::prepare_with_mode(&detected, "English", "English", mode, &mut |_| {});
    let copy = prepare(CopyMode::Reuse).unwrap();
    put(&copy, &[("Saves/slot", b"local progress")]);
    let external = home.join("external saves");
    put(&external, &[("nested/slot", b"external progress")]);
    let junction = copy.join("Synced Saves");
    let output = std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&external)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "creating junction: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read(junction.join("nested/slot")).unwrap(),
        b"external progress"
    );
    let entry = fs::read_dir(&copy)
        .unwrap()
        .map(|entry| entry.unwrap())
        .find(|entry| entry.path() == junction)
        .unwrap();
    assert!(crate::platform::is_link(&entry.metadata().unwrap()));
    let kind = entry.file_type().unwrap();
    assert!(kind.is_symlink() && !kind.is_dir() && !kind.is_file());

    assert_eq!(prepare(CopyMode::Rebuild).unwrap(), copy);
    assert_eq!(
        fs::read(copy.join("Saves/slot")).unwrap(),
        b"local progress"
    );
    assert!(!junction.exists());
    assert_eq!(
        fs::read(external.join("nested/slot")).unwrap(),
        b"external progress"
    );
    assert_eq!(fs::read_dir(external.join("nested")).unwrap().count(), 1);
}

#[test]
fn unity_recovers_empty_rebuild_stages() {
    child("setup_and_rebuild::empty_rebuild_stage_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn empty_rebuild_stage_child() {
    let original = crate::config::app_dir().join("library/Game");
    game(&original);
    let detected = Game::detect(&original.to_string_lossy()).unwrap();
    let prepare =
        |mode| workdir::prepare_with_mode(&detected, "English", "English", mode, &mut |_| {});
    let copy = prepare(CopyMode::Reuse).unwrap();
    put(&copy, &[("Saves/slot", b"progress")]);
    let stage = |timestamp| {
        copy.with_file_name(format!(
            ".rpgmrt-rebuild-{}-{timestamp}-456",
            copy.file_name().unwrap().to_string_lossy()
        ))
    };
    let empty = stage(123);
    let other_empty = stage(124);
    fs::create_dir(&empty).unwrap();
    fs::create_dir(&other_empty).unwrap();
    let new_level = "Game_Data/level1";
    put(&original, &[(new_level, b"updated scene")]);
    workdir::refresh_unity_for_play(&copy, &mut |_| {}).unwrap();
    assert_eq!(fs::read(copy.join(new_level)).unwrap(), b"updated scene");
    assert!(!empty.exists());
    assert!(!other_empty.exists());

    fs::create_dir(&empty).unwrap();
    assert_eq!(prepare(CopyMode::Rebuild).unwrap(), copy);
    assert!(!empty.exists());
    assert_eq!(fs::read(copy.join("Saves/slot")).unwrap(), b"progress");

    put(&empty, &[("previous/Saves/slot", b"staged progress")]);
    let error = prepare(CopyMode::Rebuild).unwrap_err();
    assert!(format!("{error:#}").contains("missing rebuild journal"));
    assert_eq!(
        fs::read(empty.join("previous/Saves/slot")).unwrap(),
        b"staged progress"
    );
}

#[test]
fn play_renews_only_changed_unity_builds() {
    child("setup_and_rebuild::refresh_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn refresh_child() {
    let apps = crate::config::app_dir().join("steamapps");
    let original = apps.join("common/Fixture");
    game(&original);
    let manifest = apps.join("appmanifest_123.acf");
    let state = |flags| {
        fs::write(
            &manifest,
            format!("\"AppState\"\n{{\n\"installdir\" \"Fixture\"\n\"StateFlags\" \"{flags}\"\n}}"),
        )
        .unwrap();
    };
    state(4);
    let detected = Game::detect(&original.to_string_lossy()).unwrap();
    let copy = workdir::prepare_with_mode(
        &detected,
        "English",
        "English",
        CopyMode::Reuse,
        &mut |_| {},
    )
    .unwrap();
    let save = "Saves/slot";
    let downloaded = "Game_Data/StreamingAssets/download.bundle";
    put(
        &copy,
        &[
            (save, b"progress"),
            (downloaded, b"downloaded by the game"),
            ("debug.log", b"written by the game"),
            (".proton/pfx/user.reg", b"preferences"),
            ("BepInEx/old.txt", b"installed"),
            ("rpgt-unity.json", b"{\"v\":1,\"files\":{}}"),
        ],
    );
    let replace = |root: &Path, rel: &str, bytes: &[u8]| {
        let file = root.join(rel);
        let temp = file.with_extension("test-new");
        fs::write(&temp, bytes).unwrap();
        fs::rename(temp, file).unwrap();
    };
    let refresh = || workdir::refresh_unity_for_play(&copy, &mut |_| {});
    #[cfg(target_os = "windows")]
    let backups = {
        crate::platform::backup_unity_saves(
            &detected.path,
            &copy,
            Path::new(&detected.data_base),
            false,
            &mut |_| {},
        );
        let key = crate::cache::game_key(&detected.path).unwrap();
        let backups = crate::config::app_dir()
            .join("state/unity-save-backups")
            .join(key);
        assert!(backups.join("first-play").is_dir());
        backups
    };
    put(
        &original,
        &[
            ("options.txt", b"new player options"),
            (save, b"original save"),
        ],
    );
    refresh().unwrap();
    assert!(copy.join("BepInEx/old.txt").is_file());

    replace(&original, "Game_Data/level0", b"patched scene");
    put(
        &original,
        &[
            ("Game_Data/StreamingAssets/extra.bundle", b"new bundle"),
            ("Game_Data/StreamingAssets/jé.bundle", b"unicode bundle"),
        ],
    );
    state(4 | 256);
    let mut notes = Vec::new();
    let (previous, current) =
        workdir::refresh_unity_for_play(&copy, &mut |note| notes.push(note.to_owned())).unwrap();
    assert_eq!(previous, copy);
    assert!(!current, "A fallback must not receive the Steam ID");
    assert!(!workdir::unity_build_is_current(&original, &copy));
    assert_eq!(
        notes,
        ["Playing the previous Unity version (Steam is updating the original)."]
    );
    assert_eq!(fs::read(copy.join("Game_Data/level0")).unwrap(), b"scene");
    fs::write(&manifest, [0xff]).unwrap();
    notes.clear();
    workdir::refresh_unity_for_play(&copy, &mut |note| notes.push(note.to_owned())).unwrap();
    assert_eq!(
        notes,
        ["Playing the previous Unity version (Could not read Steam's install information)."]
    );
    fs::create_dir_all(apps.join("downloading/123")).unwrap();
    state(4 | 2 | 1024);
    assert!(refresh().unwrap().1, "The updated copy can use Steam");
    assert!(workdir::unity_build_is_current(&original, &copy));
    assert_eq!(
        fs::read(copy.join("Game_Data/level0")).unwrap(),
        b"patched scene"
    );
    assert!(copy
        .join("Game_Data/StreamingAssets/extra.bundle")
        .is_file());
    assert_eq!(
        fs::read(copy.join(downloaded)).unwrap(),
        b"downloaded by the game"
    );
    assert!(!copy.join("BepInEx").exists());
    assert_eq!(fs::read(copy.join(save)).unwrap(), b"progress");
    assert_eq!(
        fs::read(copy.join("debug.log")).unwrap(),
        b"written by the game"
    );
    assert_eq!(
        fs::read(copy.join(".proton/pfx/user.reg")).unwrap(),
        b"preferences"
    );
    replace(&original, "Game_Data/level0", b"second update");
    state(4 | 2 | 1024 | 512 | 1048576);
    put(
        &original,
        &[(crate::game_store::UNITY_FILES, b"invalid save inventory")],
    );
    notes.clear();
    workdir::refresh_unity_for_play(&copy, &mut |note| notes.push(note.to_owned())).unwrap();
    assert!(notes
        .iter()
        .any(|note| note == "Playing the previous Unity version (The rebuild failed)."));
    assert_eq!(
        fs::read(copy.join("Game_Data/level0")).unwrap(),
        b"patched scene"
    );
    fs::remove_file(original.join(crate::game_store::UNITY_FILES)).unwrap();
    fs::remove_file(original.join("Game_Data/StreamingAssets/extra.bundle")).unwrap();
    refresh().unwrap();
    assert_eq!(
        fs::read(copy.join("Game_Data/level0")).unwrap(),
        b"second update"
    );
    assert!(!copy.join("Game_Data/StreamingAssets/extra.bundle").exists());
    assert_eq!(
        fs::read(copy.join(downloaded)).unwrap(),
        b"downloaded by the game"
    );

    replace(&copy, "Game_Data/level0", b"external change");
    refresh().unwrap();
    assert_eq!(
        fs::read(copy.join("Game_Data/level0")).unwrap(),
        b"second update"
    );
    fs::remove_file(copy.join("Game_Data/globalgamemanagers")).unwrap();
    refresh().unwrap();
    assert!(copy.join("Game_Data/globalgamemanagers").is_file());
    assert_eq!(fs::read(copy.join(save)).unwrap(), b"progress");
    workdir::alias_launch_copy(&copy, &original, &mut |_| {}).unwrap();
    put(
        &copy,
        &[("BepInEx/old.txt", b"must survive the alias check")],
    );
    refresh().unwrap();
    assert!(copy.join("BepInEx/old.txt").is_file());
    fs::remove_file(copy.join(".rpgmrt-unity-build.json")).unwrap();
    put(&copy, &[("BepInEx/old.txt", b"older copy")]);
    refresh().unwrap();
    assert!(!copy.join("BepInEx").exists());
    assert_eq!(fs::read(copy.join(save)).unwrap(), b"progress");

    #[cfg(target_os = "windows")]
    {
        let rebuilds = || {
            fs::read_dir(&backups)
                .unwrap()
                .filter(|entry| {
                    entry
                        .as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with("rebuild-")
                })
                .count()
        };
        assert_eq!(
            rebuilds(),
            0,
            "automatic refresh keeps only the first-Play backup"
        );
        workdir::prepare_with_mode(
            &detected,
            "English",
            "English",
            CopyMode::Rebuild,
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(rebuilds(), 1, "a requested rebuild makes another backup");
    }

    replace(&original, "Game.exe", b"");
    refresh().unwrap();
    assert!(fs::metadata(copy.join("Game.exe")).unwrap().len() > 0);
    let canonical = workdir::read_source(&copy).unwrap().unwrap().original;
    let key = crate::cache::game_key(&canonical).unwrap();
    fs::rename(&original, apps.join("missing")).unwrap();
    notes.clear();
    workdir::refresh_unity_for_play(&copy, &mut |note| notes.push(note.to_owned())).unwrap();
    assert_eq!(notes.len(), 1);
    assert!(notes[0].starts_with("Playing the previous Unity version"));
    let offline = crate::runner::detect_play_original(&original, "English").unwrap();
    assert_eq!(offline.engine, EngineKind::Unity);
    assert_eq!(crate::cache::game_key(&offline.path).unwrap(), key);
    assert_eq!(
        crate::runner::select_launch_copy(
            &original.to_string_lossy(),
            Some("English"),
            "English",
            &mut |_| {}
        )
        .unwrap(),
        copy
    );
    assert_eq!(fs::read(copy.join(save)).unwrap(), b"progress");
    fs::remove_file(copy.join("Game.exe")).unwrap();
    assert!(refresh().is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn replacing_proton_saves_backs_up_the_copy_prefix() {
    child("setup_and_rebuild::replace_proton_child");
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "runs as a child with an isolated app home"]
fn replace_proton_child() {
    let original = crate::config::app_dir().join("library/Game");
    game(&original);
    let relative = "pfx/drive_c/users/steamuser/AppData/LocalLow/Company/A Small Game/slot";
    put(
        &original,
        &[
            (relative, b"original save"),
            ("pfx/user.reg", b"WINE REGISTRY Version 2"),
        ],
    );
    fs::create_dir(original.join("pfx/dosdevices")).unwrap();
    std::os::unix::fs::symlink(crate::config::app_dir(), original.join("pfx/dosdevices/z:"))
        .unwrap();
    let detected = Game::detect(&original.to_string_lossy()).unwrap();
    let prepare =
        |mode| workdir::prepare_with_mode(&detected, "English", "English", mode, &mut |_| {});
    let copy = prepare(CopyMode::Reuse).unwrap();
    assert!(!copy.join("pfx").exists());
    let own = ".proton/pfx/user.reg";
    put(&copy, &[(own, b"copy registry")]);
    prepare(CopyMode::ReplaceSaves).unwrap();
    assert!(!copy.join(own).exists());
    let backups = copy.join(crate::game_store::BACKUP_DIR);
    let backup = fs::read_dir(backups)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(fs::read(backup.join(own)).unwrap(), b"copy registry");
    assert_eq!(
        fs::read(copy.join(".proton/rpgt-restore-saves/files/Company/A Small Game/slot")).unwrap(),
        b"original save"
    );
    assert_eq!(fs::read(original.join(relative)).unwrap(), b"original save");
    fs::remove_file(original.join("Game_Data/app.info")).unwrap();
    prepare(CopyMode::ReplaceSaves).unwrap();
    assert!(crate::platform::unity_replacement_pending(&copy).unwrap());
    assert_eq!(fs::read(backup.join(own)).unwrap(), b"copy registry");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn saves_child() {
    let original = crate::config::app_dir().join("library/Game");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    let prepare =
        |mode| workdir::prepare_with_mode(&detected, "English", "English", mode, &mut |_| {});
    let copy = prepare(CopyMode::Reuse).unwrap();
    assert_eq!(workdir::recorded_layout(&copy), Some(workdir::Layout::Thin));
    put(
        &copy,
        &[
            ("Saves/slot1", b"progress"),
            ("Saves/level3", b"third"),
            ("Saves/a.bundle", b"packed"),
            (".saves/slot1", b"hidden"),
            (".doorstop_version", b"4"),
            ("options.txt", b"volume=99"),
            (".proton/pfx/user.reg", b"settings"),
            ("BepInEx/core/a.dll", b"tool"),
        ],
    );
    // The player's Steam client updates the game.
    put(
        &original,
        &[("readme.txt", b"a newer one"), ("Game_Data/level1", b"new")],
    );
    let rebuilt = prepare(CopyMode::Rebuild).unwrap();
    let read = |name: &str| fs::read_to_string(rebuilt.join(name)).unwrap_or_default();
    assert_eq!(read("Saves/slot1"), "progress");
    assert_eq!(read("options.txt"), "volume=99");
    assert_eq!(read(".proton/pfx/user.reg"), "settings");
    assert_eq!(read("readme.txt"), "a newer one");
    assert_eq!(read("Game_Data/level1"), "new");
    assert!(!rebuilt.join("BepInEx").exists());
    assert_eq!(fs::read(original.join("options.txt")).unwrap(), b"volume=1");
    assert_eq!(read("Saves/level3"), "third");
    assert_eq!(read("Saves/a.bundle"), "packed");
    assert_eq!(read(".saves/slot1"), "hidden");
    assert!(!rebuilt.join(".doorstop_version").exists());
    // Saves stay saves after a second rebuild.
    let again = prepare(CopyMode::Rebuild).unwrap();
    assert_eq!(fs::read(again.join("Saves/slot1")).unwrap(), b"progress");
    assert_eq!(fs::read(again.join("options.txt")).unwrap(), b"volume=99");
}
