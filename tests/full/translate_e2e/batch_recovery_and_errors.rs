//! Batch splitting, cap recovery, error handling, and telemetry tests.

use super::*;

#[test]
fn demotes_rejected_knob_and_retries_rate_limit_and_server_error() {
    let mut script = standard_script();
    script.expect("POST", CHAT, |req| {
        assert!(req.body.get("response_format").is_some());
        assert!(req.body.get("max_tokens").is_none());
        Reply::raw(400, "response_format no longer supported")
    });
    script.expect("POST", CHAT, |req| {
        assert!(req.body.get("response_format").is_none());
        Reply::raw(429, "rate limited").retry_after(1)
    });
    script.chat(Reply::raw(503, "server busy").retry_after(0));
    script.chat(Reply::chat(&json!([TARGET]).to_string()).delay(Duration::from_millis(10)));
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("Retry", &[SOURCE]);
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("Translated: 1"), "{out}");
    let requests = server.finish();
    let chat: Vec<_> = requests.iter().filter(|r| r.path == CHAT).collect();
    assert!(chat[6].at.duration_since(chat[5].at) >= Duration::from_secs(1));
    assert!(chat[7].at.duration_since(chat[6].at) < Duration::from_secs(5));
    assert!(
        out.contains("waiting for rate limit, retrying in 1 s"),
        "{out}"
    );
    assert_eq!(fixture.events("api_calls.jsonl")[0]["retry_count"], 3);
}

#[test]
fn price_estimate_uses_only_pending_lines_and_is_reported_before_api_requests() {
    let mut script = standard_script();
    script.chat(Reply::chat(&json!([TARGET]).to_string()));
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let path = fixture.home.join("config.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    cfg["connections"][0]["price_per_million"] = json!(10.0);
    fs::write(path, cfg.to_string()).unwrap();
    let game = fixture.game("Estimate", &[SOURCE]);
    let (ok, out) = fixture.translate(&game);
    assert!(ok, "{out}");
    let estimate = out.find("Estimated tokens").unwrap();
    assert!(estimate < out.find("provider:").unwrap(), "{out}");
    assert!(out[estimate..].lines().next().unwrap().contains("USD"));
    let (ok, out) = fixture.translate(&game);
    assert!(
        ok && !out.contains("Estimated tokens") && out.contains("1 cached, 0 pending"),
        "{out}"
    );
    server.finish();
}

#[test]
fn service_refusal_leaves_only_the_refused_line_pending_and_retries_on_next_run() {
    const OTHER: &str = "村まで一緒に歩いてください。";
    const OTHER_TRANSLATION: &str = "Please walk with me to the village.";
    let mut script = standard_script();
    script.chat(Reply::completion("", "content_filter", None));
    script.chat(Reply::chat(&json!([TARGET]).to_string()));
    script.chat(Reply::json(200, json!({
        "choices": [{"message":{"content": null,"refusal":"I cannot assist."},"finish_reason":"stop"}]
    })));
    preflight_echo(&mut script);
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [OTHER]);
        Reply::chat(&json!([OTHER_TRANSLATION]).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("Refusal", &[SOURCE, OTHER]);
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("the service refused this line"), "{out}");
    assert!(
        out.contains("failed: 0") && out.contains("Refused by the service (retry pending): 1"),
        "{out}"
    );
    assert!(!out.contains("bad JSON"), "{out}");
    assert_eq!(fixture.working_text(&game), [TARGET, OTHER]);
    assert_eq!(fixture.editor_status(&game, "failed")[0]["original"], OTHER);
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("1 cached, 1 pending"), "{out}");
    assert_eq!(fixture.working_text(&game), [TARGET, OTHER_TRANSLATION]);
    assert!(fixture.editor_status(&game, "failed").is_empty());
    assert_eq!(map_text(&game), [SOURCE, OTHER]);
    server.finish();
}

#[test]
fn retry_after_above_limit_fails_without_sleeping() {
    let mut script = standard_script();
    script.chat(Reply::raw(429, "Quota resets later").retry_after(61));
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("RetryLimit", &[SOURCE]);
    let started = Instant::now();
    let (ok, out) = fixture.translate(&game);
    assert!(started.elapsed() < Duration::from_secs(30), "{out}");
    assert!(ok && out.contains("failed: 1"), "{out}");
    assert!(
        out.contains("Retry-After exceeds the 60 s retry limit"),
        "{out}"
    );
    assert_eq!(fixture.events("api_calls.jsonl")[0]["retry_count"], 0);
    server.finish();
}

