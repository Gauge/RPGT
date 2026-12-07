//! One run's local folder: `diagnostics/<run>/` next to the shareable
//! `diagnostics/<run>.json`.
//!
//! - `run.json`: game, mode, seed, minutes, RPGT version, end status,
//!   progress and coverage.
//! - `issues.jsonl` and `issues.md`: the issue log (game text, local only).
//! - `feed.jsonl.gz`, `outcome.json` and, in marker mode, `marker-cache.json`:
//!   what the run recorded, so the log and the report can be rebuilt with a
//!   newer classifier without playing again.

use super::issues::{self, Issue};
use super::report::{self, Inputs};
use super::{explain, Finished, GameRun, Mode};
use crate::config::Settings;
use crate::{config, detect::Game};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub(crate) struct Meta {
    pub run: String,
    pub game: PathBuf,
    pub title: String,
    pub engine: crate::engine::EngineKind,
    pub mode: Mode,
    pub seed: u32,
    pub minutes: u64,
    /// Runs recorded before play mode were sweeps.
    #[serde(default = "sweep")]
    pub driver: super::Driver,
    pub source: Option<String>,
    pub target: String,
    pub translated: bool,
    pub visible: bool,
    pub repro_of: Option<String>,
    pub focus_map: Option<u64>,
    pub report: PathBuf,
    pub started: String,
}

fn sweep() -> super::Driver {
    super::Driver::Sweep
}

pub(crate) struct Saved {
    pub dir: PathBuf,
    pub feed: PathBuf,
    pub outcome: GameRun,
    pub cache: Option<PathBuf>,
}

/// Every run file carries `"v"`. Files from before it have none and
/// read as version 1; a newer version is refused, never guessed at.
pub(crate) fn check_v(value: &Value, name: &str) -> Result<()> {
    config::check_version(value.get("v"), name, issues::VERSION).map(drop)
}

/// A record with its `"v"` stamp.
pub(crate) fn stamped(record: &impl Serialize) -> Result<Value> {
    let mut value = serde_json::to_value(record)?;
    value
        .as_object_mut()
        .context("a diagnostics record is an object")?
        .insert("v".into(), issues::VERSION.into());
    Ok(value)
}

pub(crate) const FEED: &str = "feed.jsonl.gz";
const OUTCOME: &str = "outcome.json";
const CACHE: &str = "marker-cache.json";

/// Keep what the run recorded inside its local folder.
pub(crate) fn save_inputs(
    dir: &Path,
    feed: &Path,
    outcome: &GameRun,
    cache: Option<&Path>,
) -> Result<Saved> {
    let target = dir.join(FEED);
    let mut encoder =
        flate2::write::GzEncoder::new(fs::File::create_new(&target)?, flate2::Compression::fast());
    match fs::symlink_metadata(feed) {
        Ok(meta) if meta.is_file() => {
            std::io::copy(&mut fs::File::open(feed)?, &mut encoder)?;
        }
        Ok(_) => bail!("The diagnostic monitor feed is not a regular file."),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    encoder.finish()?.sync_all()?;
    config::atomic_write(&dir.join(OUTCOME), &serde_json::to_vec(&stamped(outcome)?)?)?;
    let cache = cache
        .map(|cache| -> Result<PathBuf> {
            let saved = dir.join(CACHE);
            fs::copy(cache, &saved)?;
            Ok(saved)
        })
        .transpose()?;
    Ok(Saved {
        dir: dir.to_path_buf(),
        feed: target,
        outcome: GameRun {
            events: outcome.events.clone(),
            status: outcome.status.clone(),
            detail: outcome.detail.clone(),
        },
        cache,
    })
}

fn progress(events: &[Value]) -> Value {
    let distinct = |kind: &str, field: &str| {
        events
            .iter()
            .filter(|event| event["kind"] == kind)
            .filter_map(|event| {
                let value = &event["context"][field];
                value
                    .as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| value.as_str().map(str::to_owned))
            })
            .collect::<BTreeSet<_>>()
            .len()
    };
    let count = |kind: &str| events.iter().filter(|event| event["kind"] == kind).count();
    json!({
        "past_title": count("explore-map") + count("explore-map-load") > 0,
        "maps_entered": distinct("explore-map", "map"),
        "maps_swept": distinct("explore-map-sweep", "map"),
        "events": count("explore-event"),
        "menus": distinct("explore-menu", "scene"),
        "battles": count("explore-battle"),
        "freezes": count("explore-froze"),
        // Play mode: maps walked into in context, events the player started.
        "maps_in_play": events
            .iter()
            .filter(|event| event["kind"] == "explore-map-play" && event["context"]["ctx"] == "play")
            .filter_map(|event| event["context"]["map"].as_u64())
            .collect::<BTreeSet<_>>()
            .len(),
        "maps_jumped": events
            .iter()
            .filter(|event| event["kind"] == "explore-map-play" && event["context"]["ctx"] == "jump")
            .filter_map(|event| event["context"]["map"].as_u64())
            .collect::<BTreeSet<_>>()
            .len(),
        "events_interacted": events
            .iter()
            .filter(|event| event["kind"] == "explore-interact")
            .filter_map(|event| {
                let context = &event["context"];
                Some((context["map"].as_u64()?, context["event"].as_u64()?))
            })
            .collect::<BTreeSet<_>>()
            .len(),
        "stuck": count("explore-stuck"),
        "jumps": count("explore-jump"),
        "restores": count("explore-restore"),
        "choices": count("explore-choice"),
    })
}

