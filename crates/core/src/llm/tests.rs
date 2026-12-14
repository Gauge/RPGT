use super::backend::BackendRequest;
use super::decode::plain_answer;
use super::requests::thinking_level_knob;
use super::wire::{clip, take_note};
use super::*;
use crate::provider::{self, EndpointBackend};
use crate::runtime::RequestAnswer;
use serde_json::json;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// A local server that answers every chat request with `reply` and
/// records the request bodies.
fn recording_server(reply: &'static str) -> (String, Arc<std::sync::Mutex<Vec<Value>>>) {
    sequence_server(vec![reply])
}

/// A server that answers chat requests with `replies` in order, then
/// repeats the last, recording every request body.
fn sequence_server(replies: Vec<&'static str>) -> (String, Arc<std::sync::Mutex<Vec<Value>>>) {
    capture_server(replies, |body| serde_json::from_slice(body).unwrap())
}

fn capture_server<T: Send + 'static>(
    replies: Vec<&'static str>,
    capture: impl Fn(&[u8]) -> T + Send + 'static,
) -> (String, Arc<std::sync::Mutex<Vec<T>>>) {
    capture_server_with(
        replies,
        capture,
        |reply| json!({"choices": [{"message": {"content": reply}, "finish_reason": "stop"}]}),
    )
}

fn capture_server_with<T: Send + 'static>(
    replies: Vec<&'static str>,
    capture: impl Fn(&[u8]) -> T + Send + 'static,
    respond: impl Fn(&str) -> Value + Send + Sync + 'static,
) -> (String, Arc<std::sync::Mutex<Vec<T>>>) {
    capture_server_with_status(replies, capture, move |reply| (200, respond(reply)))
}

fn capture_server_with_status<T: Send + 'static>(
    replies: Vec<&'static str>,
    capture: impl Fn(&[u8]) -> T + Send + 'static,
    respond: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static,
) -> (String, Arc<std::sync::Mutex<Vec<T>>>) {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let respond = Arc::new(respond);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = ready_tx.send(());
        let mut reply_index = 0;
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut input = BufReader::new(&stream);
            let mut request = String::new();
            if !matches!(input.read_line(&mut request), Ok(n) if n > 0) {
                continue;
            }
            let mut length = 0;
            loop {
                let mut line = String::new();
                match input.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line == "\r\n" => break,
                    Ok(_) => {
                        if let Some(value) =
                            line.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            length = value.trim().parse().unwrap();
                        }
                    }
                }
            }
            let mut body = vec![0; length];
            if input.read_exact(&mut body).is_err() {
                continue;
            }
            if request.starts_with("POST /tokenize") {
                let response = json!({"tokens": [1, 2, 3]}).to_string();
                let _ = write!(
                        stream,
                        "HTTP/1.1 200 Reply\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    );
                continue;
            }
            record.lock().unwrap().push(capture(&body));
            let reply = replies[reply_index.min(replies.len() - 1)];
            reply_index += 1;
            let respond = Arc::clone(&respond);
            std::thread::spawn(move || {
                let (status, response) = respond(reply);
                let response = response.to_string();
                let _ = write!(
                        stream,
                        "HTTP/1.1 {status} Reply\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    );
            });
        }
    });
    let _ = ready_rx.recv();
    (base, seen)
}

