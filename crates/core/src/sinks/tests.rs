use super::*;
use crate::jslex::lex;

/// The measured examples become fixtures: each line is a real shape from a
/// shipped game, and the verdict is the one the survey attributed
/// to it.
fn verdict(src: &str, needle: &str) -> (&'static str, String) {
    let doc = lex(src);
    let idx = doc
        .lits
        .iter()
        .position(|l| l.value.contains(needle))
        .unwrap_or_else(|| panic!("no literal containing {needle:?} in {src}"));
    let (v, sink) = classify(src, &doc, idx, &Sinks::default());
    (v.label(), sink)
}

#[test]
fn the_battle_log_idiom_is_the_stock_display_sink() {
    let src = "BattleManager._logWindow.push('addText', 'テストメッセージが来ました…！');";
    assert_eq!(verdict(src, "テストメッセージ").0, "translate");
    // The method name is code: this literal is looked up as this[name].
    assert_eq!(verdict(src, "addText").0, "never");
    // Every other pushed method is control, not text.
    assert_eq!(
        verdict("BattleManager._logWindow.push('pushBaseLine');", "Base").0,
        "never"
    );
    assert_eq!(
        verdict("BattleManager._logWindow.push('waitForMove');", "Move").0,
        "never"
    );
}

#[test]
fn stock_display_sinks() {
    assert_eq!(
        verdict(
            "$gameMessage.add('テストメッセージAです。');",
            "テストメッセージA"
        )
        .0,
        "translate"
    );
    assert_eq!(
        verdict("new PIXI.Text('テスト状態A');", "テスト状態").0,
        "translate"
    );
    assert_eq!(
        verdict("this._logWindow.addText('テスト開始');", "テスト").0,
        "translate"
    );
}

#[test]
fn display_sink_siblings_and_dynamic_dispatch_are_refused() {
    let pixi = r#"new PIXI.Text("Read this message.", "An internal style");"#;
    assert_eq!(verdict(pixi, "Read this").0, "translate");
    assert_eq!(verdict(pixi, "internal style").0, "never");
    let log = r#"BattleManager._logWindow.push(method, "addText", "An internal token");"#;
    assert_eq!(verdict(log, "internal token").0, "never");
}

#[test]
fn keys_tokens_and_file_names_are_never_translated() {
    assert_eq!(
        verdict(
            "$gameVariables.setValue(938, 'テストトークンA');",
            "テストトークンA"
        )
        .0,
        "never"
    );
    assert_eq!(
        verdict("Test.Lookup.getIDsOfType('テストキーA');", "テストキーA").0,
        "never"
    );
    assert_eq!(
        verdict(
            "$gameScreen.showPicture(1, 'テスト画像A', 0, 0);",
            "テスト画像"
        )
        .0,
        "never"
    );
    assert_eq!(
        verdict("console.log('デバッグ情報');", "デバッグ").0,
        "never"
    );
    assert_eq!(
        verdict("Audio.playse('テスト効果音A');", "テスト").0,
        "never"
    );
    assert_eq!(
        verdict(
            "if (n === 'テストアイテムD') { open(); }",
            "テストアイテムD"
        )
        .0,
        "never"
    );
    assert_eq!(
        verdict(
            "if ('テストアイテムD' === n) { open(); }",
            "テストアイテムD"
        )
        .0,
        "never"
    );
    assert_eq!(
        verdict("list.indexOf('テストアイテムA')", "テストアイテムA").0,
        "never"
    );
    assert_eq!(
        verdict("this.addState('テスト状態C');", "テスト状態C").0,
        "never"
    );
}

#[test]
fn image_loader_literals_stay_refused_even_if_a_display_policy_lists_the_loader() {
    let code = r#"ImageManager.loadPicture("Missing image");"#;
    let doc = crate::jslex::lex(code);
    let sinks = Sinks {
        allow: vec!["imagemanager.loadpicture".into()],
        ..Sinks::default()
    };
    assert_eq!(classify(code, &doc, 0, &sinks).0, Verdict::Deny);
}

