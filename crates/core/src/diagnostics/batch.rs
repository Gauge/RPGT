//! `rpgt diagnose --batch <folder> --jobs N`: one run per MV/MZ game,
//! then a table across games that ranks mechanisms by how many games they
//! affect.
//!
//! `batch.json` and `batch.md` contain no game text and no game names: games
//! are labelled "Sample Title A", "B", … and the mapping to folders stays in
//! the local `games.json` beside them.

use super::issues::{self, Issue, KINDS};
use super::{runlog, Driver, Mode};
use crate::config::Settings;
use crate::detect::Game;
use anyhow::{ensure, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(crate) fn label(index: usize) -> String {
    let mut letters = String::new();
    let mut index = index as i64;
    while index >= 0 {
        letters.insert(0, char::from(b'A' + (index % 26) as u8));
        index = index / 26 - 1;
    }
    format!("Sample Title {letters}")
}

/// One game's result, for the table.
pub(crate) struct GameResult {
    pub label: String,
    pub run: Option<String>,
    pub status: String,
    pub info: Value,
    pub issues: Vec<Issue>,
    /// The release this game is a variant of (language or platform builds
    /// share their data's structure), for counting games affected once.
    pub release: Option<String>,
}

/// A text-free fingerprint of a game's data structure: map sizes, event
/// places and page counts, and database lengths. Language and platform
/// variants of one release share it; their text differs.
pub(crate) fn release_fingerprint(game: &Game) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut files = game.data_files();
    files.sort();
    let mut hash = Sha256::new();
    let mut maps = 0;
    for file in &files {
        let name = file.rsplit('/').next().unwrap_or(file);
        let Ok(data) = crate::engine::mvmz::explorer::extracted_document(game, &game.path, name)
        else {
            continue;
        };
        let is_map = name.starts_with("Map") && name != "MapInfos.json";
        if is_map {
            maps += 1;
            hash.update(format!("{name}:{}x{};", data["width"], data["height"]));
            for event in data["events"].as_array().into_iter().flatten() {
                if event.is_object() {
                    hash.update(format!(
                        "{},{},{},{};",
                        event["id"],
                        event["x"],
                        event["y"],
                        event["pages"].as_array().map_or(0, Vec::len)
                    ));
                }
            }
        } else if let Some(rows) = data.as_array() {
            if matches!(
                name,
                "Actors.json"
                    | "Classes.json"
                    | "Skills.json"
                    | "Items.json"
                    | "Weapons.json"
                    | "Armors.json"
                    | "Enemies.json"
                    | "Troops.json"
                    | "States.json"
                    | "CommonEvents.json"
                    | "Tilesets.json"
            ) {
                hash.update(format!("{name}:{};", rows.len()));
            }
        }
    }
    (maps > 0).then(|| format!("{:x}", hash.finalize())[..16].to_owned())
}

