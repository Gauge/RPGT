use super::*;

const NAME: &str = "ルミオ";

fn game(path: &std::path::Path) -> Game {
    Game {
        path: path.to_owned(),
        engine: crate::engine::EngineKind::Mz,
        exe: None,
        title: String::new(),
        js_base: "js".into(),
        data_base: "data".into(),
    }
}

fn story(lines: &[(&str, Option<&str>)]) -> Vec<Scene> {
    vec![Scene {
        kind: String::new(),
        context: Default::default(),
        lines: lines
            .iter()
            .enumerate()
            .map(|(index, &(source, speaker))| scene::Line {
                source: source.into(),
                file: "Map001.json".into(),
                path: Vec::new(),
                offset: None,
                key: index.to_string(),
                command: None,
                message_row: None,
                speaker: speaker.map(|name| crate::engine::mvmz::scenes::Speaker {
                    name: Some(name.into()),
                    ..Default::default()
                }),
                name: false,
                page: None,
            })
            .collect(),
    }]
}

#[test]
fn spoken_families_use_distinct_lines_weights_and_agreement() {
    let cases: &[(&[&str], Option<clues::Guess>)] = &[
        (
            &["俺は紙を切る。", "俺が紙を貼る。", "できた。"],
            Some(clues::Guess::He),
        ),
        (
            &["あたしは紙を切る。", "あたいが紙を貼る。", "できた。"],
            Some(clues::Guess::She),
        ),
        (
            &["僕は切る。", "ぼくが貼る。", "ボクは折る。", "僕も運ぶ。"],
            Some(clues::Guess::He),
        ),
        (&["僕は切る。", "ぼくが貼る。", "ボクは折る。"], None),
        (&["俺は切る。", "俺は切る。", "俺は切る。"], None),
        (&["俺は切る。", "俺が貼る。"], None),
        (
            &["切るぜ。", "貼るぞ。", "できたぞ。"],
            Some(clues::Guess::He),
        ),
        (
            &["切るわ。", "貼るわよ。", "できたわ。"],
            Some(clues::Guess::She),
        ),
        (&["切るわ。", "貼るわよ。", "できた。"], None),
        (&["切るわ。", "切るわ。", "切るわ。"], None),
        (&["俺は切るわ。", "俺が貼るわよ。", "できたわ。"], None),
        (&["俺は切る。", "俺が貼る。", "あたしも折る。"], None),
        (
            &[
                "俺は切る。",
                "俺が貼る。",
                "俺も折る。",
                "俺が運ぶ。",
                "あたしは戻る。",
            ],
            Some(clues::Guess::He),
        ),
        (&["切るぜ。", "貼るぞ。", "できたぞ。", "折ったわ。"], None),
    ];
    let dir = crate::runtime::tests::TestHome::new();
    let game = game(dir.path());
    for &(lines, expected) in cases {
        let rows: Vec<_> = lines.iter().map(|&text| (text, Some(NAME))).collect();
        let scanned = Scanned::new(&game, "ja", &story(&rows), &BTreeSet::new()).unwrap();
        assert_eq!(scanned.candidates[NAME].guess, expected, "{lines:?}");
    }
}

#[test]
fn self_and_ending_clues_need_one_percent_of_distinct_spoken_lines() {
    let dir = crate::runtime::tests::TestHome::new();
    let game = game(dir.path());
    let cases: &[(&[&str], usize, clues::Guess)] = &[
        (&["俺は紙を切る。", "俺が紙を貼る。"], 200, clues::Guess::He),
        (
            &["俺は紙を切る。", "僕が紙を貼る。", "ボクも運ぶ。"],
            200,
            clues::Guess::He,
        ),
        (
            &["紙を切るぜ。", "紙を貼るぞ。", "できたぞ。"],
            300,
            clues::Guess::He,
        ),
        (
            &["紙を切るわ。", "紙を貼るわよ。", "できたわ。"],
            300,
            clues::Guess::She,
        ),
        (
            &[
                "俺は紙を切る。",
                "俺が紙を貼る。",
                "俺も運ぶ。",
                "俺は折る。",
                "あたしは戻る。",
            ],
            500,
            clues::Guess::He,
        ),
    ];
    for &(clues, limit, guess) in cases {
        let scan = |distinct, copies| {
            let natural: Vec<_> = (0..distinct - clues.len())
                .map(|i| format!("紙が{i}枚ある。"))
                .collect();
            let mut rows: Vec<_> = clues.iter().map(|&text| (text, Some(NAME))).collect();
            rows.extend(natural.iter().map(|text| (text.as_str(), Some(NAME))));
            rows.extend(std::iter::repeat_n(
                (natural[0].as_str(), Some(NAME)),
                copies,
            ));
            Scanned::new_with_threads(&game, "ja", &story(&rows), &BTreeSet::new(), 4)
                .unwrap()
                .candidates[NAME]
                .guess
        };
        assert_eq!(scan(limit, 600), Some(guess), "{clues:?}");
        assert_eq!(scan(limit + 1, 0), None, "{clues:?}");
    }
}

