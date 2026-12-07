use super::*;

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rpgt-lt-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[test]
fn hash_is_canonical_and_matches_the_plugin_reference() {
    // Key order and number spelling do not change the hash.
    let a: Value = serde_json::from_str(r#"{"b":1.0,"a":[true,null,"x\"y"]}"#).unwrap();
    let b: Value = serde_json::from_str(r#"{"a":[true,null,"x\"y"],"b":1}"#).unwrap();
    assert_eq!(was_hash(&a), was_hash(&b));
    assert_ne!(was_hash(&json!("a")), was_hash(&json!("b")));
    // The same reference value is asserted in tests/loadtime_runtime.js.
    assert_eq!(was_hash(&json!("Hello")), "06414eeb824b58c7");
    assert_eq!(
        was_hash(&json!({"code": 401, "parameters": ["é"]})),
        "d429404ee4eec7c2"
    );
}

#[test]
fn set_operations_round_trip_with_escaped_pointers() {
    let original = json!({"a/b": {"~c": ["x", "y"]}, "n": 3});
    let translated = json!({"a/b": {"~c": ["x", "Y"]}, "n": 3});
    let ops = diff(&original, &translated);
    assert_eq!(ops.len(), 1);
    let json = ops[0].to_json();
    assert_eq!(json["at"], "/a~1b/~0c/1");
    assert_eq!(Op::from_json(&json).as_ref(), Some(&ops[0]));
    let mut replay = original.clone();
    assert_eq!(apply_ops(&mut replay, &ops), (1, vec![]));
    assert_eq!(replay, translated);
}

#[test]
fn a_message_block_with_more_lines_becomes_one_splice() {
    let line = |text: &str| json!({"code": 401, "indent": 0, "parameters": [text]});
    let original = json!({"events": [null, {"pages": [{"list": [
        {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2]},
        line("one"), line("two"),
        {"code": 0, "indent": 0, "parameters": []}
    ]}]}]});
    let mut translated = original.clone();
    let list = translated["events"][1]["pages"][0]["list"]
        .as_array_mut()
        .unwrap();
    list.splice(1..3, [line("First"), line("second"), line("third")]);
    let ops = diff(&original, &translated);
    assert_eq!(ops.len(), 1);
    let Op::Splice {
        at,
        index,
        remove,
        insert,
        ..
    } = &ops[0]
    else {
        panic!("expected a splice, got {ops:?}");
    };
    assert_eq!(pointer(at), "/events/1/pages/0/list");
    assert_eq!((*index, *remove, insert.len()), (1, 2, 3));
    let mut replay = original.clone();
    assert_eq!(apply_ops(&mut replay, &ops), (1, vec![]));
    assert_eq!(replay, translated);
    assert_eq!(Op::from_json(&ops[0].to_json()).as_ref(), Some(&ops[0]));
}

#[test]
fn an_operation_whose_original_changed_is_skipped() {
    let original = json!(["one", "two", ["a", "b"]]);
    let translated = json!(["One", "two", ["a", "b", "c"]]);
    let ops = diff(&original, &translated);
    assert_eq!(ops.len(), 2);
    // The game was updated: both originals differ from what was hashed.
    let mut updated = json!(["uno", "two", ["a", "B"]]);
    let (applied, skipped) = apply_ops(&mut updated, &ops);
    assert_eq!((applied, skipped), (0, vec![0, 1]));
    assert_eq!(updated, json!(["uno", "two", ["a", "B"]]));
}

#[test]
fn labels_are_classified_by_file_and_field() {
    assert!(is_label_field(
        "System.json",
        &s(&["terms", "commands", "0"])
    ));
    assert!(is_label_field("System.json", &s(&["gameTitle"])));
    assert!(is_label_field("System.json", &s(&["elements", "1"])));
    assert!(!is_label_field(
        "System.json",
        &s(&["terms", "messages", "obtainItem"])
    ));
    assert!(is_label_field("Items.json", &s(&["3", "name"])));
    assert!(!is_label_field("Items.json", &s(&["3", "description"])));
    assert!(is_label_field("Actors.json", &s(&["1", "nickname"])));
    assert!(!is_label_field("Actors.json", &s(&["1", "profile"])));
    assert!(is_label_field("Map012.json", &s(&["displayName"])));
    assert!(!is_label_field("MapInfos.json", &s(&["2", "name"])));
    assert!(!is_label_field("Troops.json", &s(&["2", "name"])));
}

#[test]
fn label_sets_leave_the_operations_and_join_the_labels() {
    let original = json!([null, {"name": "Herb", "description": "Heals"}]);
    let translated = json!([null, {"name": "HERB", "description": "HEALS"}]);
    let mut labels = Labels::default();
    let ops = file_ops("Items.json", &original, &translated, &mut labels);
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].to_json()["at"], "/1/description");
    assert_eq!(
        labels.rows.get("Herb"),
        Some(&("HERB".to_owned(), vec!["Items.json:/1/name".to_owned()]))
    );
}