#[test]
fn stop_prevents_an_http_retry_after_an_in_flight_failure() {
    let ctl = crate::pipeline::Ctl::silent();
    let cancel = ctl.cancel_trigger();
    let (base, calls) = capture_server_with_status(
        vec!["failure", r#"["Open the door."]"#],
        |_| (),
        move |reply| {
            if reply == "failure" {
                cancel();
                (503, json!({"error": "Unavailable"}))
            } else {
                (200, json!({"choices": [{"message": {"content": reply}}]}))
            }
        },
    );
    let _progress = RateLimitProgress::install(&ctl);
    let err = endpoint_fixture(base)
        .translate_batch(
            &["扉を開けて。".into()],
            "Japanese",
            "English",
            None,
            &[],
            &[],
            0,
        )
        .unwrap_err();
    assert!(err.to_string().contains("cancelled"), "{err:#}");
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[test]
fn large_usage_values_saturate_request_and_worker_measurements() {
    let (base, _) = capture_server_with(
        vec![r#"["Open the door."]"#],
        |_| (),
        |reply| {
            json!({
                "choices": [{"message": {"content": reply}, "finish_reason": "stop"}],
                "usage": {
                    "prompt_tokens": u64::MAX,
                    "prompt_tokens_details": {"cached_tokens": u64::MAX},
                    "completion_tokens": u64::MAX,
                    "total_tokens": u64::MAX
                }
            })
        },
    );
    let llm = endpoint_fixture(base);
    llm.start_measurement();
    for _ in 0..2 {
        let worker = llm.batch_worker(None);
        for _ in 0..2 {
            let reply = worker
                .translate_batch(
                    &["扉を開けて。".into()],
                    "Japanese",
                    "English",
                    None,
                    &[],
                    &[],
                    0,
                )
                .unwrap();
            assert_eq!(reply, ["Open the door."]);
        }
        assert_eq!(
            worker.measurements.borrow().as_ref().unwrap().total_tokens,
            u64::MAX
        );
        llm.absorb_worker(&worker);
    }
    let sum = llm.take_measurement().unwrap();
    assert_eq!(sum.prompt_tokens, u64::MAX);
    assert_eq!(sum.cached_prompt_tokens, u64::MAX);
    assert_eq!(sum.completion_tokens, u64::MAX);
}

#[test]
fn external_single_line_replays_rejected_limits_and_remembers_them() {
    for (status, message) in [
        (400, "Unsupported parameter: max_tokens"),
        (422, "max_tokens must be at most 4096"),
    ] {
        let (base, seen) = capture_server_with_status(
            vec!["Reject", "Answer", "Next answer"],
            |body| serde_json::from_slice::<Value>(body).unwrap(),
            move |reply| {
                if reply == "Reject" {
                    (status, json!({"error": {"message": message}}))
                } else {
                    (
                        200,
                        json!({"choices": [{"message": {"content": reply}, "finish_reason": "stop"}]}),
                    )
                }
            },
        );
        let llm = Llm::from_backend(
            &crate::config::defaults(),
            Profile {
                base,
                model: "fixture".into(),
                ..Profile::default()
            },
            None,
            Box::new(EndpointBackend::external_fixture()),
        )
        .unwrap();
        let worker = llm.batch_worker(None);
        assert_eq!(
            worker
                .translate_single("Source", "English", "French", None)
                .as_deref(),
            Some("Answer")
        );
        assert_eq!(
            llm.translate_single("Next source", "English", "French", None)
                .as_deref(),
            Some("Next answer")
        );
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 3);
        let mut capped = requests[0].clone();
        assert_eq!(
            capped.as_object_mut().unwrap().remove("max_tokens"),
            Some(json!(8_000))
        );
        assert_eq!(capped, requests[1]);
        assert!(requests[2].get("max_tokens").is_none());
    }
}

#[test]
fn endpoint_single_line_discards_truncated_content() {
    let (base, seen) = capture_server_with(
        vec!["Partial answer"],
        |body| serde_json::from_slice::<Value>(body).unwrap(),
        |reply| json!({"choices": [{"message": {"content": reply}, "finish_reason": "length"}]}),
    );
    let llm = endpoint_fixture(base);
    assert!(llm
        .translate_single("Source", "English", "French", None)
        .is_none());
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn external_single_line_discards_content_cut_off_at_the_cap() {
    let (base, seen) = capture_server_with(
        vec!["Partial answer"],
        |body| serde_json::from_slice::<Value>(body).unwrap(),
        |reply| {
            json!({"choices": [{"message": {"content": reply}, "finish_reason": "length"}],
                           "usage": {"completion_tokens": 8000}})
        },
    );
    let llm = Llm::from_backend(
        &crate::config::defaults(),
        Profile {
            base,
            model: "fixture".into(),
            ..Profile::default()
        },
        None,
        Box::new(EndpointBackend::external_fixture()),
    )
    .unwrap();
    assert!(llm
        .translate_single("Source", "English", "French", None)
        .is_none());
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["max_tokens"], 8_000);
}

#[derive(Clone)]
struct ShortTimeoutEndpoint {
    inner: EndpointBackend,
    timeout: Duration,
}

impl backend::Backend for ShortTimeoutEndpoint {
    fn capabilities(&self, profile: &Profile, cfg: &Settings) -> backend::BackendCaps {
        self.inner.capabilities(profile, cfg)
    }

    fn require_array_schema(&self) -> bool {
        self.inner.require_array_schema()
    }

    fn fork(&self) -> Box<dyn backend::Backend> {
        Box::new(self.clone())
    }

    fn request_address(&self, profile: &Profile) -> String {
        self.inner.request_address(profile)
    }

    fn translate(
        &self,
        profile: &Profile,
        request: backend::BackendRequest<'_>,
        _timeout: u64,
    ) -> Result<backend::BackendResponse> {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(self.timeout))
            .http_status_as_error(false)
            .proxy(None)
            .build()
            .into();
        let mut resp = agent
            .post(&self.request_address(profile))
            .send_json(request.body)?;
        let status = resp.status().as_u16();
        let raw = resp.body_mut().read_to_string()?;
        Ok(backend::BackendResponse {
            status,
            raw,
            retry_after: None,
            answer: None,
        })
    }
}

fn short_timeout_fixture(base: String, timeout: Duration) -> Llm {
    let mut llm = Llm::from_backend(
        &crate::config::defaults(),
        Profile {
            base,
            model: "fixture".into(),
            ..Profile::default()
        },
        None,
        Box::new(ShortTimeoutEndpoint {
            inner: EndpointBackend::default(),
            timeout,
        }),
    )
    .unwrap();
    llm.test_retry_backoff = Some(Duration::from_millis(10));
    llm
}

#[test]
fn endpoint_single_line_retries_a_persistent_timeout_once() {
    let (base, seen) = capture_server_with(
        vec!["Answer"],
        |body| serde_json::from_slice::<Value>(body).unwrap(),
        |reply| {
            std::thread::sleep(Duration::from_millis(250));
            json!({"choices": [{"message": {"content": reply}, "finish_reason": "stop"}]})
        },
    );
    let llm = short_timeout_fixture(base, Duration::from_millis(100));
    assert!(llm
        .translate_single("Source", "English", "French", None)
        .is_none());
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn endpoint_single_line_recovers_when_the_model_finishes_loading() {
    let (base, seen) = capture_server_with(
        vec!["Loading", "Answer"],
        |body| serde_json::from_slice::<Value>(body).unwrap(),
        |reply| {
            if reply == "Loading" {
                std::thread::sleep(Duration::from_millis(250));
            }
            json!({"choices": [{"message": {"content": reply}, "finish_reason": "stop"}]})
        },
    );
    let llm = short_timeout_fixture(base, Duration::from_millis(100));
    assert_eq!(
        llm.translate_single("Source", "English", "French", None)
            .as_deref(),
        Some("Answer")
    );
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests
        .iter()
        .all(|request| request.get("max_tokens").is_none()));
}

fn endpoint_fixture(base: String) -> Llm {
    Llm::from_backend(
        &crate::config::defaults(),
        Profile {
            base,
            model: "fixture".into(),
            ..Profile::default()
        },
        None,
        Box::new(EndpointBackend::default()),
    )
    .unwrap()
}

#[test]
fn endpoint_settings_apply_to_unmatched_models_and_only_transport_to_catalogue_models() {
    let mut cfg = crate::config::defaults();
    cfg.connection.timeout = Some(47);
    cfg.translation.parallel_requests = Some(7);
    cfg.translation.batch_strings = Some(91);
    cfg.translation.batch_chars = Some(9001);
    cfg.translation.temperature = Some(1.9);
    cfg.translation.max_tokens = Some(17);
    cfg.translation.no_thinking = Some(true);
    cfg.translation.thinking_effort = Some("low".into());
    let profile = Profile {
        think_knob: Some(json!({"reasoning_effort":"none"})),
        ..Profile::default()
    };
    let create = |prompt| {
        Llm::from_backend(
            &cfg,
            profile.clone(),
            prompt,
            Box::new(EndpointBackend::default()),
        )
        .unwrap()
    };
    let generic = create(None);
    let prompt = crate::runtime::prompt_profile("index-translate-2b").unwrap();
    let catalogue = create(Some(prompt));
    for client in [&generic, &catalogue] {
        assert_eq!(client.timeout, 47);
        assert_eq!(client.capabilities().max_parallel_requests, 7);
    }
    assert_eq!(generic.batch_limits(), (91, 9001));
    assert_eq!(
        catalogue.batch_limits(),
        (prompt.batch_strings, prompt.batch_chars)
    );
    let generic_body =
        generic.chat_body("", "sample", None, None, "review", None, ReplyFormat::Plain);
    assert_eq!(generic_body["temperature"], 1.9);
    assert_eq!(generic_body["max_tokens"], 17);
    assert_eq!(generic_body["reasoning_effort"], "none");
    assert_eq!(generic.stage_effort("translate"), "low");
    let catalogue_review =
        catalogue.chat_body("", "sample", None, None, "review", None, ReplyFormat::Plain);
    assert!(catalogue_review.get("max_tokens").is_none());
    assert_eq!(catalogue_review["reasoning_effort"], "none");
    let catalogue_body = catalogue.chat_body(
        "",
        "sample",
        None,
        None,
        "translate",
        Some("high"),
        ReplyFormat::Batch(1),
    );
    assert_eq!(catalogue_body["temperature"], prompt.sampling.temperature);
    assert_eq!(catalogue_body["top_p"], prompt.sampling.top_p);
    assert_eq!(catalogue_body["top_k"], prompt.sampling.top_k);
    assert_eq!(catalogue_body["reasoning_effort"], "none");
}

#[test]
fn request_layout_wire_goldens() {
    let expected = include_str!("../../../../tests/request-layout.golden");
    let known: std::collections::HashSet<_> = expected
        .lines()
        .filter_map(|line| line.split_once(' ').map(|(id, _)| id))
        .collect();
    let mut profiles = crate::runtime::parse_prompt_profiles(include_str!(
        "../../../../catalogue/prompt-profiles.json"
    ))
    .unwrap();
    profiles.extend(
        crate::runtime::parse_prompt_profiles(include_str!(
            "../../../../bench/prompt-profiles.json"
        ))
        .unwrap()
        .into_iter()
        .filter(|profile| known.contains(profile.id.as_str())),
    );
    let profiles = profiles
        .into_iter()
        .filter(|profile| profile.layout.server == crate::runtime::RequestServer::LlamaCpp)
        .map(|profile| {
            let profile: &'static PromptProfile = Box::leak(Box::new(profile));
            (profile.id.as_str(), Some(profile))
        })
        .chain(
            [
                "generic-untested",
                "generic-untested-template",
                "generic-untested-budget",
            ]
            .map(|id| (id, Some(crate::runtime::prompt_profile(id).unwrap()))),
        )
        .chain([("endpoint", None), ("endpoint-json-schema", None)]);
    let cfg = crate::config::defaults();
    let mut snapshots = String::new();
    for (id, profile) in profiles {
        let plain = profile.is_some_and(|p| p.layout.answer == RequestAnswer::Plain);
        let (base, seen) = capture_server(
            if plain {
                vec![
                    "Hello §1§",
                    "Hello §1§",
                    "A better answer §1§",
                    "A different answer §1§",
                    r#"{"best":1,"reason":"Clearer"}"#,
                    r#"{"pronouns":"they","confidence":1}"#,
                    "Do not wake the guard.",
                    "Walk past the §1§blue mark§2§.",
                ]
            } else {
                vec![
                    r#"["Hello §1§","Goodbye"]"#,
                    "Hello §1§",
                    "A better answer §1§",
                    "A different answer §1§",
                    r#"{"best":1,"reason":"Clearer"}"#,
                    r#"{"pronouns":"they","confidence":1}"#,
                    r#"["No despiertes al guardia.","Pasa la §1§marca azul§2§."]"#,
                ]
            },
            |raw| String::from_utf8(raw.to_vec()).unwrap(),
        );
        let model = "fixture";
        let llm = match profile {
            Some(profile) => {
                Llm::with_prompt_profile(&cfg, &base, model, profile, &mut |_| {}).unwrap()
            }
            None => Llm::from_backend(
                &cfg,
                Profile {
                    base: base.clone(),
                    model: model.into(),
                    json_mode: (id == "endpoint-json-schema").then(|| "json_schema".into()),
                    ..Profile::default()
                },
                None,
                Box::new(EndpointBackend::external_fixture()),
            )
            .unwrap(),
        };
        let mut snapshot = |kind: &str| {
            use std::fmt::Write;
            for body in seen.lock().unwrap().drain(..) {
                writeln!(snapshots, "{id} {kind} {body}").unwrap();
            }
        };
        let rows = ["こんにちは §1§".into(), "さようなら".into()];
        let width = if plain { 1 } else { 2 };
        llm.translate_scene(
            &rows[..width],
            "Japanese",
            "English",
            Some(&["before: 前の行".into(), "after: 次の行".into()]),
            &[
                ("こんにちは".into(), "Hello".into()),
                ("勇者".into(), String::new()),
            ],
            &[("前の行".into(), "Earlier line".into())],
            ScenePrompt {
                speakers: &[Some("Guide".into()), None][..width],
                characters: &["Guide (they/them)".into()],
                shown: &[Some("battle log (Scene_Battle)".into()), None][..width],
                exchanges: &[],
            },
            0,
        )
        .unwrap();
        snapshot("translate");
        assert!(
            llm.translate_single(
                r"こんにちは \N[1]",
                "Japanese",
                "English",
                Some("before: 前の行")
            )
            .is_some(),
            "{id}"
        );
        snapshot("single");
        for temperature in llm.request_layout().improve_temperatures() {
            if llm.native_improve() {
                llm.improve_native(
                    "こんにちは §1§",
                    "Japanese",
                    "English",
                    "before: 前の行",
                    temperature,
                )
                .unwrap();
            } else {
                llm.improve_chat(
                    &crate::improve::golden_candidate_messages(
                        llm.request_layout(),
                        "こんにちは §1§",
                    ),
                    temperature,
                    "stage improve candidates",
                    None,
                )
                .unwrap();
            }
        }
        snapshot("improve");
        if llm.supports_improve_judgment() {
            crate::improve::judge_request(
                &llm,
                "こんにちは",
                "Hi",
                &["Hello"],
                &json!({"speaker":{"target_name":"Guide"}}),
            )
            .unwrap();
            snapshot("judge");
        }
        capture_character_request(&llm);
        snapshot("character");
        if profile.is_some() {
            let (passed, details) =
                llm.preflight(if plain { "English" } else { "Spanish" }, &mut |_| {});
            assert!(passed, "{id}: {details:?}");
            snapshot("preflight");
        } else {
            let samples = crate::runtime::preflight_samples("english").unwrap();
            let masked: Vec<_> = samples
                .iter()
                .map(|sample| crate::codes::mask_codes(sample).0)
                .collect();
            use std::fmt::Write;
            writeln!(
                snapshots,
                "{id} preflight-ping {}",
                provider::endpoint_preflight_ping(model)
            )
            .unwrap();
            writeln!(
                snapshots,
                "{id} preflight {}",
                provider::endpoint_preflight_translation(model, "English", &masked)
            )
            .unwrap();
        }
    }
    assert_eq!(snapshots.lines().count(), expected.lines().count());
    for (actual, expected) in snapshots.lines().zip(expected.lines()) {
        assert_eq!(actual, expected);
    }
}

include!("request_recovery_goldens.rs");

fn capture_character_request(llm: &Llm) {
    llm.character_pronouns(&json!({"character":"Guide"}))
        .unwrap();
}

#[test]
fn recovery_and_language_wire_goldens() {
    let actual = capture_recovery_requests();
    let expected = include_str!("../../../../tests/request-recovery.golden");
    assert_eq!(actual.lines().count(), expected.lines().count());
    for (actual, expected) in actual.lines().zip(expected.lines()) {
        assert_eq!(actual, expected);
    }
    assert_eq!(actual, expected);
}

#[test]
fn native_template_profile_requires_backend_support_at_construction() {
    let prompt = crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap();
    let result = Llm::from_backend(
        &crate::config::defaults(),
        Profile::default(),
        Some(prompt),
        Box::new(EndpointBackend::default()),
    );
    let error = result.err().expect("capability mismatch");
    assert!(error.to_string().contains(&prompt.id));
    assert!(error.to_string().contains("requires chat template options"));
}

#[derive(Clone, Default)]
struct LineBackend {
    requests: Arc<std::sync::Mutex<Vec<String>>>,
    cancellation: Option<Arc<AtomicBool>>,
    started: Option<std::sync::mpsc::Sender<()>>,
}

impl Backend for LineBackend {
    fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
        BackendCaps {
            output: StructuredOutput::Plain,
            judgment: None,
            template_options: false,
            max_parallel_requests: 1,
            context_window: Some(512),
            streaming: Some(false),
            sampling: Some(false),
            batch_of_lines: false,
            conversation: false,
            tokenizer: false,
        }
    }

    fn fork(&self) -> Box<dyn Backend> {
        Box::new(self.clone())
    }

    fn bind_cancellation(&mut self, token: Arc<AtomicBool>) {
        self.cancellation = Some(token);
    }

    fn request_address(&self, _: &Profile) -> String {
        "in-process translator".into()
    }

    fn translate(
        &self,
        _: &Profile,
        request: BackendRequest<'_>,
        _: u64,
    ) -> Result<backend::BackendResponse> {
        if let Some(started) = &self.started {
            let cancellation = self.cancellation.as_ref().expect("shared stop signal");
            assert!(!cancellation.load(Ordering::Relaxed));
            started.send(()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !cancellation.load(Ordering::Relaxed) {
                assert!(Instant::now() < deadline, "no stop signal during inference");
                std::thread::park_timeout(Duration::from_millis(1));
            }
        }
        assert_eq!(request.languages, Some(("Japanese", "English")));
        assert!(request.body.get("temperature").is_none());
        let messages = request.body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1);
        let input = messages[0]["content"].as_str().unwrap();
        self.requests.lock().unwrap().push(input.into());
        let answer = match input {
            "最初" => "First",
            "次" => "Second",
            _ => panic!("unexpected input {input}"),
        };
        Ok(backend::BackendResponse {
            status: 200,
            raw: String::new(),
            retry_after: None,
            answer: Some(answer.into()),
        })
    }
}