#[test]
fn context_alone_cannot_tell_the_rest_and_says_so() {
    // Assignment and object positions: 455 measured literals, undecidable.
    assert_eq!(
        verdict("label = 'テストラベルA';", "テストラベルA").0,
        "unknown"
    );
    assert_eq!(
        verdict("this._data = { hint: 'テストヒント' };", "テストヒント").0,
        "unknown"
    );
    // An author-declared array is a sink in one game and a spawn table in
    // another: it belongs in the learned set, never asserted of every game.
    assert_eq!(verdict("choices.push('選択肢A');", "選択肢A").0, "unknown");
    assert_eq!(
        verdict("items: [['テストアイテムD', 50]]", "テストアイテムD").0,
        "unknown"
    );
    // A script command that is only a statement.
    assert_eq!(verdict("'use strict';", "strict").0, "unknown");
}

#[test]
fn concatenated_operands_share_the_sink_of_their_call() {
    let src = "$gameMessage.add('テスト' + name + 'が来ました…！');";
    assert_eq!(verdict(src, "テスト").0, "translate");
    assert_eq!(verdict(src, "が来ました").0, "translate");
}

#[test]
fn a_policy_entry_can_widen_what_is_refused_but_not_what_is_written() {
    let mut sinks = Sinks::default();
    sinks.deny.push("battlemanager._logwindow.push".into());
    let src = "BattleManager._logWindow.push('addText', 'テキスト');";
    let doc = lex(src);
    let idx = doc.lits.iter().position(|l| l.value == "テキスト").unwrap();
    assert_eq!(classify(src, &doc, idx, &sinks).0, Verdict::Deny);

    // Allowing a stock deny must not work: a string can reach the screen
    // and still be a key another screen compares.
    let mut allow_only = Sinks::default();
    allow_only.allow.push("setvalue".into());
    let src = "$gameVariables.setValue(938, 'テストトークンA');";
    let doc = lex(src);
    assert_eq!(
        classify(src, &doc, 0, &allow_only).0,
        Verdict::Deny,
        "a policy entry overrode a stock deny"
    );

    // Allowing a game's own sink is exactly what the policy file is for.
    let mut learned = Sinks::default();
    learned.allow.push("showmessage".into());
    let src = "TestGameSink.showMessage('テスト状態が変わった');";
    let doc = lex(src);
    assert_eq!(classify(src, &doc, 0, &learned).0, Verdict::Display);
}

#[test]
fn callees_are_read_the_way_a_reader_reads_them() {
    let doc = lex("this.items[0].push('a'); BattleManager._logWindow.push('addText', 'b'); new PIXI.Text('c');");
    let callees: Vec<String> = (0..doc.lits.len())
            .map(|i| {
                use_of("this.items[0].push('a'); BattleManager._logWindow.push('addText', 'b'); new PIXI.Text('c');", &doc, i)
                    .callee
                    .unwrap_or_default()
            })
            .collect();
    assert_eq!(callees[0], "this.items[0].push", "{callees:?}");
    assert_eq!(callees[1], "battlemanager._logwindow.push");
    assert_eq!(callees[2], "battlemanager._logwindow.push");
    assert_eq!(callees[3], "pixi.text");
}

#[test]
fn template_holes_are_untouchable() {
    let src = "$gameMessage.add(`テストは${n}件だ`);";
    let doc = lex(src);
    let (v, sink) = classify(src, &doc, 0, &Sinks::default());
    assert_eq!(v, Verdict::Unknown);
    assert_eq!(sink, "template");
}

// ---- plugin commands: this.pluginCommand(name, [ … ]) -------------------

#[test]
fn audit_refuses_plugin_argument_after_spread() {
    let src = r#"this.pluginCommand("PSM_SHOW_POPUP", [...prefix, "0", "700", "350", "90", "Display sentence"]);"#;
    let doc = crate::jslex::lex(src);
    assert_eq!(
        classify(src, &doc, doc.lits.len() - 1, &Sinks::default()).0,
        Verdict::Deny
    );
    let mut sinks = Sinks::default();
    sinks.allow.push("this.plugincommand".into());
    assert_eq!(
        classify(src, &doc, doc.lits.len() - 1, &sinks).0,
        Verdict::Deny
    );
}

/// The exact call shape shipped in the data of two library games
/// (`+テスト状態A` popups in Sample Title C/Sample Title B).
const PSM_CALL: &str =
        "this.pluginCommand(\"PSM_SHOW_POPUP\", [\"11\", \"1\", \"700\", \"350\", \"90\", \"+テスト状態A\", \"-c\"]);";

