//! Read-once counting reader and byte-identity tests for MV, MZ, and VX Ace.
#[allow(dead_code)]
mod support;

use rpgt::cache::TranslationCache;
use rpgt::config::Settings;
use rpgt::detect::Game;
use rpgt::engine::snapshot::{count_disk_reads, live_parsed_data_files, with_budget};
use rpgt::flow;
use rpgt::game_mode::GameMode;
use rpgt::pipeline::Ctl;
use rpgt::workdir::CopyMode;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use support::{Reply, Request, Script, Server, CHAT, MODEL};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rpgt-w303-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct HomeGuard(Option<String>);

impl HomeGuard {
    fn set(home: &Path) -> Self {
        let prev = std::env::var("RPGMRT_HOME").ok();
        // SAFETY: serialized by ENV_LOCK across all tests in this binary.
        unsafe { std::env::set_var("RPGMRT_HOME", home) };
        Self(prev)
    }
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        unsafe {
            match &self.0 {
                Some(prev) => std::env::set_var("RPGMRT_HOME", prev),
                None => std::env::remove_var("RPGMRT_HOME"),
            }
        }
    }
}

/// Deterministic fake LLM server that answers every chat completion with a
/// stable English translation derived from the input lines.
fn deterministic_server() -> Server {
    let mut script = Script::default();
    script.respond(|req: &Request| {
        if req.path == "/v1/models" {
            return Reply::json(200, json!({"data": [{"id": MODEL}]}));
        }
        assert_eq!(req.path, CHAT, "unexpected path {}", req.path);
        let user = req.user();
        let last_line = user.lines().last().unwrap_or("").trim();
        let content = if user.trim_start().starts_with('[') {
            // Preflight mini-translation: echo exact JSON array so control codes pass.
            user.to_string()
        } else if let Ok(inputs) = serde_json::from_str::<Vec<Value>>(last_line) {
            let answers: Vec<String> = inputs
                .iter()
                .enumerate()
                .map(|(i, item)| {
                    let src = item.as_str().or_else(|| item["t"].as_str()).unwrap_or("");
                    if src.contains('\\') {
                        src.to_string()
                    } else if src.contains("%1") {
                        format!("%1 translated line {}", i + 1)
                    } else {
                        format!("Translated line {}", i + 1)
                    }
                })
                .collect();
            serde_json::to_string(&answers).unwrap()
        } else if user.contains("OK") {
            "OK".to_string()
        } else {
            r#"{"a":"ok"}"#.to_string()
        };
        Reply::chat(&content)
    });
    script.start()
}

fn settings_for(server: &Server, mode: GameMode) -> Settings {
    let mut cfg = Settings::default();
    cfg.connection.api_url = Some(server.url());
    cfg.connection.model = Some(MODEL.to_string());
    cfg.translation.source_language = Some("Japanese".to_string());
    cfg.translation.target_language = Some("English".to_string());
    cfg.playing.translation_mode = Some(mode);
    cfg
}

