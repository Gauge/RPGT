//! Auto fix on a real game, by hand: the working copy with the real
//! TranslatorTextFit and monitor plugins, the game booted headless, and the
//! selected Self Host model. Prints counts and timings only.
//!
//! ```sh
//! RPGMRT_HOME=<scratch home with the model> RPGMRT_AUTOFIX_GAME=<game folder> \
//!   cargo test --lib autofix::tests::sample::sample_end_to_end -- --ignored --nocapture
//! ```
//!
//! `RPGMRT_AUTOFIX_MODEL` picks the catalogue model (default
//! `index-translate-2b`), `RPGMRT_AUTOFIX_SECONDS` the play time (default
//! 120) and `RPGMRT_AUTOFIX_WATCH_ONLY=1` plays with the monitor alone, for
//! a session `rpgt autofix-explain` can replay before Auto fix runs.

use super::super::*;
use serde_json::{json, Map, Value};
use std::fs;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_owned())
}

/// The text the monitor saw on screen in its latest snapshot.
fn on_screen(dir: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(dir.join("latest.json")) else {
        return Vec::new();
    };
    let Ok(snapshot) = serde_json::from_str::<Value>(text.trim()) else {
        return Vec::new();
    };
    crate::observe::screen_rows(&snapshot)
        .filter_map(|row| row["t"].as_str())
        .map(crate::autofix::resolve::shown)
        .collect()
}

#[test]
#[ignore = "needs a real game and model; run by hand"]
fn sample_end_to_end() {
    let home = config::app_dir();
    assert!(
        !home.ends_with("dev-home"),
        "set RPGMRT_HOME to a scratch home"
    );
    let path = std::env::var("RPGMRT_AUTOFIX_GAME").expect("RPGMRT_AUTOFIX_GAME");
    let model = env_or("RPGMRT_AUTOFIX_MODEL", "index-translate-2b");
    let seconds: u64 = env_or("RPGMRT_AUTOFIX_SECONDS", "120").parse().unwrap();
    let watch_only = std::env::var_os("RPGMRT_AUTOFIX_WATCH_ONLY").is_some();
    let mut cfg: Map<String, Value> = fs::read_to_string(home.join("config.json"))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    for (key, value) in [
        ("config_version", json!(4)),
        ("translator", json!({"managed": model})),
        ("source_language", json!("Japanese")),
        ("target_language", json!("English")),
        ("measure_coverage", json!(true)),
    ] {
        cfg.insert(key.into(), value);
    }
    fs::write(home.join("config.json"), Value::Object(cfg).to_string()).unwrap();
    let cfg = config::try_load_config().unwrap();
    let game = Game::detect(&path).unwrap();
    let mut log = |line: &str| {
        if line.contains("CUDA")
            || line.contains("offload")
            || line.contains("GPU")
            || line.starts_with("Auto fix:")
            || line.starts_with("Scan")
        {
            println!("  {line}");
        }
    };
    let ctl = Ctl::default();
    let copy =
        crate::flow::prepare_for_play(&game, &cfg, Some("Japanese"), false, false, &ctl, &mut log)
            .unwrap();
    let capture = crate::observe::Capture::start(&game, &copy).unwrap();
    let managed = crate::runtime::ManagedSession::default();
    let hardware = crate::runtime::Hardware::detect();
    let launched = Instant::now();
    let mut opts = crate::runner::LaunchOptions::from_config(&cfg);
    opts.headless = true;
    let process = crate::runner::launch_game(&copy, &opts, Some(&capture), &mut log).unwrap();
    println!("MEASURE game launched (pid {})", process.pid());
    let dir = crate::observe::feed_dir(&game);
    let mut watch = crate::observe::start_session(
        &crate::game_store::copy_path(copy.as_ref(), crate::observe::FEED_FILE),
        &dir,
        &cfg,
        "Japanese",
        "English",
        crate::observe::DEFAULT_PORT,
        |_| {},
    )
    .unwrap();
    let mut session = (!watch_only).then(|| {
        Session::start(
            &game,
            &copy,
            ("Japanese", "English"),
            false,
            &watch.collector,
            &mut log,
        )
        .unwrap()
    });
    if session.is_some() {
        let started = Instant::now();
        prewarm(&cfg, (&managed, &hardware), &mut log, &Ctl::default()).unwrap();
        println!(
            "MEASURE model ready {:.1} s after launch ({:.1} s loading)",
            launched.elapsed().as_secs_f64(),
            started.elapsed().as_secs_f64()
        );
    }
    let mut ctl = Ctl::default();
    ctl.live_copy = Some(copy.clone());
    // Answers that should replace text on screen, and when they were written.
    let mut waiting: Vec<(String, Instant)> = Vec::new();
    let mut switched = 0;
    let mut batches = 0;
    while launched.elapsed() < Duration::from_secs(seconds) && process.is_running() {
        std::thread::sleep(Duration::from_millis(250));
        let screen = on_screen(&dir);
        waiting.retain(|(answer, written)| {
            let shown = screen.iter().any(|text| text.contains(answer.as_str()));
            if shown {
                switched += 1;
                println!(
                    "MEASURE screen switched {:.1} s after the live row",
                    written.elapsed().as_secs_f64()
                );
            }
            !shown
        });
        let Some(session) = session.as_mut() else {
            continue;
        };
        session.absorb_settled(&watch.collector, &mut log);
        if !session.queue.ready(Instant::now()) {
            continue;
        }
        let batch = session.queue.take_batch();
        ctl.scan = Some(session.scan.clone());
        let result = run_batch(
            &game,
            &cfg,
            ("Japanese", "English"),
            &batch,
            &ctl,
            Some((&managed, &hardware)),
            &mut log,
        )
        .unwrap();
        session.queue.finish(&result);
        batches += 1;
        println!(
            "MEASURE batch {batches}: {} lines · {} asked · {} fixed · {} couldn't · skipped {:?} · \
             {:.2} s ({:.2} s translating, {:.2} s its own)",
            batch.len(),
            result.asked,
            result.fixed.len(),
            result.failed.len(),
            result.skipped,
            result.seconds,
            result.translate_seconds,
            result.seconds - result.translate_seconds
        );
        let cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
        let now = Instant::now();
        for text in &result.fixed {
            let scan = session.scan.current().unwrap();
            let planner = plan::Planner::new(&scan, &[], ("Japanese", "English"), true);
            let item = batch.iter().find(|item| &item.text == text).unwrap();
            let kind = planner.kind_of(item);
            if let Some((answer, _)) = kind.source().and_then(|source| cache.get_with_meta(source))
            {
                waiting.push((crate::autofix::resolve::shown(answer), now));
            }
        }
    }
    println!(
        "MEASURE {} batches · {switched} fixed lines seen switched on screen · {} not seen again",
        batches,
        waiting.len()
    );
    process.stop();
    let _ = capture.stop();
    let measurement = watch.finish().unwrap();
    println!("MEASURE monitor: {}", measurement.summary());
    if let Some(session) = session {
        let summary = session.end(false, &mut |_| {});
        println!(
            "MEASURE session: {} fixed · {} couldn't · {} left · skipped {:?}",
            summary.fixed,
            summary.couldnt.len(),
            summary.left,
            summary.skipped
        );
    }
    managed.stop().unwrap();
}
