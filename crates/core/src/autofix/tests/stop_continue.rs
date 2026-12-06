//! Stop and Continue on a real game, by hand: play with the monitor until
//! lines are queued, Stop with a batch out, Continue, close the game, stop
//! the finishing, read the seen list back as after a restart, finish it, and
//! build the answers into the working copy. Then boot the copy again.
//! Prints counts, timings and checks only, no game text.
//!
//! ```sh
//! RPGMRT_HOME=<scratch home with the model> RPGMRT_AUTOFIX_GAME=<game folder> \
//!   cargo test --lib autofix::tests::stop_continue::stop_and_continue_end_to_end \
//!   -- --ignored --nocapture
//! ```
//!
//! `RPGMRT_AUTOFIX_MODEL` picks the catalogue model (default
//! `index-translate-2b`) and `RPGMRT_AUTOFIX_SECONDS` the longest wait for
//! lines to be queued (default 90).

use super::super::*;
use serde_json::{json, Map, Value};
use std::fs;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_owned())
}

fn report(step: &str, session: &Session) {
    let progress = session.progress(Instant::now());
    println!(
        "STEP {step}: card {} / {} · {} fixed · {} couldn't · queued {} · seen list {} · stopped {} · finishing {}",
        progress.done,
        progress.total,
        progress.fixed,
        progress.couldnt,
        progress.left,
        session.seen.len(),
        progress.stopped,
        progress.finishing
    );
}

#[allow(clippy::too_many_arguments)]
fn one_batch(
    game: &Game,
    cfg: &crate::config::Settings,
    session: &mut Session,
    ctl: &mut Ctl,
    managed: &crate::runtime::ManagedSession,
    hardware: &crate::runtime::Hardware,
    log: &mut dyn FnMut(&str),
) -> usize {
    let batch = session.queue.take_batch();
    session.running = true;
    ctl.scan = Some(session.scan.clone());
    let result = run_batch(
        game,
        cfg,
        ("Japanese", "English"),
        &batch,
        ctl,
        Some((managed, hardware)),
        log,
    )
    .unwrap();
    println!(
        "MEASURE batch: {} lines · {} asked · {} fixed · {} couldn't · {} not needed · {:.2} s",
        batch.len(),
        result.asked,
        result.fixed.len(),
        result.failed.len(),
        result.not_needed.len(),
        result.seconds
    );
    session.finish_batch(&result).unwrap();
    result.fixed.len()
}

