use rpgt_test_support::pin;
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn cli(root: &Path, args: &[&str]) -> (Output, String) {
    pin::copy_mode(&root.join("home"));
    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .env("RPGMRT_HOME", root.join("home"))
        .args(args)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out, text)
}

#[test]
fn old_engine_refusals_are_named_in_scan_and_library() {
    let root = std::env::temp_dir().join(format!("rpgt-legacy-{}", std::process::id()));
    let library = root.join("library");
    for (folder, label, engine, marker) in [
        ("VxData", "VX", "VX", "Game.rvdata"),
        ("VxArchive", "VX", "VX", "Game.rgss2a"),
        ("VxRuntime", "VX", "VX", "RGSS200.ade"),
        ("XpData", "XP", "XP", "Data/Actors.rxdata"),
        ("XpArchive", "XP", "XP", "Game.rgssad"),
        ("XpRuntime", "XP", "XP", "RGSS102.ade"),
        ("Database", "2K/2K3", "2000/2003", "RPG_RT.ldb"),
        ("MapFiles", "2K/2K3", "2000/2003", "Map0001.lmu"),
    ] {
        let game = library.join(folder);
        write(&game.join(marker), "");
        let reason = format!("RPG Maker {engine} is not supported yet");
        let (out, text) = cli(&root, &["scan", game.to_str().unwrap()]);
        assert!(!out.status.success() && text.contains(&reason), "{text}");
        let (out, text) = cli(&root, &["library", "--path", library.to_str().unwrap()]);
        assert!(out.status.success(), "{text}");
        // The library names the engine the way the other folders are labelled.
        let row = text.lines().find(|l| l.starts_with(folder)).unwrap();
        let listed = format!("RPG Maker {engine} — not supported");
        assert!(row.contains(label) && row.contains(&listed), "{row}");
    }

    fs::remove_dir_all(root).unwrap();
}

/// A minimal VX Ace System record: `RPG::System` with a game title.
fn vx_ace_system(title: &str) -> Vec<u8> {
    let mut bytes = vec![4, 8, b'o', b':', 5 + 11];
    bytes.extend(b"RPG::System");
    bytes.extend([5 + 1, b':', 5 + 11]);
    bytes.extend(b"@game_title");
    bytes.extend([b'I', b'"', 5 + title.len() as u8]);
    bytes.extend(title.as_bytes());
    bytes.extend([5 + 1, b':', 5 + 1, b'E', b'T']);
    bytes
}

