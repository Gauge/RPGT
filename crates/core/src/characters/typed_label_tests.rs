use super::*;

const SPEAKER: &str = "ルミオ";
const OTHER: &str = "ネミラ";
const PAIR: (&str, &str) = ("Japanese", "English");
const PROFILE: &str = "plamo-3-translate-0-8b";

fn fixture(root: &std::path::Path, messages: &[&[&str]], profiles: bool) -> (Game, Vec<Scene>) {
    let game = Game {
        path: root.to_owned(),
        engine: crate::engine::EngineKind::Mz,
        exe: None,
        title: String::new(),
        js_base: "js".into(),
        data_base: "data".into(),
    };
    let data = root.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("Actors.json"),
        json!([null, {"id": 1, "name": SPEAKER, "profile": if profiles {"he/him"} else {""}},
                      {"id": 2, "name": OTHER, "profile": if profiles {"she/her"} else {""}}])
        .to_string(),
    )
    .unwrap();
    let mut commands = Vec::new();
    for &rows in messages {
        commands.push(json!({"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, ""]}));
        commands.extend(
            rows.iter()
                .map(|text| json!({"code": 401, "indent": 0, "parameters": [text]})),
        );
    }
    commands.push(json!({"code": 0, "indent": 0, "parameters": []}));
    std::fs::write(
        data.join("Map001.json"),
        json!({"events": [null, {"id": 1, "pages": [{"list": commands}]}]}).to_string(),
    )
    .unwrap();
    let cfg = Settings::default();
    let scan = crate::engine::scan_cfg(&cfg, &game).unwrap();
    let assets = game.assets();
    let extraction = extract::extract(&game, scan.as_ref(), assets.as_ref()).unwrap();
    let scenes = scene::assemble(&game, &extraction).unwrap();
    (game, scenes)
}

fn index(game: &Game, scenes: &[Scene]) -> Index {
    let mut index = Index::new(game, PAIR, scenes, &BTreeSet::new()).unwrap();
    index.configure_exchanges(
        Some(crate::runtime::prompt_profile(PROFILE).unwrap()),
        PAIR,
        scenes,
        None,
    );
    index
}

fn line<'a>(scenes: &'a [Scene], text: &str) -> &'a scene::Line {
    scenes
        .iter()
        .flat_map(|scene| &scene.lines)
        .find(|line| !line.name && line.source == text)
        .unwrap()
}

fn exchange(index: &Index, line: &scene::Line, context: bool) -> Option<String> {
    index
        .exchange_source(&line.source, Some(line), None, context)
        .map(str::to_owned)
}

#[test]
fn typed_labels_never_supply_the_speakers_own_exchange() {
    const FOLLOWUP: &str = "ルミオは封筒を折る。";
    for label in [
        "ルミオ",
        "【ルミオ】",
        "【ルミオ】どこへ行こう？",
        "ルミオ：どこへ行こう？",
        "ルミオ: どこへ行こう？",
        "ルミオ「どこへ行こう？」",
        "ルミオ【どこへ行こう？】",
        r"\C[2]  【ルミオ\C[0]】：どこへ行こう？",
    ] {
        let home = crate::runtime::tests::TestHome::new();
        let (game, scenes) = fixture(home.path(), &[&[label, FOLLOWUP]], true);
        let index = index(&game, &scenes);
        let first = line(&scenes, label);
        let later = line(&scenes, FOLLOWUP);
        assert_eq!(exchange(&index, first, true), None, "{label}");
        assert_eq!(exchange(&index, later, true), None, "{label}");
        assert_eq!(index.names(&first.key), [SPEAKER]);
        assert_eq!(index.names(&later.key), [SPEAKER]);
        assert!(later.speaker.is_none());
        let mentions = if matches!(label, "ルミオ" | "【ルミオ】") {
            2
        } else {
            1
        };
        assert_eq!(
            index.scanned.candidates[SPEAKER].mentioned, mentions,
            "{label}"
        );
    }
}