#[test]
fn address_requires_an_immediate_feminine_suffix_on_someone_elses_line() {
    let dir = crate::runtime::tests::TestHome::new();
    let game = game(dir.path());
    let labels = BTreeSet::from([NAME.to_owned()]);
    for (first, speaker, expected) in [
        (
            "ルミオちゃん、どこ？",
            Some("ネミラ"),
            Some(clues::Guess::She),
        ),
        (
            "ルミオお姉さん、どこ？",
            Some("ネミラ"),
            Some(clues::Guess::She),
        ),
        ("ルミオ、ばあやはどこ？", Some("ネミラ"), None),
        ("ルミオくん、どこ？", Some("ネミラ"), None),
        ("ルミオ君、どこ？", Some("ネミラ"), None),
        ("ルミオ兄さん、どこ？", Some("ネミラ"), None),
        ("ルミオちゃん、どこ？", Some(NAME), None),
        ("ルミオ、彼女はどこ？", Some("ネミラ"), None),
    ] {
        let scenes = story(&[
            (first, speaker),
            ("ルミオ、また会おう。", Some("ネミラ")),
            ("ルミオ、紙はいる？", Some("ネミラ")),
        ]);
        let scanned = Scanned::new(&game, "Japanese", &scenes, &labels).unwrap();
        assert_eq!(
            scanned.candidates[NAME].guess, expected,
            "{first}: {speaker:?}"
        );
    }
    let scenes = story(&[
        ("ルミオちゃん、どこ？", Some("ネミラ")),
        ("ルミオ、また会おう。", Some("ネミラ")),
        ("俺が切る。", Some(NAME)),
        ("俺が貼る。", Some(NAME)),
        ("できた。", Some(NAME)),
    ]);
    let scanned = Scanned::new(&game, "Japanese", &scenes, &labels).unwrap();
    assert_eq!(scanned.candidates[NAME].guess, None);
}

#[test]
fn unattributed_lines_supply_address_clues_but_do_not_count_as_speech() {
    let dir = crate::runtime::tests::TestHome::new();
    let game = game(dir.path());
    let unaddressed = "ネミラ";
    let labels = BTreeSet::from([NAME.to_owned(), unaddressed.to_owned()]);
    let rows: Vec<_> = [
        ("ルミオちゃん、切手はある？", None),
        ("ルミオを探した。", None),
        ("ルミオが来た。", None),
        ("俺がネミラに手紙を送るぜ。", None),
        ("俺がネミラに切手を渡すぞ。", None),
        ("俺がネミラの返事を待つぜ。", None),
        ("封筒はここだぞ。", None),
    ]
    .into_iter()
    .cycle()
    .take(600)
    .collect();
    let scenes = story(&rows);
    for threads in [1, 4] {
        let scanned = Scanned::new_with_threads(&game, "ja", &scenes, &labels, threads).unwrap();
        assert_eq!(scanned.candidates[NAME].guess, Some(clues::Guess::She));
        assert_eq!(scanned.candidates[NAME].spoken, 0);
        assert_eq!(scanned.candidates[unaddressed].guess, None);
    }
}

