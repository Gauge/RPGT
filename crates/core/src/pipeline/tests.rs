use super::plan::{fill_batches, join_group, select_pending};
use super::verify::{walk_back_shifts, RowAnswer};
use super::*;
use crate::codes::{unmask, BatchLiterals};
use serde_json::Map;

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

/// Four lines; each row's own translation is `truth[row]`.
fn shift_case() -> (Vec<String>, [&'static str; 4]) {
    (
        s(&[
            "門を開けてくれ。",
            "鍵はどこにある？",
            "北の塔で待っている。",
            "夜明けまでに戻れ。",
        ]),
        [
            "Open the gate for me.",
            "Where is the key?",
            "I'll wait in the north tower.",
            "Be back by dawn.",
        ],
    )
}

fn walk(
    sources: &[String],
    replies: [Option<&str>; 4],
    mut answers: Vec<RowAnswer>,
    truth: [&str; 4],
) -> (Vec<Option<String>>, usize, usize) {
    let mut literals = BatchLiterals::new(sources).with_answers(replies);
    let mut shift = ShiftCounts::default();
    // The first pass re-asks the rows the model's own array marked.
    for (idx, answer) in answers.iter_mut().enumerate() {
        if literals.shifted(idx) && !answer.1 {
            *answer = (CheckedAnswer::Translated(truth[idx].into()), true, 0);
            shift.reasked += 1;
            shift.changed += usize::from(replies[idx] != Some(truth[idx]));
        }
    }
    walk_back_shifts(&mut literals, &mut answers, &mut shift, |idx, _| {
        (CheckedAnswer::Translated(truth[idx].into()), true, 0)
    });
    (
        answers.iter().map(|(answer, _, _)| answer.text()).collect(),
        shift.reasked,
        shift.changed,
    )
}

fn batch(text: &str) -> RowAnswer {
    (CheckedAnswer::Translated(text.into()), false, 0)
}

#[test]
fn a_pair_specific_model_refuses_another_pair_before_it_is_loaded() {
    if std::env::var_os("RPGMRT_PAIR_REFUSAL_CHILD").is_none() {
        let home = std::env::temp_dir().join(format!("rpgt-pair-refusal-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "pipeline::tests::a_pair_specific_model_refuses_another_pair_before_it_is_loaded",
            ])
            .env("RPGMRT_PAIR_REFUSAL_CHILD", "1")
            .env("RPGMRT_HOME", &home)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&home);
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        return;
    }
    let dir = crate::config::app_dir().join("game");
    std::fs::create_dir_all(dir.join("data")).unwrap();
    std::fs::create_dir_all(dir.join("js")).unwrap();
    std::fs::write(dir.join("js/rmmz_core.js"), "// engine stub").unwrap();
    let events = json!({"events": [null, {"pages": [{"list": [
        {"code": 401, "parameters": ["こんにちは"]}
    ]}]}]});
    std::fs::write(dir.join("data/Map001.json"), events.to_string()).unwrap();
    let game = crate::detect::Game::detect(dir.to_str().unwrap()).unwrap();
    let profile = runtime::prompt_profile("plamo-3-translate-0-8b").unwrap();
    for (source, target) in [("Japanese", "French"), ("English", "Japanese")] {
        let mut cfg = crate::config::defaults();
        cfg.insert("source_language".into(), source.into());
        cfg.insert("target_language".into(), target.into());
        let scan = scan_cfg(&cfg, &game).unwrap();
        let mut connect = |_: &Settings, _: &mut dyn FnMut(&str)| -> anyhow::Result<Llm> {
            panic!("the model must not be loaded for a pair it does not translate")
        };
        let error = translate_game_managed_lazy(
            &game,
            &mut cfg,
            scan.as_ref(),
            None,
            false,
            &mut |_| {},
            &Ctl::silent(),
            profile,
            &mut connect,
            None,
        )
        .err()
        .unwrap()
        .to_string();
        assert!(
            error.contains(&format!(
                "translates only Japanese → English, not {source} → {target}"
            )),
            "{error}"
        );
    }
}

#[test]
fn a_pair_specific_model_is_preflighted_in_its_own_direction() {
    let cfg = crate::config::defaults();
    let client = |id: &str| {
        Llm::with_prompt_profile(
            &cfg,
            "http://127.0.0.1:12345",
            "fixture",
            crate::runtime::prompt_profile(id).unwrap(),
            &mut |_| {},
        )
        .unwrap()
    };
    let (source, samples) = preflight_samples(&client("plamo-3-translate-0-8b"), "English");
    assert_eq!(source, "Japanese");
    assert!(samples
        .iter()
        .all(|sample| sample.contains(|c: char| !c.is_ascii())));
    assert_eq!(
        preflight_samples(&client("index-translate-2b"), "Spanish").0,
        "English"
    );
}

#[test]
fn a_dropped_row_is_walked_back_to_where_the_shift_began() {
    // Exact count: the model skipped row 1, so rows 1 and 2 carry the
    // next row's translation and the last slot repeats the one before.
    // Only the last row fails its checks and is re-asked alone.
    let (sources, truth) = shift_case();
    let replies = [
        Some(truth[0]),
        Some(truth[2]),
        Some(truth[3]),
        Some("Be back by dawn!"),
    ];
    let answers = vec![
        batch(truth[0]),
        batch(truth[2]),
        batch(truth[3]),
        (CheckedAnswer::Translated(truth[3].into()), true, 0),
    ];
    let (finals, reasked, changed) = walk(&sources, replies, answers, truth);
    assert_eq!(finals, truth.map(|text| Some(text.to_owned())));
    // The model's own array already showed the near-duplicate pair (2, 3).
    // Each pass then walks one row further back.
    assert_eq!((reasked, changed), (2, 2));
}

#[test]
fn a_blank_last_slot_reveals_the_shift_only_after_its_re_ask() {
    let (sources, truth) = shift_case();
    let replies = [Some(truth[0]), Some(truth[2]), Some(truth[3]), Some("")];
    let answers = vec![
        batch(truth[0]),
        batch(truth[2]),
        batch(truth[3]),
        (CheckedAnswer::Translated(truth[3].into()), true, 0),
    ];
    let (finals, reasked, changed) = walk(&sources, replies, answers, truth);
    assert_eq!(finals, truth.map(|text| Some(text.to_owned())));
    assert_eq!((reasked, changed), (2, 2));
}

#[test]
fn aligned_batches_are_not_re_asked() {
    let (sources, truth) = shift_case();
    let answers = truth.iter().map(|text| batch(text)).collect();
    let (finals, reasked, _) = walk(&sources, truth.map(Some), answers, truth);
    assert_eq!(finals, truth.map(|text| Some(text.to_owned())));
    assert_eq!(reasked, 0);
}

#[test]
fn batches_respect_both_limits() {
    let strs = s(&["a", "b", "c", "d"]);
    assert_eq!(make_batches(&strs, 2, 1000).len(), 2);
    let long = s(&["xxxxxxxxxx", "yyyyyyyyyy", "z"]);
    let bs = make_batches(&long, 10, 15);
    assert_eq!(bs.len(), 2);
    // The second batch starts a fresh character budget, so "z" rides along
    // with the string that opened it.
    assert_eq!(bs[1], s(&["yyyyyyyyyy", "z"]));
}

fn piece(file: &'static str, scene: usize, texts: &[&str], names: bool) -> SceneBatch<'static> {
    SceneBatch {
        texts: s(texts),
        lines: vec![None; texts.len()],
        local: vec![false; texts.len()],
        contexts: Vec::new(),
        priority: false,
        names,
        group: Some("Conversation"),
        files: vec![Some(file); texts.len()],
        scenes: vec![Some(scene); texts.len()],
    }
}

fn fill(pieces: Vec<SceneBatch<'static>>, reads: &[(&str, &str)]) -> Vec<SceneBatch<'static>> {
    fill_batches(
        pieces,
        (4, 30),
        |batch| batch.names,
        |batch, idx| {
            reads
                .iter()
                .filter(|(line, _)| *line == batch.texts[idx])
                .map(|(_, name)| (*name).to_owned())
                .collect()
        },
    )
}

#[test]
fn small_scenes_and_scene_tails_fill_each_request_in_order() {
    // One-line events, a five-line scene split 4 + 1 and a two-line
    // scene: before, five requests with 1, 1, 4, 1 and 2 lines.
    let pieces = vec![
        piece("Map001.json", 0, &["a"], false),
        piece("Map001.json", 1, &["b"], false),
        piece("Map002.json", 2, &["c1", "c2", "c3", "c4"], false),
        piece("Map002.json", 2, &["c5"], false),
        piece("Map003.json", 3, &["d1", "d2"], false),
        piece("Map003.json", 4, &["e1", "e2", "e3"], false),
    ];
    let packed = fill(pieces, &[]);
    let texts: Vec<_> = packed.iter().map(|batch| batch.texts.clone()).collect();
    // The four-line conversation keeps its request to itself; small
    // pieces fill each other's room, in order, splitting where needed.
    assert_eq!(
        texts,
        [
            s(&["a", "b"]),
            s(&["c1", "c2", "c3", "c4"]),
            s(&["c5", "d1", "d2", "e1"]),
            s(&["e2", "e3"])
        ]
    );
    // Each line keeps its own file and scene for promotion.
    assert_eq!(packed[0].scenes, [Some(0), Some(1)]);
    assert_eq!(packed[2].maps(), [2, 3]);
    assert_eq!(packed[2].file(), Some("Map002.json"));
}

#[test]
fn dialogue_scenes_share_requests_but_fields_keep_to_themselves() {
    assert_eq!(join_group("Conversation"), join_group("Common event"));
    assert_eq!(join_group("Plugin dialogue"), "dialogue");
    assert_ne!(
        join_group("Items · description"),
        join_group("Conversation")
    );
    assert_ne!(
        join_group("Items · description"),
        join_group("Skills · description")
    );
    assert_ne!(join_group("Choice branch"), join_group("Conversation"));
}

#[test]
fn filling_stops_at_a_kind_change_the_character_limit_and_a_name_it_needs() {
    let pieces = vec![
        piece("Actors.json", 0, &["Mara"], true),
        // Dialogue never joins a name request.
        piece("Map001.json", 1, &["hello"], false),
        // This line's prompt reads the name the previous request writes.
        piece("Map001.json", 2, &["x"], false),
        piece("Map001.json", 3, &["y"], false),
        piece("Map001.json", 4, &["Mara, wait"], false),
        // Thirty characters is the limit.
        piece("Map002.json", 5, &["zzzzzzzzzzzzzzzzzzzzzzzzz"], false),
    ];
    let packed = fill(pieces, &[("x", "hello")]);
    let texts: Vec<_> = packed.iter().map(|batch| batch.texts.clone()).collect();
    assert_eq!(
        texts,
        [
            s(&["Mara"]),
            s(&["hello"]),
            s(&["x", "y", "Mara, wait"]),
            s(&["zzzzzzzzzzzzzzzzzzzzzzzzz"]),
        ]
    );
}

#[test]
fn a_batch_waits_for_earlier_name_writes_but_independent_batches_can_overlap() {
    let batch =
        |reads: &'static [&'static str], writes: &'static [&'static str]| BatchDependencies {
            reads: reads.iter().copied().collect(),
            writes: writes.iter().copied().collect(),
            terms: Vec::new(),
            exchange_subjects: Vec::new(),
        };
    let requests = [
        batch(&[], &["Mara"]),
        batch(&["Inez"], &["Ready?"]),
        batch(&["Mara"], &["Lead the way."]),
        batch(&[], &["Keep watch."]),
    ];
    assert!(dependencies_ready(&requests[1], &requests[..1]));
    assert!(!dependencies_ready(&requests[2], &requests[..2]));
    assert!(dependencies_ready(&requests[2], [&requests[1]]));
    assert!(dependencies_ready(&requests[3], [&requests[2]]));
}

