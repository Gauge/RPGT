use std::fs;
use std::process::Command;

#[test]
fn quickmt_download_checks_for_its_sidecar_before_the_licence() {
    let original = std::path::Path::new(env!("CARGO_BIN_EXE_rpgt"));
    let root = original.with_file_name(format!("rpgt-no-sidecar-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let app = root.join(original.file_name().unwrap());
    let result = std::panic::catch_unwind(|| {
        // Windows cannot delete a link to a program another test is running.
        if cfg!(windows) {
            fs::copy(original, &app).unwrap();
        } else {
            fs::hard_link(original, &app).unwrap();
        }
        let home = root.join("home");
        let out = Command::new(&app)
            .args(["models", "download", "quickmt-ja-en-v2", "--accept-licence"])
            .env("RPGMRT_HOME", &home)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success());
        assert!(
            error.contains("rpgt-ct2") && error.contains("beside"),
            "{error}"
        );
        assert!(!String::from_utf8_lossy(&out.stdout).contains("Licence"));
        assert!(!home.join("models").exists());
    });
    fs::remove_dir_all(&root).unwrap();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[test]
fn models_test_help_names_how_to_test_the_active_connection() {
    let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
        .args(["models", "test", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{help}");
    assert!(
        help.contains("`connection` for the active connection"),
        "{help}"
    );
    assert!(help.contains("<ID|connection>"), "{help}");
}

#[test]
fn models_cli_lists_and_selects_catalogue_models_and_checks_downloads() {
    let root = std::env::temp_dir().join(format!("rpgt-models-cli-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let result = std::panic::catch_unwind(|| {
        let run = |args: &[&str]| {
            let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
                .args(args)
                .env("RPGMRT_HOME", &root)
                .output()
                .unwrap();
            let report = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            (out.status.success(), report)
        };
        let id = "hunyuan-hy-mt3-1-8b";
        let model = rpgt::runtime::catalogue_model(id).unwrap();
        let (ok, list) = run(&["models"]);
        assert!(ok, "{list}");
        assert!(
            list.contains(id) && list.contains("not downloaded"),
            "{list}"
        );
        let (ok, pair) = run(&["models", "--pair", "ja:en"]);
        assert!(
            ok && pair.contains("Language pair japanese → english"),
            "{pair}"
        );
        assert!(
            pair.contains("best for this pair")
                && pair
                    .lines()
                    .any(|line| line.starts_with("  ~") && line.ends_with("/min")),
            "{pair}"
        );
        for (id, expected) in [("gemma-4-12b", vec!["87.4"]), ("qwen3-8-27b", vec![])] {
            let mut lines = pair
                .lines()
                .skip_while(|line| !line.starts_with(&format!("{id} · ")));
            assert!(lines.next().is_some(), "{pair}");
            let details: Vec<_> = lines.take_while(|line| line.starts_with("  ")).collect();
            let scores: Vec<_> = details
                .iter()
                .map(|line| line.trim())
                .filter(|line| line.parse::<f64>().is_ok())
                .collect();
            assert_eq!(scores, expected, "{id}: {details:?}");
            assert!(
                details.iter().all(|line| !line.contains("chrF2")),
                "{details:?}"
            );
        }
        assert!(
            pair.lines()
                .filter(|line| line.contains("/min"))
                .all(|line| {
                    line.trim()
                        .strip_prefix('~')
                        .and_then(|value| value.strip_suffix("/min"))
                        .is_some_and(|value| value.parse::<u64>().is_ok())
                }),
            "{pair}"
        );
        let (ok, calibrated) = run(&["models", "--pair", "es:en"]);
        assert!(
            ok && calibrated.lines().any(|line| line == "  Good") && !calibrated.contains("chrF2"),
            "{calibrated}"
        );
        let (ok, same) = run(&["models", "--pair", "ja:Japanese"]);
        assert!(
            !ok && same.contains("different source and target"),
            "{same}"
        );
        let (ok, absent_test) = run(&["models", "test", id, "--pair", "ja:en"]);
        assert!(!ok && absent_test.contains("Download"), "{absent_test}");
        let (ok, unknown) = run(&["models", "download", "synthetic-unknown"]);
        assert!(!ok && unknown.contains("unavailable"), "{unknown}");
        let (ok, replaced) = run(&["models", "download", "hunyuan-hy-mt2-1-8b"]);
        assert!(!ok && replaced.contains(id), "{replaced}");
        let (ok, absent) = run(&["models", "use", id]);
        assert!(!ok && absent.contains("Download"), "{absent}");

        fs::create_dir(root.join("models")).unwrap();
        let file = root.join("models").join(&model.download.file_name);
        fs::write(&file, b"synthetic corrupt model").unwrap();
        let (ok, corrupt) = run(&["models", "download", id]);
        assert!(
            !ok && corrupt.contains("deleted unverified file"),
            "{corrupt}"
        );
        assert!(!file.exists());

        // Selection does not load the model. Startup verifies the whole pin.
        fs::File::create(file)
            .unwrap()
            .set_len(model.download.bytes)
            .unwrap();
        let (ok, selected) = run(&["models", "use", id]);
        assert!(ok && selected.contains("In use"), "{selected}");
        let cfg: serde_json::Value =
            serde_json::from_slice(&fs::read(root.join("config.json")).unwrap()).unwrap();
        assert_eq!(cfg["translator"]["managed"], id);
        let (ok, list) = run(&["models"]);
        assert!(ok && list.contains("downloaded · in use"), "{list}");
    });
    fs::remove_dir_all(root).unwrap();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[test]
fn models_cli_uses_a_tilde_only_for_estimated_pc_speeds() {
    let root = std::env::temp_dir().join(format!("rpgt-model-speeds-cli-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let result = std::panic::catch_unwind(|| {
        let hardware = rpgt::runtime::Hardware::detect();
        let model = rpgt::runtime::catalogue_model("index-translate-2b").unwrap();
        fs::write(root.join("config.json"), r#"{"cpu_only":true}"#).unwrap();
        let history = serde_json::json!({
            "version": 1,
            "measurements": [{
                "identity": {
                    "model": model.id, "sha256": model.download.sha256,
                    "backend": "CPU", "processor": hardware.cpu_model.as_deref().unwrap_or("CPU"),
                },
                "lines_per_minute": 321.0,
            }],
        });
        fs::write(root.join("model-speeds.json"), history.to_string()).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .args(["models", "--pair", "ja:en"])
            .env("RPGMRT_HOME", &root)
            .output()
            .unwrap();
        assert!(out.status.success(), "{:?}", out.stderr);
        let report = String::from_utf8(out.stdout).unwrap();
        let (measured, estimated): (Vec<_>, Vec<_>) = report
            .lines()
            .map(str::trim)
            .filter(|line| line.contains("/min"))
            .partition(|line| !line.starts_with('~'));
        assert_eq!(measured, ["321/min"], "{report}");
        assert!(!estimated.is_empty(), "{report}");
    });
    fs::remove_dir_all(root).unwrap();
    if let Err(error) = result {
        std::panic::resume_unwind(error);
    }
}

#[test]
fn models_improve_explains_that_one_model_does_everything() {
    let root = std::env::temp_dir().join(format!("rpgt-models-improve-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    fs::write(
        root.join("config.json"),
        serde_json::json!({
            "config_version": 4,
            "connections": [
                {"id": "a1", "name": "Living-room PC", "address": "http://192.168.1.50:8080", "model": "large-translate"},
                {"id": "b2", "name": "Laptop", "address": "http://192.168.1.60:8080", "model": "small"}
            ],
            "active_connection": "b2",
            "improve_model": {"connection": "a1"},
        })
        .to_string(),
    )
    .unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .args(args)
            .env("RPGMRT_HOME", &root)
            .output()
            .unwrap();
        let report = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), report)
    };
    let saved = || -> serde_json::Value {
        serde_json::from_slice(&fs::read(root.join("config.json")).unwrap()).unwrap()
    };
    let result = std::panic::catch_unwind(|| {
        let before = saved();
        let (ok, list) = run(&["models"]);
        assert!(
            ok && list.contains("The selected model does everything"),
            "{list}"
        );
        assert!(!list.contains("Improve model:"), "{list}");
        let (ok, out) = run(&["models", "improve", "Living-room PC"]);
        assert!(
            !ok && out.contains("There is no separate Improve model any more")
                && out.contains("rpgt models use"),
            "{out}"
        );
        // Nothing is written: the leftover key stays as it was, ignored.
        assert_eq!(saved(), before);
        let (_, help) = run(&["models", "--help"]);
        assert!(!help.contains("improve"), "{help}");
    });
    fs::remove_dir_all(&root).unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[test]
fn models_cli_refuses_a_conditional_licence_and_an_unsupported_pair_without_fetching() {
    let root = std::env::temp_dir().join(format!("rpgt-models-licence-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_rpgt"))
            .args(args)
            .env("RPGMRT_HOME", &root)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let report = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), report)
    };
    let id = "plamo-3-translate-0-8b";
    // No terminal to ask on and no --accept-licence: refused, nothing saved
    // or fetched.
    let (ok, report) = run(&["models", "download", id]);
    assert!(!ok, "{report}");
    assert!(
        report.contains("Licence: PLaMo Community License"),
        "{report}"
    );
    assert!(report.contains("--accept-licence"), "{report}");
    let config = fs::read_to_string(root.join("config.json")).unwrap_or_default();
    assert!(!config.contains("accepted_licences"), "{config}");
    assert!(!root
        .join("models")
        .join("plamo-3-translate-0.8b-Q4_K_M.gguf")
        .exists());
    // A pair the model does not translate is refused before anything starts.
    let (ok, report) = run(&["models", "test", id, "--pair", "english:japanese"]);
    assert!(!ok, "{report}");
    assert!(
        report.contains("translates only Japanese → English, not English → Japanese"),
        "{report}"
    );
    // Without a pair, the list names the restriction.
    let (ok, list) = run(&["models"]);
    assert!(
        ok && list.contains("Translates only Japanese → English"),
        "{list}"
    );
    let (ok, list) = run(&["models", "--pair", "ja:fr"]);
    assert!(
        ok && list.contains("Translates only Japanese → English: not for this pair"),
        "{list}"
    );
    fs::remove_dir_all(&root).unwrap();
}