#[test]
fn written_atomically_with_one_backup() {
    let dir = Scratch::new("backup");
    let name = file_name("Japanese", "English");
    assert!(name.starts_with("rpgmrt-translation.") && name.ends_with(".json"));
    let path = write_with_backup(dir.path(), &name, b"{\"v\":1,\"n\":1}").unwrap();
    assert!(!dir.path().join(format!("{name}.bak")).exists());
    write_with_backup(dir.path(), &name, b"{\"v\":1,\"n\":2}").unwrap();
    write_with_backup(dir.path(), &name, b"{\"v\":1,\"n\":3}").unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"{\"v\":1,\"n\":3}");
    assert_eq!(
        std::fs::read(dir.path().join(format!("{name}.bak"))).unwrap(),
        b"{\"v\":1,\"n\":2}"
    );
    // Unchanged content keeps the backup as it was.
    write_with_backup(dir.path(), &name, b"{\"v\":1,\"n\":3}").unwrap();
    assert_eq!(
        std::fs::read(dir.path().join(format!("{name}.bak"))).unwrap(),
        b"{\"v\":1,\"n\":2}"
    );
    let mut names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, [name.clone(), format!("{name}.bak")]);
}

#[test]
fn mode_parses_only_its_three_names() {
    let cfg = |value: Value| {
        serde_json::from_value::<Settings>(json!({"translation_mode": value})).unwrap()
    };
    assert_eq!(
        TranslationMode::explicit(&Settings::default()).unwrap(),
        None
    );
    assert_eq!(
        TranslationMode::explicit(&cfg(json!("load_time"))).unwrap(),
        Some(TranslationMode::LoadTime)
    );
    assert_eq!(
        TranslationMode::explicit(&cfg(json!("copy"))).unwrap(),
        Some(TranslationMode::GameCopy)
    );
    assert_eq!(
        TranslationMode::explicit(&cfg(json!("draw_time"))).unwrap(),
        Some(TranslationMode::ScreenOnly)
    );
    for mode in [
        TranslationMode::GameCopy,
        TranslationMode::LoadTime,
        TranslationMode::ScreenOnly,
    ] {
        assert_eq!(TranslationMode::parse(mode.name()).unwrap(), mode);
    }
    assert!(!TranslationMode::GameCopy.uses_file());
    assert!(TranslationMode::ScreenOnly.uses_file());
    assert!(TranslationMode::explicit(&cfg(json!("thin"))).is_err());
    assert!(TranslationMode::explicit(&cfg(json!(true))).is_err());
}

#[test]
fn source_ranges_cover_the_source_scripts_the_target_lacks() {
    let ranges = source_ranges("Japanese", "English");
    let inside = |ch: char| {
        ranges
            .iter()
            .any(|[lo, hi]| (*lo..=*hi).contains(&(ch as u32)))
    };
    assert!(inside('あ') && inside('カ') && inside('漢'));
    assert!(!inside('A') && !inside('ー') && !inside('!'));
    assert!(source_ranges("French", "English").is_empty());
}

#[test]
fn mismatches_become_queued_seen_entries() {
    let dir = Scratch::new("mismatch");
    std::fs::write(
        dir.path().join(LOG_FILE),
        concat!(
            "{\"v\":1,\"kind\":\"timing\",\"file\":\"data/Map001.json\",\"ms\":1}\n",
            "{\"v\":1,\"kind\":\"mismatch\",\"file\":\"data/Map001.json\",\"at\":\"/events/1\"}\n",
            "{\"v\":1,\"kind\":\"mismatch\",\"file\":\"data/Map001.json\",\"at\":\"/events/1\"}\n",
        ),
    )
    .unwrap();
    assert_eq!(
        take_mismatches(dir.path()),
        [json!({"where": "data/Map001.json:/events/1", "state": "queued", "tries": 1})]
    );
}

