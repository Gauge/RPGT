//! Model discovery, connection profiles, thinking controls, and endpoint scoring tests.

use super::*;

#[test]
fn model_discovery_falls_back_to_api_key_and_rejects_http_error_json() {
    if let Some(game_path) = std::env::var_os("RPGMRT_AUTH_TEST_GAME") {
        let game = rpgt::detect::Game::detect(game_path.to_str().unwrap()).unwrap();
        let mut cfg = rpgt::config::try_load_config().unwrap();
        cfg.insert("api_key".into(), "fixture-key".into());
        let scan = rpgt::flow::scan_cfg(&cfg, &game).unwrap();
        let mut lines = Vec::new();
        let ctl = rpgt::pipeline::Ctl::silent();
        let mut ready = Vec::new();
        let stats = rpgt::pipeline::translate_game_ctl(
            &game,
            &mut cfg,
            scan.as_ref(),
            None,
            false,
            &mut |line| {
                lines.push(line.to_owned());
                if lines.iter().any(|line| line.starts_with("Scan complete")) {
                    ready.push(ctl.snapshot().total);
                }
            },
            &ctl,
        )
        .unwrap();
        // The bar of the finished scan doesn't stay while the translator gets ready.
        assert_eq!(ready[0], 0);
        assert_eq!(stats.translated, 1);
        assert!(lines
            .iter()
            .any(|line| line.contains("dialect=openai models=1")));
        return;
    }
    let mut script = standard_script();
    script.expect("GET", "/api/version", |_| {
        Reply::json(503, json!({"version":"fake"}))
    });
    script.expect("GET", "/v1/models", |req| {
        assert!(req.headers.contains_key("authorization"));
        Reply::raw(401, "use x-api-key")
    });
    script.expect("GET", "/v1/models", |req| {
        assert_eq!(req.headers["x-api-key"], "fixture-key");
        Reply::models()
    });
    script.chat(Reply::chat(&json!([TARGET]).to_string()));
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("Auth", &[SOURCE]);
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "translate_e2e::connections_and_models::model_discovery_falls_back_to_api_key_and_rejects_http_error_json",
        ])
        .env("RPGMRT_AUTH_TEST_GAME", game)
        .env("RPGMRT_HOME", &fixture.home)
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    let requests = server.finish();
    for req in requests.iter().filter(|r| r.path == CHAT) {
        assert_eq!(req.headers["x-api-key"], "fixture-key");
        assert_eq!(req.headers["content-type"], "application/json");
    }
}

#[test]
fn list_models_falls_back_to_tags_after_forbidden_response() {
    let mut script = Script::default();
    script.expect("GET", "/v1/models", |_| {
        Reply::raw(403, "wrong auth scheme")
    });
    script.expect("GET", "/v1/models", |req| {
        assert_eq!(req.headers["x-api-key"], "fixture-key");
        Reply::json(404, json!({"data":[{"id":"ignore-error-body"}]}))
    });
    script.expect("GET", "/api/tags", |_| Reply::tags());
    let server = script.start();
    assert_eq!(
        rpgt::provider::list_models(&server.url(), "fixture-key")
            .unwrap()
            .into_iter()
            .map(|model| model.id)
            .collect::<Vec<_>>(),
        [MODEL]
    );
    server.finish();
}

