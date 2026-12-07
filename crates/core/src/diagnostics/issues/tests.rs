use super::*;

use crate::cache::TranslationCache;
use crate::detect::Game;
use crate::diagnostics::GameRun;

#[test]
fn an_answer_that_could_not_be_redrawn_is_a_text_free_mechanism() {
    let custom = not_redrawn(
        "古い地図",
        "window Window_TreasureHud",
        Some(3),
        "play-1",
        0,
    );
    assert_eq!(custom.kind, "not-redrawn");
    assert_eq!(custom.id, "play-1-0001");
    assert_eq!(custom.text.shown.as_deref(), Some("古い地図"));
    assert_eq!(custom.seen.map, Some(3));
    assert_eq!(custom.seen.window.as_deref(), Some("Window_TreasureHud"));
    assert_eq!(custom.mechanism["site"]["window"], "custom-window");
    assert_eq!(custom.fix_route.component, "draw hook");
    let other = not_redrawn("別の言葉", "window Window_OtherHud", None, "play-2", 4);
    assert_eq!(
        custom.fingerprint, other.fingerprint,
        "neither the text nor a game's own class name is in the fingerprint"
    );
    let bitmap = not_redrawn("砂漠の風", "bitmap", None, "play-1", 1);
    assert_eq!(bitmap.mechanism["route"], "bitmap");
    assert_eq!(bitmap.mechanism["site"]["window"], Value::Null);
    assert_ne!(bitmap.fingerprint, custom.fingerprint);
    assert!(KINDS.contains(&"not-redrawn"));
}

/// A synthetic MV game with one Show Text line on `map`/`event`, drawn
/// untranslated, plus a runtime-only draw and a literal control code.
fn fixture(dir: &Path, map: u64, event: u64, line: &str, other: &str) -> Vec<Issue> {
    fixture_run(dir, map, event, line, other, true, "froze").0
}

fn fixture_run(
    dir: &Path,
    map: u64,
    event: u64,
    line: &str,
    other: &str,
    marker: bool,
    status: &str,
) -> (Vec<Issue>, crate::diagnostics::Finished) {
    let original = dir.join("game");
    let copy = dir.join("copy");
    for folder in ["data", "js/plugins"] {
        std::fs::create_dir_all(original.join(folder)).unwrap();
        std::fs::create_dir_all(copy.join(folder)).unwrap();
    }
    let write = |name: &str, body: Value| {
        std::fs::write(original.join("data").join(name), body.to_string()).unwrap();
    };
    write("System.json", json!({"gameTitle": "Fixture"}));
    let mut events = vec![Value::Null; event as usize + 1];
    events[event as usize] = json!({"id": event, "pages": [{"list": [
        {"code": 101, "parameters": ["", 0, 0, 2]},
        {"code": 401, "parameters": [line]},
        {"code": 0, "parameters": []},
    ]}]});
    write(&format!("Map{map:03}.json"), json!({"events": events}));
    std::fs::write(original.join("js/plugins.js"), "var $plugins = [];").unwrap();
    let origin =
        json!({"kind": "event", "map": map, "event": event, "page": 1, "cmd": 1, "code": 401});
    let snapshot = json!({
        "v": 3, "ts": 1_764_000_000_000_i64, "scene": "Scene_Map", "mapId": map, "player": [4, 7],
        "visible": [
            {"t": line, "window": "message window", "cls": "Window_Message", "w": origin},
            {"t": other, "window": "menu", "cls": "Window_Help", "raster": true},
            {"t": "\\C[2]Gem", "window": "menu", "cls": "Window_ItemList", "raster": true},
        ],
    });
    let feed = copy.join("feed.jsonl");
    std::fs::write(&feed, format!("{snapshot}\n{snapshot}\n")).unwrap();
    let game = Game {
        path: original.clone(),
        engine: crate::engine::EngineKind::Mv,
        exe: None,
        title: "Fixture".into(),
        js_base: "js".into(),
        data_base: "data".into(),
    };
    let run = GameRun {
        events: vec![
            json!({"kind": "explore-error", "message": "Interpreter stalled",
                    "context": {"map": map, "event": event, "page": 1, "operation": "event"}}),
            json!({"kind": "explore-froze", "message": "Game froze", "context": {"map": map}}),
            json!({"kind": "resource", "message": "Could not load resource",
                    "path": format!("img/pictures/{other}.png")}),
        ],
        status: status.into(),
        detail: Vec::new(),
    };
    let cfg = Settings::default();
    let mut collected = report::collect(&report::Inputs {
        game: &game,
        plugin_root: &copy,
        feed: &feed,
        cfg: &cfg,
        source: Some("English".into()),
        target: "French",
        translated: false,
        marker,
        cache: None,
        visible: false,
        run: &run,
    })
    .unwrap();
    let found = issues(&collected, "2026-11-25-abcdefabcdef", 1);
    let (_, finished) = report::build(&mut collected, dir.join("report.json")).unwrap();
    (found, finished)
}

