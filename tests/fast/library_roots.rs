use rpgt_test_support::test_dir;

use std::fs;
use std::path::Path;
use std::process::Command;

fn game(root: &Path, name: &str) {
    let path = root.join(name);
    fs::create_dir_all(path.join("data")).unwrap();
    fs::create_dir_all(path.join("js")).unwrap();
    fs::write(path.join("data/System.json"), "{}").unwrap();
    fs::write(path.join("js/rmmz_core.js"), "// synthetic MZ layout").unwrap();
}

#[test]
fn library_reads_multiple_roots_and_path_option_replaces_them() {
    let root = std::env::temp_dir().join(format!("rpgt-library-roots-{}", std::process::id()));
    let home = root.join("home");
    let library_a = root.join("games-a");
    let library_b = root.join("games-b");
    fs::create_dir_all(&home).unwrap();
    game(&library_a, "Library Fixture A");
    game(&library_b, "Library Fixture B");
    let cfg = serde_json::json!({
        "library_paths": [library_a, library_a, library_b],
        "library_path": "/legacy-must-not-be-used",
    });
    fs::write(home.join("config.json"), cfg.to_string()).unwrap();

    let library = |option: Option<&Path>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rpgt"));
        cmd.env("RPGMRT_HOME", &home).arg("library");
        if let Some(path) = option {
            cmd.arg("--path").arg(path);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let all = library(None);
    assert_eq!(all.matches("Library Fixture A").count(), 1, "{all}");
    assert_eq!(all.matches("Library Fixture B").count(), 1, "{all}");
    let selected = library(Some(&library_b));
    assert!(!selected.contains("Library Fixture A"), "{selected}");
    assert!(selected.contains("Library Fixture B"), "{selected}");

    fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_selected_mv_release_is_listed_with_its_program() {
    let root = std::env::temp_dir().join(format!("rpgt-library-release-{}", std::process::id()));
    let home = root.join("home");
    let release = root.join("MV Release");
    let web = release.join("www");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(web.join("data")).unwrap();
    fs::create_dir_all(web.join("js")).unwrap();
    fs::write(web.join("data/System.json"), "{}").unwrap();
    fs::write(web.join("js/rpg_core.js"), "// synthetic MV layout").unwrap();
    // A synthetic PE header is enough for launcher detection. Nothing runs it.
    let mut program = [0u8; 200];
    program[..2].copy_from_slice(b"MZ");
    program[60..64].copy_from_slice(&64u32.to_le_bytes());
    program[64..68].copy_from_slice(b"PE\0\0");
    program[68..70].copy_from_slice(&0x8664u16.to_le_bytes());
    program[84..86].copy_from_slice(&112u16.to_le_bytes());
    program[86..88].copy_from_slice(&2u16.to_le_bytes());
    program[88..90].copy_from_slice(&0x20bu16.to_le_bytes());
    program[156..158].copy_from_slice(&2u16.to_le_bytes());
    fs::write(release.join("Game.exe"), program).unwrap();
    // A game unpacked into a folder with other games doesn't hide them.
    let other = release.join("Other Game");
    fs::create_dir_all(other.join("data")).unwrap();
    fs::create_dir_all(other.join("js")).unwrap();
    fs::write(other.join("data/System.json"), "{}").unwrap();
    fs::write(other.join("js/rmmz_core.js"), "// synthetic MZ layout").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .env("RPGMRT_HOME", &home)
        .args(["library", "--path"])
        .arg(&release)
        .output()
        .unwrap();
    fs::remove_dir_all(root).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let output = String::from_utf8(out.stdout).unwrap();
    assert!(
        output
            .lines()
            .any(|line| line.starts_with("MV Release ") && line.contains("Game.exe")),
        "{output}"
    );
    assert!(
        output.lines().any(|line| line.starts_with("Other Game ")),
        "{output}"
    );
    assert!(
        !output.lines().any(|line| line.starts_with("www ")),
        "{output}"
    );
}

#[test]
fn an_old_started_name_is_ambiguous_across_library_roots() {
    let root = test_dir::TestDir::new();
    let home = root.0.join("home");
    let a = root.0.join("a");
    let b = root.0.join("b");
    let name = "Same Folder";
    game(&a, name);
    game(&b, name);
    fs::create_dir_all(home.join("cache")).unwrap();
    fs::write(
        home.join("cache/japanese_english.games.txt"),
        "Same Folder\n",
    )
    .unwrap();
    fs::write(
        home.join("config.json"),
        serde_json::json!({"library_paths": [&a, &b], "source_language": "Japanese", "target_language": "English"}).to_string(),
    ).unwrap();
    let library = |path: Option<&Path>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rpgt"));
        cmd.env("RPGMRT_HOME", &home).arg("library");
        if let Some(path) = path {
            cmd.arg("--path").arg(path);
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let both = library(None);
    assert_eq!(both.lines().filter(|row| row.starts_with(name)).count(), 2);
    assert!(
        !both
            .lines()
            .filter(|row| row.starts_with(name))
            .any(|row| row.contains(" done ")),
        "{both}"
    );
    let one = library(Some(&a));
    assert!(
        one.lines()
            .any(|row| row.starts_with(name) && row.contains(" done ")),
        "{one}"
    );
}