fn line_backend_profile() -> &'static PromptProfile {
    leaked_profile(|p| {
        p["layout"]["instructions"] = json!("none");
        p["layout"]["adjacent_context"] = json!("none");
        p["layout"]["single_context"] = json!("none");
        p["layout"]["improve"] = json!("conversation");
        p.as_object_mut().unwrap().remove("request");
        p.as_object_mut().unwrap().remove("character_exchange");
        p.as_object_mut().unwrap().remove("batch_output_multiplier");
        p["single_output_guard"] = json!(false);
    })
}

#[test]
fn a_translation_only_backend_uses_existing_batch_and_single_entry_points() {
    let profile = line_backend_profile();
    let backend = LineBackend::default();
    let llm = Llm::from_backend(
        &crate::config::defaults(),
        Profile {
            model: "fixture".into(),
            ..Profile::default()
        },
        Some(profile),
        Box::new(backend.clone()),
    )
    .unwrap();
    assert_eq!(llm.batch_limits().0, 1);
    assert_eq!(llm.dispatch_width().width(), 1);
    assert!(llm.translation_only().unwrap());
    assert!(!llm.supports_improve_judgment());
    let worker = llm.batch_worker(llm.batch_cooldown());
    assert_eq!(
        worker
            .translate_batch(
                &["最初".into(), "次".into()],
                "Japanese",
                "English",
                None,
                &[],
                &[],
                0
            )
            .unwrap(),
        ["First", "Second"],
    );
    assert_eq!(
        llm.translate_single("最初", "Japanese", "English", None)
            .as_deref(),
        Some("First")
    );
    assert!(llm
        .character_pronouns(&json!({}))
        .unwrap_err()
        .to_string()
        .contains("only supports translation"));
    assert_eq!(*backend.requests.lock().unwrap(), ["最初", "次", "最初"]);
}

