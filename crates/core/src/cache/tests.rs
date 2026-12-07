use super::*;

struct Body {
    version: u64,
    entries: Map<String, Value>,
}

fn read_body(path: &Path) -> Result<Option<Body>> {
    Ok(read_body_entries(path)?.map(|body| Body {
        version: body.version,
        entries: body
            .entries
            .ordered()
            .into_iter()
            .map(|(_, k, v)| (k.to_owned(), v.to_value()))
            .collect(),
    }))
}

/// The marker list is pair-scoped and survives a re-note without duplicating,
/// because the library groups games on exactly this file.
#[test]
fn game_markers_are_pair_scoped_and_unique() {
    let dir = std::env::temp_dir().join(format!("rpgt-seen-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    note_game_in(&dir, "Japanese", "English", "Sample Title C").unwrap();
    note_game_in(&dir, "Japanese", "English", "Sample Title C").unwrap();
    note_game_in(&dir, "Japanese", "English", "Sample Title I").unwrap();
    note_game_in(&dir, "Japanese", "Chinese", "Other Game").unwrap();
    let en = games_seen_in(&dir, "Japanese", "English").unwrap();
    assert_eq!(en.len(), 2);
    assert!(en.contains("Sample Title C") && en.contains("Sample Title I"));
    assert!(!en.contains("Other Game"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn migration_keeps_exact_backup_and_legacy_order_and_metadata() {
    let pair = tmp_path("format-version", &lang::cache_file_name("ja", "en"));
    let dir = pair.parent().unwrap();
    fs::create_dir_all(dir).unwrap();
    let first = text_key("first");
    let second = text_key("second");
    let third = text_key("third");
    let legacy = format!(
        r#"{{
  "{second}":{{"t":"Second","extension":[4,3],"meta":{{"reviewed":true,"custom":17}}}},
  "{first}":"First",
  "{third}":{{"t":"Third","meta":{{"pass":"manual"}}}}
}}"#,
    );
    fs::write(&pair, &legacy).unwrap();
    fs::write(sidecar(&pair), "Old game").unwrap();
    let mut cache = TranslationCache::at(pair.clone(), "ja", "en").unwrap();
    assert_eq!(cache.get_with_meta("first").unwrap().0, "First");
    assert_eq!(cache.get_with_meta("third").unwrap().1["reviewed"], true);
    assert_eq!(fs::read_to_string(&pair).unwrap(), legacy);
    assert!(!version_path(&pair).exists());

    cache.flush().unwrap();
    assert_eq!(fs::read_to_string(sidecar(&pair)).unwrap(), "Old game");
    assert_eq!(
        fs::read_to_string(version_path(&pair)).unwrap(),
        r#"{"version":2}"#
    );
    let backup = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains(".v1-backup-"))
        .unwrap();
    assert_eq!(fs::read_to_string(backup).unwrap(), legacy);
    let after = read_body(&pair).unwrap().unwrap();
    assert_eq!(after.version, 2);
    assert_eq!(
        after.entries.keys().collect::<Vec<_>>(),
        [&second, &first, &third]
    );
    assert_eq!(
        after.entries[&first]["meta"],
        serde_json::json!({
            "pass": "fast", "model": null, "time": null, "reviewed": false
        })
    );
    assert_eq!(
        after.entries[&second]["extension"],
        serde_json::json!([4, 3])
    );
    assert_eq!(after.entries[&second]["meta"]["custom"], 17);
    assert_eq!(after.entries[&second]["meta"]["reviewed"], true);
    assert_eq!(after.entries[&third]["meta"]["pass"], "manual");
    assert_eq!(after.entries[&third]["meta"]["reviewed"], true);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn readers_wait_for_migration_and_can_recover_either_interrupted_stage() {
    use std::sync::{mpsc, Barrier};
    let pair = tmp_path("interrupted-migration", "pair.json");
    let dir = pair.parent().unwrap();
    let writer = lock_pair(&pair).unwrap();
    let old = serde_json::json!({text_key("first"): "First"}).to_string();
    fs::write(&pair, &old).unwrap();
    backup_bytes(&pair, "v1-backup", old.as_bytes()).unwrap();
    write_stamp(&pair, 2, true).unwrap();

    let barrier = Barrier::new(5);
    std::thread::scope(|scope| {
        let (tx, rx) = mpsc::channel();
        for _ in 0..4 {
            let (tx, pair, barrier) = (tx.clone(), pair.clone(), &barrier);
            scope.spawn(move || {
                barrier.wait();
                let cache = TranslationCache::at(pair, "ja", "en").unwrap();
                tx.send(cache.get_with_meta("first").unwrap().0.to_owned())
                    .unwrap();
            });
        }
        barrier.wait();
        assert!(rx
            .recv_timeout(std::time::Duration::from_millis(50))
            .is_err());
        drop(writer); // interruption after publishing the pending stamp
        for _ in 0..4 {
            assert_eq!(rx.recv().unwrap(), "First");
        }
    });
    assert_eq!(fs::read_to_string(&pair).unwrap(), old);
    let mut cache = TranslationCache::at(pair.clone(), "ja", "en").unwrap();
    cache.flush().unwrap();
    let body = fs::read(&pair).unwrap();

    write_stamp(&pair, 2, true).unwrap(); // interruption after publishing v2 body
    let mut cache = TranslationCache::at(pair.clone(), "ja", "en").unwrap();
    assert_eq!(cache.get_with_meta("first").unwrap().0, "First");
    cache.flush().unwrap();
    assert_eq!(fs::read(&pair).unwrap(), body);
    assert_eq!(
        fs::read_to_string(version_path(&pair)).unwrap(),
        r#"{"version":2}"#
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn future_pair_versions_are_refused_before_loading_or_mutating_either_body() {
    let pair = tmp_path("future-version", &lang::cache_file_name("ja", "en"));
    let dir = pair.parent().unwrap();
    let mut cache = TranslationCache::at(pair.clone(), "ja", "en").unwrap();
    cache.put("first", "First");
    cache.flush().unwrap();
    let body = fs::read(&pair).unwrap();
    note_game_in(dir, "ja", "en", "Old game").unwrap();
    let stamp = version_path(&pair);
    let check_error = |e: anyhow::Error| {
        assert!(
            e.to_string().contains("version 3 (supports 1 through 2)"),
            "{e}"
        );
    };
    fs::write(&stamp, r#"{"version":3}"#).unwrap();
    check_error(
        TranslationCache::at(pair.clone(), "ja", "en")
            .err()
            .unwrap(),
    );
    check_error(games_seen_in(dir, "ja", "en").unwrap_err());
    check_error(note_game_in(dir, "ja", "en", "New game").unwrap_err());
    check_error(clear_pair_in(dir, "ja", "en").unwrap_err());
    cache.put("new", "New");
    check_error(cache.flush().unwrap_err());

    assert_eq!(fs::read_to_string(&stamp).unwrap(), r#"{"version":3}"#);
    assert_eq!(
        fs::read_to_string(sidecar(&pair)).unwrap(),
        "#rpgmrt-games 1\nOld game\n"
    );
    assert_eq!(fs::read(&pair).unwrap(), body);
    // A body published before its final stamp cannot be read as a downgrade.
    fs::write(&stamp, r#"{"version":2}"#).unwrap();
    let future = r#"{"$version":3,"unknownFormat":[]}"#;
    fs::write(&pair, future).unwrap();
    check_error(cache.flush().unwrap_err());
    assert_eq!(fs::read_to_string(&pair).unwrap(), future);
    fs::remove_dir_all(dir).unwrap();
}

fn tmp_path(name: &str, filename: &str) -> PathBuf {
    std::env::temp_dir()
        .join(format!("rpgt-test-{}-{name}", std::process::id()))
        .join(filename)
}

fn tmp_cache(name: &str) -> TranslationCache {
    TranslationCache::at(tmp_path(name, "pair.json"), "Japanese", "English").unwrap()
}

#[test]
fn started_identity_keeps_the_downgrade_name_without_claiming_a_namesake() {
    let dir = crate::platform::tests::TestDir::new();
    let left = dir.0.join("left/Fixture");
    let right = dir.0.join("right/Fixture");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&right).unwrap();
    note_game_in(&dir.0, "ja", "en", "Fixture").unwrap();
    let read = || StartedGames::from_records(games_seen_in(&dir.0, "ja", "en").unwrap());
    assert!(read().matches(&left, true));
    assert!(!read().matches(&left, false));
    assert!(!read().matches(&right, false));

    write_started(
        &dir.0,
        "ja",
        "en",
        "Fixture",
        Some(&game_key(&left).unwrap()),
    )
    .unwrap();
    assert!(read().matches(&left, false));
    assert!(!read().matches(&right, false));
    // A moved game keeps its status.
    assert!(read().matches(&right, true));
    // The old reader recognizes the original name and still sees v1.
    let records = games_seen_in(&dir.0, "ja", "en").unwrap();
    assert!(records.contains("Fixture"));
    assert_eq!(records.len(), 2);
    clear_pair_in(&dir.0, "ja", "en").unwrap();
    assert!(!read().matches(&left, true));
}

/// A game Translate was pressed on is started before any answer
/// exists. The mark survives a restart (a fresh read) with no pair file at
/// all, and Clear translations is what removes it.
#[test]
fn a_started_game_survives_a_reload_until_the_pair_is_cleared() {
    let dir = std::env::temp_dir().join(format!("rpgt-started-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    note_game_in(&dir, "Japanese", "English", "Sample Title S").unwrap();
    assert!(!dir.join(lang::cache_file_name("ja", "en")).exists());
    let seen = games_seen_in(&dir, "Japanese", "English").unwrap();
    assert!(seen.contains("Sample Title S"));
    assert_eq!(clear_pair_in(&dir, "Japanese", "English").unwrap(), 0);
    assert!(games_seen_in(&dir, "Japanese", "English")
        .unwrap()
        .is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `Clear cache` on the Game tab is the only operation in the tool allowed to
/// remove cached work, so the file set it removes has to be exactly this
/// pair's: the pair file, the legacy slug file that the loader would otherwise
/// merge straight back in, the sidecar that claims games, and the pair's
/// per-game folders — and nothing of any other pair's, because that file
/// belongs to a different translation.
#[test]
fn clearing_a_pair_takes_its_files_and_no_elses() {
    let dir = std::env::temp_dir().join(format!("rpgt-clear-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let keep = lang::cache_file_name("Japanese", "Chinese");
    for (s, t, body) in [
        ("Japanese", "English", r#"{"k1":"One","k2":"Two"}"#),
        ("Japanese", "Chinese", r#"{"k9":"Mine"}"#),
    ] {
        std::fs::write(dir.join(lang::cache_file_name(s, t)), body).unwrap();
        note_game_in(&dir, s, t, "Sample Title C").unwrap();
    }
    // A key the old slug-named file also holds, so the count must not double
    // it, plus one it holds alone, which must be counted because it goes too.
    std::fs::write(
        dir.join(lang::legacy_cache_file_name("ja", "en")),
        r#"{"k2":"Two","k3":"Three"}"#,
    )
    .unwrap();

    let overrides = override_dir(&dir.join(lang::cache_file_name("ja", "en")));
    fs::create_dir_all(&overrides).unwrap();
    fs::write(
        overrides.join("example.json"),
        r#"{"version":1,"entries":{}}"#,
    )
    .unwrap();
    // The game page's "Auto fixed" tile reads this folder, so a cleared
    // pair must stop claiming the lines it counted.
    let autofixed = autofixed_dir(&dir.join(lang::cache_file_name("ja", "en")));
    fs::create_dir_all(&autofixed).unwrap();
    fs::write(autofixed.join("example.json"), r#"{"version":1,"fixed":7}"#).unwrap();

    assert_eq!(clear_pair_in(&dir, "ja", "en").unwrap(), 3);
    assert!(!overrides.exists());
    assert!(
        !autofixed.exists(),
        "the Auto fixed count outlived the pair it belongs to"
    );
    assert!(overrides
        .with_added_extension("cleared")
        .join("example.json")
        .is_file());
    assert!(!dir.join(lang::cache_file_name("ja", "en")).exists());
    assert!(
        !dir.join(lang::legacy_cache_file_name("ja", "en")).exists(),
        "a legacy file left behind comes back on the next run"
    );
    let cleared = dir.join(lang::cache_file_name("ja", "en"));
    assert!(!sidecar(&cleared).exists());
    assert!(!version_path(&cleared).exists());
    assert!(version_path(&cleared)
        .with_added_extension("cleared")
        .exists());
    assert_eq!(
        fs::read_to_string(dir.join("japanese_english.json.cleared")).unwrap(),
        r#"{"k1":"One","k2":"Two"}"#,
    );
    assert_eq!(
        fs::read_to_string(dir.join("ja_en.json.cleared")).unwrap(),
        r#"{"k2":"Two","k3":"Three"}"#,
    );
    // A cleared pair claims no games, and the other pair keeps everything.
    assert!(games_seen_in(&dir, "ja", "en").unwrap().is_empty());
    assert!(dir.join(&keep).exists());
    assert!(games_seen_in(&dir, "Japanese", "Chinese")
        .unwrap()
        .contains("Sample Title C"));
    // Clearing a pair that holds nothing is not an error — the GUI offers the
    // button whether or not there is a cache yet.
    assert_eq!(clear_pair_in(&dir, "Korean", "English").unwrap(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The game page's "Auto fixed" tile reads this per game and pair, so the
/// count has to add up across batches, survive a restart, keep one game's
/// lines out of another's and another pair's, and start over when the pair
/// is cleared.
#[test]
fn autofix_totals_are_per_game_and_pair() {
    let dir = std::env::temp_dir().join(format!("rpgt-autofix-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let games: Vec<_> = ["Sample Title A", "Sample Title B"]
        .into_iter()
        .map(|name| {
            let game = dir.join(name);
            std::fs::create_dir_all(&game).unwrap();
            game
        })
        .collect();
    let [first, second] = games.as_slice() else {
        panic!("two fixture games")
    };

    assert_eq!(autofix_fixed_in(&dir, "ja", "en", first).unwrap(), 0);
    assert_eq!(
        note_autofix_fixed_in(&dir, "ja", "en", first, 4).unwrap(),
        4
    );
    assert_eq!(
        note_autofix_fixed_in(&dir, "ja", "en", first, 3).unwrap(),
        7
    );
    assert_eq!(autofix_fixed_in(&dir, "ja", "en", first).unwrap(), 7);
    assert_eq!(
        note_autofix_fixed_in(&dir, "ja", "en", second, 1).unwrap(),
        1
    );
    assert_eq!(
        autofix_fixed_in(&dir, "ja", "en", first).unwrap(),
        7,
        "another game's batch moved this game's tile"
    );
    assert_eq!(
        note_autofix_fixed_in(&dir, "ja", "fr", first, 2).unwrap(),
        2
    );

    assert_eq!(clear_pair_in(&dir, "ja", "en").unwrap(), 0);
    assert_eq!(
        autofix_fixed_in(&dir, "ja", "en", first).unwrap(),
        0,
        "a cleared pair still claims Auto fix lines"
    );
    assert_eq!(
        autofix_fixed_in(&dir, "ja", "fr", first).unwrap(),
        2,
        "clearing one pair reset another pair's count"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn put_flush_reload_roundtrip() {
    let mut c = tmp_cache("roundtrip");
    let _ = std::fs::remove_file(&c.path);
    c.put("こんにちは", "Hello");
    let mut meta = Map::new();
    meta.insert("model".into(), Value::String("test".into()));
    c.put_with_meta("こんにちは、村人", "Hello, villager", meta);
    c.flush().unwrap();
    let c2 = TranslationCache::at(c.path.clone(), "Japanese", "English").unwrap();
    assert_eq!(c2.get("こんにちは"), Some("Hello"));
    let (t, m) = c2.get_with_meta("こんにちは、村人").unwrap();
    assert_eq!(t, "Hello, villager");
    assert_eq!(m["model"], Value::String("test".into()));
    let _ = std::fs::remove_dir_all(c.path.parent().unwrap());
}

#[test]
fn drop_removes() {
    let mut c = tmp_cache("drop");
    let _ = std::fs::remove_file(&c.path);
    c.put("あ", "A");
    assert!(c.drop("あ"));
    assert!(!c.drop("あ"));
    assert_eq!(c.get("あ"), None);
    let _ = std::fs::remove_dir_all(c.path.parent().unwrap());
}

#[test]
fn shared_entry_shapes_parse() {
    // The shared format accepts both shapes.
    let dir = std::env::temp_dir().join(format!("rpgt-shapes-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("p.json");
    std::fs::write(
        &path,
        r#"{"aa": "plain", "bb": {"t": "meta", "meta": {"a": 1}}}"#,
    )
    .unwrap();
    let c = TranslationCache::at(path.clone(), "ja", "en").unwrap();
    let k_plain = text_key("aa");
    let _ = k_plain;
    // keys are sha256 of the source, so verify via the raw map instead
    assert_eq!(c.base.len(), 2);
    assert!(matches!(
        c.base.values().find(|v| v.as_str() == Some("plain")),
        Some(CacheVal::Meta { .. })
    ));
    assert!(matches!(
        c.base.values().find(|v| v.as_str() == Some("meta")),
        Some(CacheVal::Meta { .. })
    ));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stale_writers_merge_only_their_edits() {
    let mut first = tmp_cache("stale-writers");
    first.put("delete me", "old");
    first.flush().unwrap();
    let mut second = TranslationCache::at(first.path.clone(), "Japanese", "English").unwrap();
    first.put("first", "from first");
    first.drop("delete me");
    first.flush().unwrap();
    second.put("second", "from second");
    second.flush().unwrap();
    assert_eq!(second.get_with_meta("first").unwrap().0, "from first");
    assert_eq!(second.get_with_meta("second").unwrap().0, "from second");
    assert!(second.get_with_meta("delete me").is_none());
    fs::remove_dir_all(first.path.parent().unwrap()).unwrap();
}

#[test]
fn staged_updates_keep_a_backup_and_stale_deletions_leave_new_reviews() {
    let mut cache = tmp_cache("staged-updates");
    let key = text_key("source");
    cache.put("source", "Before");
    cache.flush().unwrap();

    let mut stale = TranslationCache::at(cache.path.clone(), "ja", "en").unwrap();
    stale.drop("source");
    cache.put_entry(
        "source",
        Entry::new("Human review", Provenance::new(Pass::Manual, None, true)),
    );
    cache.flush().unwrap();
    stale.flush().unwrap();
    assert_eq!(stale.get_with_meta("source").unwrap().0, "Human review");

    let dir = cache.path.parent().unwrap().to_path_buf();
    let backup = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains(".before-update-"))
        .unwrap();
    assert_eq!(
        read_body(&backup).unwrap().unwrap().entries[&key]["t"],
        "Before"
    );

    cache.put_entry(
        "source",
        Entry::new("New review", Provenance::new(Pass::Manual, None, true)),
    );
    cache.drop("source");
    cache.flush().unwrap();
    assert!(cache.get_with_meta("source").is_none());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn repeated_flushes_archive_one_session_with_the_earliest_values() {
    let mut seed = tmp_cache("one-backup-per-session");
    for index in 0..24 {
        seed.put(&format!("source {index}"), &format!("Original {index}"));
    }
    seed.flush().unwrap();
    let before = read_body(&seed.path).unwrap().unwrap().entries;

    let mut run = TranslationCache::at(seed.path.clone(), "ja", "en").unwrap();
    for index in 0..24 {
        run.put(&format!("source {index}"), &format!("Translated {index}"));
        run.put("source 0", &format!("First line, revision {index}"));
        run.flush().unwrap();
    }

    let dir = seed.path.parent().unwrap();
    let backups: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|entry| entry.to_string_lossy().contains("pair.json.before-update-"))
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(read_body(&backups[0]).unwrap().unwrap().entries, before);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn retention_prunes_only_excess_displaced_backups_for_the_same_pair() {
    let mut seed = tmp_cache("displaced-backup-retention");
    seed.put("source", "Run 0");
    seed.flush().unwrap();
    let other_backups = [
        "pair.json.v1-backup-20260101T000000.000000000Z",
        "pair.json.before-import-20260101T000000.000000000Z",
        "pair.json.cleared",
        "different.json.before-update-20260101T000000.000000000Z",
        "pair.json.before-update-not-an-archive",
    ];
    let dir = seed.path.parent().unwrap();
    for file in other_backups {
        fs::write(dir.join(file), "keep these bytes").unwrap();
    }

    let backups = || {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|entry| {
                let name = entry.file_name().unwrap().to_string_lossy();
                name.starts_with("pair.json.before-update-")
                    && !other_backups.contains(&name.as_ref())
            })
            .collect::<Vec<_>>()
    };
    let mut first = TranslationCache::at(seed.path.clone(), "ja", "en").unwrap();
    first.put("source", "Run 1");
    first.flush().unwrap();
    let first_backup = backups().pop().unwrap();

    for index in 2..=25 {
        let mut run = TranslationCache::at(seed.path.clone(), "ja", "en").unwrap();
        run.put("source", &format!("Run {index}"));
        run.flush().unwrap();
    }

    let saved: HashSet<_> = backups()
        .into_iter()
        .map(|path| {
            read_body(&path).unwrap().unwrap().entries[&text_key("source")]["t"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(
        saved,
        (5..25)
            .map(|index| format!("Run {index}"))
            .collect::<HashSet<_>>()
    );

    assert!(!first_backup.exists());
    first.put("source", "Run 1, resumed");
    first.flush().unwrap();
    assert_eq!(backups().len(), 20);
    assert_eq!(
        read_body(&first_backup).unwrap().unwrap().entries[&text_key("source")]["t"],
        "Run 0"
    );
    for file in other_backups {
        assert_eq!(
            fs::read_to_string(dir.join(file)).unwrap(),
            "keep these bytes"
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn corrupt_cache_during_run_is_not_replaced() {
    let mut cache = tmp_cache("corrupt-on-flush");
    fs::write(&cache.path, "{invalid").unwrap();
    cache.put("source", "target");
    let error = cache.flush().unwrap_err().to_string();
    assert!(
        error.contains("could not parse translation cache"),
        "{error}"
    );
    assert_eq!(fs::read(&cache.path).unwrap(), b"{invalid");
    fs::remove_dir_all(cache.path.parent().unwrap()).unwrap();
}

#[test]
fn legacy_merge_is_saved_once_and_the_original_is_backed_up() {
    let dir = std::env::temp_dir().join(format!("rpgt-legacy-cache-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(lang::cache_file_name("ja", "en"));
    let legacy = dir.join(lang::legacy_cache_file_name("ja", "en"));
    let body = serde_json::json!({text_key("legacy entry"): "from legacy"}).to_string();
    fs::write(&legacy, &body).unwrap();
    let mut cache = TranslationCache::at(path.clone(), "ja", "en").unwrap();
    assert_eq!(
        cache.get_with_meta("legacy entry").unwrap().0,
        "from legacy"
    );
    assert!(!path.exists());
    assert!(legacy.exists());
    cache.flush().unwrap();
    assert!(path.exists());
    assert!(!legacy.exists());
    assert_eq!(
        fs::read_to_string(legacy.with_extension("json.legacy-backup")).unwrap(),
        body
    );
    assert!(cache.drop("legacy entry"));
    cache.flush().unwrap();
    let cache = TranslationCache::at(path, "ja", "en").unwrap();
    assert!(cache.is_empty());
    fs::remove_dir_all(dir).unwrap();
}
#[cfg(windows)]
#[test]
fn a_case_alias_never_retires_the_active_cache_or_game_list() {
    let dir = crate::platform::tests::TestDir::new();
    let path = dir.0.join(lang::cache_file_name("Japanese", "English"));
    let alias = dir
        .0
        .join(lang::legacy_cache_file_name("Japanese", "English"));
    assert_ne!(path, alias);
    let data = serde_json::json!({text_key("fixture"): "answer"}).to_string();
    fs::write(&path, &data).unwrap();
    fs::write(sidecar(&path), "Fixture\n").unwrap();
    let mut cache = TranslationCache::at(path.clone(), "Japanese", "English").unwrap();
    assert_eq!(cache.get_with_meta("fixture").unwrap().0, "answer");
    cache.flush().unwrap(); // Publish v2 and retire only distinct legacy paths.
    let active = fs::read_to_string(&path).unwrap();
    assert_eq!(read_body(&path).unwrap().unwrap().version, PAIR_VERSION);
    let reread = TranslationCache::at(path.clone(), "Japanese", "English").unwrap();
    assert_eq!(reread.get_with_meta("fixture").unwrap().0, "answer");
    assert_eq!(fs::read_to_string(sidecar(&path)).unwrap(), "Fixture\n");
    assert!(!alias.with_added_extension("legacy-backup").exists());
    assert_eq!(clear_pair_in(&dir.0, "Japanese", "English").unwrap(), 1);
    assert_eq!(
        fs::read_to_string(path.with_added_extension("cleared")).unwrap(),
        active
    );
    assert_eq!(
        fs::read_to_string(sidecar(&path).with_added_extension("cleared")).unwrap(),
        "Fixture\n"
    );
}

#[test]
fn changed_language_aliases_merge_once_with_original_backups() {
    let dir = std::env::temp_dir().join(format!("rpgt-alias-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("portuguese_indonesian.json");
    let old = dir.join("portugusbrasil-77fed9a224_bahasaindonesia.json");
    let key = text_key("source");
    let existing = text_key("current");
    let old_data = serde_json::json!({key.clone(): "kept", existing.clone(): "stale"}).to_string();
    fs::write(&old, &old_data).unwrap();
    fs::write(
        &path,
        serde_json::json!({existing: "current answer"}).to_string(),
    )
    .unwrap();
    fs::write(sidecar(&old), "Hidden tower\n").unwrap();
    let mut migrated = TranslationCache::at(path.clone(), "Portuguese", "Indonesian").unwrap();
    assert_eq!(migrated.get_with_meta("source").unwrap().0, "kept");
    assert_eq!(
        migrated.get_with_meta("current").unwrap().0,
        "current answer"
    );
    assert!(old.exists());
    migrated.flush().unwrap();
    assert!(!old.exists());
    assert_eq!(
        fs::read_to_string(old.with_added_extension("legacy-backup")).unwrap(),
        old_data
    );
    assert_eq!(
        fs::read_to_string(sidecar(&path)).unwrap(),
        "#rpgmrt-games 1\nHidden tower\n"
    );
    migrated.drop("source");
    migrated.flush().unwrap();
    assert!(TranslationCache::at(path, "português", "Bahasa Indonesia")
        .unwrap()
        .get_with_meta("source")
        .is_none());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_alias_merge_backs_up_the_displaced_canonical_answer() {
    let dir = crate::platform::tests::TestDir::new();
    let path = dir.0.join(lang::cache_file_name("ja", "en"));
    let mut current = TranslationCache::at(path.clone(), "ja", "en").unwrap();
    current.put("source", "Canonical answer");
    current.flush().unwrap();

    let legacy_path = dir.0.join(lang::legacy_cache_file_name("ja", "en"));
    fs::write(
        &legacy_path,
        serde_json::json!({text_key("source"): {
            "t": "Reviewed legacy answer", "meta": {"reviewed": true}
        }})
        .to_string(),
    )
    .unwrap();

    current.flush().unwrap();
    assert_eq!(current.get("source"), Some("Reviewed legacy answer"));
    assert!(legacy_path.with_added_extension("legacy-backup").exists());
    let backup = fs::read_dir(&dir.0)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains(".before-update-"))
        .expect("the displaced canonical answer was archived");
    assert_eq!(
        read_body(&backup).unwrap().unwrap().entries[&text_key("source")]["t"],
        "Canonical answer"
    );
}

#[test]
fn written_precedence_checks_both_current_snapshot_and_concurrent_changes() {
    let mut fast = tmp_cache("precedence");
    let mut quality = TranslationCache::at(fast.path.clone(), "ja", "en").unwrap();
    fast.put("source", "First Fast");
    quality.put_entry(
        "source",
        Entry::new(
            "Quality",
            Provenance::new(Pass::Improved, Some("model-id"), false),
        ),
    );
    quality.flush().unwrap();
    fast.flush().unwrap();
    assert_eq!(fast.get_with_meta("source").unwrap().0, "Quality");
    fast.put("source", "Second Fast");
    assert_eq!(fast.get_with_meta("source").unwrap().0, "Quality");

    fast.put_entry(
        "source",
        Entry::new("Reviewed", Provenance::new(Pass::Manual, None, true)),
    );
    fast.flush().unwrap();
    quality.put_entry(
        "source",
        Entry::new("New Quality", Provenance::new(Pass::Improved, None, false)),
    );
    quality.flush().unwrap();
    assert_eq!(quality.get_with_meta("source").unwrap().0, "Reviewed");
    fs::remove_dir_all(fast.path.parent().unwrap()).unwrap();
}

#[test]
fn editor_save_and_undo_respect_running_translate_and_newer_reviews() {
    let mut translator = tmp_cache("editor-transaction");
    let path = translator.path.clone();
    let game = path.parent().unwrap();
    let pair = ("Japanese", "English");
    let key = text_key("source");
    let keys = (key.as_str(), "here");
    translator.put("source", "Staged Fast answer");

    let empty = EditSnapshot::default();
    let mut manual = empty.clone();
    manual.replace(
        &key,
        false,
        Entry::new("Manual draft", Provenance::new(Pass::Manual, None, false)),
    );
    edit_update_at(&path, game, pair, keys, &empty, &manual, false).unwrap();
    translator.flush().unwrap();
    let entry = translator.entry(&key).unwrap();
    assert_eq!(entry.t, "Manual draft");
    assert!(!entry.meta.reviewed);
    assert_eq!(entry.meta.pass, Pass::Manual);

    let mut review = manual.clone();
    review.replace(
        &key,
        false,
        Entry::new("Human review", Provenance::new(Pass::Manual, None, true)),
    );
    edit_update_at(&path, game, pair, keys, &manual, &review, false).unwrap();
    assert!(edit_update_at(&path, game, pair, keys, &manual, &empty, false).is_err());
    assert!(edit_update_at(&path, game, pair, keys, &manual, &manual, false).is_err());

    edit_update_at(&path, game, pair, keys, &review, &manual, false).unwrap();
    edit_update_at(&path, game, pair, keys, &manual, &empty, false).unwrap();
    assert!(TranslationCache::at(path.clone(), pair.0, pair.1)
        .unwrap()
        .entry(&key)
        .is_none());
    fs::remove_dir_all(game).unwrap();
}

#[test]
fn stale_translation_cannot_overwrite_a_review_committed_during_the_run() {
    let mut stale = tmp_cache("stale-review");
    let mut reviewer = TranslationCache::at(stale.path.clone(), "Japanese", "English").unwrap();
    let mut meta = Map::new();
    meta.insert("reviewed".into(), Value::Bool(true));
    reviewer.put_with_meta("source", "human edit", meta);
    reviewer.flush().unwrap();
    stale.put("source", "model answer");
    stale.flush().unwrap();
    let (text, meta) = stale.get_with_meta("source").unwrap();
    assert_eq!(text, "human edit");
    assert_eq!(meta["reviewed"], true);
    fs::remove_dir_all(stale.path.parent().unwrap()).unwrap();
}

/// `games.txt` carries a version line. The older unversioned
/// list still reads and gains names, a new list starts with the line,
/// and a newer version is refused.
#[test]
fn games_list_reads_the_unversioned_shape_and_refuses_a_future_version() {
    let dir = crate::platform::tests::TestDir::new();
    let pair = dir.0.join(lang::cache_file_name("ja", "en"));
    fs::write(sidecar(&pair), "Old game").unwrap();
    note_game_in(&dir.0, "ja", "en", "New game").unwrap();
    assert_eq!(
        fs::read_to_string(sidecar(&pair)).unwrap(),
        "Old game\nNew game\n"
    );
    let seen = games_seen_in(&dir.0, "ja", "en").unwrap();
    assert!(seen.contains("Old game") && seen.contains("New game") && seen.len() == 2);

    let other = dir.0.join(lang::cache_file_name("ko", "en"));
    note_game_in(&dir.0, "ko", "en", "Fresh game").unwrap();
    note_game_in(&dir.0, "ko", "en", "Fresh game").unwrap();
    assert_eq!(
        fs::read_to_string(sidecar(&other)).unwrap(),
        "#rpgmrt-games 1\nFresh game\n"
    );
    assert_eq!(
        games_seen_in(&dir.0, "ko", "en").unwrap(),
        HashSet::from(["Fresh game".to_owned()])
    );

    fs::write(sidecar(&other), "#rpgmrt-games 2\nFresh game\n").unwrap();
    let error = games_seen_in(&dir.0, "ko", "en").unwrap_err().to_string();
    assert!(error.contains("version 2"), "{error}");
    assert!(note_game_in(&dir.0, "ko", "en", "Another").is_err());
}

#[test]
fn clear_game_removes_only_that_games_entries_and_keeps_other_games_and_backups() {
    let dir = crate::platform::tests::TestDir::new();
    let game_a = dir.0.join("GameA");
    let game_b = dir.0.join("GameB");
    fs::create_dir_all(&game_a).unwrap();
    fs::create_dir_all(&game_b).unwrap();

    let pair = dir.0.join(lang::cache_file_name("Japanese", "English"));
    let mut cache = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
    cache.put("ゲームAの台詞", "Line from game A");
    cache.put("ゲームBの台詞", "Line from game B");
    cache.flush().unwrap();

    let key_a = game_key(&game_a).unwrap();
    let key_b = game_key(&game_b).unwrap();
    write_started(&dir.0, "Japanese", "English", "GameA", Some(&key_a)).unwrap();
    write_started(&dir.0, "Japanese", "English", "GameB", Some(&key_b)).unwrap();

    let ov_dir = override_dir(&pair);
    fs::create_dir_all(&ov_dir).unwrap();
    let ov_a = ov_dir.join(format!("{key_a}.json"));
    let ov_b = ov_dir.join(format!("{key_b}.json"));
    let sample_ov = serde_json::json!({
        "version": 1,
        "entries": {
            "loc1": { "source": crate::rpgmaker::text_key("ゲームAの台詞"), "entry": { "t": "Override A", "meta": { "pass": "manual", "reviewed": true } } }
        }
    });
    fs::write(&ov_a, serde_json::to_vec(&sample_ov).unwrap()).unwrap();
    fs::write(&ov_b, serde_json::to_vec(&sample_ov).unwrap()).unwrap();

    let hashes_a = HashSet::from([crate::rpgmaker::text_key("ゲームAの台詞")]);
    let cleared = clear_game_in(&dir.0, &game_a, "Japanese", "English", &hashes_a).unwrap();
    assert_eq!(cleared, 2); // 1 shared line + 1 override

    // Game A's shared line and override are gone; Game B's remain intact.
    let reloaded = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
    assert_eq!(reloaded.get("ゲームAの台詞"), None);
    assert_eq!(reloaded.get("ゲームBの台詞"), Some("Line from game B"));
    assert!(!ov_a.exists());
    assert!(ov_b.exists());

    // Started list keeps Game B and drops Game A.
    let seen = StartedGames::from_records(games_seen_in(&dir.0, "Japanese", "English").unwrap());
    assert!(!seen.matches(&game_a, true));
    assert!(seen.matches(&game_b, true));

    // Backups were created on disk for the pair cache and Game A's override.
    let has_cache_backup = fs::read_dir(&dir.0)
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().contains(".cleared-"));
    assert!(has_cache_backup, "pair cache backup must be kept");
}

#[test]
fn unchanged_flush_and_reload_do_not_reparse_pair_file() {
    let dir = crate::platform::tests::TestDir::new();
    let pair = dir.0.join("japanese_english.json");
    let seed = serde_json::json!({
        "$version": 2,
        text_key("seed"): {
            "t": "Seeded",
            "meta": {"pass": "fast", "model": null, "time": null, "reviewed": false}
        }
    });
    fs::write(&pair, serde_json::to_vec(&seed).unwrap()).unwrap();
    write_stamp(&pair, PAIR_VERSION, false).unwrap();

    assert_eq!(body_parse_count(&pair), 0);
    let mut cache = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
    assert_eq!(body_parse_count(&pair), 1);

    for i in 0..3 {
        cache.put(&format!("line-{i}"), &format!("Line {i}"));
        cache.flush().unwrap();
    }
    assert_eq!(
        body_parse_count(&pair),
        1,
        "sequential flushes on an unchanged file must not re-parse it"
    );

    let reloaded = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
    assert_eq!(
        body_parse_count(&pair),
        1,
        "reloading an unchanged file must reuse the in-memory copy"
    );
    assert_eq!(reloaded.get("seed"), Some("Seeded"));
    for i in 0..3 {
        assert_eq!(
            reloaded.get(&format!("line-{i}")),
            Some(format!("Line {i}").as_str())
        );
    }
}

#[test]
fn concurrent_writer_and_external_process_entries_are_preserved_across_flushes() {
    let dir = crate::platform::tests::TestDir::new();
    let pair = dir.0.join("japanese_english.json");

    let mut first = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
    first.put("from-first-1", "First 1");
    first.flush().unwrap();

    // Same-process second writer flushes between two flushes of `first`.
    let mut second = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
    second.put("from-second", "Second");
    second.flush().unwrap();

    first.put("from-first-2", "First 2");
    first.flush().unwrap();

    // Simulated external process atomically replaces the file (bypassing PAIR_STORE).
    let parses_before_external = body_parse_count(&pair);
    let mut raw: Map<String, Value> = serde_json::from_slice(&fs::read(&pair).unwrap()).unwrap();
    raw.insert(
        text_key("from-external"),
        serde_json::json!({
            "t": "External",
            "meta": {"pass": "fast", "model": null, "time": null, "reviewed": false}
        }),
    );
    config::atomic_write(&pair, &serde_json::to_vec(&raw).unwrap()).unwrap();

    first.put("from-first-3", "First 3");
    first.flush().unwrap();
    assert_eq!(
        body_parse_count(&pair),
        parses_before_external + 1,
        "an external atomic replacement must trigger a re-read and merge"
    );

    // Verify directly on disk that every writer's entry survived.
    let on_disk: Map<String, Value> = serde_json::from_slice(&fs::read(&pair).unwrap()).unwrap();
    assert_eq!(on_disk[&text_key("from-first-1")]["t"], "First 1");
    assert_eq!(on_disk[&text_key("from-second")]["t"], "Second");
    assert_eq!(on_disk[&text_key("from-first-2")]["t"], "First 2");
    assert_eq!(on_disk[&text_key("from-external")]["t"], "External");
    assert_eq!(on_disk[&text_key("from-first-3")]["t"], "First 3");
}

#[test]
fn each_flushed_line_reaches_disk_immediately() {
    let dir = crate::platform::tests::TestDir::new();
    let pair = dir.0.join("japanese_english.json");
    let mut cache = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();

    for i in 0..4 {
        let source = format!("crash-safe-line-{i}");
        let translated = format!("Crash safe {i}");
        cache.put(&source, &translated);
        cache.flush().unwrap();

        // Simulate reading raw disk state after an immediate crash.
        let on_disk: Map<String, Value> =
            serde_json::from_slice(&fs::read(&pair).unwrap()).unwrap();
        assert_eq!(on_disk[BODY_VERSION], Value::from(PAIR_VERSION));
        for j in 0..=i {
            let key = text_key(&format!("crash-safe-line-{j}"));
            assert_eq!(
                on_disk
                    .get(&key)
                    .and_then(|v| v.get("t"))
                    .and_then(Value::as_str),
                Some(format!("Crash safe {j}").as_str()),
                "line {j} must already be on disk immediately after flush {i}"
            );
        }
    }
}

#[test]
fn byte_identical_v2_output_across_all_meta_shapes_and_v1_still_loads() {
    let dir = crate::platform::tests::TestDir::new();
    let pair = dir.0.join("japanese_english.json");

    let k_fast = text_key("shape-fast");
    let k_fast_min = text_key("shape-fast-min");
    let k_improved = text_key("shape-improved");
    let k_quality = text_key("shape-quality");
    let k_manual_rev = text_key("shape-manual-rev");
    let k_manual_unrev = text_key("shape-manual-unrev");
    let k_imported_ext = text_key("shape-imported-ext");
    let k_outer_ext = text_key("shape-outer-ext");
    let k_reversed = text_key("shape-reversed");
    let k_plain = text_key("shape-plain");
    let k_raw = text_key("shape-raw");
    let k_added = text_key("shape-added");

    let seed = format!(
        concat!(
            "{{",
            "\"{k_fast}\":{{\"t\":\"Fast\",\"meta\":{{\"pass\":\"fast\",\"model\":\"m1\",\"time\":\"2026-01-01T00:00:00Z\",\"reviewed\":false}}}},",
            "\"{k_fast_min}\":{{\"t\":\"FastMin\",\"meta\":{{\"pass\":\"fast\",\"model\":null,\"time\":null,\"reviewed\":false}}}},",
            "\"{k_improved}\":{{\"t\":\"Improved\",\"meta\":{{\"pass\":\"improved\",\"model\":\"m2\",\"judge\":\"j1\",\"time\":\"2026-01-02T00:00:00Z\",\"reviewed\":false,\"partial\":true,\"kept\":true,\"escape_spaces\":2}}}},",
            "\"{k_quality}\":{{\"t\":\"Quality\",\"meta\":{{\"pass\":\"quality\",\"model\":\"m3\",\"time\":\"2026-01-03T00:00:00Z\",\"reviewed\":true}}}},",
            "\"{k_manual_rev}\":{{\"t\":\"ManualRev\",\"meta\":{{\"pass\":\"manual\",\"model\":null,\"time\":\"2026-01-04T00:00:00Z\",\"reviewed\":true}}}},",
            "\"{k_manual_unrev}\":{{\"t\":\"ManualUnrev\",\"meta\":{{\"pass\":\"manual\",\"model\":null,\"time\":\"2026-01-05T00:00:00Z\",\"reviewed\":false}}}},",
            "\"{k_imported_ext}\":{{\"t\":\"Imported\",\"meta\":{{\"pass\":\"imported\",\"model\":null,\"time\":null,\"reviewed\":false,\"custom\":17,\"flag\":true}}}},",
            "\"{k_outer_ext}\":{{\"t\":\"OuterExt\",\"extension\":[4,3],\"meta\":{{\"pass\":\"fast\",\"model\":null,\"time\":null,\"reviewed\":false,\"extra\":\"ok\"}}}},",
            "\"{k_reversed}\":{{\"meta\":{{\"pass\":\"fast\",\"model\":null,\"time\":null,\"reviewed\":false}},\"t\":\"Reversed\"}},",
            "\"{k_plain}\":\"Plain\",",
            "\"{k_raw}\":[1,2,3],",
            "\"$version\":2",
            "}}"
        ),
        k_fast = k_fast,
        k_fast_min = k_fast_min,
        k_improved = k_improved,
        k_quality = k_quality,
        k_manual_rev = k_manual_rev,
        k_manual_unrev = k_manual_unrev,
        k_imported_ext = k_imported_ext,
        k_outer_ext = k_outer_ext,
        k_reversed = k_reversed,
        k_plain = k_plain,
        k_raw = k_raw,
    );
    fs::write(&pair, &seed).unwrap();
    write_stamp(&pair, PAIR_VERSION, false).unwrap();

    // Load, verify every shape's readable text/metadata, add one entry, and flush.
    let mut cache = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
    assert_eq!(cache.get("shape-fast"), Some("Fast"));
    assert_eq!(cache.get("shape-fast-min"), Some("FastMin"));
    assert_eq!(cache.get("shape-improved"), Some("Improved"));
    assert_eq!(cache.get("shape-quality"), Some("Quality"));
    assert_eq!(cache.get("shape-manual-rev"), Some("ManualRev"));
    assert_eq!(cache.get("shape-manual-unrev"), Some("ManualUnrev"));
    assert_eq!(cache.get("shape-imported-ext"), Some("Imported"));
    assert_eq!(cache.get("shape-outer-ext"), Some("OuterExt"));
    assert_eq!(cache.get("shape-reversed"), Some("Reversed"));
    assert_eq!(cache.get("shape-plain"), Some("Plain"));
    assert_eq!(cache.get("shape-raw"), None);

    let added_prov = Provenance {
        pass: Pass::Improved,
        model: Some("m4".into()),
        judge: Some("j2".into()),
        time: Some("2026-01-06T00:00:00Z".into()),
        reviewed: false,
        partial: false,
        kept: false,
        escape_spaces: 1,
    };
    cache.put_entry("shape-added", Entry::new("Added", added_prov));
    cache.flush().unwrap();

    let expected_after_add = format!(
        concat!(
            "{{",
            "\"{k_fast}\":{{\"t\":\"Fast\",\"meta\":{{\"pass\":\"fast\",\"model\":\"m1\",\"time\":\"2026-01-01T00:00:00Z\",\"reviewed\":false}}}},",
            "\"{k_fast_min}\":{{\"t\":\"FastMin\",\"meta\":{{\"pass\":\"fast\",\"model\":null,\"time\":null,\"reviewed\":false}}}},",
            "\"{k_improved}\":{{\"t\":\"Improved\",\"meta\":{{\"pass\":\"improved\",\"model\":\"m2\",\"judge\":\"j1\",\"time\":\"2026-01-02T00:00:00Z\",\"reviewed\":false,\"partial\":true,\"kept\":true,\"escape_spaces\":2}}}},",
            "\"{k_quality}\":{{\"t\":\"Quality\",\"meta\":{{\"pass\":\"quality\",\"model\":\"m3\",\"time\":\"2026-01-03T00:00:00Z\",\"reviewed\":true}}}},",
            "\"{k_manual_rev}\":{{\"t\":\"ManualRev\",\"meta\":{{\"pass\":\"manual\",\"model\":null,\"time\":\"2026-01-04T00:00:00Z\",\"reviewed\":true}}}},",
            "\"{k_manual_unrev}\":{{\"t\":\"ManualUnrev\",\"meta\":{{\"pass\":\"manual\",\"model\":null,\"time\":\"2026-01-05T00:00:00Z\",\"reviewed\":false}}}},",
            "\"{k_imported_ext}\":{{\"t\":\"Imported\",\"meta\":{{\"pass\":\"imported\",\"model\":null,\"time\":null,\"reviewed\":false,\"custom\":17,\"flag\":true}}}},",
            "\"{k_outer_ext}\":{{\"t\":\"OuterExt\",\"extension\":[4,3],\"meta\":{{\"pass\":\"fast\",\"model\":null,\"time\":null,\"reviewed\":false,\"extra\":\"ok\"}}}},",
            "\"{k_reversed}\":{{\"meta\":{{\"pass\":\"fast\",\"model\":null,\"time\":null,\"reviewed\":false}},\"t\":\"Reversed\"}},",
            "\"{k_plain}\":\"Plain\",",
            "\"{k_raw}\":[1,2,3],",
            "\"{k_added}\":{{\"t\":\"Added\",\"meta\":{{\"pass\":\"improved\",\"model\":\"m4\",\"judge\":\"j2\",\"time\":\"2026-01-06T00:00:00Z\",\"reviewed\":false,\"escape_spaces\":1}}}},",
            "\"$version\":2",
            "}}"
        ),
        k_fast = k_fast,
        k_fast_min = k_fast_min,
        k_improved = k_improved,
        k_quality = k_quality,
        k_manual_rev = k_manual_rev,
        k_manual_unrev = k_manual_unrev,
        k_imported_ext = k_imported_ext,
        k_outer_ext = k_outer_ext,
        k_reversed = k_reversed,
        k_plain = k_plain,
        k_raw = k_raw,
        k_added = k_added,
    );
    assert_eq!(fs::read_to_string(&pair).unwrap(), expected_after_add);

    // Cold reload (bypass PAIR_STORE) and rewrite: must remain byte-identical.
    invalidate_cached_pair(&pair);
    let mut cold = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
    cold.flush().unwrap();
    assert_eq!(fs::read_to_string(&pair).unwrap(), expected_after_add);

    // Older v1 files (unstamped and v1-stamped) still load cleanly.
    let v1_unstamped = dir.0.join("v1_unstamped.json");
    fs::write(
        &v1_unstamped,
        format!(r#"{{"{}":"Legacy plain"}}"#, text_key("legacy-1")),
    )
    .unwrap();
    let v1_loaded = TranslationCache::at(v1_unstamped, "Japanese", "English").unwrap();
    assert_eq!(v1_loaded.get("legacy-1"), Some("Legacy plain"));

    let v1_stamped = dir.0.join("v1_stamped.json");
    fs::write(
        &v1_stamped,
        format!(
            r#"{{"{}":{{"t":"Legacy stamped","meta":{{"reviewed":true}}}}}}"#,
            text_key("legacy-2")
        ),
    )
    .unwrap();
    write_stamp(&v1_stamped, 1, false).unwrap();
    let v1_loaded2 = TranslationCache::at(v1_stamped, "Japanese", "English").unwrap();
    assert_eq!(v1_loaded2.get("legacy-2"), Some("Legacy stamped"));
    assert_eq!(
        v1_loaded2.get_with_meta("legacy-2").unwrap().1["reviewed"],
        true
    );
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn current_rss_kb() -> usize {
    let info = unsafe { libc::mallinfo2() };
    (info.uordblks.saturating_add(info.hblkhd)) / 1024
}

fn write_35k_fixture(path: &Path) {
    let mut entries = PairEntries::default();
    for i in 0..35_000usize {
        let key = text_key(&format!(
            "既存キャッシュ行第{i}番：古い森の奥で不思議な石碑を見つけた。"
        ));
        let mut meta = Map::new();
        meta.insert("pass".into(), Value::String("fast".into()));
        meta.insert("model".into(), Value::String("fixture-model".into()));
        meta.insert(
            "time".into(),
            Value::String("2026-01-01T00:00:00.000000000Z".into()),
        );
        meta.insert("reviewed".into(), Value::Bool(false));
        entries.insert(
            key,
            CacheVal::Meta {
                t: format!(
                    "Existing cached line {i}: Found a mysterious stone tablet in the forest."
                ),
                meta,
            },
        );
    }
    write_v2_body(path, &entries).unwrap();
    write_stamp(path, PAIR_VERSION, false).unwrap();
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
fn cached_pair_memory_for_35k_entries_drops_by_at_least_40_percent() {
    let dir = crate::platform::tests::TestDir::new();
    let pair = dir.0.join("japanese_english.json");
    write_35k_fixture(&pair);

    let run_child = |test_name: &str| -> usize {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--exact", "--nocapture", test_name])
            .env("RPGT_CACHE_MEM_FIXTURE", &pair)
            .output()
            .unwrap();
        let text =
            String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "child {test_name} failed:\n{text}");
        text.lines()
            .find_map(|line| line.strip_prefix("RSS_DELTA_KB="))
            .and_then(|n| n.trim().parse::<usize>().ok())
            .unwrap_or_else(|| panic!("missing RSS_DELTA_KB in output:\n{text}"))
    };

    let old_kb = run_child("cache::tests::memory_35k_old_duplicated_child");
    let new_kb = run_child("cache::tests::memory_35k_current_cached_pair_child");
    assert!(
        old_kb > 20_000,
        "unexpectedly small baseline RSS delta: {old_kb} KB"
    );
    let reduction_pct = 100.0 * (1.0 - (new_kb as f64 / old_kb as f64));
    assert!(
        new_kb * 100 <= old_kb * 60,
        "expected >=40% RSS reduction for 35k cache, got {reduction_pct:.1}% (old={old_kb} KB, new={new_kb} KB)"
    );
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
#[ignore = "runs as a child process for isolated RSS measurement"]
fn memory_35k_old_duplicated_child() {
    let path = PathBuf::from(std::env::var("RPGT_CACHE_MEM_FIXTURE").unwrap());
    let before = current_rss_kb();
    // Simulate the previous CachedPair layout: both raw Map<String, Value> and decoded HashMap<String, CacheVal>.
    let bytes = fs::read(&path).unwrap();
    let mut raw: Map<String, Value> = serde_json::from_slice(&bytes).unwrap();
    raw.shift_remove(BODY_VERSION);
    let decoded: HashMap<String, CacheVal> = raw
        .iter()
        .map(|(k, v)| (k.clone(), CacheVal::from_value(v.clone())))
        .collect();
    drop(bytes);
    let after = current_rss_kb();
    assert_eq!(raw.len(), 35_000);
    assert_eq!(decoded.len(), 35_000);
    println!("RSS_DELTA_KB={}", after.saturating_sub(before));
    drop((raw, decoded));
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[test]
#[ignore = "runs as a child process for isolated RSS measurement"]
fn memory_35k_current_cached_pair_child() {
    let path = PathBuf::from(std::env::var("RPGT_CACHE_MEM_FIXTURE").unwrap());
    let before = current_rss_kb();
    let cache = TranslationCache::at(path, "Japanese", "English").unwrap();
    let after = current_rss_kb();
    assert_eq!(cache.len(), 35_000);
    println!("RSS_DELTA_KB={}", after.saturating_sub(before));
    drop(cache);
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
#[test]
fn cached_pair_loads_35k_entries_without_duplicate_copy() {
    let dir = crate::platform::tests::TestDir::new();
    let pair = dir.0.join("japanese_english.json");
    write_35k_fixture(&pair);
    let cache = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
    assert_eq!(cache.len(), 35_000);
    assert_eq!(body_parse_count(&pair), 1);
    let warm = TranslationCache::at(pair.clone(), "Japanese", "English").unwrap();
    assert_eq!(warm.len(), 35_000);
    assert_eq!(body_parse_count(&pair), 1);
}