/// Build the report and the issue log from the same collected data.
pub(crate) fn write(
    meta: &Meta,
    saved: &Saved,
    game: &Game,
    plugin_root: Option<&Path>,
    cfg: &Settings,
) -> Result<Finished> {
    let mut collected = report::collect(&Inputs {
        game,
        plugin_root: plugin_root.unwrap_or(&game.path),
        feed: &saved.feed,
        cfg,
        source: meta.source.clone(),
        target: &meta.target,
        translated: meta.translated,
        marker: meta.mode == Mode::Marker,
        cache: saved.cache.as_deref(),
        visible: meta.visible,
        run: &saved.outcome,
    })?;
    let (shareable, result) = report::build(&mut collected, meta.report.clone())?;
    report::validate(&shareable)?;
    let mut bytes = serde_json::to_vec_pretty(&shareable)?;
    bytes.push(b'\n');
    config::atomic_write(&result.path, &bytes)?;
    let issues = issues::issues(&collected, &meta.run, meta.seed);
    let dialogue = issues::dialogue_coverage(&collected);
    let (seen, total) = (dialogue.seen, dialogue.total);
    let mut by_kind = BTreeMap::<&str, usize>::new();
    for issue in &issues {
        *by_kind.entry(issue.kind.as_str()).or_default() += 1;
    }
    let status = report::status(&collected);
    let mut info = serde_json::to_value(meta)?;
    let fields = info.as_object_mut().context("run metadata is an object")?;
    for (key, value) in [
        ("v", json!(issues::VERSION)),
        ("rpgmrt", json!(crate::version())),
        ("status", json!(status)),
        ("run_status", json!(saved.outcome.status)),
        ("progress", progress(&saved.outcome.events)),
        (
            "coverage",
            json!({"dialogue_seen": seen, "dialogue_total": total,
            "share": (total > 0).then(|| seen as f64 / total as f64),
            "dialogue_in_context": dialogue.in_context,
            "in_context_share": (total > 0).then(|| dialogue.in_context as f64 / total as f64)}),
        ),
        (
            "reasons",
            json!(explain::reasons(status, &saved.outcome.events)),
        ),
        ("reached", json!(explain::reached(&saved.outcome.events))),
        ("detail", json!(saved.outcome.detail)),
        ("issues_by_kind", json!(by_kind)),
        ("issues", json!(issues.len())),
        ("finished", json!(chrono::Utc::now().to_rfc3339())),
    ] {
        fields.insert(key.into(), value);
    }
    fields.insert(
        "game".into(),
        json!({"path": meta.game, "title": meta.title, "engine": meta.engine}),
    );
    config::atomic_write(
        &saved.dir.join("run.json"),
        &serde_json::to_vec_pretty(&info)?,
    )?;
    let mut lines = Vec::new();
    for issue in &issues {
        serde_json::to_writer(&mut lines, &stamped(issue)?)?;
        lines.push(b'\n');
    }
    config::atomic_write(&saved.dir.join("issues.jsonl"), &lines)?;
    config::atomic_write(
        &saved.dir.join("issues.md"),
        issues::markdown(&info, &issues).as_bytes(),
    )?;
    Ok(result)
}

