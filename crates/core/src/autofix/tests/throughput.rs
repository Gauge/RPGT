//! Auto fix throughput at the size of a large game, by hand: 25,000 unique
//! lines in 200 maps, a 41,000-entry shared cache, a one-line-per-request
//! fake model with 24 slots that answers in a fixed time. Prints timings only.
//!
//! ```sh
//! RPGMRT_HOME=<scratch home> CARGO_PROFILE_RELEASE_DEBUG_ASSERTIONS=true \
//!   cargo test --release -p rpgt-core --lib \
//!   autofix::tests::throughput -- --ignored --nocapture
//! ```

use super::super::*;
use crate::test_server::{Reply, Script};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufWriter, Write};

fn english(text: &str) -> String {
    let tag: String = text
        .chars()
        .map(|c| char::from(b'a' + (c as u32 % 26) as u8))
        .collect();
    format!("The traveller searched the road quietly {tag}.")
}

fn translation_reply(user: &str, lines: &[String]) -> Reply {
    let last = user.lines().last().unwrap_or_default();
    if user.contains("STRING TO TRANSLATE: ") {
        Reply::chat(&english(&lines[0]))
    } else if serde_json::from_str::<Value>(last).is_ok_and(|value| value.is_array()) {
        Reply::chat(
            &Value::from(lines.iter().map(|line| english(line)).collect::<Vec<_>>()).to_string(),
        )
    } else {
        let rows: Vec<_> = lines
            .iter()
            .enumerate()
            .map(|(at, line)| format!("{}\t{}", at + 1, Value::from(english(line))))
            .collect();
        Reply::chat(&rows.join("\n"))
    }
}