#[test]
fn stop_reaches_a_backend_while_its_fork_is_translating() {
    let ctl = crate::pipeline::Ctl::silent();
    let (started, running) = std::sync::mpsc::channel();
    let llm = Llm::from_backend(
        &crate::config::defaults(),
        Profile::default(),
        Some(line_backend_profile()),
        Box::new(LineBackend {
            started: Some(started),
            ..LineBackend::default()
        }),
    )
    .unwrap()
    .with_cancellation(&ctl);
    let worker = llm.batch_worker(llm.batch_cooldown());
    let round = std::thread::spawn(move || {
        worker.translate_batch(&["最初".into()], "Japanese", "English", None, &[], &[], 0)
    });
    running.recv_timeout(Duration::from_secs(5)).unwrap();
    ctl.cancel_trigger()();
    assert_eq!(round.join().unwrap().unwrap(), ["First"]);
}

#[test]
fn one_line_backend_can_attach_a_json_array_layout() {
    let llm = Llm::from_backend(
        &crate::config::defaults(),
        Profile::default(),
        None,
        Box::new(LineBackend::default()),
    )
    .unwrap();
    assert_eq!(llm.request_layout().answer, RequestAnswer::JsonArray);
    assert_eq!(llm.batch_limits().0, 1);
}

#[test]
fn profile_variant_places_adjacent_text_in_the_system_message() {
    let profile = edited_profile("gemma-4-12b", |profile| {
        profile["id"] = json!("separate-context");
        profile["layout"]["adjacent_context"] = json!("system-block");
        profile["context"]["adjacent_chars_per_string"] = json!(15);
        profile["context_budget_chars"] = json!(79);
        profile["layout"]["templates"]["batch_user"] =
            json!("Translate {count} lines from {src} to {tgt}:\n{rows}");
    });
    let (base, seen) = recording_server(r#"["First","Second"]"#);
    let llm = Llm::with_prompt_profile(
        &crate::config::defaults(),
        &base,
        "fixture",
        profile,
        &mut |_| {},
    )
    .unwrap();
    llm.translate_batch(
        &["最初".into(), "次".into()],
        "Japanese",
        "English",
        Some(&["Reference only here".into(), "Second reference here".into()]),
        &[],
        &[],
        0,
    )
    .unwrap();
    let requests = seen.lock().unwrap();
    let messages = &requests[0]["messages"];
    let system = messages[0]["content"].as_str().unwrap();
    let heading = "ADJACENT GAME TEXT (style reference only):";
    assert_eq!(system.matches(heading).count(), 1);
    let context = system.split_once(heading).unwrap().1;
    assert_eq!(context, "\n[0] Reference only \n[1] Second ref\n");
    assert_eq!(
        messages[1]["content"],
        r#"Translate 2 lines from Japanese to English:
["最初","次"]"#
    );
}

fn leaked_profile(edit: impl FnOnce(&mut Value)) -> &'static PromptProfile {
    edited_profile("plamo-3-translate-0-8b", edit)
}