#[test]
fn a_proven_plugin_command_element_shows_text_and_its_siblings_do_not() {
    // args[5] is the string bitmap.drawText draws; every sibling is a
    // number, a status id or an option flag (TestPopupSpriteMessage :525).
    assert_eq!(
        verdict(PSM_CALL, "+テスト状態A"),
        (
            "translate",
            "this.plugincommand psm_show_popup arg[5]".to_string()
        )
    );
    assert_eq!(verdict(PSM_CALL, "700").0, "never");
    assert_eq!(verdict(PSM_CALL, "-c").0, "never");
    // A status id in Japanese is still an id: args[1] indexes popupStatus.
    let src = "this.pluginCommand(\"PSM_SHOW_POPUP\", [\"1\", \"パラメータA\", \"700\", \"350\", \"90\", \"+テスト状態A\"]);";
    assert_eq!(verdict(src, "パラメータA").0, "never");
    assert_eq!(verdict(src, "+テスト状態A").0, "translate");
}

#[test]
fn a_plugin_command_name_is_a_dispatch_key_never_content() {
    // Some games dispatch with the Japanese alias — the dispatcher
    // uppercases what follows PSM_ and matches case 'ポップアップ表示'.
    let src = "this.pluginCommand(\"PSM_ポップアップ表示\", [\"1\", \"0\", \"700\", \"350\", \"90\", \"+テスト状態A\"]);";
    assert_eq!(verdict(src, "ポップアップ表示").0, "never");
    // The alias carries the very argument roles of its ASCII twin.
    assert_eq!(verdict(src, "+テスト状態A").0, "translate");
}

#[test]
fn the_b_variant_takes_its_text_one_element_earlier() {
    // setupPopupMessage_B: text is args[4]; args[5] is a font face.
    let src = "this.pluginCommand(\"PSM_SHOW_POPUP_B\", [\"1\", \"700\", \"350\", \"90\", \"+テスト状態A\", \"テストフォントA\", \"28\", \"#fff\", \"false\", \"#0ff\", \"10\", \"0\", \"255\"]);";
    assert_eq!(verdict(src, "+テスト状態A").0, "translate");
    assert_eq!(verdict(src, "テストフォント").0, "never");
}

#[test]
fn an_unknown_plugin_command_stays_unknown_element_by_element() {
    // Same shape, a command no shipped plugin body has proven: nothing is
    // written, but the report now names the command and element to add.
    let src = "this.pluginCommand(\"SOMETHING_POPUP\", [\"1\", \"テキスト\", \"キ]\", \"a,b\"]);";
    let (v, sink) = verdict(src, "テキスト");
    assert_eq!(
        (v, sink.as_str()),
        ("unknown", "this.plugincommand something_popup arg[1]")
    );
    // Punctuation inside siblings did not move the element cursor.
    let (v, sink) = verdict(src, "キ]");
    assert_eq!(
        (v, sink.as_str()),
        ("unknown", "this.plugincommand something_popup arg[2]")
    );
}

#[test]
fn shapes_the_table_cannot_read_keep_the_plain_sink_and_stay_unknown() {
    // The name in a variable: dispatch depends on state, not on us — and
    // a literal that is an array's first element was never attributed to
    // any call to begin with. Both stay unknown by a different door.
    let (v, sink) = verdict(
        "this.pluginCommand(cmdName, \"+テスト状態A\");",
        "+テスト状態A",
    );
    assert_eq!((v, sink.as_str()), ("unknown", "this.plugincommand"));
    let (v, sink) = verdict(
        "this.pluginCommand(\"PSM_SHOW_POPUP\", [\"+テスト状態A\"] );",
        "+テスト状態A",
    );
    assert_eq!((v, sink.as_str()), ("unknown", "no-call"));
    // A comment inside the array: its punctuation is not countable, so no
    // element index is claimed.
    let src = "this.pluginCommand(\"PSM_SHOW_POPUP\", [\"1\", \"0\", /* a, b */ \"700\", \"350\", \"90\", \"+テスト状態A\"]);";
    let (v, sink) = verdict(src, "+テスト状態A");
    assert_eq!((v, sink.as_str()), ("unknown", "this.plugincommand"));
}