#[test]
fn adjacency_reads_both_ways() {
    let lst = s(&["one", "two", "three", "four", "five"]);
    let ctx = adjacency_context(&lst, 2);
    assert!(ctx.starts_with("before: one / two"), "{ctx}");
    assert!(ctx.contains("after: four / five"));
    // edges do not panic
    assert!(adjacency_context(&lst, 0).starts_with("after:"));
    assert!(adjacency_context(&lst, 4).starts_with("before:"));
}

#[test]
fn masking_round_trips_through_the_batch_path() {
    let original = "\\C[3]\\N[1]\\V[2]";
    let (masked, tokens) = mask_codes(original);
    assert_eq!(masked, "§1§§2§§3§");
    let back = unmask(&masked, &tokens).unwrap();
    assert_eq!(back, original);
    assert!(codes_ok(original, &back));
}

#[test]
fn groups_keep_file_order() {
    let mut pos = HashMap::new();
    pos.insert("a1".to_string(), ("A.json".to_string(), 0usize));
    pos.insert("a2".to_string(), ("A.json".to_string(), 1usize));
    pos.insert("b1".to_string(), ("B.json".to_string(), 0usize));
    let pending = s(&["a1", "b1", "a2"]);
    let groups = group_pending(&pending, &pos);
    assert_eq!(groups[0].0, "A.json");
    assert_eq!(groups[0].1, s(&["a1", "a2"]));
    assert_eq!(groups[1].0, "B.json");
}

/// The gap-filling run is byte-for-byte the run that existed before the
/// again mode did — the mirror only ever adds the already-answered half,
/// and never a string a person signed off.
#[test]
fn again_selects_the_mirror_and_leaves_reviewed_text_alone() {
    //              answered, needs work / answered + reviewed / gap /
    //              answered, not reviewed / gap that a reviewer never saw
    let usable = [true, true, false, true, false];
    let reviewed = [false, true, true, false, false];
    assert_eq!(select_pending(&usable, &reviewed, false), vec![4]);
    assert_eq!(select_pending(&usable, &reviewed, true), vec![0, 3, 4]);
    // Nothing usable and nothing reviewed: the two modes agree, so an
    // "again" tick on an untouched game cannot do something surprising.
    let empty = [false, false];
    let none = [false, false];
    assert_eq!(
        select_pending(&empty, &none, true),
        select_pending(&empty, &none, false)
    );
}

/// One lookup answers both halves of the question, including the two cases
/// that are easy to get wrong: a person's `reviewed` mark rescues an entry
/// that still holds source-language letters, and an empty stored answer is
/// no answer at all even when it is marked.
#[test]
fn one_lookup_says_whether_an_entry_is_usable_and_reviewed() {
    let mut c = TranslationCache::at(
        std::env::temp_dir().join(format!("rpgt-assess-{}.json", std::process::id())),
        "Japanese",
        "English",
    )
    .unwrap();
    c.put("こんにちは", "Hello");
    let mut kept = Map::new();
    kept.insert("reviewed".into(), json!(true));
    kept.insert("confidence".into(), json!(0.2));
    c.put_with_meta("さようなら", "さようなら", kept);
    c.put_with_meta("おはよう", "", Map::new());

    assert_eq!(
        assess(c.get_with_meta("こんにちは"), "こんにちは"),
        (true, false)
    );
    assert_eq!(
        assess(c.get_with_meta("さようなら"), "さようなら"),
        (true, true)
    );
    assert_eq!(
        assess(c.get_with_meta("おはよう"), "おはよう"),
        (false, false)
    );
    assert_eq!(assess(c.get_with_meta("未登録"), "未登録"), (false, false));
    // Review still permits a deliberate unchanged answer.
    assert_eq!(
        assess(c.get_with_meta("さようなら"), "さようなら"),
        (true, true)
    );
}
#[test]
fn legacy_non_echoes_stay_cached_and_reviewed_entries_are_never_pending() {
    let original = "The guard is still asleep.";
    let older = "The night watch has not woken up.";
    assert!(!crate::scriptcheck::translation_ok(
        original, older, "English", "Spanish"
    ));
    assert_eq!(assess(Some((older, &Map::new())), original), (true, false));

    let metadata = json!({"reviewed": true, "partial": true});
    let reviewed = assess(Some(("Ir", metadata.as_object().unwrap())), "Go %1");
    assert_eq!(reviewed, (false, true));
    assert!(select_pending(&[reviewed.0], &[reviewed.1], false).is_empty());
    assert!(select_pending(&[reviewed.0], &[reviewed.1], true).is_empty());
}

#[test]
fn cache_retries_same_script_echoes_and_marked_partials() {
    let mut cache = TranslationCache::at(
        std::env::temp_dir().join(format!("rpgt-assess-es-{}.json", std::process::id())),
        "English",
        "Spanish",
    )
    .unwrap();
    let original = "Wait inside until the storm has passed.";
    cache.put(original, original);
    assert_eq!(
        assess(cache.get_with_meta(original), original),
        (false, false)
    );
    let translated = "Espera dentro hasta que pase la tormenta.";
    cache.put_with_meta(
        original,
        translated,
        json!({"partial": true, "confidence": 1.0})
            .as_object()
            .unwrap()
            .clone(),
    );
    assert_eq!(
        assess(cache.get_with_meta(original), original),
        (false, false)
    );
    cache.put(original, translated);
    assert_eq!(
        assess(cache.get_with_meta(original), original),
        (true, false)
    );
}

