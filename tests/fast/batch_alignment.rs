//! A free-length batch answer (Index-Translate 2B's "array" profile) that
//! comes back short must never be accepted by position: the dropped line can
//! be anywhere, and every answer after it would sit on the wrong line.

use rpgt_test_support::{Reply, Script, CHAT};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const SOURCES: [&str; 8] = [
    "門を開けてくれ。",
    "鍵はどこにある？",
    "北の塔で待っている。",
    "夜明けまでに戻れ。",
    "霧が出てきたな。",
    "橋を渡るのは危ない。",
    "地図を見せてくれ。",
    "はい",
];
const TRUTH: [&str; 8] = [
    "Open the gate for me.",
    "Where is the key?",
    "I'll wait in the north tower.",
    "Be back by dawn.",
    "The fog is rolling in.",
    "Crossing the bridge is dangerous.",
    "Show me the map.",
    "Yes.",
];

fn truth(source: &str) -> &'static str {
    TRUTH[SOURCES.iter().position(|s| *s == source).unwrap()]
}

/// The JSON array of lines at the end of a batch request.
fn asked(user: &str) -> Vec<String> {
    let start = user.rfind("\n[").map_or(0, |i| i + 1);
    serde_json::from_str(&user[start..]).unwrap()
}

#[derive(Default)]
struct Seen {
    batches: Vec<(usize, Value)>,
    numbered: usize,
}

/// A fake model: the first batch answer is `first` (with `finish`), every
/// later request is answered correctly.
fn run(lines: &[&str], first: Vec<&'static str>, finish: &'static str) -> (Vec<String>, Seen) {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let mut script = Script::default();
    let log = seen.clone();
    let mut first = Some(first);
    script.respond(move |request| {
        if request.path == "/tokenize" {
            let content = request.body["content"].as_str().unwrap_or_default();
            return Reply::json(200, json!({"tokens": vec![1; content.chars().count()]}));
        }
        assert_eq!(request.path, CHAT);
        let user = request.user();
        let mut log = log.lock().unwrap();
        if user.contains("numbered line") {
            log.numbered += 1;
            let rows: Vec<String> = user
                .lines()
                .filter_map(|line| line.split_once('\t'))
                .map(|(n, text)| {
                    let source: String = serde_json::from_str(text).unwrap();
                    format!("{n}\t{}", json!(truth(&source)))
                })
                .collect();
            return Reply::chat(&rows.join("\n"));
        }
        let lines = asked(user);
        log.batches
            .push((lines.len(), request.body["json_schema"].clone()));
        match first.take() {
            Some(answer) => Reply::completion(&json!(answer).to_string(), finish, None),
            None if lines.len() == 1 => Reply::chat(&json!([truth(&lines[0])]).to_string()),
            None => Reply::chat(
                &json!(lines.iter().map(|line| truth(line)).collect::<Vec<_>>()).to_string(),
            ),
        }
    });
    let server = script.start();
    let cfg = rpgt::config::defaults();
    let profile = rpgt::runtime::prompt_profile("index-translate-2b").unwrap();
    let llm =
        rpgt::llm::Llm::with_prompt_profile(&cfg, &server.url(), "fixture", profile, &mut |_| {})
            .unwrap();
    let strings: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    let out = llm
        .translate_batch(&strings, "Japanese", "English", None, &[], &[], 0)
        .unwrap();
    server.finish();
    let seen = Arc::try_unwrap(seen).ok().unwrap().into_inner().unwrap();
    (out, seen)
}

fn all_true() -> Vec<String> {
    TRUTH.iter().map(|text| (*text).to_owned()).collect()
}

#[test]
fn a_dropped_middle_line_is_not_accepted_by_position() {
    // Line 2 was dropped: every answer from there on is the next line's.
    let mut first = TRUTH.to_vec();
    first.remove(2);
    let (out, seen) = run(&SOURCES, first, "stop");
    assert_eq!(out, all_true());
    assert_eq!(seen.numbered, 1);
    // The free-length schema went with the first request.
    assert_eq!(seen.batches[0].1["minItems"], 1);
    assert_eq!(seen.batches[0].1["maxItems"], 10);
}

#[test]
fn three_dropped_lines_are_not_accepted_by_position() {
    let first = vec![TRUTH[0], TRUTH[2], TRUTH[4], TRUTH[6], TRUTH[7]];
    let (out, seen) = run(&SOURCES, first, "stop");
    assert_eq!(out, all_true());
    assert_eq!(seen.numbered, 1);
}

#[test]
fn a_short_last_answer_does_not_hide_a_drop() {
    // The last answer ("Yes.") is too short for the near-duplicate check,
    // and nothing else in the reply repeats.
    let first = vec![
        TRUTH[0], TRUTH[1], TRUTH[3], TRUTH[4], TRUTH[5], TRUTH[6], TRUTH[7],
    ];
    let (out, seen) = run(&SOURCES, first, "stop");
    assert_eq!(out, all_true());
    assert_eq!(seen.numbered, 1);
}

#[test]
fn a_cut_off_reply_still_recovers_every_line() {
    let first = TRUTH[..5].to_vec();
    let (out, seen) = run(&SOURCES, first, "length");
    assert_eq!(out, all_true());
    // A reply cut off by its limit is in order: no numbered retry needed.
    assert_eq!(seen.numbered, 0);
}

#[test]
fn a_reply_with_extra_lines_is_split() {
    let mut first = TRUTH.to_vec();
    first.insert(4, "And then some.");
    first.insert(6, "More.");
    let (out, seen) = run(&SOURCES, first, "stop");
    assert_eq!(out, all_true());
    assert!(seen.batches.len() >= 3, "{}", seen.batches.len());
}

#[test]
fn a_single_line_keeps_an_exact_count() {
    let (out, seen) = run(&SOURCES[..1], vec![TRUTH[0]], "stop");
    assert_eq!(out, [TRUTH[0]]);
    assert_eq!(seen.batches[0].1["minItems"], 1);
    assert_eq!(seen.batches[0].1["maxItems"], 1);
}