#[test]
fn file_entry_computes_diff_once_per_file() {
    let dir = Scratch::new("diff-once");
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let original = json!({
        "displayName": "古い城",
        "events": [
            null,
            {
                "id": 1,
                "pages": [{
                    "list": [
                        {"code": 401, "indent": 0, "parameters": ["こんにちは。"]},
                        {"code": 0, "indent": 0, "parameters": []}
                    ]
                }]
            }
        ]
    });
    let translated = json!({
        "displayName": "Old Castle",
        "events": [
            null,
            {
                "id": 1,
                "pages": [{
                    "list": [
                        {"code": 401, "indent": 0, "parameters": ["Hello."]},
                        {"code": 0, "indent": 0, "parameters": []}
                    ]
                }]
            }
        ]
    });
    std::fs::write(data_dir.join("Map001.json"), original.to_string()).unwrap();
    let game = Game {
        path: dir.path().to_path_buf(),
        engine: crate::engine::EngineKind::Mz,
        exe: None,
        title: String::new(),
        js_base: "js".into(),
        data_base: "data".into(),
    };
    let mut labels = Labels::default();
    DIFF_CALLS.with(|c| c.set(0));
    let (cached_orig, ops) = file_entry(&game, "Map001.json", &translated, &mut labels).unwrap();
    let calls = DIFF_CALLS.with(|c| c.get());
    assert_eq!(calls, 1, "file_entry must compute diff() once, not twice");
    assert_eq!(cached_orig.value, original);
    assert_eq!(ops.len(), 1);
    assert_eq!(
        labels.rows.get("古い城").map(|(to, _)| to.as_str()),
        Some("Old Castle")
    );
}

fn reference_diff(original: &Value, translated: &Value) -> Vec<Op> {
    fn old_walk(original: &Value, translated: &Value, at: &mut Vec<String>, ops: &mut Vec<Op>) {
        if original == translated {
            return;
        }
        match (original, translated) {
            (Value::Object(a), Value::Object(b))
                if a.len() == b.len() && a.keys().all(|key| b.contains_key(key)) =>
            {
                for (key, value) in a {
                    at.push(key.clone());
                    old_walk(value, &b[key], at, ops);
                    at.pop();
                }
            }
            (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
                for (index, (x, y)) in a.iter().zip(b).enumerate() {
                    at.push(index.to_string());
                    old_walk(x, y, at, ops);
                    at.pop();
                }
            }
            (Value::Array(a), Value::Array(b)) => {
                let prefix = a.iter().zip(b).take_while(|(x, y)| x == y).count();
                let room = a.len().min(b.len()) - prefix;
                let suffix = a
                    .iter()
                    .rev()
                    .zip(b.iter().rev())
                    .take(room)
                    .take_while(|(x, y)| x == y)
                    .count();
                let remove = a.len() - prefix - suffix;
                ops.push(Op::Splice {
                    at: at.clone(),
                    index: prefix,
                    remove,
                    was: was_hash(original),
                    insert: b[prefix..b.len() - suffix].to_vec(),
                });
            }
            _ => ops.push(Op::Set {
                at: at.clone(),
                was: was_hash(original),
                to: translated.clone(),
            }),
        }
    }
    let mut ops = Vec::new();
    old_walk(original, translated, &mut Vec::new(), &mut ops);
    ops
}

fn count_json_nodes(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(count_json_nodes).sum::<usize>(),
        Value::Object(map) => 1 + map.values().map(count_json_nodes).sum::<usize>(),
        _ => 1,
    }
}