#[test]
fn role_words_work_in_names_and_profiles_and_ignore_excluded_words() {
    let dir = crate::runtime::tests::TestHome::new();
    let game = game(dir.path());
    std::fs::create_dir(game.path.join("data")).unwrap();
    for (name, profile, expected) in [
        ("ルミオ王子", "", Some(clues::Guess::He)),
        ("ルミオ王女", "", Some(clues::Guess::She)),
        (NAME, "小さな国の王子です。", Some(clues::Guess::He)),
        (NAME, "旅する王女です。", Some(clues::Guess::She)),
        (NAME, "王女と王子に会いました。", None),
        ("ルミオ王子", "王女の物語を読む。", None),
        ("ルミオ弟子", "", None),
        ("ルミオ男爵", "", None),
    ] {
        std::fs::write(
            game.path.join("data/Actors.json"),
            json!([null, {"name": name, "profile": profile}]).to_string(),
        )
        .unwrap();
        let scenes = story(&[
            ("公僕が来る。", Some(name)),
            ("下僕が戻る。", Some(name)),
            ("またあたしたちは行く。", Some(name)),
            ("あたしいろだ。", Some(name)),
        ]);
        let scanned = Scanned::new(&game, "Japanese", &scenes, &BTreeSet::new()).unwrap();
        assert_eq!(
            scanned.candidates[name].guess, expected,
            "{name}: {profile}"
        );
    }
    // Inspect the individual forms so one exclusion cannot mask another.
    let rules = crate::runtime::gender_clues("ja").unwrap().unwrap();
    for text in [
        "公僕です。",
        "下僕です。",
        "またあたしは？",
        "あたしたくない。",
        "オレンジです。",
        "ボクサーです。",
    ] {
        assert_eq!(
            rules.lines.matches(text).iter().collect::<Vec<_>>(),
            [0],
            "{text}"
        );
    }
}

#[test]
fn precedence_and_listing_source() {
    let dir = crate::runtime::tests::TestHome::new();
    let game = game(dir.path());
    std::fs::create_dir(game.path.join("data")).unwrap();
    let rows = story(&[
        ("あたしは紙を切る。", Some(NAME)),
        ("あたしが紙を貼る。", Some(NAME)),
        ("できた。", Some(NAME)),
    ]);
    let cache = TranslationCache::at(game.path.join("cache.json"), "Japanese", "English").unwrap();
    for (profile, annotation, expected) in [
        ("", None, ("she", "guess")),
        (
            "",
            Some((Authority::Inferred, "unknown", 1.0)),
            ("she", "guess"),
        ),
        (
            "",
            Some((Authority::Inferred, "he", 0.74)),
            ("she", "guess"),
        ),
        (
            "",
            Some((Authority::Inferred, "they", 0.75)),
            ("they", "model"),
        ),
        (
            "he/him",
            Some((Authority::Inferred, "they", 1.0)),
            ("he", "game"),
        ),
        (
            "he/him",
            Some((Authority::User, "they", 1.0)),
            ("they", "user"),
        ),
        ("", Some((Authority::User, "unknown", 1.0)), ("unknown", "")),
    ] {
        std::fs::write(
            game.path.join("data/Actors.json"),
            json!([null, {"name": NAME, "profile": profile}]).to_string(),
        )
        .unwrap();
        let scanned = Scanned::new(&game, "ja", &rows, &BTreeSet::new()).unwrap();
        let pack = game.path.join("pack.json");
        let mut file = resources::read_resource_file(&pack).unwrap();
        if let Some((authority, value, confidence)) = annotation {
            character(&mut file, NAME).pronouns = Some(Pronouns {
                value: value.into(),
                authority,
                note: String::new(),
                confidence: Some(confidence),
                changed_at: None,
            });
        }
        let index = Index::from_scanned(scanned.into(), pack, file);
        let row = index.rows(&cache).pop().unwrap();
        assert_eq!((row.pronouns.as_str(), row.pronoun_source), expected);
        assert_eq!(index.pronoun_change(NAME), None);
    }
}

#[test]
fn parallel_scans_count_the_same_clues_only_for_supported_sources() {
    let dir = crate::runtime::tests::TestHome::new();
    let game = game(dir.path());
    let rows: Vec<_> = [
        ("俺は紙を切る。", Some(NAME)),
        ("俺が紙を貼る。", Some(NAME)),
        ("ルミオ、紙があるわ。", Some("ネミラ")),
    ]
    .into_iter()
    .cycle()
    .take(600)
    .collect();
    let scenes = story(&rows);
    let scan = |source, threads| {
        Scanned::new_with_threads(&game, source, &scenes, &BTreeSet::new(), threads).unwrap()
    };
    let single = scan("ja", 1);
    assert_eq!(single.candidates[NAME].guess, Some(clues::Guess::He));
    assert_eq!(single, scan("ja", 8));
    assert_eq!(scan("en", 8).candidates[NAME].guess, None);
}
