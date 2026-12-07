//! End-to-end translation pipeline, cache, parallelism, and MV formatting tests.

use super::*;

#[test]
fn refill_preserves_requests_and_translations_while_a_peer_is_slow() {
    let sources = [
        "地下室の扉を開けてください。",
        "窓から外を見てください。",
        "古い鍵を机に置いてください。",
        "川に沿って歩いてください。",
        "青い箱を持ってきてください。",
        "山の上で待ってください。",
        "明かりを消してください。",
        "石の下を探してください。",
        "広場へ向かってください。",
        "次の駅で降りてください。",
    ];
    let delay = Duration::from_millis(450);
    let run = |width, binary: &std::ffi::OsStr| {
        let mut script = standard_script();
        let slow_request = std::sync::Arc::new(std::sync::OnceLock::new());
        let request_start = slow_request.clone();
        script.respond(move |req| {
            let inputs = batch_inputs(req);
            assert_eq!(inputs.len(), 1);
            let index = sources
                .iter()
                .position(|&source| source == inputs[0])
                .unwrap();
            let answer =
                Reply::chat(&json!([format!("Follow instruction number {index}.")]).to_string());
            if index == 3 {
                request_start.set(req.at).unwrap();
                answer.delay(delay)
            } else {
                answer
            }
        });
        let server = script.start();
        let fixture = Fixture::new(&server, "Japanese", false);
        let cfg_path = fixture.home.join("config.json");
        let mut cfg: Value = serde_json::from_slice(&fs::read(&cfg_path).unwrap()).unwrap();
        cfg["parallel_requests"] = json!(width);
        cfg["batch_strings"] = json!(1);
        fs::write(cfg_path, cfg.to_string()).unwrap();
        let game = fixture.game("RefillFixture", &sources);
        let (ok, output) = fixture.translate_command(&game, &mut Command::new(binary));
        assert!(ok, "{output}");
        let text = fixture.working_text(&game);
        let requests = server.finish();
        let posts: Vec<_> = requests.iter().filter(|req| req.method == "POST").collect();
        let slow = *slow_request.get().expect("slow request reached the server");
        let overlapped = posts
            .iter()
            .filter(|req| req.at > slow && req.at < slow + delay)
            .count();
        let mut bodies: Vec<_> = posts.iter().map(|req| req.raw.clone()).collect();
        bodies.sort();
        (text, bodies, overlapped)
    };
    let candidate = std::ffi::OsStr::new(env!("CARGO_BIN_EXE_rpgt"));
    let (text, bodies, overlapped) = run(2, candidate);
    assert!(overlapped >= 2, "refill only dispatched {overlapped} peers");
    let (serial_text, serial_bodies, serial_overlap) = run(1, candidate);
    assert_eq!(serial_overlap, 0);
    assert_eq!(text, serial_text);
    assert_eq!(bodies, serial_bodies);
    if let Some(binary) = std::env::var_os("RPGMRT_DISPATCH_BASELINE_BIN") {
        let (baseline_text, baseline_bodies, baseline_overlap) = run(2, &binary);
        assert!(baseline_overlap <= 1);
        assert_eq!(text, baseline_text);
        assert_eq!(bodies, baseline_bodies);
    }
}

#[test]
fn unreachable_endpoint_without_a_model_reports_preflight_failure() {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let fixture = Fixture::with_endpoint(&endpoint, "", "Japanese", false);
    let game = fixture.game("UnreachableEndpoint", &[SOURCE]);
    let (ok, out) = fixture.translate(&game);
    let reason = format!("endpoint unreachable: {endpoint}");
    assert!(!ok, "{out}");
    assert!(
        out.contains(&format!(
            "Preflight failed - not starting translation: {reason}"
        )),
        "{out}"
    );
    assert!(
        !out.contains("LLM: model=") && !out.contains("thinking:"),
        "{out}"
    );
    assert!(
        fixture.events("pipeline_events.jsonl").iter().any(|event| {
            event["event"] == "preflight" && event["success"] == false && event["error"] == reason
        }),
        "{out}"
    );
}

#[test]
fn cli_translate_injects_and_resumes_from_cache() {
    let mut script = standard_script();
    script.chat(Reply::chat(&json!([TARGET]).to_string()));
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("Cellar", &[SOURCE]);
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("Working copy:"), "{out}");
    assert_eq!(fixture.working_text(&game), [TARGET]);
    assert_eq!(map_text(&game), [SOURCE]);
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("1 cached, 0 pending"), "{out}");
    assert_eq!(fixture.working_text(&game), [TARGET]);
    server.finish();
}

