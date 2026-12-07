use super::endpoint::verify_knobs;
use super::*;
use crate::config::DEFAULT_MODEL;

#[test]
fn array_schemas_fix_the_shape_and_only_an_exact_one_the_length() {
    let bounds = |schema: Value| (schema["minItems"].clone(), schema["maxItems"].clone());
    assert_eq!(bounds(managed_array_schema(8, true)), (json!(8), json!(8)));
    assert_eq!(
        bounds(managed_array_schema(8, false)),
        (json!(1), json!(10))
    );
    // One line stays exact: a split answer would fail it outright.
    assert_eq!(bounds(managed_array_schema(1, false)), (json!(1), json!(1)));
    assert_eq!(
        managed_array_schema(2, false)["items"],
        json!({"type": "string"})
    );
    let catalogue = |id| {
        crate::runtime::prompt_profile(id)
            .unwrap()
            .output_constraint
    };
    assert_eq!(
        catalogue("index-translate-2b"),
        crate::runtime::OutputConstraint::Array
    );
    assert_eq!(
        catalogue("index-translate-9b"),
        crate::runtime::OutputConstraint::ExactArray
    );
}

fn fake_http(
    responses: Vec<(&'static str, &'static str, Value)>,
    use_server: impl FnOnce(SocketAddrV4),
) {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Ipv4Addr, TcpListener};
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let std::net::SocketAddr::V4(address) = listener.local_addr().unwrap() else {
        unreachable!();
    };
    let task = std::thread::spawn(move || {
        for (path, status, body) in responses {
            let until = Instant::now() + Duration::from_secs(15);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < until =>
                    {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("while accepting {path}: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.contains(&format!(" {path} ")), "{line}");
            let mut content_length = 0;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.trim().parse().unwrap();
                    }
                }
            }
            // Closing a socket with unread POST data can reset it before
            // Wine's client receives the scripted response.
            reader.read_exact(&mut vec![0; content_length]).unwrap();
            let body = body.to_string();
            write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ).unwrap();
        }
    });
    use_server(address);
    task.join().unwrap();
}

#[test]
fn standard_local_discovery_checks_api_response_shapes_and_model_lists() {
    let models = |owner| json!({"object":"list","data":[{"id":"beta","owned_by":owner},{"id":"alpha"},{"id":"beta"}]});
    let chats = || ("/v1/models", "200 OK", models("user"));
    for (name, port, responses, expected) in [
        (
            "Ollama",
            11434,
            vec![("/api/tags", "200 OK", json!({"models":[{"name":"alpha"}]}))],
            vec!["alpha"],
        ),
        (
            "LM Studio",
            1234,
            vec![chats(), ("/api/v0/models", "200 OK", json!({"data":[]}))],
            vec!["alpha", "beta"],
        ),
        (
            "llama.cpp",
            8080,
            vec![
                chats(),
                ("/props", "200 OK", json!({"build_commit":"fixture"})),
            ],
            vec!["alpha", "beta"],
        ),
        (
            "KoboldCpp",
            5001,
            vec![
                chats(),
                (
                    "/api/extra/version",
                    "200 OK",
                    json!({"result":"KoboldCpp"}),
                ),
            ],
            vec!["alpha", "beta"],
        ),
        (
            "vLLM",
            8000,
            vec![("/v1/models", "200 OK", models("vllm"))],
            vec!["alpha", "beta"],
        ),
        (
            "Jan",
            1337,
            vec![("/v1/models", "200 OK", models("Jan"))],
            vec!["alpha", "beta"],
        ),
        (
            "OpenAI-compatible",
            1337,
            vec![chats()],
            vec!["alpha", "beta"],
        ),
    ] {
        fake_http(responses, |target| {
            let server =
                discover_service_at_with_timeout(target, port, Duration::from_secs(10)).unwrap();
            assert_eq!(server.name, name);
            assert_eq!(server.models, expected);
            assert_eq!(server.address, format!("http://{target}"));
        });
    }
}

#[test]
fn discovery_does_not_follow_a_models_redirect() {
    fake_http(
        vec![
            ("/v1/models", "302 Found\r\nLocation: /forbidden", json!({})),
            ("/api/tags", "404 Not Found", json!({})),
        ],
        |target| {
            assert!(
                discover_service_at_with_timeout(target, 1234, Duration::from_secs(10)).is_none()
            )
        },
    );
}

#[test]
fn redacts_credentials_in_json_property_names_and_unicode_escapes() {
    for style in ["bearer", "x-api-key"] {
        let headers = auth_headers("fixture-key", style);
        let response = r#"{"details":{"fixture-key":"invalid","hint":"\u0066ixture-key"}}"#;
        let redacted = redact_response_key(response.into(), &headers);
        assert_eq!(
            serde_json::from_str::<Value>(&redacted).unwrap(),
            json!({"details":{"[redacted]":"invalid","hint":"[redacted]"}}),
        );
        let escaped_only = r#"{"error":"bad \u0066ixture-key"}"#;
        assert_eq!(
            redact_response_key(escaped_only.into(), &headers),
            r#"{"error":"bad [redacted]"}"#,
        );
    }
}