#[test]
fn check_resources_is_rate_limited_to_once_per_two_seconds_in_busy_loop() {
    use crate::llm::backend::{
        Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
    };
    use crate::provider::Profile;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[derive(Clone)]
    struct ResourceCountingBackend {
        checks: Arc<AtomicUsize>,
        replies: Arc<AtomicUsize>,
    }

    impl Backend for ResourceCountingBackend {
        fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
            BackendCaps {
                output: StructuredOutput::RootSchema,
                judgment: None,
                template_options: false,
                max_parallel_requests: 1,
                context_window: Some(4096),
                streaming: Some(false),
                sampling: Some(false),
                batch_of_lines: true,
                conversation: false,
                tokenizer: false,
            }
        }

        fn fork(&self) -> Box<dyn Backend> {
            Box::new(self.clone())
        }

        fn request_address(&self, _: &Profile) -> String {
            "resource-counting-fixture".into()
        }

        fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
            (true, Vec::new())
        }

        fn check_resources(&self) -> anyhow::Result<()> {
            self.checks.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn translate(
            &self,
            _: &Profile,
            _: BackendRequest<'_>,
            _: u64,
        ) -> anyhow::Result<BackendResponse> {
            let n = self.replies.fetch_add(1, Ordering::SeqCst) + 1;
            let answer = serde_json::to_string(&[format!("Translated line {n}")]).unwrap();
            Ok(BackendResponse {
                status: 200,
                raw: String::new(),
                retry_after: None,
                answer: Some(answer),
            })
        }
    }

    let dir = crate::platform::tests::TestDir::new();
    let game_dir = dir.0.clone();
    let data_dir = game_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(game_dir.join("js")).unwrap();
    std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
    std::fs::write(
        data_dir.join("System.json"),
        serde_json::to_string(&json!({
            "gameTitle": "テストゲーム",
            "terms": { "basic": [], "commands": [], "params": [], "messages": {} }
        }))
        .unwrap(),
    )
    .unwrap();
    let nonce = dir
        .0
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("run");
    let list: Vec<serde_json::Value> = (1..=12)
        .map(|i| {
            json!({
                "code": 401,
                "indent": 0,
                "parameters": [format!("テスト会話の文章その{i}（{nonce}）です。")]
            })
        })
        .collect();
    std::fs::write(
        data_dir.join("Map001.json"),
        serde_json::to_string(&json!({
            "displayName": "村",
            "events": [null, {
                "id": 1,
                "name": "EV001",
                "pages": [{ "list": list }]
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        data_dir.join("MapInfos.json"),
        serde_json::to_string(&json!([null, {"id": 1, "name": "Map001"}])).unwrap(),
    )
    .unwrap();
    std::fs::write(game_dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();

    let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("parallel_requests".into(), json!(1));
    cfg.insert("characters".into(), json!(false));

    let checks = Arc::new(AtomicUsize::new(0));
    let replies = Arc::new(AtomicUsize::new(0));
    let backend = ResourceCountingBackend {
        checks: Arc::clone(&checks),
        replies: Arc::clone(&replies),
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let ctl = Ctl::silent();
    let started = Instant::now();
    let stats = translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Translate {
            again: true,
            limit: None,
        },
        &mut |_| {},
        &ctl,
        Some(managed),
        None,
        None,
    )
    .unwrap();
    assert!(
        replies.load(Ordering::SeqCst) >= 10,
        "expected at least 10 sequential batches, got {} (translated={})",
        replies.load(Ordering::SeqCst),
        stats.translated
    );
    // One check at the start, then at most one per 2 s of the run, however
    // slow the test machine is; never one per batch.
    let allowed = 1 + (started.elapsed().as_secs() / 2) as usize;
    let checks = checks.load(Ordering::SeqCst);
    assert!(
        checks >= 1 && checks <= allowed && checks < replies.load(Ordering::SeqCst),
        "check_resources ran {checks} times for {} batches (allowed {allowed})",
        replies.load(Ordering::SeqCst)
    );
}

fn parse_batch_rows(user: &str) -> Option<Vec<String>> {
    let arr = serde_json::from_str::<serde_json::Value>(user.lines().last()?).ok()?;
    arr.as_array()?
        .iter()
        .map(|item| {
            item.as_str()
                .or_else(|| item.get("t").and_then(serde_json::Value::as_str))
                .map(str::to_owned)
        })
        .collect()
}

#[test]
fn lookahead_dispatches_independent_batches_around_dependency_and_publishes_in_scan_order() {
    use crate::llm::backend::{
        Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
    };
    use crate::provider::Profile;
    use std::sync::{Arc, Condvar, Mutex};

    const NAME_A: &str = "ミリア";
    const LINE_B: &str = "ミリアが扉を開けた。";
    const LINE_C: &str = "空がとても青い。";
    const LINE_D: &str = "風が静かに吹く。";

    #[derive(Default)]
    struct Shared {
        started: Vec<String>,
        a_finished: bool,
        b_saw_alice: bool,
        b_started_before_a_finished: bool,
        c_and_d_ran_during_a: bool,
    }

    #[derive(Clone)]
    struct LookaheadBackend {
        shared: Arc<(Mutex<Shared>, Condvar)>,
    }

    impl Backend for LookaheadBackend {
        fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
            BackendCaps {
                output: StructuredOutput::RootSchema,
                judgment: None,
                template_options: false,
                max_parallel_requests: 4,
                context_window: Some(4096),
                streaming: Some(false),
                sampling: Some(false),
                batch_of_lines: true,
                conversation: false,
                tokenizer: false,
            }
        }
        fn dispatch_width(&self, _: &BackendCaps) -> crate::harness::DispatchWidth {
            crate::harness::DispatchWidth::managed(vec![1, 2, 4])
        }
        fn fork(&self) -> Box<dyn Backend> {
            Box::new(self.clone())
        }
        fn request_address(&self, _: &Profile) -> String {
            "lookahead-fixture".into()
        }
        fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
            (true, Vec::new())
        }
        fn translate(
            &self,
            _: &Profile,
            request: BackendRequest<'_>,
            _: u64,
        ) -> anyhow::Result<BackendResponse> {
            let messages = request.body["messages"].as_array().unwrap();
            let system = messages[0]["content"].as_str().unwrap_or("");
            let user = messages[1]["content"].as_str().unwrap_or("");
            let row = parse_batch_rows(user).unwrap();
            let src = row[0].clone();
            let (lock, cvar) = &*self.shared;
            let answer = if src == NAME_A {
                let mut state = lock.lock().unwrap();
                state.started.push(src);
                cvar.notify_all();
                // Wait until BOTH independent batches C and D have started while A is running.
                let deadline = Instant::now() + Duration::from_secs(2);
                while !(state.started.iter().any(|s| s == LINE_C)
                    && state.started.iter().any(|s| s == LINE_D))
                {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let (g, _) = cvar.wait_timeout(state, remaining).unwrap();
                    state = g;
                }
                state.c_and_d_ran_during_a = state.started.iter().any(|s| s == LINE_C)
                    && state.started.iter().any(|s| s == LINE_D);
                state.a_finished = true;
                cvar.notify_all();
                "Milia"
            } else if src == LINE_B {
                let mut state = lock.lock().unwrap();
                state.started.push(src);
                if !state.a_finished {
                    state.b_started_before_a_finished = true;
                }
                state.b_saw_alice = system.contains("Milia");
                cvar.notify_all();
                "Milia opened the door."
            } else if src == LINE_C {
                let mut state = lock.lock().unwrap();
                state.started.push(src);
                cvar.notify_all();
                "The sky is very blue."
            } else if src == LINE_D {
                let mut state = lock.lock().unwrap();
                state.started.push(src);
                cvar.notify_all();
                "The wind blows quietly."
            } else {
                "Other translated line."
            };
            Ok(BackendResponse {
                status: 200,
                raw: String::new(),
                retry_after: None,
                answer: Some(serde_json::to_string(&[answer]).unwrap()),
            })
        }
    }

    let dir = crate::platform::tests::TestDir::new();
    let game_dir = dir.0.clone();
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
    std::fs::write(
        data_dir.join("Actors.json"),
        serde_json::to_string(&json!([null, {
            "id": 1, "name": NAME_A, "nickname": "", "profile": ""
        }]))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        data_dir.join("Map001.json"),
        serde_json::to_string(&json!({
            "displayName": "",
            "events": [null, {
                "id": 1,
                "name": "EV001",
                "pages": [{ "list": [
                    {"code": 401, "indent": 0, "parameters": [LINE_B]},
                    {"code": 401, "indent": 0, "parameters": [LINE_C]},
                    {"code": 401, "indent": 0, "parameters": [LINE_D]},
                    {"code": 0, "indent": 0, "parameters": []}
                ]}]
            }]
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

    let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("parallel_requests".into(), json!(4));
    cfg.insert("characters".into(), json!(false));

    let shared = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
    let backend = LookaheadBackend {
        shared: Arc::clone(&shared),
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let publish_order = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen_published = Arc::new(Mutex::new(HashSet::<String>::new()));
    let order_cb = Arc::clone(&publish_order);
    let seen_cb = Arc::clone(&seen_published);
    let mut ctl = Ctl::silent();
    ctl.answered = Some(Arc::new(move |cache: &TranslationCache| {
        let mut order = order_cb.lock().unwrap();
        let mut seen = seen_cb.lock().unwrap();
        for key in [NAME_A, LINE_B, LINE_C, LINE_D] {
            if cache.get(key).is_some() && seen.insert(key.to_owned()) {
                order.push(key.to_owned());
            }
        }
    }));
    translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Translate {
            again: true,
            limit: None,
        },
        &mut |_| {},
        &ctl,
        Some(managed),
        None,
        None,
    )
    .unwrap();

    let state = shared.0.lock().unwrap();
    assert!(
        state.c_and_d_ran_during_a,
        "independent batches C and D must run while A is in flight; started={:?}",
        state.started
    );
    assert!(
        !state.b_started_before_a_finished,
        "dependent batch B must wait for A to finish"
    );
    assert!(
        state.b_saw_alice,
        "dependent batch B must see A's published glossary term in its prompt"
    );
    let published = publish_order.lock().unwrap();
    assert_eq!(
        *published,
        vec![NAME_A, LINE_B, LINE_C, LINE_D],
        "results must publish in scan order even when C and D finish first"
    );
}

#[test]
fn failing_rows_in_one_batch_retry_in_parallel_on_shared_pool() {
    use crate::llm::backend::{
        Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
    };
    use crate::provider::Profile;
    use std::sync::{Arc, Condvar, Mutex};

    #[derive(Default)]
    struct RetryState {
        in_flight: usize,
        peak: usize,
    }

    #[derive(Clone)]
    struct ParallelRetryBackend {
        state: Arc<(Mutex<RetryState>, Condvar)>,
    }

    impl Backend for ParallelRetryBackend {
        fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
            BackendCaps {
                output: StructuredOutput::RootSchema,
                judgment: None,
                template_options: false,
                max_parallel_requests: 4,
                context_window: Some(4096),
                streaming: Some(false),
                sampling: Some(false),
                batch_of_lines: true,
                conversation: false,
                tokenizer: false,
            }
        }
        fn dispatch_width(&self, _: &BackendCaps) -> crate::harness::DispatchWidth {
            crate::harness::DispatchWidth::managed(vec![1, 2, 4])
        }
        fn fork(&self) -> Box<dyn Backend> {
            Box::new(self.clone())
        }
        fn request_address(&self, _: &Profile) -> String {
            "parallel-retry-fixture".into()
        }
        fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
            (true, Vec::new())
        }
        fn translate(
            &self,
            _: &Profile,
            request: BackendRequest<'_>,
            _: u64,
        ) -> anyhow::Result<BackendResponse> {
            let messages = request.body["messages"].as_array().unwrap();
            let user = messages[1]["content"].as_str().unwrap_or("");
            if let Some(rows) = parse_batch_rows(user) {
                if rows.len() == 8 {
                    // Return 4 valid translations and 4 untranslated echoes so those 4 rows retry.
                    let reply: Vec<String> = rows
                        .iter()
                        .enumerate()
                        .map(|(i, src)| {
                            if i < 4 {
                                src.clone()
                            } else {
                                format!("Valid English line number {i}.")
                            }
                        })
                        .collect();
                    return Ok(BackendResponse {
                        status: 200,
                        raw: String::new(),
                        retry_after: None,
                        answer: Some(serde_json::to_string(&reply).unwrap()),
                    });
                }
            }
            // Single-line retry: wait until all 4 retries overlap on the shared pool.
            let (lock, cvar) = &*self.state;
            {
                let mut st = lock.lock().unwrap();
                st.in_flight += 1;
                st.peak = st.peak.max(st.in_flight);
                cvar.notify_all();
                let deadline = Instant::now() + Duration::from_secs(2);
                while st.peak < 4 {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let (g, _) = cvar.wait_timeout(st, remaining).unwrap();
                    st = g;
                }
                st.in_flight -= 1;
            }
            Ok(BackendResponse {
                status: 200,
                raw: String::new(),
                retry_after: None,
                answer: Some("Retried English translation.".into()),
            })
        }
    }

    let dir = crate::platform::tests::TestDir::new();
    let game_dir = dir.0.clone();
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
    let lines = [
        "地下室の扉を開けてください。",
        "古い鍵を机の上で見つけた。",
        "森の奥から風が吹いてくる。",
        "明日の朝にまた出発しよう。",
        "宿屋で少し休むことにした。",
        "道具屋で薬を三つ買った。",
        "橋の向こうに小さな村がある。",
        "星空がとてもきれいに見えた。",
    ];
    // Give each line its own event (scene) so promoting line 9 moves its scene
    // strictly ahead of line 8's scene.
    let mut events: Vec<serde_json::Value> = vec![serde_json::Value::Null];
    for (i, line) in lines.iter().enumerate() {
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

    let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(8));
    cfg.insert("parallel_requests".into(), json!(4));
    cfg.insert("characters".into(), json!(false));

    let state = Arc::new((Mutex::new(RetryState::default()), Condvar::new()));
    let backend = ParallelRetryBackend {
        state: Arc::clone(&state),
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let ctl = Ctl::silent();
    let stats = translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Translate {
            again: true,
            limit: None,
        },
        &mut |_| {},
        &ctl,
        Some(managed),
        None,
        None,
    )
    .unwrap();
    assert_eq!(stats.translated, 8);
    assert!(stats.failed.is_empty());
    let peak = state.0.lock().unwrap().peak;
    assert!(
        peak >= 4,
        "4 failing rows on a 4-slot server must overlap in time (peak={peak})"
    );
}

#[test]
fn autofix_refills_past_slow_line_and_promotes_newly_seen_line() {
    use crate::llm::backend::{
        Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
    };
    use crate::provider::Profile;
    use std::sync::{Arc, Condvar, Mutex};

    if !rpgt_test_support::test_home::in_isolated_home(
        "pipeline::tests::autofix_refills_past_slow_line_and_promotes_newly_seen_line",
    ) {
        return;
    }
    let game_dir = crate::config::app_dir().join("fixture");
    let lines: Vec<String> = (0..10)
        .map(|i| format!("冒険の記録その{i}を確認した。"))
        .collect();
    let slow_line = lines[0].clone();
    let fast_line = lines[1].clone();
    let promoted_line = lines[9].clone();
    let background_line = lines[8].clone();

    #[derive(Default)]
    struct RefillState {
        started: Vec<String>,
        promoted_sent: bool,
        next_started_before_slow_finished: bool,
    }

    #[derive(Clone)]
    struct RefillBackend {
        state: Arc<(Mutex<RefillState>, Condvar)>,
        ctl: Ctl,
        slow_line: String,
        fast_line: String,
        promoted_line: String,
        background_line: String,
    }

    impl Backend for RefillBackend {
        fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
            BackendCaps {
                output: StructuredOutput::RootSchema,
                judgment: None,
                template_options: false,
                max_parallel_requests: 8,
                context_window: Some(4096),
                streaming: Some(false),
                sampling: Some(false),
                batch_of_lines: true,
                conversation: false,
                tokenizer: false,
            }
        }
        fn dispatch_width(&self, _: &BackendCaps) -> crate::harness::DispatchWidth {
            crate::harness::DispatchWidth::managed(vec![1, 2, 4, 8])
        }
        fn fork(&self) -> Box<dyn Backend> {
            Box::new(self.clone())
        }
        fn request_address(&self, _: &Profile) -> String {
            "autofix-refill-fixture".into()
        }
        fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
            (true, Vec::new())
        }
        fn translate(
            &self,
            _: &Profile,
            request: BackendRequest<'_>,
            _: u64,
        ) -> anyhow::Result<BackendResponse> {
            let messages = request.body["messages"].as_array().unwrap();
            let user = messages[1]["content"].as_str().unwrap_or("");
            let row = parse_batch_rows(user).unwrap();
            let src = row[0].clone();
            let (lock, cvar) = &*self.state;
            if src == self.slow_line {
                let mut st = lock.lock().unwrap();
                st.started.push(src);
                // Promote line 9 while the first wave is in flight so it jumps ahead of line 8.
                if !st.promoted_sent {
                    st.promoted_sent = true;
                    self.ctl.promote(vec![self.promoted_line.clone()]);
                }
                cvar.notify_all();
                // Wait until wave-2 line starts while slow line 0 is still running!
                let deadline = Instant::now() + Duration::from_secs(2);
                while !st.started.iter().any(|s| s == &self.promoted_line) {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let (g, _) = cvar.wait_timeout(st, remaining).unwrap();
                    st = g;
                }
                st.next_started_before_slow_finished =
                    st.started.iter().any(|s| s == &self.promoted_line);
            } else if src == self.promoted_line || src == self.background_line {
                let mut st = lock.lock().unwrap();
                st.started.push(src);
                cvar.notify_all();
            } else if src == self.fast_line {
                // Wait until line 0 has queued the promotion, then finish immediately to free
                // exactly one slot so the promoted line must be picked ahead of background_line.
                let mut st = lock.lock().unwrap();
                st.started.push(src);
                cvar.notify_all();
                let deadline = Instant::now() + Duration::from_secs(2);
                while !st.promoted_sent {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let (g, _) = cvar.wait_timeout(st, remaining).unwrap();
                    st = g;
                }
            } else {
                // Hold the remaining wave-1 slots until promoted_line has started, so only
                // fast_line's single freed slot is available when promotion is absorbed.
                let mut st = lock.lock().unwrap();
                st.started.push(src);
                cvar.notify_all();
                let deadline = Instant::now() + Duration::from_secs(2);
                while !st.started.iter().any(|s| s == &self.promoted_line) {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let (g, _) = cvar.wait_timeout(st, remaining).unwrap();
                    st = g;
                }
            }
            Ok(BackendResponse {
                status: 200,
                raw: String::new(),
                retry_after: None,
                answer: Some(serde_json::to_string(&["Checked the adventure log."]).unwrap()),
            })
        }
    }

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
    // Give each line its own event (scene) so promoting line 9 moves its scene
    // strictly ahead of line 8's scene.
    let mut events: Vec<serde_json::Value> = vec![serde_json::Value::Null];
    for (i, line) in lines.iter().enumerate() {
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

    let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("parallel_requests".into(), json!(8));
    cfg.insert("characters".into(), json!(false));

    let ctl = Ctl::silent();
    let state = Arc::new((Mutex::new(RefillState::default()), Condvar::new()));
    let backend = RefillBackend {
        state: Arc::clone(&state),
        ctl: ctl.clone(),
        slow_line,
        fast_line,
        promoted_line: promoted_line.clone(),
        background_line: background_line.clone(),
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let wanted: HashSet<String> = lines.iter().cloned().collect();
    let stats = translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Live(&wanted),
        &mut |_| {},
        &ctl,
        Some(managed),
        None,
        None,
    )
    .unwrap();
    assert_eq!(stats.translated, 10);
    let st = state.0.lock().unwrap();
    assert!(
        st.next_started_before_slow_finished,
        "Auto fix must refill and start the next line before the slow line finishes; started={:?}",
        st.started
    );
    let pos_promoted = st
        .started
        .iter()
        .position(|s| s == &promoted_line)
        .expect("promoted line started");
    let pos_background = st
        .started
        .iter()
        .position(|s| s == &background_line)
        .expect("background line started");
    assert!(
        pos_promoted < pos_background,
        "newly seen promoted line must start ahead of background line; started={:?}",
        st.started
    );
}

#[test]
fn parallel_pool_produces_identical_prompts_and_answers_to_single_slot() {
    use crate::llm::backend::{
        Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
    };
    use crate::provider::Profile;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct RecordingBackend {
        width: usize,
        prompts: Arc<Mutex<Vec<(String, String)>>>,
    }

    impl Backend for RecordingBackend {
        fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
            BackendCaps {
                output: StructuredOutput::RootSchema,
                judgment: None,
                template_options: false,
                max_parallel_requests: self.width,
                context_window: Some(4096),
                streaming: Some(false),
                sampling: Some(false),
                batch_of_lines: true,
                conversation: false,
                tokenizer: false,
            }
        }
        fn dispatch_width(&self, _: &BackendCaps) -> crate::harness::DispatchWidth {
            if self.width == 1 {
                crate::harness::DispatchWidth::managed(vec![1])
            } else {
                crate::harness::DispatchWidth::managed(vec![1, 2, self.width])
            }
        }
        fn fork(&self) -> Box<dyn Backend> {
            Box::new(self.clone())
        }
        fn request_address(&self, _: &Profile) -> String {
            "recording-fixture".into()
        }
        fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
            (true, Vec::new())
        }
        fn translate(
            &self,
            _: &Profile,
            request: BackendRequest<'_>,
            _: u64,
        ) -> anyhow::Result<BackendResponse> {
            let messages = request.body["messages"].as_array().unwrap();
            let system = messages[0]["content"].as_str().unwrap_or("").to_owned();
            let user = messages[1]["content"].as_str().unwrap_or("").to_owned();
            self.prompts
                .lock()
                .unwrap()
                .push((system.clone(), user.clone()));
            if let Some(rows) = parse_batch_rows(&user) {
                let reply: Vec<String> = rows
                    .iter()
                    .map(|src| match src.as_str() {
                        "セレン" => "Selen".into(),
                        "セレンが橋を渡った。" => "Selen crossed the bridge.".into(),
                        "森の奥で光が見えた。" => {
                            "A light appeared deep in the forest.".into()
                        }
                        "古い地図を開いた。" => "Opened the old map.".into(),
                        // Trigger a single-line retry on this row in the batch reply.
                        "港に船が着いた。" => src.clone(),
                        other => format!("Translated: {other}"),
                    })
                    .collect();
                return Ok(BackendResponse {
                    status: 200,
                    raw: String::new(),
                    retry_after: None,
                    answer: Some(serde_json::to_string(&reply).unwrap()),
                });
            }
            Ok(BackendResponse {
                status: 200,
                raw: String::new(),
                retry_after: None,
                answer: Some("A ship arrived at the harbor.".into()),
            })
        }
    }

    let run_with_width = |width: usize| {
        let dir = crate::platform::tests::TestDir::new();
        let game_dir = dir.0.join("game");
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
        std::fs::write(
            data_dir.join("Actors.json"),
            serde_json::to_string(&json!([null, {
                "id": 1, "name": "セレン", "nickname": "", "profile": ""
            }]))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            data_dir.join("Map001.json"),
            serde_json::to_string(&json!({
                "displayName": "",
                "events": [null, {
                    "id": 1,
                    "name": "EV001",
                    "pages": [{ "list": [
                        {"code": 401, "indent": 0, "parameters": ["セレンが橋を渡った。"]},
                        {"code": 401, "indent": 0, "parameters": ["森の奥で光が見えた。"]},
                        {"code": 401, "indent": 0, "parameters": ["古い地図を開いた。"]},
                        {"code": 401, "indent": 0, "parameters": ["港に船が着いた。"]},
                        {"code": 0, "indent": 0, "parameters": []}
                    ]}]
                }]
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

        let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
        let mut cfg = Settings::default();
        cfg.insert("source_language".into(), json!("Japanese"));
        cfg.insert("target_language".into(), json!("English"));
        cfg.insert("batch_strings".into(), json!(1));
        cfg.insert("parallel_requests".into(), json!(width));
        cfg.insert("characters".into(), json!(false));

        let prompts = Arc::new(Mutex::new(Vec::new()));
        let backend = RecordingBackend {
            width,
            prompts: Arc::clone(&prompts),
        };
        let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
        let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
            Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
        };
        let managed = ManagedTranslation {
            profile,
            connect: &mut connect,
            judge: None,
        };
        let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
        let ctl = Ctl::silent();
        translate_game_inner(
            &game,
            &mut cfg,
            scancfg.as_ref(),
            plan::Scope::Translate {
                again: true,
                limit: None,
            },
            &mut |_| {},
            &ctl,
            Some(managed),
            None,
            None,
        )
        .unwrap();
        let cache = TranslationCache::for_game(&game.path, "Japanese", "English").unwrap();
        let answers: BTreeMap<String, String> = [
            "セレン",
            "セレンが橋を渡った。",
            "森の奥で光が見えた。",
            "古い地図を開いた。",
            "港に船が着いた。",
        ]
        .into_iter()
        .map(|k| (k.to_owned(), cache.get(k).unwrap().to_owned()))
        .collect();
        let mut recorded = prompts.lock().unwrap().clone();
        recorded.sort();
        (recorded, answers)
    };

    let (prompts_1, answers_1) = run_with_width(1);
    let (prompts_4, answers_4) = run_with_width(4);
    assert_eq!(prompts_1, prompts_4, "prompts must be identical");
    assert_eq!(answers_1, answers_4, "answers must be identical");
}

#[derive(Clone)]
struct ClockedBatchBackend {
    clock_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    step_ms: u64,
}

impl crate::llm::backend::Backend for ClockedBatchBackend {
    fn capabilities(
        &self,
        _: &crate::provider::Profile,
        _: &Settings,
    ) -> crate::llm::backend::BackendCaps {
        crate::llm::backend::BackendCaps {
            output: crate::llm::backend::StructuredOutput::RootSchema,
            judgment: None,
            template_options: false,
            max_parallel_requests: 1,
            context_window: Some(4096),
            streaming: Some(false),
            sampling: Some(false),
            batch_of_lines: true,
            conversation: false,
            tokenizer: false,
        }
    }
    fn dispatch_width(
        &self,
        _: &crate::llm::backend::BackendCaps,
    ) -> crate::harness::DispatchWidth {
        crate::harness::DispatchWidth::managed(vec![1])
    }
    fn fork(&self) -> Box<dyn crate::llm::backend::Backend> {
        Box::new(self.clone())
    }
    fn request_address(&self, _: &crate::provider::Profile) -> String {
        "clocked-fixture".into()
    }
    fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
        (true, Vec::new())
    }
    fn translate(
        &self,
        _: &crate::provider::Profile,
        request: crate::llm::backend::BackendRequest<'_>,
        _: u64,
    ) -> anyhow::Result<crate::llm::backend::BackendResponse> {
        self.clock_ms
            .fetch_add(self.step_ms, std::sync::atomic::Ordering::Relaxed);
        let messages = request.body["messages"].as_array().unwrap();
        let user = messages[1]["content"].as_str().unwrap_or("");
        let rows = parse_batch_rows(user).expect("batch request");
        let reply: Vec<String> = rows
            .iter()
            .map(|src| {
                let num = src
                    .chars()
                    .filter(|c| c.is_ascii_digit())
                    .collect::<String>();
                format!("The old village road number {num} continues onward.")
            })
            .collect();
        Ok(crate::llm::backend::BackendResponse {
            status: 200,
            raw: String::new(),
            retry_after: None,
            answer: Some(serde_json::to_string(&reply).unwrap()),
        })
    }
}

fn make_numbered_game(root: &std::path::Path, count: usize) -> (Game, Vec<String>) {
    let game_dir = root.join("game");
    let data_dir = game_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(game_dir.join("js")).unwrap();
    std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
    std::fs::write(
        data_dir.join("System.json"),
        serde_json::to_string(&json!({
            "gameTitle": "",
            "locale": "ja_JP",
            "terms": {"basic": [], "commands": [], "params": [], "messages": {}},
            "weaponTypes": [], "armorTypes": [], "elements": [], "skillTypes": []
        }))
        .unwrap(),
    )
    .unwrap();
    let lines: Vec<String> = (1..=count)
        .map(|i| format!("古い村の道が {i} 番目まで続いている。"))
        .collect();
    let mut commands: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| json!({"code": 401, "indent": 0, "parameters": [line]}))
        .collect();
    commands.push(json!({"code": 0, "indent": 0, "parameters": []}));
    std::fs::write(
        data_dir.join("Map001.json"),
        serde_json::to_string(&json!({
            "displayName": "",
            "events": [null, {
                "id": 1,
                "name": "EV001",
                "pages": [{"list": commands}]
            }]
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
    (Game::detect(&game_dir.to_string_lossy()).unwrap(), lines)
}

#[test]
fn normal_translate_checkpoints_cache_at_most_once_per_10s() {
    use std::sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc,
    };

    let home = crate::runtime::tests::TestHome::new();
    let (game, lines) = make_numbered_game(home.path(), 30);
    let cache_path = home.path().join("cache.json");
    let mut cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
    let writes_before = crate::cache::body_write_count(&cache_path);

    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("parallel_requests".into(), json!(1));
    cfg.insert("characters".into(), json!(false));

    let base = Instant::now();
    let clock_ms = Arc::new(AtomicU64::new(0));
    let backend = ClockedBatchBackend {
        clock_ms: Arc::clone(&clock_ms),
        step_ms: 1_000,
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(
            cfg,
            crate::provider::Profile::default(),
            None,
            Box::new(backend.clone()),
        )
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let mut ctl = Ctl::silent();
    let clock_read = Arc::clone(&clock_ms);
    ctl.clock = Some(Arc::new(move || {
        base + Duration::from_millis(clock_read.load(Relaxed))
    }));

    translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Translate {
            again: true,
            limit: None,
        },
        &mut |_| {},
        &ctl,
        Some(managed),
        Some(&mut cache),
        None,
    )
    .unwrap();

    let writes = crate::cache::body_write_count(&cache_path) - writes_before;
    // 30 batches at 1 s each = 30 s simulated time:
    // periodic checkpoints at t = 10 s and t = 20 s, plus the final write.
    assert_eq!(
        writes, 3,
        "expected 2 periodic 10 s checkpoints plus 1 final write over 30 simulated seconds"
    );
    let saved = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
    for line in &lines {
        assert!(saved.get(line).is_some(), "missing cached line: {line}");
    }
}

#[test]
fn stop_mid_run_flushes_all_accepted_answers_to_cache() {
    use std::sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
        Arc,
    };

    let home = crate::runtime::tests::TestHome::new();
    let (game, lines) = make_numbered_game(home.path(), 20);
    let cache_path = home.path().join("cache.json");
    let mut cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
    let writes_before = crate::cache::body_write_count(&cache_path);

    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("parallel_requests".into(), json!(1));
    cfg.insert("characters".into(), json!(false));

    let base = Instant::now();
    let clock_ms = Arc::new(AtomicU64::new(0));
    let backend = ClockedBatchBackend {
        clock_ms: Arc::clone(&clock_ms),
        step_ms: 500,
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(
            cfg,
            crate::provider::Profile::default(),
            None,
            Box::new(backend.clone()),
        )
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let mut ctl = Ctl::silent();
    let clock_read = Arc::clone(&clock_ms);
    ctl.clock = Some(Arc::new(move || {
        base + Duration::from_millis(clock_read.load(Relaxed))
    }));
    let cancel = ctl.cancel_trigger();
    let seen_count = Arc::new(AtomicUsize::new(0));
    let writes_at_stop = Arc::new(AtomicUsize::new(usize::MAX));
    let seen_cb = Arc::clone(&seen_count);
    let writes_cb = Arc::clone(&writes_at_stop);
    let path_cb = cache_path.clone();
    ctl.answered = Some(Arc::new(move |_| {
        if seen_cb.fetch_add(1, Relaxed) + 1 == 7 {
            writes_cb.store(
                crate::cache::body_write_count(&path_cb) - writes_before,
                Relaxed,
            );
            cancel();
        }
    }));

    translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Translate {
            again: true,
            limit: None,
        },
        &mut |_| {},
        &ctl,
        Some(managed),
        Some(&mut cache),
        None,
    )
    .unwrap();

    assert_eq!(
        writes_at_stop.load(Relaxed),
        0,
        "no periodic cache write should occur at 3.5 s (< 10 s) before Stop"
    );
    let writes = crate::cache::body_write_count(&cache_path) - writes_before;
    assert_eq!(writes, 1, "Stop must flush the cache once");
    let saved = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
    for line in &lines[..7] {
        assert!(
            saved.get(line).is_some(),
            "accepted line before Stop must be in the cache file: {line}"
        );
    }
    assert_eq!(
        saved.len(),
        7,
        "only the 7 lines accepted before Stop should be cached"
    );
}

#[test]
fn guest_handoff_mid_run_flushes_cache_before_guest_proceeds() {
    use std::sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
        Arc, Mutex,
    };

    let home = crate::runtime::tests::TestHome::new();
    let (game, lines) = make_numbered_game(home.path(), 10);
    let cache_path = home.path().join("cache.json");
    let mut cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
    let writes_before = crate::cache::body_write_count(&cache_path);

    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("parallel_requests".into(), json!(1));
    cfg.insert("characters".into(), json!(false));

    let base = Instant::now();
    let clock_ms = Arc::new(AtomicU64::new(0));
    let backend = ClockedBatchBackend {
        clock_ms: Arc::clone(&clock_ms),
        step_ms: 500,
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(
            cfg,
            crate::provider::Profile::default(),
            None,
            Box::new(backend.clone()),
        )
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let guests = Arc::new(Guests::default());
    let _turn = guests.lock_turn();
    let mut ctl = Ctl::silent();
    ctl.guests = Some(Arc::clone(&guests));
    let clock_read = Arc::clone(&clock_ms);
    ctl.clock = Some(Arc::new(move || {
        base + Duration::from_millis(clock_read.load(Relaxed))
    }));

    let seen_count = Arc::new(AtomicUsize::new(0));
    let writes_before_guest = Arc::new(AtomicUsize::new(usize::MAX));
    let guest_saw_cached = Arc::new(Mutex::new(Vec::<bool>::new()));
    let guest_writes_seen = Arc::new(AtomicUsize::new(0));
    let guest_handle = Arc::new(Mutex::new(None));

    let seen_cb = Arc::clone(&seen_count);
    let writes_cb = Arc::clone(&writes_before_guest);
    let guest_saw_cb = Arc::clone(&guest_saw_cached);
    let guest_writes_cb = Arc::clone(&guest_writes_seen);
    let handle_cb = Arc::clone(&guest_handle);
    let guests_cb = Arc::clone(&guests);
    let path_cb = cache_path.clone();
    let first_five: Vec<String> = lines[..5].to_vec();

    ctl.answered = Some(Arc::new(move |_| {
        if seen_cb.fetch_add(1, Relaxed) + 1 == 5 {
            writes_cb.store(
                crate::cache::body_write_count(&path_cb) - writes_before,
                Relaxed,
            );
            // Register the waiting guest synchronously before publish_one
            // returns so the next loop iteration hands off before batch 6.
            let mut guest = guests_cb.enter();
            let guests_t = Arc::clone(&guests_cb);
            let path_t = path_cb.clone();
            let first_five_t = first_five.clone();
            let saw_t = Arc::clone(&guest_saw_cb);
            let gw_t = Arc::clone(&guest_writes_cb);
            *handle_cb.lock().unwrap() = Some(std::thread::spawn(move || {
                match guest.wait_for_turn(&guests_t, || false, || false) {
                    guests::TurnWait::Served => {
                        gw_t.store(
                            crate::cache::body_write_count(&path_t) - writes_before,
                            Relaxed,
                        );
                        let disk = TranslationCache::at(path_t, "Japanese", "English").unwrap();
                        let present: Vec<bool> = first_five_t
                            .iter()
                            .map(|line| disk.get(line).is_some())
                            .collect();
                        *saw_t.lock().unwrap() = present;
                    }
                    _ => panic!("expected guest to be served mid-run"),
                }
            }));
        }
    }));

    translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Translate {
            again: true,
            limit: None,
        },
        &mut |_| {},
        &ctl,
        Some(managed),
        Some(&mut cache),
        None,
    )
    .unwrap();

    if let Some(handle) = guest_handle.lock().unwrap().take() {
        handle.join().unwrap();
    } else {
        panic!("guest thread was never spawned");
    }

    assert_eq!(
        writes_before_guest.load(Relaxed),
        0,
        "no periodic cache write should occur at 2.5 s (< 10 s) before guest handoff"
    );
    assert_eq!(
        guest_writes_seen.load(Relaxed),
        1,
        "guest handoff must flush the cache before the guest proceeds"
    );
    assert_eq!(
        *guest_saw_cached.lock().unwrap(),
        vec![true; 5],
        "guest must see all 5 previously answered lines in the cache file"
    );
    let writes = crate::cache::body_write_count(&cache_path) - writes_before;
    assert_eq!(
        writes, 2,
        "expected 1 flush at guest handoff plus 1 final flush at run completion"
    );
    let saved = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
    for line in &lines {
        assert!(saved.get(line).is_some(), "missing cached line: {line}");
    }
}

fn make_common_events_game(root: &std::path::Path, count: usize) -> (Game, Vec<String>) {
    let game_dir = root.join("game");
    let data_dir = game_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(game_dir.join("js")).unwrap();
    std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
    std::fs::write(game_dir.join("js/plugins.js"), "var $plugins = [];").unwrap();
    std::fs::write(
        data_dir.join("System.json"),
        serde_json::to_string(&json!({
            "gameTitle": "",
            "locale": "ja_JP",
            "terms": {"basic": [], "commands": [], "params": [], "messages": {}},
            "weaponTypes": [], "armorTypes": [], "elements": [], "skillTypes": []
        }))
        .unwrap(),
    )
    .unwrap();
    let lines: Vec<String> = (1..=count)
        .map(|i| format!("古い森の奥で {i} 番目の記憶が蘇る。"))
        .collect();
    let mut commands: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| json!({"code": 401, "indent": 0, "parameters": [line]}))
        .collect();
    commands.push(json!({"code": 0, "indent": 0, "parameters": []}));
    std::fs::write(
        data_dir.join("CommonEvents.json"),
        serde_json::to_string(&json!([null, {
            "id": 1,
            "name": "Story",
            "list": commands
        }]))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(game_dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();
    (Game::detect(&game_dir.to_string_lossy()).unwrap(), lines)
}

#[test]
fn live_translate_keeps_slots_busy_while_slow_publish_runs_in_background() {
    use crate::llm::backend::{
        Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
    };
    use crate::provider::Profile;
    use std::sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst},
        Arc, Mutex,
    };

    #[derive(Clone)]
    struct SlowSlotBackend {
        slots: usize,
        delay: Duration,
        in_flight: Arc<AtomicUsize>,
        peak_in_flight: Arc<AtomicUsize>,
        publishing: Arc<AtomicBool>,
        peak_during_publish: Arc<AtomicUsize>,
        total_req_ns: Arc<AtomicU64>,
        span: Arc<Mutex<(Option<Instant>, Option<Instant>)>>,
    }

    impl Backend for SlowSlotBackend {
        fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
            BackendCaps {
                output: StructuredOutput::RootSchema,
                judgment: None,
                template_options: false,
                max_parallel_requests: self.slots,
                context_window: Some(4096),
                streaming: Some(false),
                sampling: Some(false),
                batch_of_lines: false,
                conversation: false,
                tokenizer: false,
            }
        }
        fn dispatch_width(&self, _: &BackendCaps) -> crate::harness::DispatchWidth {
            crate::harness::DispatchWidth::managed(vec![self.slots])
        }
        fn fork(&self) -> Box<dyn Backend> {
            Box::new(self.clone())
        }
        fn request_address(&self, _: &Profile) -> String {
            "slow-slot-fixture".into()
        }
        fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
            (true, Vec::new())
        }
        fn translate(
            &self,
            _: &Profile,
            request: BackendRequest<'_>,
            _: u64,
        ) -> anyhow::Result<BackendResponse> {
            let started = Instant::now();
            {
                let mut span = self.span.lock().unwrap();
                span.0.get_or_insert(started);
            }
            let now_active = self.in_flight.fetch_add(1, SeqCst) + 1;
            self.peak_in_flight.fetch_max(now_active, SeqCst);
            if self.publishing.load(SeqCst) {
                self.peak_during_publish.fetch_max(now_active, SeqCst);
            }
            std::thread::sleep(self.delay);
            if self.publishing.load(SeqCst) {
                let current = self.in_flight.load(SeqCst);
                self.peak_during_publish.fetch_max(current, SeqCst);
            }
            let ended = Instant::now();
            self.total_req_ns
                .fetch_add(ended.duration_since(started).as_nanos() as u64, SeqCst);
            {
                let mut span = self.span.lock().unwrap();
                span.1 = Some(ended);
            }
            self.in_flight.fetch_sub(1, SeqCst);

            let messages = request.body["messages"].as_array().unwrap();
            let user = messages[1]["content"].as_str().unwrap_or("");
            let rows = parse_batch_rows(user).expect("batch request");
            let reply: Vec<String> = rows
                .iter()
                .map(|src| {
                    let num: String = src.chars().filter(|c| c.is_ascii_digit()).collect();
                    format!("Memory number {num} returns.")
                })
                .collect();
            Ok(BackendResponse {
                status: 200,
                raw: String::new(),
                retry_after: None,
                answer: Some(serde_json::to_string(&reply).unwrap()),
            })
        }
    }

    let home = crate::runtime::tests::TestHome::new();
    let (game, lines) = make_common_events_game(home.path(), 32);
    let copy = home.path().join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    let cache_path = home.path().join("cache.json");
    let mut cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();

    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("characters".into(), json!(false));
    cfg.insert("translation_mode".into(), json!("load_time"));

    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak_in_flight = Arc::new(AtomicUsize::new(0));
    let publishing = Arc::new(AtomicBool::new(false));
    let peak_during_publish = Arc::new(AtomicUsize::new(0));
    let total_req_ns = Arc::new(AtomicU64::new(0));
    let span = Arc::new(Mutex::new((None, None)));

    let target_game = game.path.clone();
    let pub_flag = Arc::clone(&publishing);
    let active_for_hook = Arc::clone(&in_flight);
    let peak_pub_for_hook = Arc::clone(&peak_during_publish);
    struct ResetHook(Option<crate::engine::mvmz::translation_file::WriteLiveHook>);
    impl Drop for ResetHook {
        fn drop(&mut self) {
            crate::engine::mvmz::translation_file::set_write_live_hook(self.0.take());
        }
    }
    let prev =
        crate::engine::mvmz::translation_file::set_write_live_hook(Some(Arc::new(move |path| {
            if path == target_game {
                pub_flag.store(true, SeqCst);
                let deadline = Instant::now() + Duration::from_millis(500);
                while Instant::now() < deadline {
                    peak_pub_for_hook.fetch_max(active_for_hook.load(SeqCst), SeqCst);
                    std::thread::sleep(Duration::from_millis(10));
                }
                pub_flag.store(false, SeqCst);
            }
        })));
    let _reset = ResetHook(prev);

    let backend = SlowSlotBackend {
        slots: 8,
        delay: Duration::from_millis(120),
        in_flight: Arc::clone(&in_flight),
        peak_in_flight: Arc::clone(&peak_in_flight),
        publishing: Arc::clone(&publishing),
        peak_during_publish: Arc::clone(&peak_during_publish),
        total_req_ns: Arc::clone(&total_req_ns),
        span: Arc::clone(&span),
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let mut ctl = Ctl::silent();
    ctl.live_copy = Some(copy.clone());

    translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Translate {
            again: true,
            limit: None,
        },
        &mut |_| {},
        &ctl,
        Some(managed),
        Some(&mut cache),
        None,
    )
    .unwrap();

    let (first_start, last_end) = *span.lock().unwrap();
    let elapsed_ns = last_end
        .unwrap()
        .duration_since(first_start.unwrap())
        .as_nanos() as f64;
    let avg_in_flight = total_req_ns.load(SeqCst) as f64 / elapsed_ns.max(1.0);
    assert!(
        peak_during_publish.load(SeqCst) > 1,
        "server must see > 1 concurrent request while slow publish runs (saw {})",
        peak_during_publish.load(SeqCst)
    );
    assert!(
        avg_in_flight >= 6.0,
        "expected >= 6.0 average concurrent requests across 8 slots during 500 ms publish, got {avg_in_flight:.2} (peak {})",
        peak_in_flight.load(SeqCst)
    );
    let saved = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
    for line in &lines {
        assert!(saved.get(line).is_some(), "missing cached line: {line}");
    }
    let place = crate::engine::mvmz::translation_file::Place::new(&game, "Japanese", "English");
    let tf = crate::engine::mvmz::translation_file::read(&place.existing().unwrap()).unwrap();
    let ops = tf["live"]["files"]["data/CommonEvents.json"]
        .as_array()
        .expect("live operations for CommonEvents.json");
    assert_eq!(ops.len(), lines.len());
}

#[test]
fn live_translate_coalesces_write_live_and_checkpoints_cache_every_10s() {
    const SUBPROCESS: &str = "RPGMRT_LIVE_COALESCE_CHILD";
    if std::env::var_os(SUBPROCESS).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "pipeline::tests::live_translate_coalesces_write_live_and_checkpoints_cache_every_10s",
                "--nocapture",
            ])
            .env(SUBPROCESS, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    use std::sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc,
    };

    let home = crate::runtime::tests::TestHome::new();
    let (game, lines) = make_common_events_game(home.path(), 20);
    let copy = home.path().join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    let cache_path = home.path().join("cache.json");
    let mut cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
    let cache_writes_before = crate::cache::body_write_count(&cache_path);
    let live_calls_before = crate::engine::mvmz::translation_file::write_live_calls();

    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("parallel_requests".into(), json!(1));
    cfg.insert("characters".into(), json!(false));
    cfg.insert("translation_mode".into(), json!("load_time"));

    let base = Instant::now();
    let clock_ms = Arc::new(AtomicU64::new(0));
    let backend = ClockedBatchBackend {
        clock_ms: Arc::clone(&clock_ms),
        step_ms: 50,
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(
            cfg,
            crate::provider::Profile::default(),
            None,
            Box::new(backend.clone()),
        )
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let mut ctl = Ctl::silent();
    ctl.live_copy = Some(copy);
    let clock_read = Arc::clone(&clock_ms);
    ctl.clock = Some(Arc::new(move || {
        base + Duration::from_millis(clock_read.load(Relaxed))
    }));

    translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Translate {
            again: true,
            limit: None,
        },
        &mut |_| {},
        &ctl,
        Some(managed),
        Some(&mut cache),
        None,
    )
    .unwrap();

    let live_calls = crate::engine::mvmz::translation_file::write_live_calls() - live_calls_before;
    let cache_writes = crate::cache::body_write_count(&cache_path) - cache_writes_before;
    // 20 batches in 1.0 s simulated time (one 2 s interval): at most 1 periodic + 1 final publish.
    assert!(
        live_calls <= 2,
        "expected <= 2 write_live calls over 20 batches in one interval, got {live_calls}"
    );
    // 1.0 s < 10 s checkpoint interval: only the final flush writes the cache.
    assert_eq!(
        cache_writes, 1,
        "expected 1 final cache write in < 10 s simulated time, got {cache_writes}"
    );
    let saved = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
    for line in &lines {
        assert!(saved.get(line).is_some(), "missing cached line: {line}");
    }
    let place = crate::engine::mvmz::translation_file::Place::new(&game, "Japanese", "English");
    let tf = crate::engine::mvmz::translation_file::read(&place.existing().unwrap()).unwrap();
    let ops = tf["live"]["files"]["data/CommonEvents.json"]
        .as_array()
        .expect("live operations for CommonEvents.json");
    assert_eq!(ops.len(), lines.len());
}