#[test]
fn cache_lookups_write_no_per_lookup_telemetry_lines() {
    let mut script = standard_script();
    script.chat(Reply::chat(&json!([TARGET]).to_string()));
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("CacheTelemetry", &[SOURCE]);
    let (ok, out) = fixture.translate(&game);
    assert!(ok, "{out}");
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("1 cached, 0 pending"), "{out}");
    assert!(
        out.contains("hits / 0 misses") && !out.contains("cache 0 hits"),
        "expected in-process cache hit metrics in summary: {out}"
    );
    let cache_events = fixture.events("cache_events.jsonl");
    assert!(
        cache_events.iter().any(|e| e["action"] == "load")
            && cache_events.iter().any(|e| e["action"] == "flush"),
        "expected load/flush lifecycle events: {cache_events:?}"
    );
    assert!(
        !cache_events
            .iter()
            .any(|e| e["action"] == "hit" || e["action"] == "miss"),
        "per-lookup hit/miss events should not be written: {cache_events:?}"
    );
    server.finish();
}

#[test]
fn structural_garbage_retries_and_replaces_an_old_cached_answer() {
    const STALE: &str = "Open the cellar.]  #1";
    const BATCH: &str = "The cellar is locked.]\u{200b}";
    const SOLO: &str = "Turn the key.]]} else: {";
    let mut script = standard_script();
    script.expect("POST", CHAT, |request| {
        assert_eq!(batch_inputs(request), [SOURCE]);
        Reply::chat(&json!([BATCH]).to_string())
    });
    script.chat(Reply::chat(SOLO));
    script.chat(Reply::chat(TARGET));
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("StructuralGarbage", &[SOURCE]);

    let mut cache = rpgt::cache::TranslationCache::at(
        fixture.home.join("cache/japanese_english.json"),
        "Japanese",
        "English",
    )
    .unwrap();
    cache.put(SOURCE, STALE);
    cache.flush().unwrap();

    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("0 cached, 1 pending"), "{out}");
    assert_eq!(fixture.working_text(&game), [TARGET]);
    let activity = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(["activity", "--show", "last"])
        .env("RPGMRT_HOME", &fixture.home)
        .output()
        .unwrap();
    assert!(activity.status.success());
    let log = String::from_utf8(activity.stdout).unwrap();
    assert!(log.contains("structural garbage"), "{log}");

    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("1 cached, 0 pending"), "{out}");
    server.finish();
}