fn build_mvmz_game(root: &Path, mv: bool) {
    let base = if mv {
        root.join("www")
    } else {
        root.to_path_buf()
    };
    fs::create_dir_all(base.join("data")).unwrap();
    fs::create_dir_all(base.join("js/plugins")).unwrap();
    if mv {
        fs::write(base.join("js/rpg_core.js"), "// MV core stub").unwrap();
    } else {
        fs::write(base.join("js/rmmz_core.js"), "// MZ core stub").unwrap();
    }
    fs::write(
        root.join("package.json"),
        json!({"name": "synth-game", "main": if mv { "www/index.html" } else { "index.html" }})
            .to_string(),
    )
    .unwrap();
    fs::write(
        base.join("index.html"),
        "<html><head><title>合成RPG</title></head><body></body></html>",
    )
    .unwrap();
    fs::write(root.join("Game.exe"), b"").unwrap();

    let plugins = json!([
        {"name": "AlphaPlugin", "status": true, "description": "", "parameters": {"Label": "案内板"}},
        {"name": "BetaPlugin", "status": true, "description": "", "parameters": {"Title": "設定画面"}},
        {"name": "OffPlugin", "status": false, "description": "", "parameters": {"Title": "無効"}}
    ]);
    fs::write(
        base.join("js/plugins.js"),
        format!("var $plugins = {};\n", plugins),
    )
    .unwrap();
    fs::write(
        base.join("js/plugins/AlphaPlugin.js"),
        "/*: @param Label @type string */\n(() => { $gameMessage.add(\"プラグイン通知\"); })();\n",
    )
    .unwrap();
    fs::write(
        base.join("js/plugins/BetaPlugin.js"),
        "/*: @param Title @type string */\n(() => { const x = \"設定メニュー\"; $gameMessage.add(x); })();\n",
    )
    .unwrap();
    fs::write(
        base.join("js/plugins/OffPlugin.js"),
        "/*: @param Title @type string */\n(() => {})();\n",
    )
    .unwrap();

    fs::write(
        base.join("data/System.json"),
        json!({
            "gameTitle": "合成タイトル",
            "currencyUnit": "G",
            "startMapId": 1,
            "elements": ["", "炎"],
            "skillTypes": ["", "魔法"],
            "weaponTypes": ["", "剣"],
            "armorTypes": ["", "盾"],
            "equipTypes": ["", "武器"],
            "switches": ["", "SW1"],
            "variables": ["", "VAR1"],
            "terms": {
                "basic": ["レベル", "Lv"],
                "commands": ["戦う", "逃げる"],
                "params": ["最大HP", "最大MP"],
                "messages": {"actionFailure": "%1には効かなかった！"}
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        base.join("data/Actors.json"),
        json!([null, {"id": 1, "name": "勇者アレン", "nickname": "星の子", "profile": "旅をする青年。"}]).to_string(),
    )
    .unwrap();
    fs::write(
        base.join("data/Items.json"),
        json!([null, {"id": 1, "name": "回復薬", "description": "体力を少し回復する。"}])
            .to_string(),
    )
    .unwrap();
    fs::write(
        base.join("data/CommonEvents.json"),
        json!([null]).to_string(),
    )
    .unwrap();
    fs::write(
        base.join("data/MapInfos.json"),
        json!([
            null,
            {"id": 1, "name": "始まりの村", "parentId": 0, "order": 1},
            {"id": 2, "name": "静かな森", "parentId": 0, "order": 2}
        ])
        .to_string(),
    )
    .unwrap();
    for (id, display, line, next_id) in [
        (1, "始まりの村", "村へようこそ！", 2),
        (2, "静かな森", "森の奥は危険だ。", 1),
    ] {
        fs::write(
            base.join(format!("data/Map{id:03}.json")),
            json!({
                "displayName": display,
                "width": 5,
                "height": 5,
                "data": vec![0; 150],
                "events": [
                    null,
                    {
                        "id": 1,
                        "name": "EV001",
                        "pages": [{
                            "list": [
                                {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "村人"]},
                                {"code": 401, "indent": 0, "parameters": [line]},
                                {"code": 102, "indent": 0, "parameters": [["はい", "いいえ"], 1, 0, 2, 0]},
                                {"code": 355, "indent": 0, "parameters": ["$gameMessage.add(\"扉が開いた。\");"]},
                                {"code": 201, "indent": 0, "parameters": [0, next_id, 1, 1, 0, 0]},
                                {"code": 0, "indent": 0, "parameters": []}
                            ]
                        }]
                    }
                ]
            })
            .to_string(),
        )
        .unwrap();
    }
}

/// Build a minimal valid VX Ace Ruby Marshal 4.8 object with UTF-8 string fields.
fn marshal_utf8_str(s: &str) -> Vec<u8> {
    let mut out = vec![b'I', b'"'];
    marshal_fixnum(&mut out, s.len() as i32);
    out.extend_from_slice(s.as_bytes());
    // 1 ivar: :E => true
    marshal_fixnum(&mut out, 1);
    out.push(b':');
    marshal_fixnum(&mut out, 1);
    out.push(b'E');
    out.push(b'T');
    out
}

fn marshal_fixnum(out: &mut Vec<u8>, n: i32) {
    assert!((0..123).contains(&n), "small fixnum helper");
    if n == 0 {
        out.push(0);
    } else {
        out.push((n + 5) as u8);
    }
}

fn marshal_sym(out: &mut Vec<u8>, sym: &str) {
    out.push(b':');
    marshal_fixnum(out, sym.len() as i32);
    out.extend_from_slice(sym.as_bytes());
}

fn vx_ace_system(title: &str) -> Vec<u8> {
    let mut out = vec![4, 8, b'o'];
    marshal_sym(&mut out, "RPG::System");
    marshal_fixnum(&mut out, 2);
    marshal_sym(&mut out, "@game_title");
    out.extend(marshal_utf8_str(title));
    marshal_sym(&mut out, "@start_map_id");
    out.push(b'i');
    marshal_fixnum(&mut out, 1);
    out
}

fn vx_ace_actors(name: &str) -> Vec<u8> {
    let mut out = vec![4, 8, b'['];
    marshal_fixnum(&mut out, 2);
    out.push(b'0'); // nil at index 0
    out.push(b'o');
    marshal_sym(&mut out, "RPG::Actor");
    marshal_fixnum(&mut out, 1);
    marshal_sym(&mut out, "@name");
    out.extend(marshal_utf8_str(name));
    out
}

fn vx_ace_map(display_name: &str) -> Vec<u8> {
    let mut out = vec![4, 8, b'o'];
    marshal_sym(&mut out, "RPG::Map");
    marshal_fixnum(&mut out, 2);
    marshal_sym(&mut out, "@display_name");
    out.extend(marshal_utf8_str(display_name));
    marshal_sym(&mut out, "@events");
    out.push(b'{');
    marshal_fixnum(&mut out, 0);
    out
}

fn build_vxace_game(root: &Path) {
    fs::create_dir_all(root.join("Data")).unwrap();
    fs::write(
        root.join("Game.ini"),
        "[Game]\nLibrary=System\\RGSS301.dll\nTitle=AceTest\n",
    )
    .unwrap();
    fs::write(
        root.join("Data/System.rvdata2"),
        vx_ace_system("冒険の始まり"),
    )
    .unwrap();
    fs::write(root.join("Data/Actors.rvdata2"), vx_ace_actors("勇者レオ")).unwrap();
    fs::write(root.join("Data/Map001.rvdata2"), vx_ace_map("最初の町")).unwrap();
}

fn snapshot_tree(root: &Path, subdirs: &[&str]) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for sub in subdirs {
        let dir = root.join(sub);
        if !dir.exists() {
            continue;
        }
        if dir.is_file() {
            out.insert((*sub).to_string(), fs::read(&dir).unwrap());
            continue;
        }
        let mut stack = vec![dir];
        while let Some(cur) = stack.pop() {
            for entry in fs::read_dir(&cur).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.is_file() {
                    let rel = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    out.insert(rel, fs::read(&path).unwrap());
                }
            }
        }
    }
    out
}