#[test]
fn configured_model_refresh_uses_the_saved_keychain_and_router_metadata() {
    const CHILD: &str = "RPGMRT_LISTING_KEYCHAIN_CHILD";
    if std::env::var_os(CHILD).is_some() {
        struct FixtureKeychain;
        impl keyring::credential::CredentialBuilderApi for FixtureKeychain {
            fn build(
                &self,
                _: Option<&str>,
                service: &str,
                user: &str,
            ) -> keyring::Result<Box<keyring::credential::Credential>> {
                use keyring::credential::CredentialApi;
                assert_eq!(service, "RPGMrt");
                assert!(user.ends_with("/fixture"));
                let credential = keyring::mock::MockCredential::default();
                credential.set_password("fixture-key")?;
                Ok(Box::new(credential))
            }

            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }
        keyring::set_default_credential_builder(Box::new(FixtureKeychain));
        let stored: serde_json::Map<String, Value> =
            serde_json::from_slice(&fs::read(rpgt::config::config_path()).unwrap()).unwrap();
        assert!(!stored.contains_key("api_key"));
        let cfg = rpgt::config::Settings::from(stored);
        let models = rpgt::provider::refresh_models(&cfg).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "router-model");
        assert_eq!(models[0].name.as_deref(), Some("Router Model"));
        assert_eq!(models[0].context_window, Some(65536));
        assert_eq!(models[1].id, "id-only");
        assert_eq!(models[1].context_window, None);
        return;
    }

    let mut script = Script::default();
    script.expect("GET", "/v1/models", |request| {
        assert_eq!(request.headers["authorization"], "Bearer fixture-key");
        Reply::json(
            200,
            json!({"data": [
                {"id":"router-model", "name":"Router Model", "context_window":65536},
                {"id":"id-only"}
            ]}),
        )
    });
    let server = script.start();
    let fixture = Fixture::with_endpoint(&server.url(), "router-model", "Japanese", false);
    let path = fixture.home.join("config.json");
    let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    cfg["api_url"] = server.url().into();
    cfg["connections"][0]["has_key"] = true.into();
    fs::write(path, cfg.to_string()).unwrap();

    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "translate_e2e::connections_and_models::configured_model_refresh_uses_the_saved_keychain_and_router_metadata",
        ])
        .env(CHILD, "1")
        .env("RPGMRT_HOME", &fixture.home)
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(server.finish().len(), 1);
}

