//! Auto fix in load-time mode with a thin copy, on a real game, by hand:
//! play until lines are queued, answer a batch and see the plugin apply it
//! from the translation file with no inject and no reload, queue more, kill
//! the game in the middle, read the seen list back from the translation
//! file as after a restart, and Continue until it is done. The original
//! folder ends byte-identical except the translation file and its backup.
//! Prints counts, timings and checks only, no game text.
//!
//! ```sh
//! RPGMRT_HOME=<scratch home with the model> RPGMRT_AUTOFIX_GAME=<game folder> \
//!   cargo test --lib autofix::tests::loadtime_live::load_time_auto_fix_end_to_end \
//!   -- --ignored --nocapture
//! ```
//!
//! `RPGMRT_AUTOFIX_MODEL` picks the catalogue model (default
//! `index-translate-2b`) and `RPGMRT_AUTOFIX_SECONDS` the longest wait for
//! lines to be queued (default 90).

use super::super::*;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_owned())
}

fn hashes(root: &Path) -> BTreeMap<String, String> {
    use sha2::Digest;
    let mut files = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                stack.push(path);
            } else {
                let mut digest = sha2::Sha256::new();
                std::io::copy(&mut fs::File::open(&path).unwrap(), &mut digest).unwrap();
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                files.insert(name, format!("{:x}", digest.finalize()));
            }
        }
    }
    files
}

fn plugin_log(copy: &Path) -> Vec<Value> {
    fs::read_to_string(crate::game_store::copy_path(
        copy,
        crate::engine::mvmz::loadtime::LOG_FILE,
    ))
    .unwrap_or_default()
    .lines()
    .filter_map(|line| serde_json::from_str(line).ok())
    .collect()
}