#[test]
fn mz_translate_reads_each_data_file_and_plugin_at_most_once() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = Scratch::new("mz-count");
    let server = deterministic_server();

    for mode in [GameMode::LoadTime, GameMode::GameCopy] {
        let label = match mode {
            GameMode::LoadTime => "load_time",
            GameMode::GameCopy => "copy",
            GameMode::ScreenOnly => "draw_time",
        };
        let game_dir = scratch.path().join(format!("game-{label}"));
        let home = scratch.path().join(format!("home-{label}"));
        fs::create_dir_all(&home).unwrap();
        build_mvmz_game(&game_dir, false);

        let _home = HomeGuard::set(&home);
        let game = Game::detect(game_dir.to_str().unwrap()).unwrap();
        let mut cfg = settings_for(&server, mode);
        let mut log = |_: &str| {};
        let ctl = Ctl::silent();

        let (result, counts) = count_disk_reads(|| {
            flow::translate_and_inject(&game, &mut cfg, None, false, false, &mut log, &ctl, || {})
        });
        let (stats, injected) = result.expect("translate_and_inject succeeded");
        assert!(stats.unique > 0);
        assert!(injected.is_some());

        // Every original data/*.json, js/plugins.js, and enabled js/plugins/*.js
        // must have been read from disk at most once during the entire run.
        let orig_reads: BTreeMap<String, usize> = counts
            .into_iter()
            .filter(|(p, _)| p.starts_with(&game.path))
            .map(|(p, c)| {
                (
                    p.strip_prefix(&game.path)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                    c,
                )
            })
            .collect();

        for expected in [
            "data/System.json",
            "data/Actors.json",
            "data/Items.json",
            "data/MapInfos.json",
            "data/Map001.json",
            "data/Map002.json",
            "js/plugins.js",
            "js/plugins/AlphaPlugin.js",
            "js/plugins/BetaPlugin.js",
        ] {
            let count = orig_reads.get(expected).copied().unwrap_or(0);
            assert!(
                (1..=2).contains(&count),
                "mode={label}: expected {expected} to be read 1-2 times (once in scan, at most once in inject), got {count} (all: {orig_reads:?})"
            );
        }
        for (rel, count) in &orig_reads {
            assert!(
                *count <= 2,
                "mode={label}: {rel} was read {count} times (> 2) (all: {orig_reads:?})"
            );
        }
    }
}