/// One finished run, read again for the lookahead measurement.
pub(crate) struct Sightings {
    pub game: Game,
    pub source: Option<String>,
    pub target: String,
    /// Each runtime-only draw: its text and how many times it was seen.
    pub runtime_only: Vec<(String, u64)>,
    /// Every text the run saw drawn.
    pub drawn: std::collections::BTreeSet<String>,
}

pub(crate) fn sightings(dir: &Path, cfg: &Settings) -> Result<Sightings> {
    let (meta, _) = load_meta(dir)?;
    let game = Game::detect(&meta.game.to_string_lossy())?;
    let saved = load_saved(dir)?;
    let (runtime_only, drawn) = {
        let collected = report::collect(&Inputs {
            game: &game,
            plugin_root: &game.path,
            feed: &saved.feed,
            cfg,
            source: meta.source.clone(),
            target: &meta.target,
            translated: meta.translated,
            marker: meta.mode == Mode::Marker,
            cache: saved.cache.as_deref(),
            visible: meta.visible,
            run: &saved.outcome,
        })?;
        let drawn = collected
            .draws
            .iter()
            .map(|draw| draw.text.clone())
            .collect();
        let (_, runtime_only) = issues::issues_and_runtime_only(&collected, &meta.run, meta.seed);
        (runtime_only, drawn)
    };
    Ok(Sightings {
        game,
        source: meta.source,
        target: meta.target,
        runtime_only,
        drawn,
    })
}

pub(crate) fn runs_dir() -> PathBuf {
    crate::game_store::diagnostics_dir(&config::app_dir())
}

/// A run named by its id or by its folder.
pub(crate) fn find_run(name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    let dir = if path.join("run.json").is_file() {
        path.to_path_buf()
    } else {
        runs_dir().join(name)
    };
    ensure!(
        dir.join("run.json").is_file(),
        "No diagnostics run named {name} in {}.",
        runs_dir().display()
    );
    let info: Value = serde_json::from_slice(&fs::read(dir.join("run.json"))?)?;
    check_v(&info, "diagnostics run.json")?;
    Ok(dir)
}

pub(crate) fn load_meta(dir: &Path) -> Result<(Meta, Value)> {
    let info: Value = serde_json::from_slice(&fs::read(dir.join("run.json"))?)?;
    check_v(&info, "diagnostics run.json")?;
    let mut fields = info.clone();
    fields["game"] = info["game"]["path"].clone();
    fields["title"] = info["game"]["title"].clone();
    fields["engine"] = info["game"]["engine"].clone();
    Ok((serde_json::from_value(fields)?, info))
}

pub(crate) fn load_issues(dir: &Path) -> Result<Vec<Issue>> {
    let reader = BufReader::new(fs::File::open(dir.join("issues.jsonl"))?);
    let mut issues = Vec::new();
    for line in reader.lines() {
        let line = line?;
        if !line.trim().is_empty() {
            let record: Value = serde_json::from_str(&line)?;
            check_v(&record, "diagnostics issues.jsonl row")?;
            issues.push(serde_json::from_value(record)?);
        }
    }
    Ok(issues)
}

pub(crate) fn load_saved(dir: &Path) -> Result<Saved> {
    let cache = dir.join(CACHE);
    Ok(Saved {
        dir: dir.to_path_buf(),
        feed: dir.join(FEED),
        outcome: {
            let outcome: Value = serde_json::from_slice(&fs::read(dir.join(OUTCOME))?)?;
            check_v(&outcome, "diagnostics outcome.json")?;
            serde_json::from_value(outcome)?
        },
        cache: cache.is_file().then_some(cache),
    })
}

/// Rebuild a run's report and issue log from what it recorded.
pub(crate) fn rebuild_cli(run: &str, cfg: &Settings) -> Result<()> {
    let batch = Path::new(run);
    let batch = if batch.join("games.json").is_file() {
        Some(batch.to_path_buf())
    } else {
        Some(runs_dir().join(run)).filter(|dir| dir.join("games.json").is_file())
    };
    if let Some(batch) = batch {
        return super::batch::rebuild(&batch, cfg);
    }
    let result = rebuild_run(run, cfg)?;
    super::print_run(&result);
    Ok(())
}

pub(crate) fn rebuild_run(run: &str, cfg: &Settings) -> Result<Finished> {
    let dir = find_run(run)?.canonicalize()?;
    let (mut meta, _) = load_meta(&dir)?;
    let game = Game::detect(&meta.game.to_string_lossy())?;
    ensure!(
        !dir.starts_with(&game.path),
        "Cannot rebuild diagnostics inside the original game."
    );
    // An archived run may have moved; its saved report path is historical.
    meta.report = dir.with_added_extension("json");
    write(&meta, &load_saved(&dir)?, &game, None, cfg)
}

