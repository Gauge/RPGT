use rpgt_test_support::pin;
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const KEY: &str = "00112233445566778899aabbccddeeff";

struct Fixture {
    root: PathBuf,
    game: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("rpgt-boot-{name}-{}", std::process::id()));
        let game = root.join("Synthetic");
        let fixture = Self { root, game };
        fixture.write(
            "Synthetic/Game.exe",
            include_str!("../fixtures/windows_program.bin"),
        );
        fixture.write("Synthetic/js/rmmz_core.js", "// synthetic engine");
        fixture.write(
            "Synthetic/js/plugins.js",
            &format!("var $plugins = {};", json!([{
                "name": "Next", "status": true, "description": "Synthetic plugin",
                "parameters": {
                    "WindowId": "openStorage", "Formula": "Bounds.height + 16",
                    "keys": "Tab F12", "Caption": "Open the storage",
                    "Settings": json!({"FocusWindowId": "openStorage", "Caption": "Storage settings"}).to_string()
                }
            }])) ,
        );
        fixture.write(
            "Synthetic/data/System.json",
            &json!({"gameTitle":"Synthetic title","hasEncryptedImages":true,"encryptionKey":KEY})
                .to_string(),
        );
        fixture.write(
            "Synthetic/js/plugins/Next.js",
            concat!("/*:\n * @param WindowId\n * @type string\n * @param Formula\n * @type string\n * @param keys\n * @type string\n * @param Caption\n * @type string\n * @param Settings\n * @type struct<Settings>\n */\n\
            /*~struct~Settings:\n * @param FocusWindowId\n * @type string\n * @param Caption\n * @type string\n */\n",
                include_str!("../boot_guard_plugin.js")
            ),
        );
        fixture.write("Synthetic/boot_guard.js", include_str!("../boot_guard.js"));
        fixture.executable(
            "proton/proton",
            "#!/bin/sh\nnode boot_guard.js || exit $?\nexec sleep 10\n",
        );
        fixture.executable(
            "bin/gamescope",
            "#!/bin/sh\ntest \"$1\" = --backend && test \"$2\" = headless || exit 81\nwhile test \"$1\" != --; do shift; done\nshift\nexec \"$@\"\n",
        );
        fixture
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn executable(&self, path: &str, content: &str) {
        self.write(path, content);
        fs::set_permissions(self.root.join(path), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command_with_proton_log(&self, args: &[&str], proton_log: &str) -> Output {
        let mut path = vec![self.root.join("bin")];
        path.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        pin::copy_mode(&self.root.join("home"));
        Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .args(args)
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("RPGMRT_HOME", self.root.join("home"))
            .env("PROTON_LOG", proton_log)
            .output()
            .unwrap()
    }

    fn command(&self, args: &[&str]) -> Output {
        self.command_with_proton_log(args, "0")
    }

    fn saved_activity(&self, category: &str) -> String {
        let output = self.command(&["activity", "--show", "last", "--type", category]);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        assert_success(output);
        stdout
    }

    fn inject(&self) {
        assert_success(self.command(&[
            "inject",
            self.game.to_str().unwrap(),
            "--lang",
            "Japanese",
        ]));
    }

    fn copy(&self) -> PathBuf {
        self.root.join("home/games/Synthetic.english")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.root).unwrap();
    }
}

fn assert_success(output: Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn system(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path.join("data/System.json")).unwrap()).unwrap()
}

