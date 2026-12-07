use super::*;

#[test]
fn old_game_maps_migrate_every_combination_and_round_trip() {
    let dir = crate::platform::tests::TestDir::new();
    let path = dir.0.join("config.json");
    let mut old = serde_json::json!({
        "config_version": 4,
        "copy_mode_games": {},
        "draw_time_games": {},
        "auto_fix_games": {},
        "translation_mode": "draw_time",
        "working_copy": "full",
        "copy_mode_default": true,
        "target_language": "English",
        "future": {"nested": ["preserve", 123456789012345678901234567890u128]}
    });
    let mut expected = std::collections::BTreeMap::new();
    for copy in [None, Some(false), Some(true)] {
        for draw in [None, Some(false), Some(true)] {
            for auto_fix in [None, Some(false), Some(true)] {
                let key = format!("{:064x}", expected.len());
                for (field, value) in OLD_GAME_KEYS.into_iter().zip([copy, draw, auto_fix]) {
                    if let Some(value) = value {
                        old[field][&key] = Value::Bool(value);
                    }
                }
                let mode = match (copy, draw) {
                    (Some(true), _) => Some(GameMode::GameCopy),
                    (_, Some(true)) => Some(GameMode::ScreenOnly),
                    (Some(false), _) => Some(GameMode::LoadTime),
                    _ => None,
                };
                expected.insert(key, (mode, auto_fix));
            }
        }
    }
    fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
    let cfg = load_config_at(&path).unwrap();
    for (key, &(mode, auto_fix)) in &expected {
        assert_eq!(
            cfg.game(key).map(|g| (g.mode, g.auto_fix)),
            (mode.is_some() || auto_fix.is_some()).then_some((mode, auto_fix)),
            "{key}",
        );
    }
    assert_eq!(
        GameMode::explicit(&cfg).unwrap(),
        Some(GameMode::ScreenOnly)
    );
    assert_eq!(cfg.playing.working_copy.as_deref(), Some("full"));
    assert_eq!(cfg.extra("future"), Some(&old["future"]));
    assert_eq!(read_object(&path).unwrap().as_ref(), old.as_object());

    let changes = Map::from_iter([("gamescope".into(), false.into())]);
    save_config_at(&path, &changes).unwrap();
    let saved = read_object(&path).unwrap().unwrap();
    assert!(OLD_GAME_KEYS.iter().all(|key| !saved.contains_key(*key)));
    assert_eq!(saved["config_version"], 4);
    assert_eq!(saved["translation_mode"], old["translation_mode"]);
    assert_eq!(saved["working_copy"], old["working_copy"]);
    assert_eq!(saved["future"], old["future"]);
    assert!(!saved.contains_key("launch_width"));
    assert_eq!(
        read_object(&path.with_extension("json.v4.bak"))
            .unwrap()
            .as_ref(),
        old.as_object(),
    );
    let round_trip: Settings = serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).unwrap();
    assert_eq!(round_trip, cfg);
    let mut cfg = cfg;
    cfg.playing.gamescope = Some(false);
    assert_eq!(load_config_at(&path).unwrap(), cfg);
}

#[test]
fn a_game_edit_merges_with_the_latest_disk_record() {
    let dir = crate::platform::tests::TestDir::new();
    let path = dir.0.join("config.json");
    let old = serde_json::json!({
        "config_version": 4,
        "games": {"a": {"future_game_key": []}},
        "auto_fix_games": {"a": true},
        "copy_mode_games": {"b": true},
        "future": {"intact": true}
    });
    fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
    update_game_at(&path, "a", |game| game.mode = Some(GameMode::ScreenOnly)).unwrap();
    update_game_at(&path, "b", |game| game.auto_fix = Some(false)).unwrap();
    let cfg = load_config_at(&path).unwrap();
    let a = cfg.game("a").unwrap();
    let b = cfg.game("b").unwrap();
    assert_eq!(
        (a.mode, a.auto_fix),
        (Some(GameMode::ScreenOnly), Some(true))
    );
    assert_eq!(
        (b.mode, b.auto_fix),
        (Some(GameMode::GameCopy), Some(false))
    );
    assert_eq!(
        cfg.extra("future"),
        Some(&serde_json::json!({"intact":true}))
    );
    let disk = read_object(&path).unwrap().unwrap();
    assert_eq!(disk["games"]["a"]["future_game_key"], serde_json::json!([]));
}