fn live_rows(log: &[Value]) -> Vec<&Value> {
    log.iter().filter(|row| row["kind"] == "live").collect()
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
fn load_time_auto_fix_end_to_end() {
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
        ("translation_mode", json!("load_time")),
        ("working_copy", json!("thin")),
    ] {
        cfg.insert(key.into(), value);
    }
    fs::write(home.join("config.json"), Value::Object(cfg).to_string()).unwrap();
    let cfg = config::try_load_config().unwrap();
    let game = Game::detect(&path).unwrap();
    let place = crate::engine::mvmz::translation_file::Place::new(&game, "Japanese", "English");
    let before = hashes(&game.path);
    let ours = |name: &str| name == place.name || name == format!("{}.bak", place.name);
    // A clean start: no seen list from an earlier run, in either store.
    let mut clean = seen::SeenList::for_game(&game.path, "Japanese", "English", true).unwrap();
    clean.clear().unwrap();
    clean.sync().unwrap();
    let mut log = |line: &str| {
        if line.contains("CUDA")
            || line.contains("offload")
            || line.contains("GPU")
            || line.starts_with("Auto fix:")
            || line.contains("load-time")
        {
            println!("  {line}");
        }
    };
    let ctl = Ctl::default();
    let copy =
        crate::flow::prepare_for_play(&game, &cfg, Some("Japanese"), false, false, &ctl, &mut log)
            .unwrap();
    let info = crate::workdir::copy_info(&copy, &game.path).unwrap();
    println!(
        "CHECK copy layout: {:?} · {} file(s) linked · {} cloned",
        info.layout, info.linked, info.cloned
    );
    assert_eq!(info.layout, Some(crate::workdir::Layout::Thin));
    let file = place.existing().expect("the translation file is in place");
    println!(
        "CHECK translation file beside the executable: {}",
        file.parent() == Some(place.dir.as_path())
    );
    let copy_data = hashes(&copy.join(&game.data_base));

    let capture = crate::observe::Capture::start(&game, &copy).unwrap();
    let managed = crate::runtime::ManagedSession::default();
    let hardware = crate::runtime::Hardware::detect();
    let mut opts = crate::runner::LaunchOptions::from_config(&cfg);
    opts.headless = true;
    let process = crate::runner::launch_game(&copy, &opts, Some(&capture), &mut log).unwrap();
    println!("STEP play: game launched headless (pid {})", process.pid());
    // A failed check must not leave the game running.
    struct StopOnDrop<'a>(&'a crate::runner::RunningGame);
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            // The waiter thread kills the game; wait for it, or the game
            // outlives this process.
            self.0.stop();
            let start = Instant::now();
            while self.0.is_running() && start.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    let _stop = StopOnDrop(&process);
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
        true,
        &watch.collector,
        &mut log,
    )
    .unwrap();
    // The screen monitor's install is done by now; nothing after it may
    // touch the copy's plugin list.
    let plugins_js = fs::read(copy.join(&game.js_base).join("plugins.js")).unwrap();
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
    session.seen.flush();
    let queued = session.seen.len();
    let (peeked, _) = seen::SeenList::peek(&game.path, "Japanese", "English", true).unwrap();
    println!("CHECK seen list while playing: {peeked} of {queued} lines in seen store");
    assert!(queued > 0, "the game showed no untranslated lines");
    assert_eq!(peeked, queued, "saved as queued");

    // A batch while playing: answered into the live section, applied by
    // the plugin from the file, with no inject.
    let live_before = live_rows(&plugin_log(&copy)).len();
    session.queue.since = Some(Instant::now() - BATCH_WAIT);
    let mut fixed = one_batch(
        &game,
        &cfg,
        &mut session,
        &mut ctl,
        &managed,
        &hardware,
        &mut log,
    );
    let translation = crate::engine::mvmz::translation_file::read(&file).unwrap();
    let live = &translation["live"];
    println!(
        "CHECK live section: {} file(s) of operations · {} label(s) · {} drawn row(s)",
        live["files"].as_object().map_or(0, Map::len),
        live["labels"].as_object().map_or(0, Map::len),
        live["drawn"].as_array().map_or(0, Vec::len)
    );
    println!(
        "CHECK live operation files: {:?}",
        live["files"]
            .as_object()
            .map(|files| files.keys().cloned().collect::<Vec<_>>())
            .unwrap_or_default()
    );
    let applied_at = Instant::now();
    let mut applied = Vec::new();
    while applied_at.elapsed() < Duration::from_secs(10) && process.is_running() {
        std::thread::sleep(Duration::from_millis(500));
        session.absorb_settled(&watch.collector, &mut log);
        let rows = plugin_log(&copy);
        applied = live_rows(&rows)
            .into_iter()
            .skip(live_before)
            .cloned()
            .collect();
        if !applied.is_empty() {
            break;
        }
    }
    println!(
        "CHECK the plugin applied the new file without a reload: {} live row(s) after {:.1} s: {}",
        applied.len(),
        applied_at.elapsed().as_secs_f64(),
        applied
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join(" ")
    );
    assert!(
        fixed == 0 || !applied.is_empty(),
        "the plugin did not pick up the answers"
    );
    assert_eq!(
        hashes(&copy.join(&game.data_base)),
        copy_data,
        "no data file in the copy was written"
    );
    assert!(
        fs::read(copy.join(&game.js_base).join("plugins.js")).unwrap() == plugins_js,
        "no inject step"
    );
    let errors: Vec<_> = plugin_log(&copy)
        .into_iter()
        .filter(|row| row["kind"] == "error")
        .collect();
    println!("CHECK plugin errors: {}", errors.len());
    assert!(errors.is_empty(), "{errors:?}");

    // Keep playing until more is queued, then kill the game in the middle.
    let more = Instant::now();
    while !session.has_lines()
        && more.elapsed() < Duration::from_secs(seconds / 2)
        && process.is_running()
    {
        std::thread::sleep(Duration::from_millis(250));
        session.absorb_settled(&watch.collector, &mut log);
    }
    let left_at_crash = session.seen.len();
    process.stop();
    let _ = capture.stop();
    let _ = watch.finish();
    println!("STEP crash: game killed with {left_at_crash} line(s) in the seen list");
    // RPGT goes too: nothing more is saved.
    drop(session);

    // RPGT starts again: the page reads the count from the translation
    // file, and Continue finishes it.
    let (count, _) = seen::SeenList::peek(&game.path, "Japanese", "English", true).unwrap();
    println!("CHECK after restart: Queued {count} (was {left_at_crash})");
    assert_eq!(count, left_at_crash, "the seen list survived");
    let mut later = Session::resume(&game, &copy, ("Japanese", "English"), true, &mut log);
    assert_eq!(later.queue.counts().queued, count);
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
    let summary = later.end(false, &mut log);
    println!(
        "STEP continue finished: {} fixed · {} couldn't · {} dropped · {} left · finished {}",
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
    println!("MEASURE total fixed across the run: {fixed}");

    // The original: only the translation file and its backup are new.
    let after = hashes(&game.path);
    let changed: Vec<&String> = after
        .keys()
        .chain(before.keys())
        .filter(|name| !ours(name) && before.get(*name) != after.get(*name))
        .collect();
    let added: Vec<&String> = after
        .keys()
        .filter(|name| !before.contains_key(*name))
        .collect();
    println!(
        "CHECK original folder: {} file(s) before, {} after, changed apart from the translation file: {} · added: {:?}",
        before.len(),
        after.len(),
        changed.len(),
        added
    );
    assert!(changed.is_empty(), "{changed:?}");
}