#[test]
fn diff_matches_reference_across_message_blocks_name_boxes_and_edits() {
    let cmd401 = |text: &str| json!({"code": 401, "indent": 0, "parameters": [text]});
    let original: Value = serde_json::from_str(
        r#"{
            "displayName": "古い森",
            "scrollX": 1850.1818181818182,
            "exact": 1.0,
            "a/b": {"~c": ["keep", "change"]},
            "shape": {"k1": "v1", "k2": "v2"},
            "unchanged": {"nested": [1, true, null, "same"]},
            "events": [
                null,
                {
                    "id": 1,
                    "pages": [
                        {
                            "list": [
                                {"code": 101, "indent": 0, "parameters": ["Face1", 0, 0, 2, "アリス"]},
                                {"code": 401, "indent": 0, "parameters": ["一行目。"]},
                                {"code": 401, "indent": 0, "parameters": ["二行目。"]},
                                {"code": 0, "indent": 0, "parameters": []}
                            ]
                        },
                        {
                            "list": [
                                {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "ボブ"]},
                                {"code": 401, "indent": 0, "parameters": ["あ"]},
                                {"code": 401, "indent": 0, "parameters": ["い"]},
                                {"code": 401, "indent": 0, "parameters": ["う"]},
                                {"code": 0, "indent": 0, "parameters": []}
                            ]
                        },
                        {
                            "list": [
                                {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "キャロル"]},
                                {"code": 401, "indent": 0, "parameters": ["そのまま"]},
                                {"code": 0, "indent": 0, "parameters": []}
                            ]
                        }
                    ]
                }
            ]
        }"#,
    )
    .unwrap();

    let mut translated = original.clone();
    translated["displayName"] = json!("Old Forest");
    translated["exact"] = serde_json::from_str("1").unwrap();
    translated["a/b"]["~c"][1] = json!("CHANGED");
    translated["shape"] = json!({"k1": "v1", "k3": "v3"});
    // Page 0: name box + message block grows (2 -> 3 lines => splice)
    translated["events"][1]["pages"][0]["list"][0]["parameters"][4] = json!("Alice");
    translated["events"][1]["pages"][0]["list"]
        .as_array_mut()
        .unwrap()
        .splice(
            1..3,
            [cmd401("Line 1."), cmd401("Line 2."), cmd401("Line 3.")],
        );
    // Page 1: name box + message block shrinks (3 -> 1 line => splice)
    translated["events"][1]["pages"][1]["list"][0]["parameters"][4] = json!("Bob");
    translated["events"][1]["pages"][1]["list"]
        .as_array_mut()
        .unwrap()
        .splice(1..4, [cmd401("Combined line.")]);
    // Page 2: name box + same-length line change (set)
    translated["events"][1]["pages"][2]["list"][0]["parameters"][4] = json!("Carol");
    translated["events"][1]["pages"][2]["list"][1]["parameters"][0] = json!("Same length.");

    let got = diff(&original, &translated);
    let expected = reference_diff(&original, &translated);
    let got_bytes = serde_json::to_vec(&got.iter().map(Op::to_json).collect::<Vec<_>>()).unwrap();
    let expected_bytes =
        serde_json::to_vec(&expected.iter().map(Op::to_json).collect::<Vec<_>>()).unwrap();
    assert_eq!(got_bytes, expected_bytes);
    assert!(got.iter().any(|op| matches!(op, Op::Splice { .. })));
    assert!(got.iter().any(|op| matches!(op, Op::Set { .. })));
}

#[test]
fn diff_compares_linear_number_of_nodes_on_deep_common_events() {
    // Build a deep ~4 MB CommonEvents-like JSON tree.
    let mut events: Vec<Value> = Vec::with_capacity(201);
    events.push(Value::Null);
    for ev in 1..=200 {
        let mut list: Vec<Value> = Vec::with_capacity(220);
        for c in 0..210 {
            list.push(json!({
                "code": if c % 3 == 0 { 101 } else { 401 },
                "indent": 0,
                "parameters": [format!("イベント{ev}の台詞番号{c}です。これは深くて大きいテスト用の文章です。")]
            }));
        }
        list.push(json!({"code": 0, "indent": 0, "parameters": []}));
        events.push(json!({
            "id": ev,
            "name": format!("CommonEvent{ev}"),
            "switchId": 1,
            "trigger": 0,
            "pages": [{"list": list}]
        }));
    }
    let original = Value::Array(events);
    let serialized_len = serde_json::to_string(&original).unwrap().len();
    assert!(
        serialized_len >= 3_800_000,
        "fixture should be ~4 MB, got {serialized_len} bytes"
    );

    let mut translated = original.clone();
    // Modify the last message line of each event (plus a splice on every
    // 20th event), so an eager top-down equality check re-scans the
    // preceding commands at every container level (O(depth * N)).
    let arr = translated.as_array_mut().unwrap();
    for (ev, entry) in arr.iter_mut().enumerate().skip(1) {
        let list = entry["pages"][0]["list"].as_array_mut().unwrap();
        let last_msg = list.len() - 2;
        if ev % 20 == 0 {
            list.splice(
                last_msg - 1..=last_msg,
                [
                    json!({"code": 401, "indent": 0, "parameters": ["Expanded line A."]}),
                    json!({"code": 401, "indent": 0, "parameters": ["Expanded line B."]}),
                    json!({"code": 401, "indent": 0, "parameters": ["Expanded line C."]}),
                ],
            );
        } else {
            list[last_msg]["parameters"][0] =
                json!(format!("Translated event {ev} line {last_msg}."));
        }
    }

    let total_nodes = count_json_nodes(&original);
    let (ops, compared) = count_diff_nodes(|| diff(&original, &translated));
    assert!(!ops.is_empty());
    assert!(
        compared < total_nodes * 3,
        "expected linear node comparisons (< 3x = {}), got {compared} for {total_nodes} nodes",
        total_nodes * 3
    );
}
