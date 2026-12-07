use super::*;

fn backstop_reference(
    seen: &BTreeSet<String>,
    lookahead: &BTreeSet<String>,
    extracted: &BTreeSet<&str>,
    cache: &TranslationCache,
    actor_names: &BTreeSet<&str>,
) -> Value {
    let mut exact = Vec::new();
    let mut patterns = Vec::new();
    let mut numeric = Vec::new();
    let candidates: BTreeSet<_> = seen
        .iter()
        .map(String::as_str)
        .chain(lookahead.iter().map(String::as_str))
        .chain(
            extracted
                .iter()
                .copied()
                .filter(|text| slot_pattern().is_match(text)),
        )
        .collect();
    for source in candidates {
        let entry = cache.get_with_meta(source);
        if let Some((answer, _)) = entry.filter(|_| crate::pipeline::assess(entry, source).0) {
            if !display_pair(source, answer) {
                continue;
            }
            let whole = seen.contains(source)
                || (lookahead.contains(source) && !slot_pattern().is_match(source));
            if whole && plain_display(source) && runtime_answer(source, answer) {
                exact.push([source, answer]);
                if let Some(row) = numeric_pattern(source, answer) {
                    if !numeric.contains(&row) {
                        numeric.push(row);
                    }
                }
            }
            if let Some(pattern) = pattern(source, answer).or_else(|| {
                seen.contains(source)
                    .then(|| named_pattern(source, answer, actor_names))
                    .flatten()
            }) {
                if !patterns.contains(&pattern) {
                    patterns.push(pattern);
                }
            }
        }
    }
    let mut table = json!({"version": 1, "exact": exact, "patterns": patterns});
    if !numeric.is_empty() {
        table["numeric"] = json!(numeric);
    }
    table
}

fn contains_object(value: &Value) -> bool {
    match value {
        Value::Object(_) => true,
        Value::Array(items) => items.iter().any(contains_object),
        _ => false,
    }
}

#[test]
fn backstop_dedup_matches_quadratic_reference_byte_for_byte() {
    let dir = std::env::temp_dir().join(format!("rpgt-tf-dedup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut cache = TranslationCache::at(dir.join("cache.json"), "Japanese", "English").unwrap();

    let mut seen = BTreeSet::new();
    let mut lookahead = BTreeSet::new();
    let mut owned_extracted = Vec::new();
    let actor_names: BTreeSet<&str> = ["Alice", "Bob"].into_iter().collect();

    // Duplicate numeric ratio and colon rows (different numbers, identical template).
    for (n, m) in [(1, 10), (2, 10), (3, 10), (4, 10)] {
        let s = format!("収集率 {n}/{m}");
        let t = format!("Collection {n}/{m}");
        cache.put(&s, &t);
        seen.insert(s);

        let c = format!("階層：{n}階");
        let ct = format!("Floor: {n}F");
        cache.put(&c, &ct);
        seen.insert(c);
    }

    // Duplicate named patterns (different actor names, identical template).
    for name in ["Alice", "Bob"] {
        let s = format!("{name}は森へ出発した。");
        let t = format!("{name} departed for the forest.");
        cache.put(&s, &t);
        seen.insert(s);
    }

    // Duplicate slot patterns (%1 vs %2 normalizing to slot 0) plus many unique entries.
    for (src, dst) in [
        ("%1を手に入れた！", "Obtained %1!"),
        ("%2を手に入れた！", "Obtained %2!"),
        ("%1が%2に攻撃した！", "%1 attacked %2!"),
        ("%2が%1に攻撃した！", "%2 attacked %1!"),
    ] {
        cache.put(src, dst);
        owned_extracted.push(src.to_owned());
        lookahead.insert(src.to_owned());
    }

    for i in 0..400 {
        let s = format!("%1はイベント{i}をクリアした！");
        let t = format!("%1 cleared event {i}!");
        cache.put(&s, &t);
        owned_extracted.push(s);
    }

    let extracted: BTreeSet<&str> = owned_extracted.iter().map(String::as_str).collect();
    let got = backstop(&seen, &lookahead, &extracted, &cache, &actor_names);
    let expected = backstop_reference(&seen, &lookahead, &extracted, &cache, &actor_names);

    assert_eq!(
        serde_json::to_vec(&got).unwrap(),
        serde_json::to_vec(&expected).unwrap(),
        "backstop output must be byte-identical to quadratic reference"
    );
    // Verify the dedup invariant: pattern and numeric rows are nested arrays of
    // strings/numbers (no objects whose key order could differ under preserve_order).
    assert!(!contains_object(&got["patterns"]));
    assert!(!contains_object(&got["numeric"]));
    assert_eq!(got["numeric"].as_array().unwrap().len(), 2);
    assert!(got["patterns"].as_array().unwrap().len() >= 402);

    let _ = std::fs::remove_dir_all(&dir);
}
