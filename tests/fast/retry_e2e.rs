//! One model does everything: Translate retries the lines it could not do
//! with the selected model only. A fake small model that breaks control codes
//! and a fake large one that keeps them, both on loopback servers.
use rpgt::rpgmaker::text_key;
use rpgt_test_support::{Reply, Request, Script, Server, CHAT};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Source, then the answer with numbered markers where the codes go.
const LINES: [(&str, &str); 5] = [
    (
        "地下室の扉を開けてください。",
        "Please open the cellar door.",
    ),
    (
        "\\C[2]封印の書\\C[0]を手に入れた！",
        "Got the §1§Sealed Book§2§!",
    ),
    (
        "村まで一緒に歩いてください。",
        "Please walk with me to the village.",
    ),
    ("\\V[12]ゴールドを支払いますか？", "Pay §1§ gold?"),
    ("宿屋で休みましょう。", "Let's rest at the inn."),
];
const PARTIAL: &str = "\\N[1]は森へ向かった。";
const PARTIAL_OLD: &str = "§1§は went to the forest.";
const PARTIAL_FIXED: &str = "§1§ headed for the forest.";
const REVIEWED: &str = "\\N[2]の家だ。";

fn markers(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('§') {
        out.push_str(&rest[..start]);
        let tail = &rest[start + '§'.len_utf8()..];
        match tail.find('§') {
            Some(end) if tail[..end].chars().all(|c| c.is_ascii_digit()) => {
                rest = &tail[end + '§'.len_utf8()..];
            }
            _ => {
                out.push('§');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

/// What a fake model answers for one masked line. The small model drops the
/// markers; the large one keeps them.
fn answer(masked: &str, keep_codes: bool) -> String {
    let plain = markers(masked);
    let table = LINES
        .iter()
        .map(|(source, target)| (*source, *target))
        .chain([(PARTIAL, PARTIAL_FIXED)]);
    for (source, target) in table {
        let mut stripped = source.to_owned();
        for code in ["\\C[2]", "\\C[0]", "\\V[12]", "\\N[1]", "\\N[2]"] {
            stripped = stripped.replace(code, "");
        }
        if stripped == plain {
            return if keep_codes {
                target.to_owned()
            } else {
                markers(target)
            };
        }
    }
    // Probes, preflight samples and anything else: echo, which keeps markers.
    masked.to_owned()
}

/// Answers the request shapes the pipeline sends: preflight, JSON batches,
/// numbered-line recovery and single strings.
fn responder(keep_codes: bool) -> impl FnMut(&Request) -> Reply + Send + 'static {
    move |request| {
        let user = request.user();
        if user.starts_with("Reply with exactly: OK") {
            return Reply::chat("OK");
        }
        if let Some(line) = user
            .lines()
            .find_map(|line| line.strip_prefix("STRING TO TRANSLATE: "))
        {
            return Reply::chat(&answer(line.trim(), keep_codes));
        }
        let last = user.lines().last().unwrap_or_default();
        if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(last) {
            let answers: Vec<Value> = items
                .iter()
                .map(|item| {
                    let text = item
                        .as_str()
                        .or_else(|| item["t"].as_str())
                        .unwrap_or_default();
                    answer(text, keep_codes).into()
                })
                .collect();
            return Reply::chat(&Value::Array(answers).to_string());
        }
        let numbered: Vec<String> = user
            .lines()
            .filter_map(|line| {
                let (number, text) = line.split_once('\t')?;
                number.parse::<usize>().ok()?;
                let text: String = serde_json::from_str(text).ok()?;
                Some(format!(
                    "{number}\t{}",
                    Value::from(answer(&text, keep_codes))
                ))
            })
            .collect();
        if !numbered.is_empty() {
            return Reply::chat(&numbered.join("\n"));
        }
        panic!("unexpected request shape: {user}")
    }
}

fn server(keep_codes: bool) -> Server {
    let mut script = Script::default();
    script.chat(Reply::chat(r#"["uno","dos","tres","cuatro"]"#));
    script.chat(Reply::chat(r#"{"a":"ok"}"#));
    script.respond(responder(keep_codes));
    script.start()
}

/// A model that is saved but never selected: it has no scripted probe
/// replies to use up.
fn idle_server() -> Server {
    let mut script = Script::default();
    script.respond(responder(true));
    script.start()
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    game: PathBuf,
}

impl Fixture {
    /// `small` is selected. `large`, when given, is a saved connection;
    /// `leftover` adds the 1.0.0 `improve_model` key naming it.
    fn new(small: &Server, large: Option<&Server>, leftover: bool) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "rpgt-retry-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        let home = root.join("home");
        fs::create_dir_all(&home).unwrap();
        let mut connections =
            vec![json!({"id":"small","name":"Small","address":small.url(),"model":"small-mt"})];
        if let Some(large) = large {
            connections.push(
                json!({"id":"large","name":"Large","address":large.url(),"model":"large-mt"}),
            );
        }
        let mut cfg = json!({
            "config_version": 4,
            "connections": connections,
            "active_connection": "small",
            "source_language": "Japanese",
            "target_language": "English",
        });
        if leftover {
            cfg["improve_model"] = json!({"connection": "large"});
        }
        fs::write(home.join("config.json"), cfg.to_string()).unwrap();
        // A partial best attempt and a reviewed line are already in the cache.
        let entry = |t: &str, meta: Value| json!({"t": t, "meta": meta});
        let cache = json!({
            "$version": 2,
            text_key(PARTIAL): entry(&PARTIAL_OLD.replace("§1§", "\\N[1]"),
                json!({"pass":"fast","model":"older","time":null,"reviewed":false,"partial":true})),
            text_key(REVIEWED): entry("\\N[2]の家だ。",
                json!({"pass":"manual","model":null,"time":null,"reviewed":true,"kept":true})),
        });
        fs::create_dir_all(home.join("cache")).unwrap();
        fs::write(home.join("cache/japanese_english.json"), cache.to_string()).unwrap();
        let game = root.join("Coded");
        fs::create_dir_all(game.join("data")).unwrap();
        fs::create_dir_all(game.join("js")).unwrap();
        fs::write(game.join("js/rmmz_core.js"), "// MZ core stub").unwrap();
        let list: Vec<_> = LINES
            .iter()
            .map(|(source, _)| *source)
            .chain([PARTIAL, REVIEWED])
            .map(|s| json!({"code": 401, "parameters": [s]}))
            .collect();
        let map = json!({"events": [null, {"pages": [{"list": list}]}]});
        fs::write(game.join("data/Map001.json"), map.to_string()).unwrap();
        Self { root, home, game }
    }

    /// Select another saved connection, as the Translator page does.
    fn select(&self, id: &str) {
        let path = self.home.join("config.json");
        let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        cfg["active_connection"] = id.into();
        fs::write(&path, cfg.to_string()).unwrap();
    }

    fn translate(&self) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .arg("translate")
            .arg(&self.game)
            .env("RPGMRT_HOME", &self.home)
            .env_remove("RPGMRT_DEBUG")
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .output()
            .unwrap();
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "{text}");
        text
    }

    fn cache(&self) -> Value {
        serde_json::from_slice(&fs::read(self.home.join("cache/japanese_english.json")).unwrap())
            .unwrap()
    }

    fn working(&self) -> Vec<u8> {
        fs::read(self.home.join("games/Coded.english/data/Map001.json")).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn entries(cache: &Value) -> serde_json::Map<String, Value> {
    let entries = cache.get("entries").unwrap_or(cache);
    entries
        .as_object()
        .unwrap()
        .iter()
        .filter(|(key, _)| !key.starts_with('$'))
        .map(|(key, value)| {
            let mut value = value.clone();
            if let Some(meta) = value.get_mut("meta").and_then(Value::as_object_mut) {
                meta.remove("time");
            }
            (key.clone(), value)
        })
        .collect()
}

fn texts(bytes: &[u8]) -> Vec<String> {
    let map: Value = serde_json::from_slice(bytes).unwrap();
    map["events"][1]["pages"][0]["list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["parameters"][0].as_str().unwrap().to_owned())
        .collect()
}

fn restore(source: &str, target: &str) -> String {
    let codes: Vec<&str> = ["\\C[2]", "\\C[0]", "\\V[12]", "\\N[1]"]
        .into_iter()
        .filter(|code| source.contains(code))
        .collect();
    let mut codes = codes;
    codes.sort_by_key(|code| source.find(code));
    let mut out = target.to_owned();
    for (index, code) in codes.iter().enumerate() {
        out = out.replace(&format!("§{}§", index + 1), code);
    }
    out
}

const LEFT: &str =
    "3 lines are still untranslated. Switch to a larger model and press Translate to retry them.";

fn chat_requests(server: Server) -> Vec<String> {
    server
        .finish()
        .into_iter()
        .filter(|request| request.path == CHAT)
        .map(|request| request.user().to_owned())
        .collect()
}

#[test]
fn a_leftover_improve_model_is_never_asked_and_translate_says_what_is_left() {
    let small = server(false);
    let large = idle_server();
    let fixture = Fixture::new(&small, Some(&large), true);
    let report = fixture.translate();
    // Two lines lose their codes and one stays incomplete with the small model.
    assert!(report.contains(LEFT), "{report}");
    assert!(!report.contains("Improve model"), "{report}");
    assert!(!report.contains("finished by"), "{report}");
    let cache = entries(&fixture.cache());
    assert_eq!(cache[&text_key(PARTIAL)]["meta"]["partial"], true);
    assert!(cache.get(&text_key(LINES[1].0)).is_none());
    // The large model is only a saved connection: nothing reached it.
    assert!(
        large.finish().is_empty(),
        "the leftover Improve model was used"
    );
    small.finish();
}

#[test]
fn translate_retries_failed_and_incomplete_lines_with_the_selected_model() {
    let small = server(false);
    let large = server(true);
    let fixture = Fixture::new(&small, Some(&large), false);
    assert!(fixture.translate().contains(LEFT));
    let before = entries(&fixture.cache());
    let first = texts(&fixture.working());

    // Switch to the larger model and press Translate again.
    fixture.select("large");
    let report = fixture.translate();
    assert!(!report.contains("still untranslated"), "{report}");
    let after = entries(&fixture.cache());
    let retried = [LINES[1].0, LINES[3].0, PARTIAL];
    for key in before.keys().chain(after.keys()) {
        if !retried.iter().any(|source| text_key(source) == *key) {
            assert_eq!(before.get(key), after.get(key), "{key}");
        }
    }
    for (source, target) in [
        (LINES[1].0, LINES[1].1),
        (LINES[3].0, LINES[3].1),
        (PARTIAL, PARTIAL_FIXED),
    ] {
        let entry = &after[&text_key(source)];
        assert_eq!(entry["t"], restore(source, target), "{source}");
        assert_eq!(entry["meta"]["model"], "large-mt");
        assert!(entry["meta"].get("partial").is_none());
    }
    let second = texts(&fixture.working());
    for (index, (old, new)) in first.iter().zip(&second).enumerate() {
        if [1, 3, 5].contains(&index) {
            assert_ne!(old, new);
        } else {
            assert_eq!(old, new, "line {index}");
        }
    }
    // The second run asked only the lines left: nothing finished is asked twice.
    let asked = chat_requests(large);
    for done in [LINES[0].0, LINES[2].0, LINES[4].0, "§1§の家だ。"] {
        let item = format!("{{\"t\":{}", Value::from(done));
        let single = format!("STRING TO TRANSLATE: {done}");
        assert!(
            asked
                .iter()
                .all(|user| !user.contains(&item) && !user.contains(&single)),
            "{done}: {asked:?}"
        );
    }
    assert!(asked.iter().any(|user| user.contains("封印の書")));
    small.finish();
}