/// The text-free batch summary.
pub(crate) fn summary(
    results: &[GameResult],
    mode: Mode,
    driver: Driver,
    minutes: u64,
    seed: u32,
    skipped: usize,
) -> Value {
    let mut statuses = BTreeMap::<String, usize>::new();
    let mut kinds = BTreeMap::<String, (usize, u64)>::new();
    let mut mechanisms = BTreeMap::<String, Value>::new();
    let (mut seen, mut total, mut past) = (0u64, 0u64, 0usize);
    let (mut in_context, mut maps_in_play, mut events, mut stuck) = (0u64, 0u64, 0u64, 0u64);
    let mut releases = BTreeMap::<String, String>::new();
    let mut games = Vec::new();
    for result in results {
        *statuses.entry(result.status.clone()).or_default() += 1;
        let progress = &result.info["progress"];
        let past_title = progress["past_title"] == true;
        past += usize::from(past_title);
        let coverage = &result.info["coverage"];
        seen += coverage["dialogue_seen"].as_u64().unwrap_or(0);
        in_context += coverage["dialogue_in_context"].as_u64().unwrap_or(0);
        total += coverage["dialogue_total"].as_u64().unwrap_or(0);
        maps_in_play += progress["maps_in_play"].as_u64().unwrap_or(0);
        events += progress["events_interacted"].as_u64().unwrap_or(0);
        stuck += progress["stuck"].as_u64().unwrap_or(0);
        let mut by_kind = BTreeMap::<&str, usize>::new();
        for issue in &result.issues {
            *by_kind.entry(issue.kind.as_str()).or_default() += 1;
            let kind = kinds.entry(issue.kind.clone()).or_default();
            kind.0 += 1;
            kind.1 += issue.count;
            let row = mechanisms
                .entry(issue.fingerprint.clone())
                .or_insert_with(|| {
                    let mechanism = issues::batch_mechanism(&issue.mechanism);
                    let fix = issues::fix_route(
                        &issue.kind,
                        mechanism["route"].as_str().unwrap_or(""),
                        mechanism["stage"].as_str().unwrap_or(""),
                        mechanism["site"]["window"].as_str().unwrap_or(""),
                    );
                    json!({
                        "fingerprint": issue.fingerprint, "kind": issue.kind,
                        "route": mechanism["route"], "stage": mechanism["stage"],
                        "mechanism": mechanism, "fix_route": fix.component,
                        "regression_test": fix.test,
                        "severity": issues::severity(&issue.kind, &mechanism),
                        "games": {}, "releases": {}, "issues": 0, "sightings": 0,
                        "in_context": 0,
                    })
                });
            row["issues"] = json!(row["issues"].as_u64().unwrap_or(0) + 1);
            row["sightings"] = json!(row["sightings"].as_u64().unwrap_or(0) + issue.count);
            if row["games"].get(&result.label).is_none() {
                row["games"][&result.label] = json!(issue.id);
            }
            let release = result
                .release
                .clone()
                .unwrap_or_else(|| result.label.clone());
            row["releases"][release] = json!(true);
            if issue.seen.context.as_deref() == Some("in-context") {
                row["in_context"] = json!(row["in_context"].as_u64().unwrap_or(0) + 1);
            }
        }
        // The first game of each release names the group.
        let variant_of = result.release.as_ref().and_then(|release| {
            let first = releases
                .entry(release.clone())
                .or_insert_with(|| result.label.clone());
            (*first != result.label).then(|| first.clone())
        });
        games.push(json!({
            "label": result.label, "run": result.run, "status": result.status,
            "past_title": past_title, "variant_of": variant_of,
            "maps_in_play": progress["maps_in_play"], "maps_jumped": progress["maps_jumped"],
            "events_interacted": progress["events_interacted"], "stuck": progress["stuck"],
            "dialogue_in_context": coverage["dialogue_in_context"],
            "maps_entered": progress["maps_entered"], "maps_swept": progress["maps_swept"],
            "menus": progress["menus"], "battles": progress["battles"],
            "freezes": progress["freezes"],
            "dialogue_seen": coverage["dialogue_seen"], "dialogue_total": coverage["dialogue_total"],
            "issues_by_kind": by_kind,
        }));
    }
    let mut ranked: Vec<Value> = mechanisms
        .into_values()
        .map(|mut row| {
            // Variants of one release count once.
            let affected = row["releases"].as_object().map_or(0, Map::len);
            row["games_affected"] = json!(affected);
            row["runs_affected"] = json!(row["games"].as_object().map_or(0, Map::len));
            row.as_object_mut().map(|row| row.remove("releases"));
            let examples: Vec<Value> = row["games"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(game, issue)| json!({"game": game, "issue": issue}))
                .collect();
            row["examples"] = json!(examples);
            row.as_object_mut().map(|row| row.remove("games"));
            row
        })
        .collect();
    ranked.sort_by(|a, b| {
        b["games_affected"]
            .as_u64()
            .cmp(&a["games_affected"].as_u64())
            .then(b["issues"].as_u64().cmp(&a["issues"].as_u64()))
            .then(b["sightings"].as_u64().cmp(&a["sightings"].as_u64()))
            .then(a["fingerprint"].as_str().cmp(&b["fingerprint"].as_str()))
    });
    json!({
        "v": 1, "rpgmrt": crate::version(), "mode": mode.name(), "driver": driver.name(),
        "minutes": minutes, "seed": seed, "games_run": results.len(), "games_skipped": skipped,
        "past_title": past, "statuses": statuses,
        "issues_by_kind": kinds.iter().map(|(kind, (issues, sightings))| {
            (kind.clone(), json!({"issues": issues, "sightings": sightings}))
        }).collect::<Map<_, _>>(),
        "coverage": {"dialogue_seen": seen, "dialogue_total": total,
            "share": (total > 0).then(|| seen as f64 / total as f64),
            "dialogue_in_context": in_context,
            "in_context_share": (total > 0).then(|| in_context as f64 / total as f64)},
        "play": {"maps_in_play": maps_in_play, "events_interacted": events, "stuck": stuck},
        "releases": releases.len(),
        "games": games, "mechanisms": ranked,
    })
}