/// A test-only driver: commands in `rpgt-drive.jsonl` at the copy's root
/// start a new game with map events stopped, move the player and show a
/// message block from the loaded `$dataMap`; `rpgt-drive.log` records
/// each command done and, when it changes, the probed line as it is in
/// memory and the message on screen.
const DRIVER: &str = r#"(function () {
    var fs = require("fs"), path = require("path");
    var root = process.cwd();
    while (!fs.existsSync(path.join(root, ".rpgmrt-source"))) {
        var up = path.dirname(root); if (up === root) { return; } root = up;
    }
    var commands = path.join(root, "rpgt-drive.jsonl"), out = path.join(root, "rpgt-drive.log");
    var done = 0, probe = null, last = "";
    function log(row) { row.t = Date.now(); try { fs.appendFileSync(out, JSON.stringify(row) + "\n"); } catch (e) {} }
    function block(c) {
        var list = $dataMap.events[c.event].pages[c.page].list, texts = [];
        for (var i = c.index; i < list.length && list[i].code === 401; i++) { texts.push(list[i].parameters[0]); }
        return texts;
    }
    setInterval(function () {
        var rows = [];
        try { rows = fs.readFileSync(commands, "utf8").split("\n").filter(Boolean).map(JSON.parse); } catch (e) {}
        var scene = SceneManager._scene ? SceneManager._scene.constructor.name : "";
        var onMap = scene === "Scene_Map" && $dataMap && !$gamePlayer.isTransferring() &&
            $gameMap.mapId() > 0 && (!SceneManager.isSceneChanging || !SceneManager.isSceneChanging());
        while (done < rows.length) {
            var c = rows[done];
            if (c.cmd === "new") {
                if (!scene || scene === "Scene_Boot") { break; }
                Game_Map.prototype.setupStartingEvent = function () { return false; };
                Game_Map.prototype.updateEvents = function () {};
                Game_Map.prototype.updateInterpreter = function () {};
                DataManager.setupNewGame();
                SceneManager.goto(Scene_Map);
            } else if (c.cmd === "transfer") {
                if (!onMap) { break; }
                $gameMessage.clear();
                $gamePlayer.reserveTransfer(c.map, 0, 0, 2, 0);
            } else if (c.cmd === "show") {
                if (!onMap || $gameMap.mapId() !== c.map) { break; }
                probe = c;
                $gameMessage.clear();
                block(c).forEach(function (text) { $gameMessage.add(text); });
            }
            done++;
            log({ done: c.n, cmd: c.cmd });
        }
        var now = JSON.stringify({
            scene: scene, map: $gameMap && $gameMap.mapId ? $gameMap.mapId() : 0,
            memory: probe && onMap && $gameMap.mapId() === probe.map ? block(probe).join("\n") : null,
            message: $gameMessage ? $gameMessage._texts.join("\n") : null
        });
        if (now !== last) { last = now; var row = JSON.parse(now); row.state = 1; log(row); }
    }, 500);
})();
"#;