#[test]
#[ignore = "needs a real game and model; run by hand"]
fn stop_and_continue_end_to_end() {
    let home = config::app_dir();
    assert!(
        !home.ends_with("dev-home"),
        "set RPGMRT_HOME to a scratch home"
    );
    let path = std::env::var("RPGMRT_AUTOFIX_GAME").expect("RPGMRT_AUTOFIX_GAME");
    let model = env_or("RPGMRT_AUTOFIX_MODEL", "index-translate-2b");
    let seconds: u64 = env_or("RPGMRT_AUTOFIX_SECONDS", "90").parse().unwrap();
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
    // A clean start: no seen list from an earlier run.
    seen::SeenList::for_game(&game.path, "Japanese", "English", false)
        .unwrap()
        .clear()
        .unwrap();
    let mut log = |line: &str| {
        if line.contains("CUDA")
            || line.contains("offload")
            || line.contains("GPU")
            || line.starts_with("Auto fix:")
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
    let mut opts = crate::runner::LaunchOptions::from_config(&cfg);
    opts.headless = true;
    let process = crate::runner::launch_game(&copy, &opts, Some(&capture), &mut log).unwrap();
    println!("STEP play: game launched headless (pid {})", process.pid());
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
    let mut session = Session::start(
        &game,
        &copy,
        ("Japanese", "English"),
        false,
        &watch.collector,
        &mut log,
    )
    .unwrap();
    prewarm(&cfg, (&managed, &hardware), &mut log, &Ctl::default()).unwrap();
    let mut ctl = Ctl::default();
    ctl.live_copy = Some(copy.clone());

    // Play until a batch's worth is queued.
    let launched = Instant::now();
    while session.queue.counts().queued < Shape::default().lines + 4
        && launched.elapsed() < Duration::from_secs(seconds)
        && process.is_running()
    {
        std::thread::sleep(Duration::from_millis(250));
        session.absorb_settled(&watch.collector, &mut log);
    }
    report("queued", &session);
    let on_disk = seen::SeenList::for_game(&game.path, "Japanese", "English", false)
        .unwrap()
        .len();
    println!("CHECK seen list on disk while playing: {on_disk} lines");
    assert_eq!(on_disk, session.seen.len(), "saved as queued");
    assert!(on_disk > 0, "the game showed no untranslated lines");

    // Stop with a batch out: it finishes, nothing more is asked.
    session.queue.since = Some(Instant::now() - BATCH_WAIT);
    assert!(session.ready(Instant::now()));
    let batch = session.queue.take_batch();
    session.running = true;
    session.stop(&mut log);
    println!("STEP stop: pressed with {} lines in flight", batch.len());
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
    session.finish_batch(&result).unwrap();
    println!(
        "CHECK the batch in flight finished after Stop: {} fixed",
        result.fixed.len()
    );
    let mut fixed = result.fixed.len();
    let stopped_at = Instant::now();
    while stopped_at.elapsed() < Duration::from_secs(8) && process.is_running() {
        std::thread::sleep(Duration::from_millis(250));
        session.absorb_settled(&watch.collector, &mut log);
        assert!(
            !session.ready(Instant::now() + BATCH_WAIT),
            "asked while stopped"
        );
    }
    report("stopped, still collecting", &session);

    // Continue while playing.
    session.resume_work();
    if session.has_lines() && session.ready(Instant::now()) {
        fixed += one_batch(
            &game,
            &cfg,
            &mut session,
            &mut ctl,
            &managed,
            &hardware,
            &mut log,
        );
    }
    report("continued", &session);

    // Close the game: what is left is finished with the game closed.
    process.stop();
    let _ = capture.stop();
    let measurement = watch.finish().unwrap();
    println!("STEP close: {}", measurement.summary());
    let left = session.game_closed(false);
    report("finishing", &session);
    if left && session.ready(Instant::now()) {
        fixed += one_batch(
            &game,
            &cfg,
            &mut session,
            &mut ctl,
            &managed,
            &hardware,
            &mut log,
        );
    }
    // Stop the finishing and quit, as RPGT closing would.
    session.stop(&mut log);
    report("finishing stopped", &session);
    let first = session.end(false, &mut log);
    println!(
        "STEP quit: session {} fixed · {} couldn't · {} left",
        first.fixed,
        first.couldnt.len(),
        first.left
    );

    // RPGT starts again: the page reads the count and Continue resumes.
    let (count, stretch) = seen::SeenList::peek(&game.path, "Japanese", "English", false).unwrap();
    println!(
        "CHECK after restart: Queued {count} · paused card {} / {}",
        stretch.done, stretch.total
    );
    assert_eq!(count, first.left);
    let mut later = Session::resume(&game, &copy, ("Japanese", "English"), false, &mut log);
    assert_eq!(later.queue.counts().queued, count);
    report("continue after restart", &later);
    let mut rounds = 0;
    while later.has_lines() && rounds < 60 {
        if later.ready(Instant::now()) {
            fixed += one_batch(
                &game, &cfg, &mut later, &mut ctl, &managed, &hardware, &mut log,
            );
            rounds += 1;
        } else {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
    report("finished", &later);
    let summary = later.end(false, &mut log);
    println!(
        "STEP finished: {} fixed · {} couldn't · {} dropped · {} left in the seen list · finished {}",
        summary.fixed,
        summary.couldnt.len(),
        summary.dropped.len(),
        summary.left,
        summary.finished
    );
    assert_eq!(
        summary.left,
        summary.couldnt.len() - summary.dropped.len(),
        "only lines waiting for their second try are left"
    );
    managed.stop().unwrap();

    // The answers are built into the working copy, as after Auto fix today.
    let request =
        crate::flow::PendingInjection::for_pair(cfg.clone(), "Japanese".into(), "English".into());
    let injected = request
        .when_closed(&game, false, &mut log, &Ctl::default())
        .unwrap()
        .unwrap();
    println!(
        "STEP inject: {} strings into {} files",
        injected.applied, injected.files
    );
    assert!(fixed == 0 || injected.applied > 0);
    assert!(!crate::game_store::copy_path(copy.as_ref(), crate::game_store::LIVE_TABLE).exists());

    // The next launch boots the copy with the answers built in.
    let mut opts = crate::runner::LaunchOptions::from_config(&cfg);
    opts.headless = true;
    let mut process = crate::runner::launch_game(&copy, &opts, None, &mut log).unwrap();
    let booted = Instant::now();
    while booted.elapsed() < Duration::from_secs(15) && process.is_running() {
        std::thread::sleep(Duration::from_millis(500));
    }
    let boot = process.report().unwrap();
    let alive = process.is_running();
    process.stop();
    println!(
        "CHECK next launch: running after 15 s {alive} · boot problems {} · error notices {}",
        boot.problems.len(),
        boot.notices
            .iter()
            .filter(|entry| entry.notice.kind.is_error())
            .count()
    );
    assert!(
        !boot.has_errors(),
        "the translated copy reported load errors"
    );
    println!("MEASURE total fixed across the run: {fixed}");
}
