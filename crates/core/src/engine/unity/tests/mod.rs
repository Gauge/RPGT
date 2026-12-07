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

mod language_and_session;
mod live_and_assets;
mod setup_and_rebuild;
