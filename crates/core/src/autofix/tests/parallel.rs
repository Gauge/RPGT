//! An Auto fix batch of several requests runs them at once across the
//! server's slots, and each request's lines go live as soon as it is
//! checked: the quick request's row is on screen while the slow one is
//! still generating. A synthetic MZ game, a fake model on a loopback server
//! that answers the first request it receives slowly, an isolated app home.

use super::super::*;
use crate::test_server::{Reply, Script};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::process::Command;
use std::sync::Mutex;

const FIRST: &str = "扉の鍵を探してください。";
const SECOND: &str = "井戸の水は冷たかった。";

fn answer(text: &str) -> &str {
    match text {
        FIRST => "Please look for the door key.",
        SECOND => "The well water was cold.",
        other => other,
    }
}

#[test]
fn parallel_requests_publish_their_rows_as_each_finishes() {
    let home = crate::runtime::tests::TestHome::new();
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "autofix::tests::parallel::parallel_batch_child",
            "--nocapture",
        ])
        .env("RPGMRT_HOME", home.path())
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// The lines a request asks, in any request shape the pipeline sends.
pub(super) fn asked_lines(user: &str) -> Vec<String> {
    if let Some(line) = user
        .lines()
        .find_map(|line| line.strip_prefix("STRING TO TRANSLATE: "))
    {
        return vec![line.trim().to_owned()];
    }
    let last = user.lines().last().unwrap_or_default();
    if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(last) {
        return items
            .iter()
            .filter_map(|item| item.as_str().or_else(|| item["t"].as_str()))
            .map(str::to_owned)
            .collect();
    }
    user.lines()
        .filter_map(|line| {
            let (number, text) = line.split_once('\t')?;
            number.parse::<usize>().ok()?;
            serde_json::from_str(text).ok()
        })
        .collect()
}