fn env_or(key: &str, default: usize) -> usize {
    std::env::var(key)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// A distinct Japanese line for `n`, without digits: number variants of one
/// line share a row.
fn line(n: usize) -> String {
    const WORDS: [&str; 16] = [
        "森", "川", "城", "剣", "盾", "村", "塔", "海", "星", "月", "風", "火", "雪", "鍵", "門",
        "橋",
    ];
    let mut text = String::from("旅人は");
    let mut n = n;
    for _ in 0..5 {
        text.push_str(WORDS[n % 16]);
        text.push('と');
        n /= 16;
    }
    text.push_str("道を静かに探していました。");
    text
}

fn history(game: &Game, lines: usize, repeats: usize) -> u64 {
    let dir = crate::game_store::coverage_dir(&game.path, "Japanese", "English").unwrap();
    fs::create_dir_all(&dir).unwrap();
    let mut total = 0;
    for session in 0..4 {
        let path = dir.join(format!("session-{session:04}.jsonl"));
        let mut out = BufWriter::new(fs::File::create(&path).unwrap());
        for _ in 0..repeats {
            for n in (session..lines).step_by(4) {
                let drawn = line(200_000 + n);
                writeln!(
                    out,
                    "{}",
                    json!({
                        "v": 3, "scene": "Scene_Map", "mapId": session + 1,
                        "rendered_windows": true, "windows": [], "visible": [],
                        "lines": [{"w": "Window_Base", "bitmap": 1, "x": 10, "y": 20, "t": drawn}],
                        "drawn": [{"w": "Window_Base", "b": 1, "x": 10, "y": 20, "t": drawn}]
                    })
                )
                .unwrap();
            }
        }
        out.flush().unwrap();
        let bytes = out.get_ref().metadata().unwrap().len();
        fs::write(
            path.with_extension("json"),
            json!({
                "v": 1, "measurement": {"distinct": 0, "judged": 0, "untranslated": 0},
                "diagnostic": [], "bytes": bytes
            })
            .to_string(),
        )
        .unwrap();
        total += bytes;
    }
    total
}

#[test]
#[ignore = "a benchmark; run by hand"]
fn throughput() {
    let home = config::app_dir();
    assert!(
        !home.ends_with("dev-home"),
        "set RPGMRT_HOME to a scratch home"
    );
    let (maps, per_map) = (200, 125);
    let reply_ms = env_or("BENCH_REPLY_MS", 300) as u64;
    let rounds = env_or("BENCH_ROUNDS", 4);
    let mut script = Script::default();
    script.respond(move |request| {
        let user = request.user();
        let lines = super::parallel::asked_lines(user);
        translation_reply(user, &lines)
            .wait(move || std::thread::sleep(Duration::from_millis(reply_ms)))
    });
    let server = script.start();
    let cfg = json!({
        "config_version": 4,
        "connections": [{"id": "mt", "name": "MT", "address": server.url(), "model": "mt"}],
        "active_connection": "mt",
        "source_language": "Japanese",
        "target_language": "English",
        "batch_strings": 1,
        "parallel_requests": 24,
        "translation_mode": std::env::var("BENCH_MODE").unwrap_or_else(|_| "draw_time".into()),
    });
    fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    let cfg = config::try_load_config().unwrap();
    let root = home.join("originals/Throughput");
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("data")).unwrap();
    fs::create_dir_all(root.join("js/plugins")).unwrap();
    fs::write(root.join("js/rmmz_core.js"), "// synthetic MZ core").unwrap();
    fs::write(root.join("js/plugins.js"), "var $plugins = [];").unwrap();
    fs::write(root.join("Game.exe"), b"").unwrap();
    fs::write(
        root.join("data/System.json"),
        json!({"gameTitle": "Synthetic", "locale": "ja_JP", "startMapId": 1}).to_string(),
    )
    .unwrap();
    for map in 0..maps {
        let mut list: Vec<Value> = (0..per_map)
            .flat_map(|at| {
                [
                    json!({"code": 401, "indent": 0, "parameters": [line(map * per_map + at)]}),
                    json!({"code": 0, "indent": 0, "parameters": []}),
                    json!({"code": 205, "indent": 0, "parameters": [0, {"list": vec![json!({"code": 1, "parameters": []}); 12], "repeat": false}]}),
                ]
            })
            .collect();
        list.push(
            json!({"code": 201, "indent": 0, "parameters": [0, (map + 2).min(maps), 1, 1, 2, 0]}),
        );
        let body = json!({"displayName": "", "events": [null, {"pages": [{"list": list}]}]});
        fs::write(
            root.join(format!("data/Map{:03}.json", map + 1)),
            body.to_string(),
        )
        .unwrap();
    }
    let game = Game::detect(root.to_str().unwrap()).unwrap();
    if std::env::var_os("BENCH_HISTORY").is_some() {
        let bytes = history(&game, 20_000, 8);
        assert!(bytes >= 50_000_000);
        println!("history: 20,000 distinct lines, {bytes} bytes");
    }
    let mut cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
    for n in 0..41_000 {
        cache.put(&line(100_000 + n), "An older answer from another game.");
    }
    cache.flush().unwrap();
    drop(cache);
    let copy = crate::workdir::prepare_with_mode(
        &game,
        "English",
        "English",
        crate::workdir::CopyMode::Reuse,
        &mut |_| {},
    )
    .unwrap();
    let scan = Arc::new(pipeline::scan_memo::ScanMemo::default());
    let at = Instant::now();
    prewarm_scan(&game, &cfg, ("Japanese", "English"), &scan, &Ctl::default()).unwrap();
    println!("prewarm {:.2} s", at.elapsed().as_secs_f64());
    for round in 0..rounds {
        let items: Vec<_> = (0..96)
            .map(|at| Item {
                text: line(round * 96 + at),
                source: None,
                runtime_only: false,
                seen: true,
                shown: None,
            })
            .collect();
        let mut ctl = Ctl::default();
        ctl.live_copy = Some(copy.clone());
        ctl.scan = Some(scan.clone());
        ctl.set_model_checked(true);
        ctl.set_game_noted(round > 0);
        let result = run_batch(
            &game,
            &cfg,
            ("Japanese", "English"),
            &items,
            &ctl,
            None,
            &mut |msg| {
                if msg.starts_with("DISPATCH_") || msg.contains("load-time live:") {
                    println!("{msg}");
                }
            },
        )
        .unwrap();
        println!(
            "round {round}: {} fixed, {} failed, {} requests, {:.2} s total, {:.2} s setup, {:.2} s translate; skipped {:?}",
            result.fixed.len(),
            result.failed.len(),
            result.requests,
            result.seconds,
            result.setup_seconds,
            result.translate_seconds,
            result.skipped,
        );
    }
    server.finish();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RoundTest {
    History,
    Commit,
    BlockedPublish,
    Preempt,
    Stop,
    Reviewed,
}

fn isolated_round(test: RoundTest) {
    let home = crate::runtime::tests::TestHome::new();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "autofix::tests::throughput::live_round_child",
            "--nocapture",
        ])
        .env("RPGMRT_HOME", home.path())
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .env("LIVE_ROUND_TEST", format!("{test:?}"))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn live_round_ignores_history_and_keeps_runtime_prompts() {
    isolated_round(RoundTest::History);
}