/// The issue with this id, and its run folder.
pub(crate) fn find_issue(id: &str) -> Result<(PathBuf, Issue)> {
    let (run, _) = id
        .rsplit_once('-')
        .context("An issue id looks like <run>-0001.")?;
    let dir = find_run(run)?;
    let issue = load_issues(&dir)?
        .into_iter()
        .find(|issue| issue.id == id)
        .with_context(|| format!("No issue {id} in {}.", dir.display()))?;
    Ok((dir, issue))
}

/// Whether a run shows the same mechanism at the same place.
pub(crate) fn reproduces<'a>(issue: &Issue, issues: &'a [Issue]) -> Option<&'a Issue> {
    issues
        .iter()
        .find(|other| other.fingerprint == issue.fingerprint && other.location == issue.location)
}

/// Replay one issue's map with today's explorer and check it comes back.
pub(crate) fn repro_cli(id: &str, cfg: &Settings, minutes: Option<u64>) -> Result<()> {
    let (dir, issue) = find_issue(id)?;
    let (meta, _) = load_meta(&dir)?;
    let game = Game::detect(&meta.game.to_string_lossy())?;
    let mut request =
        super::request_for(&game, cfg, Some(meta.mode), minutes.unwrap_or(5), meta.seed)?;
    request.options.focus = Some(super::Focus {
        map: issue.repro.map,
        repro_of: id.to_owned(),
    });
    println!(
        "Replaying {} ({}) on {}, {} mode, seed {}, {} minutes",
        id,
        issue.kind,
        issue
            .repro
            .map
            .map_or_else(|| "the menus only".to_owned(), |map| format!("map {map}")),
        meta.mode.name(),
        meta.seed,
        request.options.minutes
    );
    let interrupt = crate::platform::InterruptFlag::install()?;
    let result = super::diagnose(
        request,
        cfg,
        &|| interrupt.is_set(),
        &mut super::stage_printer(),
    )?;
    super::print_run(&result);
    let again = load_issues(&result.run_dir())?;
    let mut out = std::io::stdout().lock();
    match reproduces(&issue, &again) {
        Some(found) => {
            writeln!(out, "Reproduced: {id} is {} in the replay.", found.id)?;
            Ok(())
        }
        None => {
            writeln!(
                out,
                "Not reproduced: no issue with fingerprint {} at {}.",
                issue.fingerprint, issue.location
            )?;
            bail!("The issue did not reproduce.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuilding_a_moved_run_keeps_the_report_beside_its_inputs() {
        let temp = crate::platform::tests::TestDir::new();
        let original = temp.0.join("original");
        fs::create_dir_all(original.join("js")).unwrap();
        fs::create_dir(original.join("data")).unwrap();
        fs::write(original.join("js/rmmz_core.js"), "// core").unwrap();
        let previous_report = original.join("data/System.json");
        let system = br#"{"gameTitle":"Fixture"}"#;
        fs::write(&previous_report, system).unwrap();
        let run = temp.0.join("archived.run");
        fs::create_dir(&run).unwrap();
        fs::write(
            run.join("run.json"),
            json!({"run": "r", "game": {"path": original, "title": "Fixture", "engine": "MZ"},
                "mode": "real", "seed": 1, "minutes": 1, "source": null, "target": "English",
                "translated": false, "visible": false, "repro_of": null, "focus_map": null,
                "report": previous_report, "started": "now"})
            .to_string(),
        )
        .unwrap();
        save_inputs(
            &run,
            &run.join("unused"),
            &GameRun {
                events: Vec::new(),
                status: "interrupted".into(),
                detail: Vec::new(),
            },
            None,
        )
        .unwrap();

        let result = rebuild_run(run.to_str().unwrap(), &Settings::default()).unwrap();
        assert_eq!(fs::read(previous_report).unwrap(), system);
        assert_eq!(
            result.path,
            run.canonicalize().unwrap().with_added_extension("json")
        );
        assert!(result.path.is_file());

        let inside = original.join("archive");
        fs::rename(&run, &inside).unwrap();
        let error = rebuild_run(inside.to_str().unwrap(), &Settings::default()).unwrap_err();
        assert!(error.to_string().contains("original game"), "{error:#}");
        assert!(!original.join("archive.json").exists());
    }
}
