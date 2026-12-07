//! Plugin CSV, observed queue, runtime backstop, character pronouns, and glossary tests.

use super::*;

#[test]
fn translate_asks_for_observed_queue_before_other_pending_lines() {
    let mut script = standard_script();
    let queued = "鐘が鳴るまでここで待ってください。";
    script.expect("POST", CHAT, move |request| {
        assert_eq!(batch_inputs(request), [queued]);
        Reply::chat(&json!(["Please wait here until the bell rings."]).to_string())
    });
    script.expect("POST", CHAT, |request| {
        assert_eq!(batch_inputs(request), [SOURCE]);
        Reply::chat(&json!([TARGET]).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("Queued", &[SOURCE, queued]);
    use sha2::{Digest, Sha256};
    let game_key = format!(
        "{:x}",
        Sha256::digest(game.canonicalize().unwrap().as_os_str().as_encoded_bytes())
    );
    let pair = fixture
        .home
        .join("observe/coverage")
        .join(game_key)
        .join("japanese_english.json");
    fs::create_dir_all(&pair).unwrap();
    let queue = pair.join("queue.json");
    fs::write(
        &queue,
        json!({"v":1, "pending":[rpgt::rpgmaker::text_key(queued)]}).to_string(),
    )
    .unwrap();
    let (ok, out) = fixture.translate(&game);
    assert!(ok, "{out}");
    assert_eq!(
        fixture.working_text(&game),
        [TARGET, "Please wait here until the bell rings."]
    );
    let snapshot: Value = serde_json::from_slice(&fs::read(queue).unwrap()).unwrap();
    assert_eq!(snapshot["pending"], json!([]));
    server.finish();
}

#[test]
fn plugin_csv_translation_preserves_directives_and_reinjects_zero_bytes() {
    let first = "扉の向こうでお待ちしています。";
    let second = "灯りを持って進んでください。";
    let snippet = "もうすぐ夜が明けます。";
    let mut script = standard_script();
    script.expect("POST", CHAT, |request| {
        assert_eq!(batch_inputs(request), ["星守の案内人"]);
        Reply::chat(r#"["The Star Guide"]"#)
    });
    // Both CSV pages share one request; the first line keeps its speaker.
    script.expect("POST", CHAT, move |request| {
        assert_eq!(batch_inputs(request), [first, snippet, second]);
        assert!(request.body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("[speaker 0] \"The Star Guide\""));
        Reply::chat(
            &json!([
                "I'll wait beyond the door, traveler.",
                "The sun will rise soon.",
                "Take a lantern before you go."
            ])
            .to_string(),
        )
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("Lantern", &[]);
    fs::create_dir_all(game.join("js/plugins")).unwrap();
    fs::create_dir_all(game.join("data/unique")).unwrap();
    // Synthetic loader signature and a parameterized language column.
    fs::write(
        game.join("js/plugins/ExternMessage.js"),
        r#"const CsvImportor = {};
let ValueReferenceColumnIndex = 2;
function loadCSVFile(relative) { return require("fs").readFileSync("data/" + relative, "utf8"); }
module.exports = {loadCSVFile};
"#,
    )
    .unwrap();
    fs::write(
        game.join("js/plugins.js"),
        format!(
            "var $plugins = {};",
            json!([
                {"name":"ExternMessage","status":true,"parameters":{
                    "Csv File Path":"[\"unique/scene.csv\"]",
                    "Csv File Encode":"utf-8",
                    "Default Reference Column Index":"2",
                    "Line Max":"2"
                }}
            ])
        ),
    )
    .unwrap();
    let original = format!(
        concat!(
            "\u{feff}lantern,\"Unused first column, \"\"with quotes\"\"\",\"",
            ":name[星守の案内人,FaceAsset]\r\n:face[3]\r\n:voice[VoiceAsset,90]\r\n{}\r\n",
            ":word[WordKey]\r\n:page\r\n:event[12]\r\n:fadeout\r\n:fadein\r\n",
            ":name[\\P[1],FaceAsset]\r\n:script\r\n$gameMessage.add('{}');\r\n:end\r\n{}\r\n:script\r\n",
            "$gameVariables.setValue(7, '論理用の識別文字列');\r\n:end\",\r\n"
        ),
        first, snippet, second
    );
    let file = "data/unique/scene.csv";
    fs::write(game.join(file), &original).unwrap();
    fs::write(
        game.join("data/unique/unreferenced.csv"),
        "other,未検出の文章",
    )
    .unwrap();
    #[cfg(target_os = "linux")]
    {
        install_csv_boot_fixture(&fixture, &game);
        check_csv_boot(&fixture, &game, first);
    }
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("Working copy:"), "{out}");
    let copy = out
        .lines()
        .find_map(|line| line.strip_prefix("Working copy: "))
        .unwrap();
    let patched = Path::new(copy).join(file);
    let expected = original
        .replace("星守の案内人", "The Star Guide")
        .replace(first, "I'll wait beyond the door, traveler.")
        .replace(second, "Take a lantern before you go.")
        .replace(snippet, "The sun will rise soon.");
    assert_eq!(fs::read(&patched).unwrap(), expected.as_bytes());
    assert_eq!(fs::read(game.join(file)).unwrap(), original.as_bytes());
    let mut interner = boa_interner::Interner::default();
    boa_parser::Parser::new(boa_parser::Source::from_bytes(
        expected
            .split_once(":script\r\n")
            .unwrap()
            .1
            .split_once(":end")
            .unwrap()
            .0,
    ))
    .parse_script(&boa_ast::scope::Scope::new_global(), &mut interner)
    .unwrap();
    let reinjected = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .arg("inject")
        .arg(&game)
        .env("RPGMRT_HOME", &fixture.home)
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&reinjected.stdout);
    assert!(reinjected.status.success(), "{output}");
    assert!(
        output.contains("Applied 0 string(s) and 0 Script-command literal(s) across 0 file(s)"),
        "{output}"
    );
    assert_eq!(fs::read(&patched).unwrap(), expected.as_bytes());
    #[cfg(target_os = "linux")]
    check_csv_boot(&fixture, &game, "I'll wait beyond the door, traveler.");
    server.finish();
}

#[cfg(target_os = "linux")]
fn install_csv_boot_fixture(fixture: &Fixture, game: &Path) {
    use std::os::unix::fs::PermissionsExt as _;

    fs::write(game.join("Game.desktop"), "[Desktop Entry]").unwrap();
    fs::write(game.join("csv_boot.js"), include_str!("../../csv_boot.js")).unwrap();
    let bin = fixture.root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    for (path, script) in [
        (
            game.join("nw"),
            "#!/bin/sh\nnode csv_boot.js || exit $?\nexec sleep 20\n",
        ),
        (
            bin.join("gamescope"),
            "#!/bin/sh\ntest \"$1\" = --backend && test \"$2\" = headless || exit 81\nwhile test \"$1\" != --; do shift; done\nshift\nexec \"$@\"\n",
        ),
    ] {
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[cfg(target_os = "linux")]
fn check_csv_boot(fixture: &Fixture, game: &Path, line: &str) {
    let mut paths = vec![fixture.root.join("bin")];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let boot = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(["launch", "--check", "--seconds", "0"])
        .arg(game)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("RPGMRT_HOME", &fixture.home)
        .env("RPGMRT_FIXTURE_LINE", line)
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&boot.stdout);
    assert!(
        boot.status.success() && output.contains("without reporting an error"),
        "{output}\n{}",
        String::from_utf8_lossy(&boot.stderr)
    );
}

#[test]
fn usk_csv_requires_a_matching_screen_draw_and_uses_the_runtime_backstop() {
    use sha2::{Digest, Sha256};

    let visible = "ここで夜明けを待ちましょう。";
    let duplicate = "地図の印を覚えてください。";
    let unseen = "宝箱の中に鍵があります。";
    let answer = "Let's wait here until dawn.";
    let mut script = standard_script();
    script.expect("POST", CHAT, move |request| {
        assert_eq!(batch_inputs(request), [duplicate]);
        Reply::chat(&json!(["Remember the mark on the map."]).to_string())
    });
    script.expect("POST", CHAT, move |request| {
        assert_eq!(batch_inputs(request), [visible]);
        Reply::chat(&json!([answer]).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("Hints", &[]);
    fs::create_dir_all(game.join("js/plugins")).unwrap();
    fs::create_dir_all(game.join("data/nested")).unwrap();
    fs::write(
        game.join("js/plugins/UskCsvLoader.js"),
        "function parseUskCsv() {}\nfunction load(fileName) { const url = `data/${fileName}.csv`; fetch(url); }",
    )
    .unwrap();
    fs::write(
        game.join("js/plugins.js"),
        format!(
            "var $plugins = {};",
            json!([{"name":"UskCsvLoader","status":true,"parameters":{"csvFiles":"[\"nested/hints\"]"}}])
        ),
    )
    .unwrap();
    let original = format!(
        "daybreak,\"{visible}\"\r\nmap,\"{duplicate}\"\r\nmark,\"{duplicate}\"\r\nchest,{unseen}\r\n"
    );
    let relfile = "data/nested/hints.csv";
    fs::write(game.join(relfile), &original).unwrap();
    let scan = || {
        let result = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .arg("scan")
            .arg(&game)
            .env("RPGMRT_HOME", &fixture.home)
            .output()
            .unwrap();
        assert!(result.status.success());
        String::from_utf8(result.stderr).unwrap()
    };
    assert!(scan().contains("(UskCsvLoader): 0 text offered, 4 filtered"));

    let key = format!(
        "{:x}",
        Sha256::digest(game.canonicalize().unwrap().as_os_str().as_encoded_bytes())
    );
    let evidence = fixture
        .home
        .join("observe/coverage")
        .join(key)
        .join(rpgt::lang::cache_file_name("Japanese", "English"));
    fs::create_dir_all(&evidence).unwrap();
    let feed = format!(
        "{}\n",
        json!({"v":2,"drawn":[{"t":visible},{"t":duplicate}]})
    );
    fs::write(evidence.join("session-hints.jsonl"), &feed).unwrap();
    fs::write(
        evidence.join("session-hints.json"),
        json!({
            "v":1, "bytes":feed.len(),
            "measurement":{"distinct":2,"judged":2,"untranslated":2},
            "diagnostic":[rpgt::rpgmaker::text_key(visible), rpgt::rpgmaker::text_key(duplicate)]
        })
        .to_string(),
    )
    .unwrap();
    assert!(scan().contains("(UskCsvLoader): 1 text offered, 3 filtered"));

    let (ok, out) = fixture.translate(&game);
    assert!(ok, "{out}");
    let copy = out
        .lines()
        .find_map(|line| line.strip_prefix("Working copy: "))
        .unwrap();
    assert_eq!(
        fs::read(Path::new(copy).join(relfile)).unwrap(),
        original.as_bytes()
    );
    assert!(fs::read_to_string(Path::new(copy).join("js/plugins.js"))
        .unwrap()
        .contains(answer));
    let history = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(["activity", "--show", "last", "--type", "translation"])
        .env("RPGMRT_HOME", &fixture.home)
        .output()
        .unwrap();
    assert!(
        history.status.success(),
        "{}",
        String::from_utf8_lossy(&history.stderr)
    );
    let log = String::from_utf8(history.stdout).unwrap();
    assert!(log.contains(&format!("{visible} → {answer}")), "{log}");
    assert!(log.contains("On screen (runtime backstop)"), "{log}");
    server.finish();
}

#[test]
fn translate_observed_displays_without_writing_the_plugin_or_game_state() {
    use sha2::{Digest, Sha256};

    let term = "保存した冒険を再開する";
    let gallery = "( 発見した絵画 0 / 25 )";
    let actor = "アダ";
    let log = "Adaの灯台が見えた。";
    let prefix = "Adaの灯台が";
    let load_label = "灯台：10階";
    let caption = "海の向こうに小さな灯りが見えました。";
    let formatted = "祭壇の前で待ってください。";
    let hud = "風の港";
    let rows = [
        (gallery, "( Paintings discovered 0 / 25 )"),
        (log, "Ada could see the lighthouse."),
        (caption, "A small light appeared across the sea."),
        (load_label, "Lighthouse: floor 10"),
        (formatted, "Please wait by the altar."),
        (hud, "Old Windswept Harbor"),
    ];
    let mut script = standard_script();
    let remaining = std::sync::Arc::new(std::sync::Mutex::new(
        rows.into_iter()
            .collect::<std::collections::HashMap<_, _>>(),
    ));
    // Runtime lines fill requests together; each answer is checked alone.
    let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    {
        let remaining = remaining.clone();
        let asked = asked.clone();
        script.respond(move |request| {
            let inputs = batch_inputs(request);
            asked.fetch_add(inputs.len(), std::sync::atomic::Ordering::Relaxed);
            let answers: Vec<_> = inputs
                .iter()
                .map(|input| {
                    remaining
                        .lock()
                        .unwrap()
                        .remove(input.as_str())
                        .expect("unexpected or duplicate runtime line")
                })
                .collect();
            Reply::chat(&json!(answers).to_string())
        });
    }
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("ObservedDisplays", &[]);
    let plugins = game.join("js/plugins");
    fs::create_dir(&plugins).unwrap();
    let plugin_source = format!(
        r#"
        const term = {term:?};
        const picture = {caption:?};
        const area = {hud:?};
        Bitmap.prototype.paintTitle = function () {{ this.drawText(term, 0, 0, 300, 36); }};
        Bitmap.prototype.paintNotice = function () {{ this.drawText(picture, 0, 0, 300, 36); }};
        Bitmap.prototype.paintHud = function () {{ this.drawText(area, 0, 0, 300, 36); }};
    "#
    );
    fs::write(plugins.join("DrawLabels.js"), &plugin_source).unwrap();
    fs::write(
        game.join("js/plugins.js"),
        r#"var $plugins = [{"name":"DrawLabels","status":true,"parameters":{}}];"#,
    )
    .unwrap();
    fs::write(
        game.join("data/System.json"),
        json!({"terms":{"commands":[term]}}).to_string(),
    )
    .unwrap();
    fs::write(
        game.join("data/Actors.json"),
        json!([null, {"id":1,"name":actor}]).to_string(),
    )
    .unwrap();
    let cache_dir = fixture.home.join("cache");
    fs::create_dir(&cache_dir).unwrap();
    let pair = cache_dir.join("japanese_english.json");
    let key = rpgt::rpgmaker::text_key;
    fs::write(
        &pair,
        json!({key(term): "Resume adventure", key(actor): "Ada"}).to_string(),
    )
    .unwrap();

    let game_key = format!(
        "{:x}",
        Sha256::digest(game.canonicalize().unwrap().as_os_str().as_encoded_bytes())
    );
    let evidence = fixture
        .home
        .join("observe/coverage")
        .join(game_key)
        .join("japanese_english.json");
    fs::create_dir_all(&evidence).unwrap();
    let log_draw = |text| json!({"t":text,"w":"Window_Log","bitmap":1,"x":4,"y":10,"s":20});
    let feed = format!(
        "{}\n{}\n",
        json!({"v":2,"lines":[log_draw(prefix)]}),
        json!({
            "v": 2,
            "rendered_windows": true,
            "src": [{"t":"引き出しの鍵を探してください。","k":"script"}],
            "visible": [
                {"t":format!("\x1bC[2]{formatted}\x1bC[0]"),"window":"message window","cls":"Window_Message"}
            ],
            "lines": [
                {"t":term,"w":"Bitmap"},
                {"t":gallery,"w":"Window_Gallery"},
                log_draw(log),
                {"t":load_label,"w":"Window_SavefileList"},
                {"t":caption,"w":"Sprite_Picture"},
                {"t":hud,"w":"Bitmap"},
                {"t":"The wind is blowing outside.","w":"Bitmap"},
                {"t":"0 / 25","w":"Bitmap"},
                {"t":"北の橋を渡ってください。".repeat(80),"w":"Bitmap"},
                {"t":"\x1bI[1]扉の向こうへ進んでください。","w":"Bitmap"},
            ]
        })
    );
    fs::write(evidence.join("session-display.jsonl"), &feed).unwrap();
    fs::write(
        evidence.join("session-display.json"),
        json!({
            "v":1, "bytes":feed.len(),
            "measurement":{"distinct":10,"judged":7,"untranslated":6},
            "diagnostic":[key(gallery),key(log),key(caption),key(load_label),key(hud)]
        })
        .to_string(),
    )
    .unwrap();

    let (ok, out) = fixture.translate(&game);
    assert!(ok, "{out}");
    assert!(out.contains("backstop: 7 exact, 3 patterns"), "{out}");
    let copy = Path::new(
        out.lines()
            .find_map(|line| line.strip_prefix("Working copy: "))
            .unwrap(),
    );
    assert_eq!(
        fs::read(copy.join("js/plugins/DrawLabels.js")).unwrap(),
        plugin_source.as_bytes()
    );
    assert_eq!(
        fs::read(game.join("js/plugins/DrawLabels.js")).unwrap(),
        plugin_source.as_bytes()
    );
    assert_eq!(
        fs::read(copy.join("data/Map001.json")).unwrap(),
        fs::read(game.join("data/Map001.json")).unwrap()
    );
    let config = fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    let entries: Value = serde_json::from_str(
        config
            .split_once('=')
            .unwrap()
            .1
            .trim()
            .trim_end_matches(';'),
    )
    .unwrap();
    let table: Value = serde_json::from_str(
        entries.as_array().unwrap().last().unwrap()["parameters"]["backstop"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let cache: Value = serde_json::from_slice(&fs::read(&pair).unwrap()).unwrap();
    for (source, answer) in rows.into_iter().chain([(term, "Resume adventure")]) {
        assert!(table["exact"]
            .as_array()
            .unwrap()
            .contains(&json!([source, answer])));
        let saved = &cache[key(source)];
        assert_eq!(saved.as_str().or_else(|| saved["t"].as_str()), Some(answer));
    }
    assert_eq!(
        table["numeric"],
        json!([
            [
                ["( 発見した絵画 ", 0, " / ", 1, " )"],
                ["( Paintings discovered ", 0, " / ", 1, " )"]
            ],
            [["灯台：", 0, "階"], ["Lighthouse: floor ", 0, ""]]
        ])
    );
    assert_eq!(
        table["patterns"],
        json!([[
            ["", 0, "の灯台が見えた。"],
            ["", 0, " could see the lighthouse."]
        ]])
    );
    assert!(cache[key(prefix)].is_null());
    let queue: Value =
        serde_json::from_slice(&fs::read(evidence.join("queue.json")).unwrap()).unwrap();
    assert_eq!(queue["pending"], json!([]));
    let (ok, out) = fixture.translate(&game);
    assert!(ok && out.contains("0 pending"), "{out}");
    server.finish();
    assert!(remaining.lock().unwrap().is_empty());
    assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), rows.len());
}

#[test]
fn character_pronouns_respect_scenes_review_and_the_resume_cache() {
    use rpgt::rpgmaker::text_key;
    const NAME: &str = "ヴェラ";
    const OTHER: &str = "Bryn";
    const FIRST: &str = "荷物を持っていきます。\\V[1]";
    const LOCKED: &str = "明日の朝に出ます。";
    const MANUAL: &str = "行き先を確認します。";
    const MENTION: &str = "ヴェラに聞いてください。";
    const PROFILE: &str = "Pronouns: she/her";
    const FRESH: &str = "I'll carry the luggage. \\V[1]";
    const UPDATED: &str = "They'll carry the luggage. \\V[1]";

    let mut script = standard_script();
    // The two small scenes share one request; each line keeps its speaker.
    script.expect("POST", CHAT, |req| {
        assert_eq!(
            batch_inputs(req),
            [
                FIRST.replace(r"\V[1]", "§1§"),
                LOCKED.into(),
                MANUAL.into(),
                MENTION.into()
            ]
        );
        let system = req.body["messages"][0]["content"].as_str().unwrap();
        assert!(
            system.contains("Vela (she)")
                && system.contains("[speaker 0-2] \"Vela\"")
                && system.contains("[speaker 3] \"Bryn\""),
            "{system}"
        );
        Reply::chat(
            &json!([
                "Vela: I'll carry the luggage. §1§",
                "Leave in the morning.",
                "Check the destination.",
                "Please ask her."
            ])
            .to_string(),
        )
    });
    script.expect("POST", CHAT, |req| {
        assert!(req.user().contains(&FIRST.replace(r"\V[1]", "§1§")));
        Reply::chat("I'll carry the luggage. §1§")
    });
    preflight_echo(&mut script);
    script.expect("POST", CHAT, |req| {
        let inputs = batch_inputs(req);
        assert_eq!(inputs, [FIRST.replace(r"\V[1]", "§1§"), MENTION.into()]);
        assert!(req.body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("Vela (they)"));
        Reply::chat(r#"["They'll carry the luggage. §1§", "Please ask them."]"#)
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("SpeakerScenes", &[]);
    let actors = game.join("data/Actors.json");
    let map = game.join("data/Map001.json");
    fs::write(
        &actors,
        json!([null,{"name":NAME,"faceName":"VelaFace","faceIndex":0,"profile":PROFILE}])
            .to_string(),
    )
    .unwrap();
    let original = json!({"events":[null,
        {"pages":[{"list":[
            {"code":101,"indent":0,"parameters":["VelaFace",0,0,0,""]},
            {"code":401,"indent":0,"parameters":[FIRST]},
            {"code":401,"indent":0,"parameters":[LOCKED]},
            {"code":401,"indent":0,"parameters":[MANUAL]}
        ]}]},
        {"pages":[{"list":[
            {"code":101,"indent":0,"parameters":["",0,0,0,OTHER]},
            {"code":401,"indent":0,"parameters":[MENTION]}
        ]}]}
    ]});
    fs::write(&map, original.to_string()).unwrap();
    let cache = fixture.home.join("cache");
    fs::create_dir(&cache).unwrap();
    fs::write(
        cache.join("japanese_english.json"),
        json!({
            "$version":2,
            text_key(NAME):"Vela",
            text_key(OTHER):{"t":OTHER,"meta":{"reviewed":true}},
            text_key(PROFILE):{"t":PROFILE,"meta":{"reviewed":true}},
        })
        .to_string(),
    )
    .unwrap();
    let cli = |args: &[&str], tail: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .args(args)
            .arg(&game)
            .args(tail)
            .env("RPGMRT_HOME", &fixture.home)
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        String::from_utf8(result.stdout).unwrap()
    };

    let (ok, output) = fixture.translate(&game);
    assert!(ok && output.contains("failed: 0"), "{output}");
    let working_map = fixture
        .home
        .join("games/SpeakerScenes.english/data/Map001.json");
    let text = |event: usize, command: usize| {
        let map: Value = serde_json::from_slice(&fs::read(&working_map).unwrap()).unwrap();
        map["events"][event]["pages"][0]["list"][command]["parameters"][0]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(text(1, 1), FRESH);
    assert!(cli(&["characters"], &["--list"]).contains("\"pronouns\":\"she\""));
    cli(
        &["edit"],
        &[
            "--set",
            &text_key(LOCKED),
            "I'm leaving tomorrow.",
            "--reviewed",
        ],
    );
    cli(
        &["edit"],
        &["--set", &text_key(MANUAL), "I’ll check the route."],
    );
    cli(&["characters"], &["--set", "Vela", "they"]);
    let (ok, output) = fixture.translate(&game);
    assert!(ok && output.contains("failed: 0"), "{output}");
    assert_eq!(text(1, 1), UPDATED);
    assert_eq!(text(1, 2), "I'm leaving tomorrow.");
    assert_eq!(text(1, 3), "I’ll check the route.");
    assert_eq!(text(2, 1), "Please ask them.");
    let (ok, output) = fixture.translate(&game);
    assert!(ok && output.contains("0 pending"), "{output}");
    assert_eq!(fs::read_to_string(map).unwrap(), original.to_string());
    server.finish();
}

#[test]
fn explicit_glossary_and_character_names_can_remain_inside_quotes() {
    use rpgt::rpgmaker::text_key;
    use sha2::{Digest, Sha256};
    let source = "灯子と星彦は古い地図を見つけた。";
    let answer = "The keepers 『灯子』 and 『星彦』 found an old map.";
    let mut script = standard_script();
    script.expect("POST", CHAT, move |request| {
        assert_eq!(batch_inputs(request), [source]);
        Reply::chat(&json!([answer]).to_string())
    });
    let server = script.start();
    let fixture = Fixture::new(&server, "Japanese", false);
    let game = fixture.game("GlossaryKeeps", &[source]);
    let game_key = format!(
        "{:x}",
        Sha256::digest(game.canonicalize().unwrap().as_os_str().as_encoded_bytes())
    );
    let state = fixture.home.join("state");
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join(format!("pack-{game_key}-japanese_english.json")),
        json!({
            "version":1,"resources":{
                "glossary":{text_key("灯子"):"灯子"},
                "character_sheet":{text_key("星彦"):{"target_name":"星彦"}}
            }
        })
        .to_string(),
    )
    .unwrap();

    let (ok, out) = fixture.translate(&game);
    assert!(
        ok && out.contains("Translated: 1") && out.contains("partial: 0"),
        "{out}"
    );
    let map: Value = serde_json::from_slice(
        &fs::read(
            fixture
                .home
                .join("games/GlossaryKeeps.english/data/Map001.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        map["events"][1]["pages"][0]["list"][0]["parameters"][0],
        answer
    );
    server.finish();
}

/// Translates in rough play order without changing a single request: the
/// same game with a usable start map and with no start map (today's order)
/// sends a byte-identical set of request bodies, only in another sequence.
#[test]
fn play_order_changes_only_the_sequence_of_requests() {
    // Start on map 3; 3 -> 5 and 2; 5 -> 3 (a cycle) and a variable transfer
    // to 4; map 1 and map 4 are unreached.
    const LINES: [(&str, &str); 7] = [
        ("ミラ", "Mira"),
        ("古い地図を見つけた。", "I found an old map."),
        ("北の森へ行こう。", "Let's go to the northern forest."),
        ("鐘が三回鳴った。", "The bell rang three times."),
        ("ここは静かな村です。", "This is a quiet village."),
        ("井戸の水は冷たい。", "The well water is cold."),
        ("宿屋は満室です。", "The inn is full."),
    ];
    fn transfer(id: u64, mode: u64) -> Value {
        json!({"code": 201, "parameters": [mode, id, 1, 1, 2, 0]})
    }
    fn say(text: &str, mut commands: Vec<Value>) -> Value {
        commands.insert(0, json!({"code": 101, "parameters": ["", 0, 0, 2]}));
        commands.insert(1, json!({"code": 401, "parameters": [text]}));
        json!({"events": [null, {"pages": [{"list": commands}]}]})
    }
    let run = |start: Option<u64>| {
        let mut script = standard_script();
        for _ in 0..LINES.len() {
            script.expect("POST", CHAT, |request| {
                let answers: Vec<_> = batch_inputs(request)
                    .iter()
                    .map(|input| LINES.iter().find(|(ja, _)| ja == input).unwrap().1)
                    .collect();
                Reply::chat(&json!(answers).to_string())
            });
        }
        let server = script.start();
        let fixture = Fixture::new(&server, "Japanese", false);
        // One request at a time, so arrival order is dispatch order.
        let config = fixture.home.join("config.json");
        let mut cfg: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        cfg["parallel_requests"] = json!(1);
        // One line per request: this test compares the order alone. Filling
        // requests from neighbours in that order is covered by unit tests.
        cfg["batch_strings"] = json!(1);
        fs::write(&config, cfg.to_string()).unwrap();
        let game = fixture.game("PlayOrder", &[]);
        let data = game.join("data");
        let write = |file: &str, value: Value| fs::write(data.join(file), value.to_string());
        write("Actors.json", json!([null, {"name": LINES[0].0}])).unwrap();
        write(
            "CommonEvents.json",
            json!([null, {"list": [{"code": 401, "parameters": [LINES[1].0]}]}]),
        )
        .unwrap();
        write("Map001.json", say(LINES[2].0, vec![])).unwrap();
        write("Map002.json", say(LINES[3].0, vec![transfer(9, 0)])).unwrap();
        let map3 = vec![transfer(5, 0), transfer(2, 0)];
        write("Map003.json", say(LINES[4].0, map3)).unwrap();
        write("Map004.json", say(LINES[5].0, vec![])).unwrap();
        let map5 = vec![transfer(3, 0), transfer(4, 1)];
        write("Map005.json", say(LINES[6].0, map5)).unwrap();
        let system = match start {
            Some(id) => json!({"startMapId": id}),
            None => json!({}),
        };
        write("System.json", system).unwrap();
        let (ok, out) = fixture.translate(&game);
        assert!(ok, "{out}");
        server
            .finish()
            .into_iter()
            .filter(|request| request.path == CHAT)
            .skip(4) // probes and preflight
            .map(|request| (batch_inputs(&request), request.raw))
            .collect::<Vec<_>>()
    };
    let played = run(Some(3));
    let today = run(None);
    let firsts = |run: &[(Vec<String>, Vec<u8>)]| -> Vec<String> {
        run.iter().map(|(inputs, _)| inputs[0].clone()).collect()
    };
    let ja = |indices: &[usize]| -> Vec<String> {
        indices.iter().map(|i| LINES[*i].0.to_owned()).collect()
    };
    // Names first, then common events, then maps 3, 5, 2, then 1 and 4.
    assert_eq!(firsts(&played), ja(&[0, 1, 4, 6, 3, 2, 5]));
    assert_eq!(firsts(&today), ja(&[0, 1, 2, 3, 4, 5, 6]));
    let bodies = |run: Vec<(Vec<String>, Vec<u8>)>| {
        let mut bodies: Vec<_> = run.into_iter().map(|(_, raw)| raw).collect();
        bodies.sort();
        bodies
    };
    assert_eq!(bodies(played), bodies(today));
}