#[test]
fn stop_mid_run_with_live_copy_flushes_pending_answers_to_live_and_cache() {
    use std::sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
        Arc,
    };

    let home = crate::runtime::tests::TestHome::new();
    let (game, lines) = make_numbered_game(home.path(), 20);
    std::fs::write(game.path.join("js/plugins.js"), "var $plugins = [];").unwrap();
    let copy = home.path().join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    let cache_path = home.path().join("cache.json");
    let mut cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();

    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("parallel_requests".into(), json!(1));
    cfg.insert("characters".into(), json!(false));
    cfg.insert("translation_mode".into(), json!("load_time"));

    let base = Instant::now();
    let clock_ms = Arc::new(AtomicU64::new(0));
    let backend = ClockedBatchBackend {
        clock_ms: Arc::clone(&clock_ms),
        step_ms: 100,
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(
            cfg,
            crate::provider::Profile::default(),
            None,
            Box::new(backend.clone()),
        )
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let mut ctl = Ctl::silent();
    ctl.live_copy = Some(copy);
    let clock_read = Arc::clone(&clock_ms);
    ctl.clock = Some(Arc::new(move || {
        base + Duration::from_millis(clock_read.load(Relaxed))
    }));
    let cancel = ctl.cancel_trigger();
    let seen_count = Arc::new(AtomicUsize::new(0));
    let seen_cb = Arc::clone(&seen_count);
    ctl.answered = Some(Arc::new(move |_| {
        if seen_cb.fetch_add(1, Relaxed) + 1 == 7 {
            cancel();
        }
    }));

    translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Translate {
            again: true,
            limit: None,
        },
        &mut |_| {},
        &ctl,
        Some(managed),
        Some(&mut cache),
        None,
    )
    .unwrap();

    let saved = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
    assert_eq!(
        saved.len(),
        7,
        "all 7 lines accepted before Stop must be cached"
    );
    for line in &lines[..7] {
        assert!(saved.get(line).is_some(), "missing cached line: {line}");
    }
    let place = crate::engine::mvmz::translation_file::Place::new(&game, "Japanese", "English");
    let tf = crate::engine::mvmz::translation_file::read(&place.existing().unwrap()).unwrap();
    let ops = tf["live"]["files"]["data/Map001.json"]
        .as_array()
        .expect("live operations for Map001.json");
    assert_eq!(
        ops.len(),
        7,
        "all 7 lines accepted before Stop must reach the translation file's live section"
    );
}