#[test]
fn refuses_to_save_an_endpoint_on_http_auth_failure_and_redacts_its_key() {
    let error = || json!({"error":"invalid fixture-key"});
    fake_http(
        vec![
            ("/v1/models", "200 OK", json!({"data":[{"id":"alpha"}]})),
            ("/v1/chat/completions", "401 Unauthorized", error()),
            ("/v1/chat/completions", "403 Forbidden", error()),
        ],
        |target| {
            let error = test_connection(&format!("http://{target}"), "alpha", "fixture-key")
                .unwrap_err()
                .to_string();
            assert!(error.contains("rejected the API key"), "{error}");
            assert!(!error.contains("fixture-key"), "{error}");
        },
    );
    fake_http(
        vec![("/v1/models", "401 Unauthorized", error())],
        |target| {
            let response = request(
                "GET",
                &format!("http://{target}/v1/models"),
                &auth_headers("fixture-key", "bearer"),
                None,
                15,
            )
            .unwrap();
            assert!(response.body.contains("[redacted]"));
            assert!(!response.body.contains("fixture-key"));
        },
    );
    fake_http(
        vec![
            ("/v1/models", "200 OK", json!({"data":[{"id":"alpha"}]})),
            (
                "/v1/chat/completions",
                "200 OK",
                json!({"choices":[{"message":{"content":"OK"}}]}),
            ),
        ],
        |target| {
            assert_eq!(
                test_connection(&format!("http://{target}"), "", "").unwrap(),
                "alpha"
            )
        },
    );
}

fn completion(tokens: i64, content: &str, reasoning: Option<&str>, finish: &str) -> Value {
    let mut msg = json!({"role": "assistant", "content": content});
    if let Some(r) = reasoning {
        msg.as_object_mut()
            .unwrap()
            .insert("reasoning_content".into(), json!(r));
    }
    json!({"choices": [{"message": msg, "finish_reason": finish}],
               "usage": {"completion_tokens": tokens}})
}

#[test]
fn openai_probe_prefers_the_level_aware_reasoning_off_setting() {
    assert_eq!(
        think_knob_candidates("openai", true)[0],
        json!({"reasoning_effort": "none"})
    );
}