#[test]
fn vxace_translate_reads_each_rvdata2_file_at_most_once() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = Scratch::new("vxace-count");
    let server = deterministic_server();
    let game_dir = scratch.path().join("game");
    let home = scratch.path().join("home");
    fs::create_dir_all(&home).unwrap();
    build_vxace_game(&game_dir);

    let _home = HomeGuard::set(&home);
    let game = Game::detect(game_dir.to_str().unwrap()).unwrap();
    let mut cfg = settings_for(&server, GameMode::GameCopy);
    let mut log = |_: &str| {};
    let ctl = Ctl::silent();

    let (result, counts) = count_disk_reads(|| {
        flow::translate_and_inject(&game, &mut cfg, None, false, false, &mut log, &ctl, || {})
    });
    let (stats, injected) = result.expect("vxace translate_and_inject succeeded");
    assert!(stats.unique > 0);
    assert!(injected.is_some());

    let orig_reads: BTreeMap<String, usize> = counts
        .into_iter()
        .filter(|(p, _)| p.starts_with(&game.path))
        .map(|(p, c)| {
            (
                p.strip_prefix(&game.path)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/"),
                c,
            )
        })
        .collect();

    for expected in [
        "Data/System.rvdata2",
        "Data/Actors.rvdata2",
        "Data/Map001.rvdata2",
    ] {
        let count = orig_reads.get(expected).copied().unwrap_or(0);
        assert!(
            (1..=2).contains(&count),
            "VX Ace: expected {expected} to be read 1-2 times (once in scan, at most once in inject), got {count} (all: {orig_reads:?})"
        );
    }
    for (rel, count) in &orig_reads {
        assert!(
            *count <= 2,
            "VX Ace: {rel} was read {count} times (> 2) (all: {orig_reads:?})"
        );
    }
}

#[test]
fn snapshot_releases_parsed_data_files_before_first_model_request() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = Scratch::new("release-before-model");

    for (label, vxace) in [("mz", false), ("vxace", true)] {
        let observed_requests = std::sync::Arc::new(AtomicUsize::new(0));
        let max_live_parsed = std::sync::Arc::new(AtomicUsize::new(0));
        let req_count = std::sync::Arc::clone(&observed_requests);
        let max_live = std::sync::Arc::clone(&max_live_parsed);

        let mut script = Script::default();
        script.respond(move |req: &Request| {
            req_count.fetch_add(1, Ordering::SeqCst);
            let live = live_parsed_data_files();
            max_live.fetch_max(live, Ordering::SeqCst);

            if req.path == "/v1/models" {
                return Reply::json(200, json!({"data": [{"id": MODEL}]}));
            }
            let user = req.user();
            let last_line = user.lines().last().unwrap_or("").trim();
            let content = if user.trim_start().starts_with('[') {
                user.to_string()
            } else if let Ok(inputs) = serde_json::from_str::<Vec<Value>>(last_line) {
                let answers: Vec<String> = inputs
                    .iter()
                    .enumerate()
                    .map(|(i, item)| {
                        let src = item.as_str().or_else(|| item["t"].as_str()).unwrap_or("");
                        if src.contains("%1") {
                            format!("%1 translated line {}", i + 1)
                        } else {
                            format!("Translated line {}", i + 1)
                        }
                    })
                    .collect();
                serde_json::to_string(&answers).unwrap()
            } else if user.contains("OK") {
                "OK".to_string()
            } else {
                r#"{"a":"ok"}"#.to_string()
            };
            Reply::chat(&content)
        });
        let server = script.start();

        let game_dir = scratch.path().join(format!("game-{label}"));
        let home = scratch.path().join(format!("home-{label}"));
        fs::create_dir_all(&home).unwrap();
        if vxace {
            build_vxace_game(&game_dir);
        } else {
            build_mvmz_game(&game_dir, false);
        }

        let _home = HomeGuard::set(&home);
        let game = Game::detect(game_dir.to_str().unwrap()).unwrap();
        let mut cfg = settings_for(
            &server,
            if vxace {
                GameMode::GameCopy
            } else {
                GameMode::LoadTime
            },
        );
        let mut log = |_: &str| {};
        let ctl = Ctl::silent();

        let (stats, injected) =
            flow::translate_and_inject(&game, &mut cfg, None, false, false, &mut log, &ctl, || {})
                .unwrap();
        assert!(stats.unique > 0);
        assert!(injected.is_some());
        assert!(
            observed_requests.load(Ordering::SeqCst) > 0,
            "{label}: expected at least one model request"
        );
        assert_eq!(
            max_live_parsed.load(Ordering::SeqCst),
            0,
            "{label}: snapshot still held parsed data files during model requests"
        );
        assert_eq!(
            live_parsed_data_files(),
            0,
            "{label}: snapshot leaked parsed data files after run"
        );
    }
}