#[test]
fn bg_publisher_skips_unchanged_cache_reloads_and_respects_concurrent_edits() {
    const SUBPROCESS: &str = "RPGMRT_BG_CACHE_RELOAD_CHILD";
    if std::env::var_os(SUBPROCESS).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "pipeline::tests::bg_publisher_skips_unchanged_cache_reloads_and_respects_concurrent_edits",
                "--nocapture",
            ])
            .env(SUBPROCESS, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let home = crate::runtime::tests::TestHome::new();
    let cache_path = home.path().join("cache.json");
    let mut seed = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
    seed.put("最初の行。", "First line.");
    seed.flush().unwrap();
    drop(seed);

    let mut pub_cache = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
    let mut last_disk_rev = crate::cache::file_revision(&cache_path).unwrap();
    let line1 = "森の奥に道がある。";
    let line2 = "古い扉が開いた。";
    pub_cache.put(line1, "Fast 1");
    pub_cache.put(line2, "Fast 2");

    let reloads_before = publish::bg_disk_cache_reloads();
    let parses_before = crate::cache::body_parse_count(&cache_path);

    // Two publishes while the cache file on disk is unchanged: zero reloads, zero parses.
    publish::sync_disk_higher_rank(
        &mut pub_cache,
        &cache_path,
        "Japanese",
        "English",
        &[(line1.to_owned(), "Fast 1".to_owned())],
        &mut last_disk_rev,
    )
    .unwrap();
    publish::sync_disk_higher_rank(
        &mut pub_cache,
        &cache_path,
        "Japanese",
        "English",
        &[(line2.to_owned(), "Fast 2".to_owned())],
        &mut last_disk_rev,
    )
    .unwrap();
    assert_eq!(
        publish::bg_disk_cache_reloads() - reloads_before,
        0,
        "unchanged cache file must not be reloaded across consecutive publishes"
    );
    assert_eq!(
        crate::cache::body_parse_count(&cache_path) - parses_before,
        0,
        "unchanged cache file must not be re-parsed"
    );

    // A concurrent reviewed/edited entry written to disk between publishes is detected and respected.
    let mut editor = TranslationCache::at(cache_path.clone(), "Japanese", "English").unwrap();
    editor.put_entry(
        line2,
        crate::cache::Entry::new(
            "Edited 2 (reviewed)",
            crate::cache::Provenance::new(crate::cache::Pass::Manual, None, true),
        ),
    );
    editor.flush().unwrap();
    drop(editor);

    publish::sync_disk_higher_rank(
        &mut pub_cache,
        &cache_path,
        "Japanese",
        "English",
        &[(line2.to_owned(), "Fast 2".to_owned())],
        &mut last_disk_rev,
    )
    .unwrap();
    assert_eq!(
        publish::bg_disk_cache_reloads() - reloads_before,
        1,
        "modified cache file must trigger one reload"
    );
    assert_eq!(
        pub_cache.get(line2),
        Some("Edited 2 (reviewed)"),
        "concurrent reviewed edit must win over Pass::Fast answer"
    );

    // Subsequent publish with the file unchanged again triggers no extra reload.
    publish::sync_disk_higher_rank(
        &mut pub_cache,
        &cache_path,
        "Japanese",
        "English",
        &[(line1.to_owned(), "Fast 1".to_owned())],
        &mut last_disk_rev,
    )
    .unwrap();
    assert_eq!(
        publish::bg_disk_cache_reloads() - reloads_before,
        1,
        "unchanged cache file after reload must not reload again"
    );
}

