//! Synthetic Unity folders, a fake model on a loopback server and an isolated
//! app home.

use super::lines::{self, Coded};
use super::session::{Session, Translator};
use super::*;
use crate::test_server::{Reply, Script};
use crate::workdir::{self, CopyMode};
use serde_json::{json, Value};
use std::fs;

const DOOR: &str = "扉を開けてください。";
const KEY: &str = "<b>鍵</b>を<color=red>ZMCZ個</color>持っています。";
const ENGLISH: &str = "Start";

fn put(root: &Path, files: &[(&str, &[u8])]) {
    for (name, bytes) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}

fn game(root: &Path) {
    let mut program = vec![0; 64];
    program[..2].copy_from_slice(b"MZ");
    program[60] = 64;
    program.extend_from_slice(b"PE\0\0\x64\x86");
    put(
        root,
        &[
            ("Game.exe", &program),
            ("UnityPlayer.dll", b"MZ"),
            ("Game_Data/globalgamemanagers", b"2022.3.62f2"),
            ("Game_Data/level0", b"scene"),
            ("Game_Data/app.info", b"Company\nA Small Game"),
            ("Game_Data/Managed/a.dll", b"MZ"),
            ("options.txt", b"volume=1"),
            ("readme.txt", b"one"),
        ],
    );
}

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

/// Runs an ignored test of this file in a process with its own app home.
fn child(name: &str) {
    let home = crate::runtime::tests::TestHome::new();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "--nocapture"])
        .arg(format!("engine::unity::tests::{name}"))
        .env("RPGMRT_HOME", home.path())
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && text.contains("1 passed"),
        "{text}"
    );
}

#[test]
fn unity_games_are_listed_with_a_reason_when_they_cannot_be_played() {
    child("library_child");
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
    child("loader_retry_child");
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
    child("saves_child");
}

