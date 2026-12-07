//! Run the real scanner and injector with synthetic games and offline caches.

use rpgt::{codes, flow, lang, rpgmaker, scriptcheck};
use rpgt_test_support::pin;
use serde_json::{json, Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("rpgt-matrix-{}-{name}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn command(home: &Path, subcommand: &str, original: &Path) -> String {
    pin::copy_mode(home);
    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .arg(subcommand)
        .arg(original)
        .env("RPGMRT_HOME", home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn put_cache(home: &Path, src: &str, tgt: &str, entries: &[(&str, &str)]) {
    let data: Map<String, Value> = entries
        .iter()
        .map(|(source, target)| (rpgmaker::text_key(source), json!(target)))
        .collect();
    write(
        &home.join("cache").join(lang::cache_file_name(src, tgt)),
        &serde_json::to_string(&data).unwrap(),
    );
    write(
        &home.join("config.json"),
        &json!({"source_language": src, "target_language": tgt}).to_string(),
    );
}

fn game_map(list: Value) -> Value {
    json!({"events": [null, {"pages": [{"list": list}]}]})
}

fn commands(map: &Value) -> &[Value] {
    map.pointer("/events/1/pages/0/list")
        .unwrap()
        .as_array()
        .unwrap()
}

#[test]
fn scan_and_inject_in_both_script_directions_and_within_latin() {
    for (number, (src, tgt, original, translated)) in [
        (
            "Japanese",
            "English",
            "灯台を探すなら%1から%2へ向かってください。",
            "For the lighthouse, start at %2 and head away from %1.",
        ),
        (
            "한국어",
            "English",
            "%1에서 출발해 %2 옆의 언덕으로 가세요.",
            "Go toward the hill beside %2 from %1.",
        ),
        (
            "简体中文",
            "English",
            "请从%1出发，去%2附近找灯塔。",
            "Find the lighthouse near %2 after leaving %1.",
        ),
        (
            "English",
            "español",
            "Follow the lantern from %1 toward %2.",
            "Hacia %2, sigue el farol desde %1.",
        ),
        (
            "English",
            "日本語",
            "Leave the lantern at %1 before returning to %2.",
            "%2に戻る前に、ランタンを%1に置いてください。",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        assert!(
            scriptcheck::translation_ok(original, translated, src, tgt),
            "{src} → {tgt}"
        );
        assert!(
            !scriptcheck::translation_ok(original, original, src, tgt),
            "{src} → {tgt}"
        );
        assert!(!scriptcheck::translation_ok(
            original,
            &translated.replace("%2", "%1"),
            src,
            tgt
        ));
        let (_, tokens) = codes::mask_codes(original);
        assert_eq!(
            codes::unmask(
                &translated.replace("%2", "§2§").replace("%1", "§1§"),
                &tokens
            )
            .as_deref(),
            Some(translated)
        );

        let scratch = Scratch::new(&number.to_string());
        let game = scratch.0.join("Beacon");
        let home = scratch.0.join("home");
        let map = Path::new("data/Map001.json");
        let data = game_map(json!([{"code": 401, "parameters": [original]}])).to_string();
        write(&game.join(map), &data);
        write(&game.join("js/rmmz_objects.js"), "// fixture");
        put_cache(&home, src, tgt, &[(original, translated)]);
        assert!(command(&home, "scan", &game).contains("1 total, 1 unique"));
        assert!(command(&home, "inject", &game).contains("Applied 1 string(s)"));
        let path = home
            .join(format!("games/Beacon.{}", lang::canonical_lang_key(tgt)))
            .join(map);
        let first = fs::read_to_string(&path).unwrap();
        let copied: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(commands(&copied)[0]["parameters"][0], translated);
        command(&home, "inject", &game);
        assert_eq!(fs::read_to_string(path).unwrap(), first);
        assert_eq!(fs::read_to_string(game.join(map)).unwrap(), data);
    }
}

#[test]
fn latin_plugin_text_and_script_clashes_use_the_same_safety_rules() {
    let scratch = Scratch::new("latin-plugin");
    let game = scratch.0.join("Clocktower");
    let home = scratch.0.join("home");
    let label = "Please enter the clocktower.";
    let mode = "Automatic";
    let item = "Copper Lantern";
    let script = "if (name === 'Copper Lantern') { openDoor(); }";
    let message = "Wait--what?";
    let display_script = "$gameMessage.add('The lamp is lit.');";
    let map = Path::new("data/Map001.json");
    write(
        &game.join(map),
        &game_map(json!([
            {"code": 355, "parameters": [script]},
            {"code": 355, "parameters": [display_script]},
            {"code": 401, "parameters": [message]}
        ]))
        .to_string(),
    );
    write(
        &game.join("data/Items.json"),
        &json!([null, {"name": item}]).to_string(),
    );
    write(&game.join("js/rmmz_objects.js"), "// fixture");
    write(&game.join("js/plugins/Clock.js"),
        "/*:\n * @param label\n * @type string\n * @param mode\n * @type select\n * @option Automatic\n */\nthis.addCommand(parameters.label, 'enter');");
    write(
        &game.join("js/plugins.js"),
        &format!(
            "var $plugins = {};",
            json!([
                {"name": "Clock", "status": true, "description": "", "parameters": {"label": label, "mode": mode}}
            ])
        ),
    );
    put_cache(
        &home,
        "English",
        "Spanish",
        &[
            (label, "Por favor, entra en la torre del reloj."),
            (item, "Farol de cobre"),
            (mode, "Automático"),
            (message, "Espera, ¿qué?"),
            ("The lamp is lit.", "La lámpara está encendida."),
        ],
    );

    let scan = command(&home, "scan", &game);
    assert!(scan.contains("2 total, 4 unique"), "{scan}");
    assert!(
        scan.contains("1 machine plugin params, 1 script-referenced values refused"),
        "{scan}"
    );
    assert!(
        scan.contains("2 seen, 1 a display sink takes, 1 refused"),
        "{scan}"
    );
    assert!(command(&home, "inject", &game)
        .contains("Applied 2 string(s) and 1 Script-command literal(s)"));
    let copied = home.join("games/Clocktower.spanish");
    assert!(fs::read_to_string(copied.join("data/Items.json"))
        .unwrap()
        .contains(item));
    let plugins = fs::read_to_string(copied.join("js/plugins.js")).unwrap();
    assert!(plugins.contains("Por favor, entra en la torre del reloj."));
    assert!(plugins.contains(mode));
    let model: Value =
        serde_json::from_str(&fs::read_to_string(copied.join(map)).unwrap()).unwrap();
    assert_eq!(commands(&model)[0]["parameters"][0], script);
    assert_eq!(
        commands(&model)[1]["parameters"][0],
        "$gameMessage.add('La lámpara está encendida.');"
    );
    assert_eq!(commands(&model)[2]["parameters"][0], "Espera, ¿qué?");
}

/// Database names that value-only scripts
/// compare stay in the source language on disk, so the comparison keeps
/// matching, and reach the screen through an exact backstop row instead.
#[test]
fn value_scripts_keep_compared_database_names_and_backstop_them() {
    let scratch = Scratch::new("value-scripts");
    let game = scratch.0.join("Keyring");
    let home = scratch.0.join("home");
    let map = Path::new("data/Map001.json");
    let branch = "$dataItems[1].name=='Brass Key'";
    let route = "if ($dataWeapons[1].name === 'Iron Saw') this.setDirection(2);";
    let operand = "$dataArmors[1].name == 'Tin Cap' ? 1 : 0";
    let formula = "b.name() === 'Slime King' ? 1 : a.atk * 4";
    write(
        &game.join(map),
        &game_map(json!([
            {"code": 111, "parameters": [12, branch]},
            {"code": 401, "parameters": ["The door is locked tight."]},
            {"code": 122, "parameters": [3, 3, 0, 4, operand]},
            {"code": 205, "parameters": [-1, {"list": [
                {"code": 45, "parameters": [route]},
                {"code": 0, "parameters": []}
            ], "repeat": false, "skippable": false, "wait": true}]},
            {"code": 505, "parameters": [{"code": 45, "parameters": [route]}]}
        ]))
        .to_string(),
    );
    write(
        &game.join("data/Items.json"),
        &json!([null, {"name": "Brass Key"}, {"name": "Bronze Bell"}]).to_string(),
    );
    write(
        &game.join("data/Weapons.json"),
        &json!([null, {"name": "Iron Saw"}]).to_string(),
    );
    write(
        &game.join("data/Armors.json"),
        &json!([null, {"name": "Tin Cap"}]).to_string(),
    );
    write(
        &game.join("data/Enemies.json"),
        &json!([null, {"name": "Slime King"}]).to_string(),
    );
    write(
        &game.join("data/Skills.json"),
        &json!([null, {"name": "Crush", "damage": {"formula": formula}}]).to_string(),
    );
    write(&game.join("js/rpg_core.js"), "// MV core stub");
    write(&game.join("js/rpg_objects.js"), "// fixture");
    write(&game.join("js/plugins.js"), "var $plugins = [];");
    put_cache(
        &home,
        "English",
        "Spanish",
        &[
            ("Brass Key", "Llave de latón"),
            ("Bronze Bell", "Campana de bronce"),
            ("Iron Saw", "Sierra de hierro"),
            ("Tin Cap", "Gorra de estaño"),
            ("Slime King", "Rey Limo"),
            ("Crush", "Aplastar"),
            ("The door is locked tight.", "La puerta está bien cerrada."),
        ],
    );
    command(&home, "scan", &game);
    command(&home, "inject", &game);
    let copied = home.join("games/Keyring.spanish");
    let read = |file: &str| -> Value {
        serde_json::from_str(&fs::read_to_string(copied.join("data").join(file)).unwrap()).unwrap()
    };
    // The compared names keep their source spelling; the others translate.
    assert_eq!(read("Items.json")[1]["name"], "Brass Key");
    assert_eq!(read("Items.json")[2]["name"], "Campana de bronce");
    assert_eq!(read("Weapons.json")[1]["name"], "Iron Saw");
    assert_eq!(read("Armors.json")[1]["name"], "Tin Cap");
    assert_eq!(read("Enemies.json")[1]["name"], "Slime King");
    assert_eq!(read("Skills.json")[1]["name"], "Aplastar");
    let model = read("Map001.json");
    assert_eq!(commands(&model)[0]["parameters"][1], branch);
    assert_eq!(
        commands(&model)[1]["parameters"][0],
        "La puerta está bien cerrada."
    );
    // Each kept name still draws translated, through an exact backstop row.
    let plugins = fs::read_to_string(copied.join("js/plugins.js")).unwrap();
    let entries: Vec<Value> = serde_json::from_str(
        plugins
            .trim()
            .trim_start_matches("var $plugins =")
            .trim_end_matches(';')
            .trim(),
    )
    .unwrap();
    let fit = entries
        .iter()
        .find(|entry| entry["name"] == "TranslatorTextFit")
        .expect("TextFit installed for the backstop");
    let table: Value =
        serde_json::from_str(fit["parameters"]["backstop"].as_str().unwrap()).unwrap();
    for (source, answer) in [
        ("Brass Key", "Llave de latón"),
        ("Iron Saw", "Sierra de hierro"),
        ("Tin Cap", "Gorra de estaño"),
        ("Slime King", "Rey Limo"),
    ] {
        assert!(
            table["exact"]
                .as_array()
                .unwrap()
                .contains(&json!([source, answer])),
            "{source}: {table}"
        );
    }
    // Re-injecting changes nothing.
    let before = fs::read_to_string(copied.join("data/Items.json")).unwrap();
    command(&home, "inject", &game);
    assert_eq!(
        fs::read_to_string(copied.join("data/Items.json")).unwrap(),
        before
    );
}

/// A CSS font-family list in a plugin
/// parameter is a lookup, not text. Translating it names no installed font.
#[test]
fn font_family_lists_in_plugin_parameters_are_never_offered() {
    // The doc's repro: one untyped parameter, no plugin source.
    let scratch = Scratch::new("font-lists");
    let game = scratch.0.join("Fonts");
    let home = scratch.0.join("home");
    write(&game.join("data/Map001.json"), "{}");
    write(&game.join("js/rpg_core.js"), "// MV core stub");
    write(&game.join("js/rpg_objects.js"), "// fixture");
    write(
        &game.join("js/plugins.js"),
        &format!(
            "var $plugins = {};",
            json!([{"name": "Core", "status": true, "description": "",
                "parameters": {"Chinese Font": "SimHei, Heiti TC, sans-serif"}}])
        ),
    );
    put_cache(&home, "English", "Spanish", &[]);
    let scan = command(&home, "scan", &game);
    assert!(scan.contains("0 total, 0 unique"), "{scan}");

    // Typed and untyped parameters: names from the game's CSS and `fonts/`
    // folder, a stack ending in a generic family, and a `Font Name …` key.
    write(
        &game.join("fonts/gamefont.css"),
        "@font-face { font-family: 'Lantern Sans'; src: url('Lantern.ttf'); }",
    );
    write(&game.join("fonts/Harbor Serif.ttf"), "");
    write(
        &game.join("js/plugins/Typed.js"),
        "/*:\n * @param heading\n * @type string\n * @param body face\n * @type string\n * @param caption\n * @type string\n */\nthis.drawText(parameters.caption);",
    );
    write(
        &game.join("js/plugins.js"),
        &format!(
            "var $plugins = {};",
            json!([
                {"name": "Core", "status": true, "description": "",
                    "parameters": {"Chinese Font": "SimHei, Heiti TC, sans-serif",
                        "Font Name CH": "Microsoft YaHei, Heiti TC",
                        "Hint": "Press the bell to ring it."}},
                {"name": "Typed", "status": true, "description": "",
                    "parameters": {"heading": "\"Lantern Sans\", Harbor Serif",
                        "body face": "Georgia, Times New Roman, serif",
                        "caption": "Tea, coffee, or water"}}
            ])
        ),
    );
    put_cache(
        &home,
        "English",
        "Spanish",
        &[
            (
                "Press the bell to ring it.",
                "Pulsa la campana para tocarla.",
            ),
            ("Tea, coffee, or water", "Té, café o agua"),
        ],
    );
    let scan = command(&home, "scan", &game);
    assert!(scan.contains("2 total, 2 unique"), "{scan}");
    command(&home, "inject", &game);
    let plugins = fs::read_to_string(home.join("games/Fonts.spanish/js/plugins.js")).unwrap();
    for kept in [
        "SimHei, Heiti TC, sans-serif",
        "Microsoft YaHei, Heiti TC",
        "Georgia, Times New Roman, serif",
        "Harbor Serif",
    ] {
        assert!(plugins.contains(kept), "{kept}: {plugins}");
    }
    assert!(plugins.contains("Pulsa la campana para tocarla."));
    assert!(plugins.contains("Té, café o agua"));
}

#[test]
fn language_evidence_handles_mixed_text_names_numbers_and_han_variants() {
    use scriptcheck::{completeness, translation_ok};

    let french = "Le gardien de la forêt connaît le chemin qui mène au village.";
    assert!(!translation_ok(french, french, "français", "deutsch"));
    assert!(translation_ok(
        french,
        "Der Wächter des Waldes kennt den Weg zum Dorf.",
        "français",
        "deutsch"
    ));
    assert_eq!(
        completeness(
            "Cierra bien la puerta. Wait here until the guard returns.",
            "en",
            "es"
        ),
        "partial"
    );
    assert_eq!(
        completeness(
            "Acércate a la mesa. 여기에서 조금 기다려 주세요.",
            "ko",
            "es"
        ),
        "partial"
    );
    assert_eq!(
        completeness("橋を渡る前に please wait here for the guard", "en", "ja"),
        "partial"
    );
    assert_eq!(completeness("Ada", "en", "es"), "unknown");
    assert!(translation_ok("Ada", "Ada", "en", "ja"));
    assert!(translation_ok("Althéa", "Althéa", "fr", "de"));
    assert!(translation_ok("1,500", "1.500", "en", "es"));
    assert!(!translation_ok("Wait for the guard.", "", "en", "es"));
    assert!(!translation_ok(
        "请关上这扇门。",
        "请关上这扇门。",
        "zh-Hans",
        "zh-Hant"
    ));
    assert!(!translation_ok(
        "請關上這扇門。",
        "請關上這扇門。",
        "zh-Hant",
        "zh-Hans"
    ));
    assert!(translation_ok(
        "请关上这扇门。",
        "請關上這扇門。",
        "zh-Hans",
        "zh-Hant"
    ));
    assert!(translation_ok(
        "請關上這扇門。",
        "请关上这扇门。",
        "zh-Hant",
        "zh-Hans"
    ));
    assert!(translation_ok("山水", "山水", "zh-Hant", "zh-Hans"));
}

#[test]
fn unset_source_language_requests_auto_detection() {
    assert_eq!(
        flow::source_language(&rpgt::config::Settings::default(), None),
        ""
    );
    let cfg = serde_json::from_value(json!({"source_language": "  auto  "})).unwrap();
    assert_eq!(flow::source_language(&cfg, None), "");
    assert_eq!(flow::source_language(&cfg, Some("ภาษาไทย")), "ภาษาไทย");
}

#[test]
fn identifier_shaped_plugin_options_are_refused_even_when_named_like_text() {
    let scratch = Scratch::new("plugin-options");
    let game = scratch.0.join("Options");
    let home = scratch.0.join("home");
    let denied = [
        "TowerFont",
        "png",
        "Backdrop4",
        "Sparks6",
        "Card_1",
        "Scene_Porch,Scene_Loft,Scene_Tower",
        "chimeA,91,99",
        "tap,71,121",
        "RippleMap",
        "Sparks",
        "Branch",
        "Glare",
        "Screen Effects",
        "auto",
        "off",
        "start",
        "reset",
        "zoom",
        "duration",
        "Middle",
        "_back",
        "f",
        "pa",
    ];
    let mut params: Map<String, Value> = denied
        .iter()
        .enumerate()
        .map(|(i, value)| (format!("Option{i}"), json!(value)))
        .collect();
    params.insert("caption".into(), json!("Press any key to continue"));
    params.insert("shortLabel".into(), json!("Proceed"));
    params.insert("commentOnly".into(), json!("Keep"));
    params.insert("multiUse".into(), json!("Switch"));
    write(&game.join("data/Map001.json"), "{}");
    write(&game.join("js/rmmz_objects.js"), "// fixture");
    write(
        &game.join("js/plugins/Options.js"),
        r#"/*:
 * @param caption
 * @type multiline_string
 * @param shortLabel
 * @param commentOnly
 * @param multiUse
 */
$gameMessage.add(parameters.shortLabel);
// $gameMessage.add(parameters.commentOnly);
$gameMessage.add(parameters.multiUse);
configure(parameters.multiUse);
"#,
    );
    write(
        &game.join("js/plugins.js"),
        &format!(
            "var $plugins = {};",
            json!([
                {"name": "Options", "status": true, "parameters": params}
            ])
        ),
    );
    let mut entries = denied
        .iter()
        .map(|s| (*s, "Valor traducido"))
        .collect::<Vec<_>>();
    entries.extend([
        (
            "Press any key to continue",
            "Pulsa una tecla para continuar",
        ),
        ("Proceed", "Continuar"),
        ("Keep", "Conservar"),
        ("Switch", "Cambiar"),
    ]);
    put_cache(&home, "en", "es", &entries);
    let scan = command(&home, "scan", &game);
    assert!(scan.contains("1 total, 1 unique"), "{scan}");
    assert!(scan.contains("26 machine plugin params"), "{scan}");
    let inject = command(&home, "inject", &game);
    assert!(inject.contains("Applied 1 string(s)"), "{inject}");
    let output = fs::read_to_string(home.join("games/Options.spanish/js/plugins.js")).unwrap();
    // The plugin's own parameters are what must stay untouched. A lookahead
    // backstop row may name a cached value; it only replaces a whole
    // drawn line and never the parameter.
    let entries: Value = serde_json::from_str(
        output
            .split_once('=')
            .unwrap()
            .1
            .trim()
            .trim_end_matches(';'),
    )
    .unwrap();
    let output = entries
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["name"] == "Options")
        .unwrap()["parameters"]
        .to_string();
    for text in denied.into_iter().chain([
        "Keep",
        "Switch",
        "Pulsa una tecla para continuar",
        "Proceed",
    ]) {
        assert!(output.contains(text), "missing {text}: {output}");
    }
    assert!(!output.contains("Valor traducido"));
    assert!(!output.contains("Continuar"));
}

#[test]
fn han_headings_and_retained_names_pass_quality_checks_and_inject() {
    use scriptcheck::{completeness, translation_ok};
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "zh",
            "ja",
            &[
                "上級回復薬",
                "戦闘開始",
                "装備変更",
                "魔法防御",
                "東京駅前広場",
            ],
        ),
        ("ja", "zh-Hant", &["台灣", "台北車站"]),
        (
            "en",
            "es",
            &[
                "Mike: ¡Corre!",
                "Bob, Tom y Jerry.",
                "¿Jack? Jack Sparrow.",
                "El Doctor Robert Smith",
                "Dark Knight",
                "Gold Saucer",
            ],
        ),
        ("en", "ja", &["Dark Knightが現れた！"]),
    ];
    for (i, &(src, tgt, answers)) in cases.iter().enumerate() {
        let scratch = Scratch::new(&format!("quality-{i}"));
        let game = scratch.0.join("Fixture");
        let home = scratch.0.join("home");
        let file = "data/Map001.json";
        let sources = (0..answers.len())
            .map(|j| format!("Synthetic original line number {j}."))
            .collect::<Vec<_>>();
        let entries = sources
            .iter()
            .map(String::as_str)
            .zip(answers.iter().copied())
            .collect::<Vec<_>>();
        for (source, answer) in &entries {
            let verdict = completeness(answer, src, tgt);
            if src == "zh" {
                assert_eq!(verdict, "unknown", "{answer}");
            }
            assert!(
                translation_ok(source, answer, src, tgt),
                "{src}->{tgt} {answer}: {verdict}"
            );
        }
        let list = entries
            .iter()
            .map(|(source, _)| json!({"code": 401, "parameters": [source]}))
            .collect();
        // Include a deliberately wrong-language legacy answer to prove the writer
        // is guarded by structural validation, not by the language classifier.
        let mut list: Vec<Value> = list;
        if src == "en" && tgt == "es" {
            let legacy = "An old line from the journal.";
            let wrong = "This entry still uses the same language as the original.";
            assert!(!translation_ok(legacy, wrong, src, tgt));
            list.push(json!({"code":401,"parameters":[legacy]}));
            let mut entries = entries.clone();
            entries.push((legacy, wrong));
            put_cache(&home, src, tgt, &entries);
        } else {
            put_cache(&home, src, tgt, &entries);
        }
        write(&game.join(file), &game_map(json!(list)).to_string());
        write(&game.join("js/rmmz_objects.js"), "// fixture");
        let output = command(&home, "inject", &game);
        assert!(
            output.contains(&format!("Applied {} string(s)", list.len())),
            "{output}"
        );
        let map: Value = serde_json::from_str(
            &fs::read_to_string(
                home.join(format!("games/Fixture.{}", lang::canonical_lang_key(tgt)))
                    .join(file),
            )
            .unwrap(),
        )
        .unwrap();
        for (j, answer) in answers.iter().enumerate() {
            assert_eq!(commands(&map)[j]["parameters"][0], *answer);
        }
    }
}

#[test]
fn audio_asset_names_do_not_silence_menu_words_or_map_names() {
    let scratch = Scratch::new("asset-vs-menu");
    let game = scratch.0.join("Shelf");
    let home = scratch.0.join("home");
    let script =
        "$gameSystem.saveBgm(); AudioManager.playSe({name:'Save',volume:65,pitch:102,pan:0});";
    let file = "data/Map001.json";
    write(
        &game.join(file),
        &game_map(json!([
            {"code":355, "parameters":[script]}, {"code":401,"parameters":["Save"]}
        ]))
        .to_string(),
    );
    write(&game.join("js/rmmz_objects.js"), "// fixture");
    write(
        &game.join("data/MapInfos.json"),
        &json!([null, {"name":"North_Tower"}]).to_string(),
    );
    put_cache(
        &home,
        "en",
        "es",
        &[("Save", "Guardar"), ("North_Tower", "Torre del Norte")],
    );
    let out = command(&home, "inject", &game);
    assert!(out.contains("Applied 2 string(s)"), "{out}");
    let wd = home.join("games/Shelf.spanish");
    let game: Value = serde_json::from_str(&fs::read_to_string(wd.join(file)).unwrap()).unwrap();
    assert_eq!(commands(&game)[0]["parameters"][0], script);
    assert_eq!(commands(&game)[1]["parameters"][0], "Guardar");
    let names: Value =
        serde_json::from_str(&fs::read_to_string(wd.join("data/MapInfos.json")).unwrap()).unwrap();
    assert_eq!(names[1]["name"], "Torre del Norte");
}

#[test]
fn plugin_annotations_traverse_editor_encodings_and_ignore_disabled_plugins() {
    let tmp = Scratch::new("annotated-parameters");
    let home = tmp.0.join("home");
    let game = tmp.0.join("Titles");
    write(
        &home.join("config.json"),
        r#"{"source_language":"English","target_language":"Spanish"}"#,
    );
    write(&game.join("js/rmmz_objects.js"), "// fixture");
    write(&game.join("data/Map001.json"), "{}");
    write(
        &game.join("js/plugins/Titles.js"),
        r#"/*:
 * @param titles
 * @text Chapter titles
 * @desc Display titles and options
 * @type struct<Chapter>[]
 * @default []
 * @param triggerButton
 * @type combo[]
 * @option Right click
 * @param binding
 * @text Key binding
 * @type string
 * @param enabled
 * @type boolean
 * @param untyped
 * @desc A display label
 * @param file
 * @type file
 * @param location
 * @type select
 * @option Upper left
 * @value Upper left
 */
/*~struct~Chapter:
 * @param title
 * @type string
 * @param note
 * @type note
 * @param scenes
 * @type string[]
 * @param asset
 * @type file
 * @param count
 * @type number
 * @param condition
 * @type string
 */
$gameMessage.add(parameters.untyped);
eval(settings.condition);
"#,
    );
    let chapter = json!({
        "title": "Opening chapter", "note": json!("A hidden letter.\n").to_string(),
        "scenes": json!(["Early morning","夕暮れ"]).to_string(),
        "asset": "A fantasy landmark", "count": "One hundred",
        "condition": "CheckStoryState"
    });
    let plugin_list = json!([
        {"name":"Titles","status":true,"parameters":{
            "titles": json!([chapter.to_string()]).to_string(),
            "triggerButton":"Right click", "binding":"Control arrow", "enabled":"On",
            "untyped":"Start the story", "file":"A sample voice", "location":"Upper left",
            "unlisted":"This must stay here."
        }},
        {"name":"Disabled","status":false,"parameters":{"label":"This stays disabled."}}
    ]);
    write(
        &game.join("js/plugins.js"),
        &format!("var $plugins = {plugin_list};"),
    );
    put_cache(
        &home,
        "en",
        "es",
        &[
            ("Opening chapter", "Prólogo"),
            ("A hidden letter.\n", "Una carta oculta."),
            ("Early morning", "Mañana"),
            ("夕暮れ", "Atardecer"),
            ("Start the story", "Comenzar"),
            ("Right click", "Clic derecho"),
            ("Control arrow", "Flecha de control"),
            ("On", "Activado"),
            ("A sample voice", "Una voz de ejemplo"),
            ("Upper left", "Arriba a la izquierda"),
            ("A fantasy landmark", "Un monumento fantástico"),
            ("One hundred", "Cien"),
            ("CheckStoryState", "Comprueba la historia"),
            ("This must stay here.", "No debería quedarse."),
            ("This stays disabled.", "Esto se queda desactivado."),
        ],
    );
    let scan = command(&home, "scan", &game);
    assert!(
        scan.contains("Annotated plugin parameters: 2 accepted, 6 refused"),
        "{scan}"
    );
    command(&home, "inject", &game);
    let path = home.join("games/Titles.spanish/js/plugins.js");
    let first = fs::read_to_string(&path).unwrap();
    let body: Value = serde_json::from_str(
        first
            .split_once('=')
            .unwrap()
            .1
            .trim()
            .trim_end_matches(';'),
    )
    .unwrap();
    assert_eq!(body[0]["name"], "RPGMrtBootGuard");
    let new_chapters: Vec<String> =
        serde_json::from_str(body[1]["parameters"]["titles"].as_str().unwrap()).unwrap();
    let item: Value = serde_json::from_str(&new_chapters[0]).unwrap();
    assert_eq!(item["title"], "Prólogo");
    assert_eq!(item["note"], json!("Una carta oculta.\n").to_string());
    assert_eq!(
        serde_json::from_str::<Value>(item["scenes"].as_str().unwrap()).unwrap(),
        json!(["Mañana", "Atardecer"])
    );
    assert_eq!(item["asset"], chapter["asset"]);
    assert_eq!(item["count"], chapter["count"]);
    assert_eq!(item["condition"], chapter["condition"]);
    for key in [
        "triggerButton",
        "binding",
        "enabled",
        "file",
        "location",
        "unlisted",
    ] {
        assert_eq!(
            body[1]["parameters"][key],
            plugin_list[0]["parameters"][key]
        );
    }
    assert_eq!(body[1]["parameters"]["untyped"], "Comenzar");
    assert_eq!(body[2]["parameters"], plugin_list[1]["parameters"]);
    command(&home, "inject", &game);
    assert_eq!(fs::read_to_string(path).unwrap(), first);
}

#[test]
fn plugin_command_lookup_keys_and_picture_prefixes_are_never_written() {
    // Modelled on two measured releases: a font command whose argument is a
    // key registered in the plugin's own parameters, and a picture command
    // whose argument is a prefix matched against img/pictures file names.
    let tmp = Scratch::new("command-lookup-keys");
    let home = tmp.0.join("home");
    let game = tmp.0.join("Lookups");
    write(
        &game.join("js/rmmz_objects.js"),
        r#"
Game_Interpreter.prototype.command357 = function(params) {
    PluginManager.callCommand(this, params[0], params[1], params[3]);
    return true;
};
"#,
    );
    write(
        &game.join("js/plugins/FontSwap.js"),
        r#"/*:
 * @param Fonts
 * @type struct<Font>[]
 * @command Use
 * @arg font
 * @type string
 */
/*~struct~Font:
 * @param Key
 * @type string
 * @param File
 * @type string
 */
const fonts = {};
for (const row of JSON.parse(PluginManager.parameters("FontSwap").Fonts)) {
    const font = JSON.parse(row);
    fonts[font.Key] = font.File;
}
PluginManager.registerCommand("FontSwap", "Use", function(args) {
    $gameSystem.fontFace = fonts[args.font];
});
"#,
    );
    write(
        &game.join("js/plugins/PictureSet.js"),
        r#"/*:
 * @command Show
 * @arg prefix
 * @type string
 * @arg caption
 * @type string
 */
PluginManager.registerCommand("PictureSet", "Show", function(args) {
    $gameMessage.add(args.caption);
    this.showSet(args.prefix);
});
"#,
    );
    let fonts = json!([
        json!({"Key":"HeadingFont","File":"heading.woff"}).to_string(),
        json!({"Key":"丸文字","File":"round.woff"}).to_string(),
    ])
    .to_string();
    write(
        &game.join("js/plugins.js"),
        &format!(
            "var $plugins = {};",
            json!([
                {"name":"FontSwap","status":true,"parameters":{"Fonts":fonts}},
                {"name":"PictureSet","status":true,"parameters":{}},
            ])
        ),
    );
    for name in ["夜の森_1.png", "夜の森_2.png"] {
        write(&game.join("img/pictures").join(name), "");
    }
    let map = game_map(json!([
        {"code":357,"parameters":["FontSwap","Use","",{"font":"HeadingFont"}]},
        {"code":357,"parameters":["FontSwap","Use","",{"font":"丸文字"}]},
        {"code":357,"parameters":["PictureSet","Show","",{"prefix":"夜の森_","caption":"森の奥で灯りが揺れた。"}]},
    ]));
    write(&game.join("data/Map001.json"), &map.to_string());
    put_cache(
        &home,
        "Japanese",
        "English",
        &[
            ("HeadingFont", "Heading font"),
            ("丸文字", "Round letters"),
            ("夜の森_", "Night forest_"),
            (
                "森の奥で灯りが揺れた。",
                "A light flickered deep in the forest.",
            ),
        ],
    );
    command(&home, "scan", &game);
    command(&home, "inject", &game);
    let working = home.join("games/Lookups.english/data/Map001.json");
    let first = fs::read_to_string(&working).unwrap();
    let seen: Value = serde_json::from_str(&first).unwrap();
    let list = commands(&seen);
    assert_eq!(
        list[0]["parameters"],
        map.pointer("/events/1/pages/0/list/0/parameters")
            .unwrap()
            .clone()
    );
    assert_eq!(list[1]["parameters"][3]["font"], "丸文字");
    assert_eq!(list[2]["parameters"][3]["prefix"], "夜の森_");
    assert_eq!(
        list[2]["parameters"][3]["caption"],
        "A light flickered deep in the forest."
    );
    command(&home, "inject", &game);
    assert_eq!(fs::read_to_string(&working).unwrap(), first);
}

#[test]
fn plugin_dispatch_and_actor_edits_touch_only_the_text_arguments() {
    let tmp = Scratch::new("actor-and-plugin-commands");
    let home = tmp.0.join("home");
    let game = tmp.0.join("Commands");
    write(
        &home.join("config.json"),
        r#"{"source_language":"English","target_language":"Spanish"}"#,
    );
    write(
        &game.join("js/rmmz_objects.js"),
        r#"
Game_Interpreter.prototype.command356 = function(params) {
    const args = params[0].split(" ");
    const command = args.shift();
    this.pluginCommand(command, args);
    return true;
};
Game_Interpreter.prototype.command357 = function(params) {
    PluginManager.callCommand(this, params[0], params[1], params[3]);
    return true;
};
"#,
    );
    write(
        &game.join("js/plugins/Show.js"),
        r#"/*:
 * @command Speak
 * @arg who
 * @type string
 * @arg when
 * @type select
 * @option Automatic
 * @arg body
 * @type multiline_string
 * @arg title
 * @command Unverified
 * @arg token
 * @type string
 */
Game_Interpreter.prototype.pluginCommand = function(command, args) {
    if (command === "Speak") {
        $gameMessage.add(args[0]);
        $gameMessage.add(args[2]);
    }
};
PluginManager.registerCommand("Show", "Speak", function(args) {
    $gameMessage.add(args.title);
});
"#,
    );
    write(
        &game.join("js/plugins.js"),
        r#"var $plugins = [{"name":"Show","status":true,"parameters":{}}];"#,
    );
    let map = game_map(json!([
        {"code":356,"parameters":["Speak Raven Automatic Fiction"]},
        {"code":357,"parameters":["Show","Speak","Editor label",{"who":"Raven","when":"Automatic","body":"Look at the stars.","title":"Good morning"}]},
        {"code":657,"parameters":["Editor: Look at the stars."]},
        {"code":357,"parameters":["Other","Speak","Editor label",{"who":"Raven"}]},
        {"code":320,"parameters":[2,"Raven","Unused"]},
        {"code":324,"parameters":[2,"Sea Wind"]},
        {"code":325,"parameters":[2,"She watches the sea."]},
        {"code":356,"parameters":["Unverified Raven"]},
    ]));
    write(&game.join("data/Map001.json"), &map.to_string());
    write(
        &game.join("data/Actors.json"),
        &json!([null,{"name":"Raven"}]).to_string(),
    );
    put_cache(
        &home,
        "en",
        "es",
        &[
            ("Raven", "Cuervo"),
            ("Automatic", "Automático"),
            ("Fiction", "Una ficción"),
            ("Good morning", "Buenos días"),
            ("Look at the stars.", "Mira las estrellas."),
            ("Sea Wind", "Viento marino"),
            ("She watches the sea.", "Ella mira el mar."),
            ("Unused", "Sin usar"),
            ("Editor label", "Etiqueta del editor"),
        ],
    );
    let scan = command(&home, "scan", &game);
    assert!(
        scan.contains("4 plugin command arguments, 3 actor changes"),
        "{scan}"
    );
    let inject = command(&home, "inject", &game);
    assert!(inject.contains("refused 1 cached value(s)"), "{inject}");
    let working = home.join("games/Commands.spanish/data");
    let first = fs::read_to_string(working.join("Map001.json")).unwrap();
    let seen: Value = serde_json::from_str(&first).unwrap();
    let list = &seen["events"][1]["pages"][0]["list"];
    assert_eq!(list[0]["parameters"][0], "Speak Cuervo Automatic Fiction");
    assert_eq!(
        list[1]["parameters"],
        // A typed 357 string that is an ASCII identifier may be a lookup key,
        // so `who` is refused the same way a plugins.js identifier is.
        json!(["Show","Speak","Editor label",{
            "who":"Raven","when":"Automatic","body":"Mira las estrellas.","title":"Buenos días"
        }])
    );
    assert_eq!(list[2]["parameters"][0], "Editor: Look at the stars.");
    assert_eq!(list[3]["parameters"][3]["who"], "Raven");
    assert_eq!(list[4]["parameters"], json!([2, "Cuervo", "Unused"]));
    assert_eq!(list[5]["parameters"], json!([2, "Viento marino"]));
    assert_eq!(list[6]["parameters"], json!([2, "Ella mira el mar."]));
    assert_eq!(list[7]["parameters"][0], "Unverified Raven");
    let actors: Value =
        serde_json::from_str(&fs::read_to_string(working.join("Actors.json")).unwrap()).unwrap();
    assert_eq!(actors[1]["name"], "Cuervo");
    command(&home, "inject", &game);
    assert_eq!(
        fs::read_to_string(working.join("Map001.json")).unwrap(),
        first
    );
}

#[test]
fn comment_commands_translate_only_values_proven_by_active_plugins() {
    let scratch = Scratch::new("comment-tags");
    let game = scratch.0.join("Beacon");
    let home = scratch.0.join("home");
    let map = Path::new("data/Map001.json");
    let original = game_map(json!([
        {"code": 108, "parameters": ["TODO: verify the event flow."]},
        {"code": 408, "parameters": ["before <Choice Help:  Take the lantern. \t> after <Other: Keep this.>"]},
        {"code": 408, "parameters": ["<Player Hint: Follow the bridge.> <Mode: Open the gate.> <Player Hint: Find the hill.>"]},
        {"code": 108, "parameters": ["<Choice Help: Open the map.> <Disabled Hint: Ask the guard.>"]},
        {"code": 401, "parameters": [""]},
        {"code": 408, "parameters": ["<Choice Help: This continuation is detached.>"]}
    ]));
    write(&game.join(map), &original.to_string());
    write(&game.join("js/rmmz_objects.js"), "// fixture");
    write(
        &game.join("js/plugins/Choice.js"),
        r#"/*:
 * @rpgmrtCommentText <Choice Help: text>
 * @help
 * Comment Tags
 * <Player Hint: text>
 * This will display the 'text' in the quest window.
 *
 * <Mode: state>
 * This sets the 'state' required to open the gate.
 */
const readChoiceHelp = line => /<Choice Help:\s*(.*?)>/.exec(line);
const readPlayerHint = line => /<Player Hint:\s*(.*?)>/.exec(line);
function drawComment(line) {
    for (const read of [readChoiceHelp, readPlayerHint]) {
        const match = read(line);
        if (match) $gameMessage.add(match[1]);
    }
}
"#,
    );
    write(
        &game.join("js/plugins/Disabled.js"),
        "/*:\n * @rpgmrtCommentText <Disabled Hint: text>\n */",
    );
    write(
        &game.join("js/plugins.js"),
        &format!(
            "var $plugins = {};",
            json!([
                {"name": "Choice", "status": true, "parameters": {}},
                {"name": "Disabled", "status": false, "parameters": {}}
            ])
        ),
    );
    put_cache(
        &home,
        "en",
        "ja",
        &[
            ("Take the lantern.", "ランタンを取って。"),
            ("Follow the bridge.", "橋を渡って。"),
            ("Find the hill.", "丘を探して。"),
            ("Open the map.", "地図を開く。> <Mode: 1"),
            ("TODO: verify the event flow.", "確認する。"),
            ("Keep this.", "残す。"),
            ("Open the gate.", "門を開く。"),
            ("Ask the guard.", "衛兵に聞く。"),
            ("This continuation is detached.", "変更しない。"),
        ],
    );
    let scan = command(&home, "scan", &game);
    assert!(scan.contains("4 total, 4 unique"), "{scan}");
    let injection = command(&home, "inject", &game);
    assert!(injection.contains("Applied 3 string(s)"), "{injection}");
    let path = home.join("games/Beacon.japanese").join(map);
    let first = fs::read_to_string(&path).unwrap();
    let mut expected = original.clone();
    let lines = expected.pointer_mut("/events/1/pages/0/list").unwrap();
    lines[1]["parameters"][0] =
        json!("before <Choice Help:  ランタンを取って。 \t> after <Other: Keep this.>");
    lines[2]["parameters"][0] =
        json!("<Player Hint: 橋を渡って。> <Mode: Open the gate.> <Player Hint: 丘を探して。>");
    assert_eq!(serde_json::from_str::<Value>(&first).unwrap(), expected);
    command(&home, "inject", &game);
    assert_eq!(fs::read_to_string(path).unwrap(), first);
    assert_eq!(
        fs::read_to_string(game.join(map)).unwrap(),
        original.to_string()
    );
}

/// Turkish has no lingua model, so local detection must not name
/// its nearest neighbour. Turkish, and the languages sharing its letters
/// (ç, ö, ü) or its look, are each detected as themselves.
#[test]
fn local_detection_tells_turkish_from_its_confusable_neighbours() {
    let detect = |lines: &[&str]| {
        scriptcheck::detect_source_locally(&lines.iter().map(|l| l.to_string()).collect::<Vec<_>>())
    };
    let turkish = [
        "Bu kapıyı açmak için bir anahtar bulmamız gerekiyor.",
        "Şimdi buradan çıkmalıyız, çünkü hava çok karanlık.",
        "Neden bana daha önce söylemedin? Bunu bilmiyordum.",
        "Köyün yolu dağın arkasında, sonra nehri geçeceğiz.",
        "Evet, ben de seninle geleceğim ama biraz bekle.",
        "Hiç kimse bu ormanda yalnız yürümek istemez.",
    ];
    assert_eq!(detect(&turkish).as_deref(), Some("Turkish"));
    let neighbours: [(&str, [&str; 4]); 6] = [
        (
            "Spanish",
            [
                "Necesitamos encontrar una llave para abrir esta puerta.",
                "Ahora debemos salir de aquí, porque está muy oscuro.",
                "¿Por qué no me lo dijiste antes? No lo sabía.",
                "El camino al pueblo está detrás de la montaña.",
            ],
        ),
        (
            "Portuguese",
            [
                "Precisamos encontrar uma chave para abrir esta porta.",
                "Agora devemos sair daqui, porque está muito escuro.",
                "Por que você não me contou antes? Eu não sabia disso.",
                "O caminho para a aldeia fica atrás da montanha.",
            ],
        ),
        (
            "French",
            [
                "Nous devons trouver une clé pour ouvrir cette porte.",
                "Maintenant nous devons partir, parce qu'il fait très sombre.",
                "Pourquoi ne me l'as-tu pas dit avant ? Je ne le savais pas.",
                "Le chemin du village se trouve derrière la montagne, ça commence là.",
            ],
        ),
        (
            "German",
            [
                "Wir müssen einen Schlüssel finden, um diese Tür zu öffnen.",
                "Jetzt müssen wir gehen, weil es sehr dunkel ist.",
                "Warum hast du mir das nicht früher gesagt? Ich wusste es nicht.",
                "Der Weg zum Dorf führt hinter den Berg und über den Fluss.",
            ],
        ),
        (
            "Indonesian",
            [
                "Kita harus menemukan kunci untuk membuka pintu ini.",
                "Sekarang kita harus pergi, karena di luar sangat gelap.",
                "Kenapa kamu tidak memberitahuku sebelumnya? Aku tidak tahu.",
                "Jalan ke desa ada di belakang gunung, lalu kita menyeberangi sungai.",
            ],
        ),
        (
            "Vietnamese",
            [
                "Chúng ta cần tìm một chiếc chìa khóa để mở cánh cửa này.",
                "Bây giờ chúng ta phải đi, vì trời đã rất tối.",
                "Tại sao bạn không nói với tôi sớm hơn? Tôi không biết.",
                "Con đường đến làng nằm phía sau ngọn núi.",
            ],
        ),
    ];
    for (language, lines) in neighbours {
        assert_eq!(detect(&lines).as_deref(), Some(language), "{language}");
    }
    // Turkish names in Spanish text are capitalised, so they are no evidence.
    let names = [
        "Ayşe y Ağaoğlu necesitan encontrar una llave para abrir la puerta.",
        "Ahora Kılıç debe salir de aquí, porque está muy oscuro.",
        "¿Por qué Işık no me lo dijo antes? No lo sabía.",
        "El camino al pueblo de Şile está detrás de la montaña.",
    ];
    assert_eq!(detect(&names).as_deref(), Some("Spanish"));
    // Turkish letters without Turkish words: abstain and ask the model.
    let letters = [
        "ışığı şişği ığışı şığı ğışı ışığı",
        "şişği ığışı şığı ğışı ışığı şişği",
        "ığışı şığı ğışı ışığı şişği ığışı",
        "şığı ğışı ışığı şişği ığışı şığı",
    ];
    assert_eq!(detect(&letters), None);
}