fn edited_profile(id: &str, edit: impl FnOnce(&mut Value)) -> &'static PromptProfile {
    let mut profiles: Value =
        serde_json::from_str(include_str!("../../../../catalogue/prompt-profiles.json")).unwrap();
    let list = profiles["profiles"].as_array_mut().unwrap();
    list.retain(|profile| profile["id"] == id);
    edit(&mut list[0]);
    let parsed = crate::runtime::parse_prompt_profiles(&profiles.to_string()).unwrap();
    Box::leak(Box::new(parsed.into_iter().next().unwrap()))
}

#[test]
fn a_native_profile_sends_only_the_text_and_its_options() {
    let cfg = crate::config::defaults();
    let (base, seen) = recording_server("  Hello, §1§!\n");
    let llm = Llm::with_prompt_profile(
        &cfg,
        &base,
        "fixture",
        crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap(),
        &mut |_| {},
    )
    .unwrap();
    let answers = llm
        .translate_batch(
            &["こんにちは、§1§！".into()],
            "Japanese",
            "English",
            Some(&["before: 前の行".into()]),
            &[],
            &[],
            0,
        )
        .unwrap();
    assert_eq!(answers, ["Hello, §1§!"]);
    let seen = seen.lock().unwrap();
    let body = &seen[0];
    // No system prompt, no instructions, no answer grammar.
    assert_eq!(
        body["messages"],
        json!([{"role": "user", "content": "こんにちは、§1§！"}])
    );
    assert_eq!(
        body["chat_template_kwargs"],
        json!({"source_lang": "ja", "target_lang": "en", "context": "before: 前の行"})
    );
    assert!(body.get("json_schema").is_none());
    assert!(llm.supports_pair("Japanese", "English"));
    assert!(!llm.supports_pair("English", "Japanese"));
    assert!(llm
        .native_turn("x".into(), "Korean", "English", None, &[], false, None)
        .is_err());
}

#[test]
fn native_context_and_glossary_options_carry_the_neighbours_and_the_line_terms() {
    let cfg = crate::config::defaults();
    let (base, seen) = recording_server("The hero arrives.");
    let profile = leaked_profile(|profile| {
        profile["context"]["adjacent_chars_per_string"] = json!(40);
        profile["request"]["context_kwarg"] = json!("context");
        profile["request"]["glossary_kwarg"] = json!("glossary");
        profile["layout"]["glossary"] = json!("template-kwarg");
    });
    let llm = Llm::with_prompt_profile(&cfg, &base, "fixture", profile, &mut |_| {}).unwrap();
    llm.translate_batch(
        &["勇者が来た。".into()],
        "Japanese",
        "English",
        Some(&["before: 村は静かだった。".into()]),
        &[
            ("勇者".into(), "Hero".into()),
            ("魔王".into(), "Demon King".into()),
            ("村".into(), String::new()),
        ],
        &[],
        0,
    )
    .unwrap();
    let body = &seen.lock().unwrap()[0];
    assert_eq!(body["messages"].as_array().unwrap().len(), 1);
    let kwargs = &body["chat_template_kwargs"];
    assert_eq!(kwargs["context"], "before: 村は静かだった。");
    // Only terms of this line that have a translation.
    assert_eq!(
        kwargs["glossary"],
        json!([{"source": "勇者", "target": "Hero"}])
    );
}

#[test]
fn a_user_frame_profile_sends_the_card_message_and_needs_no_template_options() {
    let cfg = crate::config::defaults();
    let (base, seen) = sequence_server(vec!["Goodbye", "§1§, hello!"]);
    let prompt = crate::runtime::prompt_profile("hunyuan-hy-mt3-1-8b").unwrap();
    // An endpoint without chat_template_kwargs takes it: the frame is data.
    let llm = Llm::from_backend(
        &cfg,
        Profile {
            base,
            model: "fixture".into(),
            ..Profile::default()
        },
        Some(prompt),
        Box::new(EndpointBackend::default()),
    )
    .unwrap();
    let rows = llm
        .translate_batch(
            &["さようなら".into()],
            "Japanese",
            "English",
            None,
            &[],
            &[],
            0,
        )
        .unwrap();
    assert_eq!(rows, ["Goodbye"]);
    // A re-ask of a coded line uses the card's delimiter frame.
    let answer = llm
        .translate_single_recovering(r"\N[1]、こんにちは！", "Japanese", "English", None, false)
        .ok()
        .flatten()
        .unwrap();
    assert_eq!(answer, r"\N[1], hello!");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let message = |index: usize| {
        let body: &Value = &seen[index];
        assert!(body.get("chat_template_kwargs").is_none());
        assert_eq!(body["messages"].as_array().unwrap().len(), 1);
        body["messages"][0]["content"].as_str().unwrap().to_owned()
    };
    assert_eq!(
        message(0),
        "Translate the following text into English. Note that you should only output the \
             translated result without any additional explanation:\n\nさようなら"
    );
    let retry = message(1);
    assert!(retry.starts_with("Please accurately translate the following text into English.\n"));
    assert!(retry.ends_with("\n\n§1§、こんにちは！"), "{retry}");
}