#[test]
fn connections_apply_verified_thinking_controls_and_keep_legacy_opt_out() {
    use rpgt::llm::Llm;
    use rpgt::provider::{cached_thinking_support, ThinkingSupport};

    const CHILD: &str = "RPGMRT_THINKING_ENDPOINT_CHILD";
    const LEVELS: [&str; 9] = [
        "minimal", "low", "medium", "high", "xhigh", "max", "none", "off", "high",
    ];
    if let Ok(mode) = std::env::var(CHILD) {
        let mut cfg = rpgt::config::try_load_config().unwrap();
        let base = cfg.connection.api_url.as_deref().unwrap();
        assert_eq!(
            cached_thinking_support(base, MODEL).unwrap(),
            ThinkingSupport::None
        );
        let expected = match mode.as_str() {
            "levels" | "saved" | "budget" => ThinkingSupport::Levels,
            "switch" => ThinkingSupport::OnOff,
            "none" => ThinkingSupport::None,
            _ => panic!("unknown fake endpoint {mode}"),
        };
        for (index, level) in LEVELS.into_iter().enumerate() {
            cfg.translation.no_thinking = Some(index == LEVELS.len() - 1);
            cfg.translation.thinking_effort = Some(level.into());
            let llm = Llm::new(&cfg, &mut |_| {}).unwrap();
            assert_eq!(cached_thinking_support(base, MODEL).unwrap(), expected);
            let translate = || {
                assert_eq!(
                    llm.translate_batch(&[SOURCE.into()], "Japanese", "English", None, &[], &[], 0)
                        .unwrap(),
                    [TARGET],
                );
            };
            translate();
            if mode == "none" && index == LEVELS.len() - 1 {
                translate();
            }
        }
        return;
    }

    let thinking_parameters = |body: &Value| {
        let mut knobs = serde_json::Map::new();
        for key in [
            "reasoning_effort",
            "chat_template_kwargs",
            "thinking_budget",
            "think",
            "thinking_budget_tokens",
            "enable_thinking",
            "thinking",
        ] {
            if let Some(value) = body.get(key) {
                knobs.insert(key.into(), value.clone());
            }
        }
        Value::Object(knobs)
    };
    let named_off = json!({"reasoning_effort": "none"});
    let switch_off = json!({"chat_template_kwargs": {"enable_thinking": false}});
    let budget_off = json!({"thinking_budget": 0});

    for (mode, off_knob, probes) in [
        ("levels", named_off.clone(), 2),
        ("switch", switch_off.clone(), 3),
        ("budget", budget_off.clone(), 5),
        ("none", json!({}), 5),
        ("saved", named_off.clone(), 2),
    ] {
        let mut script = Script::default();
        if mode != "saved" {
            script.expect("GET", "/props", |_| {
                Reply::json(200, json!({"n_ctx": 4096}))
            });
        }
        let accepted = off_knob.clone();
        let switch = switch_off.clone();
        script.respond(move |request| {
            if request.body["max_tokens"] == 512 {
                let knob = thinking_parameters(&request.body);
                let disabled = mode != "none" && knob == accepted
                    || matches!(mode, "levels" | "saved") && knob == switch;
                return Reply::completion(
                    "[\"uno\",\"dos\",\"tres\",\"cuatro\"]",
                    "stop",
                    (!disabled).then(|| json!("Comparing possible phrasings.")),
                );
            }
            if request.body.get("response_format").is_some() {
                return Reply::chat("plain answer");
            }
            if mode == "none" && thinking_parameters(&request.body) == switch {
                return Reply::raw(400, "unsupported chat_template_kwargs");
            }
            Reply::chat(&json!([TARGET]).to_string())
        });
        let server = script.start();
        let fixture = Fixture::new(&server, "Japanese", false);
        if mode == "saved" {
            let base = server.url();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs_f64();
            let saved = json!({
                "providers_version": 1,
                (format!("{base}|{MODEL}")): {
                    "base": base,
                    "model": MODEL,
                    "dialect": "llama_cpp",
                    "model_names": [MODEL],
                    "discovered_at": now,
                    "probed_ok": true,
                    "thinking": true,
                    "verdict_version": 4,
                    "verified": {"reason_probe": 4},
                    "think_knob": switch_off,
                },
            });
            fs::write(fixture.home.join("providers.json"), saved.to_string()).unwrap();
        }
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "translate_e2e::connections_and_models::connections_apply_verified_thinking_controls_and_keep_legacy_opt_out",
            ])
            .env(CHILD, mode)
            .env("RPGMRT_HOME", &fixture.home)
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let requests = server.finish();
        let measured: Vec<_> = requests
            .iter()
            .filter(|req| req.path == CHAT && req.body["max_tokens"] == 512)
            .map(|req| thinking_parameters(&req.body))
            .collect();
        assert_eq!(measured.len(), probes, "{mode}: {measured:?}");
        assert_eq!(measured[0], json!({}), "{mode}");
        assert_eq!(measured[1], named_off, "{mode}");

        let sent: Vec<_> = requests
            .iter()
            .filter(|req| {
                req.path == CHAT
                    && req.body["max_tokens"] != 512
                    && req.body.get("response_format").is_none()
            })
            .map(|req| thinking_parameters(&req.body))
            .collect();
        let mut expected = LEVELS
            .into_iter()
            .enumerate()
            .map(|(index, level)| {
                if matches!(level, "none" | "off") || index == LEVELS.len() - 1 {
                    return off_knob.clone();
                }
                match mode {
                    "levels" | "saved" => json!({"reasoning_effort": level}),
                    "switch" => json!({"chat_template_kwargs": {"enable_thinking": true}}),
                    "budget" => match level {
                        "low" => json!({"thinking_budget": 1024}),
                        "medium" => json!({"thinking_budget": 4096}),
                        "high" => json!({"thinking_budget": 8192}),
                        "xhigh" => json!({"thinking_budget": 16384}),
                        _ => json!({}),
                    },
                    _ => json!({}),
                }
            })
            .collect::<Vec<_>>();
        if mode == "none" {
            // Explicit no_thinking can try the legacy flag once. A 400 removes
            // it from the retry and from the next request on the same client.
            expected.insert(LEVELS.len() - 1, switch_off.clone());
            expected.push(json!({}));
        }
        assert_eq!(sent, expected, "{mode}");
    }
}