#[test]
fn vx_ace_is_scanned_listed_and_unpacked_into_its_copy() {
    let root = std::env::temp_dir().join(format!("rpgt-vxace-{}", std::process::id()));
    let library = root.join("library");
    let game = library.join("AceData");
    fs::create_dir_all(game.join("Data")).unwrap();
    fs::write(game.join("Data/System.rvdata2"), vx_ace_system("Sample")).unwrap();
    write(
        &game.join("Game.ini"),
        "[Game]\nLibrary=System\\RGSS301.dll\nTitle=Sample\n",
    );
    let (out, text) = cli(&root, &["scan", game.to_str().unwrap()]);
    assert!(
        out.status.success() && text.contains("Engine:  VXAce"),
        "{text}"
    );
    assert!(text.contains("By category:"), "{text}");
    let (out, text) = cli(&root, &["library", "--path", library.to_str().unwrap()]);
    assert!(out.status.success(), "{text}");
    let row = text.lines().find(|l| l.starts_with("AceData")).unwrap();
    assert!(
        row.contains("VXAce") && !row.contains("not supported"),
        "{row}"
    );

    let before = fs::read(game.join("Data/System.rvdata2")).unwrap();
    let (out, text) = cli(
        &root,
        &[
            "inject",
            game.to_str().unwrap(),
            "--lang",
            "Japanese",
            "--mode",
            "copy",
        ],
    );
    assert!(out.status.success(), "{text}");
    assert_eq!(fs::read(game.join("Data/System.rvdata2")).unwrap(), before);
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn nested_web_game_is_classified_and_scanned_from_its_own_folder() {
    let root = std::env::temp_dir().join(format!("rpgt-nested-web-{}", std::process::id()));
    let library = root.join("library");
    let outer = library.join("Download");
    let game = outer.join("Game_EN");
    write(&game.join("js/rpg_core.js"), "// MV");
    write(
        &game.join("data/System.json"),
        r#"{"gameTitle":"Test title"}"#,
    );
    write(&outer.join("Copy/js/rpg_core.js"), "// copy");
    write(&outer.join("Copy/data/System.json"), "{}");
    let marker = outer.join("Copy/.rpgmrt-source");
    write(&marker, game.to_str().unwrap());

    let (out, text) = cli(&root, &["scan", outer.to_str().unwrap()]);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains(&rpgt::platform::shown_path(&game.canonicalize().unwrap()))
            && text.contains("Engine:  MV"),
        "{text}"
    );
    let (out, text) = cli(&root, &["library", "--path", library.to_str().unwrap()]);
    assert!(out.status.success(), "{text}");
    let row = text.lines().find(|l| l.starts_with("Download")).unwrap();
    assert!(row.contains("MV") && row.contains("todo"), "{row}");

    fs::remove_file(marker).unwrap();
    let (out, text) = cli(&root, &["scan", outer.to_str().unwrap()]);
    assert!(
        !out.status.success() && text.contains("multiple RPG Maker games"),
        "{text}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn scan_names_the_engine_of_a_folder_it_cannot_translate() {
    let root = std::env::temp_dir().join(format!("rpgt-named-engine-{}", std::process::id()));
    for (folder, files, engine) in [
        ("godot", &["Game.x86_64", "Game.pck"][..], "Godot"),
        ("gamemaker", &["Game.exe", "data.win"][..], "GameMaker"),
        (
            "nwjs",
            &["Launcher.exe", "Binaries/nw.dll", "Packages/Data.pak"][..],
            "HTML5",
        ),
    ] {
        let game = root.join(folder);
        for file in files {
            write(&game.join(file), "");
        }
        let (out, text) = cli(&root, &["scan", game.to_str().unwrap()]);
        assert!(
            !out.status.success()
                && text.contains(&format!(
                    "Unsupported engine: {engine} (RPG Maker MV, MZ and VX Ace"
                )),
            "{folder}: {text}"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn map_json_without_engine_scripts_does_not_assign_an_engine() {
    let root = std::env::temp_dir().join(format!("rpgt-map-only-{}", std::process::id()));
    let game = root.join("Game");
    write(&game.join("www/data/Map001.json"), "{}");
    let (out, text) = cli(&root, &["scan", game.to_str().unwrap()]);
    assert!(
        !out.status.success() && text.contains("Unsupported engine: unknown"),
        "{text}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn mac_bundle_scans_and_injects_without_a_windows_executable() {
    for (engine, core) in [("MV", "js/rpg_core.js"), ("MZ", "js/rmmz_core.js")] {
        for www in [false, true] {
            check_mac_bundle(engine, core, www);
        }
    }
}

fn check_mac_bundle(engine: &str, core: &str, www: bool) {
    let root =
        std::env::temp_dir().join(format!("rpgt-bundle-{engine}{www}-{}", std::process::id()));
    let game = root.join("library/Fixture");
    let rel = if www {
        "Game.app/Contents/Resources/app.nw/www"
    } else {
        "Game.app/Contents/Resources/app.nw"
    };
    let source = r#"{"gameTitle":"テストゲーム"}"#;
    write(&game.join(rel).join("data/System.json"), source);
    write(&game.join(rel).join(core), "// core");
    write(&game.join(rel).join("js/plugins.js"), "var $plugins = [];");
    write(
        &game.join(rel).join("package.json"),
        r#"{"name":"fixture"}"#,
    );
    write(
        &root.join("home/config.json"),
        r#"{"source_language":"Japanese","target_language":"English"}"#,
    );
    let key = rpgt::rpgmaker::text_key("テストゲーム");
    write(
        &root.join("home/cache/japanese_english.json"),
        &serde_json::json!({key: "Test game"}).to_string(),
    );

    for selected in [game.clone(), game.join("Game.app")] {
        let (out, text) = cli(&root, &["scan", selected.to_str().unwrap()]);
        assert!(out.status.success(), "{text}");
        assert!(
            text.contains(&format!("Engine:  {engine}")) && text.contains("Exe:     (none)"),
            "{text}"
        );
    }
    let (out, text) = cli(&root, &["inject", game.to_str().unwrap()]);
    assert!(
        out.status.success() && text.contains("Applied 1 string(s)"),
        "{text}"
    );
    let copy = root.join("home/games/Fixture.english");
    assert!(fs::read_to_string(copy.join(rel).join("data/System.json"))
        .unwrap()
        .contains("Test game"));
    assert_eq!(
        fs::read_to_string(game.join(rel).join("data/System.json")).unwrap(),
        source
    );
    for selected in [&game, &copy] {
        let (out, text) = cli(&root, &["launch", selected.to_str().unwrap()]);
        assert!(
            !out.status.success() && text.contains("Play requires a Windows .exe"),
            "{text}"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

fn mv_fixture(game: &Path) {
    write(&game.join("www/js/rpg_core.js"), "// MV");
    write(&game.join("www/data/System.json"), "{}");
}

#[test]
fn wrapper_depth_is_bounded_and_documentation_does_not_block_discovery() {
    let root = std::env::temp_dir().join(format!("rpgt-depth-{}", std::process::id()));
    let library = root.join("library");
    for depth in 1..=4 {
        let wrapper = library.join(format!("Depth{depth}"));
        let mut game = wrapper.clone();
        for level in 1..=depth {
            for name in ["Read Me", "Notes.TXT", "Homepage.url", "LICENSE.md"] {
                write(&game.join(name), "documentation");
            }
            game = game.join(format!("Level{level}"));
        }
        mv_fixture(&game);

        let (out, text) = cli(&root, &["scan", wrapper.to_str().unwrap()]);
        if depth <= 3 {
            assert!(out.status.success(), "{text}");
            assert!(
                text.contains(&format!(
                    "Game:    {}",
                    rpgt::platform::shown_path(&game.canonicalize().unwrap())
                )),
                "{text}"
            );
        } else {
            assert!(
                !out.status.success() && text.contains("Unsupported engine: unknown"),
                "{text}"
            );
        }
    }

    let (out, text) = cli(&root, &["library", "--path", library.to_str().unwrap()]);
    assert!(out.status.success(), "{text}");
    for depth in 1..=4 {
        let folder = format!("Depth{depth}");
        let row = text.lines().find(|l| l.starts_with(&folder)).unwrap();
        let expected = if depth <= 3 { "todo" } else { "skip" };
        assert!(row.contains(expected), "{row}");
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn wrapper_discovery_stops_at_game_content_and_excluded_folders() {
    let root = std::env::temp_dir().join(format!("rpgt-excluded-{}", std::process::id()));
    for (folder, nested) in [
        ("Hidden", ".hidden"),
        ("Dependencies", "node_modules"),
        ("Backup", "Data/Backup"),
        ("Bundle", "Broken.app/Contents/Resources/Nested"),
        ("Copy", "Managed"),
        ("Mixed", "Outer/Inner"),
    ] {
        let wrapper = root.join(folder);
        mv_fixture(&wrapper.join(nested));
        if folder == "Copy" {
            write(&wrapper.join("Managed/.rpgmrt-source"), "");
        } else if folder == "Mixed" {
            write(&wrapper.join("payload.bin"), "not a sidecar");
        }
        let (out, text) = cli(&root, &["scan", wrapper.to_str().unwrap()]);
        assert!(
            !out.status.success() && text.contains("Unsupported engine: unknown"),
            "{text}"
        );
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn two_games_at_the_end_of_a_wrapper_chain_are_refused() {
    let root = std::env::temp_dir().join(format!("rpgt-ambiguous-{}", std::process::id()));
    let library = root.join("library");
    let outer = library.join("Archive");
    mv_fixture(&outer.join("Extracted/A"));
    mv_fixture(&outer.join("Extracted/B"));

    let reason = "multiple RPG Maker games";
    let (out, text) = cli(&root, &["scan", outer.to_str().unwrap()]);
    assert!(!out.status.success() && text.contains(reason), "{text}");
    let (out, text) = cli(&root, &["library", "--path", library.to_str().unwrap()]);
    assert!(out.status.success() && text.contains(reason), "{text}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn legacy_game_subfolder_is_recognised_beside_the_launcher() {
    let root = std::env::temp_dir().join(format!("rpgt-legacy-wrapped-{}", std::process::id()));
    let library = root.join("library");
    let outer = library.join("Archive");
    write(&outer.join("Release/game/RPG_RT.ldb"), "");
    write(&outer.join("Release/game/Map0001.lmu"), "");
    write(&outer.join("Release/Start.exe"), "");
    write(&outer.join("Release/runtime.ini"), "");

    let reason = "RPG Maker 2000/2003 is not supported yet";
    for selected in [outer.clone(), outer.join("Release")] {
        let (out, text) = cli(&root, &["scan", selected.to_str().unwrap()]);
        assert!(!out.status.success() && text.contains(reason), "{text}");
    }
    let (out, text) = cli(&root, &["library", "--path", library.to_str().unwrap()]);
    assert!(
        out.status.success() && text.contains("RPG Maker 2000/2003 — not supported"),
        "{text}"
    );
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn installers_are_named_in_scan_and_library() {
    let root = std::env::temp_dir().join(format!("rpgt-installer-{}", std::process::id()));
    let library = root.join("library");

    let mut pe = vec![0; 128];
    pe[..2].copy_from_slice(b"MZ");
    pe[60] = 64;
    pe[64..68].copy_from_slice(b"PE\0\0");
    let markers: &[(&str, &[u8])] = &[
        ("InstallShield", b"MSCF\0\0\0\0"),
        ("Inno", b"Inno Setup Setup Data"),
        ("NSIS", b"\xef\xbe\xad\xdeNullsoftInst"),
        ("SevenZip", b"7z\xbc\xaf\x27\x1c"),
    ];
    let reason = "this is an installer, not a game folder: install or unpack it first";
    for (kind, marker) in markers {
        let folder = library.join(kind);
        write(&folder.join("Instructions.TXT"), "documentation");
        let mut installer = pe.clone();
        installer.extend_from_slice(marker);
        fs::write(folder.join("download.EXE"), installer).unwrap();
        let (out, text) = cli(&root, &["scan", folder.to_str().unwrap()]);
        assert!(!out.status.success() && text.contains(reason), "{text}");
    }

    let ordinary = library.join("Ordinary");
    write(&ordinary.join("placeholder.txt"), "");
    fs::write(ordinary.join("application.exe"), pe).unwrap();

    let (out, text) = cli(&root, &["library", "--path", library.to_str().unwrap()]);
    assert!(out.status.success(), "{text}");
    for (kind, _) in markers {
        let row = text.lines().find(|l| l.starts_with(kind)).unwrap();
        assert!(row.contains(reason), "{row}");
    }
    let row = text.lines().find(|l| l.starts_with("Ordinary")).unwrap();
    assert!(row.contains("Unknown engine — not supported"), "{row}");
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn nested_linux_build_scans_without_an_exe_and_play_refuses_it() {
    let root = std::env::temp_dir().join(format!("rpgt-linux-{}", std::process::id()));
    let outer = root.join("Archive");
    let game = outer.join("Release/Fixture");
    mv_fixture(&game);
    write(&game.join("nw"), "\x7fELF");
    write(&game.join("Game.desktop"), "[Desktop Entry]\nExec=./nw\n");

    let (out, text) = cli(&root, &["scan", outer.to_str().unwrap()]);
    assert!(
        out.status.success() && text.contains("Exe:     (none)"),
        "{text}"
    );
    let (out, text) = cli(&root, &["launch", outer.to_str().unwrap()]);
    assert!(
        !out.status.success() && text.contains("Play requires a Windows .exe"),
        "{text}"
    );
    assert!(!root.join("home/games/Fixture.english").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn wrapper_extras_are_ignored_but_an_executable_or_second_folder_blocks_descent() {
    let root = std::env::temp_dir().join(format!("rpgt-extras-{}", std::process::id()));
    let library = root.join("library");
    let outer = library.join("Archive");
    let wrapper = outer.join("Release");
    let game = wrapper.join("Regional");
    mv_fixture(&game);
    for ext in [
        "doc", "DOCX", "pdf", "rtf", "odt", "html", "htm", "md", "txt", "url", "ini", "nfo", "png",
        "jpg", "gif", "webp", "zip", "rar", "7z",
    ] {
        write(&wrapper.join(format!("Bonus.{ext}")), "");
    }

    let (out, text) = cli(&root, &["scan", outer.to_str().unwrap()]);
    assert!(
        out.status.success() && text.contains("Engine:  MV"),
        "{text}"
    );
    let (out, text) = cli(&root, &["library", "--path", library.to_str().unwrap()]);
    assert!(
        out.status.success()
            && text
                .lines()
                .any(|row| row.starts_with("Archive") && row.contains("todo")),
        "{text}"
    );

    for blocker in ["Extra.exe", "Other/file.txt"] {
        let path = wrapper.join(blocker);
        write(&path, "");
        let (out, text) = cli(&root, &["scan", outer.to_str().unwrap()]);
        assert!(
            !out.status.success() && text.contains("Unsupported engine: unknown"),
            "{text}"
        );
        fs::remove_file(path).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn legacy_release_detects_an_arbitrary_data_folder_or_uses_the_launcher_hint() {
    let root = std::env::temp_dir().join(format!("rpgt-legacy-layout-{}", std::process::id()));
    let library = root.join("library");
    let data = library.join("Archive/Release");
    write(&data.join("start.exe"), "");
    write(&data.join("Bonus.zip"), "");
    write(&data.join("data/RPG_RT.ldb"), "");
    write(
        &data.join("rpgexec.ini"),
        "[RPGEXEC]\r\nexe_name=data\\RPG_RT.exe\r\n",
    );
    write(&library.join("Unconfigured/start.exe"), "");
    write(&library.join("Unconfigured/Levels/mAp0001.LMU"), "");

    let reason = "RPG Maker 2000/2003 is not supported yet";
    for game in ["Archive", "Unconfigured"] {
        let path = library.join(game);
        let (out, text) = cli(&root, &["scan", path.to_str().unwrap()]);
        assert!(!out.status.success() && text.contains(reason), "{text}");
    }
    let (out, text) = cli(&root, &["library", "--path", library.to_str().unwrap()]);
    assert!(out.status.success(), "{text}");
    assert_eq!(
        text.lines()
            .filter(|line| line.contains("RPG Maker 2000/2003 — not supported"))
            .count(),
        2,
        "{text}"
    );

    write(&data.join("Other/Map0001.lmu"), "");
    let (out, text) = cli(&root, &["scan", data.to_str().unwrap()]);
    assert!(!out.status.success() && text.contains(reason), "{text}");
    fs::remove_file(data.join("rpgexec.ini")).unwrap();
    let (out, text) = cli(&root, &["scan", data.to_str().unwrap()]);
    assert!(
        !out.status.success() && text.contains("multiple RPG Maker games"),
        "{text}"
    );

    fs::remove_dir_all(root).unwrap();
}
