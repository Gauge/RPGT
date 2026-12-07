//! The CLI runs against a loopback server and writes only into a private home.
use rpgt_test_support::{Reply, Request, Script, Server, CHAT, MODEL};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const SOURCE: &str = "地下室の扉を開けてください。";
const TARGET: &str = "Please open the cellar door.";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new(server: &Server, source_lang: &str, trace: bool) -> Self {
        Self::with_endpoint(&server.url(), MODEL, source_lang, trace)
    }

    fn with_endpoint(address: &str, model: &str, source_lang: &str, trace: bool) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "rpgt-translate-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&root).unwrap();
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        fs::write(
            home.join("config.json"),
            json!({
                "config_version": 2,
                "connections": [{
                    "id": "fixture",
                    "name": "Fixture service",
                    "address": address,
                    "model": model,
                }],
                "active_connection": "fixture",
                "source_language": source_lang,
                "target_language": "English",
                "trace_api": trace,
                // These tests check what copy mode writes into the copy.
                "translation_mode": "copy",
            })
            .to_string(),
        )
        .unwrap();
        Self { root, home }
    }

    fn game(&self, name: &str, strings: &[&str]) -> PathBuf {
        let game = self.root.join(name);
        fs::create_dir_all(game.join("data")).unwrap();
        fs::create_dir_all(game.join("js")).unwrap();
        fs::write(game.join("js/rmmz_core.js"), "// MZ core stub").unwrap();
        let list: Vec<_> = strings
            .iter()
            .map(|s| json!({"code": 401, "parameters": [s]}))
            .collect();
        let map = json!({"events": [null, {"pages": [{"list": list}]}]});
        fs::write(game.join("data/Map001.json"), map.to_string()).unwrap();
        game
    }

    fn translate(&self, game: &Path) -> (bool, String) {
        self.translate_command(game, &mut Command::new(env!("CARGO_BIN_EXE_rpgt")))
    }

    fn translate_command(&self, game: &Path, command: &mut Command) -> (bool, String) {
        let out = command
            .arg("translate")
            .arg(game)
            .env("RPGMRT_HOME", &self.home)
            .env_remove("RPGMRT_DEBUG")
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .output()
            .expect("run rpgt");
        (
            out.status.success(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ),
        )
    }

    fn editor_status(&self, game: &Path, status: &str) -> Vec<Value> {
        let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .arg("edit")
            .arg(game)
            .args(["--list", "--filter", status])
            .env("RPGMRT_HOME", &self.home)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn working_text(&self, game: &Path) -> Vec<String> {
        let cfg: Value =
            serde_json::from_slice(&fs::read(self.home.join("config.json")).unwrap()).unwrap();
        let target = rpgt::lang::canonical_lang_key(cfg["target_language"].as_str().unwrap());
        map_text(&self.home.join("games").join(format!(
            "{}.{target}",
            game.file_name().unwrap().to_string_lossy()
        )))
    }

    fn events(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.home.join("telemetry").join(name))
            .unwrap()
            .lines()
            .map(|line| {
                let event = rpgt::telemetry::parse_event(line.as_bytes()).unwrap();
                assert_eq!(event["v"], 1, "{name}");
                event
            })
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn map_text(dir: &Path) -> Vec<String> {
    let map: Value =
        serde_json::from_slice(&fs::read(dir.join("data/Map001.json")).unwrap()).unwrap();
    map["events"][1]["pages"][0]["list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["parameters"][0].as_str().unwrap().to_owned())
        .collect()
}

fn probes(script: &mut Script, reasoning: Option<Value>, json_mode: bool) {
    script.chat(Reply::completion(
        "[\"uno\",\"dos\",\"tres\",\"cuatro\"]",
        "stop",
        reasoning,
    ));
    script.chat(Reply::chat(if json_mode {
        r#"{"a":"ok"}"#
    } else {
        "plain answer"
    }));
    if !json_mode {
        script.chat(Reply::chat("plain answer"));
    }
}

fn preflight_echo(script: &mut Script) {
    script.chat(Reply::chat("OK"));
    script.expect("POST", CHAT, |req| Reply::chat(req.user()));
}

fn batch_inputs(req: &Request) -> Vec<String> {
    let payload = req.user().lines().last().unwrap();
    let inputs: Vec<Value> = serde_json::from_str(payload).unwrap();
    inputs
        .iter()
        .map(|v| v.as_str().or_else(|| v["t"].as_str()).unwrap().to_owned())
        .collect()
}

fn standard_script() -> Script {
    let mut script = Script::default();
    probes(&mut script, None, true);
    preflight_echo(&mut script);
    script
}

mod answer_checks_and_echoes;
mod batch_recovery_and_errors;
mod connections_and_models;
mod detection_and_titles;
mod pipeline_and_cache;
mod plugins_and_characters;