#[test]
fn a_catalogue_endpoint_alias_uses_the_native_template_and_pair_restrictions() {
    const CHILD: &str = "RPGMRT_NATIVE_ENDPOINT_CHILD";
    const ALIAS: &str = "plamo-3-translate-2b:latest";
    if let Ok(mode) = std::env::var(CHILD) {
        let cfg = rpgt::config::try_load_config().unwrap();
        let open = || rpgt::llm::Llm::new(&cfg, &mut |_| {});
        let verified = || {
            let cache: Value =
                serde_json::from_slice(&fs::read(rpgt::provider::providers_path()).unwrap())
                    .unwrap();
            cache
                .as_object()
                .unwrap()
                .values()
                .find(|profile| profile["model"] == ALIAS)
                .unwrap()["verified"]
                .clone()
        };
        if mode == "echo" || mode == "ignored" {
            for _ in 0..2 {
                let error = open().err().expect("the endpoint ignored native kwargs");
                assert!(error.to_string().contains("requires chat template options"));
            }
            assert_eq!(
                verified()["native_template_control"],
                if mode == "echo" {
                    json!(false)
                } else {
                    Value::Null
                }
            );
            return;
        }
        if mode == "transient" {
            let error = open().err().expect("the first reply was malformed");
            assert!(error.to_string().contains("requires chat template options"));
            assert!(verified().get("native_template_control").is_none());
        }
        let llm = open().unwrap();
        assert!(open().unwrap().capabilities().template_options);
        assert_eq!(llm.capabilities().max_parallel_requests, 7);
        let prompt = rpgt::runtime::prompt_profile("plamo-3-translate-2b").unwrap();
        assert_eq!(
            llm.batch_limits(),
            (prompt.batch_strings, prompt.batch_chars)
        );
        assert!(llm.capabilities().template_options);
        assert_eq!(llm.capabilities().context_window, Some(8192));
        assert!(!llm.supports_pair("English", "Japanese"));
        assert!(llm
            .translate_batch(
                &["Open the door.".into()],
                "English",
                "Japanese",
                None,
                &[],
                &[],
                0
            )
            .is_err());
        assert_eq!(
            llm.translate_batch(&[SOURCE.into()], "Japanese", "English", None, &[], &[], 0)
                .unwrap(),
            [TARGET]
        );
        return;
    }
    for mode in [
        "advertised",
        "reverse",
        "measured",
        "echo",
        "ignored",
        "transient",
    ] {
        let mut script = Script::default();
        script.expect("GET", "/v1/models", move |_| {
            let mut entry = json!({"id": ALIAS, "context_window": 8192});
            if mode == "advertised" {
                entry["capabilities"] = json!({"chat_template_kwargs": true});
            }
            Reply::json(200, json!({"data": [entry]}))
        });
        let sample = rpgt::runtime::preflight_samples("japanese").unwrap()[0];
        const PROBE_TRANSLATION: &str = "Don't wake the guard who's nodding off.";
        if mode == "transient" {
            script.expect("POST", CHAT, |_| Reply::raw(200, "invalid JSON"));
        }
        if mode != "advertised" {
            script.expect("POST", CHAT, move |request| {
                assert_eq!(request.body["model"], ALIAS);
                assert_eq!(
                    request.body["messages"],
                    json!([{"role":"user","content":sample}])
                );
                assert_eq!(
                    request.body["chat_template_kwargs"],
                    json!({"source_lang":"ja","target_lang":"en"})
                );
                Reply::chat(if mode == "echo" {
                    sample
                } else {
                    PROBE_TRANSLATION
                })
            });
        }
        if !matches!(mode, "advertised" | "echo") {
            let attempts = if mode == "ignored" { 2 } else { 1 };
            for index in 0..attempts {
                if index > 0 {
                    script.expect("POST", CHAT, |_| Reply::chat(PROBE_TRANSLATION));
                }
                script.expect("POST", CHAT, move |request| {
                    let english = rpgt::runtime::preflight_samples("english").unwrap()[0];
                    assert_eq!(request.user(), english);
                    assert_eq!(
                        request.body["chat_template_kwargs"],
                        json!({"source_lang":"en","target_lang":"ja"})
                    );
                    match mode {
                        "reverse" => Reply::chat(sample),
                        "ignored" => Reply::chat(PROBE_TRANSLATION),
                        _ => Reply::raw(400, "language direction unsupported"),
                    }
                });
                if mode != "reverse" {
                    script.expect("POST", CHAT, move |request| {
                        assert_eq!(request.user(), sample);
                        assert!(request.body.get("chat_template_kwargs").is_none());
                        if mode == "ignored" {
                            Reply::chat(PROBE_TRANSLATION)
                        } else {
                            Reply::raw(400, "language options required")
                        }
                    });
                }
            }
        }
        if !matches!(mode, "echo" | "ignored") {
            script.expect("POST", CHAT, |request| {
                let actual = std::str::from_utf8(&request.raw).unwrap();
                let expected = include_str!("../../request-catalogue-endpoint.golden")
                    .trim_end_matches(['\r', '\n']);
                assert_eq!(actual, expected);
                Reply::chat(TARGET)
            });
        }
        let server = script.start();
        let fixture = Fixture::with_endpoint(&server.url(), ALIAS, "Japanese", false);
        let path = fixture.home.join("config.json");
        let mut cfg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        cfg["max_tokens"] = 1.into();
        cfg["temperature"] = 1.9.into();
        cfg["no_thinking"] = true.into();
        cfg["thinking_effort"] = "high".into();
        cfg["batch_strings"] = 91.into();
        cfg["batch_chars"] = 9001.into();
        cfg["parallel_requests"] = 7.into();
        fs::write(path, cfg.to_string()).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "translate_e2e::connections_and_models::a_catalogue_endpoint_alias_uses_the_native_template_and_pair_restrictions",
            ])
            .env(CHILD, mode)
            .env("RPGMRT_HOME", &fixture.home)
            .env("NO_PROXY", "127.0.0.1")
            .env("no_proxy", "127.0.0.1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        let requests = server.finish();
        assert_eq!(
            requests
                .iter()
                .filter(|request| request.path == CHAT)
                .count(),
            match mode {
                "reverse" => 3,
                "measured" => 4,
                "transient" => 5,
                "ignored" => 6,
                _ => 1,
            }
        );
    }
}