#[test]
fn a_policy_allow_of_the_callee_cannot_reopen_a_proven_logic_element() {
    // The blunt knob: allow this.plugincommand wholesale. The table still
    // answers first: args[1] indexes popupStatus even now.
    let mut sinks = Sinks::default();
    sinks.allow.push("this.plugincommand".into());
    let src = "this.pluginCommand(\"PSM_SHOW_POPUP\", [\"1\", \"パラメータA\", \"700\", \"350\", \"90\", \"+テスト状態A\"]);";
    let doc = lex(src);
    let idx = doc
        .lits
        .iter()
        .position(|l| l.value == "パラメータA")
        .unwrap();
    assert_eq!(classify(src, &doc, idx, &sinks).0, Verdict::Deny);
    let idx = doc
        .lits
        .iter()
        .position(|l| l.value == "+テスト状態A")
        .unwrap();
    assert_eq!(classify(src, &doc, idx, &sinks).0, Verdict::Display);
}

#[test]
fn a_policy_command_row_reaches_only_commands_the_stock_table_does_not_know() {
    let mut sinks = Sinks::default();
    sinks.commands.push(("my_popup".into(), vec![1]));
    sinks.commands.push(("psm_show_popup".into(), vec![1])); // must NOT reopen args[1]
    let src = "this.pluginCommand(\"MY_POPUP\", [\"1\", \"テキスト\", \"x\"]);";
    let doc = lex(src);
    let idx = doc.lits.iter().position(|l| l.value == "テキスト").unwrap();
    assert_eq!(classify(src, &doc, idx, &sinks).0, Verdict::Display);
    let src = "this.pluginCommand(\"PSM_SHOW_POPUP\", [\"1\", \"パラメータA\", \"700\", \"350\", \"90\", \"+テスト状態A\"]);";
    let doc = lex(src);
    let idx = doc
        .lits
        .iter()
        .position(|l| l.value == "パラメータA")
        .unwrap();
    assert_eq!(classify(src, &doc, idx, &sinks).0, Verdict::Deny);
}

#[test]
fn config_and_policy_files_feed_plugin_commands_to_load() {
    let dir = std::env::temp_dir().join(format!("rpgt-sinks-pcmd-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
            dir.join(POLICY_FILE),
            r#"{"plugin_commands":[{"command":"MY_POPUP","display_args":[0,2,2],"note":"played it"}],"display_variables":[877]}"#,
        )
        .unwrap();
    let cfg: Settings = serde_json::from_str(
            r#"{"plugin_commands":[{"command":"CFG_POPUP","display_args":[3]}],"display_variables":[878]}"#,
        )
        .unwrap();
    let s = Sinks::load(&cfg, &dir).unwrap();
    // Element 0 was dropped from the policy row: dispatch is never text.
    assert_eq!(
        s.command("my_popup").map(|a| a.to_vec()),
        Some(vec![2usize])
    );
    assert_eq!(
        s.command("cfg_popup").map(|a| a.to_vec()),
        Some(vec![3usize])
    );
    // The stock table still answers for its own commands.
    assert_eq!(
        s.command("psm_show_popup").map(|a| a.to_vec()),
        Some(vec![5usize])
    );
    // Display variables arrive from both files.
    assert!(s.shows_variable(877) && s.shows_variable(878));
    assert!(!s.shows_variable(879));
    std::fs::remove_dir_all(&dir).unwrap();
}
#[test]
fn policy_version_is_checked_before_using_sink_rules() {
    let dir = std::env::temp_dir().join(format!("rpgt-sinks-version-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let policy = dir.join(POLICY_FILE);
    for stamp in ["", r#""policy_version":1,"#] {
        std::fs::write(&policy, format!(r#"{{{stamp}"never":["fixturePopup"]}}"#)).unwrap();
        assert!(Sinks::load(&Settings::default(), &dir)
            .unwrap()
            .denies("fixturepopup"));
    }
    std::fs::write(&policy, r#"{"policy_version":2,"unfamiliar_rules":[]}"#).unwrap();
    let err = Sinks::load(&Settings::default(), &dir)
        .err()
        .unwrap()
        .to_string();
    assert!(
        err.contains(POLICY_FILE) && err.contains("version 2"),
        "{err}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