#[test]
fn a_native_reply_keeps_its_line_breaks_and_an_empty_one_fails() {
    assert_eq!(
        plain_answer("  First line\nSecond line \n").unwrap(),
        ["First line\nSecond line"]
    );
    assert!(plain_answer(" \n ").is_err());
}

#[test]
fn single_line_recovery_with_a_native_profile_keeps_the_native_shape() {
    let cfg = crate::config::defaults();
    // The first answer drops the code; the retry keeps it.
    let (base, seen) = sequence_server(vec!["Hello!", "§1§, hello!"]);
    let llm = Llm::with_prompt_profile(
        &cfg,
        &base,
        "fixture",
        crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap(),
        &mut |_| {},
    )
    .unwrap();
    let answer = llm
        .translate_single_recovering(r"\N[1]、こんにちは！", "Japanese", "English", None, false)
        .ok()
        .flatten()
        .unwrap();
    assert_eq!(answer, r"\N[1], hello!");
    let seen = seen.lock().unwrap();
    assert!(seen.len() >= 2, "{seen:?}");
    for body in seen.iter() {
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "{body}");
        assert_eq!(messages[0]["role"], "user");
        assert!(!messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("Translate"));
        assert_eq!(body["chat_template_kwargs"]["source_lang"], "ja");
        assert_eq!(body["chat_template_kwargs"]["target_lang"], "en");
    }
}