fn reply_for(user: &str, lines: &[String]) -> String {
    let last = user.lines().last().unwrap_or_default();
    if user.contains("STRING TO TRANSLATE: ") {
        return answer(&lines[0]).to_owned();
    }
    if serde_json::from_str::<Value>(last).is_ok_and(|value| value.is_array()) {
        return Value::from(lines.iter().map(|line| answer(line)).collect::<Vec<_>>()).to_string();
    }
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| format!("{}\t{}", index + 1, Value::from(answer(line))))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn parallel_batch_child() {
    use std::sync::Condvar;

    let started = Instant::now();
    let arrivals = Arc::new(Mutex::new(Vec::<(String, Duration)>::new()));
    let quick_live = Arc::new((Mutex::new(false), Condvar::new()));
    let slow_released_after_quick = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut script = Script::default();
    script.chat(Reply::chat(r#"["uno","dos","tres","cuatro"]"#));
    script.chat(Reply::chat(r#"{"a":"ok"}"#));
    let seen = arrivals.clone();
    let quick_live_server = quick_live.clone();
    let slow_released_server = slow_released_after_quick.clone();
    script.respond(move |request| {
        let user = request.user();
        if user.starts_with("Reply with exactly: OK") {
            return Reply::chat("OK");
        }
        let lines = asked_lines(user);
        if !lines.iter().any(|line| line == FIRST || line == SECOND) {
            // The connection check's sample lines.
            return Reply::chat(&reply_for(user, &lines));
        }
        assert_eq!(lines.len(), 1, "one line per request: {user}");
        let is_slow = {
            let mut seen = seen.lock().unwrap();
            seen.push((lines[0].clone(), started.elapsed()));
            // The first request to arrive is held until the watcher sees the
            // second request's live row on disk.
            seen.len() == 1
        };
        let reply = Reply::chat(&reply_for(user, &lines));
        if is_slow {
            let quick_live_reply = quick_live_server.clone();
            let slow_released_reply = slow_released_server.clone();
            reply.wait(move || {
                let (lock, cv) = &*quick_live_reply;
                let mut live = lock.lock().unwrap();
                let deadline = Instant::now() + Duration::from_secs(15);
                while !*live {
                    let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    let (guard, _) = cv.wait_timeout(live, left).unwrap();
                    live = guard;
                }
                slow_released_reply.store(*live, std::sync::atomic::Ordering::SeqCst);
            })
        } else {
            reply
        }
    });
    let server = script.start();
    let home = config::app_dir();
    let cfg = json!({
        "config_version": 4,
        "connections": [{"id": "mt", "name": "MT", "address": server.url(), "model": "mt"}],
        "active_connection": "mt",
        "source_language": "Japanese",
        "target_language": "English",
        "batch_strings": 1,
        "parallel_requests": 2,
    });
    fs::write(home.join("config.json"), cfg.to_string()).unwrap();
    let cfg = config::try_load_config().unwrap();

    let root = home.join("originals/Parallel");
    fs::create_dir_all(root.join("data")).unwrap();
    fs::create_dir_all(root.join("js/plugins")).unwrap();
    fs::write(root.join("js/rmmz_core.js"), "// synthetic MZ core").unwrap();
    let page = |text: &str| json!({"pages": [{"list": [{"code": 401, "parameters": [text]}]}]});
    let map = json!({"events": [null, page(FIRST), page(SECOND)]});
    fs::write(root.join("data/Map001.json"), map.to_string()).unwrap();
    let game = Game::detect(root.to_str().unwrap()).unwrap();
    let mut log = |line: &str| eprintln!("{line}");
    let copy = crate::workdir::prepare_with_mode(
        &game,
        "English",
        "English",
        crate::workdir::CopyMode::Reuse,
        &mut log,
    )
    .unwrap();

    // Note when each line's live row first appears, and release the slow
    // request once the quick request's row is on disk.
    let shown = Arc::new(Mutex::new(HashMap::<String, Duration>::new()));
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = {
        let (shown, done, copy, arrivals, quick_live) = (
            shown.clone(),
            done.clone(),
            copy.clone(),
            arrivals.clone(),
            quick_live.clone(),
        );
        std::thread::spawn(move || {
            loop {
                // Read once more after the batch returns, so a row written
                // just before it returned is still seen.
                let finished = done.load(std::sync::atomic::Ordering::SeqCst);
                let rows = fs::read_to_string(crate::game_store::copy_path(
                    copy.as_ref(),
                    crate::game_store::LIVE_TABLE,
                ))
                .unwrap_or_default();
                let mut seen_quick = false;
                let quick_text = arrivals.lock().unwrap().get(1).map(|(t, _)| t.clone());
                for row in rows
                    .lines()
                    .filter_map(|row| serde_json::from_str::<Value>(row).ok())
                {
                    if let Some(source) = row["exact"][0].as_str() {
                        shown
                            .lock()
                            .unwrap()
                            .entry(source.to_owned())
                            .or_insert_with(|| started.elapsed());
                        if quick_text.as_deref() == Some(source) {
                            seen_quick = true;
                        }
                    }
                }
                if seen_quick {
                    let (lock, cv) = &*quick_live;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                }
                if finished {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };

    let mut ctl = Ctl::default();
    ctl.live_copy = Some(copy.clone());
    let items: Vec<_> = [FIRST, SECOND]
        .iter()
        .map(|text| Item {
            text: (*text).into(),
            source: None,
            runtime_only: false,
            seen: true,
            shown: None,
        })
        .collect();
    let result = run_batch(
        &game,
        &cfg,
        ("Japanese", "English"),
        &items,
        &ctl,
        None,
        &mut log,
    )
    .unwrap();
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    {
        let (lock, cv) = &*quick_live;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    watcher.join().unwrap();
    server.finish();

    assert_eq!(result.fixed.len(), 2, "{result:?}");
    assert_eq!(result.requests, 2, "{result:?}");
    assert_eq!(result.slots, 2, "both requests were in flight at once");
    let arrivals = arrivals.lock().unwrap().clone();
    assert_eq!(arrivals.len(), 2, "{arrivals:?}");
    let (slow, _) = arrivals[0].clone();
    let (quick, _) = arrivals[1].clone();
    let shown = shown.lock().unwrap().clone();
    assert!(
        slow_released_after_quick.load(std::sync::atomic::Ordering::SeqCst),
        "the quick request's row went live before the slow one answered: {shown:?}"
    );
    let (quick_shown, slow_shown) = (shown[&quick], shown[&slow]);
    assert!(
        quick_shown < slow_shown,
        "the quick request's row went live before the slow one answered: {shown:?}"
    );
}