#[test]
fn actor_code_labels_identify_the_speaker_of_the_whole_message() {
    const FOLLOWUP: &str = "ルミオは折り紙を続ける。";
    const NEXT: &str = "紙を探しに出かけた。";
    for label in [
        r"\N[1]",
        r"【\N[1]】",
        r"【\N[1]】どこへ行こう？",
        r"\N[1]：どこへ行こう？",
        r"\n[1]: どこへ行こう？",
        r"\N[1]「どこへ行こう？」",
        r"\C[2]  【\N[1]\C[0]】：どこへ行こう？",
    ] {
        let home = crate::runtime::tests::TestHome::new();
        let (game, scenes) = fixture(home.path(), &[&[label, FOLLOWUP], &[NEXT]], true);
        let index = index(&game, &scenes);
        let first = line(&scenes, label);
        let later = line(&scenes, FOLLOWUP);
        assert_eq!(exchange(&index, first, true), None, "{label}");
        assert_eq!(exchange(&index, later, true), None, "{label}");
        assert_eq!(
            index
                .scanned
                .typed_speakers
                .get(&later.key)
                .map(String::as_str),
            Some(SPEAKER)
        );
        assert_eq!(index.names(&first.key), [SPEAKER]);
        assert!(!index.scanned.mentions_by_line.contains_key(&first.key));
        let mentions = if matches!(label, r"\N[1]" | r"【\N[1]】") {
            2
        } else {
            1
        };
        assert_eq!(index.scanned.candidates[SPEAKER].mentioned, mentions);
        assert_eq!(
            exchange(&index, line(&scenes, NEXT), true).as_deref(),
            Some(SPEAKER)
        );
    }
}

#[test]
fn actor_codes_in_prose_remain_exchange_mentions() {
    let home = crate::runtime::tests::TestHome::new();
    const AFTER_OMITTED: &str = r"【 \N[1] 】";
    const SECOND_OCCURRENCE: &str = r"【\N[1]】\N[1]にも紙が必要だ。";
    const NEXT: &str = "渡したそうだ。";
    let mentions = [
        r"\N[1]、折り紙を続ける。",
        r"\N[1]！",
        r"\N[1]は先に出た。",
        r"昨日は\N[1]に会った。",
    ];
    let mut messages: Vec<&[&str]> = mentions.iter().map(std::slice::from_ref).collect();
    messages.extend([
        ["……", AFTER_OMITTED, "まだ紙がある。"].as_slice(),
        [SECOND_OCCURRENCE].as_slice(),
        [NEXT].as_slice(),
    ]);
    let (game, scenes) = fixture(home.path(), &messages, true);
    let index = index(&game, &scenes);
    for text in mentions {
        assert_eq!(
            exchange(&index, line(&scenes, text), false).as_deref(),
            Some(SPEAKER),
            "{text}"
        );
    }
    let omitted = line(&scenes, AFTER_OMITTED);
    assert!(!index.scanned.typed_speakers.contains_key(&omitted.key));
    assert_eq!(index.names(&omitted.key), [SPEAKER]);
    assert_eq!(exchange(&index, omitted, false), None);
    assert_eq!(
        exchange(&index, line(&scenes, SECOND_OCCURRENCE), false),
        None
    );
    assert_eq!(
        exchange(&index, line(&scenes, NEXT), true).as_deref(),
        Some(SPEAKER)
    );
}

#[test]
fn drawn_actor_code_labels_use_the_same_subject_rules() {
    let home = crate::runtime::tests::TestHome::new();
    let (game, scenes) = fixture(home.path(), &[], true);
    let index = index(&game, &scenes);
    for (drawn, expected) in [
        (r"\N[1]：封筒を折る。", None),
        (r"if(flag)\N[1]：封筒を折る。", None),
        (r"\C[2]【\N[1]】\C[0]\N[2]に知らせた", Some(OTHER)),
        ("\\N[1]\n封筒を折る。", None),
        (r"\N[1]", None),
        (r"\N[1]は封筒を折る。", Some(SPEAKER)),
        (r"\N[999]：\N[1]に知らせた", Some(SPEAKER)),
    ] {
        assert_eq!(
            index.exchange_source(drawn, None, None, false),
            expected,
            "{drawn}"
        );
    }
}

#[test]
fn another_character_in_the_message_still_supplies_the_exchange() {
    const FIRST: &str = "ルミオ：ネミラに封筒を渡す。";
    const LATER: &str = "ルミオにも紙は必要だ。";
    let home = crate::runtime::tests::TestHome::new();
    let (game, scenes) = fixture(home.path(), &[&[FIRST, LATER]], true);
    set(&game, PAIR, OTHER, Some("she"), None).unwrap();
    let index = index(&game, &scenes);
    let first = line(&scenes, FIRST);
    let later = line(&scenes, LATER);
    assert_eq!(index.names(&first.key), [OTHER, SPEAKER]);
    for current in [first, later] {
        let chosen = exchange(&index, current, true).unwrap();
        assert_eq!(chosen, OTHER);
        let mut cache =
            TranslationCache::at(home.path().join("cache.json"), PAIR.0, PAIR.1).unwrap();
        cache.put(OTHER, "Nemira");
        let pair = index.exchange_for(&chosen, &cache).unwrap();
        assert_eq!(pair.user, "ネミラの話をしよう。彼女は女性だ。");
        assert_eq!(pair.assistant, "Let's talk about Nemira. She is a woman.");
    }
    assert_eq!(index.exchange_changed(later), index.pronoun_change(OTHER));
}