#[test]
fn a_success_response_without_a_completion_choice_is_inconclusive() {
    for body in [json!({"error": "warming up"}), json!({"choices": []})] {
        fake_http(
            vec![
                ("/v1/chat/completions", "200 OK", body),
                (
                    "/v1/chat/completions",
                    "200 OK",
                    completion(8, r#"{"a":"ok"}"#, None, "stop"),
                ),
            ],
            |target| {
                let mut profile = Profile {
                    base: format!("http://{target}"),
                    model: "fixture".into(),
                    ..Default::default()
                };
                verify_knobs(&mut profile, "", 15, false, true, &mut |_| {});
                assert_eq!(profile.thinking, None);
                assert!(profile.think_knob.is_none());
                assert!(!profile.verified.contains_key("baseline"));
                assert_eq!(profile.json_mode.as_deref(), Some("json_schema"));
            },
        );
    }
}

#[test]
fn reasoning_probe_reports_auth_rejection_without_caching_a_verdict() {
    fake_http(
        vec![(
            "/v1/chat/completions",
            "401 Unauthorized",
            json!({"error":"invalid fixture-key"}),
        )],
        |target| {
            let mut profile = Profile {
                base: format!("http://{target}"),
                model: "alpha".into(),
                ..Default::default()
            };
            let mut messages = Vec::new();
            verify_knobs(
                &mut profile,
                "fixture-key",
                15,
                false,
                true,
                &mut |message| {
                    messages.push(message.to_owned());
                },
            );
            assert_eq!(messages.len(), 1);
            assert!(messages[0].contains("rejected the API key"));
            assert!(!messages[0].contains("fixture-key"));
            assert!(profile.verified.is_empty());
        },
    );
}

#[test]
fn model_listing_reports_authentication_and_unsupported_routes() {
    for status in ["401 Unauthorized", "403 Forbidden"] {
        fake_http(
            vec![
                (
                    "/v1/models",
                    status,
                    json!({"error": {"message": "Invalid API key"}}),
                ),
                ("/api/tags", "404 Not Found", json!({})),
            ],
            |target| {
                let error = list_models(&format!("http://{target}"), "").unwrap_err();
                assert_eq!(error, ModelListError::Authentication);
                assert_eq!(error.to_string(), "The endpoint rejected the API key.");
            },
        );
    }
    fake_http(
        vec![
            ("/v1/models", "405 Method Not Allowed", json!({})),
            ("/api/tags", "404 Not Found", json!({})),
        ],
        |target| {
            assert_eq!(
                list_models(&format!("http://{target}"), "")
                    .unwrap_err()
                    .to_string(),
                "This endpoint doesn't list models."
            )
        },
    );
}

#[test]
fn stale_or_missing_model_refreshes_discovery_and_preserves_retained_verdicts() {
    let run = |missing| {
        let root =
            std::env::temp_dir().join(format!("rpgt-discovery-{}-{missing}", std::process::id()));
        let path = root.join("providers.json");
        fake_http(
            vec![
                ("/api/version", "404 Not Found", json!({})),
                ("/props", "200 OK", json!({"n_ctx": 16384})),
                (
                    "/v1/models",
                    "200 OK",
                    json!({"data": [
                        {"id": "current", "name": "Current model", "context_window": 32768},
                        {"id": "id-only"}
                    ]}),
                ),
                (
                    "/slots",
                    "200 OK",
                    json!([{"id":0,"is_processing":false}, {"id":1,"is_processing":false}]),
                ),
            ],
            |target| {
                let base = format!("http://{target}");
                let discovered_at = now_epoch() - if missing { 120.0 } else { 7200.0 };
                let cached = Profile {
                    base: base.clone(),
                    model: "current".into(),
                    models_listed_at: discovered_at,
                    model_names: if missing {
                        vec!["old".into()]
                    } else {
                        vec!["old".into(), "current".into()]
                    },
                    discovered_at,
                    probed_ok: true,
                    thinking: Some(false),
                    verified: Map::from_iter([("reason_probe".into(), json!(VERDICT_VERSION))]),
                    model_caps: Map::from_iter([
                        ("current".into(), json!({"streaming":true})),
                        ("old".into(), json!({"streaming":false})),
                    ]),
                    ..Profile::default()
                };
                store_profile_at(&path, &cached).unwrap();
                store_profile_at(
                    &path,
                    &Profile {
                        model: "old".into(),
                        ..cached.clone()
                    },
                )
                .unwrap();
                let mut cfg = crate::config::defaults();
                cfg.connection.api_url = Some(base.clone());
                cfg.connection.model = Some("current".into());

                let profile = endpoint::profile_for_key(&cfg, "", true, false, &path, &mut |_| {});
                assert_eq!(profile.model_names, ["current", "id-only"]);
                assert_eq!(profile.models()[0].name.as_deref(), Some("Current model"));
                assert_eq!(profile.models()[1].name, None);
                assert_eq!(profile.ctx_per_slot(), Some(32768));
                assert_eq!(profile.total_slots, Some(2));
                assert_eq!(profile.thinking, Some(false));
                assert!(profile.measured_reasoning());
                assert_eq!(profile.model_caps["current"]["streaming"], true);
                assert!(!profile.model_caps.contains_key("old"));

                let store = load_store_at(&path).unwrap();
                assert_eq!(models_in(&store, &base), ["current", "id-only"]);
                assert!(profile_in(&store, &base, "old").is_none());
                store_profile_at(
                    &path,
                    &Profile {
                        model: "old".into(),
                        ..cached
                    },
                )
                .unwrap();
                assert!(profile_in(&load_store_at(&path).unwrap(), &base, "old").is_none());
                let again = endpoint::profile_for_key(&cfg, "", true, false, &path, &mut |_| {});
                assert_eq!(again.thinking, Some(false));
                assert_eq!(again.ctx_per_slot(), Some(32768));
            },
        );
        std::fs::remove_dir_all(root).unwrap();
    };
    run(false);
    run(true);
}

#[test]
fn manual_tests_can_translate_with_an_explicit_model_when_listing_is_unavailable() {
    fake_http(
        vec![
            ("/api/version", "404 Not Found", json!({})),
            ("/props", "404 Not Found", json!({})),
            ("/v1/models", "405 Method Not Allowed", json!({})),
            ("/server_info", "404 Not Found", json!({})),
            (
                "/v1/chat/completions",
                "200 OK",
                completion(8, "Direct", None, "stop"),
            ),
            (
                "/v1/chat/completions",
                "200 OK",
                completion(8, r#"{"a":"ok"}"#, None, "stop"),
            ),
        ],
        |target| {
            let home = crate::runtime::tests::TestHome::new();
            let path = home.path().join("providers.json");
            let mut cfg = crate::config::defaults();
            cfg.connection.api_url = Some(format!("http://{target}"));
            cfg.connection.model = Some("explicit".into());

            let profile = endpoint::probe_configured_at(&cfg, &path, &mut |_| {}).unwrap();
            assert!(profile.measured_reasoning());
            assert_eq!(profile.json_mode.as_deref(), Some("json_schema"));
            assert_eq!(profile.model, "explicit");
            for _ in 0..2 {
                let cached = endpoint::profile_for_key(&cfg, "", true, false, &path, &mut |_| {});
                assert_eq!(cached.discovered_at, profile.discovered_at);
            }
        },
    );

    for (status, body) in [
        ("500 Internal Server Error", json!({})),
        ("200 OK", json!({"unexpected": true})),
    ] {
        fake_http(
            vec![
                ("/v1/models", status, body),
                ("/api/tags", "404 Not Found", json!({})),
                (
                    "/v1/chat/completions",
                    "200 OK",
                    completion(8, "OK", None, "stop"),
                ),
            ],
            |target| {
                assert_eq!(
                    test_connection(&format!("http://{target}"), "explicit", "").unwrap(),
                    "explicit"
                )
            },
        );
    }
}

#[test]
fn a_recent_list_and_the_shipped_default_do_not_trigger_missing_model_probes() {
    let home = crate::runtime::tests::TestHome::new();
    let path = home.path().join("providers.json");
    fake_http(vec![("/only-expected", "200 OK", json!({}))], |target| {
        let mut cfg = crate::config::defaults();
        let recent = now_epoch();
        for (want, discovered_at, expected) in [
            ("custom", recent, "custom"),
            (DEFAULT_MODEL, recent - 120.0, "other"),
        ] {
            let base = format!("http://{target}/{want}");
            cfg.connection.api_url = Some(base.clone());
            let profile = Profile {
                base,
                model_names: vec!["other".into()],
                models_listed_at: discovered_at,
                discovered_at,
                probed_ok: true,
                ..Profile::default()
            };
            store_discovery_at(&path, &profile, true).unwrap();
            cfg.connection.model = Some(want.into());
            let cached = endpoint::profile_for_key(&cfg, "", false, false, &path, &mut |_| {});
            assert_eq!(cached.model, expected);
            assert_eq!(cached.discovered_at, discovered_at);
        }
        request(
            "GET",
            &format!("http://{target}/only-expected"),
            &[],
            None,
            15,
        )
        .unwrap();
    });
}

#[test]
fn a_late_full_probe_keeps_its_fields_and_the_newer_listing() {
    let home = crate::runtime::tests::TestHome::new();
    let path = home.path().join("providers.json");
    let base = "http://example.invalid";
    let listing = Profile {
        base: base.into(),
        model_names: vec!["new".into()],
        models_listed_at: 30.0,
        auth: "bearer".into(),
        ..Profile::default()
    };
    let probe = Profile {
        base: base.into(),
        model_names: vec!["old".into()],
        loaded_names: vec!["old".into()],
        models_listed_at: 20.0,
        discovered_at: 40.0,
        auth: "x-api-key".into(),
        dialect: "llama_cpp".into(),
        n_ctx: Some(8192),
        total_slots: Some(2),
        busy_slots: Some(1),
        probed_ok: true,
        ..Profile::default()
    };

    store_discovery_at(&path, &listing, false).unwrap();
    store_discovery_at(&path, &probe, true).unwrap();
    let stored = profile_in(&load_store_at(&path).unwrap(), base, "").unwrap();
    assert_eq!(stored.model_names, ["new"]);
    assert_eq!(stored.models_listed_at, 30.0);
    assert_eq!(stored.auth, "bearer");
    assert!(stored.loaded_names.is_empty());
    assert!(stored.probed_ok);
    assert_eq!(stored.dialect, "llama_cpp");
    assert_eq!(stored.n_ctx, Some(8192));
    assert_eq!(stored.total_slots, Some(2));
    assert_eq!(stored.busy_slots, Some(1));
    assert_eq!(stored.discovered_at, 40.0);
}

#[test]
fn root_schema_retries_transient_failures_without_reasoning_probes_for_hy_mt2() {
    let model = "hunyuan-hy-mt2-1-8b";
    let cfg = crate::config::defaults();
    fake_http(
        vec![
            ("/v1/chat/completions", "429 Too Many Requests", json!({})),
            ("/v1/chat/completions", "503 Service Unavailable", json!({})),
            (
                "/v1/chat/completions",
                "200 OK",
                completion(8, r#"["OK"]"#, None, "stop"),
            ),
            ("/v1/chat/completions", "400 Bad Request", json!({})),
            ("/v1/chat/completions", "400 Bad Request", json!({})),
            (
                "/v1/chat/completions",
                "200 OK",
                completion(8, r#"{"a":"ok"}"#, None, "stop"),
            ),
        ],
        |target| {
            let sample = Profile {
                base: format!("http://{target}"),
                model: model.into(),
                // Recover a legacy verdict which may have come from a timeout.
                verified: Map::from_iter([("root_schema".into(), json!(false))]),
                ..Profile::default()
            };
            let mut profile = sample.clone();
            for _ in 0..2 {
                endpoint::verify_profile(&mut profile, "", &cfg, &mut |_| {});
                assert_eq!(profile.verified, sample.verified);
                assert!(profile.json_mode.is_none());
            }
            for _ in 0..2 {
                endpoint::verify_profile(&mut profile, "", &cfg, &mut |_| {});
            }
            assert_eq!(profile.json_mode.as_deref(), Some("root_schema"));
            assert!(!profile.measured_reasoning());

            let mut rejected = sample;
            for _ in 0..2 {
                endpoint::verify_profile(&mut rejected, "", &cfg, &mut |_| {});
            }
            assert_eq!(rejected.json_mode.as_deref(), Some("json_object"));
            assert_eq!(rejected.verified["root_schema_checked"], false);
            assert_eq!(rejected.verified["response_format:json_schema"], false);
            assert_eq!(rejected.verified["response_format:json_object"], true);
            assert!(!rejected.measured_reasoning());
        },
    );
}

#[test]
fn endpoint_negotiates_and_reloads_capabilities() {
    use crate::llm::backend::Backend;
    use crate::llm::StructuredOutput;

    fake_http(
        vec![
            ("/api/version", "404 Not Found", json!({})),
            ("/props", "200 OK", json!({"n_ctx": 16384})),
            (
                "/v1/models",
                "200 OK",
                json!({"data": [{
                    "id": "alpha", "capabilities": {
                        "streaming": true, "chat_template_kwargs": true, "honours_sampling": false
                    }
                }]}),
            ),
            (
                "/slots",
                "200 OK",
                json!([{"id":0, "is_processing":false}, {"id":1, "status":"busy"}]),
            ),
            (
                "/v1/chat/completions",
                "200 OK",
                completion(8, "Direct", None, "stop"),
            ),
            (
                "/v1/chat/completions",
                "400 Bad Request",
                json!({"error": "schema unsupported"}),
            ),
            (
                "/v1/chat/completions",
                "200 OK",
                completion(8, r#"{"a":"ok"}"#, None, "stop"),
            ),
        ],
        |target| {
            let mut profile = probe(&format!("http://{target}"), "", &mut |_| {});
            profile.model = "alpha".into();
            verify_knobs(&mut profile, "", 15, false, true, &mut |_| {});
            let json = profile.to_value();
            let mut cached = Profile::from_value(&json);
            let backend = EndpointBackend::default();
            let mut cfg = crate::config::defaults();
            cfg.insert("parallel_requests".into(), json!(5));
            let caps = backend.capabilities(&cached, &cfg);
            assert_eq!(caps.output, StructuredOutput::JsonObject);
            assert_eq!(caps.judgment, None);
            assert!(caps.template_options && caps.batch_of_lines);
            assert_eq!(cached.total_slots, Some(2));
            assert_eq!(cached.busy_slots, Some(1));
            assert_eq!(caps.max_parallel_requests, 5);
            assert_eq!(caps.context_window, Some(8192));
            assert_eq!(caps.streaming, Some(true));
            assert_eq!(caps.sampling, Some(false));
            assert_eq!(cached.verified["response_format:json_schema"], false);
            assert_eq!(cached.verified["response_format:json_object"], true);

            let mut body = json!({"response_format": {"type":"json_object"}});
            assert!(backend.demote_rejected_knobs(&mut cached, &mut body, true));
            assert_eq!(body, json!({}));
            assert_eq!(
                backend.capabilities(&cached, &cfg).output,
                StructuredOutput::Plain
            );
        },
    );
}

#[test]
fn slot_probe_requires_llama_slot_objects() {
    assert_eq!(endpoint::slot_usage(&json!([{}, {}])), None);
    assert_eq!(
        endpoint::slot_usage(&json!([{"id":0,"status":"unrelated"}])),
        None
    );
    assert_eq!(
        endpoint::slot_usage(&json!([
            {"id":0, "is_processing":false}, {"id":0, "is_processing":true}
        ])),
        None
    );
    fake_http(
        vec![
            ("/api/version", "404 Not Found", json!({})),
            ("/props", "404 Not Found", json!({})),
            ("/v1/models", "200 OK", json!({"data":[{"id":"alpha"}]})),
            ("/server_info", "200 OK", json!({"max_model_len":8192})),
        ],
        |target| {
            let profile = probe(&format!("http://{target}"), "", &mut |_| {});
            assert_eq!(profile.dialect, "openai");
            assert_eq!(profile.n_ctx, Some(8192));
            assert_eq!(profile.total_slots, None);
        },
    );
}

/// The number that decides how long a run takes: nine-tenths of a reasoning
/// model's tokens never reach the screen. Measured on one gateway — `OK` after
/// 93 characters of deliberation for the trivial prompt the old probe used,
/// and the same model writing thousands of reasoning tokens for a real batch.
#[test]
fn reasoning_is_measured_as_a_ratio_not_a_shape() {
    // The shape that fooled the old probe: a trivial prompt answered in 28
    // tokens, of which 93 characters were private reasoning.
    let ok_probe = completion(28, "OK", Some("We need reply with exactly OK then"), "stop");
    assert!(
        measure_reasoning(&ok_probe).thinks(),
        "a reasoning field is the server admitting it"
    );
    // The same model on a translation prompt: 1 333 tokens for 334 characters
    // of answer.
    let real = completion(1333, &"x".repeat(334), None, "stop");
    assert!(measure_reasoning(&real).thinks());
    // A direct answer: 111 tokens, 334 characters — the tokens went on the
    // answer, so nothing is being paid for twice.
    let direct = completion(111, &"x".repeat(334), None, "stop");
    assert!(
        !measure_reasoning(&direct).thinks(),
        "{:?}",
        measure_reasoning(&direct)
    );
    // The default model's real probe numbers: 18 tokens for 51 characters.
    let fast = completion(18, &"x".repeat(51), None, "stop");
    assert!(!measure_reasoning(&fast).thinks());
    // A short answer that is genuinely short, not a model that thinks.
    assert!(!measure_reasoning(&completion(6, "OK", None, "stop")).thinks());
    assert!(!measure_reasoning(&completion(6, "OK", Some(""), "stop")).thinks());
    // Out of budget with nothing visible: thinking ate it.
    assert!(measure_reasoning(&completion(512, "", None, "length")).thinks());
    // No choice at all is "cannot tell", and must never read as "does not think".
    assert!(measure_reasoning(&json!({"error": "boom"})).thinks());
}

/// The shipped default outranks the heuristic score, because the score weighs
/// sizes and slots and cannot weigh whether a model pays to deliberate.
#[test]
fn the_default_model_wins_where_it_is_served() {
    let mut prof = Profile {
        base: "http://h:1".into(),
        // The other name is the one the score would pick: right in the sweet
        // spot on size, and loaded.
        model_names: vec!["sweet-spot-model".into(), DEFAULT_MODEL.into()],
        model_sizes: Map::from_iter([
            ("sweet-spot-model".to_string(), json!(8e9)),
            (DEFAULT_MODEL.to_string(), json!(60e9)),
        ]),
        loaded_names: vec!["sweet-spot-model".into()],
        ..Default::default()
    };
    assert_eq!(pick_model(&prof, ""), DEFAULT_MODEL);
    // A name a person typed still wins where the endpoint serves it.
    assert_eq!(pick_model(&prof, "sweet-spot-model"), "sweet-spot-model");
    prof.model_names = vec!["sweet-spot-model".into()];
    assert_eq!(
        pick_model(&prof, ""),
        "sweet-spot-model",
        "no default offered: score decides"
    );
}

/// A default is not a promise about somebody else's server: on an endpoint
/// that does not serve it, the tool falls back out loud rather than sending a
/// name that buys a 404 before the first string.
#[test]
fn a_default_that_is_not_served_falls_back_visibly() {
    let mut prof = Profile {
        base: "http://h:1".into(),
        model_names: vec!["only-model".into(), "other".into()],
        ..Default::default()
    };
    let mut said: Vec<String> = Vec::new();
    let got = resolve_model(&mut prof, DEFAULT_MODEL, &mut |m| said.push(m.to_string()));
    assert_ne!(got, DEFAULT_MODEL);
    assert_eq!(
        said.len(),
        1,
        "the fallback has to be said, not swallowed: {said:?}"
    );
    assert!(said[0].contains("is not served"), "{said:?}");
    assert!(
        prof.notes.iter().any(|n| n.contains("fell back")),
        "{:?}",
        prof.notes
    );
    // A name of a person's own is never second-guessed, even when the probe
    // did not see it: some servers resolve what their own list omits.
    let said = resolve_model(&mut prof, "qwen-quality", &mut |_| {});
    assert_eq!(said, "qwen-quality");
    // Nothing configured: the plain pick, with no note about a default.
    assert!(!pick_model(&prof, "").is_empty());
}

#[test]
fn saving_a_stale_profile_keeps_the_single_line_cap_rejection() {
    let dir = crate::platform::tests::TestDir::new();
    let path = dir.0.join("providers.json");
    let stale = Profile {
        base: "http://endpoint".into(),
        model: "m".into(),
        ..Profile::default()
    };
    let mut rejected = stale.clone();
    rejected
        .verified
        .insert(EXTERNAL_SINGLE_CAP_VERDICT.into(), Value::Bool(false));
    store_profile_at(&path, &rejected).unwrap();
    store_profile_at(&path, &stale).unwrap();
    let saved = profile_in(&load_store_at(&path).unwrap(), &stale.base, &stale.model).unwrap();
    assert_eq!(saved.verified[EXTERNAL_SINGLE_CAP_VERDICT], false);
}

#[test]
fn provider_registry_stamps_legacy_profiles_and_rejects_future_files() {
    let dir = std::env::temp_dir().join(format!("rpgt-providers-version-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("providers.json");
    let legacy_key = "http://legacy|m";
    let legacy_profile = json!({"base": "http://legacy", "model": "m", "thinking": true});
    std::fs::write(&path, json!({legacy_key: legacy_profile}).to_string()).unwrap();
    let legacy = load_store_at(&path).unwrap();
    assert_eq!(
        profile_in(&legacy, "http://legacy", "m").unwrap().model,
        "m"
    );
    assert_eq!(verdicts_in(&legacy, "http://legacy"), [("m".into(), None)]);

    let current = Profile {
        base: "http://current".into(),
        model: "m".into(),
        thinking: Some(true),
        ..Profile::default()
    };
    store_profile_at(&path, &current).unwrap();
    let mut disk = crate::config::read_object(&path).unwrap().unwrap();
    assert_eq!(disk["providers_version"], 1);
    assert_eq!(disk[legacy_key], legacy_profile);
    let loaded = load_store_at(&path).unwrap();
    assert_eq!(
        profile_in(&loaded, "http://current", "m").unwrap().thinking,
        Some(true)
    );

    disk.insert("providers_version".into(), 2.into());
    let future = serde_json::to_vec(&disk).unwrap();
    std::fs::write(&path, &future).unwrap();
    assert!(load_store_at(&path)
        .unwrap_err()
        .to_string()
        .contains("version 2 (supports 1 through 1)"));
    assert!(store_profile_at(&path, &current)
        .unwrap_err()
        .to_string()
        .contains("version 2"));
    assert_eq!(std::fs::read(&path).unwrap(), future);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The picker's list is what was measured at one address, so it must not leak to
/// another: `gemma-4-26b-translate` on a gateway says nothing about the same
/// alias name on someone's laptop box.
#[test]
fn the_menu_reads_one_endpoint_only() {
    let mut store = Map::new();
    store.insert(
            "http://gw|slow-thinker".into(),
            json!({"model_names": ["slow-thinker", "fast-plain"], "thinking": true, "verdict_version": VERDICT_VERSION}),
        );
    store.insert(
            "http://gw|fast-plain".into(),
            json!({"model_names": ["fast-plain"], "thinking": false, "verdict_version": VERDICT_VERSION}),
        );
    store.insert(
        "http://other|elsewhere".into(),
        json!({"model_names": ["elsewhere"]}),
    );

    // Sorted and deduped: two profiles of one endpoint both carry `fast-plain`.
    assert_eq!(
        models_in(&store, "http://gw/"),
        ["fast-plain", "slow-thinker"]
    );
    assert_eq!(
        verdicts_in(&store, "http://gw"),
        vec![
            ("fast-plain".to_string(), Some(false)),
            ("slow-thinker".to_string(), Some(true)),
        ]
    );
    // Probed but inconclusive is recorded as `None`; never probed is no entry at
    // all. The menu has to be able to tell those apart.
    assert_eq!(
        verdicts_in(&store, "http://other"),
        vec![("elsewhere".to_string(), None)]
    );
    assert!(models_in(&store, "http://nowhere").is_empty());
}

/// A verdict is only as good as the question that produced it. The first reasoning
/// probe asked for "exactly: OK" and so recorded "does not think" about aliases
/// that spend most of their output thinking — and the Settings menu would have
/// gone on advertising that as a measured fact.
#[test]
fn an_old_reasoning_verdict_is_not_a_verdict() {
    let old = Profile::from_value(&json!({
        "base": "http://gw", "model": "m", "thinking": false,
        "think_knob": {"thinking_effort": "off"},
        "verified": {"think_off:{\"thinking_effort\":\"off\"}": true, "json_object": true},
    }));
    assert_eq!(
        old.thinking, None,
        "the stale claim is dropped, not trusted"
    );
    assert!(
        old.think_knob.is_none(),
        "and so is the knob 'verified' alongside it"
    );
    assert!(!old
        .verified
        .contains_key("think_off:{\"thinking_effort\":\"off\"}"));
    assert_eq!(
        old.verified.get("json_object"),
        Some(&json!(true)),
        "which grammar a server accepts was measured the same way then as now"
    );
    assert!(
        !old.measured_reasoning(),
        "so the reasoning probe gets to run once more"
    );

    // Measured, and inconclusive, is a different thing from never measured: it
    // must not be re-asked on every run, or a slow alias never translates a batch.
    let fresh = Profile::from_value(&json!({
        "base": "http://gw", "model": "m", "thinking": null,
        "verdict_version": VERDICT_VERSION,
        "verified": {"reason_probe": VERDICT_VERSION, "json_object": true},
        "notes": ["could not measure thinking: the probe did not answer within 90 s"],
    }));
    assert_eq!(fresh.thinking, None);
    assert!(fresh.measured_reasoning());
}

#[test]
fn version_two_reasoning_verdict_is_remeasured() {
    let old = Profile::from_value(&json!({
        "verdict_version": 2,
        "thinking": true,
        "verified": {"reason_probe": 2},
    }));
    assert_eq!(old.thinking, None);
    assert!(!old.measured_reasoning());
}

#[test]
fn managed_requests_reuse_loopback_tcp_connections() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let server_accepted = Arc::clone(&accepted);
    let server_stop = Arc::clone(&stop);
    let server = std::thread::spawn(move || {
        let mut handlers = Vec::new();
        while !server_stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((stream, _)) => {
                    server_accepted.fetch_add(1, Ordering::SeqCst);
                    stream.set_nonblocking(false).unwrap();
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    handlers.push(std::thread::spawn(move || {
                            let mut reader = BufReader::new(stream.try_clone().unwrap());
                            let mut writer = stream;
                            loop {
                                let mut line = String::new();
                                match reader.read_line(&mut line) {
                                    Ok(0) | Err(_) => break,
                                    Ok(_) => {}
                                }
                                let mut content_length = 0usize;
                                loop {
                                    let mut header = String::new();
                                    match reader.read_line(&mut header) {
                                        Ok(0) | Err(_) => return,
                                        Ok(_) => {}
                                    }
                                    if header == "\r\n" || header == "\n" {
                                        break;
                                    }
                                    if let Some((k, v)) = header.split_once(':') {
                                        if k.eq_ignore_ascii_case("content-length") {
                                            content_length = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                                let mut body = vec![0u8; content_length];
                                if reader.read_exact(&mut body).is_err() {
                                    break;
                                }
                                let resp_body = r#"{"ok":true}"#;
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}",
                                    resp_body.len(),
                                    resp_body
                                );
                                if writer.write_all(resp.as_bytes()).is_err() {
                                    break;
                                }
                                let _ = writer.flush();
                            }
                        }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
        for h in handlers {
            let _ = h.join();
        }
    });

    let url = format!("http://{addr}/v1/chat/completions");
    for i in 0..20 {
        // Alternate two distinct per-call timeouts (like /tokenize vs /v1/chat/completions).
        let timeout = if i % 2 == 0 { 30 } else { 300 };
        let res = request_managed(&url, &json!({"n": i}), timeout).unwrap();
        assert_eq!(res.status, 200);
    }
    stop.store(true, Ordering::Release);
    let _ = server.join();
    let conns = accepted.load(Ordering::SeqCst);
    assert!(
        conns <= 2,
        "20 sequential managed requests opened {conns} TCP connections (expected <= 2)"
    );
}

#[test]
fn managed_agent_sets_connect_timeout_only() {
    let cfg = managed_agent().config();
    assert!(cfg.proxy().is_none());
    assert_eq!(cfg.max_redirects(), 0);
    assert_eq!(cfg.timeouts().connect, Some(Duration::from_secs(5)));
    assert_eq!(cfg.timeouts().global, None);
    assert_eq!(cfg.timeout_per_read(), None);
}

#[test]
fn agent_for_sets_connect_timeout_and_keys_cache_by_loopback() {
    let remote_30 = agent_for(30, false);
    let cfg = remote_30.config();
    assert_eq!(cfg.timeouts().global, Some(Duration::from_secs(30)));
    assert_eq!(cfg.timeouts().connect, Some(Duration::from_secs(10)));
    assert_eq!(cfg.timeout_per_read(), None);

    let short = agent_for(3, false);
    assert_eq!(
        short.config().timeouts().global,
        Some(Duration::from_secs(3))
    );
    assert_eq!(
        short.config().timeouts().connect,
        Some(Duration::from_secs(3))
    );

    let local_30 = agent_for(30, true);
    assert!(local_30.config().proxy().is_none());
    assert_eq!(
        local_30.config().timeouts().global,
        Some(Duration::from_secs(30))
    );
    assert_eq!(
        local_30.config().timeouts().connect,
        Some(Duration::from_secs(10))
    );
    assert_eq!(local_30.config().timeout_per_read(), None);
}

#[test]
fn loopback_endpoint_skips_dead_http_proxy() {
    use std::net::TcpListener;
    use std::process::Command;

    const CHILD_MARKER: &str = "RPGT_TEST_DEAD_PROXY_CHILD";

    if std::env::var_os(CHILD_MARKER).is_some() {
        assert!(
            agent_for(5, false).config().proxy().is_some(),
            "remote agent should honour HTTP_PROXY"
        );
        assert!(
            agent_for(5, true).config().proxy().is_none(),
            "loopback agent must bypass HTTP_PROXY"
        );
        fake_http(
            vec![("/v1/models", "200 OK", json!({"data": []}))],
            |addr| {
                let url = format!("http://{addr}/v1/models");
                let resp = request("GET", &url, &[], None, 5).unwrap();
                assert_eq!(resp.status, 200);
            },
        );
        return;
    }

    // Bind and immediately drop a port so the proxy address refuses connections.
    let dead_port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dead_proxy = format!("http://127.0.0.1:{dead_port}");

    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "provider::tests::loopback_endpoint_skips_dead_http_proxy",
            "--nocapture",
        ])
        .env(CHILD_MARKER, "1")
        .env("HTTP_PROXY", &dead_proxy)
        .env("http_proxy", &dead_proxy)
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "dead-proxy child test failed ({}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