#[test]
fn run_ending_failures_are_crashes_and_untranslated_real_runs_log_no_text() {
    let dir = crate::platform::tests::TestDir::new();
    let (found, finished) = fixture_run(
        &dir.0,
        3,
        4,
        "The lantern is lit tonight",
        "Runtime only label",
        false,
        "engine-failed",
    );
    let kinds: BTreeSet<&str> = found.iter().map(|issue| issue.kind.as_str()).collect();
    assert!(kinds.contains("crash"), "{kinds:?}");
    let crash = found.iter().find(|issue| issue.kind == "crash").unwrap();
    assert_eq!(crash.mechanism["ended_run"], true);
    assert_eq!(crash.mechanism["folder"], "img/pictures");
    assert_eq!(finished.crashes, 1);
    assert!(finished.summary().contains("Crashes: 1"));
    assert_eq!(finished.missed, 0);
    assert_eq!(finished.reasons[0], report::NOT_TRANSLATED);
    for kind in [
        "untranslated",
        "runtime-only",
        "broken-code",
        "overflow",
        "untranslated-title",
    ] {
        assert!(!kinds.contains(kind), "{kind} logged without a translation");
    }
}

#[test]
fn same_mechanism_in_two_games_has_one_fingerprint_and_kinds_are_classified() {
    let one = crate::platform::tests::TestDir::new();
    let two = crate::platform::tests::TestDir::new();
    let a = fixture(
        &one.0,
        3,
        4,
        "The lantern is lit tonight",
        "Runtime only label",
    );
    let b = fixture(
        &two.0,
        117,
        9,
        "A completely different line",
        "Another drawn label",
    );
    let find = |issues: &[Issue], kind: &str| -> Issue {
        issues
            .iter()
            .find(|issue| issue.kind == kind)
            .unwrap_or_else(|| panic!("no {kind} in {issues:#?}"))
            .clone()
    };
    let line = find(&a, "untranslated");
    assert_eq!(line.mechanism["stage"], "no-translation");
    assert_eq!(
        line.mechanism["location"],
        "Map#.json /events/#/pages/#/list/#/parameters/#"
    );
    assert_eq!(
        (line.seen.map, line.seen.event, line.seen.page),
        (Some(3), Some(4), Some(1))
    );
    assert_eq!((line.seen.x, line.seen.y), (Some(4), Some(7)));
    assert_eq!(line.seen.window.as_deref(), Some("Window_Message"));
    assert_eq!(
        line.text.shown.as_deref(),
        Some("The lantern is lit tonight")
    );
    assert_eq!(line.count, 2);
    assert_eq!(line.fix_route.component, "validator or pipeline");
    assert_eq!(line.repro.map, Some(3));
    assert!(line.repro.command.ends_with(&line.id));
    for kind in [
        "untranslated",
        "runtime-only",
        "broken-code",
        "stuck",
        "freeze",
        "asset-failed",
    ] {
        assert_eq!(
            find(&a, kind).fingerprint,
            find(&b, kind).fingerprint,
            "{kind} differs between the fixtures"
        );
    }
    assert_ne!(
        find(&a, "untranslated").fingerprint,
        find(&a, "runtime-only").fingerprint
    );
    assert_eq!(find(&a, "broken-code").mechanism["codes"], json!(["C"]));
    assert_eq!(find(&a, "runtime-only").fix_route.component, "draw hook");
    // No fixture text reaches a mechanism.
    for issue in a.iter().chain(&b) {
        let mechanism = issue.mechanism.to_string();
        for secret in [
            "lantern",
            "different",
            "Runtime",
            "Another",
            "Gem",
            "Fixture",
        ] {
            assert!(!mechanism.contains(secret), "{mechanism}");
        }
    }
}

