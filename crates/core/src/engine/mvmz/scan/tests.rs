use super::*;
use crate::engine::mvmz::layout::AssetIndex;
use crate::extract::{extract, extract_with_progress, extract_with_step, ExtractStep};
use Seg::{Idx, Key};

fn cfg() -> ScanCfg {
    ScanCfg {
        translate_plugin_params: false,
        ..ScanCfg::default()
    }
}

#[test]
fn lookup_escape_lines_are_neither_asked_nor_rewritten() {
    let dir = crate::platform::tests::TestDir::new();
    let game = Game {
        path: dir.0.join("source"),
        engine: crate::engine::EngineKind::Mz,
        exe: None,
        title: String::new(),
        js_base: "js".into(),
        data_base: "data".into(),
    };
    let file = "Map001.json";
    let copy = dir.0.join("copy");
    std::fs::create_dir_all(game.path.join("data")).unwrap();
    std::fs::create_dir(&copy).unwrap();
    let sources = [
        r"\tr{LOOKUP_ENTRY_1}",
        r"<tag>\tr{LOOKUP_ENTRY_2}</tag>",
        "LOOKUP_ENTRY_3",
        "GAME_OVER",
        r"Open \tr{LOOKUP_ENTRY_1} now",
    ];
    let rows = sources.map(|text| serde_json::json!({"code": 401, "parameters": [text]}));
    let original = serde_json::json!({"events":[null, {"pages":[{"list":rows}]}]});
    std::fs::write(game.path.join("data").join(file), original.to_string()).unwrap();
    let assets = game.assets();
    let ex = extract(&game, &cfg(), assets.as_ref()).unwrap();
    assert_eq!(ex.unique, sources[4..]);
    assert_eq!(
        crate::codes::mask_codes(sources[4]),
        ("Open §1§ now".into(), vec![sources[0].into()])
    );

    let mut cache =
        crate::cache::TranslationCache::at(dir.0.join("pair.json"), "English", "French").unwrap();
    let answers = [
        r"\tr{ALTERED_ENTRY}",
        r"<tag>\tr{ALTERED_ENTRY}</tag>",
        "ALTERED_ENTRY",
        "Partie terminée",
        r"Ouvrez \tr{LOOKUP_ENTRY_1} maintenant",
    ];
    for (source, answer) in sources.into_iter().zip(answers) {
        cache.put(source, answer);
    }
    let locations: Vec<_> = ex
        .locations
        .iter()
        .map(|(_, path, text)| (path, text.clone()))
        .collect();
    let edits = crate::engine::FileEdits {
        locations: &locations,
        scripts: &[],
        name_boxes: &[],
        names: &Default::default(),
        escape_scopes: &ex.escape_scopes,
    };
    assert_eq!(
        data::apply_file(&game, &copy, file, edits, &cache, &mut |_| {}).unwrap(),
        (1, 0, 0)
    );
    let (patched, _) = data::load_data_file(&copy.join("data").join(file)).unwrap();
    let patched = patched["events"][1]["pages"][0]["list"].as_array().unwrap();
    assert_eq!(&patched[..4], &rows[..4]);
    assert_eq!(patched[4]["parameters"][0], answers[4]);
}

#[test]
fn package_identity_is_never_offered_for_translation() {
    let dir = crate::platform::tests::TestDir::new();
    for rel in ["", "www"] {
        let path = dir.0.join(rel);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("package.json"),
            r#"{"name":"Stable application identity","title":"Visible title","main":"index.html"}"#,
        )
        .unwrap();
    }
    let game = Game::detect(dir.0.to_str().unwrap()).unwrap();
    let assets = AssetIndex::build(&dir.0, "");
    let mut ex = Extraction::new(&assets);
    extract_titles(&mut ex, &game);
    assert_eq!(ex.unique, ["Visible title"]);
    assert_eq!(ex.locations.len(), 2);
}

#[test]
fn display_variable_operands_are_rewritten_only_when_wholly_one_literal() {
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut scfg = cfg();
    scfg.sinks = sinks::Sinks::with_variables([877]);
    let mut ex = Extraction::new(&assets);
    let cmds: Value = serde_json::from_str(
        r#"[
              {"code":122,"indent":0,"parameters":[877,877,0,4,"\"　テスト値\""]},
              {"code":122,"indent":0,"parameters":[878,878,0,4,"\"　テスト値\""]},
              {"code":122,"indent":0,"parameters":[877,877,0,4,"\"　毒\" + n"]},
              {"code":122,"indent":0,"parameters":[877,878,0,4,"\"　テスト値\""]},
              {"code":122,"indent":0,"parameters":[877,877,0,0,17]},
              {"code":0,"indent":0,"parameters":[]}
            ]"#,
    )
    .unwrap();
    let mut root: Vec<Seg> = Vec::new();
    walk_any(&mut ex, &cmds, &mut root, "CommonEvents.json", "MV", &scfg);
    // Exactly one rewrite: the 877 operand that is a single literal —
    // 878 is unlisted, the range store spans two variables, the
    // expression operand is code, and type 0 is a constant.
    assert_eq!(ex.script_lits.len(), 1, "{:?}", ex.script_lits);
    let lit = &ex.script_lits[0];
    assert_eq!(lit.value, "　テスト値");
    assert_eq!(lit.sink, "variable:877");
    assert_eq!(&lit.source[lit.start..lit.end], "　テスト値");
    assert_eq!(lit.start, 1);
    // The refused expression literal joins the refusal set — an equal
    // data string will now refuse to be written anywhere.
    assert!(ex.script_literals.contains("　毒"));
    // Single-literal stores into unproven variables stay out of both sets.
    assert_eq!(ex.script_seen, 2);
    assert_eq!(ex.script_display, 1);
    assert_eq!(ex.script_refused, 1);
}

