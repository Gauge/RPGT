use super::*;
use crate::config::Settings;
use serde_json::json;

fn item(text: &str, seen: bool) -> Item {
    Item {
        text: text.into(),
        source: None,
        runtime_only: false,
        seen,
        shown: None,
    }
}

fn runtime(text: &str) -> Item {
    Item {
        text: text.into(),
        source: None,
        runtime_only: true,
        seen: true,
        shown: None,
    }
}

fn done(fixed: &[&str], failed: &[&str]) -> BatchResult {
    BatchResult {
        fixed: fixed.iter().map(|text| text.to_string()).collect(),
        failed: failed.iter().map(|text| text.to_string()).collect(),
        ..BatchResult::default()
    }
}

#[test]
fn each_line_is_queued_once_per_session_and_the_seen_line_goes_first() {
    let start = Instant::now();
    let mut queue = Queue::default();
    assert!(queue.offer(item("area one", false), start));
    assert!(queue.offer(item("area two", false), start));
    assert!(queue.offer(item("seen", true), start));
    assert!(!queue.offer(item("seen", true), start), "once per session");
    assert!(!queue.offer(item("area one", false), start));
    assert_eq!(queue.counts().queued, 3);
    // Seen line waits SEEN_BATCH_WAIT (300 ms), not BATCH_WAIT (2 s).
    assert!(!queue.ready(start + Duration::from_millis(200)));
    assert!(queue.ready(start + SEEN_BATCH_WAIT));
    let batch: Vec<_> = queue.take_batch().into_iter().map(|i| i.text).collect();
    assert_eq!(batch, ["seen", "area one", "area two"]);
    // One background job at a time.
    assert!(queue.offer(item("later", true), start));
    assert!(!queue.ready(start + Duration::from_secs(60)));
    queue.finish(&done(&["seen", "area one"], &["area two"]));
    assert_eq!(
        queue.counts(),
        Counts {
            queued: 1,
            fixed: 2,
            couldnt: 1
        }
    );
    // A line that failed this session is not asked again.
    assert!(!queue.offer(item("area two", true), start));
}

#[test]
fn seen_line_on_eight_line_shape_is_ready_after_300_to_400_ms() {
    let start = Instant::now();
    let shape = Shape {
        slots: 1,
        lines: 8,
        chars: 1600,
    };
    let mut seen_queue = Queue::default();
    seen_queue.set_shape(shape);
    assert!(seen_queue.offer(item("player saw this", true), start));
    assert!(!seen_queue.ready(start + Duration::from_millis(200)));
    assert!(
        seen_queue.ready(start + Duration::from_millis(350)),
        "one seen line on an 8-line shape must be ready within 300-400 ms"
    );

    // Background area lines still wait BATCH_WAIT (2 s).
    let mut area_queue = Queue::default();
    area_queue.set_shape(shape);
    assert!(area_queue.offer(item("background area line", false), start));
    assert!(!area_queue.ready(start + Duration::from_millis(1_900)));
    assert!(area_queue.ready(start + BATCH_WAIT));

    // A background line followed by a seen line (even if the seen line is not
    // at the front of pending) must still be ready within 300-400 ms.
    let mut mixed_queue = Queue::default();
    mixed_queue.set_shape(shape);
    assert!(mixed_queue.offer(item("background area line", false), start));
    mixed_queue
        .pending
        .push_back(item("seen line behind background", true));
    assert!(!mixed_queue.ready(start + Duration::from_millis(200)));
    assert!(
        mixed_queue.ready(start + Duration::from_millis(350)),
        "a seen line queued behind a background line must still be ready within 300-400 ms"
    );
}

#[test]
fn a_batch_is_ready_at_eight_lines_and_the_rest_follows_without_a_wait() {
    let now = Instant::now();
    let mut queue = Queue::default();
    for n in 0..Shape::default().lines + 3 {
        queue.offer(item(&format!("line {n}"), false), now);
    }
    assert!(queue.ready(now), "eight lines do not wait for two seconds");
    assert_eq!(queue.take_batch().len(), Shape::default().lines);
    queue.finish(&done(&[], &[]));
    assert!(queue.ready(Instant::now()));
    assert_eq!(queue.take_batch().len(), 3);
}