/// A marker run whose cache holds an answer for every line the copy was
/// asked to draw, so every one of them reads as a lost injection. Only one
/// of the three is: a second is a label too short to be evidence, and the
/// third's answer is on the screen in the same run.
#[test]
fn an_answer_on_screen_or_a_short_label_is_not_a_lost_injection() {
    let dir = crate::platform::tests::TestDir::new();
    let original = dir.0.join("game");
    let copy = dir.0.join("copy");
    for folder in ["data", "js/plugins"] {
        std::fs::create_dir_all(original.join(folder)).unwrap();
        std::fs::create_dir_all(copy.join(folder)).unwrap();
    }
    std::fs::write(
        original.join("data/System.json"),
        r#"{"gameTitle":"Fixture"}"#,
    )
    .unwrap();
    let lost = "The gate opens at dawn";
    let label = "Save";
    let shown = "Carry the lantern inward";
    std::fs::write(
        original.join("data/Map003.json"),
        json!({"events": [Value::Null, {"id": 2, "pages": [{"list": [
            {"code": 101, "parameters": ["", 0, 0, 2]},
            {"code": 401, "parameters": [lost]},
            {"code": 401, "parameters": [label]},
            {"code": 401, "parameters": [shown]},
            {"code": 0, "parameters": []},
        ]}]}]})
        .to_string(),
    )
    .unwrap();
    std::fs::write(original.join("js/plugins.js"), "var $plugins = [];").unwrap();
    let answers = [
        (lost, "⟦EN⟧ABCDEFKKPPKL"),
        (label, "⟦EN⟧MNEL"),
        (shown, "⟦EN⟧CKLAPDDNMGFB"),
    ];
    let pair = dir.0.join("pair.json");
    let mut cache = TranslationCache::at(pair.clone(), "English", "French").unwrap();
    for (from, to) in &answers {
        cache.put(from, to);
    }
    cache.flush().unwrap();
    let origin = json!({"kind": "event", "map": 3, "event": 2, "page": 1, "cmd": 1, "code": 401});
    let mut visible = Vec::new();
    for (from, _) in &answers {
        visible.push(json!({"t": from, "window": "message window",
                "cls": "Window_Message", "w": origin}));
    }
    // The window title carries the answer of the third line.
    visible.push(json!({"t": answers[2].1, "cls": "Window_SavefileList", "raster": true}));
    let snapshot = json!({"v": 3, "ts": 1_764_000_000_000_i64, "scene": "Scene_Map",
            "mapId": 3, "player": [4, 7], "visible": visible});
    let feed = copy.join("feed.jsonl");
    std::fs::write(&feed, format!("{snapshot}\n")).unwrap();
    let game = Game {
        path: original.clone(),
        engine: crate::engine::EngineKind::Mv,
        exe: None,
        title: "Fixture".into(),
        js_base: "js".into(),
        data_base: "data".into(),
    };
    let run = GameRun {
        events: Vec::new(),
        status: "completed".into(),
        detail: Vec::new(),
    };
    let cfg = Settings::default();
    let collected = report::collect(&report::Inputs {
        game: &game,
        plugin_root: &copy,
        feed: &feed,
        cfg: &cfg,
        source: Some("English".into()),
        target: "French",
        translated: true,
        marker: true,
        cache: Some(&pair),
        visible: false,
        run: &run,
    })
    .unwrap();
    let stage = |text: &str| -> (String, String) {
        let issue = issues(&collected, "2026-11-26-abcdefabcdef", 1)
            .into_iter()
            .find(|issue| issue.text.shown.as_deref() == Some(text))
            .unwrap_or_else(|| panic!("no issue for {text}"));
        (
            issue.kind,
            issue.mechanism["stage"].as_str().unwrap_or_default().into(),
        )
    };
    assert_eq!(
        stage(lost),
        ("translated-not-used".into(), "not-injected".into())
    );
    assert_eq!(stage(label), ("runtime-only".into(), "short-match".into()));
    assert_eq!(stage(shown), ("runtime-only".into(), "answer-shown".into()));
}