#[test]
#[ignore = "measures wall-clock slot use, so it needs the machine to itself: the gates run it alone"]
fn twenty_four_slot_story_run_keeps_ninety_percent_utilisation() {
    use crate::llm::backend::{
        Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
    };
    use crate::provider::Profile;
    use std::sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst},
        Arc,
    };

    if !rpgt_test_support::test_home::in_isolated_home(
        "pipeline::tests::twenty_four_slot_story_run_keeps_ninety_percent_utilisation",
    ) {
        return;
    }

    #[derive(Clone)]
    struct StorySlotBackend {
        slots: usize,
        delay: Duration,
        in_flight: Arc<AtomicUsize>,
        peak_in_flight: Arc<AtomicUsize>,
        total_req_ns: Arc<AtomicU64>,
        base: Instant,
        first_start_ns: Arc<AtomicU64>,
        last_end_ns: Arc<AtomicU64>,
        calls: Arc<AtomicUsize>,
    }

    impl Backend for StorySlotBackend {
        fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
            BackendCaps {
                output: StructuredOutput::RootSchema,
                judgment: None,
                template_options: false,
                max_parallel_requests: self.slots,
                context_window: Some(4096),
                streaming: Some(false),
                sampling: Some(false),
                batch_of_lines: false,
                conversation: false,
                tokenizer: false,
            }
        }
        fn dispatch_width(&self, _: &BackendCaps) -> crate::harness::DispatchWidth {
            crate::harness::DispatchWidth::managed(vec![self.slots])
        }
        fn fork(&self) -> Box<dyn Backend> {
            Box::new(self.clone())
        }
        fn request_address(&self, _: &Profile) -> String {
            "story-slot-fixture".into()
        }
        fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
            (true, Vec::new())
        }
        fn translate(
            &self,
            _: &Profile,
            request: BackendRequest<'_>,
            _: u64,
        ) -> anyhow::Result<BackendResponse> {
            let call_num = self.calls.fetch_add(1, SeqCst);
            let started = Instant::now();
            let started_ns = started.duration_since(self.base).as_nanos() as u64;
            let _ = self
                .first_start_ns
                .compare_exchange(u64::MAX, started_ns, SeqCst, SeqCst);
            let now_active = self.in_flight.fetch_add(1, SeqCst) + 1;
            self.peak_in_flight.fetch_max(now_active, SeqCst);
            // Simulate realistic occasional slow/retried line during steady state
            // (1 in 120 takes 400 ms, stopping before the tail drain).
            let delay = if call_num > 0 && call_num <= 1800 && call_num.is_multiple_of(120) {
                Duration::from_millis(400)
            } else {
                self.delay
            };
            std::thread::sleep(delay);
            let ended = Instant::now();
            self.total_req_ns
                .fetch_add(ended.duration_since(started).as_nanos() as u64, SeqCst);
            let ended_ns = ended.duration_since(self.base).as_nanos() as u64;
            self.last_end_ns.fetch_max(ended_ns, SeqCst);
            self.in_flight.fetch_sub(1, SeqCst);

            let messages = request.body["messages"].as_array().unwrap();
            let user = messages[1]["content"].as_str().unwrap_or("");
            let rows = parse_batch_rows(user).expect("batch request");
            let reply: Vec<String> = rows
                .iter()
                .map(|src| {
                    let num: String = src.chars().filter(|c| c.is_ascii_digit()).collect();
                    if num.is_empty() {
                        format!("Translated term {}", src.chars().count())
                    } else {
                        format!("The traveler recalled memory {num} in the quiet hall.")
                    }
                })
                .collect();
            Ok(BackendResponse {
                status: 200,
                raw: String::new(),
                retry_after: None,
                answer: Some(serde_json::to_string(&reply).unwrap()),
            })
        }
    }

    let home = crate::runtime::tests::TestHome::new();
    let game_dir = home.path().join("game");
    let data_dir = game_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(game_dir.join("js")).unwrap();
    std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
    std::fs::write(game_dir.join("js/plugins.js"), "var $plugins = [];").unwrap();
    std::fs::write(
        data_dir.join("System.json"),
        serde_json::to_string(&json!({
            "gameTitle": "",
            "locale": "ja_JP",
            "currencyUnit": "G",
            "terms": {"basic": [], "commands": [], "params": [], "messages": {}},
            "weaponTypes": [], "armorTypes": [], "elements": [], "skillTypes": []
        }))
        .unwrap(),
    )
    .unwrap();
    let speakers = ["ミリア", "カイン", "セレス", "アルト", "リーナ", "ノア"];
    let mut actors = vec![serde_json::Value::Null];
    for (i, name) in speakers.iter().enumerate() {
        actors.push(json!({
            "id": i + 1,
            "name": name,
            "nickname": "",
            "profile": "",
            "faceName": format!("Actor{}", i + 1),
            "faceIndex": 0
        }));
    }
    std::fs::write(
        data_dir.join("Actors.json"),
        serde_json::to_string(&actors).unwrap(),
    )
    .unwrap();
    let glossary = [
        "星屑の剣",
        "蒼穹の盾",
        "月光の薬",
        "紅蓮の指輪",
        "翡翠の鍵",
        "白銀の翼",
        "漆黒の鐘",
        "翠玉の杖",
        "琥珀の灯",
        "紺碧の舟",
    ];
    let mut items = vec![serde_json::Value::Null];
    for (i, term) in glossary.iter().enumerate() {
        items.push(json!({
            "id": i + 1,
            "name": term,
            "description": ""
        }));
    }
    std::fs::write(
        data_dir.join("Items.json"),
        serde_json::to_string(&items).unwrap(),
    )
    .unwrap();
    let mut commands = Vec::with_capacity(4001);
    for i in 1..=2000usize {
        let sp = speakers[i % speakers.len()];
        let term = glossary[i % glossary.len()];
        commands.push(json!({"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, sp]}));
        commands.push(json!({
            "code": 401,
            "indent": 0,
            "parameters": [format!("{sp}は{term}を手に取って {i} 番目の扉へ進んだ。")]
        }));
    }
    commands.push(json!({"code": 0, "indent": 0, "parameters": []}));
    std::fs::write(
        data_dir.join("CommonEvents.json"),
        serde_json::to_string(&json!([null, {
            "id": 1,
            "name": "Story",
            "list": commands
        }]))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(game_dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();

    let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
    let copy = home.path().join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    let cache_path = home.path().join("cache.json");
    let mut cache = TranslationCache::at(cache_path, "Japanese", "English").unwrap();

    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("characters".into(), json!(false));
    cfg.insert("translation_mode".into(), json!("load_time"));

    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak_in_flight = Arc::new(AtomicUsize::new(0));
    let total_req_ns = Arc::new(AtomicU64::new(0));
    let first_start_ns = Arc::new(AtomicU64::new(u64::MAX));
    let last_end_ns = Arc::new(AtomicU64::new(0));
    let backend = StorySlotBackend {
        slots: 24,
        delay: Duration::from_millis(50),
        in_flight: Arc::clone(&in_flight),
        peak_in_flight: Arc::clone(&peak_in_flight),
        total_req_ns: Arc::clone(&total_req_ns),
        base: Instant::now(),
        first_start_ns: Arc::clone(&first_start_ns),
        last_end_ns: Arc::clone(&last_end_ns),
        calls: Arc::new(AtomicUsize::new(0)),
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let mut ctl = Ctl::silent();
    ctl.live_copy = Some(copy);

    let mut logs = Vec::new();
    translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Translate {
            again: true,
            limit: None,
        },
        &mut |line| {
            if line.starts_with("DISPATCH_") {
                logs.push(line.to_owned());
            }
        },
        &ctl,
        Some(managed),
        Some(&mut cache),
        None,
    )
    .unwrap();
    for line in &logs {
        eprintln!("{line}");
    }

    let elapsed_ns = last_end_ns
        .load(SeqCst)
        .saturating_sub(first_start_ns.load(SeqCst)) as f64;
    let avg_in_flight = total_req_ns.load(SeqCst) as f64 / elapsed_ns.max(1.0);
    let util = avg_in_flight / 24.0;
    assert!(
        util >= 0.90,
        "expected >= 90% utilisation across 24 slots, got {:.1}% ({avg_in_flight:.2}/24, peak {})",
        util * 100.0,
        peak_in_flight.load(SeqCst)
    );
}

#[test]
fn file_positions_bucketing_matches_reference() {
    use crate::engine::AssetIndex;
    use crate::extract::{Extraction, ScriptLit, Seg};

    struct Empty;
    impl AssetIndex for Empty {
        fn is_asset(&self, _: &str) -> bool {
            false
        }
    }

    let mut ex = Extraction::new(&Empty);
    for f in 0..80usize {
        let name = format!("Dialogue{f:03}.csv");
        ex.ordered_dialogue_files.insert(name.clone());
        for row in (0..40usize).rev() {
            let text = format!("line-{f}-{}", row / 2);
            ex.locations
                .push((name.clone(), vec![Seg::Idx(row), Seg::Idx(0)], text));
        }
        for lit in 0..10usize {
            let val = format!("lit-{f}-{lit}");
            ex.script_lits.push(ScriptLit {
                relfile: name.clone(),
                path: vec![Seg::Idx(lit * 3), Seg::Idx(1)],
                start: lit * 5,
                end: lit * 5 + 4,
                quote: '"',
                source: std::sync::Arc::from(val.as_str()),
                value: val,
                command: None,
                command_source: None,
                sink: "test".into(),
            });
        }
    }
    for f in 0..15usize {
        let name = format!("Map{f:03}.json");
        for row in 0..30usize {
            let text = format!("map-{f}-{}", row / 2);
            ex.locations.push((name.clone(), vec![Seg::Idx(row)], text));
        }
    }

    // Reference O(F * N) implementation.
    let reference = |ex: &Extraction<'_>| {
        let mut fp: HashMap<String, Vec<String>> = HashMap::new();
        let mut order: Vec<String> = Vec::new();
        for (relfile, _path, value) in &ex.locations {
            if ex.ordered_dialogue_files.contains(relfile) {
                continue;
            }
            let e = fp.entry(relfile.clone()).or_insert_with(|| {
                order.push(relfile.clone());
                Vec::new()
            });
            if e.last().map(String::as_str) != Some(value.as_str()) {
                e.push(value.clone());
            }
        }
        for file in &ex.ordered_dialogue_files {
            let mut entries: Vec<_> = ex
                .locations
                .iter()
                .filter(|(name, _, _)| name == file)
                .map(|(_, path, value)| (path, None, value))
                .chain(
                    ex.script_lits
                        .iter()
                        .filter(|literal| &literal.relfile == file)
                        .map(|literal| (&literal.path, Some(literal.start), &literal.value)),
                )
                .collect();
            entries.sort_by(|a, b| a.0.cmp(b.0).then(a.1.cmp(&b.1)));
            let mut values: Vec<_> = entries
                .into_iter()
                .map(|(_, _, value)| value.clone())
                .collect();
            values.dedup();
            order.push(file.clone());
            fp.insert(file.clone(), values);
        }
        let mut vp: HashMap<String, (String, usize)> = HashMap::new();
        for fname in &order {
            if let Some(lst) = fp.get(fname) {
                for (i, s) in lst.iter().enumerate() {
                    vp.entry(s.clone()).or_insert_with(|| (fname.clone(), i));
                }
            }
        }
        (fp, vp)
    };

    let (got_files, got_pos) = plan::file_positions(&ex);
    let (exp_files, exp_pos) = reference(&ex);
    assert_eq!(got_files, exp_files);
    assert_eq!(got_pos, exp_pos);
}

#[test]
fn parallel_pre_dispatch_setup_matches_single_thread() {
    let home = crate::runtime::tests::TestHome::new();
    let game_dir = home.path().join("game");
    let data_dir = game_dir.join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::create_dir_all(game_dir.join("js")).unwrap();
    std::fs::write(game_dir.join("js/rmmz_core.js"), "").unwrap();
    std::fs::write(game_dir.join("js/plugins.js"), "var $plugins = [];").unwrap();
    std::fs::write(
        data_dir.join("System.json"),
        serde_json::to_string(&json!({
            "gameTitle": "",
            "locale": "ja_JP",
            "terms": {"basic": [], "commands": [], "params": [], "messages": {}},
            "weaponTypes": [], "armorTypes": [], "elements": [], "skillTypes": []
        }))
        .unwrap(),
    )
    .unwrap();

    let actors_data = vec![
        serde_json::Value::Null,
        json!({"id": 1, "name": "ミリア", "nickname": "ミリ", "profile": "she/her", "faceName": "A1", "faceIndex": 0}),
        json!({"id": 2, "name": "カイン", "nickname": "カイ", "profile": "he/him", "faceName": "A2", "faceIndex": 0}),
        json!({"id": 3, "name": "セレス", "nickname": "", "profile": "", "faceName": "A3", "faceIndex": 0}),
        json!({"id": 4, "name": "アルト", "nickname": "ア", "profile": "", "faceName": "A4", "faceIndex": 0}),
    ];
    std::fs::write(
        data_dir.join("Actors.json"),
        serde_json::to_string(&actors_data).unwrap(),
    )
    .unwrap();

    let mut map_infos = vec![serde_json::Value::Null];
    let speakers = ["ミリア", "カイン", "セレス", "アルト"];
    for m in 1..=70usize {
        map_infos.push(json!({"id": m, "name": format!("森{m}"), "parentId": 0, "order": m}));
        let mut list = Vec::new();
        for j in 0..20usize {
            let idx = (m - 1) * 20 + j;
            let sp = speakers[idx % speakers.len()];
            let other = speakers[(idx + 1) % speakers.len()];
            list.push(json!({"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, sp]}));
            list.push(json!({
                "code": 401,
                "indent": 0,
                "parameters": [format!("{sp}は{other}と\\N[1]の話をした ({idx})。")]
            }));
        }
        list.push(json!({"code": 0, "indent": 0, "parameters": []}));
        std::fs::write(
            data_dir.join(format!("Map{m:03}.json")),
            serde_json::to_string(&json!({
                "displayName": format!("森の入り口{m}"),
                "events": [null, {
                    "id": 1,
                    "name": "EV001",
                    "pages": [{"list": list}]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
    }
    std::fs::write(
        data_dir.join("MapInfos.json"),
        serde_json::to_string(&map_infos).unwrap(),
    )
    .unwrap();
    std::fs::write(game_dir.join("package.json"), r#"{"main":"index.html"}"#).unwrap();

    let game = Game::detect(&game_dir.to_string_lossy()).unwrap();
    let cfg = Settings::default();
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let assets = game.assets();
    let ex = crate::extract::extract(&game, scancfg.as_ref(), assets.as_ref()).unwrap();

    // 1. scene::assemble_from 1-thread vs 8-thread equivalence.
    let groups = scene::groups(&game, &ex).unwrap();
    let scenes_1 = scene::assemble_from_with_threads(&ex, &groups, 1);
    let scenes_8 = scene::assemble_from_with_threads(&ex, &groups, 8);
    assert_eq!(scenes_1.len(), scenes_8.len());
    for (s1, s8) in scenes_1.iter().zip(&scenes_8) {
        assert_eq!(s1.kind, s8.kind);
        assert_eq!(s1.lines.len(), s8.lines.len());
        for (l1, l8) in s1.lines.iter().zip(&s8.lines) {
            assert_eq!(l1.key, l8.key);
            assert_eq!(l1.file, l8.file);
            assert_eq!(l1.path, l8.path);
            assert_eq!(l1.offset, l8.offset);
            assert_eq!(l1.source, l8.source);
            assert_eq!(l1.command, l8.command);
            assert_eq!(l1.name, l8.name);
            assert_eq!(l1.page, l8.page);
        }
    }

    // 2. characters::Scanned 1-thread vs 8-thread equivalence.
    let scanned_1 = crate::characters::Scanned::new_with_threads(
        &game,
        "Japanese",
        &scenes_1,
        &ex.name_box_names,
        1,
    )
    .unwrap();
    let scanned_8 = crate::characters::Scanned::new_with_threads(
        &game,
        "Japanese",
        &scenes_1,
        &ex.name_box_names,
        8,
    )
    .unwrap();
    assert_eq!(scanned_1, scanned_8);

    // 3. CachePlan + assess_locations 1-thread vs 8-thread equivalence (including overrides).
    let cache_path = home.path().join("cache.json");
    let mut cache = TranslationCache::at(cache_path, "Japanese", "English").unwrap();
    for (i, text) in ex.unique.iter().enumerate() {
        match i % 5 {
            0 => {
                cache.put(text, &format!("Translated line {i}."));
            }
            1 => {
                let ans = format!("Reviewed line {i}.");
                cache.put_entry(
                    text,
                    crate::cache::Entry::new(
                        &ans,
                        crate::cache::Provenance::new(crate::cache::Pass::Manual, None, true),
                    ),
                );
            }
            2 => {
                // Echo (unusable unless kept/reviewed).
                cache.put(text, text);
            }
            3 => {
                let mut meta = serde_json::Map::new();
                meta.insert("partial".into(), json!(true));
                cache.put_with_meta(text, &format!("Partial {i}"), meta);
            }
            _ => {}
        }
    }
    if let Some((file, path, source)) = ex.locations.first() {
        let key = crate::cache::location_key(file, path, None);
        let mut edits = std::collections::BTreeMap::new();
        edits.insert(
            key,
            crate::cache::SceneEdit {
                expected: None,
                value: crate::cache::Override {
                    source: crate::rpgmaker::text_key(source),
                    entry: crate::cache::Entry::new(
                        "Scene override answer.",
                        crate::cache::Provenance::new(crate::cache::Pass::Manual, None, true),
                    ),
                },
            },
        );
        publish::publish_scene_edits(&game, &mut cache, &mut edits, &mut |_| {}).unwrap();
        assert!(cache.has_overrides());
    }

    let chars = crate::characters::Index::new(
        &game,
        ("Japanese", "English"),
        &scenes_1,
        &ex.name_box_names,
    )
    .unwrap();
    let unique: Vec<&String> = ex.unique.iter().collect();
    let display_only = std::collections::BTreeSet::new();

    let locs_1 =
        verify::assess_locations_for_with_threads(&cache, &ex, &chars.kept_names(), None, 1);
    let locs_8 =
        verify::assess_locations_for_with_threads(&cache, &ex, &chars.kept_names(), None, 8);
    assert_eq!(locs_1, locs_8);

    let plan_1 = plan::CachePlan::read_with_threads(
        &cache,
        &ex,
        &unique,
        &scenes_1,
        &chars,
        &display_only,
        None,
        None,
        1,
    );
    let plan_8 = plan::CachePlan::read_with_threads(
        &cache,
        &ex,
        &unique,
        &scenes_1,
        &chars,
        &display_only,
        None,
        None,
        8,
    );
    let plan_pre = plan::CachePlan::read_with_options(
        &cache,
        &ex,
        &unique,
        &scenes_1,
        &chars,
        &display_only,
        None,
        None,
        8,
        Some(locs_8),
    );
    assert_eq!(plan_1.stale, plan_8.stale);
    assert_eq!(plan_1.stale_sources, plan_8.stale_sources);
    assert_eq!(plan_1.location_flags, plan_8.location_flags);
    assert_eq!(plan_1.flags, plan_8.flags);
    assert_eq!(plan_1.stale, plan_pre.stale);
    assert_eq!(plan_1.flags, plan_pre.flags);
}

#[test]
fn four_slot_verify_reasks_never_exceed_width() {
    use crate::llm::backend::{
        Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput,
    };
    use crate::provider::Profile;
    use std::sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc, Mutex,
    };

    #[derive(Clone)]
    struct ReaskCapBackend {
        slots: usize,
        in_flight: Arc<AtomicUsize>,
        peak_in_flight: Arc<AtomicUsize>,
        seen: Arc<Mutex<HashMap<String, usize>>>,
        reasks: Arc<AtomicUsize>,
    }

    impl Backend for ReaskCapBackend {
        fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
            BackendCaps {
                output: StructuredOutput::RootSchema,
                judgment: None,
                template_options: false,
                max_parallel_requests: self.slots,
                context_window: Some(4096),
                streaming: Some(false),
                sampling: Some(false),
                batch_of_lines: false,
                conversation: false,
                tokenizer: false,
            }
        }
        fn dispatch_width(&self, _: &BackendCaps) -> crate::harness::DispatchWidth {
            crate::harness::DispatchWidth::managed(vec![self.slots])
        }
        fn fork(&self) -> Box<dyn Backend> {
            Box::new(self.clone())
        }
        fn request_address(&self, _: &Profile) -> String {
            "reask-cap-fixture".into()
        }
        fn preflight(&self, _: &Llm, _: &str, _: &mut dyn FnMut(&str)) -> (bool, Vec<String>) {
            (true, Vec::new())
        }
        fn translate(
            &self,
            _: &Profile,
            request: BackendRequest<'_>,
            _: u64,
        ) -> anyhow::Result<BackendResponse> {
            let now_active = self.in_flight.fetch_add(1, SeqCst) + 1;
            self.peak_in_flight.fetch_max(now_active, SeqCst);

            let messages = request.body["messages"].as_array().unwrap();
            let user = messages[1]["content"].as_str().unwrap_or("");
            let is_single_retry = user.contains("STRING TO TRANSLATE:");
            let answer = if is_single_retry {
                self.reasks.fetch_add(1, SeqCst);
                std::thread::sleep(Duration::from_millis(120));
                let num: String = user.chars().filter(|c| c.is_ascii_digit()).collect();
                format!("Memory number {num} returns safely.")
            } else {
                let rows = parse_batch_rows(user).expect("batch request");
                let src = &rows[0];
                let num: usize = src
                    .chars()
                    .filter(|c| c.is_ascii_digit())
                    .collect::<String>()
                    .parse()
                    .unwrap_or(0);
                let attempt = {
                    let mut seen = self.seen.lock().unwrap();
                    let count = seen.entry(src.clone()).or_insert(0);
                    *count += 1;
                    *count
                };
                if attempt == 1 && num > 1 && num.is_multiple_of(2) {
                    // Fail local check (echo) quickly so verify immediately re-asks inline.
                    std::thread::sleep(Duration::from_millis(20));
                    serde_json::to_string(&vec![src.clone()]).unwrap()
                } else {
                    std::thread::sleep(Duration::from_millis(120));
                    serde_json::to_string(&vec![format!("Memory number {num} returns safely.")])
                        .unwrap()
                }
            };

            self.in_flight.fetch_sub(1, SeqCst);
            Ok(BackendResponse {
                status: 200,
                raw: String::new(),
                retry_after: None,
                answer: Some(answer),
            })
        }
    }

    let home = crate::runtime::tests::TestHome::new();
    let (game, lines) = make_common_events_game(home.path(), 24);
    let cache_path = home.path().join("cache.json");
    let mut cache = TranslationCache::at(cache_path, "Japanese", "English").unwrap();

    let mut cfg = Settings::default();
    cfg.insert("source_language".into(), json!("Japanese"));
    cfg.insert("target_language".into(), json!("English"));
    cfg.insert("batch_strings".into(), json!(1));
    cfg.insert("characters".into(), json!(false));

    let peak_in_flight = Arc::new(AtomicUsize::new(0));
    let reasks = Arc::new(AtomicUsize::new(0));
    let backend = ReaskCapBackend {
        slots: 4,
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak_in_flight: Arc::clone(&peak_in_flight),
        seen: Arc::new(Mutex::new(HashMap::new())),
        reasks: Arc::clone(&reasks),
    };
    let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
    let mut connect = |cfg: &Settings, _: &mut dyn FnMut(&str)| {
        Llm::from_backend(cfg, Profile::default(), None, Box::new(backend.clone()))
    };
    let managed = ManagedTranslation {
        profile,
        connect: &mut connect,
        judge: None,
    };
    let scancfg = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let ctl = Ctl::silent();

    translate_game_inner(
        &game,
        &mut cfg,
        scancfg.as_ref(),
        plan::Scope::Translate {
            again: true,
            limit: None,
        },
        &mut |_| {},
        &ctl,
        Some(managed),
        Some(&mut cache),
        None,
    )
    .unwrap();

    assert!(
        reasks.load(SeqCst) >= 8,
        "expected rejected rows to trigger re-asks, saw {}",
        reasks.load(SeqCst)
    );
    assert!(
        peak_in_flight.load(SeqCst) <= 4,
        "peak concurrent HTTP requests ({}) exceeded width (4)",
        peak_in_flight.load(SeqCst)
    );
    for line in &lines {
        assert!(cache.get(line).is_some(), "missing cached line: {line}");
    }
}