#[test]
fn an_older_game_map_keeps_a_backup_with_its_source_version() {
    for version in 1..CONFIG_VERSION {
        let dir = crate::platform::tests::TestDir::new();
        let path = dir.0.join("config.json");
        let old = serde_json::json!({
            "config_version": version,
            "auto_fix_games": {"fixture": false},
        });
        fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let cfg = load_config_at(&path).unwrap();
        assert_eq!(cfg.game("fixture").unwrap().mode, None);
        assert_eq!(cfg.game("fixture").unwrap().auto_fix, Some(false));
        save_config_at(&path, &Map::from_iter([("gamescope".into(), true.into())])).unwrap();
        let backup = path.with_extension(format!("json.v{version}.bak"));
        assert_eq!(read_object(&backup).unwrap().as_ref(), old.as_object());
    }
}

#[test]
fn a_settings_file_with_a_byte_order_mark_is_read() {
    let dir = std::env::temp_dir().join(format!("rpgt-config-bom-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(&path, "\u{FEFF}{\"target_language\": \"English\"}").unwrap();
    let read = read_object(&path).unwrap().unwrap();
    assert_eq!(read["target_language"], "English");
    // A mark inside the text is still an error, not silently dropped.
    fs::write(&path, "{\"a\": 1}\u{FEFF}").unwrap();
    assert!(read_object(&path).is_err());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn migration_backs_up_settings_and_moves_the_key_to_the_mock_keychain() {
    let dir = std::env::temp_dir().join(format!("rpgt-config-translator-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.json");
    let legacy = serde_json::json!({
        "api_url": "http://127.0.0.1:11434/v1",
        "api_key": "synthetic-key",
        "model": "synthetic-model",
        "future_key": true,
    });
    fs::write(&path, legacy.to_string()).unwrap();
    let mock = std::cell::RefCell::new(std::collections::HashMap::new());
    let load = || {
        load_config_with(
            &path,
            |path, id, key| {
                assert!(!path.with_extension("json.v1.bak").exists());
                assert_eq!(
                    read_object(path).unwrap().unwrap()["api_key"],
                    "synthetic-key"
                );
                mock.borrow_mut().insert(id.to_owned(), key.to_owned());
                true
            },
            |_, id| Ok(mock.borrow().get(id).cloned()),
            |_, _| false,
        )
        .unwrap()
    };
    let effective = load();
    assert_eq!(translator(&effective).unwrap(), Translator::Endpoint);
    assert_eq!(
        effective.value("api_url").unwrap(),
        "http://127.0.0.1:11434"
    );
    assert_eq!(effective.value("api_key").unwrap(), "synthetic-key");
    assert_eq!(effective.value("model").unwrap(), "synthetic-model");
    assert_eq!(effective.value("future_key").unwrap(), true);
    let disk = read_object(&path).unwrap().unwrap();
    assert_eq!(disk["config_version"], CONFIG_VERSION);
    for key in LEGACY_CONNECTION {
        assert!(!disk.contains_key(key));
    }
    let mut expected_backup = legacy.as_object().unwrap().clone();
    expected_backup.remove("api_key");
    assert_eq!(
        read_object(&path.with_extension("json.v1.bak"))
            .unwrap()
            .unwrap(),
        expected_backup
    );

    let patch =
        |selection: Translator<'_>| Map::from_iter([(TRANSLATOR_KEY.into(), selection.setting())]);
    let managed = Translator::Managed("catalogue-model");
    save_config_at(&path, &patch(managed)).unwrap();
    let effective = load();
    assert_eq!(translator(&effective).unwrap(), managed);
    assert!(!effective.contains_key("api_key"));
    save_config_at(&path, &patch(Translator::Endpoint)).unwrap();
    assert_eq!(load().value("api_key").unwrap(), "synthetic-key");

    fs::write(&path, r#"{"managed_model":"old-model"}"#).unwrap();
    assert_eq!(
        translator(&load()).unwrap(),
        Translator::Managed("old-model")
    );
    save_config_at(&path, &patch(Translator::Endpoint)).unwrap();
    assert_eq!(translator(&load()).unwrap(), Translator::Endpoint);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unavailable_keychain_defers_legacy_migration_until_a_later_load() {
    let dir = std::env::temp_dir().join(format!("rpgt-config-deferred-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    let legacy = br#"{
  "api_url": "http://127.0.0.1:1234/v1",
  "api_key": "legacy-fixture-key",
  "model": "fixture-model"
}
"#;
    fs::write(&path, legacy).unwrap();
    let backup = path.with_extension("json.v1.bak");
    let cfg = load_config_with(
        &path,
        |_, _, key| {
            assert_eq!(key, "legacy-fixture-key");
            false
        },
        |_, _| Ok(Some("legacy-fixture-key".into())),
        |_, _| true,
    )
    .unwrap();
    assert_eq!(fs::read(&path).unwrap(), legacy);
    assert!(!backup.exists());
    assert_eq!(cfg.value("api_key").unwrap(), "legacy-fixture-key");
    assert_eq!(cfg.value("model").unwrap(), "fixture-model");
    assert_eq!(connection_key_warning(&cfg), Some("No system keychain is available, so the API key stays in config.json as before. It moves to the keychain once one is available"));

    let stored = std::cell::RefCell::new(None);
    let cfg = load_config_with(
        &path,
        |_, id, key| {
            *stored.borrow_mut() = Some((id.to_owned(), key.to_owned()));
            true
        },
        |_, id| {
            Ok(stored
                .borrow()
                .as_ref()
                .filter(|(account, _)| account == id)
                .map(|(_, key)| key.clone()))
        },
        |_, _| false,
    )
    .unwrap();
    assert_eq!(cfg.value("api_key").unwrap(), "legacy-fixture-key");
    assert!(connection_key_warning(&cfg).is_none());
    assert_eq!(
        read_object(&path).unwrap().unwrap()["config_version"],
        CONFIG_VERSION
    );
    for file in [&path, &backup] {
        assert!(!fs::read_to_string(file)
            .unwrap()
            .contains("legacy-fixture-key"));
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn new_connection_without_a_keychain_warns_that_its_key_is_session_only() {
    let dir = std::env::temp_dir().join(format!("rpgt-config-new-key-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    let profile = Connection {
        id: "fixture-profile".into(),
        name: "Fixture connection".into(),
        address: "https://fixture.example".into(),
        model: "fixture-model".into(),
        price_per_million: None,
        has_key: true,
        thinking: None,
    };
    let session = std::cell::RefCell::new(None);
    let cfg = update_connections_at(
        &path,
        |_, _, _| panic!("no legacy key to migrate"),
        |_, id| {
            assert_eq!(id, "fixture-profile");
            Ok(session.borrow().clone())
        },
        |_, id| id == "fixture-profile",
        |disk| {
            save_connection_on_disk(disk, profile, "new-fixture-key", |id, key| {
                assert_eq!(id, "fixture-profile");
                *session.borrow_mut() = Some(key.to_owned());
                false
            })
        },
    )
    .unwrap();
    assert_eq!(cfg["api_key"], "new-fixture-key");
    assert_eq!(
        connection_key_warning(&cfg.clone().into()),
        Some(keychain::SESSION_ONLY)
    );
    assert!(!fs::read_to_string(&path)
        .unwrap()
        .contains("new-fixture-key"));
    assert!(!path.with_extension("json.v1.bak").exists());

    let restarted =
        load_config_with(&path, |_, _, _| false, |_, _| Ok(None), |_, _| false).unwrap();
    assert!(!restarted.contains_key("api_key"));
    assert!(active_connection(&restarted).unwrap().unwrap().has_key);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn defaults_have_the_shared_keys() {
    let d = default_values();
    assert_eq!(d["batch_strings"], 40);
    assert_eq!(d["source_language"], "auto");
    assert!(d["max_tokens"].is_null());
    // The shipped model default is the measured fast alias, and it is only a
    // preference: an endpoint that does not serve it is fallen back from.
    assert_eq!(d["model"], Value::String(DEFAULT_MODEL.into()));
    // The GUI exposes no thinking control, so the default *is* the setting.
    assert_eq!(d["thinking_effort"], "xhigh");
    assert!(d.contains_key("text_fit_excluded_windows"));
    assert_eq!(d["api_url"], "");
}

#[test]
fn load_returns_all_default_keys() {
    let path = std::env::temp_dir().join(format!("rpgt-no-config-{}.json", std::process::id()));
    let cfg = load_config_at(&path).unwrap();
    for k in default_values().keys() {
        assert!(cfg.contains_key(k), "missing key after load: {k}");
    }
}
#[test]
fn saving_a_patch_keeps_unknown_and_explicit_keys_without_freezing_defaults() {
    let dir = std::env::temp_dir().join(format!("rpgt-config-patch-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(&path, r#"{"future_key":{"keep":true},"launch_width":1280}"#).unwrap();
    let changes = serde_json::json!({"proton": "Test build", "gamescope": false});
    save_config_at(&path, changes.as_object().unwrap()).unwrap();
    let disk = read_object(&path).unwrap().unwrap();
    assert_eq!(
        Value::Object(disk),
        serde_json::json!({"future_key":{"keep":true},"launch_width":1280,
                               "proton":"Test build","gamescope":false,"config_version":CONFIG_VERSION}),
    );
    let current = load_config_at(&path).unwrap();
    assert_eq!(current.value("source_language").unwrap(), "auto");
    assert_eq!(current.value("launch_width").unwrap(), 1280);
    assert_eq!(current.value("proton").unwrap(), "Test build");
    assert!(!current.contains_key("config_version"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_leftover_improve_model_is_ignored_and_never_becomes_the_translator() {
    let dir = std::env::temp_dir().join(format!("rpgt-config-improve-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    // A version 4 file from 1.0.0 with both models set.
    let old = serde_json::json!({"config_version": 4,
            "translator": {"managed": "index-translate-2b"},
            "improve_model": {"managed": "index-translate-9b"}, "launch_width": 1280});
    fs::write(&path, old.to_string()).unwrap();
    let loaded = load_config_at(&path).unwrap();
    assert_eq!(
        translator(&loaded).unwrap(),
        Translator::Managed("index-translate-2b")
    );
    assert_eq!(loaded.value("launch_width").unwrap(), 1280);
    // Saving other settings neither migrates the key nor fails on it.
    let changes = serde_json::json!({"gamescope": false});
    save_config_at(&path, changes.as_object().unwrap()).unwrap();
    let loaded = load_config_at(&path).unwrap();
    assert_eq!(
        translator(&loaded).unwrap(),
        Translator::Managed("index-translate-2b")
    );
    // A malformed leftover is ignored too.
    let odd = serde_json::json!({"config_version": 4, "improve_model": {"managed": ""}});
    fs::write(&path, odd.to_string()).unwrap();
    assert_eq!(
        translator(&load_config_at(&path).unwrap()).unwrap(),
        Translator::Endpoint
    );
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_switch_copies_only_the_translator_selection() {
    let mut running = Settings::from_iter([
        (TRANSLATOR_KEY.into(), Translator::Managed("a").setting()),
        ("source_language".into(), "Japanese".into()),
        ("api_url".into(), "http://old/v1".into()),
    ]);
    let chosen = Settings::from_iter([
        (TRANSLATOR_KEY.into(), Translator::Endpoint.setting()),
        (ACTIVE_CONNECTION.into(), "b".into()),
        ("model".into(), "large".into()),
        ("source_language".into(), "auto".into()),
    ]);
    assert_ne!(translator_identity(&running), translator_identity(&chosen));
    apply_translator_selection(&mut running, &chosen);
    assert_eq!(translator(&running).unwrap(), Translator::Endpoint);
    assert_eq!(running.value("model").unwrap(), "large");
    assert!(!running.contains_key("api_url"));
    assert_eq!(running.value("source_language").unwrap(), "Japanese");
    assert_eq!(translator_identity(&running), translator_identity(&chosen));
}

#[test]
fn previous_config_uses_the_new_font_default_and_keeps_explicit_sizes() {
    let dir = std::env::temp_dir().join(format!("rpgt-config-fit-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    for version in [1, 2] {
        fs::write(&path, format!(r#"{{"config_version":{version}}}"#)).unwrap();
        assert_eq!(
            load_config_at(&path)
                .unwrap()
                .value("text_fit_min_font_size")
                .unwrap(),
            8
        );
        let selected = serde_json::json!({"text_fit_min_font_size": 12, "config_version": version});
        fs::write(&path, selected.to_string()).unwrap();
        assert_eq!(
            load_config_at(&path)
                .unwrap()
                .value("text_fit_min_font_size")
                .unwrap(),
            12
        );
        let changes = serde_json::json!({"gamescope": false});
        save_config_at(&path, changes.as_object().unwrap()).unwrap();
        let saved = read_object(&path).unwrap().unwrap();
        assert_eq!(saved["text_fit_min_font_size"], 12);
        assert_eq!(saved["config_version"], CONFIG_VERSION);
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn saving_cannot_overwrite_a_broken_config() {
    let dir = std::env::temp_dir().join(format!("rpgt-config-broken-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    fs::write(&path, "{invalid").unwrap();
    let changes = serde_json::json!({"proton": "Test build"});
    assert!(save_config_at(&path, changes.as_object().unwrap()).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "{invalid");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_future_config_is_refused_and_preserved() {
    let dir = std::env::temp_dir().join(format!("rpgt-config-future-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.json");
    let body = r#"{"config_version":25,"launch_width":1280}"#;
    fs::write(&path, body).unwrap();
    let expected = "version 25 (supports 1 through 4)";
    assert!(load_config_at(&path)
        .unwrap_err()
        .to_string()
        .contains(expected));
    let changes = serde_json::json!({"launch_width": 1920});
    assert!(save_config_at(&path, changes.as_object().unwrap())
        .unwrap_err()
        .to_string()
        .contains(expected));
    assert_eq!(fs::read_to_string(&path).unwrap(), body);
    fs::remove_dir_all(dir).unwrap();
}
#[test]
fn migration_never_sends_a_detached_legacy_key_to_the_new_service() {
    let dir = std::env::temp_dir().join(format!("rpgt-config-credential-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("config.json");
    let old = "http://127.0.0.1:8001";
    let new = "http://127.0.0.1:8002";
    fs::write(
        &path,
        serde_json::json!({
            "api_url": new, "api_key_endpoint": old, "api_key": "fixture-key"
        })
        .to_string(),
    )
    .unwrap();
    let deferred = load_config_with(
        &path,
        |_, _, _| false,
        |_, _| panic!("the active, different address must never read the old key"),
        |_, _| true,
    )
    .unwrap();
    assert_eq!(deferred.value("api_url").unwrap(), new);
    assert_ne!(
        deferred.connection.api_key.as_deref().unwrap_or(""),
        "fixture-key"
    );
    assert_eq!(
        read_object(&path).unwrap().unwrap()["api_key"],
        "fixture-key"
    );
    assert!(!path.with_extension("json.v1.bak").exists());

    let account = std::cell::RefCell::new(String::new());
    let effective = load_config_with(
        &path,
        |_, id, key| {
            assert_eq!(key, "fixture-key");
            *account.borrow_mut() = id.to_owned();
            true
        },
        |_, _| panic!("the active, different address must never read the old key"),
        |_, _| true,
    )
    .unwrap();
    assert_eq!(effective.value("api_url").unwrap(), new);
    assert!(!effective.contains_key("api_key"));
    let profiles = connections(&effective).unwrap();
    assert_eq!(profiles.len(), 2);
    assert!(profiles
        .iter()
        .any(|p| p.id == *account.borrow() && p.address == old && p.has_key));
    for data in [path.clone(), path.with_extension("json.v1.bak")] {
        assert!(!fs::read_to_string(data).unwrap().contains("fixture-key"));
    }
    fs::remove_dir_all(dir).unwrap();
}