#[test]
fn fingerprints_ignore_text_and_indices_but_not_routes() {
    let a = location_pattern("data/Map003.json", "/events/4/pages/0/list/12/parameters/0");
    let b = location_pattern("data/Map117.json", "/events/9/pages/2/list/3/parameters/0");
    assert_eq!(a, b);
    assert_eq!(a, "Map#.json /events/#/pages/#/list/#/parameters/#");
    let mechanism = |route: &str, location: &str| {
        json!({"kind": "untranslated", "route": route, "stage": "not-extracted",
                "location": location, "command": 401, "site": {"window": "Window_Message", "draw": null},
                "plugin": null})
    };
    assert_eq!(
        fingerprint(&mechanism("data", &a)),
        fingerprint(&mechanism("data", &b))
    );
    assert_ne!(
        fingerprint(&mechanism("data", &a)),
        fingerprint(&mechanism("plugin-parameter", &a))
    );
    // Plugin parameter names and custom data keys are not kept.
    assert_eq!(
        location_pattern("js/plugins.js", "/3/parameters/SecretGameWord"),
        "plugins.js /#/*/*"
    );
    assert_eq!(
        location_pattern("data/QuestLog.json", "/2/title"),
        "other data file /#/*"
    );
    assert_eq!(
        location_pattern("data/Items.json", "/7/description"),
        "Items.json /#/description"
    );
}

#[test]
fn plugin_identity_is_a_registry_name_or_overrides() {
    assert_eq!(
        registry_name("js/plugins/YEP_MessageCore.js").as_deref(),
        Some("YEP_MessageCore")
    );
    assert_eq!(registry_name("MyGameMenu.js"), None);
    let dir = crate::platform::tests::TestDir::new();
    std::fs::write(
        dir.0.join("MyGameMenu.js"),
        "Window_Help.prototype.refresh = function(){};",
    )
    .unwrap();
    let mut ids = PluginIds::new(&dir.0);
    assert_eq!(
        ids.identity("MyGameMenu.js"),
        json!({"plugin": "custom plugin", "overrides": ["Window_Help.refresh"]})
    );
    assert_eq!(
        ids.identity("VisuMZ_1_MessageCore"),
        json!({"plugin": "VisuMZ_1_MessageCore"})
    );
}

#[test]
fn literal_codes_are_caught_but_applied_ones_are_not() {
    assert!(literal_code("\\C[2]Sword"));
    assert!(literal_code("Hello C[2]world"));
    assert!(literal_code("＼N[1] joined"));
    assert!(!literal_code("\u{1b}C[2]Sword"));
    assert!(!literal_code("ABC[2] and HP 12"));
    assert!(!literal_code("⟦EN⟧ABCDEF"));
    assert_eq!(code_names("\\C[2]x\\N[1]\\{"), ["C", "N", "{"]);
}

#[test]
fn fix_route_table_names_one_component_per_mechanism() {
    // (kind, route, stage, window, component)
    let cases = [
        (
            "untranslated",
            "data",
            "not-extracted",
            "Items.json",
            "extractor rule",
        ),
        (
            "untranslated",
            "data",
            "no-translation",
            "Items.json",
            "validator or pipeline",
        ),
        (
            "translated-not-used",
            "data",
            "not-injected",
            "Items.json",
            "injector",
        ),
        (
            "translated-not-used",
            "runtime-draw-only",
            "not-injected",
            "custom-window",
            "draw hook",
        ),
        (
            "runtime-only",
            "plugin-file",
            "not-in-data",
            "custom-window",
            "extractor rule",
        ),
        (
            "runtime-only",
            "runtime-draw-only",
            "not-in-data",
            "custom-window",
            "draw hook",
        ),
        (
            "partly-translated",
            "data",
            "drawn-partly",
            "Items.json",
            "draw hook",
        ),
        (
            "wrong-language",
            "data",
            "translated",
            "Items.json",
            "validator or pipeline",
        ),
        (
            "broken-code",
            "data",
            "drawn-raw",
            "Items.json",
            "draw hook",
        ),
        (
            "broken-code",
            "data",
            "translated",
            "Items.json",
            "validator or pipeline",
        ),
        ("overflow", "textfit", "", "Window_Message", "TextFit"),
        (
            "untranslated-title",
            "window-title",
            "title",
            "none",
            "injector",
        ),
        ("crash", "engine", "", "none", "injector"),
        ("asset-failed", "asset", "", "none", "launcher or workdir"),
        ("freeze", "explorer", "", "none", "diagnostics explorer"),
        ("stuck", "explorer", "", "none", "diagnostics explorer"),
    ];
    for (kind, route, stage, window, component) in cases {
        let route = fix_route(kind, route, stage, window);
        assert_eq!(route.component, component, "{kind} {window}");
        assert!(!route.test.is_empty());
    }
}