#[test]
fn a_label_in_a_previous_message_cannot_supply_the_next_exchange_or_speaker() {
    const FIRST: &str = "ルミオ：封筒を折る。";
    const SAME: &str = "切手も用意した。";
    const NEXT: &str = "出かけたようだ。";
    const REAL_MENTION: &str = "ルミオに伝えた。";
    let home = crate::runtime::tests::TestHome::new();
    let (game, scenes) = fixture(
        home.path(),
        &[&[FIRST, SAME], &[NEXT], &[REAL_MENTION]],
        true,
    );
    set(&game, PAIR, SPEAKER, Some("he"), None).unwrap();
    let index = index(&game, &scenes);
    let same = line(&scenes, SAME);
    let next = line(&scenes, NEXT);
    assert!(index.names(&same.key).is_empty());
    assert!(index.scanned.typed_speakers.contains_key(&same.key));
    assert!(!index.scanned.typed_speakers.contains_key(&next.key));
    assert_eq!(exchange(&index, next, true), None);
    assert_eq!(index.exchange_changed(next), None);
    assert_eq!(
        exchange(&index, line(&scenes, REAL_MENTION), true).as_deref(),
        Some(SPEAKER)
    );
}

#[test]
fn ordinary_mentions_and_a_later_extracted_row_stay_mentions() {
    const AFTER_OMITTED: &str = "【 ルミオ 】";
    const ACTUAL_LABEL: &str = "ルミオ：もう紙がない。";
    let mentions: &[&[&str]] = &[
        &["ルミオ、封筒を折る。"],
        &["ルミオ！"],
        &["ルミオは先に出た。"],
        &["ルミオ。"],
    ];
    let home = crate::runtime::tests::TestHome::new();
    let messages: Vec<_> = mentions
        .iter()
        .copied()
        .chain([
            ["……", AFTER_OMITTED, "まだ紙がある。"].as_slice(),
            [ACTUAL_LABEL].as_slice(),
        ])
        .collect();
    let (game, scenes) = fixture(home.path(), &messages, true);
    assert!(!scenes
        .iter()
        .flat_map(|scene| &scene.lines)
        .any(|line| line.source == "……"));
    let index = index(&game, &scenes);
    for &message in mentions {
        let text = *message.last().unwrap();
        assert_eq!(
            exchange(&index, line(&scenes, text), false).as_deref(),
            Some(SPEAKER),
            "{text}"
        );
    }
    let omitted = line(&scenes, AFTER_OMITTED);
    assert!(!index.scanned.typed_speakers.contains_key(&omitted.key));
    assert_eq!(index.names(&omitted.key), [SPEAKER]);
    assert_eq!(exchange(&index, omitted, false), None);
    assert_eq!(exchange(&index, line(&scenes, ACTUAL_LABEL), false), None);
}

#[test]
fn bare_names_stay_in_evidence_and_headers_but_never_supply_an_exchange() {
    const NEXT: &str = "もう着いたようだ。";
    for bare in [
        "ルミオ",
        "「 ルミオ 」",
        r"\C[2] 【ルミオ】 \C[0]",
        r"\N[1]",
        r"『\N[1]』",
    ] {
        let home = crate::runtime::tests::TestHome::new();
        let (game, scenes) = fixture(home.path(), &[&[bare], &[NEXT]], true);
        set(&game, PAIR, SPEAKER, Some("he"), None).unwrap();
        let index = index(&game, &scenes);
        let first = line(&scenes, bare);
        let next = line(&scenes, NEXT);
        assert_eq!(index.names(&first.key), [SPEAKER], "{bare}");
        assert_eq!(index.scanned.candidates[SPEAKER].mentioned, 1, "{bare}");
        assert_eq!(exchange(&index, first, false), None, "{bare}");
        assert_eq!(exchange(&index, next, true), None, "{bare}");
        assert_eq!(index.exchange_changed(next), None, "{bare}");
        assert_eq!(
            index.exchange_source(bare, None, None, false),
            None,
            "{bare}"
        );
    }
}