#[test]
fn display_variable_operands_stay_refused_when_literals_off() {
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut scfg = cfg();
    scfg.sinks = sinks::Sinks::with_variables([877]);
    scfg.script_literals = ScriptMode::Off;
    let mut ex = Extraction::new(&assets);
    let cmds: Value = serde_json::from_str(
        r#"[{"code":122,"indent":0,"parameters":[877,877,0,4,"\"　テスト値\""]}]"#,
    )
    .unwrap();
    let mut root: Vec<Seg> = Vec::new();
    walk_any(&mut ex, &cmds, &mut root, "CommonEvents.json", "MV", &scfg);
    assert!(ex.script_lits.is_empty());
    assert!(ex.script_literals.contains("　テスト値"));
}

#[test]
fn command_lists_are_detected_by_shape_not_file_name() {
    let lst: Value = serde_json::from_str(r#"[{"code":101,"parameters":[],"indent":0}]"#).unwrap();
    assert!(is_command_list(&lst));
    let not: Value = serde_json::from_str(r#"[{"name":"x"},{"code":1}]"#).unwrap();
    assert!(!is_command_list(&not));
    let empty: Value = serde_json::from_str("[]").unwrap();
    assert!(!is_command_list(&empty));
}

#[test]
fn plugin_json_dispatch_and_expressions_are_not_stock_map_text() {
    use crate::engine::ScanCfg as _;
    let dir = crate::platform::tests::TestDir::new();
    std::fs::create_dir_all(dir.0.join("data")).unwrap();
    std::fs::create_dir_all(dir.0.join("js")).unwrap();
    std::fs::write(dir.0.join("js/rpg_core.js"), "").unwrap();
    let game = Game::detect(dir.0.to_str().unwrap()).unwrap();
    let assets = AssetIndex::build(&dir.0, "");
    let mut ex = Extraction::new(&assets);
    std::fs::write(
        dir.0.join("data/MapWidgets.json"),
        r#"[{"type":"Panel","value":"counter + bonus","name":"Widget name"}]"#,
    )
    .unwrap();
    std::fs::write(
        dir.0.join("data/Map012.json"),
        r#"{"displayName":"Visible district","type":"Plugin key"}"#,
    )
    .unwrap();
    cfg().scan_file(&game, "MapWidgets.json", &mut ex);
    cfg().scan_file(&game, "Map012.json", &mut ex);
    assert_eq!(ex.unique, ["Visible district"]);
}

#[test]
fn roles_match_the_shipped_bodies() {
    assert!(matches!(param_role("MZ", 101, 4), Role::Text));
    assert!(matches!(param_role("MV", 101, 4), Role::Other));
    assert!(matches!(param_role("MZ", 401, 0), Role::Text));
    assert!(matches!(param_role("MZ", 401, 1), Role::Other));
    assert!(matches!(param_role("MZ", 355, 0), Role::Other)); // script: M2b
    assert!(matches!(param_role("MZ", 357, 3), Role::Other)); // annotations: M2b
}

/// Command codes whose parameters are machine-facing, whatever they look
/// like. Real games dispatch on these strings: a shipped plugin compares
/// `command == "テストコマンドA"`, so a plugin-command name is an identifier
/// that happens to be Japanese, and `$gameVariables.value('テストトークンA')` uses a
/// display-looking string as a hash key. Only the four dialogue parameters
/// above are ever text; this pins that, because widening the whitelist by
/// accident would rewrite game logic.
#[test]
fn system_runtime_configuration_is_never_offered_as_text() {
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    walk_any(
        &mut ex,
        &serde_json::json!({
            "encryptionKey": "1234567890abcdef1234567890abcdef",
            "hasEncryptedImages": "true setting",
            "hasEncryptedAudio": true,
            "locale": "en-US",
            "versionId": "runtime version",
            "advanced": {
                "gameId": "opaque identifier",
                "mainFontFilename": "Unavailable font",
                "numberFontFilename": "Unavailable number font",
                "fallbackFonts": "custom fallback",
                "screenWidth": "custom resolution",
            },
            "sounds": [{"name": "Missing boot sound"}],
            "titleBgm": {"name": "Missing music"},
            "title1Name": "Missing title image",
            "switches": ["", "Editor switch"],
            "comment_0": "Editor note",
            "gameTitle": "Visible game title",
            "currencyUnit": "Gold pieces",
            "terms": {"messages": {"alwaysDash": "Always run", "touchUI": "Touch controls"}},
            "elements": ["", "Fire magic"]
        }),
        &mut Vec::new(),
        "System.json",
        "MZ",
        &cfg(),
    );
    assert_eq!(
        ex.unique,
        [
            "Visible game title",
            "Gold pieces",
            "Always run",
            "Touch controls",
            "Fire magic"
        ]
    );
}

#[test]
fn machine_facing_codes_are_never_text() {
    // Meanings read out of the shipped bodies (MV rpg_objects.js, MZ
    // rmmz_objects.js). Codes without a handler of their own — 408, 655,
    // 657 — are continuation lines that the command above them folds into
    // one document (command355 loops while nextEventCode() === 655), which
    // is why they are listed alongside their header.
    const NOT_TEXT: &[i64] = &[
        108, 408, // Comment, and its continuation line
        111, // Conditional Branch: params are ids and comparisons
        112, // Loop
        355, 655, // Script (eval'd), and its continuation
        356, // Plugin Command: params[0].split(" ") — MV *and* MZ
        357, 657, // MZ comment-plugin command, and its continuation
    ];
    for engine in ["MV", "MZ"] {
        for &code in NOT_TEXT {
            for j in 0..8 {
                assert!(
                    !matches!(param_role(engine, code, j), Role::Text),
                    "{engine} code {code} parameter {j} must never be translated"
                );
            }
        }
    }
}

/// The shipped pattern this tests: the value is an expression the plugin
/// evals at boot (`var はい = true;` … `eval(String(parameters[…]))`).
#[test]
fn evaluated_plugin_params_are_refused() {
    let src = "// plugin\n    var はい = true;\n    var いいえ = false;\n    \
                   if (eval(String(parameters['テストパラメータB']||'false'))) { boot(); }\n\
                   Window_Base.prototype.x = function(){ drawText(parameters['Label']); };\n";
    let plugin = Plugin::fixture(src);
    assert!(
        plugin.evaluates("テストパラメータB"),
        "eval-fed param must be refused"
    );
    assert!(
        !plugin.evaluates("Label"),
        "a drawn param must stay translatable"
    );
    assert!(
        !plugin.evaluates("いいえ"),
        "a mere var name is not a parameter"
    );
}

#[test]
fn a_string_plugin_parameter_bound_to_an_eval_operand_is_refused() {
    let plugin = Plugin::fixture(
        r#"/*:
 * @param windowWidth
 * @type string
 * @param windowSizeOffset
 * @type string
 * @param optionName
 * @type string
 */
const SETTINGS = PluginManager.parameters("WindowFixture");
const width = SETTINGS["windowWidth"];
const offset = setDefault(SETTINGS.windowSizeOffset, 20);
const option = SETTINGS["optionName"];
function resize() {
    window.resizeBy(eval(width), eval(offset));
}
drawText(option);
"#,
    );
    let params = &plugin.meta.params;
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    for (name, value) in [
        ("windowWidth", "Graphics.width"),
        ("windowSizeOffset", "Desktop.offset"),
        ("optionName", "Window size"),
    ] {
        annotated_value(
            &mut ex,
            "plugins.js",
            &mut vec![Seg::Key(name.into())],
            &Value::String(value.into()),
            &plugin,
            name,
            &params[name],
        );
    }
    assert_eq!(ex.unique, ["Window size"]);
}

#[test]
fn plugin_parameters_exclude_expressions_identifiers_references_and_bindings() {
    let source = r#"/*:
 * @param Rows
 * @type struct<Row>[]
 */
/*~struct~Row:
 * @param Id
 * @type string
 * @param FocusWindowID
 * @type string
 * @param dispatch
 * @type string
 * @param keys
 * @type string
 * @param Offset
 * @type string
 * @param Palette
 * @type string
 * @param Background
 * @type string
 * @param DrawLines
 * @type multiline_string
 * @param Callback
 * @type note
 * @param Selection
 * @type select
 * @option Select a profile
 * @value 設定値
 * @param Lookup
 * @type string
 * @param Caption
 * @type string
 * @param HelpText
 * @type multiline_string
 */
const byName = new Map();
function lookup(row) { return byName.get(row.Lookup); }
"#;
    let row = serde_json::json!({
        "Id": "routeOrigin",
        "FocusWindowID": "設定画面",
        "dispatch": "choose_item",
        "keys": "Tab F12",
        "Offset": "Viewport.height + 16",
        "Palette": "[Tools.random(255), 90, 10]",
        "Background": "#1A2B3C",
        "DrawLines": "this.drawRows(Models.get(4));",
        "Callback": serde_json::json!("return choose(route).label").to_string(),
        "Selection": "設定値",
        "Lookup": "Lookup target",
        "Caption": "Open settings",
        "HelpText": "Navigate with the arrow keys."
    });
    let entries = [
        "設定画面",
        "設定値",
        "Lookup target",
        "新しい設定",
        "ok",
        "Workspace (draft)",
    ]
    .into_iter()
    .map(|caption| serde_json::json!({"Caption": caption}).to_string());
    let rows = std::iter::once(row.to_string())
        .chain(entries)
        .collect::<Vec<_>>();
    let entry = serde_json::json!({
        "name": "Fixture",
        "status": true,
        "parameters": {"Rows": serde_json::json!(rows).to_string()}
    });
    let plugin = Plugin::fixture(source).with_parameter_names(&entry);
    let mut cfg = cfg();
    cfg.plugins = std::sync::Arc::new(vec![(entry, Some(std::sync::Arc::new(plugin)))]);
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    extract_plugins(&mut ex, &cfg);
    assert_eq!(
        ex.unique,
        [
            "Open settings",
            "Navigate with the arrow keys.",
            "新しい設定",
            "Workspace (draft)",
        ]
    );
}

#[test]
fn plugin_note_object_body_stays_machine_data_after_json_decoding() {
    let plugin = Plugin::fixture(
        r#"/*:
 * @param Motion
 * @type note
 * @param WrappedMotion
 * @type note
 * @param Instructions
 * @type note
 */"#,
    );
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    for (key, text) in [
        (
            "Motion",
            "enabled: false,\nsteps: 3,\nanchor: Viewport.width / 2,\n",
        ),
        (
            "WrappedMotion",
            "{enabled: true,\nsteps: 4,\nanchor: Viewport.width / 3}",
        ),
        (
            "Instructions",
            "Directions: move toward the lantern,\nthen turn after the bridge.",
        ),
    ] {
        let encoded = Value::String(serde_json::to_string(text).unwrap());
        annotated_value(
            &mut ex,
            "plugins.js",
            &mut vec![Key(key.into())],
            &encoded,
            &plugin,
            key,
            &plugin.meta.params[key],
        );
    }
    assert_eq!(
        ex.unique,
        ["Directions: move toward the lantern,\nthen turn after the bridge."]
    );
}

#[test]
fn plugin_runtime_type_suffix_wins_over_note_annotation() {
    let plugin = Plugin::fixture(
        r#"/*:
 * @param Options:struct
 * @type struct<Options>
 */
/*~struct~Options:
 * @param NameInputMessage:eval
 * @type note
 * @param TextJS:func
 * @type note
 * @param Caption
 * @type string
 */
"#,
    );
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    let field = &plugin.meta.params["Options:struct"];
    annotated_value(
        &mut ex,
        "plugins.js",
        &mut vec![Seg::Key("Options:struct".into())],
        &serde_json::json!({
            "NameInputMessage:eval": serde_json::json!(r#"ready ? "Enter a name" : """#).to_string(),
            "TextJS:func": serde_json::json!(r#"return "Actor nickname""#).to_string(),
            "Caption": "Visible caption",
        }),
        &plugin,
        "Options:struct",
        field,
    );
    assert_eq!(ex.unique, ["Visible caption"]);
}

/// `@option`/`@type select|combo|file` values are tokens the plugin
/// compares. Blocks must be bounded at the next `@param`, or the type of
/// a following parameter silently refuses a displayed one.
#[test]
fn declared_enum_params_are_refused_and_neighbours_are_not() {
    let src = "/*:\n * @param triggerButton\n * @desc button\n * @type combo[]\n\
                   * @option 右クリック\n *\n * @param Label\n * @desc shown\n\
                   * @type multiline_string\n */\n";
    let plugin = Plugin::fixture(src);
    let params = &plugin.meta.params;
    assert!(!field_may_display(
        &params["triggerButton"],
        "triggerButton",
        &plugin
    ));
    assert!(
        params["Label"].kind == Kind::Multiline,
        "neighbour's @type leaked into this block"
    );
}

/// Rejected rule, pinned so it is not quietly reintroduced: the plugin's
/// own `|| 'default'` fallback repeats a value that is pure display text.
#[test]
fn plugin_filenames_are_refused_even_when_the_asset_is_missing() {
    let plugin = Plugin::fixture(
        r#"/*:
 * @param picture
 * @type string
 * @param overlay
 * @dir img/pictures/
 * @type string
 * @param caption
 * @type string
 * @command show
 * @arg backdrop
 * @type string
 */
 ImageManager.loadPicture(parameters.picture);
 PluginManager.registerCommand("Fixture", "show", function(args) {
    ImageManager.loadTitle1(args.backdrop);
 });
 "#,
    );
    let params = &plugin.meta.params;
    assert!(!field_may_display(&params["picture"], "picture", &plugin));
    assert!(!field_may_display(&params["overlay"], "overlay", &plugin));
    assert!(!field_may_display(
        &plugin.meta.commands["show"].args["backdrop"],
        "backdrop",
        &plugin
    ));
    assert!(field_may_display(&params["caption"], "caption", &plugin));
}

#[test]
fn a_display_fallback_is_not_evidence_of_a_key() {
    let src = "/*: \n * @param loadtext \n * @desc label \n */\n\
                   var t = String(parameters['loadtext'] || 'ロード');\n\
                   this.addCommand(t, 'load', true);\n";
    let plugin = Plugin::fixture(src);
    assert!(
        !plugin.evaluates("loadtext") && !plugin.reads_as_token("loadtext"),
        "a menu label must stay translatable"
    );
}

/// An author Script command that names an item is a use of that item's
/// name as an identifier. Translating the data alone breaks the lookup, so
/// the name must survive; text the scripts never mention must not.
#[test]
fn names_used_by_the_games_own_scripts_are_not_translated() {
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    // Items.json: two item names.
    let items: Value = serde_json::json!([null,
            { "name": "テストアイテムA", "description": "テスト説明文Aです。" },
            { "name": "テストアイテムB", "description": "テスト説明文Bです。" }]);
    let mut root = Vec::new();
    walk_any(&mut ex, &items, &mut root, "Items.json", "MZ", &cfg());
    // Map010: a Script command that hands one of them out by name.
    let map: Value = serde_json::json!({ "events": [null, { "pages": [{ "list": [
            {"code": 355, "parameters": ["this.getItemIfNotFull('テストアイテムA', true);"]},
            {"code": 655, "parameters": ["  items: [['テストアイテムB', 5]];"]}
        ] }] }] });
    let mut root = Vec::new();
    walk_any(&mut ex, &map, &mut root, "Map010.json", "MZ", &cfg());

    assert_eq!(ex.script_literals.len(), 2, "both quoted names recorded");
    ex.refuse_script_clashes();
    let kept: Vec<&str> = ex.locations.iter().map(|(_, _, v)| v.as_str()).collect();
    assert!(
        !kept.contains(&"テストアイテムA"),
        "used as a lookup key by script"
    );
    assert!(
        !kept.contains(&"テストアイテムB"),
        "used in a spawn table by script"
    );
    assert!(kept.contains(&"テスト説明文Aです。"), "prose is unaffected");
    assert_eq!(ex.skipped_scripts, 2);
    // The refused names stay to translate: the backstop draws them.
    assert_eq!(
        ex.backstop_names
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["テストアイテムA", "テストアイテムB"]
    );
    assert_eq!(
        ex.unique.len(),
        kept.len() + 2,
        "derived views rebuilt after the refusal"
    );
}

/// The refusal set is matched exactly, never as a substring: a script that
/// mentions part of a sentence must not silence the sentence.
#[test]
fn script_refusals_match_whole_values_only() {
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    ex.note_script(
        "Map001.json",
        &[("if (n === 'テストアイテムD') { open(); }", vec![])],
        &cfg(),
    );
    let value = "テストアイテムDを 手に入れた！";
    let root = Vec::new();
    ex.add("Map001.json", &root, value);
    ex.refuse_script_clashes();
    assert!(ex.locations.iter().any(|(_, _, v)| v == value));
    assert_eq!(ex.skipped_scripts, 0);
}

/// The measured shape: one Script command holding a battle-log line and the
/// next holding a state token. The first becomes a rewrite candidate; the
/// second refuses any data string that equals it.
#[test]
fn a_display_sink_harvests_its_literal_and_a_key_refuses() {
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    let script = "BattleManager._logWindow.push('addText', 'テストメッセージが来ました…！');";
    let map: Value = serde_json::json!({ "events": [null, { "pages": [ { "list": [
            {"code": 355, "parameters": [script]},
            {"code": 655, "parameters": ["$gameVariables.setValue(938, 'テストトークンA');"]}
        ] } ] } ] });
    let mut root = Vec::new();
    walk_any(&mut ex, &map, &mut root, "Map001.json", "MZ", &cfg());

    assert_eq!(
        ex.script_seen, 3,
        "one count per literal, including the dispatch name"
    );
    assert_eq!(ex.script_display, 1);
    assert_eq!(ex.script_refused, 2);
    assert!(ex.script_literals.contains("addText"));
    assert_eq!(ex.script_lits.len(), 1);
    let lit = &ex.script_lits[0];
    assert_eq!(lit.value, "テストメッセージが来ました…！");
    assert_eq!(lit.sink, "battlemanager._logwindow.push");
    // The path is the command string that contains the literal: the
    // write-back splices into it and never replaces it.
    assert_eq!(
        lit.path,
        vec![
            Key("events".into()),
            Idx(1),
            Key("pages".into()),
            Idx(0),
            Key("list".into()),
            Idx(0),
            Key("parameters".into()),
            Idx(0)
        ]
    );
    assert_eq!(&lit.source[lit.start..lit.end], lit.value);

    // A candidate is translated, but it is not a whole-value location.
    let value = lit.value.clone();
    assert!(ex.unique.contains(&value));
    assert!(!ex.locations.iter().any(|(_, _, v)| *v == value));

    // The token refuses the data string the game looks up by name…
    ex.add("Items.json", &[], "テストトークンA");
    // …while the displayed sentence does not: the same words in a Show Text
    // line have to be translated too, or they read differently on screen.
    ex.add("Map002.json", &[], "テストメッセージが来ました…！");
    ex.refuse_script_clashes();
    let kept: Vec<&str> = ex.locations.iter().map(|(_, _, v)| v.as_str()).collect();
    assert!(
        !kept.contains(&"テストトークンA"),
        "a token the scripts compare"
    );
    assert!(kept.contains(&"テストメッセージが来ました…！"));
    assert_eq!(ex.skipped_scripts, 1);
}

/// The same value, proven display in one command and compared in another:
/// the refusing rule wins, and the candidate disappears with it.
#[test]
fn refusing_wins_over_a_display_sink_for_the_same_string() {
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    let list = vec![
        serde_json::json!({"code": 355, "parameters": ["$gameMessage.add('テストアイテムA');"]}),
        serde_json::json!({"code": 655, "parameters": ["if (n === 'テストアイテムA') { give(); }"]}),
    ];
    let map: Value = serde_json::json!({"events":[null,{"pages":[{"list": list}]}]});
    let mut root = Vec::new();
    walk_any(&mut ex, &map, &mut root, "Map003.json", "MZ", &cfg());
    assert_eq!(ex.script_lits.len(), 1, "the display sink offered it");
    ex.refuse_script_clashes();
    assert!(
        ex.script_lits.is_empty(),
        "the compared copy refused it again — refusing wins"
    );
    assert!(!ex.unique.iter().any(|v| v == "テストアイテムA"));
}

/// With the feature switched off the extraction is exactly what it was
/// before it existed: a display literal stays unchanged without silencing a data value.
#[test]
fn script_literals_can_be_switched_off_entirely() {
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    let off = ScanCfg {
        script_literals: ScriptMode::Off,
        ..cfg()
    };
    let map: Value = serde_json::json!({"events":[null,{"pages":[{"list":[
        {"code":355,"parameters":["$gameMessage.add('テストメッセージAです。');"]}
    ]}]}]});
    let mut root = Vec::new();
    walk_any(&mut ex, &map, &mut root, "Map004.json", "MZ", &off);
    assert_eq!(ex.script_seen, 1);
    assert_eq!(ex.script_display, 0);
    assert!(ex.script_lits.is_empty());
    ex.add("Map005.json", &root, "テストメッセージAです。");
    ex.refuse_script_clashes();
    assert!(ex
        .locations
        .iter()
        .any(|(_, _, v)| v == "テストメッセージAです。"));
}

/// A game's own sink is not a stock one: it comes from that game's policy
/// file, which sits next to the game and says who proved it.
#[test]
fn a_games_own_sink_comes_from_its_policy_file() {
    let dir = std::env::temp_dir().join(format!("rpgt-sinks-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(sinks::POLICY_FILE),
        serde_json::json!({"sinks": [
            {"sink": "TestGameSink.showMessage", "decision": "translate",
             "note": "measured: pushes the text onto the screen"},
            {"sink": "Test.Lookup.getIDsOfType", "decision": "never", "note": "a lookup key"}
        ]})
        .to_string(),
    )
    .unwrap();
    let scfg = ScanCfg {
        sinks: sinks::Sinks::load(&Settings::default(), &dir).unwrap(),
        ..cfg()
    };
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    let map: Value = serde_json::json!({"events":[null,{"pages":[{"list":[
        {"code":355,"parameters":["TestGameSink.showMessage('テスト状態が変わった');"]},
        {"code":655,"parameters":["var ids = Test.Lookup.getIDsOfType('テストキーA');"]}
    ]}]}]});
    let mut root = Vec::new();
    walk_any(&mut ex, &map, &mut root, "Map006.json", "MZ", &scfg);
    assert_eq!(ex.script_display, 1);
    assert_eq!(ex.script_refused, 1);
    assert_eq!(ex.script_lits[0].value, "テスト状態が変わった");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A script written across editor lines is one program to the engine: a
/// comment opened on one stored line and closed on the next is a comment,
/// and a display literal on the second line is still found — and located in
/// the command string that actually holds it.
#[test]
fn a_script_spanning_stored_lines_is_read_as_one_program() {
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    let map: Value = serde_json::json!({"events":[null,{"pages":[{"list":[
        {"code": 355, "parameters": ["/* the author explains what this does"]},
        {"code": 655, "parameters": [
            "and this is the rest of it */ BattleManager._logWindow.push('addText', 'テストが襲いかかってきた！');"
        ]},
        {"code": 655, "parameters": ["$gameVariables.setValue(12, 'テストトークンB');"]}
    ]}]}]});
    let mut root = Vec::new();
    walk_any(&mut ex, &map, &mut root, "Map007.json", "MZ", &cfg());
    assert_eq!(ex.script_broken, 0, "the comment closes on the next line");
    assert_eq!(ex.script_seen, 3);
    assert!(ex.script_literals.contains("addText"));
    assert_eq!(ex.script_display, 1);
    let lit = &ex.script_lits[0];
    assert_eq!(lit.value, "テストが襲いかかってきた！");
    // The path names the second stored line, and the offsets are inside it.
    assert_eq!(
        lit.path,
        vec![
            Key("events".into()),
            Idx(1),
            Key("pages".into()),
            Idx(0),
            Key("list".into()),
            Idx(1),
            Key("parameters".into()),
            Idx(0)
        ]
    );
    assert!(lit.source.starts_with("and this"), "{}", lit.source);
    assert_eq!(&lit.source[lit.start..lit.end], lit.value);
}

#[test]
fn quoted_prose_is_extracted_from_message_scroll_and_choice_display_positions() {
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    let spoken = r#""The lantern is still lit.""#;
    let scrolling = r#""灯りをつけてください。""#;
    let choice = r#""Should we open the gate?""#;
    let script = r#""$gameSwitches.setValue(1, true);""#;
    let commands = serde_json::json!([
        {"code": 101, "parameters": ["", 0, 0, 0, ""]},
        {"code": 401, "parameters": [spoken]},
        {"code": 401, "parameters": [script]},
        {"code": 105, "parameters": [2, false]},
        {"code": 405, "parameters": [scrolling]},
        {"code": 102, "parameters": [[choice, script], 0, 0, 2, 0]},
        {"code": 402, "parameters": [0, choice]}
    ]);
    walk_commands(&mut ex, &commands, &[], "Map001.json", "MV", &cfg());
    assert_eq!(ex.unique, [spoken, scrolling, choice]);
    assert_eq!(ex.locations.len(), 3);
    assert_eq!(
        ex.locations[2].1,
        [Idx(5), Key("parameters".into()), Idx(0), Idx(0)]
    );
}

#[test]
fn walk_refuses_editor_paths_keeps_text() {
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    let map: Value = serde_json::json!({
        "displayName": "テストマップA",
        "events": [ null, { "name": "editor only", "pages": [ { "list": [
            {"code": 101, "parameters": ["", 0, 0, 0, ""]},
            {"code": 401, "parameters": ["こんにちは"]},
            {"code": 355, "parameters": ["$gameSwitches.setValue(1, true);"]},
            {"code": 102, "parameters": ["選択肢A\n逃げる", 0, 0, 2, 0]}
        ] } ] } ]
    });
    let mut root = Vec::new();
    walk_any(&mut ex, &map, &mut root, "Map004.json", "MZ", &cfg());
    let values: Vec<&str> = ex.locations.iter().map(|(_, _, v)| v.as_str()).collect();
    assert!(values.contains(&"テストマップA"));
    assert!(values.contains(&"こんにちは"));
    assert!(values.contains(&"選択肢A\n逃げる"));
    assert!(!values.contains(&"editor only")); // event name refused
    assert!(!values.iter().any(|v| v.contains("setValue"))); // script refused
                                                             // the text command's path must be exact for the M4 write-back
    let hello = ex
        .locations
        .iter()
        .find(|(_, _, v)| v == "こんにちは")
        .unwrap();
    assert_eq!(
        hello.1,
        vec![
            Key("events".into()),
            Idx(1),
            Key("pages".into()),
            Idx(0),
            Key("list".into()),
            Idx(1),
            Key("parameters".into()),
            Idx(0)
        ]
    );
}

/// A synthetic MZ folder, just real enough for `Game::detect` and for
/// `data_files()` to see two data files. Lives in the temp dir: nothing here
/// may write anywhere near a real game.
fn temp_game(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("rpgt-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("data")).unwrap();
    std::fs::create_dir_all(dir.join("js")).unwrap();
    std::fs::write(dir.join("js/rmmz_core.js"), "// MZ core stub").unwrap();
    std::fs::write(
        dir.join("data/Map001.json"),
        serde_json::json!({"events":[null,{"pages":[{"list":[
            {"code":101,"parameters":["",0,0,0,""], "indent":0},
            {"code":401,"parameters":["こんにちは"], "indent":0}
        ]}]}]})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        dir.join("data/System.json"),
        serde_json::json!({"gameTitle":"テスト", "switches":["","","武器"]}).to_string(),
    )
    .unwrap();
    dir
}

/// The progress hook is an observer: it fires once per data file in walk
/// order, `total` is fixed before the first file is read, and the extraction
/// it runs alongside is the same one a hookless scan produces.
#[test]
fn progress_reports_each_data_file_once_and_changes_nothing() {
    let dir = temp_game("scanprog");
    let g = Game::detect(dir.to_str().unwrap()).unwrap();
    let assets = layout::assets(&g);
    let plain = extract(&g, &cfg(), &assets).unwrap();
    assert!(!plain.unique.is_empty(), "fixture must actually hold text");

    let mut steps: Vec<(usize, usize, String, usize)> = Vec::new();
    {
        let mut hook = |st: &ExtractStep| {
            steps.push((st.done, st.total, st.file.clone(), st.strings));
        };
        let scanned = extract_with_progress(&g, &cfg(), &assets, Some(&mut hook)).unwrap();
        assert_eq!(
            scanned.unique, plain.unique,
            "the hook must not change the scan"
        );
        assert_eq!(scanned.locations.len(), plain.locations.len());
    }
    let files = g.data_files();
    assert_eq!(steps.len(), files.len(), "one step per data file, no more");
    let seen: Vec<&str> = steps.iter().map(|s| s.2.as_str()).collect();
    let wanted: Vec<&str> = files.iter().map(|f| f.as_str()).collect();
    assert_eq!(seen, wanted, "every visited file, in walk order, once each");
    // `total` is known before the walk starts, so a bar can be drawn at 0%.
    assert!(steps.iter().all(|s| s.1 == files.len()), "{steps:?}");
    assert_eq!(steps.first().unwrap().0, 1);
    assert_eq!(steps.last().unwrap().0, files.len());
    // Text arrives as the files that hold it are read, never all at once.
    assert_eq!(steps.last().unwrap().3, plain.unique.len(), "{steps:?}");

    let mut cancelled_at = 0;
    let cancelled = extract_with_step(
        &g,
        &cfg(),
        &assets,
        Some(|step: &ExtractStep| {
            cancelled_at = step.done;
            anyhow::bail!("scan cancelled");
        }),
    );
    assert_eq!(
        cancelled_at, 1,
        "cancellation stops before the next data file"
    );
    assert!(matches!(cancelled, Err(e) if e.to_string() == "scan cancelled"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Scan one MZ 357 command against the `Fixture` plugin and return the
/// argument values offered for translation.
fn command_arguments(
    plugin_source: &str,
    parameters: Value,
    args: Value,
    assets: &AssetIndex,
) -> Vec<String> {
    let entry = serde_json::json!({"name":"Fixture","status":true,"parameters":parameters});
    let plugin = Plugin::fixture(plugin_source).with_parameter_names(&entry);
    let cfg = ScanCfg {
        plugins: std::sync::Arc::new(vec![(entry, Some(std::sync::Arc::new(plugin)))]),
        dispatch: plugins_meta::Dispatch {
            named: true,
            ..Default::default()
        },
        ..ScanCfg::default()
    };
    let mut ex = Extraction::new(assets);
    let params = serde_json::json!(["Fixture", "Set", "", args]);
    cfg.scan_plugin_command(
        &mut ex,
        &[],
        "Map001.json",
        0,
        357,
        params.as_array().unwrap(),
    );
    ex.unique
}

const COMMAND_SOURCE: &str = r#"/*:
 * @param Fonts
 * @type struct<Font>[]
 * @command Set
 * @arg value
 * @type string
 * @arg caption
 * @type string
 */
/*~struct~Font:
 * @param Key
 * @type string
 * @param File
 * @type string
 */
"#;

fn no_assets() -> AssetIndex {
    AssetIndex::build(std::path::Path::new("/nonexistent-game"), "")
}

#[test]
fn a_plugin_command_string_argument_that_is_an_ascii_identifier_is_refused() {
    let assets = no_assets();
    let seen = command_arguments(
        COMMAND_SOURCE,
        serde_json::json!({}),
        serde_json::json!({"value":"MainFont","caption":"A heavy door opens."}),
        &assets,
    );
    assert_eq!(seen, ["A heavy door opens."]);
}

#[test]
fn a_plugin_command_string_argument_the_plugin_parameters_reference_is_refused() {
    let assets = no_assets();
    let fonts = serde_json::json!([{"Key":"丸い文字","File":"round.woff"}]).to_string();
    let seen = command_arguments(
        COMMAND_SOURCE,
        serde_json::json!({ "Fonts": fonts }),
        serde_json::json!({"value":"丸い文字","caption":"扉がゆっくり開いた。"}),
        &assets,
    );
    assert_eq!(seen, ["扉がゆっくり開いた。"]);
}

#[test]
fn a_plugin_command_string_argument_that_starts_an_image_file_name_is_refused() {
    let root = crate::platform::tests::TestDir::new();
    let pictures = root.0.join("img/pictures");
    std::fs::create_dir_all(&pictures).unwrap();
    for name in ["숲길_01.png", "숲길_02.png"] {
        std::fs::write(pictures.join(name), "").unwrap();
    }
    let assets = AssetIndex::build(&root.0, "");
    let seen = command_arguments(
        COMMAND_SOURCE,
        serde_json::json!({}),
        serde_json::json!({"value":"숲길_","caption":"숲길에 바람이 분다."}),
        &assets,
    );
    assert_eq!(seen, ["숲길에 바람이 분다."]);
    // A display sentence that merely shares a first letter still passes.
    assert!(!crate::engine::AssetIndex::is_image_prefix(
        &assets,
        "숲길에 바람이 분다."
    ));
}

#[test]
fn walk_any_skips_50k_map_tile_data_array_without_changing_extraction() {
    let mut tiles: Vec<Value> = (0..50_000).map(|i| Value::from(i % 4096)).collect();
    // A stray string inside "data" must also never be visited.
    tiles[12_345] = Value::String("tile_should_never_be_visited".into());
    let events = serde_json::json!([
        null,
        {
            "id": 1,
            "name": "EV001",
            "pages": [{
                "list": [
                    {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "村人"]},
                    {"code": 401, "indent": 0, "parameters": ["森の奥へ進みますか？"]},
                    {"code": 102, "indent": 0, "parameters": [["進む", "戻る"], 1, 0, 2, 0]},
                    {"code": 355, "indent": 0, "parameters": ["$gameMessage.add(\"扉が開いた！\");"]},
                    {"code": 0, "indent": 0, "parameters": []}
                ]
            }]
        }
    ]);
    let map_with_tiles = serde_json::json!({
        "displayName": "静かな森",
        "width": 100,
        "height": 84,
        "data": tiles,
        "events": events,
    });
    let map_without_tiles = serde_json::json!({
        "displayName": "静かな森",
        "width": 100,
        "height": 84,
        "data": [],
        "events": events,
    });
    let assets = AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let cfg = ScanCfg::default();

    WALK_VISITS.with(|c| c.set(0));
    let mut ex_tiles = Extraction::new(&assets);
    walk_any(
        &mut ex_tiles,
        &map_with_tiles,
        &mut Vec::new(),
        "Map001.json",
        "MZ",
        &cfg,
    );
    let visits_with_tiles = WALK_VISITS.with(|c| c.get());

    let mut ex_empty = Extraction::new(&assets);
    walk_any(
        &mut ex_empty,
        &map_without_tiles,
        &mut Vec::new(),
        "Map001.json",
        "MZ",
        &cfg,
    );

    assert!(
        visits_with_tiles < 200,
        "walk_any must visit 0 elements of Map*.json data (visited {visits_with_tiles})"
    );
    assert_eq!(ex_tiles.unique, ex_empty.unique);
    assert_eq!(ex_tiles.locations, ex_empty.locations);
    assert_eq!(ex_tiles.script_lits.len(), ex_empty.script_lits.len());
    assert_eq!(
        ex_tiles.unique,
        [
            "静かな森",
            "村人",
            "森の奥へ進みますか？",
            "進む",
            "戻る",
            "扉が開いた！"
        ]
    );
}
