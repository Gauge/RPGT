//! Scripted end-to-end Improve requests with isolated config, cache and copies.
use rpgt::rpgmaker::text_key;
use rpgt_test_support::{Reply, Script, CHAT, MODEL};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

const PRIOR: &str = "この通路は薄暗いですね。";
const PRIOR_EN: &str = "The dim corridor makes it hard to see.";
const LINE: &str = "北門を開けてください。\\V[1]";
const CURRENT: &str = "Please open the northern gate. \\V[1]";
const BETTER: &str = "Please open the North Gate. \\V[1]";
const MISSING: &str = "前に進んでください。";
const LOCKED: &str = "門から離れてください。";
const MANUAL: &str = "部屋に戻ってください。";
const SELECTOR: &str = "data/Map001.json#/events/1/pages/0/list/2/parameters/0";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    game: PathBuf,
}

impl Fixture {
    /// The selected service writes and judges its own candidates. A 1.0.0
    /// config also names it as the Improve model; the key is ignored.
    fn judged(url: &str, model: &str) -> Self {
        let fixture = Self::new(url, model);
        let path = fixture.home.join("config.json");
        let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        cfg["config_version"] = 4.into();
        cfg["improve_model"] = json!({"connection": "test"});
        write(&path, &cfg);
        fixture
    }