/// The first message block of a map: (event, page, index of its first 401).
fn first_block(map: &Value) -> Option<(usize, usize, usize)> {
    for (event, value) in map["events"].as_array()?.iter().enumerate() {
        for (page, value) in value["pages"].as_array().into_iter().flatten().enumerate() {
            let list = value["list"].as_array()?;
            if let Some(index) = list.iter().position(|command| {
                command["code"] == 401
                    && command["parameters"][0].as_str().is_some_and(|text| {
                        text.chars()
                            .any(|ch| ('\u{3040}'..='\u{30ff}').contains(&ch))
                    })
            }) {
                return Some((event, page, index));
            }
        }
    }
    None
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// Live operations applied in memory in a running game on a map: a line on
/// screen is answered and changes without a reload, and a map entered
/// afterwards gets its answer at load. Same environment as above; the
/// evidence (driver log, plugin log, monitor feed) stays in the copy and
/// `RPGMRT_EVIDENCE` names a folder to copy it to.
#[test]
#[ignore = "needs a real game and model; run by hand"]
fn load_time_live_on_a_map() {
    let home = config::app_dir();
    assert!(
        !home.ends_with("dev-home"),
        "set RPGMRT_HOME to a scratch home"
    );
    let path = std::env::var("RPGMRT_AUTOFIX_GAME").expect("RPGMRT_AUTOFIX_GAME");
    let model = env_or("RPGMRT_AUTOFIX_MODEL", "index-translate-2b");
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
        ("translation_mode", json!("load_time")),
        ("working_copy", json!("thin")),
    ] {
        cfg.insert(key.into(), value);
    }
    fs::write(home.join("config.json"), Value::Object(cfg).to_string()).unwrap();
    let cfg = config::try_load_config().unwrap();
    let game = Game::detect(&path).unwrap();
    let mut log = |line: &str| {
        if line.contains("CUDA") || line.starts_with("Auto fix:") || line.contains("load-time") {
            println!("  {line}");
        }
    };
    // Two maps with a message block each, in the original data.
    let mut maps = Vec::new();
    let mut names: Vec<String> = game.data_files().into_iter().collect();
    names.sort();
    for name in names {
        let Some(id) = name
            .strip_prefix("Map")
            .and_then(|rest| rest.strip_suffix(".json"))
            .and_then(|digits| digits.parse::<u64>().ok())
        else {
            continue;
        };
        let data: Value =
            serde_json::from_slice(&fs::read(game.path.join(&game.data_base).join(&name)).unwrap())
                .unwrap();
        if let Some(at) = first_block(&data) {
            maps.push((id, name, at));
        }
        if maps.len() == 2 {
            break;
        }
    }
    assert_eq!(maps.len(), 2, "two maps with a message block");
    let [(map_a, file_a, at_a), (map_b, file_b, at_b)] = [maps[0].clone(), maps[1].clone()];
    println!(
        "STEP maps: {file_a} event {} page {} · {file_b} event {} page {}",
        at_a.0, at_a.1, at_b.0, at_b.1
    );

    let ctl = Ctl::default();
    let copy =
        crate::flow::prepare_for_play(&game, &cfg, Some("Japanese"), false, false, &ctl, &mut log)
            .unwrap();
    assert_eq!(
        crate::workdir::copy_info(&copy, &game.path).unwrap().layout,
        Some(crate::workdir::Layout::Thin)
    );
    // The driver goes last in the plugin list.
    let js = copy.join(&game.js_base);
    fs::write(js.join("plugins/RPGTTestDriver.js"), DRIVER).unwrap();
    let list = fs::read_to_string(js.join("plugins.js")).unwrap();
    let end = list.rfind(']').unwrap();
    fs::write(
        js.join("plugins.js"),
        format!(
            "{},\n{{\"name\":\"RPGTTestDriver\",\"status\":true,\"description\":\"\",\"parameters\":{{}}}}\n{}",
            list[..end].trim_end(),
            &list[end..]
        ),
    )
    .unwrap();
    let drive = copy.join("rpgt-drive.jsonl");
    let driver_log = copy.join("rpgt-drive.log");
    for stale in [
        &drive,
        &driver_log,
        &crate::game_store::copy_path(copy.as_ref(), crate::engine::mvmz::loadtime::LOG_FILE),
    ] {
        let _ = fs::remove_file(stale);
    }
    fs::write(&drive, "").unwrap();
    let mut sent = 0;
    let mut command = |row: Value| {
        sent += 1;
        let mut row = row;
        row["n"] = sent.into();
        let mut file = fs::OpenOptions::new().append(true).open(&drive).unwrap();
        use std::io::Write;
        writeln!(file, "{row}").unwrap();
        sent
    };
    let wait_done = |n: usize, seconds: u64| {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(seconds) {
            if read_jsonl(&driver_log).iter().any(|row| row["done"] == n) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        false
    };

    let capture = crate::observe::Capture::start(&game, &copy).unwrap();
    let managed = crate::runtime::ManagedSession::default();
    let hardware = crate::runtime::Hardware::detect();
    let mut opts = crate::runner::LaunchOptions::from_config(&cfg);
    opts.headless = true;
    let process = crate::runner::launch_game(&copy, &opts, Some(&capture), &mut log).unwrap();
    struct StopOnDrop<'a>(&'a crate::runner::RunningGame);
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            // The waiter thread kills the game; wait for it, or the game
            // outlives this process.
            self.0.stop();
            let start = Instant::now();
            while self.0.is_running() && start.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    }
    let _stop = StopOnDrop(&process);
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
        true,
        &watch.collector,
        &mut log,
    )
    .unwrap();
    prewarm(&cfg, (&managed, &hardware), &mut log, &Ctl::default()).unwrap();
    let mut ctl = Ctl::default();
    ctl.live_copy = Some(copy.clone());
    ctl.scan = Some(session.scan.clone());

    // Onto map A with its line on screen, untranslated.
    let n = command(json!({"cmd": "new"}));
    assert!(wait_done(n, 90), "a new game started");
    let n = command(json!({"cmd": "transfer", "map": map_a}));
    assert!(wait_done(n, 30), "moved to map A");
    let n = command(
        json!({"cmd": "show", "map": map_a, "event": at_a.0, "page": at_a.1, "index": at_a.2}),
    );
    assert!(wait_done(n, 30), "the line is shown");
    std::thread::sleep(Duration::from_secs(4));
    let shown = read_jsonl(&driver_log)
        .into_iter()
        .rev()
        .find(|row| row["state"] == 1 && row["memory"].is_string())
        .expect("the driver probed the line");
    let source = shown["memory"].as_str().unwrap().to_owned();
    println!(
        "CHECK on map {map_a}: the line is in memory untranslated and on screen: {}",
        shown["message"] == shown["memory"]
    );

    // The answer, through an Auto fix batch for the line and one for map B's.
    let line_of = |file: &str, at: (usize, usize, usize)| -> String {
        let data: Value =
            serde_json::from_slice(&fs::read(game.path.join(&game.data_base).join(file)).unwrap())
                .unwrap();
        let list = data["events"][at.0]["pages"][at.1]["list"]
            .as_array()
            .unwrap()
            .clone();
        list[at.2..]
            .iter()
            .take_while(|command| command["code"] == 401)
            .map(|command| command["parameters"][0].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert!(
        line_of(&file_a, at_a) == source,
        "the original line is on screen"
    );
    // Each block as the scan extracted it.
    let (scan, _) = crate::pipeline::session_scan(&game, &cfg, &ctl, &session.scan).unwrap();
    let extracted = |file: &str, at: (usize, usize, usize)| -> String {
        use crate::extract::Seg;
        scan.ex
            .locations
            .iter()
            .find(|(f, path, _)| {
                f == file
                    && matches!(path.as_slice(),
                        [Seg::Key(e), Seg::Idx(event), Seg::Key(p), Seg::Idx(page), Seg::Key(l), Seg::Idx(index), ..]
                        if e == "events" && p == "pages" && l == "list" && *event == at.0
                            && *page == at.1 && (*index == at.2 || *index + 1 == at.2))
            })
            .map(|(_, _, source)| source.clone())
            .expect("the block is extracted")
    };
    let items =
        [extracted(&file_a, at_a), extracted(&file_b, at_b)].map(|text| crate::autofix::Item {
            text,
            source: None,
            runtime_only: false,
            seen: true,
            shown: None,
        });
    let live_before = live_rows(&plugin_log(&copy)).len();
    let answered = Instant::now();
    let result = run_batch(
        &game,
        &cfg,
        ("Japanese", "English"),
        &items,
        &ctl,
        Some((&managed, &hardware)),
        &mut log,
    )
    .unwrap();
    println!(
        "MEASURE batch: {} asked · {} fixed · {} couldn't · {:.2} s",
        result.asked,
        result.fixed.len(),
        result.failed.len(),
        result.seconds
    );
    assert_eq!(result.fixed.len(), 2, "{result:?}");

    // The plugin applies it to the map in memory; the screen follows.
    let mut applied = Vec::new();
    let mut after = None;
    while answered.elapsed() < Duration::from_secs(30) {
        session.absorb_settled(&watch.collector, &mut log);
        applied = live_rows(&plugin_log(&copy))
            .into_iter()
            .skip(live_before)
            .cloned()
            .collect();
        after = read_jsonl(&driver_log).into_iter().rev().find(|row| {
            row["state"] == 1 && row["memory"].is_string() && row["memory"] != source.as_str()
        });
        if after.is_some() && applied.iter().any(|row| row["ops"].as_u64() > Some(0)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    println!(
        "CHECK plugin live rows: {}",
        applied
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join(" ")
    );
    assert!(applied
        .iter()
        .any(|row| row["ops"].as_u64() > Some(0) && row["skipped"] == 0));
    let after = after.expect("the line in memory changed without a reload");
    println!(
        "CHECK in memory on map {map_a}: changed {:.1} s after the answer, same map, no transfer",
        (after["t"].as_i64().unwrap() as f64 - shown["t"].as_i64().unwrap() as f64) / 1000.0
    );
    // The monitor: the message window on map A before and after, by script
    // (the drawn text has its codes resolved, so it is not the raw line).
    let answer_ms = after["t"].as_i64().unwrap();
    let shown_ms = shown["t"].as_i64().unwrap();
    let source_chars = |text: &str| {
        text.chars()
            .filter(|ch| {
                ('\u{3040}'..='\u{30ff}').contains(ch) || ('\u{4e00}'..='\u{9fff}').contains(ch)
            })
            .count()
    };
    let message = |row: &Value| -> Option<(usize, usize)> {
        let texts: Vec<&str> = row["visible"]
            .as_array()?
            .iter()
            .filter(|window| {
                window["cls"]
                    .as_str()
                    .is_some_and(|cls| cls.contains("Message"))
            })
            .filter_map(|window| window["t"].as_str())
            .collect();
        (!texts.is_empty()).then(|| {
            let all = texts.join("");
            (
                source_chars(&all),
                all.chars().filter(char::is_ascii_alphabetic).count(),
            )
        })
    };
    let on_a = |row: &&Value| row["mapId"] == map_a && row["scene"] == "Scene_Map";
    // The monitor reports on its own ticks: wait for the redraw to reach it.
    let mut feed = Vec::new();
    let waiting = Instant::now();
    while waiting.elapsed() < Duration::from_secs(20) {
        feed = read_jsonl(&crate::game_store::copy_path(
            copy.as_ref(),
            crate::observe::FEED_FILE,
        ));
        let seen = feed.iter().filter(on_a).any(|row| {
            row["ts"].as_i64().unwrap_or(0) >= answer_ms - 1000
                && message(row).is_some_and(|(jp, latin)| latin >= 10 && jp < latin / 4)
        });
        if seen {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let before_seen = feed.iter().filter(on_a).find(|row| {
        let ts = row["ts"].as_i64().unwrap_or(0);
        ts >= shown_ms && ts < answer_ms && message(row).is_some_and(|(jp, _)| jp >= 5)
    });
    let after_seen = feed.iter().filter(on_a).find(|row| {
        row["ts"].as_i64().unwrap_or(0) >= answer_ms - 1000
            && message(row).is_some_and(|(jp, latin)| latin >= 10 && jp < latin / 4)
    });
    println!(
        "CHECK monitor, message window on map {map_a}: untranslated at {:?} {:?} · answer at {:?} {:?} (source-script chars, latin letters)",
        before_seen.map(|row| &row["ts"]),
        before_seen.and_then(message),
        after_seen.map(|row| &row["ts"]),
        after_seen.and_then(message)
    );
    assert!(
        before_seen.is_some() && after_seen.is_some(),
        "the screen changed without a reload"
    );

    // Map B, entered afterwards, gets its answer at load.
    let n = command(json!({"cmd": "transfer", "map": map_b}));
    assert!(wait_done(n, 30), "moved to map B");
    let n = command(
        json!({"cmd": "show", "map": map_b, "event": at_b.0, "page": at_b.1, "index": at_b.2}),
    );
    assert!(wait_done(n, 30), "map B's line is shown");
    std::thread::sleep(Duration::from_secs(3));
    let timing = plugin_log(&copy)
        .into_iter()
        .rev()
        .find(|row| row["kind"] == "timing" && row["file"] == format!("data/{file_b}"))
        .expect("map B was patched at load");
    let probe_b = read_jsonl(&driver_log)
        .into_iter()
        .rev()
        .find(|row| row["state"] == 1 && row["map"] == map_b && row["memory"].is_string())
        .unwrap();
    let b_source = line_of(&file_b, at_b);
    println!(
        "CHECK map {map_b} at load: {} · translated in memory and on screen: {}",
        timing,
        probe_b["memory"] != b_source.as_str() && probe_b["message"] == probe_b["memory"]
    );
    assert!(timing["applied"].as_u64() > Some(0) && timing["skipped"] == 0);
    assert!(
        probe_b["memory"] != b_source.as_str(),
        "map B's line is translated"
    );
    let errors: Vec<_> = plugin_log(&copy)
        .into_iter()
        .filter(|row| row["kind"] == "error")
        .collect();
    assert!(errors.is_empty(), "{errors:?}");

    process.stop();
    let _ = capture.stop();
    let _ = watch.finish();
    managed.stop().unwrap();
    if let Ok(out) = std::env::var("RPGMRT_EVIDENCE") {
        let out = Path::new(&out);
        fs::create_dir_all(out).unwrap();
        for name in [
            "rpgt-drive.log",
            "rpgmrt-loadtime.jsonl",
            crate::observe::FEED_FILE,
        ] {
            let _ = fs::copy(copy.join(name), out.join(name));
        }
        let place = crate::engine::mvmz::translation_file::Place::new(&game, "Japanese", "English");
        if let Some(file) = place.existing() {
            let _ = fs::copy(&file, out.join(&place.name));
        }
    }
}
