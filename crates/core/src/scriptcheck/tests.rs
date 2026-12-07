use super::*;

#[test]
fn short_translations_need_evidence_of_collapse() {
    let source = "地下室の扉を開けてください。";
    for answer in ["X", "¿", "［"] {
        assert!(!translation_ok(source, answer, "ja", "en"), "{answer}");
    }
    assert!(answer_defect(source, "Mira", "ja", "en", &[], Some("Mira")).is_some());
    assert!(!translation_ok(
        "Mira: Open the northern gate.",
        "Mira",
        "en",
        "fr"
    ));
    assert!(translation_ok("A", "B", "en", "fr"));
    assert!(translation_ok("はい。", "O", "ja", "fr"));
    assert!(translation_ok("……", "…", "ja", "en"));
    assert!(translation_ok("ドンドンドンドン！", "Bang!", "ja", "en"));
    assert!(translation_ok("ドンドンドンドン！", "!", "ja", "en"));
    assert!(translation_ok("Mariposadelvalle", "M", "es", "en"));
    assert!(translation_ok("１２３４５６７８９", "42", "ja", "en"));
    assert!(translation_ok("Mira", "Mira", "en", "fr"));
    for (target, one_word) in [("ja", "門"), ("zh-hans", "门"), ("ko", "문")] {
        assert!(
            answer_defect("Open the northern gate.", one_word, "en", target, &[], None).is_none()
        );
    }
}

#[test]
fn json_separator_repair_needs_a_complete_answer_and_an_unambiguous_source() {
    let source = "地下室の扉を開けてください。";
    let answer = "\" , Please open the cellar door.";
    assert_eq!(
        repair_json_separator(source, answer, "ja", "en", &[]),
        Some("Please open the cellar door.")
    );
    for source in [
        "地下室の扉を開けてください。,",
        "地下室の\"扉\"を開けてください。",
    ] {
        assert!(repair_json_separator(source, answer, "ja", "en", &[]).is_none());
    }
    assert!(repair_json_separator(source, "\",No", "ja", "en", &[]).is_none());
    assert!(
        repair_json_separator(source, "\",地下室の扉を開けてください。", "ja", "en", &[]).is_none()
    );
}

#[test]
fn copied_caps_are_distinct_from_indicators_names_and_shared_labels() {
    for answer in [
        "SKILL COST: HP 5",
        "Skill cost HP 5",
        "Compétence COST : HP 5",
    ] {
        assert!(!translation_ok("SKILL COST: HP 5", answer, "en", "fr"));
    }
    assert!(!can_keep_unchanged("COST5", "en", "fr", &[]));
    assert!(!translation_ok(
        r"Skill COST: SP \V[2]",
        r"Compétence COST : SP \V[2]",
        "en",
        "fr",
    ));
    assert!(!can_keep_unchanged("DAMAGE 50", "en", "fr", &[]));
    assert!(translation_ok("COST: 5", "Cost: 5", "en", "Romanian"));
    for text in ["HP 100", "SP: 5", "Lv. 12", "B2F", "OPTIONS"] {
        assert!(translation_ok(text, text, "en", "fr"), "{text}");
    }
    assert!(translation_ok_with_names(
        "SKILL COST: HP 5",
        "SKILL COST: HP 5",
        "en",
        "fr",
        &["SKILL COST"]
    ));
}

#[test]
fn copied_rpg_labels_require_a_shared_target_spelling() {
    for target in [
        "de", "fr", "es", "pt", "id", "vi", "ru", "ko", "zh-hans", "zh-hant", "th",
    ] {
        for text in [
            "Defend", "Items", "Equip", "Skill", "Skills", "Save", "Load", "Continue", "Quit",
            "Settings", "Back", "YES", "Cancel", "BUY", "Sell", "Exit",
        ] {
            assert!(
                !can_keep_unchanged(text, "en", target, &[]),
                "{target}: {text}"
            );
        }
    }
    assert!(!can_keep_unchanged("Status", "en", "fr", &[]));
    assert!(!can_keep_unchanged("Menu", "en", "de", &[]));
    assert!(!can_keep_unchanged("NO", "en", "de", &[]));
    assert!(can_keep_unchanged("NO", "en", "es", &[]));
    assert!(can_keep_unchanged("Defend", "en", "de", &["Defend"]));
}