#[test]
fn improve_follows_the_translation_input_layout() {
    let cfg = crate::config::defaults();
    let (base, seen) = recording_server("Hello there");
    let llm = Llm::with_prompt_profile(
        &cfg,
        &base,
        "fixture",
        crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap(),
        &mut |_| {},
    )
    .unwrap();
    let answer = llm
        .improve_native("こんにちは", "Japanese", "English", "before: 前", 0.5)
        .unwrap();
    assert_eq!(answer.as_deref(), Some("Hello there"));
    assert_eq!(
        seen.lock().unwrap()[0]["messages"][0]["content"],
        "こんにちは"
    );

    let json_profile = leaked_profile(|profile| {
        profile
            .as_object_mut()
            .unwrap()
            .remove("character_exchange");
        profile["layout"]["input"] = "json-array".into();
        profile["layout"]["answer"] = "json-array".into();
        profile["output_constraint"] = "exact-array".into();
    });
    let (base, seen) = recording_server(r#"["Hello there"]"#);
    let llm = Llm::with_prompt_profile(&cfg, &base, "fixture", json_profile, &mut |_| {}).unwrap();
    let answer = llm
        .improve_native("こんにちは", "Japanese", "English", "", 0.5)
        .unwrap();
    assert_eq!(answer.as_deref(), Some("Hello there"));
    assert_eq!(
        seen.lock().unwrap()[0]["messages"][0]["content"],
        r#"["こんにちは"]"#
    );
}

#[test]
fn a_native_request_refuses_a_reversed_pair_before_sending() {
    let cfg = crate::config::defaults();
    let (base, seen) = recording_server("こんにちは");
    let llm = Llm::with_prompt_profile(
        &cfg,
        &base,
        "fixture",
        crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap(),
        &mut |_| {},
    )
    .unwrap();
    let error = llm
        .native_turn(
            "Hello".into(),
            "English",
            "Japanese",
            None,
            &[],
            false,
            None,
        )
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("translates only Japanese → English"),
        "{error}"
    );
    assert!(llm
        .improve_native("Hello", "English", "Japanese", "", 0.1)
        .is_err());
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn batch_schemas_follow_the_profile_constraint() {
    let cfg = crate::config::defaults();
    let schema = |id: &str| {
        let llm = Llm::with_prompt_profile(
            &cfg,
            "http://127.0.0.1:12345",
            "fixture",
            crate::runtime::prompt_profile(id).unwrap(),
            &mut |_| {},
        )
        .unwrap();
        let mut body = json!({});
        llm.apply_json_mode(&mut body, ReplyFormat::Batch(8));
        let one = {
            let mut body = json!({});
            llm.apply_json_mode(&mut body, ReplyFormat::Batch(1));
            body
        };
        let bounds = |body: &Value| {
            (
                body["json_schema"]["minItems"].as_u64(),
                body["json_schema"]["maxItems"].as_u64(),
            )
        };
        (bounds(&body), bounds(&one))
    };
    // Exact-array profiles: one answer per line.
    assert_eq!(
        schema("fixture-schema"),
        ((Some(8), Some(8)), (Some(1), Some(1)))
    );
    // A free-length profile: any length up to two over, but one line exact.
    assert_eq!(
        schema("index-translate-2b"),
        ((Some(1), Some(10)), (Some(1), Some(1)))
    );
    // Endpoint (unmanaged) clients never reach the array schema: their
    // batches use the endpoint profile's wrapper object instead.
}

#[test]
fn managed_client_ignores_endpoint_overrides_and_keeps_request_logging() {
    let mut cfg = crate::config::defaults();
    let overrides = json!({
        "batch_strings": 1, "batch_chars": 500, "timeout": 90,
        "temperature": 1.5, "no_thinking": true, "thinking_effort": "off",
        "parallel_requests": 12, "max_tokens": 900, "trace_api": true
    });
    cfg.extend(overrides.as_object().unwrap().clone());
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let managed = Llm::with_prompt_profile(
        &cfg,
        "http://127.0.0.1:12345",
        "fixture",
        profile,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(
        managed.batch_limits(),
        (profile.batch_strings, profile.batch_chars)
    );
    assert_eq!(managed.timeout, 600);
    assert_eq!(managed.dispatch_width().width(), 1);
    assert!(managed.trace_raw);
    assert!(!managed.cfg.contains_key("temperature"));
    assert!(!managed.cfg.contains_key("no_thinking"));
}

fn shown_system(profile: &str, shown: &[Option<String>]) -> String {
    let cfg = crate::config::defaults();
    let profile = crate::runtime::prompt_profile(profile).unwrap();
    let llm = Llm::with_prompt_profile(
        &cfg,
        "http://127.0.0.1:12345",
        "fixture",
        profile,
        &mut |_| {},
    )
    .unwrap();
    let strings: Vec<String> = shown.iter().map(|_| "x".to_owned()).collect();
    let speakers = vec![None; shown.len()];
    let batch = BatchRequest {
        strings: &strings,
        source_lang: "Japanese",
        target_lang: "English",
        contexts: None,
        glossary: &[],
        decisions: &[],
        scene: ScenePrompt {
            speakers: &speakers,
            characters: &[],
            shown,
            exchanges: &[],
        },
    };
    llm.scene_messages(batch).unwrap().0
}

#[test]
fn on_screen_lines_say_where_they_were_shown() {
    let log = Some("battle log (Scene_Battle)".to_owned());
    let system = shown_system("index-translate-9b", &[log.clone(), log.clone()]);
    assert!(
        system.contains("\nShown in: battle log (Scene_Battle)\n"),
        "{system}"
    );
    assert_eq!(system.matches("Shown in").count(), 1);
    let menu = Some("menu item (Scene_Item)".to_owned());
    let system = shown_system("index-translate-9b", &[log.clone(), log, menu, None]);
    assert!(
            system.contains(
                "Shown in, by input index: [0-1] battle log (Scene_Battle); [2] menu item (Scene_Item)\n"
            ),
            "{system}"
        );
    // Lines from the game files carry no such line.
    let system = shown_system("index-translate-9b", &[None, None]);
    assert!(!system.contains("Shown in"), "{system}");
    // A leaked label is an echo, not a translation.
    assert!(echoes_speaker(
        "x",
        "Shown in: battle log. Fire!",
        None,
        &[]
    ));
    assert!(!echoes_speaker("x", "Fire!", None, &[]));
}

#[test]
fn rate_wait_is_visible_and_cancel_restores_the_translation_stage() {
    let ctl = crate::pipeline::Ctl::silent();
    ctl.stage("batch 1/3");
    let worker = ctl.clone();
    let wait = std::thread::spawn(move || {
        let _progress = RateLimitProgress::install(&worker);
        wait_for_rate_limit(Duration::from_secs(3))
    });
    let until = Instant::now() + Duration::from_secs(2);
    while ctl.snapshot().stage != "Waiting for rate limit" && Instant::now() < until {
        std::thread::yield_now();
    }
    assert_eq!(ctl.snapshot().stage, "Waiting for rate limit");
    ctl.cancel_trigger()();
    assert!(wait.join().unwrap().is_err());
    assert_eq!(ctl.snapshot().stage, "batch 1/3");
}

/// The wire lines are the whole answer to “why is this call taking so
/// long”, so they have to name the things that decide the wait — and each
/// one has to stay a single line, or the log stops being a ledger.
#[test]
fn the_wire_lines_name_the_wait() {
    let body = json!({
        "model": "qwen2.5",
        "temperature": 0.3,
        "max_tokens": 2048,
        "response_format": {"type": "json_object"},
        "reasoning_effort": "xhigh",
    });
    let out = request_line(3, "qwen2.5", &body, 4200, 0, 600, Some("batch of 10"));
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.contains("#3"), "{out}");
    assert!(out.contains("4.1 KB request"), "{out}");
    assert!(out.contains("max_tokens 2048"), "{out}");
    assert!(out.contains("grammar json_object"), "{out}");
    assert!(out.contains("reasoning_effort=xhigh"), "{out}");
    assert!(out.contains("up to 600 s"), "{out}");
    assert!(out.contains("batch of 10"), "{out}");

    // A retry says which attempt it is, and a knob that was never sent is
    // not claimed — the line describes the request, not the settings.
    let again = request_line(4, "qwen2.5", &json!({"temperature": 0.2}), 80, 1, 30, None);
    assert!(again.contains("retry 2"), "{again}");
    assert!(again.contains("thinking not sent"), "{again}");
    assert!(again.contains("grammar off"), "{again}");
    assert!(again.contains("80 B request"), "{again}");
    // A nested thinking knob still reads small.
    let tmpl = request_line(
        5,
        "m",
        &json!({"chat_template_kwargs": {"enable_thinking": true}}),
        10,
        0,
        60,
        None,
    );
    assert!(
        tmpl.contains("chat_template_kwargs=enable_thinking=true"),
        "{tmpl}"
    );

    let resp = response_line(
        200,
        41.68,
        1900,
        Some(&json!({
            "prompt_tokens": 1180,
            "completion_tokens": 390,
            "completion_tokens_details": {"reasoning_tokens": 210}
        })),
        "stop",
    );
    assert!(resp.contains("200 in 41.7s"), "{resp}");
    assert!(resp.contains("tokens 1180→390"), "{resp}");
    assert!(resp.contains("(210 thinking)"), "{resp}");
    assert!(resp.contains("finished stop"), "{resp}");
    // A server that reports no usage at all still gets a ledger line.
    assert_eq!(
        response_line(502, 1.0, 12, None, ""),
        "← api 502 in 1.0s · 12 B"
    );
    let f = failure_line(2.0, "http 429", "retrying");
    assert!(f.contains("failed after 2.0s"), "{f}");
    assert!(f.contains("http 429"), "{f}");
    assert!(f.ends_with("retrying"), "{f}");
}

/// Raw bodies are clipped at a character boundary, with the size of what
/// was left off — a 6 KB answer of Japanese must not cut mid-glyph.
#[test]
fn a_raw_body_is_clipped_at_a_character_boundary() {
    let body = "あ".repeat(50);
    assert_eq!(clip(&body, 10), format!("{} … +40 chars", "あ".repeat(10)));
    assert_eq!(clip("short", 10), "short");
}

/// Nothing is printed until a front end asks for it, the note that labels a
/// call is spent by the call it labels, and switching off is final.
#[test]
fn a_listening_front_end_gets_every_line() {
    use std::sync::{Arc, Mutex};
    let lines = Arc::new(Mutex::new(Vec::new()));
    // Nothing installed yet: a wire line goes nowhere and does not panic.
    wire("unheard");
    let sink = lines.clone();
    install_wire(move |l| sink.lock().unwrap().push(l.to_string()));
    note_next_call("batch of 2");
    note_next_call("stage translate");
    wire(&request_line(
        1,
        "m",
        &json!({"temperature": 0.3}),
        10,
        0,
        60,
        take_note().as_deref(),
    ));
    wire_off();
    wire("after the window stopped listening");
    let got = lines.lock().unwrap();
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].contains("batch of 2 · stage translate"), "{got:?}");
}

