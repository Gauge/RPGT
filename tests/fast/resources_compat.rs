//! Existing `HOME/state/pack-<game>-<pair>.json` files written before the
//! portable pack feature was removed must remain readable and editable by the
//! character editor path at the exact same on-disk path and JSON schema.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const FIXTURE: &[u8] = include_bytes!("../fixtures/pack_resource_v1.json");
const AKARI: &str = "アカリ";
const AKARI_HASH: &str = "ded933a3112fa9aeb4eb5ded08d63ac1cbf879857c14aa165887bdf906af4f88";
const LANTERN_HASH: &str = "5aee7e66be71232d79ce0f7df52fcee2b13417f758b6a003b151be1730e52993";

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "rpgt-resources-compat-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write(path: &Path, bytes: impl AsRef<[u8]>) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

#[test]
fn character_editor_reads_and_preserves_legacy_pack_resource_file() {
    let dir = TempDir::new();
    let home = dir.0.join("home");
    let game = dir.0.join("SyntheticGame");

    write(&game.join("js/rmmz_core.js"), "// fixture");
    write(&game.join("js/plugins.js"), "var $plugins = [];\n");
    write(
        &game.join("data/System.json"),
        serde_json::to_vec(&json!({"gameTitle": "合成ゲーム"})).unwrap(),
    );
    write(
        &game.join("data/Actors.json"),
        serde_json::to_vec(&json!([
            null,
            {"id": 1, "name": AKARI, "nickname": "", "profile": ""}
        ]))
        .unwrap(),
    );
    write(
        &game.join("data/Map001.json"),
        serde_json::to_vec(&json!({
            "events": [null, {"pages": [{"list": [
                {"code": 101, "parameters": ["", 0, 0, 2, AKARI]},
                {"code": 401, "parameters": ["こんにちは。"]},
                {"code": 101, "parameters": ["", 0, 0, 2, AKARI]},
                {"code": 401, "parameters": ["よろしく。"]},
                {"code": 101, "parameters": ["", 0, 0, 2, AKARI]},
                {"code": 401, "parameters": ["またね。"]}
            ]}]}]
        }))
        .unwrap(),
    );

    let game_key = format!(
        "{:x}",
        Sha256::digest(game.canonicalize().unwrap().as_os_str().as_encoded_bytes())
    );
    let resource_file = home.join(format!("state/pack-{game_key}-japanese_english.json"));
    write(&resource_file, FIXTURE);

    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .env("RPGMRT_HOME", &home)
        .args(["characters"])
        .arg(&game)
        .args(["--list", "--lang", "Japanese", "--target", "English"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "characters --list failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let rows: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let akari = rows
        .iter()
        .find(|row| row["name"] == AKARI)
        .unwrap_or_else(|| panic!("missing {AKARI} in {rows:?}"));
    assert_eq!(akari["target_name"], "Akari");
    assert_eq!(akari["pronouns"], "she");
    assert_eq!(akari["note"], "speaks formally");

    // Editing pronouns through the character editor path writes back to the
    // same legacy path and preserves existing glossary, policy, and quality data.
    let edit = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .env("RPGMRT_HOME", &home)
        .args(["characters"])
        .arg(&game)
        .args([
            "--set", AKARI, "they", "--lang", "Japanese", "--target", "English",
        ])
        .output()
        .unwrap();
    assert!(
        edit.status.success(),
        "characters --set failed: {}",
        String::from_utf8_lossy(&edit.stderr)
    );
    let saved: Value = serde_json::from_slice(&fs::read(&resource_file).unwrap()).unwrap();
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["resources"]["glossary"][LANTERN_HASH], "Lantern");
    assert_eq!(
        saved["resources"]["character_sheet"][AKARI_HASH]["target_name"],
        "Akari"
    );
    assert_eq!(
        saved["resources"]["character_sheet"][AKARI_HASH]["pronouns"]["value"],
        "they"
    );
    assert_eq!(saved["resources"]["policy"]["policy_version"], 1);
    assert_eq!(
        saved["quality"]["terms"][LANTERN_HASH]["location"],
        "Map001.json:0"
    );
}