#[test]
fn models_test_scores_a_saved_endpoint_using_only_the_selected_synthetic_pair() {
    let mut script = Script::default();
    probes(&mut script, None, true);
    script.expect("POST", CHAT, |req| {
        let system = req.body["messages"][0]["content"].as_str().unwrap();
        assert!(
            system.contains("Japanese") && system.contains("English"),
            "{system}"
        );
        assert_eq!(req.body["model"], MODEL);
        let inputs = batch_inputs(req);
        let set: Value =
            serde_json::from_str(include_str!("../../../bench/synthetic-v1.json")).unwrap();
        let expected: Vec<_> = set["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["source_language"] == "Japanese")
            .map(|item| rpgt::codes::mask_codes(item["text"].as_str().unwrap()).0)
            .collect();
        assert_eq!(inputs, expected);
        let markers = regex::Regex::new(r"§\d+§").unwrap();
        let answers: Vec<_> = inputs
            .iter()
            .map(|line| {
                let codes: Vec<_> = markers.find_iter(line).map(|m| m.as_str()).collect();
                format!(
                    "The red lantern will light the road ahead. {}",
                    codes.join(" ")
                )
            })
            .collect();
        Reply::chat(&json!(answers).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Spanish", false);
    let config_path = fixture.home.join("config.json");
    let before = fs::read(&config_path).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(["models", "test", "Fixture service", "--pair", "ja:en"])
        .env("RPGMRT_HOME", &fixture.home)
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{report}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        report.contains("japanese → english · Poor") && report.contains("chrF2"),
        "{report}"
    );
    assert_eq!(fs::read(config_path).unwrap(), before);
    assert!(!fixture.home.join("games").exists());
    server.finish();
}