#[test]
fn bad_request_without_a_knob_stops_and_only_persists_body_with_trace() {
    const PRIVATE: &str = "private model text echoed in an HTTP error";
    for trace in [false, true] {
        let mut script = Script::default();
        probes(&mut script, None, false);
        preflight_echo(&mut script);
        script.chat(Reply::raw(400, PRIVATE));
        let server = script.start();
        let fixture = Fixture::new(&server, "Japanese", trace);
        let game = fixture.game("BadRequest", &[SOURCE]);
        let (ok, out) = fixture.translate(&game);
        assert!(ok && out.contains("failed: 1"), "{out}");
        assert!(out.contains(&format!("server said: {PRIVATE}")), "{out}");
        assert!(
            out.contains("First failures:") && out.contains(SOURCE),
            "{out}"
        );
        let call = &fixture.events("api_calls.jsonl")[0];
        assert_eq!(call["status_code"], 400);
        assert_eq!(call["retry_count"], 0);
        assert_eq!(call["error"].as_str().unwrap().contains(PRIVATE), trace);
        assert_eq!(
            fixture.events("errors.jsonl")[0]["message"]
                .as_str()
                .unwrap()
                .contains(PRIVATE),
            trace
        );
        server.finish();
    }
}

#[test]
fn bad_request_without_a_knob_splits_a_batch() {
    const SECOND: &str = "足元に注意してください。";
    let mut script = Script::default();
    probes(&mut script, None, false);
    preflight_echo(&mut script);
    script.expect("POST", CHAT, |req| {
        assert!(req.body.get("response_format").is_none());
        assert_eq!(batch_inputs(req), [SOURCE, SECOND]);
        Reply::raw(400, "context length exceeded")
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE]);
        Reply::chat(&json!([TARGET]).to_string())
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SECOND]);
        Reply::chat(r#"["Watch your step."]"#)
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("Split400", &[SOURCE, SECOND]);
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("Translated: 2"), "{out}");
    assert!(
        out.contains("server said: context length exceeded"),
        "{out}"
    );
    assert!(
        out.contains("splitting the rejected batch of 2 strings"),
        "{out}"
    );
    assert_eq!(fixture.working_text(&game), [TARGET, "Watch your step."]);
    server.finish();
}

#[test]
fn truncated_array_recovers_the_complete_prefix_including_short_strings() {
    let mut script = standard_script();
    script.chat(Reply::raw(200, "this is malformed HTTP JSON"));
    script.chat(Reply::raw(200, r#"{"choices":[{"message":"#));
    script.expect("POST", CHAT, |req| {
        let inputs = batch_inputs(req);
        assert_eq!(inputs.len(), 3);
        Reply::completion(r#"["No","Stay near the entrance.","cut"#, "length", None)
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), ["前へ進んでください。"]);
        Reply::chat(r#"["Move forward."]"#)
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game(
        "Truncated",
        &["いや", "入口の近くにいてください。", "前へ進んでください。"],
    );
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("Translated: 3"), "{out}");
    assert!(out.contains("body: this is malformed HTTP JSON"), "{out}");
    assert!(out.contains("2 answers for 3 strings: [\"No\","), "{out}");
    assert_eq!(
        fixture.working_text(&game),
        ["No", "Stay near the entrance.", "Move forward."]
    );
    server.finish();
}

#[cfg(debug_assertions)]
#[test]
fn capped_batch_discards_all_rows_and_retries_the_halves() {
    const SECOND: &str = "足元に注意してください。";
    const THIRD: &str = "入口の近くにいてください。";
    const FOURTH: &str = "前へ進んでください。";
    let mut script = standard_script();
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE, SECOND, THIRD, FOURTH]);
        assert!(req.body["max_tokens"].as_u64().unwrap() > 500);
        // An endpoint may omit usage or return a parseable prefix at the limit.
        Reply::json(
            200,
            json!({"choices": [{
                "message": {"content": "[\"Wait here for me.\"]"}, "finish_reason": "length"
            }]}),
        )
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE, SECOND]);
        assert!(req.body["max_tokens"].as_u64().unwrap() < 500);
        Reply::chat(&json!([TARGET, "Watch your step."]).to_string())
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [THIRD, FOURTH]);
        assert!(req.body["max_tokens"].as_u64().unwrap() < 500);
        Reply::chat(r#"["Stay near the entrance.","Move forward."]"#)
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", true);
    let game = fixture.game("CappedHalves", &[SOURCE, SECOND, THIRD, FOURTH]);
    let (ok, out) = fixture.translate_command(
        &game,
        Command::new(env!("CARGO_BIN_EXE_rpgt")).env("RPGMRT_BENCH_BATCH_CAP", "4"),
    );
    assert!(ok && out.contains("1 batch cap hit"), "{out}");
    assert!(out.contains("retrying as two half-size batches"), "{out}");
    assert_eq!(
        fixture.working_text(&game),
        [
            TARGET,
            "Watch your step.",
            "Stay near the entrance.",
            "Move forward."
        ]
    );
    assert_eq!(map_text(&game), [SOURCE, SECOND, THIRD, FOURTH]);
    server.finish();
}