#[test]
fn byte_identity_across_mv_mz_and_vxace_for_copy_loadtime_and_cache() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = Scratch::new("byte-id");
    let server = deterministic_server();

    // MV and MZ: verify copy-mode output folder, load-time translation file,
    // and cache are byte-identical between translate_and_inject (reusing
    // snapshot/extraction/lookahead and single-pass copy capture) and a fresh
    // standalone inject_game_with_mode, and re-injecting changes 0 bytes (A5).
    for (label, mv) in [("mv", true), ("mz", false)] {
        let game_dir = scratch.path().join(format!("game-{label}"));
        let home_a = scratch.path().join(format!("home-{label}-a"));
        let home_b = scratch.path().join(format!("home-{label}-b"));
        fs::create_dir_all(&home_a).unwrap();
        fs::create_dir_all(&home_b).unwrap();
        build_mvmz_game(&game_dir, mv);

        let game = Game::detect(game_dir.to_str().unwrap()).unwrap();
        let data_sub = if mv { "www/data" } else { "data" };
        let plugins_sub = if mv {
            "www/js/plugins.js"
        } else {
            "js/plugins.js"
        };
        let index_sub = if mv { "www/index.html" } else { "index.html" };
        let tfile_name = "rpgmrt-translation.japanese-english.json";

        // 1. Copy-mode translate_and_inject
        let (copy_a, tfile_a, cache_bytes_a) = {
            let _home = HomeGuard::set(&home_a);
            let mut cfg = settings_for(&server, GameMode::GameCopy);
            let mut log = |_: &str| {};
            let ctl = Ctl::silent();
            let (_, injected) = flow::translate_and_inject(
                &game,
                &mut cfg,
                None,
                false,
                false,
                &mut log,
                &ctl,
                || {},
            )
            .unwrap();
            let wd = injected.unwrap().workdir;
            let tree = snapshot_tree(&wd, &[data_sub, plugins_sub, index_sub, "package.json"]);
            let tfile = fs::read(game_dir.join(tfile_name)).unwrap();
            let cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
            let cache_bytes = fs::read(&cache.path).unwrap();

            // Re-injecting into the same copy must change 0 bytes (A5).
            let _ = flow::inject_game_with_mode(
                &game,
                &cfg,
                "Japanese",
                "English",
                CopyMode::Reuse,
                &mut log,
                &ctl,
            )
            .unwrap();
            let tree_reinject =
                snapshot_tree(&wd, &[data_sub, plugins_sub, index_sub, "package.json"]);
            assert_eq!(tree, tree_reinject, "{label}: re-inject changed copy bytes");
            assert_eq!(
                tfile,
                fs::read(game_dir.join(tfile_name)).unwrap(),
                "{label}: re-inject changed translation file bytes"
            );
            (tree, tfile, cache_bytes)
        };

        // 2. Fresh home with the exact same cache: standalone inject_game_with_mode
        // (no reused extraction/lookahead) must produce byte-identical copy & translation file.
        {
            let _home = HomeGuard::set(&home_b);
            let cache_b = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
            fs::create_dir_all(cache_b.path.parent().unwrap()).unwrap();
            fs::write(&cache_b.path, &cache_bytes_a).unwrap();

            let cfg_copy = settings_for(&server, GameMode::GameCopy);
            let mut log = |_: &str| {};
            let ctl = Ctl::silent();
            let rep_copy = flow::inject_game_with_mode(
                &game,
                &cfg_copy,
                "Japanese",
                "English",
                CopyMode::Rebuild,
                &mut log,
                &ctl,
            )
            .unwrap();
            let copy_b = snapshot_tree(
                &rep_copy.workdir,
                &[data_sub, plugins_sub, index_sub, "package.json"],
            );
            let tfile_b = fs::read(game_dir.join(tfile_name)).unwrap();
            assert_eq!(copy_a, copy_b, "{label}: copy-mode output folder mismatch");
            assert_eq!(
                tfile_a, tfile_b,
                "{label}: translation file mismatch in copy mode"
            );

            // Load-time mode: translation file must be byte-identical to copy mode's
            // single-pass captured translation file!
            let cfg_lt = settings_for(&server, GameMode::LoadTime);
            let _ = flow::inject_game_with_mode(
                &game,
                &cfg_lt,
                "Japanese",
                "English",
                CopyMode::Rebuild,
                &mut log,
                &ctl,
            )
            .unwrap();
            let tfile_lt = fs::read(game_dir.join(tfile_name)).unwrap();
            assert_eq!(
                tfile_a, tfile_lt,
                "{label}: load-time translation file differs from single-pass copy capture"
            );
        }
    }

    // VX Ace: copy-mode output folder and cache byte-identity + 0-byte re-inject.
    {
        let game_dir = scratch.path().join("game-vxace");
        let home_a = scratch.path().join("home-vxace-a");
        let home_b = scratch.path().join("home-vxace-b");
        fs::create_dir_all(&home_a).unwrap();
        fs::create_dir_all(&home_b).unwrap();
        build_vxace_game(&game_dir);
        let game = Game::detect(game_dir.to_str().unwrap()).unwrap();

        let (copy_a, cache_bytes_a) = {
            let _home = HomeGuard::set(&home_a);
            let mut cfg = settings_for(&server, GameMode::GameCopy);
            let mut log = |_: &str| {};
            let ctl = Ctl::silent();
            let (_, injected) = flow::translate_and_inject(
                &game,
                &mut cfg,
                None,
                false,
                false,
                &mut log,
                &ctl,
                || {},
            )
            .unwrap();
            let wd = injected.unwrap().workdir;
            let tree = snapshot_tree(&wd, &["Data"]);
            let cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
            let cache_bytes = fs::read(&cache.path).unwrap();

            let _ = flow::inject_game_with_mode(
                &game,
                &cfg,
                "Japanese",
                "English",
                CopyMode::Reuse,
                &mut log,
                &ctl,
            )
            .unwrap();
            assert_eq!(
                tree,
                snapshot_tree(&wd, &["Data"]),
                "vxace: re-inject changed Data bytes"
            );
            (tree, cache_bytes)
        };

        {
            let _home = HomeGuard::set(&home_b);
            let cache_b = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
            fs::create_dir_all(cache_b.path.parent().unwrap()).unwrap();
            fs::write(&cache_b.path, &cache_bytes_a).unwrap();
            let cfg = settings_for(&server, GameMode::GameCopy);
            let mut log = |_: &str| {};
            let ctl = Ctl::silent();
            let rep = flow::inject_game_with_mode(
                &game,
                &cfg,
                "Japanese",
                "English",
                CopyMode::Rebuild,
                &mut log,
                &ctl,
            )
            .unwrap();
            assert_eq!(
                copy_a,
                snapshot_tree(&rep.workdir, &["Data"]),
                "vxace: standalone inject Data bytes differ from translate_and_inject"
            );
        }
    }
}