    fn new(url: &str, model: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!(
                "improve-fixture-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        let home = root.join("home");
        let game = root.join("Synthetic");
        write(
            &home.join("config.json"),
            &json!({
                "config_version": 2,
                "connections": [{"id":"test", "name":"Test", "address":url, "model":model}],
                "active_connection":"test",
                "source_language":"Japanese", "target_language":"English", "timeout":30,
            }),
        );
        write(
            &home.join("cache/japanese_english.json"),
            &json!({
                "$version":2,
                text_key(PRIOR): entry(PRIOR_EN, "fast", false),
                text_key(LINE): entry(CURRENT, "fast", false),
                text_key(LOCKED): entry("Stay away from the gate.", "fast", true),
                text_key(MANUAL): entry("Go back to the room.", "manual", false),
                text_key("北門"): entry("North Gate", "fast", false),
            }),
        );
        fs::create_dir_all(game.join("js")).unwrap();
        fs::write(game.join("js/rmmz_core.js"), "// fixture").unwrap();
        write(
            &game.join("data/MapInfos.json"),
            &json!([null,{"name":"北門"}]),
        );
        write(
            &game.join("data/Map001.json"),
            &json!({
                "events": [null, {"pages": [{"list": [
                    {"code":101, "indent":0, "parameters":["",0,0,0,"Guide"]},
                    {"code":401, "indent":0, "parameters":[PRIOR]},
                    {"code":401, "indent":0, "parameters":[LINE]},
                    {"code":401, "indent":0, "parameters":[MISSING]},
                    {"code":401, "indent":0, "parameters":[LOCKED]},
                    {"code":401, "indent":0, "parameters":[MANUAL]}
                ]}]}]
            }),
        );
        Self { root, home, game }
    }

    fn cli(&self, command: &str, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .arg(command)
            .arg(&self.game)
            .args(args)
            .env("RPGMRT_HOME", &self.home)
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .output()
            .unwrap()
    }

    fn overrides(&self) -> Option<Value> {
        let mut files = fs::read_dir(self.home.join("cache/overrides/japanese_english")).ok()?;
        let path = files.find_map(|entry| {
            let path = entry.unwrap().path();
            (path.extension()?.to_str()? == "json").then_some(path)
        })?;
        Some(serde_json::from_slice(&fs::read(path).unwrap()).unwrap())
    }

    fn copy(&self) -> PathBuf {
        self.home.join("games/Synthetic.english")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn entry(text: &str, pass: &str, reviewed: bool) -> Value {
    json!({"t":text,"meta":{"pass":pass,"model":"draft-model","time":null,"reviewed":reviewed}})
}

fn write(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, value.to_string()).unwrap();
}

fn success(output: Output) -> String {
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn probes(script: &mut Script) {
    script.chat(Reply::chat(r#"["uno","dos","tres","cuatro"]"#));
    script.chat(Reply::chat(r#"{"a":"ok"}"#));
}

fn improving(script: &mut Script, verdict: &'static str) {
    script.expect("POST", CHAT, |request| {
        let messages = request.body["messages"].as_array().unwrap();
        assert!(messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("North Gate"));
        let system = messages[0]["content"].as_str().unwrap();
        let context: Value =
            serde_json::from_str(system.split_once("Scene context: ").unwrap().1).unwrap();
        assert_eq!(context["speaker"]["target_name"], "Guide");
        assert_eq!(context["speaker"]["pronouns"], "they");
        assert_eq!(context["characters"], json!(["Guide (they)"]));
        assert!(messages.windows(2).any(|turns| {
            turns[0] == json!({"role":"user","content":PRIOR})
                && turns[1] == json!({"role":"assistant","content":PRIOR_EN})
        }));
        assert_eq!(request.user(), LINE.replace("\\V[1]", "§1§"));
        assert_eq!(request.body["temperature"], 0.1);
        Reply::chat("Please open the North Gate. §1§")
    });
    script.expect("POST", CHAT, |request| {
        assert_eq!(request.body["temperature"], 0.5);
        Reply::chat(r#"[{"t":"§1§","i":1}]"#)
    });
    script.expect("POST", CHAT, move |request| {
        let response_format = &request.body["response_format"];
        assert_eq!(response_format["type"], "json_schema");
        assert_eq!(
            response_format["json_schema"]["schema"]["properties"]["best"]["enum"],
            json!([0, 1])
        );
        let payload: Value = serde_json::from_str(request.user()).unwrap();
        assert_eq!(payload["context"]["speaker"]["pronouns"], "they");
        assert_eq!(payload["context"]["characters"], json!(["Guide (they)"]));
        assert_eq!(payload["current"], CURRENT);
        assert_eq!(payload["candidates"], json!([BETTER]));
        Reply::chat(verdict)
    });
}

#[test]
fn candidates_use_scene_history_and_only_apply_after_a_valid_judgment() {
    let mut script = Script::default();
    probes(&mut script);
    let verdict = r#"{"best":1,"reason":"It uses the name of the gate."}"#;
    improving(&mut script, verdict);
    improving(&mut script, verdict);
    let server = script.start();
    let fixture = Fixture::judged(&server.url(), MODEL);
    success(fixture.cli("characters", &["--set", "Guide", "they"]));
    let suggested = success(fixture.cli("improve", &["--line", SELECTOR]));
    assert!(suggested.contains(BETTER), "{suggested}");
    assert!(fixture.overrides().is_none());
    assert!(!fixture.copy().exists());

    success(fixture.cli("inject", &[]));
    fs::write(fixture.copy().join(".rpgmrt-observe-active"), "fixture").unwrap();
    let report = success(fixture.cli("improve", &["--line", SELECTOR, "--apply"]));
    assert!(report.contains(BETTER), "{report}");
    let overrides = fixture.overrides().expect("applied location override");
    let meta = &overrides["entries"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()["entry"]["meta"];
    assert_eq!(meta["pass"], "improved");
    assert_eq!(meta["model"], MODEL);
    assert_eq!(meta["judge"], MODEL);
    let rows = fs::read_to_string(fixture.copy().join("rpgmrt-live.jsonl")).unwrap();
    assert!(rows.contains("North Gate"));
    let original = fs::read_to_string(fixture.game.join("data/Map001.json")).unwrap();
    assert!(original.contains(&LINE.replace("\\", "\\\\")));
    assert!(server.finish().iter().any(|r| r.body["temperature"] == 0.5));
}

#[test]
fn malformed_verdict_does_not_replace_a_translation() {
    let mut script = Script::default();
    probes(&mut script);
    improving(
        &mut script,
        r#"{"best":3,"reason":"Out of range","extra":true}"#,
    );
    let server = script.start();
    let fixture = Fixture::judged(&server.url(), MODEL);
    success(fixture.cli("characters", &["--set", "Guide", "they"]));
    let report = fixture.cli("improve", &["--line", SELECTOR, "--apply"]);
    assert!(!report.status.success());
    assert!(String::from_utf8_lossy(&report.stdout).contains("invalid JSON"));
    assert!(fixture.overrides().is_none());
    server.finish();
}

#[test]
fn unattended_improve_never_applies_unjudged_candidates() {
    assert_specialist_keeps_good_draft("index-translate-9b", false);
    assert_specialist_keeps_good_draft(MODEL, true);
}

fn assert_specialist_keeps_good_draft(model: &str, marked_specialist: bool) {
    let mut script = Script::default();
    probes(&mut script);
    if !marked_specialist {
        script.expect("POST", CHAT, |request| {
            assert_eq!(request.body["json_schema"]["type"], "array");
            Reply::chat(r#"["OK"]"#)
        });
    }
    script.chat(Reply::chat("Please open the North Gate. §1§"));
    script.chat(Reply::chat("Please open the North Gate. §1§"));
    script.chat(Reply::chat(PRIOR_EN)); // Block a copy of an earlier turn.
    script.chat(Reply::chat("Please proceed along the path."));
    let server = script.start();
    let fixture = Fixture::new(&server.url(), model);
    if marked_specialist {
        let path = fixture.home.join("config.json");
        let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        cfg["endpoint_translation_only"] = true.into();
        write(&path, &cfg);
    }
    let report = success(fixture.cli(
        "improve",
        &[
            "--apply",
            "--line",
            SELECTOR,
            &text_key(MISSING),
            &text_key(LOCKED),
            &text_key(MANUAL),
        ],
    ));
    assert_eq!(
        report.matches("Not checked by a judge").count(),
        2,
        "{report}"
    );
    assert_eq!(report.matches("reviewed or edited by hand").count(), 2);
    assert!(fixture.overrides().is_none());
    assert!(!fixture.copy().exists());
    server.finish();
}

#[test]
fn the_selected_model_judges_its_own_candidates_without_saving() {
    let mut script = Script::default();
    probes(&mut script);
    script.chat(Reply::chat("Please proceed along the path."));
    script.chat(Reply::chat("Please walk ahead."));
    script.expect("POST", CHAT, |request| {
        assert_eq!(request.body["model"], MODEL);
        assert_eq!(request.body["response_format"]["type"], "json_schema");
        Reply::chat(r#"{"best":1,"reason":"It is closer to the original."}"#)
    });
    let server = script.start();
    // No Improve model is set anywhere: the translator is the judge.
    let fixture = Fixture::new(&server.url(), MODEL);
    let report = success(fixture.cli("improve", &["--line", &text_key(MISSING)]));
    assert!(
        report.contains("Please proceed along the path."),
        "{report}"
    );
    assert!(report.contains("It is closer to the original."), "{report}");
    assert!(!report.contains("Not checked by a judge"), "{report}");
    assert!(fixture.overrides().is_none());
    server.finish();
}

#[test]
fn a_rejected_judge_schema_is_never_retried_without_the_schema() {
    let mut script = Script::default();
    probes(&mut script);
    script.chat(Reply::chat("Please proceed along the path."));
    script.chat(Reply::chat("Please walk ahead."));
    script.expect("POST", CHAT, |request| {
        assert_eq!(request.body["response_format"]["type"], "json_schema");
        Reply::raw(400, "Schema unsupported")
    });
    let server = script.start();
    let fixture = Fixture::judged(&server.url(), MODEL);
    let output = fixture.cli("improve", &["--line", &text_key(MISSING), "--apply"]);
    assert!(!output.status.success());
    assert!(fixture.overrides().is_none());
    let requests = server.finish();
    let verdicts: Vec<_> = requests
        .iter()
        .filter(|request| {
            request.body["messages"][0]["content"]
                .as_str()
                .is_some_and(|system| system.contains("Compare the current game translation"))
        })
        .collect();
    assert_eq!(verdicts.len(), 1);
    assert_eq!(verdicts[0].body["response_format"]["type"], "json_schema");
}

#[test]
fn a_leftover_improve_model_never_judges() {
    let mut translator = Script::default();
    probes(&mut translator);
    translator.chat(Reply::chat("Please proceed along the path."));
    translator.chat(Reply::chat("Please walk ahead."));
    translator.expect("POST", CHAT, |request| {
        assert_eq!(request.body["model"], MODEL);
        let payload: Value = serde_json::from_str(request.user()).unwrap();
        assert_eq!(
            payload["candidates"],
            json!(["Please proceed along the path.", "Please walk ahead."])
        );
        Reply::chat(r#"{"best":2,"reason":"It reads naturally."}"#)
    });
    let translator = translator.start();
    // Saved, never selected, and named by the 1.0.0 Improve model key.
    let mut other = Script::default();
    other.respond(|_| Reply::raw(500, "the leftover Improve model was asked"));
    let other = other.start();
    let fixture = Fixture::new(&translator.url(), MODEL);
    let path = fixture.home.join("config.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    cfg["config_version"] = 4.into();
    cfg["connections"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"judge","name":"Judge","address":other.url(),"model":"judge-model"}));
    cfg["improve_model"] = json!({"connection": "judge"});
    write(&path, &cfg);
    let report = success(fixture.cli("improve", &["--line", &text_key(MISSING)]));
    assert!(report.contains("Please walk ahead."), "{report}");
    assert!(report.contains("It reads naturally."), "{report}");
    assert!(fixture.overrides().is_none());
    translator.finish();
    assert!(other.finish().is_empty());
}
