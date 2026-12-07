//! Unity language detection and live play session tests.

use super::*;

#[test]
fn a_menu_in_the_target_language_does_not_settle_the_games_language() {
    child("language_and_session::menu_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn menu_child() {
    use super::source::Source;
    let cfg = crate::config::load_config();
    let game = crate::config::app_dir().join("library/Game");
    let saved = || crate::flow::game_source_language(&cfg, None, &game).unwrap();
    let menus = [
        (
            "English",
            [
                "Start a new game with these settings",
                "Continue from where you left the game",
                "Change the options for sound and music",
                "Are you sure that you want to quit?",
                "There is no saved game in this slot",
                "Press any key to return to the menu",
            ],
            [
                "昨日の夜、森の中で不思議な光を見ました。",
                "あの扉の向こうには何があるのだろう。",
                "鍵がないと、この先へは進めません。",
                "村の人たちは誰も信じてくれなかった。",
            ],
            "Japanese",
        ),
        (
            "German",
            [
                "Ein neues Spiel mit diesen Einstellungen beginnen",
                "Das Spiel an der letzten Stelle fortsetzen",
                "Die Einstellungen für Ton und Musik ändern",
                "Möchtest du das Spiel wirklich beenden?",
                "In diesem Platz ist kein Spielstand vorhanden",
                "Drücke eine Taste, um ins Menü zurückzukehren",
            ],
            [
                "Anoche vi una luz extraña en medio del bosque.",
                "No sé qué hay detrás de esa puerta tan vieja.",
                "Sin la llave no podemos seguir por este camino.",
                "Nadie en el pueblo quiso creer lo que les dije.",
            ],
            "Spanish",
        ),
    ];
    self::game(&game);
    let detected = detect(&game).unwrap();
    for (target, menu, dialogue, language) in menus {
        let _ = fs::remove_file(crate::game_store::source_state_path(&game).unwrap());
        let mut seen: Vec<String> = menu.map(str::to_owned).into();
        let mut source = Source::new(&detected, None, target).unwrap();
        assert_eq!(source.read(&cfg, &game, &seen).unwrap(), None, "{target}");
        assert_eq!(saved(), None);
        assert!(!source.is_unclear());
        seen.extend(dialogue.map(str::to_owned));
        let found = source.read(&cfg, &game, &seen).unwrap();
        assert_eq!(found.as_deref(), Some(language));
        assert_eq!(saved().as_deref(), Some(language));
    }

    // An earlier automatic choice, even the target itself, is corrected.
    let seen: Vec<String> = menus[0].2.map(str::to_owned).into();
    for earlier in ["English", "Korean"] {
        crate::lang::selection::save_detected_source(&game, earlier).unwrap();
        let mut source = Source::new(&detected, None, "English").unwrap();
        let found = source.read(&cfg, &game, &seen).unwrap();
        assert_eq!(found.as_deref(), Some("Japanese"), "{earlier}");
    }
    // The player's is not.
    let mut source = Source::new(&detected, Some("Korean"), "English").unwrap();
    let found = source.read(&cfg, &game, &seen).unwrap();
    assert_eq!(found.as_deref(), Some("Korean"));
    assert_eq!(saved().as_deref(), Some("Japanese"));
}

#[test]
fn a_short_menu_tells_its_language_by_a_script_only_it_uses() {
    use crate::scriptcheck::{detect_source_locally, source_by_script};
    let lines = |lines: &[&str]| {
        lines
            .iter()
            .map(|&line| line.to_owned())
            .collect::<Vec<_>>()
    };
    let menu = lines(&["はじめる", "つづき", "設定", "終わる"]);
    assert_eq!(detect_source_locally(&menu), None);
    assert_eq!(source_by_script(&menu).as_deref(), Some("Japanese"));
    let korean = lines(&["새 게임", "이어하기", "종료"]);
    assert_eq!(source_by_script(&korean).as_deref(), Some("Korean"));
    // Shared scripts, a list of languages and a single line say nothing.
    for unclear in [
        &["开始", "设置", "退出"][..],
        &["Start", "Options", "Quit"],
        &["Начать", "Настройки", "Выход"],
        &[
            "Language",
            "にほんご",
            "한국어",
            "ไทย",
            "English",
            "Français",
        ],
        &["はじめる"],
    ] {
        assert_eq!(source_by_script(&lines(unclear)), None, "{unclear:?}");
    }
}

#[test]
fn the_running_game_gets_translations_from_the_selected_model() {
    child("language_and_session::session_child");
}

#[test]
fn dialogue_is_translated_after_a_menu_in_the_target_language() {
    child("language_and_session::menu_session_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn menu_session_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), None);
    let original = home.join("library/Game");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    let translator = || Translator {
        target: Some("English".into()),
        ..Translator::default()
    };
    let session = Session::listen(&detected, &home, translator()).unwrap();
    let menu = [
        "Start a new game with these settings",
        "Continue from where you left the game",
        "Change the options for sound and music",
        "Are you sure that you want to quit?",
        "There is no saved game in this slot",
        "Press any key to return to the menu",
    ];
    assert_eq!(ask(&session, &menu), []);
    let dialogue = [
        DOOR,
        "あの扉の向こうには何があるのだろう。",
        "昨日の夜、森の中で不思議な光を見ました。",
        "村の人たちは誰も信じてくれなかった。",
    ];
    let door = (0, "Please open the door.".to_owned());
    assert!(ask(&session, &dialogue).contains(&door));
    drop((session, model));
    // Text that needs no translation does not wake the model on a later start.
    let mut script = Script::default();
    script.respond(translate);
    let idle = script.start();
    settings(&idle.url(), None);
    let session = Session::listen(&detected, &home, translator()).unwrap();
    assert_eq!(ask(&session, &menu), []);
    drop(session);
    assert_eq!(idle.finish().len(), 0);
    // The next start knows the language, and its translations are ready.
    let session = Session::listen(&detected, &home, translator()).unwrap();
    assert_eq!(ask(&session, &[DOOR]), [door]);
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn session_child() {
    let model = model();
    let home = crate::config::app_dir();
    settings(&model.url(), Some("Japanese"));
    let original = home.join("library/Game");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    let translator = || Translator {
        target: Some("English".into()),
        ..Translator::default()
    };
    let keys = "<b>Keys</b>: <color=red>ZMCZ</color> held.".to_owned();
    let door = "Please open the door.".to_owned();

    let session = Session::listen(&detected, &home, translator()).unwrap();
    // The English label and the bare numbers need no translation.
    let answers = ask(&session, &[DOOR, KEY, ENGLISH, "ZMCZ", "3/10", "鍵 3/10"]);
    let count = (5, "Keys 3/10".to_owned());
    assert_eq!(answers, [(0, door.clone()), (1, keys.clone()), count]);
    drop(session);

    // The scan has them now, and Translate has nothing left to do for them.
    let cfg = crate::config::load_config();
    let scan = crate::engine::scan_cfg(&cfg, &detected).unwrap();
    let assets = detected.assets();
    let ex = crate::extract::extract(&detected, scan.as_ref(), assets.as_ref()).unwrap();
    assert!(ex.unique.contains(&DOOR.to_owned()), "{:?}", ex.unique);
    assert_eq!(lines::read(&detected.path).unwrap()[..2], [DOOR, KEY]);

    // Next time they come from the cache, with no model at all.
    drop(model);
    let session = Session::listen(&detected, &home, translator()).unwrap();
    assert_eq!(ask(&session, &[KEY, DOOR]), [(0, keys), (1, door)]);
}

#[test]
fn a_line_in_play_costs_one_request_and_does_not_wait_for_the_disk() {
    child("language_and_session::prompt_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn prompt_child() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    static REQUESTS: AtomicUsize = AtomicUsize::new(0);
    static BROKEN: AtomicBool = AtomicBool::new(false);
    static SAVING: std::sync::Mutex<Option<fs::File>> = std::sync::Mutex::new(None);
    let mut script = Script::default();
    script.respond(|request| {
        REQUESTS.fetch_add(1, SeqCst);
        if BROKEN.load(SeqCst) {
            return Reply::chat(r#"[""]"#);
        }
        if !request.user().contains("森") {
            return translate(request);
        }
        // The cache stays locked until the game has its answer.
        let cache = crate::config::cache_dir().join("japanese_english.json.lock");
        *SAVING.lock().unwrap() = Some(crate::config::lock_file(&cache).unwrap());
        Reply::chat(r#"["I saw a light in the forest."]"#)
    });
    let model = script.start();
    let home = crate::config::app_dir();
    settings(&model.url(), Some("Japanese"));
    let original = home.join("library/Game");
    game(&original);
    let detected = Game::detect(original.to_str().unwrap()).unwrap();
    let translator = Translator {
        target: Some("English".into()),
        ..Translator::default()
    };
    let session = Session::listen(&detected, &home, translator).unwrap();
    assert_eq!(ask(&session, &[DOOR]).len(), 1);
    let checked = REQUESTS.swap(0, SeqCst);
    assert!(checked > 1, "the model is checked first");

    let forest = ask(&session, &["昨日の夜、森の中で不思議な光を見ました。"]);
    SAVING.lock().unwrap().take();
    assert_eq!(forest, [(0, "I saw a light in the forest.".to_owned())]);
    assert_eq!(REQUESTS.load(SeqCst), 1);

    // A line that failed with the model is asked again once the model is well.
    BROKEN.store(true, SeqCst);
    let key = [KEY];
    assert_eq!(ask(&session, &key), []);
    BROKEN.store(false, SeqCst);
    assert_eq!(ask(&session, &key).len(), 1);
}

#[test]
fn lines_on_screen_do_not_wait_until_translate_has_finished() {
    child("language_and_session::guest_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn guest_child() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    #[derive(Default)]
    struct Gate {
        guest_waiting: bool,
        guest_answered: bool,
        allow_resume: bool,
    }

    static REQUESTS: AtomicUsize = AtomicUsize::new(0);
    let translate_batches = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new((Mutex::new(Gate::default()), Condvar::new()));

    let mut script = Script::default();
    let gate_server = Arc::clone(&gate);
    let batches_server = Arc::clone(&translate_batches);
    script.respond(move |request| {
        let body = request.body.to_string();
        if body.contains(DOOR) {
            REQUESTS.fetch_add(1, SeqCst);
            let reply = translate(request);
            let gate_reply = Arc::clone(&gate_server);
            return reply.wait(move || {
                let (lock, cv) = &*gate_reply;
                lock.lock().unwrap().guest_answered = true;
                cv.notify_all();
            });
        }
        if body.contains("川の向こうにある") {
            let n = batches_server.fetch_add(1, SeqCst) + 1;
            let reply = translate(request);
            if n >= 2 {
                let gate_reply = Arc::clone(&gate_server);
                return reply.wait(move || {
                    let (lock, cv) = &*gate_reply;
                    let mut state = lock.lock().unwrap();
                    let deadline = Instant::now() + Duration::from_secs(30);
                    while !state.guest_waiting && !state.allow_resume {
                        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                            panic!("timed out waiting for guest to enter");
                        };
                        let (guard, _) = cv.wait_timeout(state, left).unwrap();
                        state = guard;
                    }
                    while state.guest_answered && !state.allow_resume {
                        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                            panic!("timed out waiting for test to release Translate");
                        };
                        let (guard, _) = cv.wait_timeout(state, left).unwrap();
                        state = guard;
                    }
                    REQUESTS.fetch_add(1, SeqCst);
                });
            }
        }
        REQUESTS.fetch_add(1, SeqCst);
        translate(request)
    });
    let model = script.start();
    let home = crate::config::app_dir();
    settings(&model.url(), Some("Japanese"));
    let original = home.join("library/Long");
    game(&original);
    let scene: Vec<String> = (1..600)
        .map(|house| format!("川の向こうにある{house}番の家には、誰も住んでいません。"))
        .collect();
    fs::write(
        original.join("Game_Data/resources.assets"),
        text_assets(&[("scene.json", &json!(scene).to_string())]),
    )
    .unwrap();
    let detected = detect(&original).unwrap();
    let translator = Translator {
        target: Some("English".into()),
        ..Translator::default()
    };
    let session = Session::listen(&detected, &home, translator.clone()).unwrap();

    let mut ctl = crate::pipeline::Ctl::silent();
    ctl.guests = Some(translator.guests.clone());
    let done_line = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
    let done_cb = std::sync::Arc::clone(&done_line);
    let scene_check = scene.clone();
    ctl.answered = Some(std::sync::Arc::new(move |cache| {
        let mut slot = done_cb.lock().unwrap();
        if slot.is_none() {
            *slot = scene_check
                .iter()
                .find(|line| cache.get(line).is_some())
                .cloned();
        }
    }));
    let stop = ctl.cancel_trigger();
    let game = detected.clone();
    let guests = translator.guests.clone();
    let translate = std::thread::spawn(move || {
        let _turn = translator.guests.lock_turn();
        let mut cfg = crate::config::load_config();
        crate::flow::translate_drafts_with_session(
            &game,
            &mut cfg,
            None,
            false,
            &mut |_| {},
            &ctl,
            None,
        )
        .unwrap()
    });
    while done_line.lock().unwrap().is_none() && !translate.is_finished() {
        std::thread::sleep(Duration::from_millis(20));
    }
    // Release the held Translate batch as soon as the guest enters the queue,
    // so Translate must yield after its in-flight batch rather than finishing.
    let gate_wait = Arc::clone(&gate);
    let watcher = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !guests.waiting() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        let (lock, cv) = &*gate_wait;
        lock.lock().unwrap().guest_waiting = true;
        cv.notify_all();
    });
    // A line that isn't in the game's files, and one that Translate has done.
    // Translate has not hit its 10 s periodic checkpoint yet, so guest handoff
    // must flush the cache before the guest reads it.
    let done = done_line.lock().unwrap().clone();
    let answers = ask(&session, &[DOOR, done.as_deref().unwrap()]);
    watcher.join().unwrap();
    assert!(!translate.is_finished(), "Translate is still working");
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert_eq!(answers[0].1, "Please open the door.");
    let before = REQUESTS.load(SeqCst);
    {
        let (lock, cv) = &*gate;
        let mut state = lock.lock().unwrap();
        state.guest_waiting = true;
        state.allow_resume = true;
        cv.notify_all();
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while REQUESTS.load(SeqCst) <= before && !translate.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(REQUESTS.load(SeqCst) > before, "Translate went on");
    stop();
    translate.join().unwrap();
}

#[test]
fn translate_defers_a_handful_of_ambiguous_labels_to_play() {
    child("language_and_session::sparse_translate_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn sparse_translate_child() {
    let home = crate::config::app_dir();
    let ctl = crate::pipeline::Ctl::silent();
    for (folder, label, text, fallback) in [
        ("Empty", "scene.txt", "42", true),
        ("Sparse", "scene.txt", "Alpha\nBeta\nDelta\nGamma", true),
        (
            "Dialogue",
            "scene.txt",
            "Die Brücke führt zum blauen Haus hinter dem alten Wald.",
            false,
        ),
        (
            "Table",
            "dialogue.csv",
            "key,en,de\na,Open the door,Öffne die Tür",
            false,
        ),
    ] {
        let original = home.join("library").join(folder);
        game(&original);
        fs::write(
            original.join("Game_Data/resources.assets"),
            text_assets(&[(label, text)]),
        )
        .unwrap();
        let detected = detect(&original).unwrap();
        let mut cfg = Settings::default();
        let mut notice = false;
        let result = crate::flow::translate_and_inject(
            &detected,
            &mut cfg,
            None,
            false,
            false,
            &mut |text| notice |= text == crate::flow::TRANSLATE_DURING_PLAY,
            &ctl,
            || panic!("no translation can be written yet"),
        );
        assert_eq!(notice, fallback, "{folder}");
        if fallback {
            let (stats, injected) = result.unwrap();
            assert!(stats.translate_during_play && injected.is_none());
            assert_eq!(stats.unique, if folder == "Sparse" { 4 } else { 0 });
        } else {
            assert_eq!(result.err().unwrap().to_string(), crate::flow::PICK_SOURCE);
        }
    }
}

#[test]
fn a_short_menu_can_use_the_game_title_without_pinning_its_language() {
    child("language_and_session::short_menu_title_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn short_menu_title_child() {
    use super::source::Source;
    let home = crate::config::app_dir();
    let original = home.join("library/Menu");
    game(&original);
    let name = "ふしぎなものがたり";
    fs::write(
        original.join("Game_Data/app.info"),
        format!("Company\n{name}"),
    )
    .unwrap();
    let detected = detect(&original).unwrap();
    let cfg = Settings::default();
    let label = "はじめる";
    let untold = home.join("library/Untold");
    game(&untold);
    let other = detect(&untold).unwrap();
    let read = |source: &mut Source, text: &[&str]| {
        let lines = text.iter().map(|text| text.to_string()).collect::<Vec<_>>();
        source.read(&cfg, &original, &lines).unwrap()
    };
    for (target, menu) in [
        ("English", vec!["Start", "Continue"]),
        ("English", vec![name]),
        ("English", vec![label, "이어하기"]),
        ("English", vec![label, "Français"]),
        ("Japanese", vec![label]),
    ] {
        let mut source = Source::new(&detected, None, target).unwrap();
        assert_eq!(read(&mut source, &menu), None, "{target} {menu:?}");
    }
    // Its labels are enough for this session, when nothing else tells.
    let menu = ["New Game", "Options", "Gallery", "Quit Game"];
    let japanese = ["新規", "続ける", "アルバム", "設定", "CI-EN", "終了"];
    let notice = ["このゲームはまだ作っているところです。", "Press Key"];
    for (target, menu, found) in [
        ("French", &menu[..], Some("English")),
        ("French", &menu[..3], None),
        ("English", &menu[..], None),
        ("English", &japanese[..], Some("Japanese")),
        ("English", &notice[..], Some("Japanese")),
    ] {
        let mut source = Source::new(&other, None, target).unwrap();
        assert_eq!(read(&mut source, menu).as_deref(), found, "{target}");
    }
    let mut source = Source::new(&detected, None, "English").unwrap();
    assert_eq!(read(&mut source, &[label]).as_deref(), Some("Japanese"));
    assert_eq!(
        crate::flow::game_source_language(&cfg, None, &original).unwrap(),
        None
    );

    let mut cache = TranslationCache::for_game(&original, "Japanese", "English").unwrap();
    cache.put(label, "Start the game");
    cache.flush().unwrap();
    let session = Session::listen(
        &detected,
        &home,
        Translator {
            target: Some("English".into()),
            ..Translator::default()
        },
    )
    .unwrap();
    assert_eq!(ask(&session, &[label]), [(0, "Start the game".into())]);
    drop(session);
    assert_eq!(
        read(
            &mut source,
            &[
                label,
                "Anoche vi una luz extraña en medio del bosque.",
                "Sin la llave no podemos seguir por este camino.",
                "Nadie en el pueblo quiso creer lo que les dije.",
                "No sé qué hay detrás de esa puerta tan vieja.",
            ],
        )
        .as_deref(),
        Some("Spanish")
    );
    assert_eq!(
        crate::flow::game_source_language(&cfg, None, &original)
            .unwrap()
            .as_deref(),
        Some("Spanish")
    );
}

#[test]
fn a_short_first_menu_is_translated_once_the_files_tell_its_language() {
    child("language_and_session::menu_before_translate_child");
}

#[test]
#[ignore = "runs as a child with an isolated app home"]
fn menu_before_translate_child() {
    let home = crate::config::app_dir();
    let original = home.join("library/Menu");
    game(&original);
    // Chinese or Japanese.
    let label = "開始";
    let lines = [
        "扉を開けてください。",
        "ここで少し待ってください。",
        "一緒に村へ帰りましょう。",
        "あなたの出番です。",
    ];
    // It has both languages, and shows one.
    let english = [
        "Please open the door before the night begins.",
        "Wait here for a moment, I will come back soon.",
        "Let us go home to the village together.",
        "Now it is your turn to speak with them.",
    ];
    let [dialogue, english] = [lines, english].map(|lines| json!(lines).to_string());
    fs::write(
        original.join("Game_Data/resources.assets"),
        text_assets(&[("scene.json", &dialogue), ("scene-en.json", &english)]),
    )
    .unwrap();
    for (source, label) in [("Japanese", label), ("English", "Start")] {
        let mut cache = TranslationCache::for_game(&original, source, "French").unwrap();
        cache.put(label, "Commencer");
        cache.flush().unwrap();
        let session = Session::listen(
            &detect(&original).unwrap(),
            &home,
            Translator {
                target: Some("French".into()),
                ..Translator::default()
            },
        )
        .unwrap();
        assert_eq!(ask(&session, &[label]), [(0, "Commencer".into())]);
        drop(session);
        fs::remove_dir_all(home.join("state/unity-lines")).unwrap();
    }
}