fn corrupt(copy: &Path) {
    let mut changed = system(copy);
    // Model emitted an object as text for a field earlier versions submitted.
    changed["encryptionKey"] =
        json!(r#"{"t":"00112233445566778899aabbccddeeff","c":"previous line"}"#);
    changed["gameTitle"] = json!("Saved translated title");
    fs::write(copy.join("data/System.json"), changed.to_string()).unwrap();
    let plugins_file = copy.join("js/plugins.js");
    let raw = fs::read_to_string(&plugins_file).unwrap();
    let (head, body, tail) = plugin_lines(&raw);
    let mut entries: Value = serde_json::from_str(body).unwrap();
    let params = &mut entries[1]["parameters"];
    params["WindowId"] = json!("Open Storage");
    params["Formula"] = json!("Vertical extent");
    params["keys"] = json!("Request text");
    params["Caption"] = json!("Storage");
    params["Settings"] = json!({"FocusWindowId": "Poisoned target", "Caption": "Storage options"})
        .to_string()
        .into();
    let altered = format!("{head}{entries}{tail}");
    fs::write(plugins_file, altered).unwrap();
}

fn plugin_lines(raw: &str) -> (&str, &str, &str) {
    let start = raw.find('[').unwrap();
    let end = raw.rfind(']').unwrap() + 1;
    (&raw[..start], &raw[start..end], &raw[end..])
}

fn assert_repaired_settings(copy: &Path) {
    let raw = fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    let entries: Value = serde_json::from_str(plugin_lines(&raw).1).unwrap();
    let params = &entries[1]["parameters"];
    assert_eq!(params["WindowId"], "openStorage");
    assert_eq!(params["Formula"], "Bounds.height + 16");
    assert_eq!(params["keys"], "Tab F12");
    assert_eq!(params["Caption"], "Storage");
    let settings: Value = serde_json::from_str(params["Settings"].as_str().unwrap()).unwrap();
    assert_eq!(settings["FocusWindowId"], "openStorage");
    assert_eq!(settings["Caption"], "Storage options");
}

#[test]
fn boot_guard_reports_corrupted_encryption_and_both_entry_points_repair_the_copy() {
    let fixture = Fixture::new("encryption");
    let original_list = fs::read(fixture.game.join("js/plugins.js")).unwrap();
    fixture.inject();
    let copy = fixture.copy();
    let list = fs::read_to_string(copy.join("js/plugins.js")).unwrap();
    assert!(list.find("RPGMrtBootGuard") < list.find("Next"), "{list}");
    corrupt(&copy);

    let run = Command::new("node")
        .arg("boot_guard.js")
        .arg("--errors")
        .env("RPGMRT_BOOT_RUN", "broken")
        .current_dir(&copy)
        .output()
        .unwrap();
    assert_success(run);
    let error_log = copy.join(rpgt::runner::GAME_ERRORS);
    let broken = fs::read_to_string(&error_log).unwrap();
    assert_eq!(
        broken
            .matches("Live translations could not be read")
            .count(),
        1
    );
    for problem in [
        "Invalid asset encryption key",
        "img/titles1/Synthetic.png",
        "Engine exception",
        "Uncaught script error",
        "Unhandled promise rejection",
        "fonts/Synthetic.woff",
        "audio/bgm/Synthetic.ogg",
        "Game data could not be parsed",
    ] {
        assert!(broken.contains(problem), "missing {problem:?} in {broken}");
    }
    assert!(broken.contains(
        r#""kind":"font","message":"Optional font failed to load","path":"Optional Title""#
    ));
    assert!(
        broken.contains(r#""kind":"resource","message":"Font failed to load","path":"Synthetic""#)
    );
    assert!(broken.contains(
        r#""kind":"resource-optional","message":"Optional script failed to load","path":"js/plugins/extra/optional.js""#
    ));
    assert!(broken.contains(
        r#""kind":"resource","message":"Browser resource failed to load","path":"js/plugins/Required.js""#
    ));
    assert!(broken
        .contains(r#""kind":"resource","message":"Font failed to load","path":"\"GameFont\"""#));
    assert!(!broken.contains("\"kind\":\"boot\""));
    assert!(!broken.contains("previous line"));

    fixture.inject();
    assert_eq!(system(&copy)["encryptionKey"], KEY);
    assert_eq!(system(&copy)["gameTitle"], "Saved translated title");
    assert_repaired_settings(&copy);
    let repaired = fs::read(copy.join("js/plugins.js")).unwrap();
    fixture.inject();
    assert_eq!(fs::read(copy.join("js/plugins.js")).unwrap(), repaired);

    let proton = fixture.root.join("proton");
    corrupt(&copy);
    fixture.executable("proton/proton", "#!/bin/sh\nexec node boot_guard.js\n");
    assert_success(fixture.command(&[
        "launch",
        "--proton",
        proton.to_str().unwrap(),
        copy.to_str().unwrap(),
    ]));
    assert_repaired_settings(&copy);
    assert_eq!(
        fs::read(fixture.game.join("js/plugins.js")).unwrap(),
        original_list
    );

    corrupt(&copy);
    fixture.executable(
        "proton/proton",
        "#!/bin/sh\nnode boot_guard.js || exit $?\nexec sleep 10\n",
    );
    assert_success(fixture.command(&[
        "launch",
        "--check",
        "--seconds",
        "0",
        "--proton",
        proton.to_str().unwrap(),
        copy.to_str().unwrap(),
    ]));
    assert_eq!(system(&copy)["encryptionKey"], KEY);
    assert_eq!(system(&copy)["gameTitle"], "Saved translated title");
    assert_eq!(system(&fixture.game)["encryptionKey"], KEY);
    assert_repaired_settings(&copy);
    let log = fs::read_to_string(&error_log).unwrap();
    assert!(log.contains(r#""kind":"font","message":"Optional fallback font loaded""#));
    assert!(log.contains("Started Scene_Title"));
    assert!(log.contains("Started Scene_Inventory"));
    assert!(log.contains("Returned from main menu"));
    // A game that turns its main menu off passes without the menu being
    // opened, also when it does so during the map's first second.
    for (mode, expect_pass) in [("1", true), ("late", true), ("early-error", false)] {
        let env = match mode {
            "early-error" => "SYNTHETIC_MENU_OFF=1 SYNTHETIC_EARLY_ERROR=1".to_string(),
            other => format!("SYNTHETIC_MENU_OFF={other}"),
        };
        fixture.executable(
            "proton/proton",
            &format!("#!/bin/sh\n{env} node boot_guard.js || exit $?\nexec sleep 10\n"),
        );
        let menu_off = fixture.command(&[
            "launch",
            "--check",
            "--seconds",
            "0",
            "--proton",
            proton.to_str().unwrap(),
            copy.to_str().unwrap(),
        ]);
        let report = String::from_utf8_lossy(&menu_off.stdout);
        let off_log = fs::read_to_string(&error_log).unwrap();
        assert!(
            off_log.contains(r#""kind":"menu-off""#),
            "{mode}: {off_log}"
        );
        if expect_pass {
            assert!(menu_off.status.success(), "{mode}: {report}");
            assert!(report.contains("main menu turned off"), "{mode}: {report}");
        } else {
            // An error before the menu was found off still fails the check.
            assert!(!menu_off.status.success(), "{mode}: {report}");
            assert!(!report.contains("main menu turned off"), "{mode}: {report}");
        }
    }
    fixture.executable(
        "proton/proton",
        "#!/bin/sh\nSYNTHETIC_MV=1 SYNTHETIC_MENU_ERROR=1 node boot_guard.js || exit $?\nexec sleep 10\n",
    );
    let menu_error = fixture.command(&[
        "launch",
        "--check",
        "--seconds",
        "0",
        "--proton",
        proton.to_str().unwrap(),
        copy.to_str().unwrap(),
    ]);
    assert!(!menu_error.status.success());
    let report = String::from_utf8_lossy(&menu_error.stdout);
    assert!(report.contains("Menu check failed"), "{report}");
    assert!(!report.contains("private data"), "{report}");
    assert!(fs::read_to_string(error_log)
        .unwrap()
        .contains("Using the engine menu scene"));
    assert!(log.contains("Boot check ended the game"));
    fixture.executable(
        "proton/proton",
        "#!/bin/sh\necho \"fake runtime stderr\" >&2\nexit 42\n",
    );
    let crash = fixture.command(&[
        "launch",
        "--check",
        "--seconds",
        "0",
        "--proton",
        proton.to_str().unwrap(),
        copy.to_str().unwrap(),
    ]);
    assert!(!crash.status.success());
    let stdout = String::from_utf8_lossy(&crash.stdout);
    assert!(stdout.contains("exit status: 42"), "{stdout}");
    assert!(
        stdout.contains("did not reach its first playable scene"),
        "{stdout}"
    );
    let log = fs::read_to_string(copy.join(rpgt::runner::GAME_ERRORS)).unwrap();
    assert!(log.contains("\"code\":42"));
    assert!(!log.contains("fake runtime stderr"));
    let launch_log = fs::read_to_string(copy.join("translator_launch.log")).unwrap();
    assert!(!launch_log.contains("fake runtime stderr"));
    let saved = fixture.saved_activity("problem");
    assert!(saved.contains("[Problem] Synthetic title"), "{saved}");
    assert!(saved.contains("exit status: 42"), "{saved}");
    assert!(
        saved.contains(&format!("Working copy: {}", copy.display())),
        "{saved}"
    );
}

#[test]
fn popup_guard_preserves_dialogs_and_limits_repeated_console_errors() {
    let fixture = Fixture::new("popups");
    fixture.inject();
    let copy = fixture.copy();
    fs::write(
        copy.join("js/plugins/TranslatorTextFit.js"),
        r#"module.exports = () => console.warn("RPGT internal warning");"#,
    )
    .unwrap();
    assert_success(
        Command::new("node")
            .arg("boot_guard.js")
            .arg("--popups")
            .env("RPGMRT_BOOT_RUN", "test-popups")
            .current_dir(&copy)
            .output()
            .unwrap(),
    );
    let error_log = copy.join(rpgt::runner::GAME_ERRORS);
    let log = fs::read_to_string(&error_log).unwrap();
    let rows: Vec<Value> = log
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        rows.iter()
            .filter(|row| row["kind"] == "engine_error")
            .count(),
        2,
        "empty engine error markup must not be recorded"
    );
    for (kind, message, answer) in [
        ("alert", "Message #1?\nSecond line", None),
        ("confirm", "Keep playing?", Some(json!(true))),
        ("confirm", "Erase the save?", Some(json!(false))),
        ("prompt", "Player name?", Some(json!("Synthetic answer"))),
        ("prompt", "Cancel?", Some(Value::Null)),
        ("alert", "NW message", None),
        ("console_warn", "Plugin warning", None),
        (
            "engine_error",
            "TypeError\nFull first line?\nSecond line with # punctuation",
            None,
        ),
        ("engine_error", "TypeError\nDirect screen", None),
    ] {
        let records: Vec<_> = rows
            .iter()
            .filter(|row| row["kind"] == kind && row["message"] == message)
            .collect();
        assert_eq!(records.len(), 1, "{kind}: {message}");
        let row = records[0];
        assert_eq!(row["path"], "js/plugins/Next.js");
        assert_eq!(row["scene"], "Scene_Boot");
        assert!(chrono::DateTime::parse_from_rfc3339(row["at"].as_str().unwrap()).is_ok());
        if let Some(answer) = answer {
            let response = rows
                .iter()
                .find(|entry| entry["kind"] == "dialog_closed" && entry["dialog"] == row["dialog"])
                .unwrap();
            assert_eq!(response["answer"], answer);
        }
    }
    let repeats: Vec<_> = rows
        .iter()
        .filter(|row| row["kind"] == "console_error")
        .collect();
    assert_eq!(repeats.len(), 3);
    for (index, row) in repeats.iter().enumerate() {
        assert_eq!(row["repeat"], index + 1);
        assert_eq!(row["message"], "Same error 42");
        assert_eq!(row["path"], "js/plugins/Next.js");
    }
    assert!(log.contains("Leave the game?"));
    assert!(!log.contains("RPGT internal warning"));

    let fatal = Command::new("node")
        .arg("boot_guard.js")
        .arg("--fatal")
        .env("RPGMRT_BOOT_RUN", "test-fatal")
        .current_dir(&copy)
        .output()
        .unwrap();
    assert_eq!(
        fatal.status.code(),
        Some(1),
        "Node still exits on an uncaught exception"
    );
    let log = fs::read_to_string(&error_log).unwrap();
    let row: Value = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|row| row["kind"] == "node_exception")
        .unwrap();
    assert_eq!(row["message"], "Uncaught plugin exception");
    assert_eq!(row["path"], "js/plugins/Next.js");
}

#[test]
fn injected_diagnostics_localize_stock_dom_and_preserve_resource_paths() {
    let fixture = Fixture::new("diagnostic-text");
    fixture.write("Synthetic/js/rmmz_core.js", "Graphics._makeErrorHtml = function() {}; Graphics.showRetryButton = function() {}; // Retry");
    fixture.write(
        "home/config.json",
        &json!({"source_language":"English", "target_language":"Spanish"}).to_string(),
    );
    let mut cache = serde_json::Map::new();
    cache.insert("$version".into(), 2.into());
    for (source, answer) in [
        ("Loading Error", "Aviso de carga"),
        ("Retry", "Intentar otra vez"),
        ("Failed to load: %1", "No se pudo abrir %1"),
        ("Error", "Fallo compartido"),
    ] {
        cache.insert(
            rpgt::rpgmaker::text_key(source),
            json!({"t":answer,"meta":{"pass":"manual","reviewed":true}}),
        );
    }
    fixture.write("home/cache/english_spanish.json", &json!(cache).to_string());
    assert_success(fixture.command(&[
        "inject",
        fixture.game.to_str().unwrap(),
        "--lang",
        "English",
    ]));
    let copy = fixture.root.join("home/games/Synthetic.spanish");
    let file = copy.join("rpgmrt-diagnostic-text.json");
    let mut text: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(text.as_object().unwrap().len(), 4);
    assert_eq!(text["$version"], 1);
    let node = |flag: &str| {
        assert_success(
            Command::new("node")
                .args(["boot_guard.js", flag])
                .current_dir(&copy)
                .output()
                .unwrap(),
        )
    };
    node("--localized-diagnostics");
    // A file from before the version field still localizes, and a
    // newer version leaves the stock page.
    text.as_object_mut().unwrap().remove("$version");
    fs::write(&file, text.to_string()).unwrap();
    node("--localized-diagnostics");
    text["$version"] = 2.into();
    fs::write(&file, text.to_string()).unwrap();
    node("--future-diagnostics");
}

#[test]
fn boot_check_keeps_running_after_a_plugin_logs_a_console_error() {
    let fixture = Fixture::new("recoverable-console-error");
    fixture.executable(
        "proton/proton",
        concat!(
            "#!/bin/sh\n",
            "record() { printf '{\"v\":1,\"run\":\"%s\",\"kind\":\"%s\",\"message\":\"Caught exception\"}\\n' ",
            "\"$RPGMRT_BOOT_RUN\" \"$1\" >> rpgmrt-game-errors.jsonl; }\n",
            "record console_error\nsleep 1\nrecord boot\nrecord menu-complete\nexec sleep 3\n",
        ),
    );
    let output = fixture.command(&[
        "launch",
        "--check",
        "--seconds",
        "0",
        "--proton",
        fixture.root.join("proton").to_str().unwrap(),
        fixture.game.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !output.status.success(),
        "the check still reports the logged error"
    );
    assert!(
        stdout.contains("The game reached its first playable scene."),
        "{stdout}"
    );
    assert!(!stdout.contains("did not reach"), "{stdout}");
}

#[test]
fn boot_check_reports_an_alert_without_printing_its_text_or_failing() {
    let fixture = Fixture::new("alert-check");
    fixture.executable(
        "proton/proton",
        "#!/bin/sh\nnode boot_guard.js --open-alert || exit $?\nexec sleep 10\n",
    );
    let proton = fixture.root.join("proton");
    let output = fixture.command(&[
        "launch",
        "--check",
        "--seconds",
        "0",
        "--proton",
        proton.to_str().unwrap(),
        fixture.game.to_str().unwrap(),
    ]);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    assert_success(output);
    assert!(
        stdout.contains("Game popups and warnings recorded: 1"),
        "{stdout}"
    );
    assert!(!stdout.contains("Boot message #1?"), "{stdout}");
    let log = fs::read_to_string(fixture.copy().join(rpgt::runner::GAME_ERRORS)).unwrap();
    assert!(log.contains("Boot message #1?"));
    assert!(!log.contains(r#""kind":"crash""#));
    let saved = fixture.saved_activity("gameplay");
    assert_eq!(
        saved.matches("[Gameplay] Synthetic title").count(),
        1,
        "{saved}"
    );
    assert!(saved.contains("Boot message #1?"), "{saved}");
    assert!(saved.contains("Scene_Boot"), "{saved}");
}

#[test]
fn launcher_records_wine_errors_from_stderr_and_proton_log() {
    let fixture = Fixture::new("wine-log");
    fixture.inject();
    fixture.executable(
        "proton/proton",
        r#"#!/bin/sh
printf 'unrelated stdout\n'
printf 'unrelated stderr\nwine: Unhandled exception in test\n' >&2
printf '2.807:0060:0064:err:module: startup failed\nother raw Proton output\n' > "$PROTON_LOG_DIR/steam-123.log"
exit 0
"#,
    );
    let proton = fixture.root.join("proton");
    let output = fixture.command_with_proton_log(
        &[
            "launch",
            "--proton",
            proton.to_str().unwrap(),
            fixture.game.to_str().unwrap(),
        ],
        "1",
    );
    assert_success(output);
    let copy = fixture.copy();
    let log_path = copy.join(rpgt::runner::GAME_ERRORS);
    let launch_log = fs::read_to_string(copy.join("translator_launch.log")).unwrap();
    let game_log = fs::read_to_string(&log_path).unwrap();
    assert!(
        game_log.contains(r#""kind":"wine_exception""#),
        "{game_log}"
    );
    assert!(
        game_log.contains("wine: Unhandled exception in test"),
        "{game_log}"
    );
    assert!(game_log.contains(r#""kind":"wine_error""#), "{game_log}");
    assert!(
        game_log.contains("2.807:0060:0064:err:module: startup failed"),
        "{game_log}"
    );
    assert!(!game_log.contains("unrelated stderr"));
    assert!(!launch_log.contains("unrelated stderr"));
    assert!(!launch_log.contains("unrelated stdout"));
    let saved = fixture.saved_activity("problem");
    assert!(saved.contains("[Problem] Synthetic title"), "{saved}");
    assert!(
        saved.contains("wine: Unhandled exception in test"),
        "{saved}"
    );
    assert!(
        saved.contains(&format!("Working copy: {}", copy.display())),
        "{saved}"
    );
    for run in fs::read_dir(copy.join(".rpgmrt/proton-logs")).unwrap() {
        assert!(!run.unwrap().path().join("steam-123.log").exists());
    }

    fixture.write("home/config.json", r#"{"trace_api":true}"#);
    assert_success(fixture.command_with_proton_log(
        &[
            "launch",
            "--proton",
            proton.to_str().unwrap(),
            copy.to_str().unwrap(),
        ],
        "1",
    ));
    let game_log = fs::read_to_string(&log_path).unwrap();
    assert!(game_log.contains("unrelated stderr"));
    assert!(game_log.contains("steam-123.log"));
}

#[test]
fn gamescope_fill_flag_enters_and_restores_nwjs_fullscreen() {
    let guard = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/RPGMrtBootGuard.js");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/boot_guard_fill.js");
    for fill in ["1", "0"] {
        let fixture = Fixture::new(&format!("fill-{fill}"));
        fs::write(fixture.root.join(".rpgmrt-source"), "{}").unwrap();
        assert_success(
            Command::new("node")
                .arg(&script)
                .arg(&guard)
                .env("RPGMRT_GAMESCOPE_FILL", fill)
                .current_dir(&fixture.root)
                .output()
                .unwrap(),
        );
        let log = fs::read_to_string(fixture.root.join(rpgt::runner::GAME_ERRORS)).unwrap();
        assert!(log.contains("Boot diagnostics ready"), "{log}");
        assert!(!log.contains("console_error"), "{log}");
    }
}