#[test]
fn short_english_commands_are_not_kept_as_translations() {
    let mut missed = Vec::new();
    for target in [
        "de", "fr", "es", "pt", "vi", "id", "ru", "ko", "zh-hans", "zh-hant", "th",
    ] {
        for text in [
            "Quit game",
            "Load game",
            "Wait here.",
            "Follow me!",
            "New Game",
            "Save Your Game",
            "Open The Northern Gate",
        ] {
            if can_keep_unchanged(text, "en", target, &[]) {
                missed.push((target, text));
            }
        }
    }
    for target in ["ru", "ko", "zh-hans", "zh-hant", "th"] {
        for text in ["Attack", "Menu", "OPEN"] {
            if can_keep_unchanged(text, "en", target, &[]) {
                missed.push((target, text));
            }
        }
        for text in ["OK", "HP 100", "Lv. 12", "B2F"] {
            assert!(
                can_keep_unchanged(text, "en", target, &[]),
                "{target}: {text}"
            );
        }
        assert!(can_keep_unchanged(
            "Silverwood Gate",
            "en",
            target,
            &["Silverwood Gate"]
        ));
    }
    assert!(can_keep_unchanged("Options", "en", "fr", &[]));
    assert!(can_keep_unchanged("Start", "en", "de", &[]));
    assert!(
        missed.is_empty(),
        "{} copied commands accepted: {missed:?}",
        missed.len()
    );
}