fn describe(mechanism: &Value) -> String {
    let mut parts = Vec::new();
    for key in [
        "stage",
        "location",
        "command",
        "category",
        "codes",
        "reason",
        "operation",
        "error_type",
        "folder",
        "extension",
    ] {
        let value = &mechanism[key];
        if !value.is_null() && value != &json!([]) {
            let shown = value
                .as_str()
                .map_or_else(|| value.to_string(), str::to_owned);
            parts.push(format!("{key} {shown}"));
        }
    }
    if let Some(window) = mechanism["site"]["window"].as_str() {
        parts.push(format!("window {window}"));
    }
    if let Some(draw) = mechanism["site"]["draw"].as_str() {
        parts.push(format!("draw {draw}"));
    }
    if let Some(frames) = mechanism["frames"].as_array() {
        let names: Vec<String> = frames
            .iter()
            .filter_map(|frame| {
                Some(format!(
                    "{}{}",
                    frame["window"]
                        .as_str()
                        .map(|w| format!("{w}."))
                        .unwrap_or_default(),
                    frame["method"].as_str()?
                ))
            })
            .take(3)
            .collect();
        if !names.is_empty() {
            parts.push(format!("frames {}", names.join(" > ")));
        }
    }
    if let Value::Object(plugin) = &mechanism["plugin"] {
        let name = plugin
            .get("plugin")
            .and_then(Value::as_str)
            .unwrap_or("plugin");
        let overrides = plugin
            .get("overrides")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|list| !list.is_empty());
        parts.push(match overrides {
            Some(list) => format!("{name} (overrides {list})"),
            None => name.to_owned(),
        });
    }
    parts.join("; ").replace('|', "/")
}

pub(crate) fn markdown(summary: &Value, top: usize) -> String {
    let mut out = String::from("# Diagnostics batch\n\n");
    out.push_str(&format!(
        "RPGT {}, {} mode, {} driver, {} minute(s) per game, seed {}. Games run: {} (skipped, not MV/MZ or unreadable: {}). Past the title: {} of {}.\n\n",
        summary["rpgmrt"].as_str().unwrap_or("?"),
        summary["mode"].as_str().unwrap_or("?"),
        summary["driver"].as_str().unwrap_or("sweep"),
        summary["minutes"], summary["seed"], summary["games_run"], summary["games_skipped"],
        summary["past_title"], summary["games_run"],
    ));
    let coverage = &summary["coverage"];
    out.push_str(&format!(
        "Dialogue coverage: {} of {} distinct extracted dialogue lines seen on screen ({}).\n\n",
        coverage["dialogue_seen"],
        coverage["dialogue_total"],
        coverage["share"]
            .as_f64()
            .map_or("—".into(), |share| format!("{:.1}%", share * 100.0)),
    ));
    out.push_str(&format!(
        "In context (seen in play): {} of {} ({}). Maps reached in play: {}. Events interacted with: {}. Stuck: {}. Releases (variants grouped): {}.\n\n",
        coverage["dialogue_in_context"].as_u64().unwrap_or(0),
        coverage["dialogue_total"],
        coverage["in_context_share"]
            .as_f64()
            .map_or("—".into(), |share| format!("{:.1}%", share * 100.0)),
        summary["play"]["maps_in_play"].as_u64().unwrap_or(0),
        summary["play"]["events_interacted"].as_u64().unwrap_or(0),
        summary["play"]["stuck"].as_u64().unwrap_or(0),
        summary["releases"].as_u64().unwrap_or(0),
    ));
    out.push_str("## End statuses\n\n| Status | Games |\n|---|---:|\n");
    for (status, count) in summary["statuses"].as_object().into_iter().flatten() {
        out.push_str(&format!("| {status} | {count} |\n"));
    }
    out.push_str("\n## Issues by kind\n\n| Kind | Issues | Sightings |\n|---|---:|---:|\n");
    for kind in KINDS {
        if let Some(row) = summary["issues_by_kind"].get(*kind) {
            out.push_str(&format!(
                "| {kind} | {} | {} |\n",
                row["issues"], row["sightings"]
            ));
        }
    }
    out.push_str(&format!(
        "\n## Top {top} mechanisms by games affected\n\nGames counts each release once (language and platform variants grouped); In context counts issues seen in play.\n\n| # | Fingerprint | Kind | Route | Mechanism | Fix route | Games | Issues | In context | Example |\n|---:|---|---|---|---|---|---:|---:|---:|---|\n"
    ));
    for (index, row) in summary["mechanisms"]
        .as_array()
        .into_iter()
        .flatten()
        .take(top)
        .enumerate()
    {
        let example = row["examples"][0]["issue"].as_str().unwrap_or("—");
        out.push_str(&format!(
            "| {} | `{}` | {} | {} | {} | {} | {} | {} | {} | `{}` |\n",
            index + 1,
            row["fingerprint"].as_str().unwrap_or(""),
            row["kind"].as_str().unwrap_or(""),
            row["route"].as_str().unwrap_or("—"),
            describe(&row["mechanism"]),
            row["fix_route"].as_str().unwrap_or(""),
            row["games_affected"],
            row["issues"],
            row["in_context"].as_u64().unwrap_or(0),
            example,
        ));
    }
    out.push_str("\n## Games\n\n| Game | Variant of | Status | Past title | Maps entered / swept | Maps in play | Events | Dialogue seen / total | In context | Stuck | Issues |\n|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|\n");
    for game in summary["games"].as_array().into_iter().flatten() {
        let issues: u64 = game["issues_by_kind"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(_, n)| n.as_u64())
            .sum();
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} / {} | {} | {} | {} / {} | {} | {} | {} |\n",
            game["label"].as_str().unwrap_or(""),
            game["variant_of"].as_str().unwrap_or("—"),
            game["status"].as_str().unwrap_or(""),
            if game["past_title"] == true {
                "yes"
            } else {
                "no"
            },
            game["maps_entered"],
            game["maps_swept"],
            game["maps_in_play"].as_u64().unwrap_or(0),
            game["events_interacted"].as_u64().unwrap_or(0),
            game["dialogue_seen"],
            game["dialogue_total"],
            game["dialogue_in_context"].as_u64().unwrap_or(0),
            game["stuck"].as_u64().unwrap_or(0),
            issues,
        ));
    }
    out
}