#[test]
fn mv_restores_letter_escape_boundaries_for_the_active_parser() {
    const BOLD: &str = r"\FB扉を開けてください。";
    const ALIGN: &str = "中央から出てください。</CENTER>次へ進んでください。";
    const UNKNOWN: &str = r"\MYSTERY鍵を探してください。";
    const COLOR: &str = r"\C[3]階段を降りてください。";
    const INPUTS: [&str; 4] = [BOLD, ALIGN, UNKNOWN, COLOR];
    const ANSWERS: [&str; 4] = [
        r"\FBOpen the door.",
        "Leave the center.</CENTER> Continue onward.",
        r"\MYSTERY Find the key.",
        r"\C[3]Go downstairs.",
    ];
    // These are the conversion rules used by the two plugins. The runtime
    // probe below passes their output through MV's greedy escape-code read.
    const YEP: &str = r#"function messageCore(text) {
        return text.replace(/\x1bFB/gi, '\x1bMSGCORE[1]');
    }"#;
    const RS: &str = r#"function messageAlign(text) {
        return text.replace(/<\/LEFT>|<\/CENTER>|<\/RIGHT>/gi, function () {
            return '\x1bAEND';
        });
    }"#;

    let mut script = standard_script();
    script.expect("POST", CHAT, |request| {
        let inputs = batch_inputs(request);
        let answers: Vec<_> = inputs
            .iter()
            .map(|input| match input.as_str() {
                "§1§扉を開けてください。" => "§1§Open the door.",
                "中央から出てください。§1§次へ進んでください。" => {
                    "Leave the center.§1§Continue onward."
                }
                "§1§鍵を探してください。" => "§1§Find the key.",
                "§1§階段を降りてください。" => "§1§Go downstairs.",
                other => panic!("unexpected translation input {other}"),
            })
            .collect();
        Reply::chat(&json!(answers).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("EscapeBoundaries", &INPUTS);
    fs::remove_file(game.join("js/rmmz_core.js")).unwrap();
    fs::write(game.join("js/rpg_core.js"), "// MV core stub").unwrap();
    fs::create_dir(game.join("js/plugins")).unwrap();
    fs::write(game.join("js/plugins/YEP_MessageCore.js"), YEP).unwrap();
    fs::write(game.join("js/plugins/RS_MessageAlign.js"), RS).unwrap();
    fs::write(
        game.join("js/plugins.js"),
        r#"var $plugins = [
            {"name":"YEP_MessageCore","status":true,"parameters":{}},
            {"name":"RS_MessageAlign","status":true,"parameters":{}},
            {"name":"UnverifiedPlugin","status":true,"parameters":{}}
        ];"#,
    )
    .unwrap();
    let list: Vec<_> = std::iter::once(json!({"code":101,"parameters":["",0,0,2]}))
        .chain(INPUTS.map(|s| json!({"code":401,"parameters":[s]})))
        .collect();
    fs::write(
        game.join("data/Map001.json"),
        json!({"events":[null,{"pages":[{"list":list}]}]}).to_string(),
    )
    .unwrap();

    let (ok, output) = fixture.translate(&game);
    assert!(ok, "{output}");
    let working = fixture.working_text(&game);
    assert_eq!(working[1..], ANSWERS, "{output}");
    let cache = rpgt::cache::TranslationCache::at(
        fixture.home.join("cache/japanese_english.json"),
        "Japanese",
        "English",
    )
    .unwrap();
    for (source, spaces) in INPUTS.into_iter().zip([0, 1, 1, 0]) {
        let (_, meta) = cache.get_with_meta(source).unwrap();
        assert_eq!(
            meta.get("escape_spaces")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            spaces,
            "{source}"
        );
    }
    let (ok, output) = fixture.translate(&game);
    assert!(ok && output.contains("4 cached, 0 pending"), "{output}");
    assert_eq!(fixture.working_text(&game)[1..], ANSWERS);
    server.finish();

    let render = format!(
        r#"{YEP}
        {RS}
        const input = JSON.parse(process.argv[1]);
        const result = input.map(line => {{
            const codes = [];
            const visible = messageAlign(messageCore(line.replace(/\\/g, '\x1b')))
                .replace(/\x1b([A-Z]+)(?:\[(\d+)\])?/gi, (_, code, argument) => {{
                    codes.push([code, argument || null]);
                    return '';
                }});
            return [visible, codes];
        }});
        process.stdout.write(JSON.stringify(result));"#
    );
    let output = Command::new("node")
        .args(["-e", &render, &json!(working[1..]).to_string()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout).unwrap(),
        json!([
            ["Open the door.", [["MSGCORE", "1"]]],
            ["Leave the center. Continue onward.", [["AEND", null]]],
            [" Find the key.", [["MYSTERY", null]]],
            ["Go downstairs.", [["C", "3"]]]
        ])
    );
}

#[test]
fn mv_name_boxes_reuse_actor_translation_without_reasking_cached_dialogue() {
    const SPOKEN: &str = r"\nr<\OC[3]\C[0]ミラ>扉を開けてください。";
    const LEGACY: &str = r"\nr<\OC[3]\C[0]ミラ>Please open the door.";
    const KEPT: &str = r"\N2<エミ>";
    const NEW_LABEL: &str = r"\Nc<案内人>";

    let mut script = standard_script();
    script.expect("POST", CHAT, |request| {
        assert_eq!(batch_inputs(request), ["ミラ"]);
        Reply::chat(r#"["Mira"]"#)
    });
    script.expect("POST", CHAT, |request| {
        assert_eq!(batch_inputs(request), ["案内人"]);
        Reply::chat(r#"["Guide"]"#)
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("NameBoxes", &[]);
    fs::remove_file(game.join("js/rmmz_core.js")).unwrap();
    fs::write(game.join("js/rpg_core.js"), "// MV core stub").unwrap();
    fs::write(
        game.join("data/Actors.json"),
        json!([null, {"name":"ミラ"}]).to_string(),
    )
    .unwrap();
    let plugins = game.join("js/plugins.js");
    let set_plugin = |enabled| {
        fs::write(
            &plugins,
            format!(
                "var $plugins = {};\n",
                json!([
                    {"name":"YEP_MessageCore","status":enabled,"parameters":{}}
                ])
            ),
        )
        .unwrap()
    };
    fs::write(
        game.join("data/Map001.json"),
        json!({"events":[null,{"pages":[{"list":[
            {"code":101,"parameters":["",0,0,2]}, {"code":401,"parameters":[SPOKEN]},
            {"code":101,"parameters":["",0,0,2]}, {"code":401,"parameters":[KEPT]},
            {"code":101,"parameters":["",0,0,2]}, {"code":401,"parameters":[NEW_LABEL]}
        ]}]}]})
        .to_string(),
    )
    .unwrap();
    let cache_path = fixture.home.join("cache/japanese_english.json");
    let mut cache = rpgt::cache::TranslationCache::at(cache_path, "Japanese", "English").unwrap();
    cache.put(SPOKEN, LEGACY);
    cache.put_with_meta(
        "エミ",
        "エミ",
        json!({"kept":true}).as_object().unwrap().clone(),
    );
    cache.flush().unwrap();
    let inject = || {
        let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .arg("inject")
            .arg(&game)
            .env("RPGMRT_HOME", &fixture.home)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    set_plugin(true);
    inject();
    assert_eq!(fixture.working_text(&game)[1], LEGACY);
    let (ok, output) = fixture.translate(&game);
    assert!(ok, "{output}");
    let result = fixture.working_text(&game);
    assert_eq!(result[1], r"\nr<\OC[3]\C[0]Mira>Please open the door.");
    assert_eq!(result[3], KEPT);
    assert_eq!(result[5], r"\Nc<Guide>");
    let actors: Value = serde_json::from_slice(
        &fs::read(
            fixture
                .home
                .join("games/NameBoxes.english/data/Actors.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(actors[1]["name"], "Mira");
    assert_eq!(map_text(&game)[1], SPOKEN);

    // Inject can reuse the same standalone name cache even if a previous
    // installation never wrote labels into the working data.
    set_plugin(false);
    inject();
    assert_eq!(fixture.working_text(&game)[1], LEGACY);
    set_plugin(true);
    inject();
    assert_eq!(fixture.working_text(&game), result);
    server.finish();
}

#[test]
fn endpoint_parallelism_publishes_out_of_order_replies_and_backs_off_on_429() {
    use rpgt::activity::{ActivityKind, AiEvent, AppEvent, Store, Warnings};
    use std::collections::BTreeSet;

    let mut script = standard_script();
    let sources: Vec<_> = (1..=9)
        .map(|i| format!("地下室の扉を開けてください。 {i}"))
        .collect();
    let targets: Vec<_> = (1..=9)
        .map(|i| format!("Please open cellar door number {i}."))
        .collect();
    let answer = |req: &Request| {
        let source = batch_inputs(req).pop().unwrap();
        let number = source
            .split_whitespace()
            .last()
            .unwrap()
            .parse::<usize>()
            .unwrap();
        Reply::chat(&json!([format!("Please open cellar door number {number}.")]).to_string())
    };
    let delay = Duration::from_millis(250);
    for _ in 0..3 {
        script.expect("POST", CHAT, move |req| answer(req).delay(delay));
    }
    // The rate-limit response arrives while its peer is still generating.
    // The peer publishes before the retry, and new rows wait for backoff.
    script.chat(
        Reply::raw(429, "rate limited")
            .retry_after(1)
            .delay(Duration::from_millis(100)),
    );
    script.expect("POST", CHAT, move |req| {
        answer(req).delay(Duration::from_millis(200))
    });
    script.expect("POST", CHAT, answer);
    for _ in 0..4 {
        script.expect("POST", CHAT, move |req| answer(req).delay(delay));
    }
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let config = fixture.home.join("config.json");
    let mut settings: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    settings["batch_strings"] = json!(1);
    settings["parallel_requests"] = json!(2);
    fs::write(config, settings.to_string()).unwrap();
    let game = fixture.game(
        "Parallel",
        &sources.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let (ok, output) = fixture.translate(&game);
    assert!(ok && output.contains("peak 2 at a time"), "{output}");
    assert_eq!(fixture.working_text(&game), targets);
    assert_eq!(map_text(&game), sources);
    let requests = server.finish();
    let chat: Vec<_> = requests.iter().filter(|req| req.path == CHAT).collect();
    let translation = &chat[chat.len() - 10..];
    assert!(translation[4].at - translation[3].at < Duration::from_millis(100));
    assert!(translation[5].at - translation[3].at >= Duration::from_secs(1));
    assert_eq!(batch_inputs(translation[3]), batch_inputs(translation[5]));
    assert!(translation[7].at - translation[6].at >= delay);

    let canonical_game = game.canonicalize().unwrap();
    let store = Store::new(&fixture.home);
    let mut warnings = Warnings::default();
    let session = store.list(&mut warnings).unwrap().pop().unwrap();
    let mut request_ids = BTreeSet::new();
    let mut response_ids = BTreeSet::new();
    let mut saw_summary = false;
    store
        .read_events(&session.id, &mut warnings, |event| {
            match event.kind {
                ActivityKind::Ai(AiEvent::Request { id, .. }) => {
                    assert!(request_ids.insert(id));
                    assert_eq!(event.game.unwrap().path, canonical_game);
                }
                ActivityKind::Ai(AiEvent::Response { id, .. }) => {
                    assert!(response_ids.insert(id));
                    assert_eq!(event.game.unwrap().path, canonical_game);
                }
                ActivityKind::App(AppEvent::TranslationDone(summary)) => {
                    assert_eq!(summary.parallelism, 2);
                    assert_eq!(summary.http_retries, 1);
                    saw_summary = true;
                }
                _ => {}
            }
            Ok(())
        })
        .unwrap();
    assert!(saw_summary && request_ids.len() >= translation.len());
    assert_eq!(request_ids, response_ids);
}