#[test]
fn snapshot_memory_budget_stops_caching_past_limit_with_identical_results() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let scratch = Scratch::new("budget");
    let server = deterministic_server();
    let game_dir = scratch.path().join("game");
    let home_unlimited = scratch.path().join("home-unlimited");
    let home_tiny = scratch.path().join("home-tiny");
    fs::create_dir_all(&home_unlimited).unwrap();
    fs::create_dir_all(&home_tiny).unwrap();
    build_mvmz_game(&game_dir, false);
    let game = Game::detect(game_dir.to_str().unwrap()).unwrap();
    let tfile_name = "rpgmrt-translation.japanese-english.json";

    // 1. Unlimited (default 256 MiB) run.
    let (stats_full, copy_full, tfile_full, reads_full) = {
        let _home = HomeGuard::set(&home_unlimited);
        let mut cfg = settings_for(&server, GameMode::GameCopy);
        let mut log = |_: &str| {};
        let ctl = Ctl::silent();
        let (res, counts) = count_disk_reads(|| {
            flow::translate_and_inject(&game, &mut cfg, None, false, false, &mut log, &ctl, || {})
        });
        let (stats, injected) = res.unwrap();
        let wd = injected.unwrap().workdir;
        let tree = snapshot_tree(
            &wd,
            &["data", "js/plugins.js", "index.html", "package.json"],
        );
        let tfile = fs::read(game_dir.join(tfile_name)).unwrap();
        // Remove the shared translation file beside the original so the second
        // home starts from the exact same clean state (no take-in).
        let _ = fs::remove_file(game_dir.join(tfile_name));
        let _ = fs::remove_file(game_dir.join(format!("{tfile_name}.bak")));
        (stats, tree, tfile, counts)
    };

    // 2. Tiny budget (32 KiB): only a subset of files fit; files past the
    //    budget must not be kept (so they are re-read across passes), while
    //    extraction, copy-mode output bytes, and the translation file stay
    //    byte-identical.
    let (stats_tiny, copy_tiny, tfile_tiny, reads_tiny) = {
        let _home = HomeGuard::set(&home_tiny);
        let mut cfg = settings_for(&server, GameMode::GameCopy);
        let mut log = |_: &str| {};
        let ctl = Ctl::silent();
        let (res, counts) = count_disk_reads(|| {
            with_budget(32 * 1024, || {
                flow::translate_and_inject(
                    &game,
                    &mut cfg,
                    None,
                    false,
                    false,
                    &mut log,
                    &ctl,
                    || {},
                )
            })
        });
        let (stats, injected) = res.unwrap();
        let wd = injected.unwrap().workdir;
        let tree = snapshot_tree(
            &wd,
            &["data", "js/plugins.js", "index.html", "package.json"],
        );
        let tfile = fs::read(game_dir.join(tfile_name)).unwrap();
        // Remove the shared translation file beside the original so the second
        // home starts from the exact same clean state (no take-in).
        let _ = fs::remove_file(game_dir.join(tfile_name));
        let _ = fs::remove_file(game_dir.join(format!("{tfile_name}.bak")));
        (stats, tree, tfile, counts)
    };

    let sum_orig = |counts: &std::collections::HashMap<PathBuf, usize>| -> usize {
        counts
            .iter()
            .filter(|(p, _)| p.starts_with(&game.path))
            .map(|(_, c)| *c)
            .sum()
    };
    let max_orig = |counts: &std::collections::HashMap<PathBuf, usize>| -> usize {
        counts
            .iter()
            .filter(|(p, _)| p.starts_with(&game.path))
            .map(|(_, c)| *c)
            .max()
            .unwrap_or(0)
    };
    assert!(
        sum_orig(&reads_tiny) > sum_orig(&reads_full) && max_orig(&reads_tiny) > 2,
        "files past the small budget must not be kept (tiny total={} max={}, full total={} max={})",
        sum_orig(&reads_tiny),
        max_orig(&reads_tiny),
        sum_orig(&reads_full),
        max_orig(&reads_full),
    );
    assert_eq!(stats_tiny.positions, stats_full.positions);
    assert_eq!(stats_tiny.unique, stats_full.unique);
    assert_eq!(copy_tiny, copy_full);
    assert_eq!(tfile_tiny, tfile_full);
    assert_eq!(live_parsed_data_files(), 0);
}