#[cfg(debug_assertions)]
#[test]
fn capped_half_reasks_only_its_lines_and_reports_a_persistent_loop() {
    const SECOND: &str = "足元に注意してください。";
    const THIRD: &str = "入口の近くにいてください。";
    const FOURTH: &str = "前へ進んでください。";
    let mut script = standard_script();
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE, SECOND, THIRD, FOURTH]);
        let cap = req.body["max_tokens"].as_u64().unwrap();
        Reply::json(
            200,
            json!({"choices": [{
            "message": {"content": "[\"Discard me.\",\"And me.\",\"And me too.\",\"And this.\"]"},
            "finish_reason": "stop"
        }], "usage": {"completion_tokens": cap}}),
        )
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE, SECOND]);
        Reply::completion("", "length", None)
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [THIRD, FOURTH]);
        Reply::chat(r#"["Stay near the entrance.","Move forward."]"#)
    });
    script.expect("POST", CHAT, |req| {
        assert!(req
            .user()
            .contains(&format!("STRING TO TRANSLATE: {SOURCE}")));
        assert!(req.body.get("max_tokens").is_none());
        Reply::chat(TARGET)
    });
    script.expect("POST", CHAT, |req| {
        assert!(req
            .user()
            .contains(&format!("STRING TO TRANSLATE: {SECOND}")));
        Reply::chat(&"a".repeat(1200))
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", true);
    let game = fixture.game("CappedSingles", &[SOURCE, SECOND, THIRD, FOURTH]);
    let (ok, out) = fixture.translate_command(
        &game,
        Command::new(env!("CARGO_BIN_EXE_rpgt")).env("RPGMRT_BENCH_BATCH_CAP", "4"),
    );
    assert!(ok && out.contains("2 batch cap hits"), "{out}");
    assert!(out.contains("model repeated itself"), "{out}");
    assert_eq!(
        fixture.working_text(&game),
        [TARGET, SECOND, "Stay near the entrance.", "Move forward."]
    );
    server.finish();
}

#[test]
fn endpoint_can_reject_the_optional_batch_cap() {
    let mut script = Script::default();
    probes(&mut script, None, true);
    script.expect("POST", CHAT, |req| {
        assert_eq!(req.body["json_schema"]["type"], "array");
        Reply::raw(400, "native root schemas are unsupported")
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(req.body["response_format"]["type"], "json_schema");
        Reply::chat(&json!({"translations": batch_inputs(req)}).to_string())
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE]);
        assert!(req.body["max_tokens"].is_u64());
        Reply::json(
            400,
            json!({"error": {"param": "max_tokens", "message": "unsupported parameter"}}),
        )
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE]);
        assert!(req.body.get("max_tokens").is_none());
        Reply::chat(&json!([TARGET]).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let config_path = fixture.home.join("config.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    cfg["connections"][0]["model"] = json!("Index-Translate-2B.Q4_K_M.gguf");
    fs::write(config_path, cfg.to_string()).unwrap();
    let game = fixture.game("UncappedEndpoint", &[SOURCE]);
    let (ok, out) = fixture.translate(&game);
    assert!(
        ok && out.contains("server does not accept max_tokens"),
        "{out}"
    );
    assert_eq!(fixture.working_text(&game), [TARGET]);
    assert!(
        out.contains("endpoint prompt profile=index-translate-2b"),
        "{out}"
    );
    server.finish();
}

#[cfg(debug_assertions)]
#[test]
fn numbered_recovery_obeys_the_batch_cap() {
    const SECOND: &str = "足元に注意してください。";
    let mut script = standard_script();
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE, SECOND]);
        assert!(req.body["max_tokens"].is_u64());
        Reply::chat("Missing JSON")
    });
    script.expect("POST", CHAT, |req| {
        assert!(req.user().contains("Translate each numbered line"));
        assert!(req.body["max_tokens"].is_u64());
        Reply::completion("0\t\"Discard this complete row.\"", "length", None)
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SOURCE]);
        Reply::chat(&json!([TARGET]).to_string())
    });
    script.expect("POST", CHAT, |req| {
        assert_eq!(batch_inputs(req), [SECOND]);
        Reply::chat(r#"["Watch your step."]"#)
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("CappedNumbered", &[SOURCE, SECOND]);
    let (ok, out) = fixture.translate_command(
        &game,
        Command::new(env!("CARGO_BIN_EXE_rpgt")).env("RPGMRT_BENCH_BATCH_CAP", "4"),
    );
    assert!(ok && out.contains("1 batch cap hit"), "{out}");
    assert_eq!(fixture.working_text(&game), [TARGET, "Watch your step."]);
    server.finish();
}

#[test]
fn numbered_recovery_preserves_multiline_strings_and_respects_trace_setting() {
    const PRIVATE: &str = "private prose echoed in a malformed model answer";
    for trace in [false, true] {
        let mut script = standard_script();
        script.chat(Reply::chat(PRIVATE));
        script.expect("POST", CHAT, |req| {
            assert!(req.user().contains(r#"0	"この扉を開けてください。\n中へ入ってください。""#), "{}", req.user());
            Reply::chat("Here are the translations:\n\n```text\n0\t\"Open this door.\\nGo inside.\"\n1\tWatch your step.\n```\n\n")
        });
        let server = script.start();
        let fixture = Fixture::new(&server, "Japanese", trace);
        let game = fixture.game(
            "Multiline",
            &[
                "この扉を開けてください。\n中へ入ってください。",
                "足元に注意してください。",
            ],
        );
        let (ok, out) = fixture.translate(&game);
        assert!(ok && out.contains("Translated: 2"), "{out}");
        assert!(out.contains(&format!("said: {PRIVATE}")), "{out}");
        let errors = fixture.events("errors.jsonl");
        assert_eq!(errors[0]["error_type"], "ParseFailed");
        assert_eq!(
            errors[0]["message"].as_str().unwrap().contains(PRIVATE),
            trace
        );
        assert_eq!(
            fixture.working_text(&game),
            ["Open this door.\nGo inside.", "Watch your step."]
        );
        server.finish();
    }
}

#[test]
fn invalid_numbered_replies_split_instead_of_dropping_or_replacing_rows() {
    const FIRST: &str = "この扉を開けてください。\n中へ入ってください。";
    const SECOND: &str = "足元に注意してください。";
    const FIRST_TRANSLATION: &str = "Open this door.\nGo inside.";
    for invalid in [
        "0\t\"First line.\\nSecond line.\"\n0\t\"Duplicate.\"\n1\t\"Walk carefully.\"",
        "0\t\"First line.\\nSecond line.\"",
        "1\t\"Walk carefully.\"\n0\t\"First line.\\nSecond line.\"",
        "0\tFirst line.\nSecond line.\n1\tWalk carefully.",
        "0\t\"First line.\\nSecond line.\"\n1\t\"Walk carefully.\"\n2\t\"Unexpected.\"",
    ] {
        let mut script = standard_script();
        script.chat(Reply::chat("Unparseable answer"));
        script.chat(Reply::chat(invalid));
        script.expect("POST", CHAT, |req| {
            assert_eq!(batch_inputs(req), [FIRST]);
            Reply::chat(&json!([FIRST_TRANSLATION]).to_string())
        });
        script.expect("POST", CHAT, |req| {
            assert_eq!(batch_inputs(req), [SECOND]);
            Reply::chat(r#"["Watch your step."]"#)
        });
        let server = script.start();
        let fixture = Fixture::new(&server, "Japanese", false);
        let game = fixture.game("InvalidNumberedReply", &[FIRST, SECOND]);
        let (ok, out) = fixture.translate(&game);
        assert!(ok && out.contains("Translated: 2"), "{out}");
        assert_eq!(
            fixture.working_text(&game),
            [FIRST_TRANSLATION, "Watch your step."]
        );
        server.finish();
    }
}

#[test]
fn parse_failure_telemetry_omits_model_text_without_trace() {
    const PRIVATE: &str = "private prose echoed in a malformed model answer";
    let mut script = standard_script();
    script.chat(Reply::chat(PRIVATE));
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("Privacy", &[SOURCE]);
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("failed: 1"), "{out}");
    let errors = fixture.events("errors.jsonl");
    assert_eq!(errors[0]["error_type"], "ParseFailed");
    assert!(!errors[0]["message"].as_str().unwrap().contains(PRIVATE));
    assert!(out.contains(&format!("said: {PRIVATE}")), "{out}");
    server.finish();
}

#[test]
fn partial_and_failed_strings_are_visible_in_the_live_log() {
    const PARTIAL: &str = "Open the 地下室 door.";
    const SECOND: &str = "足元に注意してください。";
    let mut script = standard_script();
    const WRONG: &str = "戻ってから扉を閉めてください。";
    script.chat(Reply::chat(&json!([PARTIAL, WRONG]).to_string()));
    script.chat(Reply::chat(PARTIAL));
    script.chat(Reply::chat(WRONG));
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("LiveErrors", &[SOURCE, SECOND]);
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("failed: 1, partial: 1"), "{out}");
    assert!(
        out.lines()
            .any(|line| line.contains("PARTIAL") && line.contains(SOURCE)),
        "{out}"
    );
    assert!(
        out.lines()
            .any(|line| line.contains("FAILED") && line.contains(SECOND)),
        "{out}"
    );
    let events = fixture.events("pipeline_events.jsonl");
    let partial = events
        .iter()
        .find(|e| e["event"] == "partial_translation")
        .unwrap();
    assert_eq!(partial["details"]["count"], 1);
    assert!(partial["details"].get("examples").is_none());
    assert_eq!(
        fixture.editor_status(&game, "partly")[0]["original"],
        SOURCE
    );
    assert_eq!(
        fixture.editor_status(&game, "failed")[0]["original"],
        SECOND
    );
    let outcome = fs::read_dir(fixture.home.join("state"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("editor-outcomes-")
                && path.extension().is_some_and(|ext| ext == "json")
        })
        .unwrap();
    let record = fs::read_to_string(outcome).unwrap();
    assert!(!record.contains(SOURCE) && !record.contains(SECOND) && !record.contains(WRONG));
    let record: Value = serde_json::from_str(&record).unwrap();
    assert_eq!(record["version"], 1);
    assert_eq!(
        record["entries"][rpgt::rpgmaker::text_key(SECOND)]["status"],
        "failed"
    );
    server.finish();
}

#[test]
fn live_ledger_shows_nonstandard_finish_reasons_without_trace() {
    let mut script = standard_script();
    script.chat(Reply::completion(
        &json!([TARGET]).to_string(),
        "token_budget",
        None,
    ));
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("FinishReason", &[SOURCE]);
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("finished token_budget"), "{out}");
    server.finish();
}

#[test]
fn null_reasoning_does_not_trigger_thinking_knob_probes() {
    let mut script = Script::default();
    probes(&mut script, Some(Value::Null), true);
    preflight_echo(&mut script);
    script.chat(Reply::chat(&json!([TARGET]).to_string()));
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("NullReasoning", &[SOURCE]);
    let (ok, out) = fixture.translate(&game);
    assert!(
        ok && out.contains("Translated: 1") && !out.contains("reasons by default"),
        "{out}"
    );
    server.finish();
}