/// MV/MZ games directly inside `folder`, in name order.
fn games(folder: &Path) -> Result<(Vec<Game>, usize)> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(folder)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_dir())
        .collect();
    entries.sort();
    let mut found = Vec::new();
    let mut skipped = 0;
    for path in entries {
        match Game::detect(&path.to_string_lossy()) {
            Ok(game) if super::disabled_reason(game.engine).is_none() => found.push(game),
            _ => skipped += 1,
        }
    }
    Ok((found, skipped))
}

/// Resolve the existing part before creating anything. A configured data
/// directory may be relative or have an ancestor that is a symlink.
fn batch_destination(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    for ancestor in absolute.ancestors() {
        match ancestor.canonicalize() {
            Ok(parent) => {
                let rest = absolute.strip_prefix(ancestor)?;
                ensure!(
                    rest.components()
                        .all(|component| matches!(component, Component::Normal(_))),
                    "Invalid path for diagnostics output."
                );
                return Ok(parent.join(rest));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("No accessible parent for diagnostics output.")
}

fn outside_originals(destination: &Path, originals: &[PathBuf]) -> Result<()> {
    for original in originals {
        match original.canonicalize() {
            Ok(original) => ensure!(
                !destination.starts_with(original),
                "Cannot write batch diagnostics inside an original game."
            ),
            // A removed original cannot contain an existing destination.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

pub(crate) fn cli(
    folder: &Path,
    cfg: &Settings,
    mode: Mode,
    minutes: u64,
    seed: u32,
    driver: Driver,
    jobs: usize,
) -> Result<()> {
    ensure!(
        !crate::platform::diagnostic::needs_visible(),
        "Batch diagnostics need a headless session (gamescope)."
    );
    let (games, skipped) = games(folder)?;
    ensure!(
        !games.is_empty(),
        "No RPG Maker MV or MZ games in {}.",
        folder.display()
    );
    let id = crate::platform::diagnostic::random_id()?;
    let dir = runlog::runs_dir().join(format!(
        "batch-{}-{}",
        chrono::Utc::now().format("%Y-%m-%d"),
        &id[..8]
    ));
    let dir = batch_destination(&dir)?;
    let originals: Vec<_> = games.iter().map(|game| game.path.clone()).collect();
    outside_originals(&dir, &originals)?;
    std::fs::create_dir_all(dir.parent().context("batch needs a parent folder")?)?;
    std::fs::create_dir(&dir)?;
    println!(
        "Batch: {} game(s), {} mode, {} driver, {} minute(s) each, {} job(s); results in {}",
        games.len(),
        mode.name(),
        driver.name(),
        minutes,
        jobs,
        dir.display()
    );
    let interrupt = crate::platform::InterruptFlag::install()?;
    let queue = Arc::new(Mutex::new(
        games
            .into_iter()
            .enumerate()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>(),
    ));
    let results = Arc::new(Mutex::new(
        Vec::<(usize, PathBuf, Option<String>, String)>::new(),
    ));
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            let queue = Arc::clone(&queue);
            let results = Arc::clone(&results);
            let interrupt = &interrupt;
            scope.spawn(move || loop {
                let Some((index, game)) = queue.lock().expect("batch queue").pop() else {
                    break;
                };
                if interrupt.is_set() {
                    break;
                }
                println!("{} starting", label(index));
                let outcome = super::request_for(&game, cfg, Some(mode), minutes, seed).and_then(
                    |mut request| {
                        request.options.driver = driver;
                        super::diagnose(request, cfg, &|| interrupt.is_set(), &mut |_| {})
                    },
                );
                let (run, status) = match outcome {
                    Ok(result) => (
                        result
                            .run_dir()
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned()),
                        result.status.clone(),
                    ),
                    Err(error) => {
                        eprintln!("{}: {error:#}", label(index));
                        (None, "harness-error".to_owned())
                    }
                };
                println!("{} {status}", label(index));
                results.lock().expect("batch results").push((
                    index,
                    game.path.clone(),
                    run,
                    status,
                ));
            });
        }
    });
    let mut finished = Arc::try_unwrap(results)
        .map_err(|_| anyhow::anyhow!("batch workers still running"))?
        .into_inner()
        .map_err(|_| anyhow::anyhow!("batch results lock poisoned"))?;
    finished.sort_by_key(|(index, ..)| *index);
    let entries = finished
        .into_iter()
        .map(|(index, path, run, status)| (label(index), path, run, status))
        .collect();
    write_tables(&dir, entries, mode, driver, minutes, seed, skipped)
}

type Entry = (String, PathBuf, Option<String>, String);

/// A batch references only run IDs in its own diagnostics directory,
/// including when the batch and its runs were moved together.
fn batch_run_dir(batch: &Path, run: &str) -> Result<PathBuf> {
    let path = Path::new(run);
    ensure!(
        matches!(path.components().next(), Some(Component::Normal(name)) if name == path.as_os_str()),
        "Expected a run ID beside the diagnostic batch."
    );
    let expected = batch
        .parent()
        .context("batch needs a parent folder")?
        .join(path);
    ensure!(
        expected.canonicalize()? == expected,
        "A batch run must be a real folder beside the diagnostic batch."
    );
    Ok(expected)
}

/// Write batch.json, batch.md and the local games.json from finished runs.
fn write_tables(
    dir: &Path,
    entries: Vec<Entry>,
    mode: Mode,
    driver: Driver,
    minutes: u64,
    seed: u32,
    skipped: usize,
) -> Result<()> {
    let mut local = Map::new();
    let mut rows = Vec::new();
    let mut names = BTreeSet::new();
    for (label, path, run, status) in entries {
        local.insert(
            label.clone(),
            json!({"path": path, "run": run, "status": status}),
        );
        let (info, issues) = match &run {
            Some(run) => {
                let dir = batch_run_dir(dir, run)?;
                let (meta, info) = runlog::load_meta(&dir)?;
                names.insert(meta.title.clone());
                (info, runlog::load_issues(&dir)?)
            }
            None => (Value::Null, Vec::new()),
        };
        if let Some(name) = path.file_name() {
            names.insert(name.to_string_lossy().into_owned());
        }
        let status = info["status"].as_str().map_or(status, str::to_owned);
        let release = Game::detect(&path.to_string_lossy())
            .ok()
            .and_then(|game| release_fingerprint(&game));
        rows.push(GameResult {
            label,
            run,
            status,
            info,
            issues,
            release,
        });
    }
    let summary = summary(&rows, mode, driver, minutes, seed, skipped);
    let text = serde_json::to_string_pretty(&summary)?;
    let markdown = markdown(&summary, 15);
    check_text_free(&[&text, &markdown], &names)?;
    crate::config::atomic_write(&dir.join("batch.json"), text.as_bytes())?;
    crate::config::atomic_write(&dir.join("batch.md"), markdown.as_bytes())?;
    crate::config::atomic_write(
        &dir.join("games.json"),
        serde_json::to_string_pretty(&json!({"v": super::issues::VERSION, "games": local}))?
            .as_bytes(),
    )?;
    println!(
        "Batch table (no game text): {}",
        dir.join("batch.md").display()
    );
    println!(
        "Batch data (no game text): {}",
        dir.join("batch.json").display()
    );
    println!("Game labels (local): {}", dir.join("games.json").display());
    Ok(())
}

/// Reclassify every run of a batch from what it recorded, then rewrite
/// the tables.
pub(crate) fn rebuild(dir: &Path, cfg: &Settings) -> Result<()> {
    let dir = dir.canonicalize()?;
    let local = read_games(&dir)?;
    let previous: Value = serde_json::from_slice(&std::fs::read(dir.join("batch.json"))?)?;
    runlog::check_v(&previous, "diagnostics batch.json")?;
    let mut entries = Vec::new();
    let mut runs = Vec::new();
    let mut originals = Vec::new();
    for (label, entry) in local {
        let run = entry["run"].as_str().map(str::to_owned);
        if let Some(run) = &run {
            let run_dir = batch_run_dir(&dir, run)?;
            let (meta, _) = runlog::load_meta(&run_dir)?;
            originals.push(meta.game);
            runs.push(run_dir);
        }
        let status = previous["games"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|game| game["label"] == label.as_str())
            .and_then(|game| game["status"].as_str())
            .or(entry["status"].as_str())
            .unwrap_or("harness-error")
            .to_owned();
        let path = PathBuf::from(entry["path"].as_str().context("batch game has no path")?);
        originals.push(path.clone());
        entries.push((label, path, run, status));
    }
    // Check every destination before rewriting any run or batch.
    outside_originals(&dir, &originals)?;
    for run in &runs {
        outside_originals(run, &originals)?;
    }
    for run in &runs {
        runlog::rebuild_run(
            run.to_str().context("non-Unicode diagnostic run path")?,
            cfg,
        )?;
    }
    // Labels sort as A, B, …, Z, AA: by length, then by letters.
    entries.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then(a.0.cmp(&b.0)));
    let mode = if previous["mode"] == "real" {
        Mode::Real
    } else {
        Mode::Marker
    };
    // Batches from before play mode were sweeps.
    let driver = Driver::parse(previous["driver"].as_str().unwrap_or("sweep"))?;
    write_tables(
        &dir,
        entries,
        mode,
        driver,
        previous["minutes"].as_u64().unwrap_or(super::MINUTES),
        previous["seed"].as_u64().unwrap_or(1) as u32,
        previous["games_skipped"].as_u64().unwrap_or(0) as usize,
    )
}

/// The local `games.json`: label → path, run and status. It is now
/// `{"v": 1, "games": {…}}`; older batches wrote the bare map.
pub(crate) fn read_games(dir: &Path) -> Result<Map<String, Value>> {
    let path = dir.join("games.json");
    let root: Map<String, Value> = serde_json::from_slice(
        &std::fs::read(&path).with_context(|| format!("no games.json in {}", dir.display()))?,
    )?;
    if !root.contains_key("v") {
        return Ok(root);
    }
    runlog::check_v(&Value::Object(root.clone()), "diagnostics games.json")?;
    root.get("games")
        .and_then(Value::as_object)
        .cloned()
        .context("diagnostics games.json has no games")
}

/// Refuse to write a batch file that names a game.
fn check_text_free(outputs: &[&str], names: &BTreeSet<String>) -> Result<()> {
    for name in names.iter().filter(|name| name.trim().chars().count() >= 6) {
        for output in outputs {
            ensure!(
                !output.contains(name.trim()),
                "A batch file would contain a game name; nothing was written."
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostics::issues::{FixRoute, Repro, SeenAt, Source, Text};

    fn issue(id: &str, kind: &str, fingerprint: &str, secret: &str) -> Issue {
        Issue {
            id: id.into(),
            kind: kind.into(),
            severity: "medium".into(),
            seen: SeenAt {
                map: Some(3),
                window: Some(format!("Window_{secret}")),
                ..SeenAt::default()
            },
            source: Source {
                route: "data".into(),
                data_file: Some(format!("data/{secret}.json")),
                json_path: Some("/1/name".into()),
                ..Source::default()
            },
            text: Text {
                source: Some(secret.into()),
                shown: Some(secret.into()),
                cache: Some(secret.into()),
            },
            fingerprint: fingerprint.into(),
            mechanism: json!({"kind": kind, "route": "data", "stage": "not-extracted",
                "location": "other data file /#/*", "site": {"window": "custom-window"},
                "plugin": {"plugin": "custom plugin", "overrides": ["Window_Base.drawText"]}}),
            location: format!("data/{secret}.json /1/name"),
            fix_route: FixRoute {
                component: "extractor rule".into(),
                test: "extract".into(),
            },
            repro: Repro::default(),
            count: 2,
            first_seen: None,
        }
    }

    #[test]
    fn batch_files_rank_by_games_then_count_and_contain_no_game_text() {
        let canaries = ["Q8v4X3s2K9", "W7z5J1f9Y2", "H4k2V8x3Q7"];
        let info = json!({"progress": {"past_title": true, "maps_entered": 2},
            "coverage": {"dialogue_seen": 3, "dialogue_total": 10}});
        let results = vec![
            GameResult {
                label: label(0),
                run: Some("2026-11-25-aaaaaaaaaaaa".into()),
                status: "game-budget".into(),
                info: info.clone(),
                release: None,
                issues: vec![
                    issue(
                        "2026-11-25-aaaaaaaaaaaa-0001",
                        "untranslated",
                        "f-common",
                        canaries[0],
                    ),
                    issue(
                        "2026-11-25-aaaaaaaaaaaa-0002",
                        "overflow",
                        "f-once",
                        canaries[0],
                    ),
                    issue(
                        "2026-11-25-aaaaaaaaaaaa-0003",
                        "overflow",
                        "f-once",
                        canaries[0],
                    ),
                ],
            },
            GameResult {
                label: label(1),
                run: Some("2026-11-25-bbbbbbbbbbbb".into()),
                status: "froze".into(),
                info,
                release: None,
                issues: vec![issue(
                    "2026-11-25-bbbbbbbbbbbb-0001",
                    "untranslated",
                    "f-common",
                    canaries[1],
                )],
            },
        ];
        let summary = summary(&results, Mode::Marker, Driver::Play, 10, 1, 1);
        assert_eq!(summary["mechanisms"][0]["fingerprint"], "f-common");
        assert_eq!(summary["mechanisms"][0]["games_affected"], 2);
        assert_eq!(summary["mechanisms"][1]["issues"], 2);
        assert_eq!(summary["coverage"]["dialogue_seen"], 6);
        assert_eq!(summary["past_title"], 2);
        let text = serde_json::to_string(&summary).unwrap();
        let markdown = markdown(&summary, 15);
        for output in [&text, &markdown] {
            for canary in canaries {
                for piece in canary.as_bytes().windows(4) {
                    assert!(!output.as_bytes().windows(4).any(|window| window == piece));
                }
            }
        }
        assert!(
            markdown.contains("| 1 | `f-common` | untranslated | data |"),
            "{markdown}"
        );
        assert!(markdown.contains("Sample Title B"));
        let names = BTreeSet::from(["My Secret Game".to_owned()]);
        assert!(check_text_free(&[&markdown], &names).is_ok());
        assert!(check_text_free(&["x My Secret Game y"], &names).is_err());
        assert_eq!(label(26), "Sample Title AA");
        // Two variants of one release count as one game affected.
        let mut variants = results;
        for result in &mut variants {
            result.release = Some("same-release".into());
        }
        let grouped = super::summary(&variants, Mode::Marker, Driver::Play, 10, 1, 1);
        assert_eq!(grouped["mechanisms"][0]["games_affected"], 1);
        assert_eq!(grouped["mechanisms"][0]["runs_affected"], 2);
        assert_eq!(grouped["games"][1]["variant_of"], "Sample Title A");
        assert_eq!(grouped["releases"], 1);
    }

    #[test]
    fn batch_exports_filter_local_mechanisms_without_rekeying_them() {
        let secret = "LocalOnlyCanary";
        let mut issue = issue(
            "2026-11-25-aaaaaaaaaaaa-0001",
            "untranslated",
            "f-common",
            secret,
        );
        issue.mechanism["location"] = json!(format!("Map#.json /events/#/{secret}"));
        issue.mechanism["plugin"] = json!({"plugin": format!("YEP_{secret}"),
            "overrides": ["Window_Base.drawText", "Window_Base.LocalOnlyCanary"]});
        issue.mechanism["reason"] = json!(secret);
        issue.mechanism["extension"] = json!("canry");
        let mismatch =
            issues::load_time_mismatch("data/Actors.json", "/3/name", "set", true, "test-run", 0);
        let mismatch_fingerprint = mismatch.fingerprint.clone();
        let batch = summary(
            &[GameResult {
                label: label(0),
                run: None,
                status: "completed".into(),
                info: Value::Null,
                issues: vec![issue, mismatch],
                release: None,
            }],
            Mode::Marker,
            Driver::Play,
            10,
            1,
            0,
        );
        let mechanisms = batch["mechanisms"].as_array().unwrap();
        let entry = mechanisms
            .iter()
            .find(|row| row["fingerprint"] == "f-common")
            .unwrap();
        assert_eq!(entry["fingerprint"], "f-common");
        assert_eq!(entry["mechanism"]["location"], "Map#.json /events/#/*");
        assert_eq!(entry["mechanism"]["plugin"]["plugin"], "YEP_");
        assert_eq!(
            entry["mechanism"]["plugin"]["overrides"],
            json!(["Window_Base.drawText"])
        );
        let mismatch = mechanisms
            .iter()
            .find(|row| row["fingerprint"] == mismatch_fingerprint)
            .unwrap();
        assert_eq!(mismatch["route"], "translation-file");
        assert_eq!(mismatch["stage"], "live-answer");
        assert_eq!(mismatch["mechanism"]["site"]["op"], "set");
        for output in [batch.to_string(), markdown(&batch, 15)] {
            assert!(!output.contains(secret), "{output}");
            assert!(!output.contains("canry"), "{output}");
        }
    }

    fn saved_batch(batch: &Path, game: &Path, run: Value) {
        std::fs::create_dir_all(batch).unwrap();
        std::fs::write(batch.join("batch.json"), r#"{"v":1,"mode":"real"}"#).unwrap();
        std::fs::write(
            batch.join("games.json"),
            json!({"v": 1, "games": {"Sample Title A": {"path": game, "run": run}}}).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn batch_rebuild_refuses_to_write_inside_a_recorded_original() {
        let temp = crate::platform::tests::TestDir::new();
        let game = temp.0.join("original");
        let batch = game.join("batch");
        saved_batch(&batch, &game, Value::Null);
        let before = std::fs::read(batch.join("batch.json")).unwrap();
        let error = rebuild(&batch, &Settings::default()).unwrap_err();
        assert!(
            error.to_string().contains("inside an original game"),
            "{error:#}"
        );
        assert_eq!(std::fs::read(batch.join("batch.json")).unwrap(), before);
        assert!(!batch.join("batch.md").exists());
    }

    #[test]
    fn batch_rebuild_uses_only_sibling_runs() {
        let temp = crate::platform::tests::TestDir::new();
        let archive = temp.0.join("archive");
        let batch = archive.join("batch");
        let game = temp.0.join("game");
        let elsewhere = temp.0.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::create_dir_all(game.join("js")).unwrap();
        std::fs::create_dir(game.join("data")).unwrap();
        std::fs::write(game.join("js/rmmz_core.js"), "// fixture").unwrap();
        std::fs::write(game.join("data/System.json"), "{}").unwrap();
        let run = json!({"run": "run", "game": {"path": game, "title": "Fixture", "engine": "MZ"},
            "mode": "real", "seed": 1, "minutes": 1, "source": null, "target": "English",
            "translated": false, "visible": false, "repro_of": null, "focus_map": null,
            "report": elsewhere.with_added_extension("json"), "started": "now"});
        std::fs::write(elsewhere.join("run.json"), run.to_string()).unwrap();
        std::fs::write(
            elsewhere.join("outcome.json"),
            r#"{"events":[],"status":"stopped"}"#,
        )
        .unwrap();
        saved_batch(&batch, &game, json!(elsewhere));
        let error = rebuild(&batch, &Settings::default()).unwrap_err();
        assert!(error.to_string().contains("run ID beside"), "{error:#}");
        assert!(!elsewhere.join("issues.jsonl").exists());
        assert!(!batch.join("batch.md").exists());
        #[cfg(unix)]
        {
            let linked = archive.join("linked");
            std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
            saved_batch(&batch, &game, json!("linked"));
            assert!(rebuild(&batch, &Settings::default())
                .unwrap_err()
                .to_string()
                .contains("real folder"));
        }

        let sibling = archive.join("run");
        std::fs::rename(&elsewhere, &sibling).unwrap();
        saved_batch(&batch, &game, json!("run"));
        rebuild(&batch, &Settings::default()).unwrap();
        assert!(sibling.join("issues.jsonl").is_file());
        assert!(archive.join("run.json").is_file());
        assert!(batch.join("batch.md").is_file());
        assert!(!elsewhere.with_added_extension("json").exists());
    }

    /// The diagnostics run files carry `"v"`. Files from before it
    /// still read, and a newer version is refused, for run.json, issue rows,
    /// outcome.json, games.json and batch.json.
    #[test]
    fn diagnostics_run_files_read_old_files_and_refuse_a_future_version() {
        let dir = crate::platform::tests::TestDir::new();
        let run = &dir.0;
        let row = serde_json::to_value(issue("r-0001", "overflow", "f", "Q8v4X3s2K9")).unwrap();
        let meta = json!({"run": "r", "game": {"path": "/g", "title": "t", "engine": "MZ"},
            "mode": "marker", "seed": 1, "minutes": 1, "source": null, "target": "English",
            "translated": false, "visible": false, "repro_of": null, "focus_map": null,
            "report": "/r.json", "started": "now"});
        let write = |name: &str, value: &Value| {
            std::fs::write(run.join(name), value.to_string()).unwrap();
        };
        // Older files: no "v" anywhere.
        write("run.json", &meta);
        write("issues.jsonl", &row);
        write(
            "outcome.json",
            &json!({"events": [], "status": "completed"}),
        );
        assert!(runlog::find_run(&run.to_string_lossy()).is_ok());
        assert!(runlog::load_meta(run).is_ok());
        assert_eq!(runlog::load_issues(run).unwrap().len(), 1);
        assert!(runlog::load_saved(run).is_ok());
        // Current files: "v" 1, as written.
        let current = |value: &Value| {
            let mut value = value.clone();
            value["v"] = 1.into();
            value
        };
        write("run.json", &current(&meta));
        write("issues.jsonl", &runlog::stamped(&row).unwrap());
        write(
            "outcome.json",
            &current(&json!({"events": [], "status": "completed"})),
        );
        assert!(runlog::load_meta(run).is_ok());
        assert_eq!(runlog::load_issues(run).unwrap().len(), 1);
        assert!(runlog::load_saved(run).is_ok());
        // A newer version of each is refused.
        let future = |value: &Value| {
            let mut value = value.clone();
            value["v"] = 2.into();
            value
        };
        let refused = |error: anyhow::Error| {
            let text = format!("{error:#}");
            assert!(text.contains("version 2"), "{text}");
        };
        write("run.json", &future(&meta));
        refused(runlog::find_run(&run.to_string_lossy()).unwrap_err());
        refused(runlog::load_meta(run).unwrap_err());
        write("run.json", &meta);
        write("issues.jsonl", &future(&row));
        refused(runlog::load_issues(run).unwrap_err());
        write(
            "outcome.json",
            &future(&json!({"events": [], "status": "completed"})),
        );
        refused(runlog::load_saved(run).err().unwrap());

        let games = json!({"A": {"path": "/g", "run": null, "status": "skipped"}});
        write("games.json", &games);
        assert_eq!(read_games(run).unwrap().len(), 1);
        write("games.json", &json!({"v": 1, "games": games}));
        assert_eq!(read_games(run).unwrap().len(), 1);
        write("games.json", &json!({"v": 2, "games": games}));
        refused(read_games(run).unwrap_err());
        write("games.json", &games);
        write("batch.json", &json!({"v": 2, "mode": "marker"}));
        refused(rebuild(run, &Settings::default()).unwrap_err());
    }
}
