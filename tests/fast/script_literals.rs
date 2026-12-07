//! End-to-end Script-command literals. A synthetic game whose authors typed
//! text into JavaScript (event command 355) — the shape the *Sample Title C*
//! screenshot showed — is injected as a real process with `RPGMRT_HOME` pointed
//! at a temp directory. A display sink's literal is rewritten in place, the code
//! around it stays byte-identical, a string the scripts read as a key survives
//! in both copies, and a second run changes nothing.

use rpgt_test_support::pin;
use std::fs;
use std::path::Path;
use std::process::Command;

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn sha256_hex(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The battle-log line the game shows from inside a Script command, and a state
/// token the game compares — the pair that has to be treated differently.
const LOG_LINE: &str = "テストメッセージが来ました…！";
const TOKEN: &str = "テストトークンA";
const LOG_TR: &str = "A sample enemy attacked…!";

fn synthetic_game(root: &Path) {
    write(
        &root.join("package.json"),
        "{\n    \"name\": \"Example\",\n    \"title\": \"例」題\"\n}\n",
    );
    write(
        &root.join("index.html"),
        "<html><head><title>テスト</title></head></html>",
    );
    write(&root.join("js/rmmz_core.js"), "// core\n");
    write(&root.join("js/rmmz_objects.js"), "// objects\n");
    write(
        &root.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    // One Script command holding a push('addText', …) — a stock display sink —
    // continued by a line that stores a state token in a variable, then a Show
    // Text line carrying that same token.
    let events = serde_json::json!([{
        "id": 1, "name": "battle", "trigger": 1, "list": [
            {"code": 355, "indent": 0, "parameters": [
                format!("BattleManager._logWindow.push('addText', '{LOG_LINE}');")
            ]},
            {"code": 655, "indent": 0, "parameters": [
                format!("$gameVariables.setValue(938, '{TOKEN}');")
            ]},
            {"code": 401, "indent": 0, "parameters": [TOKEN]},
            {"code": 0, "indent": 0, "parameters": []}
        ]
    }]);
    write(
        &root.join("data/CommonEvents.json"),
        &serde_json::to_string(&events).unwrap(),
    );
    // An item named exactly like the token: the scripts look it up by that name,
    // so neither the item nor the token may be translated.
    let items = serde_json::json!([
        null,
        {"id": 1, "name": TOKEN, "description": "効くとテストトークンAが変化する"}
    ]);
    write(
        &root.join("data/Items.json"),
        &serde_json::to_string(&items).unwrap(),
    );
}

fn rpgt(home: &Path, args: &[&str]) -> String {
    pin::copy_mode(home);
    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(args)
        .env("RPGMRT_HOME", home)
        .output()
        .expect("run rpgt");
    let mut text = String::from_utf8_lossy(&out.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    text
}

/// A game plus an isolated home whose cache knows the battle-log line *and* the
/// token — the token being the answer that must never be written anywhere.
fn setup(tmp: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let game = tmp.join("ScriptGame");
    let home = tmp.join("home");
    synthetic_game(&game);
    write(
        &home.join("config.json"),
        "{\"source_language\": \"Japanese\", \"target_language\": \"English\"}",
    );
    let cache = format!(
        "{{\"{}\": \"{}\", \"{}\": \"{}\"}}",
        sha256_hex(LOG_LINE),
        LOG_TR.escape_debug(),
        sha256_hex(TOKEN),
        "[Token A]".escape_debug()
    );
    write(&home.join("cache/japanese_english.json"), &cache);
    (game, home)
}

#[test]
fn a_display_sink_literal_is_rewritten_and_its_code_survives() {
    let tmp = std::env::temp_dir().join(format!("rpgt-lits-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let (game, home) = setup(&tmp);

    let report = rpgt(
        &home,
        &["literals", game.to_str().unwrap(), "--examples", "2"],
    );
    assert!(report.contains("1 a proven display sink takes"), "{report}");
    assert!(report.contains("battlemanager._logwindow.push"), "{report}");
    assert!(report.contains("setvalue"), "{report}");

    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Script-command literal"), "{out}");
    let wd = home.join("games/ScriptGame.english");

    let text = fs::read_to_string(wd.join("data/CommonEvents.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let list = &v[0]["list"];

    // The literal became its translation; every byte of JavaScript around it —
    // the quotes, the method name, the trailing semicolon — is untouched.
    assert_eq!(
        list[0]["parameters"][0],
        format!("BattleManager._logWindow.push('addText', '{LOG_TR}');"),
        "{list}"
    );
    // The refused literal is byte-identical to the original: a token the game
    // compares is never written, however much it reads like a sentence.
    assert_eq!(
        list[1]["parameters"][0],
        format!("$gameVariables.setValue(938, '{TOKEN}');")
    );
    // …and neither is the Show Text line holding that token, nor the item the
    // scripts look up by name — even though the cache had an answer for both.
    assert_eq!(list[2]["parameters"][0], TOKEN);
    let items: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(wd.join("data/Items.json")).unwrap()).unwrap();
    assert_eq!(items[1]["name"], TOKEN);

    // The rewritten command still parses as the JavaScript the engine will eval.
    use boa_ast::scope::Scope;
    use boa_interner::Interner;
    use boa_parser::{Parser, Source};
    let mut interner = Interner::new();
    let code = list[0]["parameters"][0].as_str().unwrap();
    if let Err(e) =
        Parser::new(Source::from_bytes(code)).parse_script(&Scope::default(), &mut interner)
    {
        panic!("rewritten Script command no longer parses: {e:?}");
    }

    // A second inject finds its own output and changes no byte.
    let before = fs::read(wd.join("data/CommonEvents.json")).unwrap();
    rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert_eq!(before, fs::read(wd.join("data/CommonEvents.json")).unwrap());

    // The original game is untouched.
    let orig = fs::read_to_string(game.join("data/CommonEvents.json")).unwrap();
    assert!(orig.contains(LOG_LINE), "{orig}");
    assert!(!orig.contains("sample enemy"), "{orig}");

    fs::remove_dir_all(&tmp).unwrap();
}

/// Switching the feature off returns the tool to exactly what it did before
/// literals existed: the literal stays, and it refuses the identical data string.
#[test]
fn literals_can_be_switched_off_by_config() {
    let tmp = std::env::temp_dir().join(format!("rpgt-litoff-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let (game, home) = setup(&tmp);
    write(
        &home.join("config.json"),
        "{\"source_language\": \"Japanese\", \"target_language\": \"English\", \"translate_script_literals\": \"off\"}",
    );

    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Applied"), "{out}");
    let wd = home.join("games/ScriptGame.english");
    let text = fs::read_to_string(wd.join("data/CommonEvents.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let code = v[0]["list"][0]["parameters"][0].as_str().unwrap();
    assert!(
        code.contains(LOG_LINE),
        "off leaves the literal alone: {code}"
    );
    assert!(!code.contains("sample enemy"), "{code}");
    fs::remove_dir_all(&tmp).unwrap();
}

// ---- plugin-command popups: the Sample Title C battle-text shape --------------------

/// The floating battle-popup text the Sample Title C screenshot showed: the string
/// is one element of a plugin command's argument array, next to elements the
/// plugin reads as ids, coordinates and flags — and beside calls to commands
/// the stock table has never heard of.
const POPUP: &str = "+テスト状態A";
const POPUP_TR: &str = "+SampleA";
const POPUP_B: &str = "+テスト状態B";
const POPUP_B_TR: &str = "+SampleB";
const STATUS_ID: &str = "パラメータA";
const UNKNOWN_ARG: &str = "テキスト";
/// A label stored into a display variable (`\v[877]`'s value) — the shape
/// `PSM_SHOW_POPUP[..., "\v[877]", ...]` draws at run time.
const VAR_LABEL: &str = "　テスト値";
const VAR_LABEL_TR: &str = "Sample label!";

/// The three script lines: two proven popups (the second carrying a Japanese
/// status id in args[1]) and one call to an unknown command.
const PSM_A: &str = "this.pluginCommand(\"PSM_SHOW_POPUP\", [\"1\", \"0\", \"700\", \"350\", \"90\", \"+テスト状態A\", \"-c\"]);";
const PSM_B: &str = "this.pluginCommand(\"PSM_SHOW_POPUP\", [\"1\", \"パラメータA\", \"700\", \"350\", \"90\", \"+テスト状態B\", \"-c\"]);";
const UNKNOWN: &str = "this.pluginCommand(\"UNKNOWN_POPUP\", [\"1\", \"テキスト\"]);";

fn popup_setup(tmp: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let game = tmp.join("PopupGame");
    let home = tmp.join("home");
    write(
        &game.join("package.json"),
        "{\n    \"name\": \"Example\",\n    \"title\": \"例」題\"\n}\n",
    );
    write(
        &game.join("index.html"),
        "<html><head><title>テスト</title></head></html>",
    );
    write(&game.join("js/rmmz_core.js"), "// core\n");
    write(&game.join("js/rmmz_objects.js"), "// objects\n");
    write(
        &game.join("Game.exe"),
        include_str!("../fixtures/windows_program.bin"),
    );
    let events = serde_json::json!([
        {
            "id": 1, "name": "popup", "trigger": 1, "list": [
                {"code": 355, "indent": 0, "parameters": [PSM_A]},
                {"code": 355, "indent": 0, "parameters": [PSM_B]},
                {"code": 355, "indent": 0, "parameters": [UNKNOWN]},
                {"code": 0, "indent": 0, "parameters": []}
            ]
        },
        {
            "id": 2, "name": "labels", "trigger": 1, "list": [
                {"code": 122, "indent": 0, "parameters": [877, 877, 0, 4, "\"　テスト値\""]},
                {"code": 122, "indent": 0, "parameters": [878, 878, 0, 4, "\"　テスト値\""]},
                {"code": 122, "indent": 0, "parameters": [877, 877, 0, 4, "\"　毒\" + n"]},
                {"code": 0, "indent": 0, "parameters": []}
            ]
        }
    ]);
    write(
        &game.join("data/CommonEvents.json"),
        &serde_json::to_string(&events).unwrap(),
    );
    // The game's own evidence: 877's stores are popup labels the player has
    // been seen reading; 878 was never proven, and stays refused.
    write(
        &game.join("rpgmrt-text-policy.json"),
        "{\"display_variables\": [877]}",
    );
    write(
        &home.join("config.json"),
        "{\"source_language\": \"Japanese\", \"target_language\": \"English\"}",
    );
    // The cache holds an answer for every literal in the game — including the
    // status id and the unknown command's text, which is exactly why refusal
    // must come from the table, not from a missing translation.
    let cache = format!(
        "{{\"{}\": \"{}\", \"{}\": \"{}\", \"{}\": \"{}\", \"{}\": \"{}\", \"{}\": \"{}\"}}",
        sha256_hex(POPUP),
        POPUP_TR.escape_debug(),
        sha256_hex(POPUP_B),
        POPUP_B_TR.escape_debug(),
        sha256_hex(STATUS_ID),
        "[STATUS ID]".escape_debug(),
        sha256_hex(UNKNOWN_ARG),
        "[TEXT]".escape_debug(),
        sha256_hex(VAR_LABEL),
        VAR_LABEL_TR.escape_debug()
    );
    write(&home.join("cache/japanese_english.json"), &cache);
    (game, home)
}

#[test]
fn a_plugin_command_popup_is_translated_and_its_dispatch_is_not() {
    let tmp = std::env::temp_dir().join(format!("rpgt-litpc-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let (game, home) = popup_setup(&tmp);

    let report = rpgt(
        &home,
        &["literals", game.to_str().unwrap(), "--examples", "1"],
    );
    assert!(report.contains("3 a proven display sink takes"), "{report}");
    assert!(
        report.contains("this.plugincommand psm_show_popup arg[5]"),
        "{report}"
    );
    assert!(
        report.contains("this.plugincommand unknown_popup arg[1]"),
        "{report}"
    );
    assert!(report.contains("variable:877"), "{report}");

    let out = rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert!(out.contains("Script-command literal"), "{out}");
    let wd = home.join("games/PopupGame.english");
    let text = fs::read_to_string(wd.join("data/CommonEvents.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    let list = &v[0]["list"];

    // The popup text became its translation; the array around it — name,
    // popupId, coordinates, wait, option flag — is byte-identical.
    assert_eq!(
        list[0]["parameters"][0],
        "this.pluginCommand(\"PSM_SHOW_POPUP\", [\"1\", \"0\", \"700\", \"350\", \"90\", \"+SampleA\", \"-c\"]);",
        "{list}"
    );
    // args[1] indexes the plugin's status table: a Japanese id is still an
    // id, however much the cache wanted to help it.
    assert_eq!(
        list[1]["parameters"][0],
        format!("this.pluginCommand(\"PSM_SHOW_POPUP\", [\"1\", \"{STATUS_ID}\", \"700\", \"350\", \"90\", \"+SampleB\", \"-c\"]);"),
        "{list}"
    );
    // An unknown command is untouched, element and all.
    assert_eq!(list[2]["parameters"][0], UNKNOWN);
    assert!(
        !text.contains("[STATUS ID]") && !text.contains("[TEXT]"),
        "{text}"
    );

    // A display variable's Script operand — the whole operand is one string
    // literal, so its inside is rewritten and the quotes survive: the operand
    // still eval()s to a string. An unlisted variable and an expression
    // operand are not.
    let labels = &v[1]["list"];
    assert_eq!(
        labels[0]["parameters"][4],
        format!("\"{VAR_LABEL_TR}\""),
        "{labels}"
    );
    assert_eq!(
        labels[1]["parameters"][4],
        format!("\"{VAR_LABEL}\""),
        "{labels}"
    );
    assert_eq!(labels[2]["parameters"][4], "\"　毒\" + n", "{labels}");

    // Every rewritten command still parses as the JavaScript the engine evals.
    use boa_ast::scope::Scope;
    use boa_interner::Interner;
    use boa_parser::{Parser, Source};
    for i in 0..3 {
        let code = list[i]["parameters"][0].as_str().unwrap();
        let mut interner = Interner::new();
        if let Err(e) =
            Parser::new(Source::from_bytes(code)).parse_script(&Scope::default(), &mut interner)
        {
            panic!("rewritten Script command no longer parses: {e:?}");
        }
    }
    {
        let operand = labels[0]["parameters"][4].as_str().unwrap();
        let mut interner = Interner::new();
        if let Err(e) =
            Parser::new(Source::from_bytes(operand)).parse_script(&Scope::default(), &mut interner)
        {
            panic!("rewritten Control-Variables operand no longer parses: {e:?}");
        }
    }

    // A second inject changes no byte, and the original game is untouched.
    let before = fs::read(wd.join("data/CommonEvents.json")).unwrap();
    rpgt(&home, &["inject", game.to_str().unwrap()]);
    assert_eq!(before, fs::read(wd.join("data/CommonEvents.json")).unwrap());
    let orig = fs::read_to_string(game.join("data/CommonEvents.json")).unwrap();
    assert!(orig.contains(POPUP) && !orig.contains(POPUP_TR), "{orig}");

    fs::remove_dir_all(&tmp).unwrap();
}

#[test]
fn plugin_files_are_opt_in_and_every_rewrite_is_verified_as_one_document() {
    use boa_ast::scope::Scope;
    use boa_interner::Interner;
    use boa_parser::{Parser, Source};

    let temp = std::env::temp_dir().join(format!("rpgt-source-lits-{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp);
    let (game, home) = setup(&temp);
    let config = |opt_in| {
        serde_json::json!({
            "source_language": "Japanese",
            "target_language": "English",
            "translate_plugin_sources": opt_in,
            "text_fit_enabled": false,
        })
    };
    let file = "js/plugins/Fixture.js";
    let original = "\u{feff}// keep CRLF\r\n        $gameMessage.add('こんにちは。');\r\n        new PIXI.Text('ご覧ください。', '内部スタイル');\r\n        $gameVariables.setValue(8, '内部の鍵');\r\n";
    write(&game.join(file), original);
    let cache = |invalid| {
        serde_json::json!({
            sha256_hex("こんにちは。"): "It’s the guide’s greeting.",
            sha256_hex("ご覧ください。"): if invalid { " " } else { "Please look here." },
            sha256_hex("内部スタイル"): "Internal style",
            sha256_hex("内部の鍵"): "An internal key",
        })
    };
    let persist_cache = |invalid| {
        write(
            &home.join("cache/japanese_english.json"),
            &cache(invalid).to_string(),
        )
    };
    persist_cache(false);
    write(&home.join("config.json"), &config(false).to_string());
    let inject = || rpgt(&home, &["inject", game.to_str().unwrap()]);
    inject();
    let destination = home.join("games/ScriptGame.english").join(file);
    assert_eq!(fs::read_to_string(&destination).unwrap(), original);

    write(&home.join("config.json"), &config(true).to_string());
    persist_cache(true);
    let refused = inject();
    assert!(
        refused.contains("refused a plugin source rewrite"),
        "{refused}"
    );
    assert_eq!(fs::read_to_string(&destination).unwrap(), original);
    persist_cache(false);
    inject();
    let patched = fs::read_to_string(&destination).unwrap();
    assert_eq!(
        patched,
        original
            .replace("こんにちは。", "It’s the guide’s greeting.")
            .replace("ご覧ください。", "Please look here.")
    );
    for source in [original, &patched] {
        Parser::new(Source::from_bytes(source))
            .parse_script(&Scope::new_global(), &mut Interner::default())
            .expect("plugin parses");
    }
    inject();
    assert_eq!(fs::read_to_string(&destination).unwrap(), patched);
    assert_eq!(fs::read_to_string(game.join(file)).unwrap(), original);
    fs::remove_dir_all(&temp).unwrap();
}

#[test]
fn continuation_locations_are_grouped_and_the_join_is_verified_before_writing() {
    let temp = std::env::temp_dir().join(format!("rpgt-joined-lits-{}", std::process::id()));
    let _ = fs::remove_dir_all(&temp);
    let (game, home) = setup(&temp);
    let file = "data/CommonEvents.json";
    let list = serde_json::json!([null, {"list": [
        {"code":355,"parameters":["/* comment begins"]},
        {"code":655,"parameters":[format!("ends here */ $gameMessage.add('{LOG_LINE}');")]},
        {"code":655,"parameters":["console.log('Internal trace');"]},
    ]}]);
    write(&game.join(file), &list.to_string());
    let path = game.to_str().unwrap();
    let report = rpgt(&home, &["literals", path, "--grep", LOG_LINE]);
    assert!(
        report.contains("CommonEvents.json#/1/list/0..=2"),
        "{report}"
    );
    rpgt(&home, &["inject", path]);
    let destination = home.join("games/ScriptGame.english").join(file);
    let output: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(destination).unwrap()).unwrap();
    assert_eq!(output[1]["list"][0], list[1]["list"][0]);
    assert_eq!(
        output[1]["list"][1]["parameters"][0],
        format!("ends here */ $gameMessage.add('{LOG_TR}');"),
    );
    assert_eq!(output[1]["list"][2], list[1]["list"][2]);
    fs::remove_dir_all(&temp).unwrap();
}

#[test]
fn local_flow_and_comment_captures_inject_only_display_values() {
    let tmp = std::env::temp_dir().join(format!("rpgt-local-flow-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    let (game, home) = setup(&tmp);
    write(
        &game.join("js/plugins.js"),
        r#"var $plugins = [{"name":"Notice","status":true,"parameters":{}}];"#,
    );
    write(
        &game.join("js/plugins/Notice.js"),
        r#"function notice(comment) {
            const found = comment.match(/<eventNotice:([^>]+)>/);
            if (found) {
                const message = found[1];
                $gameMessage.add(message);
            }
        }
        function lookup(comment) {
            const token = comment.match(/<eventToken:([^>]+)>/);
            if (token) {
                const value = token[1];
                $gameMessage.add(value);
                return tokens[value];
            }
        }"#,
    );

    let data_path = "data/CommonEvents.json";
    let events = serde_json::json!([null, {"id":1, "list":[
        {"code":355,"parameters":["let str = '灯台の扉';"]},
        {"code":655,"parameters":["if (id === 1) str = '古いカード';"]},
        {"code":655,"parameters":["else if (id === 2) str = '新しいカード';"]},
        {"code":655,"parameters":["const line = '『' + str + '』';"]},
        {"code":655,"parameters":["$gameMessage.add(line);"]},
        {"code":355,"parameters":["const key = '鍵穴'; if (key === lock) $gameMessage.setSpeakerName(key);"]},
        {"code":108,"parameters":["Private note."]},
        {"code":408,"parameters":["x <eventNotice: 気をつけて！ > <eventToken:鍵穴>"]},
        {"code":0,"parameters":[]}
    ]}]);
    write(&game.join(data_path), &events.to_string());
    let entries = [
        ("灯台の扉", "Lighthouse door"),
        ("古いカード", "Old card"),
        ("新しいカード", "New card"),
        ("鍵穴", "Keyhole"),
        ("気をつけて！", "Look out!"),
    ];
    let cache: serde_json::Map<String, serde_json::Value> = entries
        .into_iter()
        .map(|(source, answer)| (sha256_hex(source), answer.into()))
        .collect();
    write(
        &home.join("cache/japanese_english.json"),
        &serde_json::Value::Object(cache).to_string(),
    );
    let inject = || rpgt(&home, &["inject", game.to_str().unwrap()]);
    inject();
    let copy = home.join("games/ScriptGame.english").join(data_path);
    let first = fs::read_to_string(&copy).unwrap();
    let content: serde_json::Value = serde_json::from_str(&first).unwrap();
    let list = content[1]["list"].as_array().unwrap();
    let command = |i: usize| list[i]["parameters"][0].as_str().unwrap();
    assert_eq!(command(0), "let str = 'Lighthouse door';");
    assert_eq!(command(1), "if (id === 1) str = 'Old card';");
    assert_eq!(command(2), "else if (id === 2) str = 'New card';");
    assert_eq!(command(5), events[1]["list"][5]["parameters"][0]);
    assert_eq!(command(7), "x <eventNotice: Look out! > <eventToken:鍵穴>");
    let script = (0..5).map(command).collect::<Vec<_>>().join("\n");
    assert!(
        boa_parser::Parser::new(boa_parser::Source::from_bytes(&script))
            .parse_script(
                &boa_ast::scope::Scope::default(),
                &mut boa_interner::Interner::default()
            )
            .is_ok()
    );
    let boot = Command::new("node")
        .args(["-e", r#"
            const fs = require('node:fs');
            const vm = require('node:vm');
            const assert = require('node:assert/strict');
            for (const [path, expected] of [
                [process.argv[1], ['『古いカード』', ' 気をつけて！ ']],
                [process.argv[2], ['『Old card』', ' Look out! ']],
            ]) {
                const lines = fs.readFileSync(path, 'utf8');
                const commands = JSON.parse(lines)[1].list;
                const draw = [];
                const ctx = vm.createContext({id: 1, $gameMessage: {add: text => draw.push(text)}});
                vm.runInContext(fs.readFileSync(process.argv[3], 'utf8'), ctx);
                vm.runInContext(commands.slice(0, 5).map(command => command.parameters[0]).join('\n'), ctx);
                ctx.notice(commands[7].parameters[0]);
                assert.deepEqual(draw, expected);
            }
        "#])
        .arg(game.join(data_path))
        .arg(&copy)
        .arg(game.join("js/plugins/Notice.js"))
        .output()
        .expect("run synthetic game event fixture");
    assert!(
        boot.status.success(),
        "{}",
        String::from_utf8_lossy(&boot.stderr)
    );
    inject();
    assert_eq!(fs::read_to_string(&copy).unwrap(), first);
    assert_eq!(
        fs::read_to_string(game.join(data_path)).unwrap(),
        events.to_string()
    );
    fs::remove_dir_all(tmp).unwrap();
}

#[test]
fn game_variable_text_requires_display_only_reads_and_string_writes() {
    let root = std::env::temp_dir().join(format!("rpgt-variable-display-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let (game, home) = setup(&root);
    write(
        &game.join("js/plugins.js"),
        r#"var $plugins = [{"name":"Fixture","status":true,"parameters":{}}];"#,
    );
    write(
        &game.join("js/plugins/Fixture.js"),
        r#"var Fixture = {};
        Fixture.store = function(id, value) { return $gameVariables.setValue(id, value); };
        function notice(command) {
            if (command.code === 108) {
                const data = { note: command.parameters[0] };
                DataManager.extractMetadata(data);
                const message = data.meta.fixtureNotice;
                Fixture.store(near ? 8 : 9, message);
            }
        }"#,
    );
    let rows = [
        (355, "let line = '灯台へ行く';"),
        (655, "if (ready) line = '入口に戻る';"),
        (655, "Fixture.store(ready ? 1 : 2, line);"),
        (
            401,
            r"前：\V[1] / \V[2] / \V[3] / \V[4] / \V[5] / \V[8] / \V[9]",
        ),
        (355, "$gameVariables.setValue(3, '扉を開く');"),
        (355, "$gameVariables.setValue(4, '門を閉める');"),
        (355, "$gameVariables.setValue(5, '道を進む');"),
        (355, "$gameVariables.setValue(6, '鍵を探す');"),
        (
            355,
            "const label = $gameVariables.value(6); $gameMessage.setSpeakerName(label);",
        ),
        (
            355,
            "if ($gameVariables.value(4) === '門を閉める') openDoor();",
        ),
        (355, "$gameVariables.setValue(5, 32);"),
        (108, "<fixtureNotice: 灯りを保って >"),
        (355, "$gameVariables.setValue(7, '待機する');"),
        (355, "const position = map[$gameVariables.value(7)];"),
        (
            355,
            "const destinations = [{destination:12},{destination:13}];",
        ),
        (655, "for (const row of destinations) {"),
        (655, "const text = '階段は向こうです';"),
        (655, "Fixture.store(row.destination, text);"),
        (655, "}"),
        (401, r"後：\V[12] / \V[13]"),
    ];
    let mut commands: Vec<_> = rows
        .into_iter()
        .map(|(code, text)| serde_json::json!({"code":code,"indent":0,"parameters":[text]}))
        .collect();
    commands.push(serde_json::json!({"code":111,"parameters":[1,3,0,2,0]}));
    let path = "data/CommonEvents.json";
    let original = serde_json::json!([null, {"id":1,"list":commands}]).to_string();
    write(&game.join(path), &original);

    let translations = [
        ("灯台へ行く", "Go to the lighthouse"),
        ("入口に戻る", "Return to the entrance"),
        ("扉を開く", "Open the door"),
        ("門を閉める", "Close the gate"),
        ("道を進む", "Follow the path"),
        ("灯りを保って", "Keep the light on"),
        ("鍵を探す", "Look for the key"),
        ("待機する", "Wait here"),
        ("階段は向こうです", "The stairs are ahead"),
    ];
    let cache: serde_json::Map<String, serde_json::Value> = translations
        .into_iter()
        .map(|(source, answer)| (sha256_hex(source), answer.into()))
        .collect();
    write(
        &home.join("cache/japanese_english.json"),
        &serde_json::Value::Object(cache).to_string(),
    );
    let inject = || rpgt(&home, &["inject", game.to_str().unwrap()]);
    let report = inject();
    let copy = home.join("games/ScriptGame.english").join(path);
    let first = fs::read_to_string(&copy).unwrap_or_else(|error| panic!("{error}\n{report}"));
    let result: serde_json::Value = serde_json::from_str(&first).unwrap();
    let list = result[1]["list"].as_array().unwrap();
    let command = |i: usize| list[i]["parameters"][0].as_str().unwrap();
    assert_eq!(command(0), "let line = 'Go to the lighthouse';", "{report}");
    assert_eq!(command(1), "if (ready) line = 'Return to the entrance';");
    assert_eq!(command(2), rows[2].1);
    assert_eq!(command(4), rows[4].1);
    assert_eq!(command(5), rows[5].1);
    assert_eq!(command(6), rows[6].1);
    assert_eq!(
        command(7),
        "$gameVariables.setValue(6, 'Look for the key');"
    );
    assert_eq!(command(11), "<fixtureNotice: Keep the light on >");
    assert_eq!(command(12), rows[12].1);
    assert_eq!(command(16), "const text = 'The stairs are ahead';");
    inject();
    assert_eq!(fs::read_to_string(&copy).unwrap(), first);
    assert_eq!(fs::read_to_string(game.join(path)).unwrap(), original);

    write(
        &game.join("rpgmrt-text-policy.json"),
        r#"{"display_sinks":["Fixture.store"]}"#,
    );
    // An opaque getter could access any of the variables.
    commands[13]["parameters"][0] =
        "const position = map[$gameVariables.value(selectedId)];".into();
    write(
        &game.join(path),
        &serde_json::json!([null, {"id":1,"list":commands}]).to_string(),
    );
    assert!(rpgt(&home, &["literals", game.to_str().unwrap()])
        .contains("0 a proven display sink takes"));
    fs::remove_dir_all(root).unwrap();
}
