//! Local patches installed by an earlier RPGT leave the working copy the
//! next time it is prepared; nothing else in the plugin list moves.
use rpgt_test_support::pin;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const PLUGINS: &str = r#"// Synthetic editor header
var $plugins = [{"name":"First","status":true,"description":"First fixture","parameters":{}},{"name":"Second","status":false,"description":"Second fixture","parameters":{}}];
"#;
const DESCRIPTION: &str = "RPGMrt local patch";

struct Fixture {
    root: PathBuf,
    game: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("rpgt-retired-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let game = root.join("Synthetic");
        let home = root.join("home");
        write(
            &game.join("Game.exe"),
            include_str!("../fixtures/windows_program.bin"),
        );
        write(&game.join("js/rmmz_core.js"), "// synthetic engine");
        write(&game.join("js/plugins.js"), PLUGINS);
        write(&game.join("js/plugins/First.js"), "window.first = 1;");
        write(&game.join("js/plugins/Second.js"), "window.second = 2;");
        write(&game.join("data/System.json"), "{}");
        Self { root, game, home }
    }

    fn inject(&self, extra: &[&str]) {
        pin::copy_mode(&self.home);
        let output = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .env("RPGMRT_HOME", &self.home)
            .args(["inject", "--lang", "Japanese"])
            .args(extra)
            .arg(&self.game)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn copy(&self) -> PathBuf {
        let copies = self.home.join("games");
        fs::read_dir(&copies)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.join(".rpgmrt-source").is_file())
            .expect("a working copy")
    }

    fn entries(&self) -> Vec<Value> {
        let raw = fs::read_to_string(self.copy().join("js/plugins.js")).unwrap();
        let start = raw.find('[').unwrap();
        let end = raw.rfind(']').unwrap();
        serde_json::from_str(&raw[start..=end]).unwrap()
    }

    fn set_entries(&self, entries: &[Value]) {
        let path = self.copy().join("js/plugins.js");
        let raw = fs::read_to_string(&path).unwrap();
        let start = raw.find('[').unwrap();
        let end = raw.rfind(']').unwrap();
        let text = format!(
            "{}{}{}",
            &raw[..start],
            serde_json::to_string(entries).unwrap(),
            &raw[end + 1..]
        );
        // Replace the file: a thin copy may share it with the original.
        fs::remove_file(&path).unwrap();
        fs::write(&path, text).unwrap();
    }

    /// Install a local patch the way earlier versions did, in the middle of
    /// the list, and return the list as it was before.
    fn plant(&self, stem: &str) -> Vec<Value> {
        let before = self.entries();
        let mut entries = before.clone();
        entries.insert(
            1,
            json!({
                "name": format!("RPGMrtLocal_{stem}"), "status": true,
                "description": DESCRIPTION, "parameters": {}
            }),
        );
        self.set_entries(&entries);
        write(
            &self
                .copy()
                .join(format!("js/plugins/RPGMrtLocal_{stem}.js")),
            "window.patched = true;",
        );
        before
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn names(entries: &[Value]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn an_installed_patch_leaves_the_copy_and_other_plugins_keep_their_order() {
    let fixture = Fixture::new("copy");
    fixture.inject(&[]);
    // The old patch store is user data: it stays where it is.
    let store = fixture.home.join("patches/somegame");
    write(
        &store.join("patches.json"),
        r#"{"version":1,"enabled":true,"files":["Fix.js"]}"#,
    );
    write(&store.join("Fix.js"), "window.patched = true;");

    let before = fixture.plant("Fix");
    let unrelated = fixture.copy().join("js/plugins/Unrelated.js");
    write(&unrelated, "// not listed");
    fixture.inject(&[]);

    let after = fixture.entries();
    assert_eq!(after, before);
    let game_plugins: Vec<_> = names(&after)
        .into_iter()
        .filter(|name| name == "First" || name == "Second")
        .collect();
    assert_eq!(game_plugins, ["First", "Second"]);
    assert!(!fixture
        .copy()
        .join("js/plugins/RPGMrtLocal_Fix.js")
        .exists());
    assert!(fixture.copy().join("js/plugins/First.js").is_file());
    assert!(unrelated.is_file());
    assert!(store.join("patches.json").is_file() && store.join("Fix.js").is_file());

    // Switching to load-time translation cleans up as well.
    let before = fixture.plant("Again");
    fixture.inject(&["--mode", "load_time"]);
    let after = fixture.entries();
    assert!(!fixture
        .copy()
        .join("js/plugins/RPGMrtLocal_Again.js")
        .exists());
    assert!(!names(&after)
        .iter()
        .any(|name| name.starts_with("RPGMrtLocal_")));
    let kept: Vec<_> = names(&after)
        .into_iter()
        .filter(|name| names(&before).contains(name))
        .collect();
    assert_eq!(kept, names(&before));
}

#[test]
fn a_game_plugin_with_the_same_name_is_kept() {
    let fixture = Fixture::new("own");
    let own = r#"var $plugins = [{"name":"First","status":true,"description":"First fixture","parameters":{}},{"name":"RPGMrtLocal_Own","status":true,"description":"RPGMrt local patch","parameters":{}}];
"#;
    write(&fixture.game.join("js/plugins.js"), own);
    write(
        &fixture.game.join("js/plugins/RPGMrtLocal_Own.js"),
        "// the game's own",
    );
    fixture.inject(&[]);
    assert!(names(&fixture.entries()).contains(&"RPGMrtLocal_Own".to_owned()));
    assert!(fixture
        .copy()
        .join("js/plugins/RPGMrtLocal_Own.js")
        .is_file());
}