#[test]
fn live_round_commits_answers_in_bulk_before_returning() {
    isolated_round(RoundTest::Commit);
}

#[test]
fn blocked_live_publish_does_not_stall_slot_refill() {
    isolated_round(RoundTest::BlockedPublish);
}

#[test]
fn preemption_before_dispatch_leaves_one_full_wave() {
    isolated_round(RoundTest::Preempt);
}

#[test]
fn stop_keeps_accepted_answers_in_cache_and_live_rows() {
    isolated_round(RoundTest::Stop);
}

#[test]
fn concurrent_review_wins_in_cache_and_live_rows() {
    isolated_round(RoundTest::Reviewed);
}

#[test]
#[ignore = "runs as the editor process during the live-round test"]
fn write_reviewed_entry_child() {
    let path = std::env::var_os("LIVE_REVIEW_CACHE_PATH").unwrap();
    let source = std::env::var("LIVE_REVIEW_SOURCE").unwrap();
    let mut editor = TranslationCache::at(path.into(), "Japanese", "English").unwrap();
    editor.put_entry(
        &source,
        crate::cache::Entry::new(
            "A human reviewed this line.",
            crate::cache::Provenance::new(crate::cache::Pass::Manual, None, true),
        ),
    );
    editor.flush().unwrap();
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn live_round_child() {
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::sync::{Condvar, Mutex};

    let test = match std::env::var("LIVE_ROUND_TEST").unwrap().as_str() {
        "History" => RoundTest::History,
        "Commit" => RoundTest::Commit,
        "BlockedPublish" => RoundTest::BlockedPublish,
        "Preempt" => RoundTest::Preempt,
        "Stop" => RoundTest::Stop,
        "Reviewed" => RoundTest::Reviewed,
        other => panic!("unknown round test {other}"),
    };
    let home = config::app_dir();
    let root = home.join("originals/Live");
    fs::create_dir_all(root.join("data")).unwrap();
    fs::create_dir_all(root.join("js/plugins")).unwrap();
    fs::write(root.join("js/rmmz_core.js"), "// synthetic MZ core").unwrap();
    fs::write(root.join("js/plugins.js"), "var $plugins = [];").unwrap();
    fs::write(root.join("Game.exe"), b"").unwrap();
    let (count, slots) = match test {
        RoundTest::Commit => (96, 24),
        RoundTest::History | RoundTest::Reviewed => (2, 2),
        RoundTest::BlockedPublish | RoundTest::Stop | RoundTest::Preempt => (6, 2),
    };
    let texts: Vec<_> = (0..count)
        .map(|n| {
            line(if test == RoundTest::History && n == 1 {
                200_000
            } else {
                n
            })
        })
        .collect();
    let list: Vec<_> = texts
        .iter()
        .take(if test == RoundTest::History { 1 } else { count })
        .flat_map(|text| {
            [
                json!({"code": 401, "indent": 0, "parameters": [text]}),
                json!({"code": 0, "indent": 0, "parameters": []}),
            ]
        })
        .collect();
    fs::write(
        root.join("data/Map001.json"),
        json!({"displayName": "", "events": [null, {"pages": [{"list": list}]}]}).to_string(),
    )
    .unwrap();
    let game = Game::detect(root.to_str().unwrap()).unwrap();
    let pair = ("Japanese", "English");
    let mut cache = TranslationCache::for_game(&game.path, pair.0, pair.1).unwrap();
    cache.put(&line(100_000), "An older answer from another game.");
    cache.flush().unwrap();
    let cache_path = cache.path.clone();
    drop(cache);

    let requests = Arc::new((Mutex::new(Vec::<String>::new()), Condvar::new()));
    let watched_requests = Arc::clone(&requests);
    let edited = Arc::new((Mutex::new(false), Condvar::new()));
    let edited_server = Arc::clone(&edited);
    let reviewed = texts[1].clone();
    let reviewed_server = reviewed.clone();
    let requested_sources: HashSet<_> = texts.iter().cloned().collect();
    let cache_server = cache_path.clone();
    let mut script = Script::default();
    script.respond(move |request| {
        let user = request.user();
        let lines = super::parallel::asked_lines(user);
        if !lines.iter().any(|line| requested_sources.contains(line)) {
            return if user.starts_with("Reply with exactly: OK") {
                Reply::chat("OK")
            } else if lines.is_empty() {
                Reply::chat(r#"{"a":"ok"}"#)
            } else {
                translation_reply(user, &lines)
            };
        }
        assert_eq!(lines.len(), 1, "{user}");
        let (lock, changed) = &*watched_requests;
        let mut prompts = lock.lock().unwrap();
        prompts.push(user.to_owned());
        let index = prompts.len();
        changed.notify_all();
        drop(prompts);
        let reply = translation_reply(user, &lines);
        if test == RoundTest::Reviewed {
            let (lock, written) = &*edited_server;
            if lines[0] == reviewed_server {
                let output = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--ignored",
                        "--exact",
                        "autofix::tests::throughput::write_reviewed_entry_child",
                    ])
                    .env("LIVE_REVIEW_CACHE_PATH", &cache_server)
                    .env("LIVE_REVIEW_SOURCE", &reviewed_server)
                    .output()
                    .unwrap();
                assert!(
                    output.status.success(),
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                *lock.lock().unwrap() = true;
                written.notify_all();
                return reply.wait(|| std::thread::sleep(Duration::from_millis(250)));
            }
            let edited = Arc::clone(&edited_server);
            return reply.wait(move || {
                let (lock, written) = &*edited;
                let (ready, _) = written
                    .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(5), |ready| {
                        !*ready
                    })
                    .unwrap();
                assert!(*ready, "the concurrent editor did not run");
            });
        }
        if (test == RoundTest::Stop && index > 1)
            || (test == RoundTest::BlockedPublish && index == 2)
        {
            reply.wait(|| std::thread::sleep(Duration::from_millis(500)))
        } else {
            reply
        }
    });
    let server = script.start();
    let cfg = json!({
        "config_version": 4,
        "connections": [{"id": "mt", "name": "MT", "address": server.url(), "model": "mt"}],
        "active_connection": "mt",
        "source_language": pair.0,
        "target_language": pair.1,
        "batch_strings": 1,
        "parallel_requests": slots,
        "translation_mode": if test == RoundTest::BlockedPublish { "load_time" } else { "copy" },
    });
    fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    let cfg = config::try_load_config().unwrap();
    let copy = crate::workdir::prepare_with_mode(
        &game,
        pair.1,
        pair.1,
        crate::workdir::CopyMode::Reuse,
        &mut |_| {},
    )
    .unwrap();
    let mut ctl = Ctl::default();
    ctl.live_copy = Some(copy.clone());
    ctl.set_model_checked(true);
    if test == RoundTest::Preempt {
        ctl.preempt();
    }
    let called = Arc::new(AtomicBool::new(false));
    let refilled = Arc::new(AtomicBool::new(false));
    if test == RoundTest::BlockedPublish {
        let called = Arc::clone(&called);
        let refilled = Arc::clone(&refilled);
        let requests = Arc::clone(&requests);
        crate::engine::mvmz::translation_file::set_write_live_hook(Some(Arc::new(move |_| {
            if !called.swap(true, SeqCst) {
                let (lock, changed) = &*requests;
                let (prompts, _) = changed
                    .wait_timeout_while(lock.lock().unwrap(), Duration::from_secs(3), |prompts| {
                        prompts.len() < 3
                    })
                    .unwrap();
                refilled.store(prompts.len() >= 3, SeqCst);
            }
        })));
    }
    let items: Vec<_> = texts
        .iter()
        .enumerate()
        .map(|(n, text)| Item {
            text: text.clone(),
            source: None,
            runtime_only: test == RoundTest::History && n == 1,
            seen: true,
            shown: None,
        })
        .collect();
    let writes_before = crate::cache::body_write_count(&cache_path);
    let result = run_batch(&game, &cfg, pair, &items, &ctl, None, &mut |msg| {
        if test == RoundTest::Stop && msg == "  1/6 batches" {
            ctl.cancel_trigger()();
        }
    })
    .unwrap();
    let saved = TranslationCache::for_game(&game.path, pair.0, pair.1).unwrap();
    if test == RoundTest::History {
        assert_eq!(result.fixed.len(), count, "{result:?}");
        let without_history = std::mem::take(&mut *requests.0.lock().unwrap());
        let mut reset = TranslationCache::at(cache_path.clone(), pair.0, pair.1).unwrap();
        for text in &texts {
            assert!(reset.drop(text));
        }
        reset.flush().unwrap();
        assert!(history(&game, 16, 2) > 0);
        let before = crate::observe::SightingsMemo::process_sighting_rows_decoded();
        let second = run_batch(&game, &cfg, pair, &items, &ctl, None, &mut |_| {}).unwrap();
        assert_eq!(
            crate::observe::SightingsMemo::process_sighting_rows_decoded() - before,
            0
        );
        assert_eq!(second.fixed.len(), count, "{second:?}");
        let mut with_history = std::mem::take(&mut *requests.0.lock().unwrap());
        with_history.sort();
        let mut without_history = without_history;
        without_history.sort();
        assert_eq!(with_history.len(), count);
        assert_eq!(with_history, without_history);
    } else if test == RoundTest::Preempt {
        assert_eq!(result.requests, slots, "{result:?}");
        assert_eq!(result.fixed.len(), slots, "{result:?}");
        assert_eq!(result.deferred.len(), count - slots, "{result:?}");
    } else if test == RoundTest::Stop {
        let rows = fs::read_to_string(crate::game_store::copy_path(
            &copy,
            crate::game_store::LIVE_TABLE,
        ))
        .unwrap();
        assert!(
            !result.fixed.is_empty() && result.fixed.len() < count,
            "{result:?}"
        );
        let rows: Vec<Value> = rows
            .lines()
            .map(|row| serde_json::from_str(row).unwrap())
            .collect();
        for text in &texts {
            let present = result.fixed.contains(text);
            assert_eq!(saved.get(text).is_some(), present, "{text}");
            assert_eq!(
                rows.iter()
                    .any(|row| row["exact"] == json!([text, english(text)])),
                present,
                "{text}"
            );
        }
    } else if test == RoundTest::Reviewed {
        assert_eq!(saved.get(&reviewed), Some("A human reviewed this line."));
        let rows = fs::read_to_string(crate::game_store::copy_path(
            &copy,
            crate::game_store::LIVE_TABLE,
        ))
        .unwrap();
        let reviewed_rows: Vec<Value> = rows
            .lines()
            .map(|row| serde_json::from_str::<Value>(row).unwrap()["exact"].clone())
            .filter(|pair| pair[0] == reviewed)
            .collect();
        assert_eq!(
            reviewed_rows,
            [json!([reviewed, "A human reviewed this line."])]
        );
    } else {
        assert_eq!(result.fixed.len(), count, "{result:?}");
        for text in &texts {
            assert_eq!(saved.get(text), Some(english(text).as_str()));
        }
        if test == RoundTest::Commit {
            let commits = crate::cache::body_write_count(&cache_path) - writes_before;
            assert!((1..=3).contains(&commits), "{commits} shared-cache writes");
        } else {
            assert!(called.load(SeqCst), "load-time publisher was not called");
            assert!(
                refilled.load(SeqCst),
                "the server received no refill during the live write"
            );
        }
    }
    server.finish();
}