#[test]
fn a_word_the_core_draws_is_not_sent_to_the_extractor() {
    // The options window's ON/OFF and the name-entry commands live in the
    // core's code, not in a file an extractor rule could read.
    for window in ["Window_Options", "Window_NameInput"] {
        let route = fix_route("runtime-only", "plugin-file", "not-in-data", window);
        assert_eq!(route.component, "draw hook or engine term", "{window}");
    }
    // A plugin's own literal still is: only the core's words are out of
    // the extractor's reach.
    let route = fix_route(
        "runtime-only",
        "plugin-file",
        "not-in-data",
        "custom-window",
    );
    assert_eq!(route.component, "extractor rule");
}

#[test]
fn event_kinds_map_to_issue_kinds() {
    assert_eq!(event_kind("crash", ""), Some("crash"));
    assert_eq!(event_kind("engine_error", ""), Some("engine-error"));
    assert_eq!(event_kind("resource", ""), Some("asset-failed"));
    assert_eq!(
        event_kind("explore-error", "Explorer step failed"),
        Some("explorer-error")
    );
    assert_eq!(
        event_kind("explore-error", "Interpreter stalled"),
        Some("stuck")
    );
    assert_eq!(
        event_kind("explore-error", "Event loop never waits"),
        Some("freeze")
    );
    assert_eq!(event_kind("explore-froze", "Game froze"), Some("freeze"));
    assert_eq!(event_kind("explore-stuck", ""), Some("stuck"));
    assert_eq!(event_kind("explore-map", ""), None);
    assert_eq!(
        explorer_reason("Interpreter stalled"),
        "Interpreter stalled"
    );
    assert_eq!(explorer_reason("村人の話"), "other");
    assert_eq!(
        asset_mechanism("/g/img/pictures/%E6%9D%91.png")["folder"],
        "img/pictures"
    );
}

#[test]
fn p2_classifier_rules_and_context_labels() {
    assert!(asset_name("/3/faceName"));
    assert!(asset_name("/sounds/7/name"));
    assert!(asset_name("/titleBgm/name"));
    assert!(asset_name("/events/2/pages/0/list/4/parameters/0/name"));
    assert!(!asset_name("/3/name"));
    assert!(!asset_name("/3/nickname"));
    assert!(report::short_line("Item"));
    assert!(report::short_line("Key Item"));
    assert!(!report::short_line("The door is locked."));
    assert!(!report::short_line("A B C"));
    assert_eq!(
        context_label(["sweep", "play"].into_iter()).as_deref(),
        Some("in-context")
    );
    assert_eq!(
        context_label(["jump"].into_iter()).as_deref(),
        Some("out-of-context")
    );
    assert_eq!(context_label(std::iter::empty()), None);
    assert!(on_map_scene(Some("Scene_Map")));
    assert!(on_map_scene(None));
    assert!(!on_map_scene(Some("Scene_Menu")));
}

#[test]
fn severity_ranks_game_breaking_kinds_high() {
    assert_eq!(severity("crash", &json!({})), "high");
    assert_eq!(
        severity("engine-error", &json!({"event": "console_error"})),
        "low"
    );
    assert_eq!(
        severity("overflow", &json!({"category": "width"})),
        "medium"
    );
    assert_eq!(
        severity("overflow", &json!({"category": "width_at_floor"})),
        "high"
    );
    assert_eq!(severity("untranslated-title", &json!({})), "low");
}