#[cfg(windows)]
#[test]
fn a_rebuild_leaves_a_junctions_target_alone() {
    child("junction_rebuild_child");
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
    child("empty_rebuild_stage_child");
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
    child("refresh_child");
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
    child("replace_proton_child");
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

#[test]
fn a_menu_in_the_target_language_does_not_settle_the_games_language() {
    child("menu_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn menu_child() {
    use super::source::Source;
    let cfg = crate::config::load_config();
    let game = crate::config::app_dir().join("library/Game");
    let saved = || crate::flow::game_source_language(&cfg, None, &game).unwrap();
    let menus = [
        (
            "English",
            [
                "Start a new game with these settings",
                "Continue from where you left the game",
                "Change the options for sound and music",
                "Are you sure that you want to quit?",
                "There is no saved game in this slot",
                "Press any key to return to the menu",
            ],
            [
                "昨日の夜、森の中で不思議な光を見ました。",
                "あの扉の向こうには何があるのだろう。",
                "鍵がないと、この先へは進めません。",
                "村の人たちは誰も信じてくれなかった。",
            ],
            "Japanese",
        ),
        (
            "German",
            [
                "Ein neues Spiel mit diesen Einstellungen beginnen",
                "Das Spiel an der letzten Stelle fortsetzen",
                "Die Einstellungen für Ton und Musik ändern",
                "Möchtest du das Spiel wirklich beenden?",
                "In diesem Platz ist kein Spielstand vorhanden",
                "Drücke eine Taste, um ins Menü zurückzukehren",
            ],
            [
                "Anoche vi una luz extraña en medio del bosque.",
                "No sé qué hay detrás de esa puerta tan vieja.",
                "Sin la llave no podemos seguir por este camino.",
                "Nadie en el pueblo quiso creer lo que les dije.",
            ],
            "Spanish",
        ),
    ];
    self::game(&game);
    let detected = detect(&game).unwrap();
    for (target, menu, dialogue, language) in menus {
        let _ = fs::remove_file(crate::game_store::source_state_path(&game).unwrap());
        let mut seen: Vec<String> = menu.map(str::to_owned).into();
        let mut source = Source::new(&detected, None, target).unwrap();
        assert_eq!(source.read(&cfg, &game, &seen).unwrap(), None, "{target}");
        assert_eq!(saved(), None);
        assert!(!source.is_unclear());
        seen.extend(dialogue.map(str::to_owned));
        let found = source.read(&cfg, &game, &seen).unwrap();
        assert_eq!(found.as_deref(), Some(language));
        assert_eq!(saved().as_deref(), Some(language));
    }

    // An earlier automatic choice, even the target itself, is corrected.
    let seen: Vec<String> = menus[0].2.map(str::to_owned).into();
    for earlier in ["English", "Korean"] {
        crate::lang::selection::save_detected_source(&game, earlier).unwrap();
        let mut source = Source::new(&detected, None, "English").unwrap();
        let found = source.read(&cfg, &game, &seen).unwrap();
        assert_eq!(found.as_deref(), Some("Japanese"), "{earlier}");
    }
    // The player's is not.
    let mut source = Source::new(&detected, Some("Korean"), "English").unwrap();
    let found = source.read(&cfg, &game, &seen).unwrap();
    assert_eq!(found.as_deref(), Some("Korean"));
    assert_eq!(saved().as_deref(), Some("Japanese"));
}

#[test]
fn a_short_menu_tells_its_language_by_a_script_only_it_uses() {
    use crate::scriptcheck::{detect_source_locally, source_by_script};
    let lines = |lines: &[&str]| {
        lines
            .iter()
            .map(|&line| line.to_owned())
            .collect::<Vec<_>>()
    };
    let menu = lines(&["はじめる", "つづき", "設定", "終わる"]);
    assert_eq!(detect_source_locally(&menu), None);
    assert_eq!(source_by_script(&menu).as_deref(), Some("Japanese"));
    let korean = lines(&["새 게임", "이어하기", "종료"]);
    assert_eq!(source_by_script(&korean).as_deref(), Some("Korean"));
    // Shared scripts, a list of languages and a single line say nothing.
    for unclear in [
        &["开始", "设置", "退出"][..],
        &["Start", "Options", "Quit"],
        &["Начать", "Настройки", "Выход"],
        &[
            "Language",
            "にほんご",
            "한국어",
            "ไทย",
            "English",
            "Français",
        ],
        &["はじめる"],
    ] {
        assert_eq!(source_by_script(&lines(unclear)), None, "{unclear:?}");
    }
}

#[test]
fn the_running_game_gets_translations_from_the_selected_model() {
    child("session_child");
}

fn translate(request: &crate::test_server::Request) -> Reply {
    let answer = |text: &str| match text {
        DOOR => "Please open the door.".to_owned(),
        _ if text.contains("番の家") => {
            let house: String = text.chars().filter(char::is_ascii_digit).collect();
            format!("Nobody lives in house {house} across the river.")
        }
        _ => text
            .replace("鍵", "Keys")
            .replace("を", ": ")
            .replace("個", "")
            .replace("持っています。", " held."),
    };
    let user = request.user();
    if user.starts_with("Reply with exactly: OK") {
        return Reply::chat("OK");
    }
    let single = |line: &str| {
        line.strip_prefix("STRING TO TRANSLATE: ")
            .map(str::to_owned)
    };
    if let Some(text) = user.lines().find_map(single) {
        return Reply::chat(&answer(text.trim()));
    }
    let last = user.lines().last().unwrap_or_default();
    let items: Vec<Value> = serde_json::from_str(last).unwrap_or_default();
    let text = |item: &Value| {
        item.as_str()
            .or(item["t"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let answers: Vec<String> = items.iter().map(|item| answer(&text(item))).collect();
    Reply::chat(&json!(answers).to_string())
}

fn model() -> crate::test_server::Server {
    let mut script = Script::default();
    script.chat(Reply::chat(r#"["uno","dos","tres","cuatro"]"#));
    script.chat(Reply::chat(r#"{"a":"ok"}"#));
    script.respond(translate);
    script.start()
}

fn settings(model: &str, source: Option<&str>) {
    let cfg = json!({
        "config_version": 4,
        "connections": [{"id": "mt", "name": "MT", "address": model, "model": "mt"}],
        "active_connection": "mt",
        "source_language": source.unwrap_or("auto"),
        "target_language": "English",
    });
    fs::write(
        crate::config::app_dir().join("config.json"),
        cfg.to_string(),
    )
    .unwrap();
}

fn ask(session: &Session, lines: &[&str]) -> Vec<(u64, String)> {
    let connection = session.bridge.as_ref().unwrap().connection();
    let lines: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(id, text)| json!({"id": id, "text": text, "codes": rpgt_unity::codes(text)}))
        .collect();
    let mut reply = ureq::post(&connection.url)
        .header("Authorization", format!("Bearer {}", connection.token))
        .header("Content-Type", "application/json")
        .send(json!({"v": 1, "from": "ja", "to": "en", "lines": lines}).to_string())
        .unwrap();
    let reply: Value = serde_json::from_str(&reply.body_mut().read_to_string().unwrap()).unwrap();
    let answers = reply["lines"].as_array().unwrap().iter();
    let mut answers: Vec<_> = answers
        .map(|line| {
            (
                line["id"].as_u64().unwrap(),
                line["text"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    answers.sort();
    answers
}

#[test]
fn dialogue_is_translated_after_a_menu_in_the_target_language() {
    child("menu_session_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn menu_session_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), None);
    let original = home.join("library/Game");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    let translator = || Translator {
        target: Some("English".into()),
        ..Translator::default()
    };
    let session = Session::listen(&detected, &home, translator()).unwrap();
    let menu = [
        "Start a new game with these settings",
        "Continue from where you left the game",
        "Change the options for sound and music",
        "Are you sure that you want to quit?",
        "There is no saved game in this slot",
        "Press any key to return to the menu",
    ];
    assert_eq!(ask(&session, &menu), []);
    let dialogue = [
        DOOR,
        "あの扉の向こうには何があるのだろう。",
        "昨日の夜、森の中で不思議な光を見ました。",
        "村の人たちは誰も信じてくれなかった。",
    ];
    let door = (0, "Please open the door.".to_owned());
    assert!(ask(&session, &dialogue).contains(&door));
    drop((session, model));
    // Text that needs no translation does not wake the model on a later start.
    let mut script = Script::default();
    script.respond(translate);
    let idle = script.start();
    settings(&idle.url(), None);
    let session = Session::listen(&detected, &home, translator()).unwrap();
    assert_eq!(ask(&session, &menu), []);
    drop(session);
    assert_eq!(idle.finish().len(), 0);
    // The next start knows the language, and its translations are ready.
    let session = Session::listen(&detected, &home, translator()).unwrap();
    assert_eq!(ask(&session, &[DOOR]), [door]);
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn session_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), Some("Japanese"));
    let original = home.join("library/Game");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    let translator = || Translator {
        target: Some("English".into()),
        ..Translator::default()
    };
    let keys = "<b>Keys</b>: <color=red>ZMCZ</color> held.".to_owned();
    let door = "Please open the door.".to_owned();

    let session = Session::listen(&detected, &home, translator()).unwrap();
    // The English label and the bare numbers need no translation.
    let answers = ask(&session, &[DOOR, KEY, ENGLISH, "ZMCZ", "3/10", "鍵 3/10"]);
    let count = (5, "Keys 3/10".to_owned());
    assert_eq!(answers, [(0, door.clone()), (1, keys.clone()), count]);
    drop(session);

    // The scan has them now, and Translate has nothing left to do for them.
    let cfg = crate::config::load_config();
    let scan = crate::engine::scan_cfg(&cfg, &detected).unwrap();
    let assets = detected.assets();
    let ex = crate::extract::extract(&detected, scan.as_ref(), assets.as_ref()).unwrap();
    assert!(ex.unique.contains(&DOOR.to_owned()), "{:?}", ex.unique);
    assert_eq!(lines::read(&detected.path).unwrap()[..2], [DOOR, KEY]);

    // Next time they come from the cache, with no model at all.
    drop(model);
    let session = Session::listen(&detected, &home, translator()).unwrap();
    assert_eq!(ask(&session, &[KEY, DOOR]), [(0, keys), (1, door)]);
}

#[test]
fn a_line_in_play_costs_one_request_and_does_not_wait_for_the_disk() {
    child("prompt_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn prompt_child() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    static REQUESTS: AtomicUsize = AtomicUsize::new(0);
    static BROKEN: AtomicBool = AtomicBool::new(false);
    static SAVING: std::sync::Mutex<Option<fs::File>> = std::sync::Mutex::new(None);
    let mut script = Script::default();
    script.respond(|request| {
        REQUESTS.fetch_add(1, SeqCst);
        if BROKEN.load(SeqCst) {
            return Reply::chat(r#"[""]"#);
        }
        if !request.user().contains("森") {
            return translate(request);
        }
        // The cache stays locked until the game has its answer.
        let cache = crate::config::cache_dir().join("japanese_english.json.lock");
        *SAVING.lock().unwrap() = Some(crate::config::lock_file(&cache).unwrap());
        Reply::chat(r#"["I saw a light in the forest."]"#)
    });
    let model = script.start();
    let home = crate::config::app_dir();
    settings(&model.url(), Some("Japanese"));
    let original = home.join("library/Game");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    let translator = Translator {
        target: Some("English".into()),
        ..Translator::default()
    };
    let session = Session::listen(&detected, &home, translator).unwrap();
    assert_eq!(ask(&session, &[DOOR]).len(), 1);
    let checked = REQUESTS.swap(0, SeqCst);
    assert!(checked > 1, "the model is checked first");

    let forest = ask(&session, &["昨日の夜、森の中で不思議な光を見ました。"]);
    SAVING.lock().unwrap().take();
    assert_eq!(forest, [(0, "I saw a light in the forest.".to_owned())]);
    assert_eq!(REQUESTS.load(SeqCst), 1);

    // A line that failed with the model is asked again once the model is well.
    BROKEN.store(true, SeqCst);
    let key = [KEY];
    assert_eq!(ask(&session, &key), []);
    BROKEN.store(false, SeqCst);
    assert_eq!(ask(&session, &key).len(), 1);
}

#[test]
fn lines_on_screen_do_not_wait_until_translate_has_finished() {
    child("guest_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn guest_child() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct Gate {
        guest_waiting: bool,
        guest_answered: bool,
        allow_resume: bool,
    }

    static REQUESTS: AtomicUsize = AtomicUsize::new(0);
    let translate_batches = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(Gate::default()), Condvar::new()));

    let mut script = Script::default();
    let gate_server = Arc::clone(&gate);
    let batches_server = Arc::clone(&translate_batches);
    script.respond(move |request| {
        let body = request.body.to_string();
        if body.contains(DOOR) {
            REQUESTS.fetch_add(1, SeqCst);
            let reply = translate(request);
            let gate_reply = Arc::clone(&gate_server);
            return reply.wait(move || {
                let (lock, cv) = &*gate_reply;
                lock.lock().unwrap().guest_answered = true;
                cv.notify_all();
            });
        }
        if body.contains("川の向こうにある") {
            let n = batches_server.fetch_add(1, SeqCst) + 1;
            let reply = translate(request);
            if n >= 2 {
                let gate_reply = Arc::clone(&gate_server);
                return reply.wait(move || {
                    let (lock, cv) = &*gate_reply;
                    let mut state = lock.lock().unwrap();
                    let deadline = Instant::now() + Duration::from_secs(30);
                    while !state.guest_waiting && !state.allow_resume {
                        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                            panic!("timed out waiting for guest to enter");
                        };
                        let (guard, _) = cv.wait_timeout(state, left).unwrap();
                        state = guard;
                    }
                    while state.guest_answered && !state.allow_resume {
                        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                            panic!("timed out waiting for test to release Translate");
                        };
                        let (guard, _) = cv.wait_timeout(state, left).unwrap();
                        state = guard;
                    }
                    REQUESTS.fetch_add(1, SeqCst);
                });
            }
        }
        REQUESTS.fetch_add(1, SeqCst);
        translate(request)
    });
    let model = script.start();
    let home = crate::config::app_dir();
    settings(&model.url(), Some("Japanese"));
    let original = home.join("library/Long");
    game(&original);
    let scene: Vec<String> = (1..600)
        .map(|house| format!("川の向こうにある{house}番の家には、誰も住んでいません。"))
        .collect();
    fs::write(
        original.join("Game_Data/resources.assets"),
        text_assets(&[("scene.json", &json!(scene).to_string())]),
    )
    .unwrap();
    let detected = detect(&original).unwrap();
    let translator = Translator {
        target: Some("English".into()),
        ..Translator::default()
    };
    let session = Session::listen(&detected, &home, translator.clone()).unwrap();

    let mut ctl = crate::pipeline::Ctl::silent();
    ctl.guests = Some(translator.guests.clone());
    let done_line = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let done_cb = std::sync::Arc::clone(&done_line);
    let scene_check = scene.clone();
    ctl.answered = Some(std::sync::Arc::new(move |cache| {
        let mut slot = done_cb.lock().unwrap();
        if slot.is_none() {
            *slot = scene_check
                .iter()
                .find(|line| cache.get(line).is_some())
                .cloned();
        }
    }));
    let stop = ctl.cancel_trigger();
    let game = detected.clone();
    let guests = translator.guests.clone();
    let translate = std::thread::spawn(move || {
        let _turn = translator.guests.lock_turn();
        let mut cfg = crate::config::load_config();
        crate::flow::translate_drafts_with_session(
            &game,
            &mut cfg,
            None,
            false,
            &mut |_| {},
            &ctl,
            None,
        )
        .unwrap()
    });
    while done_line.lock().unwrap().is_none() && !translate.is_finished() {
        std::thread::sleep(Duration::from_millis(20));
    }
    // Release the held Translate batch as soon as the guest enters the queue,
    // so Translate must yield after its in-flight batch rather than finishing.
    let gate_wait = Arc::clone(&gate);
    let watcher = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !guests.waiting() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (lock, cv) = &*gate_wait;
        lock.lock().unwrap().guest_waiting = true;
        cv.notify_all();
    });
    // A line that isn't in the game's files, and one that Translate has done.
    // Translate has not hit its 10 s periodic checkpoint yet, so guest handoff
    // must flush the cache before the guest reads it.
    let done = done_line.lock().unwrap().clone();
    let answers = ask(&session, &[DOOR, done.as_deref().unwrap()]);
    watcher.join().unwrap();
    assert!(!translate.is_finished(), "Translate is still working");
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert_eq!(answers[0].1, "Please open the door.");
    let before = REQUESTS.load(SeqCst);
    {
        let (lock, cv) = &*gate;
        let mut state = lock.lock().unwrap();
        state.guest_waiting = true;
        state.allow_resume = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while REQUESTS.load(SeqCst) <= before && !translate.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(REQUESTS.load(SeqCst) > before, "Translate went on");
    stop();
    translate.join().unwrap();
}

/// Minimal Unity serialized file with TextAssets and stripped type trees.
fn text_assets(assets: &[(&str, &str)]) -> Vec<u8> {
    let aligned = |bytes: &mut Vec<u8>, value: &str| {
        bytes.extend((value.len() as u32).to_le_bytes());
        bytes.extend(value.as_bytes());
        bytes.resize(bytes.len().next_multiple_of(4), 0);
    };
    let mut metadata = b"2022.3.62f1\0".to_vec();
    metadata.extend(19_u32.to_le_bytes());
    metadata.push(0);
    metadata.extend(1_u32.to_le_bytes());
    metadata.extend(49_u32.to_le_bytes());
    metadata.push(0);
    metadata.extend((-1_i16).to_le_bytes());
    metadata.extend([0; 16]);
    metadata.extend((assets.len() as u32).to_le_bytes());
    let mut objects = Vec::new();
    for (index, (name, text)) in assets.iter().enumerate() {
        metadata.resize(metadata.len().next_multiple_of(4), 0);
        let offset = objects.len();
        aligned(&mut objects, name);
        aligned(&mut objects, text);
        metadata.extend((index as u64 + 1).to_le_bytes());
        metadata.extend((offset as u32).to_le_bytes());
        metadata.extend(((objects.len() - offset) as u32).to_le_bytes());
        metadata.extend(0_u32.to_le_bytes());
    }
    metadata.extend([0; 9]);
    let offset = (20 + metadata.len()).next_multiple_of(16);
    let mut file = Vec::new();
    file.extend((metadata.len() as u32).to_be_bytes());
    file.extend(((offset + objects.len()) as u32).to_be_bytes());
    file.extend(17_u32.to_be_bytes());
    file.extend((offset as u32).to_be_bytes());
    file.extend([0; 4]);
    file.extend(metadata);
    file.resize(offset, 0);
    file.extend(objects);
    file
}

#[test]
fn translate_defers_a_handful_of_ambiguous_labels_to_play() {
    child("sparse_translate_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn sparse_translate_child() {
    let home = crate::config::app_dir();
    let ctl = crate::pipeline::Ctl::silent();
    for (folder, label, text, fallback) in [
        ("Empty", "scene.txt", "42", true),
        ("Sparse", "scene.txt", "Alpha\nBeta\nDelta\nGamma", true),
        (
            "Dialogue",
            "scene.txt",
            "Die Brücke führt zum blauen Haus hinter dem alten Wald.",
            false,
        ),
        (
            "Table",
            "dialogue.csv",
            "key,en,de\na,Open the door,Öffne die Tür",
            false,
        ),
    ] {
        let original = home.join("library").join(folder);
        game(&original);
        fs::write(
            original.join("Game_Data/resources.assets"),
            text_assets(&[(label, text)]),
        )
        .unwrap();
        let detected = detect(&original).unwrap();
        let mut cfg = Settings::default();
        let mut notice = false;
        let result = crate::flow::translate_and_inject(
            &detected,
            &mut cfg,
            None,
            false,
            false,
            &mut |text| notice |= text == crate::flow::TRANSLATE_DURING_PLAY,
            &ctl,
            || panic!("no translation can be written yet"),
        );
        assert_eq!(notice, fallback, "{folder}");
        if fallback {
            let (stats, injected) = result.unwrap();
            assert!(stats.translate_during_play && injected.is_none());
            assert_eq!(stats.unique, if folder == "Sparse" { 4 } else { 0 });
        } else {
            assert_eq!(result.err().unwrap().to_string(), crate::flow::PICK_SOURCE);
        }
    }
}

#[test]
fn a_short_menu_can_use_the_game_title_without_pinning_its_language() {
    child("short_menu_title_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn short_menu_title_child() {
    use super::source::Source;
    let home = crate::config::app_dir();
    let original = home.join("library/Menu");
    game(&original);
    let name = "ふしぎなものがたり";
    fs::write(
        original.join("Game_Data/app.info"),
        format!("Company\n{name}"),
    )
    .unwrap();
    let detected = detect(&original).unwrap();
    let cfg = Settings::default();
    let label = "はじめる";
    let untold = home.join("library/Untold");
    game(&untold);
    let other = detect(&untold).unwrap();
    let read = |source: &mut Source, text: &[&str]| {
        let lines = text.iter().map(|text| text.to_string()).collect::<Vec<_>>();
        source.read(&cfg, &original, &lines).unwrap()
    };
    for (target, menu) in [
        ("English", vec!["Start", "Continue"]),
        ("English", vec![name]),
        ("English", vec![label, "이어하기"]),
        ("English", vec![label, "Français"]),
        ("Japanese", vec![label]),
    ] {
        let mut source = Source::new(&detected, None, target).unwrap();
        assert_eq!(read(&mut source, &menu), None, "{target} {menu:?}");
    }
    // Its labels are enough for this session, when nothing else tells.
    let menu = ["New Game", "Options", "Gallery", "Quit Game"];
    let japanese = ["新規", "続ける", "アルバム", "設定", "CI-EN", "終了"];
    let notice = ["このゲームはまだ作っているところです。", "Press Key"];
    for (target, menu, found) in [
        ("French", &menu[..], Some("English")),
        ("French", &menu[..3], None),
        ("English", &menu[..], None),
        ("English", &japanese[..], Some("Japanese")),
        ("English", &notice[..], Some("Japanese")),
    ] {
        let mut source = Source::new(&other, None, target).unwrap();
        assert_eq!(read(&mut source, menu).as_deref(), found, "{target}");
    }
    let mut source = Source::new(&detected, None, "English").unwrap();
    assert_eq!(read(&mut source, &[label]).as_deref(), Some("Japanese"));
    assert_eq!(
        crate::flow::game_source_language(&cfg, None, &original).unwrap(),
        None
    );

    let mut cache = TranslationCache::for_game(&original, "Japanese", "English").unwrap();
    cache.put(label, "Start the game");
    cache.flush().unwrap();
    let session = Session::listen(
        &detected,
        &home,
        Translator {
            target: Some("English".into()),
            ..Translator::default()
        },
    )
    .unwrap();
    assert_eq!(ask(&session, &[label]), [(0, "Start the game".into())]);
    drop(session);
    assert_eq!(
        read(
            &mut source,
            &[
                label,
                "Anoche vi una luz extraña en medio del bosque.",
                "Sin la llave no podemos seguir por este camino.",
                "Nadie en el pueblo quiso creer lo que les dije.",
                "No sé qué hay detrás de esa puerta tan vieja.",
            ],
        )
        .as_deref(),
        Some("Spanish")
    );
    assert_eq!(
        crate::flow::game_source_language(&cfg, None, &original)
            .unwrap()
            .as_deref(),
        Some("Spanish")
    );
}

#[test]
fn a_short_first_menu_is_translated_once_the_files_tell_its_language() {
    child("menu_before_translate_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn menu_before_translate_child() {
    let home = crate::config::app_dir();
    let original = home.join("library/Menu");
    game(&original);
    // Chinese or Japanese.
    let label = "開始";
    let lines = [
        "扉を開けてください。",
        "ここで少し待ってください。",
        "一緒に村へ帰りましょう。",
        "あなたの出番です。",
    ];
    // It has both languages, and shows one.
    let english = [
        "Please open the door before the night begins.",
        "Wait here for a moment, I will come back soon.",
        "Let us go home to the village together.",
        "Now it is your turn to speak with them.",
    ];
    let [dialogue, english] = [lines, english].map(|lines| json!(lines).to_string());
    fs::write(
        original.join("Game_Data/resources.assets"),
        text_assets(&[("scene.json", &dialogue), ("scene-en.json", &english)]),
    )
    .unwrap();
    for (source, label) in [("Japanese", label), ("English", "Start")] {
        let mut cache = TranslationCache::for_game(&original, source, "French").unwrap();
        cache.put(label, "Commencer");
        cache.flush().unwrap();
        let session = Session::listen(
            &detect(&original).unwrap(),
            &home,
            Translator {
                target: Some("French".into()),
                ..Translator::default()
            },
        )
        .unwrap();
        assert_eq!(ask(&session, &[label]), [(0, "Commencer".into())]);
        drop(session);
        fs::remove_dir_all(home.join("state/unity-lines")).unwrap();
    }
}

#[test]
fn shipped_unity_text_is_prepared_on_translate_and_shared_with_play() {
    child("shipped_translate_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn shipped_translate_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), None);
    let original = home.join("library/Shipped");
    game(&original);
    let asset = original.join("Game_Data/resources.assets");
    let escaped = r"扉を開けてください。\n先に進んでください。";
    let dialogue = json!([
        "Start",
        DOOR,
        escaped.replace(r"\n", "\n"),
        "ここで少し待ってください。",
        "一緒に村へ帰りましょう。"
    ])
    .to_string()
    .replacen('[', "[NaN,", 1);
    fs::write(
        &asset,
        text_assets(&[
            ("scene.json", &dialogue),
            (
                "table.csv",
                "key,en,ja\na,Hidden English,あなたの出番です。",
            ),
        ]),
    )
    .unwrap();
    let game = detect(&original).unwrap();
    let cfg = crate::config::load_config();
    assert!(crate::extract::extract(
        &game,
        crate::engine::scan_cfg(&cfg, &game).unwrap().as_ref(),
        game.assets().as_ref()
    )
    .unwrap()
    .unique
    .is_empty());
    assert!(!shipped_file(&game).unwrap().exists());
    let copy =
        workdir::prepare_with_mode(&game, "English", "English", CopyMode::Reuse, &mut |_| {})
            .unwrap();
    let guard = |path: &Path| crate::platform::verify_write(&copy, path);
    rpgt_unity::install::install(
        &rpgt_unity::GameCopy::new(&copy, &guard),
        &Default::default(),
    )
    .unwrap();
    let mut run_cfg = cfg.clone();
    let ctl = crate::pipeline::Ctl::silent();
    let normal = crate::engine::scan_cfg(&run_cfg, &game).unwrap();
    let stats = crate::pipeline::translate_game_ctl(
        &game,
        &mut run_cfg,
        normal.as_ref(),
        Some(1),
        false,
        &mut |_| {},
        &ctl,
    )
    .unwrap();
    assert_eq!(stats.source_lang, "Japanese");
    assert_eq!(stats.translated, 1);
    assert_eq!(
        super::session::known(&original, "Japanese", "English").unwrap(),
        [(DOOR.into(), "Please open the door.".into())]
    );

    let record = shipped::read(&original).unwrap().unwrap();
    assert!(record.lines.iter().any(|line| line == "あなたの出番です。"));
    assert!(!record
        .lines
        .iter()
        .any(|line| line.contains("Hidden English")));
    let cache_path = shipped_file(&game).unwrap();
    let before = fs::read(&cache_path).unwrap();
    let fields: serde_json::Value = serde_json::from_slice(&before).unwrap();
    assert!(fields.get("neutral").is_none() && fields.get("localized").is_none());
    shipped::prepare(&game, &cfg, &ctl, &mut |_| {}).unwrap();
    assert_eq!(before, fs::read(&cache_path).unwrap());

    lines::add(&original, [DOOR].into_iter()).unwrap();
    let scope = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let assets = game.assets();
    let extracted = crate::extract::extract(&game, scope.as_ref(), assets.as_ref()).unwrap();
    assert_eq!(
        extracted
            .locations
            .iter()
            .filter(|(_, _, text)| text == DOOR)
            .count(),
        1
    );

    let canonical = Coded::new(&lines::display(escaped)).text;
    let mut cache = TranslationCache::for_game(&original, "Japanese", "English").unwrap();
    cache.put(&canonical, "Please open the door.\nThen walk ahead.");
    cache.flush().unwrap();
    let injected =
        crate::flow::inject_game(&game, &cfg, "Japanese", "English", false, &mut |_| {}, &ctl)
            .unwrap();
    assert_eq!(injected.applied, 2);
    let seeded = fs::read_to_string(copy.join("BepInEx/Translation/en/Text/rpgt.txt")).unwrap();
    assert_eq!(seeded.lines().count(), 3);
    assert!(seeded.contains(r"=Please open the door.\\nThen walk ahead."));
    assert!(seeded.contains(r"=Please open the door.\nThen walk ahead."));
    let session = Session::listen(
        &game,
        &copy,
        Translator {
            source: Some("Japanese".into()),
            target: Some("English".into()),
            ..Translator::default()
        },
    )
    .unwrap();
    assert_eq!(
        ask(&session, &[DOOR, escaped]),
        [
            (0, "Please open the door.".into()),
            (1, r"Please open the door.\nThen walk ahead.".into()),
        ]
    );
    let hash = crate::rpgmaker::text_key(DOOR);
    let old_location = crate::cache::location_key(lines::FILE, &[Seg::Idx(0)], None);
    let before_edit = cache.edit_snapshot(&hash, &old_location);
    let mut after_edit = before_edit.clone();
    after_edit.replace(
        &hash,
        true,
        crate::cache::Entry::new(
            "Open the door, please.",
            crate::cache::Provenance::new(crate::cache::Pass::Manual, None, true),
        ),
    );
    crate::cache::edit_update(
        &original,
        ("Japanese", "English"),
        (&hash, &old_location),
        &before_edit,
        &after_edit,
        true,
    )
    .unwrap();
    let scope = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let extracted = crate::extract::extract(&game, scope.as_ref(), assets.as_ref()).unwrap();
    assert!(extracted.locations.iter().any(|(file, path, text)| {
        file == lines::FILE && *path == [Seg::Idx(0)] && text == DOOR
    }));
    assert!(super::session::known(&original, "Japanese", "English")
        .unwrap()
        .contains(&(DOOR.into(), "Open the door, please.".into())));

    fs::write(
        &asset,
        text_assets(&[("scene.txt", "お茶を飲みましょう。")]),
    )
    .unwrap();
    shipped::prepare(&game, &cfg, &ctl, &mut |_| {}).unwrap();
    assert_ne!(before, fs::read(cache_path).unwrap());
    assert_eq!(
        shipped::read(&original).unwrap().unwrap().lines,
        ["お茶を飲みましょう。"]
    );

    let long_line = "長い文章が続きます。".repeat(2000);
    fs::write(
        &asset,
        text_assets(&[("scene.txt", &format!("明日また会いましょう。\n{long_line}"))]),
    )
    .unwrap();
    for _ in 0..2 {
        let mut warned = false;
        shipped::prepare(&game, &cfg, &ctl, &mut |line| {
            warned |= line.contains("safety limit");
        })
        .unwrap();
        assert!(warned);
        assert_eq!(
            shipped::read(&original).unwrap().unwrap().lines,
            ["明日また会いましょう。"]
        );
    }
}

#[test]
fn unity_live_scan_keeps_seen_locations_without_opening_shipped_text() {
    child("unity_live_scan_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_live_scan_child() {
    let original = crate::config::app_dir().join("library/Live");
    game(&original);
    let game = detect(&original).unwrap();
    let path = shipped_file(&game).unwrap();
    // A live request can still work when the large shipped list is unreadable.
    fs::create_dir_all(path).unwrap();
    lines::add(&original, ["先に行きます。", DOOR].into_iter()).unwrap();
    let only = [DOOR.to_owned()].into_iter().collect();
    let scan = Scan::live(&game, &only).unwrap();
    let assets = game.assets();
    let ex = crate::extract::extract(&game, &scan, assets.as_ref()).unwrap();
    assert_eq!(ex.unique, [DOOR]);
    assert_eq!(
        ex.locations,
        [(lines::FILE.to_owned(), vec![Seg::Idx(1)], DOOR.to_owned())]
    );
}

#[test]
fn unity_live_cache_reuses_answers_until_the_pair_changes_on_disk() {
    child("unity_live_cache_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_live_cache_child() {
    let original = crate::config::app_dir().join("library/LiveCache");
    game(&original);
    let mut persisted = TranslationCache::for_game(&original, "Japanese", "English").unwrap();
    persisted.put(DOOR, "Please open the door.");
    persisted.flush().unwrap();
    let mut live = super::live_cache::LiveCache::default();
    let mut read = || {
        live.read(&original, "Japanese", "English")
            .unwrap()
            .get(DOOR)
            .unwrap()
            .as_ptr()
    };
    let first = read();
    assert_eq!(first, read(), "unchanged requests reuse the same cache");
    persisted.put(DOOR, "Open the door, please.");
    persisted.flush().unwrap();
    assert_eq!(
        live.read(&original, "Japanese", "English")
            .unwrap()
            .get(DOOR),
        Some("Open the door, please.")
    );
    assert_eq!(
        crate::cache::body_parse_count(&persisted.path),
        0,
        "LiveCache refresh after a same-process flush must reuse the in-memory pair"
    );
}

#[test]
fn unity_prepare_scans_assets_once_and_reuses_snapshot_for_inject() {
    child("unity_prepare_once_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_prepare_once_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), None);
    let original = home.join("library/ShippedOnce");
    game(&original);
    let asset = original.join("Game_Data/resources.assets");
    let dialogue = json!([
        "Start",
        DOOR,
        "ここで少し待ってください。",
        "一緒に村へ帰りましょう。",
        "共通の台詞です。"
    ])
    .to_string();
    let csv = "key,en,ja\na,Hidden English,あなたの出番です。\nb,Shared line.,共通の台詞です。";
    let loc_json = r#"{"en":"English table line.","ja":"表の日本語テキストです。"}"#;
    fs::write(
        &asset,
        text_assets(&[
            ("scene.json", &dialogue),
            ("table.csv", csv),
            ("loc.json", loc_json),
        ]),
    )
    .unwrap();
    let game = detect(&original).unwrap();
    let cfg = crate::config::load_config();
    let ctl = crate::pipeline::Ctl::silent();

    // 1. Cold shipped::prepare with two-locale tables walks assets once and
    // produces the exact same lines and catalog as a direct locale scan.
    shipped::reset_test_counters();
    let snapshot = shipped::prepare(&game, &cfg, &ctl, &mut |_| {}).unwrap();
    assert_eq!(
        shipped::test_scan_runs(),
        1,
        "prepare must walk Unity assets once when localization tables match the detected source"
    );
    assert_eq!(shipped::test_read_calls(), 0);
    assert_eq!(snapshot.source.as_deref(), Some("Japanese"));
    assert_eq!(snapshot.target, "English");
    assert!(snapshot.lines.iter().any(|l| l == "あなたの出番です。"));
    assert!(snapshot
        .lines
        .iter()
        .any(|l| l == "表の日本語テキストです。"));
    assert!(!snapshot
        .lines
        .iter()
        .any(|l| l.contains("Hidden English") || l.contains("English table line")));

    // Compare against the old direct two-pass read_game_until result.
    let direct = rpgt_unity::assets::read_game_until(
        &game.path,
        rpgt_unity::assets::Options {
            source_locale: Some("ja"),
            locale_key: Some(&|label| {
                let key = crate::lang::canonical_lang_key(label);
                (key != "unknown" && crate::lang::code(&key).is_some()).then_some(key)
            }),
            is_translatable: &|text| {
                let text = Coded::new(text).text;
                crate::engine::is_translatable(&text)
                    && crate::scriptcheck::may_be_source(&text, "Japanese", "English")
            },
        },
        &|| false,
    );
    let expected_lines: Vec<String> = direct.lines.iter().map(|l| l.text.clone()).collect();
    let expected_catalog = super::catalog::describe(&direct);
    assert_eq!(snapshot.lines, expected_lines);
    let snapshot_json = serde_json::to_value(snapshot.as_ref()).unwrap();
    assert_eq!(snapshot_json["version"], 2);
    assert_eq!(
        snapshot_json["catalog"],
        serde_json::to_value(&expected_catalog).unwrap()
    );
    // Snapshot file is still persisted on disk for Play/Library/Editor/later runs.
    let cache_path = shipped_file(&game).unwrap();
    assert!(cache_path.exists());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(&cache_path).unwrap()).unwrap(),
        snapshot_json
    );

    // 2. Full cold translate_and_inject walks assets once and never re-parses
    // the snapshot file during translate or inject.
    let copy =
        workdir::prepare_with_mode(&game, "English", "English", CopyMode::Reuse, &mut |_| {})
            .unwrap();
    let guard = |path: &Path| crate::platform::verify_write(&copy, path);
    rpgt_unity::install::install(
        &rpgt_unity::GameCopy::new(&copy, &guard),
        &Default::default(),
    )
    .unwrap();
    fs::remove_file(&cache_path).unwrap();
    shipped::reset_test_counters();
    let mut run_cfg = cfg.clone();
    let (stats, injected) = crate::flow::translate_and_inject(
        &game,
        &mut run_cfg,
        Some(1),
        false,
        false,
        &mut |_| {},
        &ctl,
        || {},
    )
    .unwrap();
    assert_eq!(stats.source_lang, "Japanese");
    assert_eq!(stats.translated, 1);
    assert!(injected.is_some());
    assert_eq!(
        shipped::test_scan_runs(),
        1,
        "cold translate_and_inject must walk Unity assets once"
    );
    assert_eq!(
        shipped::test_read_calls(),
        0,
        "cold translate_and_inject must hand the in-memory snapshot to translate and inject without re-parsing it"
    );

    // 3. GUI PendingInjection path also reuses the in-memory snapshot.
    fs::remove_file(&cache_path).unwrap();
    shipped::reset_test_counters();
    let mut run_cfg = cfg.clone();
    let stats = crate::flow::translate_drafts_with_session(
        &game,
        &mut run_cfg,
        Some(1),
        false,
        &mut |_| {},
        &ctl,
        None,
    )
    .unwrap();
    let pending = crate::flow::PendingInjection::for_translation(&game, run_cfg, &stats).unwrap();
    assert!(pending
        .when_closed(&game, false, &mut |_| {}, &ctl)
        .unwrap()
        .is_some());
    assert_eq!(shipped::test_scan_runs(), 1);
    assert_eq!(
        shipped::test_read_calls(),
        0,
        "PendingInjection::when_closed must not re-parse the snapshot file"
    );

    // 4. Warm run reads the cached snapshot once in prepare, walks 0 times,
    // and never re-parses it in translate or inject.
    shipped::reset_test_counters();
    let mut run_cfg = cfg.clone();
    let (_, injected) = crate::flow::translate_and_inject(
        &game,
        &mut run_cfg,
        Some(1),
        false,
        false,
        &mut |_| {},
        &ctl,
        || {},
    )
    .unwrap();
    assert!(injected.is_some());
    assert_eq!(shipped::test_scan_runs(), 0);
    assert_eq!(
        shipped::test_read_calls(),
        1,
        "warm translate_and_inject must parse the cached snapshot only once"
    );
}

#[test]
fn unity_live_does_not_reread_lines_json_and_preserves_indexes_after_restart() {
    child("unity_live_lines_store_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_live_lines_store_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), Some("Japanese"));
    let original = home.join("library/LinesStore");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    // Seed existing seen lines before the session starts.
    lines::add(&original, [DOOR, KEY].into_iter()).unwrap();
    let translator = || Translator {
        target: Some("English".into()),
        ..Translator::default()
    };

    let session = Session::listen(&detected, &home, translator()).unwrap();
    let line1 = "1番の家の前を通った。";
    let line2 = "2番の家の前を通った。";
    let ans1 = ask(&session, &[line1]);
    assert_eq!(ans1.len(), 1);
    let reads_after_batch1 = lines::read_count(&original);
    assert!(
        reads_after_batch1 >= 1,
        "initial load should have read lines.json once"
    );

    let ans2 = ask(&session, &[line2]);
    assert_eq!(ans2.len(), 1);
    assert_eq!(
        lines::read_count(&original),
        reads_after_batch1,
        "second batch must not re-read lines.json"
    );
    drop(session);

    // After restart, existing indexes must be unchanged and new lines appended in order.
    let persisted = lines::read(&original).unwrap();
    assert_eq!(persisted, [DOOR, KEY, line1, line2]);

    let restarted = Session::listen(&detected, &home, translator()).unwrap();
    let line3 = "3番の家の前を通った。";
    let ans3 = ask(&restarted, &[line3]);
    assert_eq!(ans3.len(), 1);
    drop(restarted);
    assert_eq!(
        lines::read(&original).unwrap(),
        [DOOR, KEY, line1, line2, line3]
    );
}

#[test]
fn unity_live_notes_game_once_for_two_batches() {
    child("unity_live_note_game_once_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_live_note_game_once_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), Some("Japanese"));
    let original = home.join("library/NoteOnce");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    let session = Session::listen(
        &detected,
        &home,
        Translator {
            target: Some("English".into()),
            ..Translator::default()
        },
    )
    .unwrap();

    assert_eq!(ask(&session, &["1番の家の前を通った。"]).len(), 1);
    assert_eq!(ask(&session, &["2番の家の前を通った。"]).len(), 1);
    // Drop joins the worker thread so post-reply bookkeeping for batch 2 is complete.
    drop(session);

    assert_eq!(
        crate::cache::note_game_count(&original),
        1,
        "note_game must run once across two live batches"
    );
}

#[test]
fn unity_live_requests_match_standard_scan_pipeline() {
    child("unity_live_requests_identity_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn unity_live_requests_identity_child() {
    let home = crate::config::app_dir();
    let original = home.join("library/RequestIdentity");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    let inputs = [DOOR, KEY];

    // 1. Capture requests sent by the standard Scan::live + pipeline::translate_only path.
    let before_server = model();
    settings(&before_server.url(), Some("Japanese"));
    lines::add(&original, inputs.into_iter()).unwrap();
    let mut cfg = crate::config::try_load_config().unwrap();
    cfg.insert("source_language".into(), "Japanese".into());
    cfg.insert("target_language".into(), "English".into());
    let only: std::collections::HashSet<String> = inputs
        .iter()
        .map(|raw| Coded::new(&lines::display(raw)).text)
        .collect();
    let scan = Scan::live(&detected, &only).unwrap();
    let ctl = crate::pipeline::Ctl::silent();
    crate::pipeline::translate_only(
        &detected,
        &mut cfg,
        &scan,
        &only,
        &mut |_| {},
        &ctl,
        None,
        None,
    )
    .unwrap();
    let before_requests: Vec<Value> = before_server
        .finish()
        .into_iter()
        .map(|req| req.body)
        .collect();
    let before_cache = TranslationCache::for_game(&original, "Japanese", "English").unwrap();
    let before_answers: Vec<Option<String>> = inputs
        .iter()
        .enumerate()
        .map(|(i, raw)| {
            let coded = Coded::new(&lines::display(raw));
            lines::answer(&before_cache, Some(i), &coded.text).map(|ans| coded.restore(&ans))
        })
        .collect();

    // 2. Clear cache and lines.json, then run the exact same lines through the live Session.
    let _ = fs::remove_dir_all(crate::config::cache_dir());
    let _ = fs::remove_file(crate::game_store::unity_lines(&original).unwrap());
    let after_server = model();
    settings(&after_server.url(), Some("Japanese"));
    let session = Session::listen(
        &detected,
        &home,
        Translator {
            target: Some("English".into()),
            ..Translator::default()
        },
    )
    .unwrap();
    let live_answers = ask(&session, &inputs);
    drop(session);
    let after_requests: Vec<Value> = after_server
        .finish()
        .into_iter()
        .map(|req| req.body)
        .collect();

    assert_eq!(
        before_requests, after_requests,
        "live Unity worker must send identical requests to the standard pipeline"
    );
    let after_answers: Vec<Option<String>> =
        live_answers.into_iter().map(|(_, t)| Some(t)).collect();
    assert_eq!(before_answers, after_answers);
}