/// A level nobody can transmit is a level nobody picked. The probe measured
/// which one parameter this endpoint parses, so that parameter — and only it —
/// carries the level; a shape the probe did not exercise returns `None`, which
/// leaves the request at the server's own default instead of risking a 400 in
/// the middle of a two-hour run.
#[test]
fn the_thinking_level_rides_the_verified_knob() {
    // Ollama: `think` is a switch, so the level means "think", by any name.
    assert_eq!(
        thinking_level_knob(&json!({"think": false}), "xhigh"),
        Some(json!({"think": true}))
    );
    // llama.cpp: whichever boolean template flag the probe found, switched on.
    // A non-boolean sibling is not a thinking switch and must not be sent.
    assert_eq!(
        thinking_level_knob(
            &json!({"chat_template_kwargs": {"enable_thinking": false, "n": 3}}),
            "high"
        ),
        Some(json!({"chat_template_kwargs": {"enable_thinking": true}}))
    );
    // A budget knob takes tokens, and the level decides how many.
    assert_eq!(
        thinking_level_knob(&json!({"thinking_budget": 0}), "medium"),
        Some(json!({"thinking_budget": 4096}))
    );
    assert_eq!(
        thinking_level_knob(&json!({"thinking_budget": 0}), "xhigh"),
        Some(json!({"thinking_budget": 16384}))
    );
    // An endpoint that names levels takes the name verbatim.
    assert_eq!(
        thinking_level_knob(&json!({"reasoning_effort": "low"}), "xhigh"),
        Some(json!({"reasoning_effort": "xhigh"}))
    );
    // `off` is the one case the measured knob is already right.
    assert_eq!(
        thinking_level_knob(&json!({"thinking_budget": 0}), "off"),
        Some(json!({"thinking_budget": 0}))
    );
    // Nothing recognised: no knob at all, rather than a guessed one.
    assert_eq!(
        thinking_level_knob(&json!({"temperature": 0.3}), "high"),
        None
    );
    assert_eq!(thinking_level_knob(&Value::Bool(true), "high"), None);
    // A budget that is not zero was set by the server, so it is not the
    // "thinking is switched off" shape this maps onto; leave it alone.
    assert_eq!(
        thinking_level_knob(&json!({"thinking_budget": 512}), "high"),
        None
    );
}

/// Refusing reasoning is not the same request as asking for it, and the two
/// used to be indistinguishable on the wire: with a verified knob, the flag
/// was never consulted, so `no_thinking: true` sent the *positive* form and
/// paid for a thinking pass on every batch of a slow run.
#[test]
fn refusing_thinking_never_buys_the_positive_form() {
    let ctk = json!({"chat_template_kwargs": {"enable_thinking": false}});
    // The measured off-shape, refused config, hardest level configured: the
    // knob goes out exactly as measured, and `enable_thinking: true` never does.
    assert_eq!(
        thinking_request(Some(&ctk), true, "xhigh", false),
        Some(ctk.clone())
    );
    // Same knob, config actually asking for reasoning: the same parameter,
    // switched on.
    assert_eq!(
        thinking_request(Some(&ctk), false, "xhigh", false),
        Some(json!({"chat_template_kwargs": {"enable_thinking": true}}))
    );
    // An endpoint that names levels takes the refusal as its off-shape and the
    // level as its name.
    let effort_knob = json!({"reasoning_effort": "low"});
    assert_eq!(
        thinking_request(Some(&effort_knob), true, "xhigh", false),
        Some(effort_knob.clone())
    );
    assert_eq!(
        thinking_request(Some(&effort_knob), false, "xhigh", false),
        Some(json!({"reasoning_effort": "xhigh"}))
    );
    // No verified knob: the llama.cpp flag only for a config that refused,
    // and only when the flag is what the config asked for.
    assert_eq!(
        thinking_request(None, true, "off", true),
        Some(json!({"chat_template_kwargs": {"enable_thinking": false}}))
    );
    assert_eq!(thinking_request(None, true, "off", false), None);
    // Nothing asked, nothing sent: the server default is a known quantity,
    // an invented parameter name is not.
    assert_eq!(thinking_request(None, false, "xhigh", true), None);
}

#[test]
fn parses_plain_array() {
    assert_eq!(parse_json_array(r#"["a","b"]"#).unwrap(), vec!["a", "b"]);
}

#[test]
fn strips_code_fences() {
    let got = parse_json_array("```json\n[\"村\", \"町\"]\n```").unwrap();
    assert_eq!(got, vec!["村", "町"]);
}

#[test]
fn recovers_truncated_array() {
    let got = parse_json_array("[\"hello world\", \"second line\", \"cut").unwrap();
    assert_eq!(got, vec!["hello world", "second line"]);
}

#[test]
fn array_recovery_keeps_positions_and_stops_at_the_first_invalid_value() {
    assert_eq!(
        parse_json_array(r#"["","a","\"", broken, "not part of the prefix"]"#).unwrap(),
        ["", "a", "\""]
    );
    assert!(parse_json_array(r#"[broken, "this never belonged to the first input"]"#).is_err());
}

#[test]
fn finds_array_inside_noise() {
    let got = parse_json_array("Sure! Here: [\"one\"] trailing words").unwrap();
    assert_eq!(got, vec!["one"]);
}

#[test]
fn refuses_non_string_array() {
    assert!(parse_json_array("[1, 2]").is_err());
    assert!(parse_json_array("no array here").is_err());
}

#[test]
fn system_prompt_is_pair_specific() {
    let ja = build_system_prompt("Japanese", "English");
    assert!(ja.contains("romanize Japanese person names"));
    assert!(ja.contains("COMPLETENESS"));
    let en = build_system_prompt("English", "French");
    assert!(!en.contains("COMPLETENESS")); // same script: nothing to warn about
    assert!(en.contains("translating English game text into French"));
}

#[test]
fn language_names_resolve() {
    assert_eq!(detect_display_name("日本語"), "Japanese");
    assert_eq!(detect_display_name("japanese"), "Japanese");
    assert_eq!(detect_display_name("  \"Japanese\"!"), "Japanese");
    assert_eq!(detect_display_name("Klingon"), "Klingon");
}