#[test]
fn inline_labels_can_start_and_change_speakers_after_the_first_row() {
    const LABELS: &[&str] = &[
        "ネミラ：話を続ける。",
        "【ネミラ】：話を続ける。",
        "【ネミラ】話を続ける。",
        "ネミラ「話を続ける。」",
        r"\N[2]：話を続ける。",
    ];
    const FOLLOWUP: &str = "ネミラが封筒を持っている。";
    const SWITCH: &str = "ルミオ：ネミラに知らせよう。";
    const LAST: &str = "ルミオも来た。";
    const OWN_MENTION: &str = "ルミオ";
    for first in ["紙を用意した。", "ルミオ：紙を用意した。"] {
        for &label in LABELS {
            let home = crate::runtime::tests::TestHome::new();
            let (game, scenes) = fixture(
                home.path(),
                &[&[first, label, FOLLOWUP, OWN_MENTION, SWITCH, LAST]],
                true,
            );
            let index = index(&game, &scenes);
            let typed = |text| {
                index
                    .scanned
                    .typed_speakers
                    .get(&line(&scenes, text).key)
                    .map(String::as_str)
            };
            assert_eq!(typed(label), Some(OTHER), "{label}");
            assert_eq!(typed(FOLLOWUP), Some(OTHER), "{label}");
            assert_eq!(typed(OWN_MENTION), Some(OTHER));
            assert_eq!(typed(SWITCH), Some(SPEAKER));
            assert_eq!(typed(LAST), Some(SPEAKER));
            assert_eq!(exchange(&index, line(&scenes, FOLLOWUP), false), None);
            assert_eq!(
                exchange(&index, line(&scenes, SWITCH), false).as_deref(),
                Some(OTHER)
            );
            assert_eq!(exchange(&index, line(&scenes, LAST), false), None);
        }
    }
}

#[test]
fn a_second_occurrence_in_the_previous_message_is_a_real_mention() {
    const FIRST: &str = "ルミオ：ルミオにも紙が必要だ。";
    const NEXT: &str = "渡したそうだ。";
    let home = crate::runtime::tests::TestHome::new();
    let (game, scenes) = fixture(home.path(), &[&[FIRST], &[NEXT]], true);
    let index = index(&game, &scenes);
    assert_eq!(exchange(&index, line(&scenes, FIRST), false), None);
    assert_eq!(
        exchange(&index, line(&scenes, NEXT), true).as_deref(),
        Some(SPEAKER)
    );
    assert_eq!(index.scanned.candidates[SPEAKER].mentioned, 1);
}

#[test]
fn drawn_and_multiline_text_use_the_first_line_as_the_label() {
    const FIRST: &str = "ルミオ\n折り紙がある。";
    const NEXT: &str = "戻ったようだ。";
    let home = crate::runtime::tests::TestHome::new();
    let (game, scenes) = fixture(home.path(), &[&[FIRST, NEXT]], true);
    let index = index(&game, &scenes);
    assert!(index
        .scanned
        .typed_speakers
        .contains_key(&line(&scenes, FIRST).key));
    assert!(!index
        .scanned
        .typed_speakers
        .contains_key(&line(&scenes, NEXT).key));
    assert_eq!(exchange(&index, line(&scenes, NEXT), true), None);
    for (drawn, expected) in [
        ("ルミオ：封筒を折る。", None),
        ("【ルミオ】ルミオは封筒を折る。", None),
        ("ルミオ\n封筒を折る。", None),
        ("ルミオ\n\\C[0]", None),
        ("ルミオ", None),
        ("ルミオ「ネミラに知らせた」", Some(OTHER)),
    ] {
        assert_eq!(
            index.exchange_source(drawn, None, None, false),
            expected,
            "{drawn}"
        );
    }
}

#[test]
fn typed_speech_supplies_the_same_guess_and_evidence_in_parallel() {
    const FIRST: &str = "ルミオ：俺が封筒を折る。";
    const SECOND: &str = "俺は切手も貼る。";
    const THIRD: &str = "これで送れる。";
    let home = crate::runtime::tests::TestHome::new();
    let messages: Vec<&[&str]> =
        std::iter::repeat_n([FIRST, SECOND, THIRD].as_slice(), 201).collect();
    let (game, scenes) = fixture(home.path(), &messages, false);
    let scan = |threads| {
        Scanned::new_with_threads(&game, "ja", &scenes, &BTreeSet::new(), threads).unwrap()
    };
    let serial = scan(1);
    let candidate = &serial.candidates[SPEAKER];
    assert_eq!(candidate.guess, Some(clues::Guess::He));
    assert_eq!(candidate.spoken, 603);
    assert_eq!(candidate.mentioned, 0);
    assert_eq!(
        candidate.spoken_examples,
        ["俺が封筒を折る。", SECOND, THIRD]
    );
    assert_eq!(serial, scan(4));
}