/// With a backlog a batch fills every server slot, each request within the
/// model's lines and characters, and goes without the trickle's wait.
#[test]
fn a_backlog_fills_every_slot_and_a_trickle_waits() {
    let now = Instant::now();
    let shape = Shape {
        slots: 4,
        lines: 8,
        chars: 100,
    };
    let mut queue = Queue::default();
    queue.set_shape(shape);
    // A trickle: below one request's worth, it waits for more lines.
    for n in 0..3 {
        queue.offer(item(&format!("area {n}"), false), now);
    }
    assert!(!queue.ready(now + Duration::from_millis(1_900)));
    assert!(queue.ready(now + BATCH_WAIT));
    // A backlog of 150 lines (145 area + 5 seen) fills up to 4 waves (16 requests = 128 lines).
    for n in 3..145 {
        queue.offer(item(&format!("area {n}"), false), now);
    }
    for n in 0..5 {
        queue.offer(item(&format!("seen {n}"), true), now);
    }
    assert!(queue.ready(now), "a backlog goes at once");
    let batch: Vec<_> = queue.take_batch().into_iter().map(|i| i.text).collect();
    assert_eq!(
        batch.len(),
        128,
        "four waves of four requests of eight lines"
    );
    let seen: Vec<_> = (0..5).map(|n| format!("seen {n}")).collect();
    assert_eq!(batch[..5], seen[..], "seen lines go first");
    assert_eq!(batch[5], "area 0");
    queue.finish(&done(&[], &[]));
    assert!(queue.ready(now), "the rest follows without a wait");
    assert_eq!(queue.take_batch().len(), 22);
    queue.finish(&done(&[], &[]));

    // Long lines: each request is bounded by the characters it may carry.
    let long = "長".repeat(40);
    for n in 0..40 {
        queue.offer(item(&format!("{long}{n:02}"), false), now);
    }
    assert!(queue.ready(now), "two long lines fill a request");
    assert_eq!(
        queue.take_batch().len(),
        32,
        "two lines in each of sixteen requests (four waves of four slots)"
    );
    queue.finish(&done(&[], &[]));
    assert_eq!(queue.take_batch().len(), 8);
    queue.finish(&done(&[], &[]));

    // One slot keeps the single-wave batch of one request.
    for n in 0..12 {
        queue.offer(item(&format!("single {n}"), false), now);
    }
    queue.set_shape(Shape::default());
    assert_eq!(queue.take_batch().len(), 8);
}

#[test]
fn shape_for_managed_model_uses_expected_slots_before_server_is_ready() {
    let mut cfg = config::defaults();
    cfg.insert(
        config::TRANSLATOR_KEY.into(),
        config::Translator::Managed("plamo-3-translate-0-8b").setting(),
    );
    let session = crate::runtime::ManagedSession::default();
    let shape = Shape::for_translator(&cfg, Some(&session));
    assert_eq!(
        shape.slots, 24,
        "first round before server reports slots must use profile's expected slot count"
    );
    assert_eq!(shape.lines, 1);

    // Single-line multi-slot model: a single seen line goes at once, while
    // background lines coalesce into a full wave.
    let now = Instant::now();
    let mut seen_queue = Queue::default();
    seen_queue.set_shape(shape);
    seen_queue.offer(item("seen 0", true), now);
    assert!(
        seen_queue.ready(now),
        "one seen line on a 24-slot single-line model must go at once"
    );

    let mut bg_queue = Queue::default();
    bg_queue.set_shape(shape);
    bg_queue.offer(item("area 0", false), now);
    assert!(
        !bg_queue.ready(now),
        "one background line on a 24-slot single-line model waits to coalesce"
    );
    for n in 1..24 {
        bg_queue.offer(item(&format!("area {n}"), false), now);
    }
    assert!(
        bg_queue.ready(now),
        "a full wave of 24 background lines goes without waiting"
    );
}