#[test]
fn legitimate_answers_survive_product_checks() {
    let fixtures: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../../../bench/legitimate-answers-v1.json")).unwrap();
    let mut rejected = Vec::new();
    let mut count = 0;
    for row in fixtures {
        let src = row["source"].as_str().unwrap();
        let keep: Vec<_> = row["keep"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .collect();
        for tgt in row["targets"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(serde_json::Value::as_str)
        {
            let mut check = |source, answer| {
                count += 1;
                if !translation_ok_with_names(source, answer, src, tgt, &keep)
                    || (source == answer && !can_keep_unchanged(source, src, tgt, &keep))
                {
                    rejected.push(format!("{src}→{tgt}: {answer}"));
                }
            };
            if let Some(rows) = row["unchanged"].as_array() {
                for text in rows.iter().filter_map(serde_json::Value::as_str) {
                    check(text, text);
                }
            } else {
                check(
                    row["text"].as_str().unwrap(),
                    row["answer"].as_str().unwrap(),
                );
            }
        }
    }
    assert!(
        rejected.is_empty(),
        "{} of {count} product false flags: {rejected:?}",
        rejected.len()
    );
}

#[test]
fn mixed_chinese_and_vietnamese_keep_source_evidence() {
    assert_eq!(
        completeness("请打开 the northern gate.", "en", "zh-hans"),
        "partial"
    );
    assert_eq!(
        completeness(
            "Please open the northern gate and wait here, Đ.",
            "en",
            "vi"
        ),
        "untranslated"
    );
    assert_eq!(
        completeness(
            "Please open the northern gate and wait here, ở.",
            "en",
            "vi"
        ),
        "untranslated"
    );
}

#[test]
fn names_in_unsegmented_text_and_case_variants_are_removed() {
    for (source, answer, name, remaining) in [
        ("黒川さん", "黒川在等。", "黒川", " 在等。"),
        ("ひかりさん", "ひかりです", "ひかり", " です"),
        ("カイさん", "カイです", "カイ", " です"),
        ("มะลิมา", "มะลิรอ", "มะลิ", " รอ"),
        ("Míra waits", "MÍRA vient", "Míra", "  vient"),
    ] {
        assert_eq!(without_kept_names(source, answer, &[name]), remaining);
    }
}

#[test]
fn japanese_only_forms_are_recognized() {
    for ch in "薬験経険絵続撃獣闘覚錬訳仏枠".chars() {
        assert_eq!(
            leftover_source(&ch.to_string(), "ja", "zh-hans"),
            [ch.to_string()]
        );
    }
}

#[test]
fn chinese_variants_accept_shared_text_and_reject_mixed_script() {
    assert_eq!(
        completeness("请打开图书馆。", "English", "zh-hans"),
        "complete"
    );
    assert_eq!(
        completeness("請打開圖書館。", "English", "zh-hans"),
        "untranslated"
    );
    assert_eq!(
        completeness("请打開圖書館。", "English", "zh-hans"),
        "partial"
    );
    assert_eq!(
        completeness("请打开图书馆。", "English", "zh-hant"),
        "untranslated"
    );
    assert!(translation_ok(
        "Go this way.",
        "向北走。",
        "English",
        "zh-hant"
    ));
}

#[test]
fn japanese_only_han_requires_translation_except_kept_names() {
    for target in ["zh-hans", "zh-hant"] {
        assert_eq!(completeness("駅", "Japanese", target), "untranslated");
        assert_eq!(completeness("打開図書館。", "Japanese", target), "partial");
        assert!(translation_ok_with_names(
            "黒川さんは待っている。",
            "黒川在等。",
            "Japanese",
            target,
            &["黒川"],
        ));
    }
}

#[test]
fn only_hangul_is_primary_in_korean() {
    assert_eq!(primary_scripts("Korean"), Some(["Hangul"].as_slice()));
    assert_eq!(completeness("図書館", "ja", "ko"), "untranslated");
    assert_eq!(completeness("図書館에 가자.", "ja", "ko"), "partial");
    assert!(leftover_source("図書館에 가자.", "en", "ko").is_empty());
    assert!(translation_ok_with_names(
        "北条さんが来る。",
        "北条가 옵니다.",
        "Japanese",
        "Korean",
        &["北条"],
    ));
}

#[test]
fn german_mid_sentence_nouns_and_vietnamese_diacritics_supply_evidence() {
    assert_eq!(
        benchmark_language_id_for_target("Zum Bahnhof Ausgang", "German"),
        Some("german")
    );
    assert_eq!(
        benchmark_language_id_for_target("Đóng", "Vietnamese"),
        Some("vietnamese")
    );
    assert_eq!(
        benchmark_language_id_for_target("Mo\u{031b}\u{0309}", "Vietnamese"),
        Some("vietnamese")
    );
    assert_eq!(benchmark_language_id_for_target("Café", "Vietnamese"), None);
}

#[test]
fn copied_prose_requires_positive_source_evidence() {
    assert!(!translation_ok(
        "Save your game",
        "SAVE YOUR GAME",
        "English",
        "German"
    ));
    assert!(translation_ok(
        "入口通行",
        "入口通行",
        "Japanese",
        "zh-hans"
    ));
    assert!(!can_keep_unchanged(
        "Please close the northern gate.",
        "en",
        "de",
        &[]
    ));
    assert!(!can_keep_unchanged(
        "橋を渡ってください。",
        "ja",
        "zh-hans",
        &[]
    ));
    assert!(translation_ok(
        "Save your game",
        "Spiel speichern",
        "English",
        "German"
    ));
}

#[test]
fn scripts_and_leftovers() {
    assert_eq!(char_script('あ'), Some("Hiragana"));
    assert_eq!(char_script('・'), None);
    assert_eq!(char_script('ー'), None);
    assert_eq!(char_script('\u{a640}'), Some("Cyrillic"));
    assert_eq!(char_script('\u{08a0}'), Some("Arabic"));
    assert_eq!(char_script('\u{5de0}'), Some("Han"));
    assert_eq!(char_script('\u{8a00}'), Some("Han"));
    assert!(lang_scripts("日本語").unwrap().contains(&"Katakana"));
    assert_eq!(
        leftover_source("The \\c[10]赤色\\c[0] button", "Japanese", "English"),
        vec!["赤色".to_string()]
    );
    assert_eq!(leftover_count("Button \\C[3]", "Japanese", "English"), 0);
    assert!(leftover_source("maison", "French", "English").is_empty());
}

#[test]
fn latin_script_languages() {
    for name in [
        "English",
        "en",
        "French",
        "German",
        "Spanish",
        "Portuguese",
        "Italian",
        "Turkish",
        "Polish",
        "Czech",
        "Swedish",
        "Dutch",
        "Vietnamese",
        "Indonesian",
        "español",
        "Portuguese (Brazil)",
    ] {
        assert!(latin_script(name), "{name}");
    }
    for name in [
        "Japanese",
        "日本語",
        "Chinese",
        "Chinese (Traditional)",
        "Korean",
        "한국어",
        "Russian",
        "Ukrainian",
        "Greek",
        "Arabic",
        "Hebrew",
        "Thai",
        "Hindi",
        "Klingon",
        "",
    ] {
        assert!(!latin_script(name), "{name}");
    }
}

#[test]
fn completeness_states() {
    assert_eq!(
        completeness("This village is dangerous.", "Japanese", "English"),
        "complete"
    );
    assert_eq!(
        completeness("この村は危険", "Japanese", "English"),
        "untranslated"
    );
    assert_eq!(
        completeness("The この村 button", "Japanese", "English"),
        "partial"
    );
    assert_eq!(completeness("bonjour", "French", "English"), "unknown");
}

#[test]
fn benchmark_does_not_count_an_annotated_name_as_untranslated_prose() {
    let source = "灯子は橋を渡った。";
    let name = ["灯子".into()];
    let answer = "灯子 crossed the bridge.";
    assert_eq!(completeness(answer, "ja", "en"), "partial");
    assert_eq!(
        benchmark_completeness(source, answer, "ja", "en", &name),
        "complete"
    );
    assert_eq!(
        benchmark_completeness(source, "灯子 crossed the 橋.", "ja", "en", &name),
        "partial"
    );
    assert_eq!(
        benchmark_completeness("橋を渡った。", answer, "ja", "en", &name),
        "partial"
    );
    assert_eq!(
        benchmark_completeness("Inventario", "Inventory", "es", "en", &[]),
        "unknown"
    );
    assert_eq!(
        benchmark_completeness("42", "42", "es", "en", &[]),
        "unknown"
    );
}

#[test]
fn taiwanese_shared_glyph_does_not_make_traditional_prose_mixed() {
    assert_eq!(completeness("她在床邊等著。", "en", "zh-Hant"), "complete");
    assert_eq!(
        completeness("她在床边等着。", "en", "zh-Hant"),
        "untranslated"
    );
    assert_eq!(completeness("她在床邊看见花。", "en", "zh-Hant"), "partial");
}

#[test]
fn short_commands_are_not_kept_as_sound_effects() {
    let can_keep = |text| can_keep_unchanged(text, "Japanese", "English", &[]);
    assert!(can_keep("ドンドン！"));
    assert!(can_keep(r"\C[0]123…"));
    assert!(!can_keep("行け！"));
    assert!(!can_keep("行け行け！"));
}

#[test]
fn explicitly_retained_names_are_excluded_from_language_evidence() {
    let source = "灯子はこの本を見つけた。";
    let answer = "The keeper found the book with 『灯子』.";
    assert!(!translation_ok(source, answer, "ja", "en"));
    assert!(translation_ok_with_names(
        source,
        answer,
        "ja",
        "en",
        &["灯子"]
    ));
    assert!(!translation_ok_with_names(
        source,
        "The keeper found 『古い本』 with 『灯子』.",
        "ja",
        "en",
        &["灯子"]
    ));
    assert!(!translation_ok_with_names(
        source,
        "The keeper found the book with 『灯子』 and 『灯子』.",
        "ja",
        "en",
        &["灯子"]
    ));
    assert!(!translation_ok_with_names(
        "扉が開いた。",
        answer,
        "ja",
        "en",
        &["灯子"]
    ));
}

#[test]
fn a_quoted_source_phrase_is_partial_even_in_a_fluent_answer() {
    assert_eq!(
        completeness("The keeper read 『古いカード』 aloud.", "ja", "en"),
        "partial"
    );
    assert_eq!(
        completeness(
            "The keeper read 『la porte reste fermée』 and wrote down what the sign said.",
            "fr",
            "en"
        ),
        "partial"
    );
    assert_eq!(
        completeness("The keeper read 『Ada』 aloud.", "fr", "en"),
        "complete"
    );
}

#[test]
fn translation_ok_matrix() {
    assert!(translation_ok("あ\\C[1]", "A\\C[1]", "ja", "English"));
    assert!(!translation_ok("あ\\C[1]", "A", "ja", "English"));
    assert!(!translation_ok(
        "あ\\C[1]",
        "A\\C[1]\\C[2]",
        "ja",
        "English"
    ));
    assert!(!translation_ok("あ", "あ", "ja", "English"));
    assert!(!translation_ok(
        "あ",
        "Absolutely! Here's the translation for the Japanese string you wanted me to translate",
        "ja",
        "English"
    ));
}