#[test]
fn seen_line_preempts_multi_wave_background_round_before_last_wave() {
    use crate::test_server::{Reply, Script};
    use std::sync::{Arc, Mutex};

    if !rpgt_test_support::test_home::in_isolated_home(
        "autofix::tests::seen_line_preempts_multi_wave_background_round_before_last_wave",
    ) {
        return;
    }
    let game_dir = config::app_dir().join("fixture");
    let bg_lines: Vec<String> = (0..8).map(|i| format!("背景の台詞その{i}です。")).collect();
    let seen_line = "画面に出た新しい台詞です。".to_owned();

    let data_dir = game_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(game_dir.join("js")).unwrap();
    std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
    std::fs::write(
        data_dir.join("System.json"),
        serde_json::to_string(&json!({
            "gameTitle": "",
            "terms": { "basic": [], "commands": [], "params": [], "messages": {} }
        }))
        .unwrap(),
    )
    .unwrap();
    let mut events: Vec<serde_json::Value> = vec![serde_json::Value::Null];
    for (i, line) in bg_lines
        .iter()
        .chain(std::iter::once(&seen_line))
        .enumerate()
    {
        events.push(json!({
            "id": i + 1,
            "name": format!("EV{:03}", i + 1),
            "pages": [{ "list": [
                {"code": 401, "indent": 0, "parameters": [line]},
                {"code": 0, "indent": 0, "parameters": []}
            ]}]
        }));
    }
    std::fs::write(
        data_dir.join("Map001.json"),
        serde_json::to_string(&json!({
            "displayName": "",
            "events": events
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        data_dir.join("MapInfos.json"),
        serde_json::to_string(&json!([null, {"id": 1, "name": ""}])).unwrap(),
    )
    .unwrap();
    std::fs::write(game_dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();

    let requested = Arc::new(Mutex::new(Vec::<String>::new()));
    let ctl1 = Ctl::silent();
    let preempt_ctl = ctl1.clone();
    let req_log = Arc::clone(&requested);
    let mut script = Script::default();
    script.respond(move |req| {
        let user = req.user();
        if let Some(last) = user.lines().last() {
            if let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(last) {
                if let Some(src) = arr.first().and_then(|v| {
                    v.as_str()
                        .or_else(|| v.get("t").and_then(serde_json::Value::as_str))
                }) {
                    let mut log = req_log.lock().unwrap();
                    log.push(src.to_owned());
                    // Once wave 1 starts, a newly seen line arrives and preempts remaining waves.
                    if log.len() == 1 {
                        preempt_ctl.preempt();
                    }
                    drop(log);
                    std::thread::sleep(Duration::from_millis(20));
                    return Reply::chat(&json!(["Translated dialogue line."]).to_string());
                }
            }
        }
        Reply::chat("Translated dialogue line.")
    });
    let server = script.start();

    let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
    let mut cfg = config::defaults();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert(
        "connections".into(),
        json!([{"id": "mt", "name": "MT", "address": server.url(), "model": "fixture"}]),
    );
    cfg.insert("active_connection".into(), json!("mt"));
    cfg.insert(
        config::TRANSLATOR_KEY.into(),
        config::Translator::Endpoint.setting(),
    );
    cfg.insert("api_url".into(), json!(server.url()));
    cfg.insert("model".into(), json!("fixture"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("parallel_requests".into(), json!(2));
    cfg.insert("characters".into(), json!(false));

    let mut queue = Queue::default();
    queue.set_shape(Shape {
        slots: 2,
        lines: 1,
        chars: 1600,
    });
    let now = Instant::now();
    for line in &bg_lines {
        queue.offer(area_item(line.clone()), now);
    }
    // Round 1 takes all 4 waves (8 background lines on 2 slots).
    let batch1 = queue.take_batch();
    assert_eq!(batch1.len(), 8);
    let mut ctl1 = ctl1;
    ctl1.set_model_checked(true);
    let mut log = |_: &str| {};
    let res1 = run_batch(
        &game,
        &cfg,
        ("Japanese", "English"),
        &batch1,
        &ctl1,
        None,
        &mut log,
    )
    .unwrap();
    assert!(
        !res1.deferred.is_empty(),
        "preempted round must defer unstarted background waves"
    );
    assert_eq!(
        res1.skipped.get("not_sent").copied().unwrap_or(0),
        0,
        "deferred lines must not be counted as not_sent"
    );

    // Queue the newly seen line and finish round 1: deferred lines return behind the seen line.
    queue.offer(item(&seen_line, true), Instant::now());
    queue.finish(&res1);
    assert!(
        queue.ready(Instant::now()),
        "newly seen line must be ready immediately after round 1 yields"
    );

    let batch2 = queue.take_batch();
    assert_eq!(
        batch2[0].text, seen_line,
        "newly seen line must be first in round 2"
    );
    let mut ctl2 = Ctl::silent();
    ctl2.set_model_checked(true);
    let res2 = run_batch(
        &game,
        &cfg,
        ("Japanese", "English"),
        &batch2,
        &ctl2,
        None,
        &mut log,
    )
    .unwrap();
    queue.finish(&res2);
    while queue.counts().queued > 0 {
        let batch = queue.take_batch();
        let res = run_batch(
            &game,
            &cfg,
            ("Japanese", "English"),
            &batch,
            &ctl2,
            None,
            &mut log,
        )
        .unwrap();
        queue.finish(&res);
    }

    let order = requested.lock().unwrap();
    let pos_seen = order
        .iter()
        .position(|s| s == &seen_line)
        .expect("seen line was requested");
    let pos_last_bg = order
        .iter()
        .position(|s| s == &bg_lines[7])
        .expect("last background line was requested");
    assert!(
        pos_seen < pos_last_bg,
        "seen line must start before the preempted round's last wave (seen at {pos_seen}, last bg at {pos_last_bg}, order={order:?})"
    );
    assert_eq!(queue.counts().queued, 0);
    server.finish();
}

#[test]
fn a_running_translate_takes_extracted_lines_and_runtime_lines_wait() {
    let now = Instant::now();
    let mut queue = Queue::default();
    queue.offer(item("extracted", true), now);
    queue.offer(runtime("drawn by a plugin"), now);
    queue.offer(item("area", false), now);
    assert_eq!(queue.hand_to_translate(), ["extracted", "area"]);
    assert_eq!(
        queue.counts().queued,
        3,
        "handed lines still count as queued"
    );
    let batch = queue.take_batch();
    assert_eq!(batch, [runtime("drawn by a plugin")]);
    queue.finish(&done(&["drawn by a plugin"], &[]));
    queue.translate_ended(now);
    assert!(queue.ready(now), "returned lines go without a wait");
    let back: Vec<_> = queue.take_batch().into_iter().map(|i| i.text).collect();
    assert_eq!(back, ["extracted", "area"]);
}

#[test]
fn a_batch_that_could_not_start_goes_back_to_the_front() {
    let now = Instant::now();
    let mut queue = Queue::default();
    queue.offer(item("first", true), now);
    queue.take_batch();
    queue.offer(item("second", false), now);
    queue.requeue();
    let order: Vec<_> = queue.take_batch().into_iter().map(|i| i.text).collect();
    assert_eq!(order, ["first", "second"]);
    queue.abandon();
    assert_eq!(queue.counts().couldnt, 2);
}

/// Runtime-only answers reach the live table as backstop rows: an exact
/// row, plus a number pattern for counters and a slot pattern for lines
/// that keep a name or variable code (`docs/text-fit.md#runtime-backstop`).
#[test]
fn runtime_only_answers_become_live_backstop_rows() {
    use crate::engine::mvmz::textfit::live_rows;
    assert_eq!(
        live_rows("ランタンを拾った", "Picked up the lantern").collect::<Vec<_>>(),
        [json!({"v": 1, "exact": ["ランタンを拾った", "Picked up the lantern"]})]
    );
    assert_eq!(
        live_rows("見つけた鍵 3 / 10", "Keys found 3 / 10").collect::<Vec<_>>(),
        [
            json!({"v": 1, "exact": ["見つけた鍵 3 / 10", "Keys found 3 / 10"]}),
            json!({"v": 1, "numeric": [["見つけた鍵 ", 0, " / ", 1, ""],
                ["Keys found ", 0, " / ", 1, ""]]}),
        ]
    );
    assert_eq!(
        live_rows(r"\N[1]は眠った", r"\N[1] fell asleep").collect::<Vec<_>>(),
        [
            json!({"v": 1, "rich": [r"\N[1]は眠った", r"\N[1] fell asleep"]}),
            json!({"v": 1, "pattern": [["", 0, "は眠った"], ["", 0, " fell asleep"]]}),
        ]
    );
}

#[test]
fn the_low_hardware_tier_starts_auto_fix_off() {
    let managed = config::Translator::Managed("index-translate-2b").setting();
    let cfg = Settings::from_iter([(config::TRANSLATOR_KEY.into(), managed)]);
    let cpu = crate::runtime::Hardware::preview("cpu");
    assert!(hardware_reason(&cfg, Some(&cpu)).is_some());
    let laptop = crate::runtime::Hardware::preview("laptop");
    assert_eq!(hardware_reason(&cfg, Some(&laptop)), None);
    // An endpoint translator does not share this PC's GPU with Self Host.
    assert_eq!(hardware_reason(&config::defaults(), Some(&cpu)), None);
}

/// The pre-warm follows the Auto fix default's hardware rule and only
/// applies to Self Host; neither case below may start a server.
#[test]
fn the_prewarm_only_starts_self_host_on_capable_hardware() {
    let session = crate::runtime::ManagedSession::default();
    let cpu = crate::runtime::Hardware::preview("cpu");
    let managed = config::Translator::Managed("index-translate-2b").setting();
    let cfg = Settings::from_iter([(config::TRANSLATOR_KEY.into(), managed)]);
    let mut log = |_: &str| {};
    assert_eq!(
        prewarm(&cfg, (&session, &cpu), &mut log, &Ctl::default()).unwrap(),
        None,
        "the low tier cannot run the game and the model together"
    );
    let desktop = crate::runtime::Hardware::preview("desktop");
    assert_eq!(
        prewarm(
            &config::defaults(),
            (&session, &desktop),
            &mut log,
            &Ctl::default()
        )
        .unwrap(),
        None,
        "an endpoint translator has no server to start"
    );
}

mod batch;
mod context_ab;
mod coverage_queue;
mod e2e;
mod growing;
mod loadtime_live;
mod parallel;
#[cfg(target_os = "linux")]
mod responsive;
mod round_work;
mod sample;
mod seen_list;
mod stop_continue;
mod throughput;

/// An answer no live row can show (its lines do not match the source's)
/// leaves the line unfixed.
#[test]
fn an_answer_without_a_live_row_is_not_fixed() {
    let kind = plan::Kind::Extracted("一行だけ".into());
    assert!(publish::rows_for(&kind, "Two\nlines").is_empty());
    assert!(!publish::rows_for(&kind, "Only one line").is_empty());
}
