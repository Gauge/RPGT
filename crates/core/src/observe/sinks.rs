//! Script-sink learning from observed gameplay feeds and the foreground
//! `observe` CLI session runner.

use super::collector::Collector;
use super::compact;
use super::draw_runs::DrawRuns;
use super::session::{log_listener, tail_and_display};
use super::sightings::{feed_strings, json_path, visible_text};
use super::{decode_snapshot, feed_dir, now_ms, string_key, Capture, FEED_FILE};
use crate::activity::{self, GameRef, Severity};
use crate::config::Settings;
use crate::detect::Game;
use crate::workdir;
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::Arc;

/// Resolve only engine-generated event locations. File names and JSON indices
/// are constructed here, so a malformed feed cannot turn learning into a
/// filesystem lookup outside the original's data directory.
fn script_list(where_: &Value) -> Option<(String, Vec<crate::extract::Seg>, usize)> {
    use crate::extract::Seg::{Idx, Key};
    let num = |key| {
        where_
            .get(key)?
            .as_u64()
            .and_then(|v| usize::try_from(v).ok())
    };
    let page = || num("page").unwrap_or(1).checked_sub(1);
    let kind = where_.get("kind").and_then(Value::as_str).unwrap_or("");
    let (file, mut path) = if kind == "common_event" || where_.get("common").is_some() {
        ("CommonEvents.json".into(), vec![Idx(num("common")?)])
    } else if kind == "battle_event" {
        (
            "Troops.json".into(),
            vec![Idx(num("troop")?), Key("pages".into()), Idx(page()?)],
        )
    } else {
        (
            format!("Map{:03}.json", num("map")?),
            vec![
                Key("events".into()),
                Idx(num("event")?),
                Key("pages".into()),
                Idx(page()?),
            ],
        )
    };
    path.push(Key("list".into()));
    Some((file, path, num("cmd")?))
}

struct ScriptSpan {
    command: usize,
    start: usize,
    end: usize,
}

fn read_script(
    data: &Value,
    list_path: &[crate::extract::Seg],
    first: usize,
) -> Option<(String, Vec<ScriptSpan>)> {
    let list = crate::engine::mvmz::data::get_by_path(data, list_path)?;
    let mut index = first;
    let mut script = String::new();
    let mut spans = Vec::new();
    while let Some(command) = list.get(index) {
        if command.get("code")?.as_u64()? != if index == first { 355 } else { 655 } {
            break;
        }
        let line = command.get("parameters")?.get(0)?.as_str()?;
        if index > first {
            script.push('\n');
        }
        let start = script.len();
        script.push_str(line);
        spans.push(ScriptSpan {
            command: index,
            start,
            end: script.len(),
        });
        index += 1;
    }
    (!spans.is_empty()).then_some((script, spans))
}

fn learning_files<'a>(
    files: &'a mut BTreeMap<String, (Value, Value)>,
    file: &str,
    game: &Game,
    played: &Path,
) -> Result<&'a (Value, Value)> {
    Ok(match files.entry(file.to_owned()) {
        std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::btree_map::Entry::Vacant(entry) => {
            let data_path = Path::new(&game.data_base).join(file);
            let load = |root: &Path| {
                crate::engine::mvmz::data::load_data_file(&root.join(&data_path))
                    .map(|(data, _)| data)
            };
            entry.insert((load(&game.path)?, load(played)?))
        }
    })
}

#[derive(Default)]
struct SinkEvidence {
    candidates: BTreeMap<(String, String), crate::sinks::LearnedLiteral>,
    confirmed: BTreeMap<String, BTreeSet<String>>,
    denied: BTreeSet<String>,
}

impl SinkEvidence {
    fn observe(&mut self, row: crate::sinks::LearnedLiteral, rendered: &str) {
        self.confirmed
            .entry(row.sink.clone())
            .or_default()
            .insert(string_key(rendered));
        self.candidates
            .entry((row.location.clone(), row.script.clone()))
            .or_insert(row)
            .observations += 1;
    }

    fn observe_comment(
        &mut self,
        observation: &Value,
        files: &mut BTreeMap<String, (Value, Value)>,
        game: &Game,
        played: &Path,
    ) -> Result<()> {
        use crate::engine::mvmz::data::{
            comment_block, comment_signature, comment_tags, get_by_path,
        };
        use crate::extract::Seg::{CommentTag, Idx, Key};
        let Some((file, list_path, first)) = script_list(observation) else {
            return Ok(());
        };
        let Some(draws) = observation.get("draws").and_then(Value::as_array) else {
            return Ok(());
        };
        let (original, played) = learning_files(files, &file, game, played)?;
        let read = |data| comment_block(get_by_path(data, &list_path)?.as_array()?, first);
        let Some(lines) = read(original) else {
            return Ok(());
        };
        let digest = string_key(&comment_signature(&lines));
        if observation.get("source").and_then(Value::as_str) != Some(&digest)
            || read(played).as_ref() != Some(&lines)
        {
            return Ok(());
        }
        for (line, comment) in lines.iter().enumerate() {
            for (index, (tag, range)) in comment_tags(comment).enumerate() {
                let text = &comment[range];
                if !crate::rpgmaker::is_translatable(text)
                    || !draws.iter().any(|draw| draw.as_str() == Some(text))
                    || lines
                        .iter()
                        .flat_map(|line| line.match_indices(text))
                        .count()
                        != 1
                {
                    continue;
                }
                let mut path = list_path.clone();
                path.extend([
                    Idx(first + line),
                    Key("parameters".into()),
                    Idx(0),
                    CommentTag(index, tag.into()),
                ]);
                self.observe(
                    crate::sinks::LearnedLiteral {
                        sink: crate::sinks::comment_sink(tag),
                        decision: "translate".into(),
                        file: file.clone(),
                        location: crate::cache::location_key(&file, &path, Some(0)),
                        path: json_path(&path, None),
                        offset: 0,
                        script: digest.clone(),
                        observations: 0,
                    },
                    text,
                );
            }
        }
        Ok(())
    }
}

pub(super) fn learn_sinks(
    game: &Game,
    played: &Path,
    cfg: &Settings,
    feed: &Path,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    use crate::extract::Seg::{Idx, Key};
    use crate::sinks::{self, LearnedLiteral, Position, Sinks, Verdict};
    use std::io::{BufRead, BufReader};
    let sinks = Sinks::load(cfg, &game.path)?;
    let mut files = BTreeMap::<String, (Value, Value)>::new();
    let mut evidence = SinkEvidence::default();
    let mut runs = DrawRuns::default();
    for line in BufReader::new(std::fs::File::open(feed)?).lines() {
        let mut snapshot = decode_snapshot(line?.as_bytes())?;
        runs.normalize(&mut snapshot);
        if let Some(comments) = snapshot.get("comments").and_then(Value::as_array) {
            for observation in comments {
                evidence.observe_comment(observation, &mut files, game, played)?;
            }
        }
        let Some(scripts) = snapshot.get("scripts").and_then(Value::as_array) else {
            continue;
        };
        // Simultaneous scripts can draw the same string. Without one origin the
        // matching render is not evidence about either call.
        let [where_] = scripts.as_slice() else {
            continue;
        };
        let Some((file, list_path, first)) = script_list(where_) else {
            continue;
        };
        let (original, played) = learning_files(&mut files, &file, game, played)?;
        let Some((script, spans)) = read_script(original, &list_path, first) else {
            continue;
        };
        if read_script(played, &list_path, first).is_none_or(|(played, _)| played != script) {
            continue;
        }
        let doc = crate::jslex::lex(&script);
        if doc.broken {
            continue;
        }
        let rendered: HashSet<_> = feed_strings(&snapshot)
            .iter()
            .filter(|s| {
                matches!(
                    s.kind.as_str(),
                    "window" | "choice" | "drawn" | "battle_log"
                )
            })
            .map(|s| visible_text(&s.text))
            .collect();
        for (index, literal) in doc.lits.iter().enumerate() {
            let rendered_value = visible_text(&literal.value);
            if literal.substitution || !crate::rpgmaker::is_translatable(&rendered_value) {
                continue;
            }
            let usage = sinks::use_of(&script, &doc, index);
            let (verdict, sink) = sinks::classify(&script, &doc, index, &sinks);
            if usage.position != Position::Argument
                || usage.callee.as_deref() != Some(&sink)
                || verdict != Verdict::Unknown
            {
                continue;
            }
            let Some(span) = spans
                .iter()
                .find(|span| literal.start >= span.start && literal.end <= span.end)
            else {
                continue;
            };
            if !rendered.contains(&rendered_value)
                || doc
                    .lits
                    .iter()
                    .filter(|other| visible_text(&other.value) == rendered_value)
                    .count()
                    != 1
            {
                evidence.denied.insert(sink);
                continue;
            }
            let mut path = list_path.clone();
            path.extend([Idx(span.command), Key("parameters".into()), Idx(0)]);
            let offset = literal.start - span.start;
            let location = crate::cache::location_key(&file, &path, Some(offset));
            let digest = string_key(&script);
            evidence.observe(
                LearnedLiteral {
                    sink,
                    decision: "translate".into(),
                    file: file.clone(),
                    location,
                    path: if let Some(last) = spans.last().filter(|span| span.command > first) {
                        json_path(&path[..list_path.len() + 1], Some((first, last.command)))
                    } else {
                        json_path(&path, None)
                    },
                    offset,
                    script: digest,
                    observations: 0,
                },
                &rendered_value,
            );
        }
    }
    let path = sinks::learned_policy_path(&game.path)?;
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("json.lock"))?;
    lock.lock()?;
    let mut existing = sinks::read_learned(&path)?;
    let mut changed = false;
    let SinkEvidence {
        candidates,
        confirmed,
        denied,
    } = evidence;
    for row in &mut existing {
        if denied.contains(&row.sink) && row.decision == "translate" {
            row.decision = "never".into();
            changed = true;
            log(&format!(
                "Demoted learned sink {} at {}",
                row.sink, row.path
            ));
        }
    }
    for row in candidates.into_values() {
        if denied.contains(&row.sink)
            || confirmed
                .get(&row.sink)
                .is_none_or(|values| values.len() < 2)
            || existing
                .iter()
                .any(|old| old.location == row.location && old.script == row.script)
        {
            continue;
        }
        log(&format!(
            "Learned display sink {} at {}",
            row.sink, row.path
        ));
        existing.push(row);
        changed = true;
    }
    if changed {
        if path.exists() {
            let backup = path.with_extension(format!("json.{}.bak", now_ms()));
            let mut input = std::fs::File::open(&path)?;
            let mut saved = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&backup)?;
            std::io::copy(&mut input, &mut saved)?;
            saved.sync_all()?;
        }
        let mut root = crate::config::read_object(&path)?.unwrap_or_default();
        root.insert("policy_version".into(), 1.into());
        root.insert("learned_literals".into(), serde_json::to_value(existing)?);
        crate::config::atomic_write(&path, &serde_json::to_vec_pretty(&root)?)?;
    } else {
        log("No new display sinks met the learning threshold.");
    }
    Ok(())
}

/// The `observe` command prepares and launches the game and reports its feed.
pub fn run(
    path: &str,
    target: Option<&str>,
    port: u16,
    learn: bool,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let cfg = crate::config::try_load_config()?;
    let configured = crate::flow::target_language(&cfg);
    let given = Path::new(path);
    let (g, wd, tgt) = if let Some(source) = workdir::read_source(given)? {
        let g = Game::detect(&source.original.to_string_lossy())?;
        let wd = crate::runner::select_launch_copy(path, target, &configured, log)?;
        let tgt = workdir::read_source(&wd)?
            .and_then(|s| s.target)
            .context("the copy has no recorded target language")?;
        (g, wd, tgt)
    } else {
        let g = Game::detect(path)?;
        crate::runner::require_playable(&g.path)?;
        let tgt = target.unwrap_or(&configured);
        let wd = workdir::prepare_with_mode(&g, tgt, &configured, workdir::CopyMode::Reuse, log)?;
        (g, wd, tgt.to_string())
    };
    let src = crate::flow::effective_source_language(&cfg, None, &g.path)?.unwrap_or_else(|| {
        log(crate::flow::SOURCE_NOT_DETECTED);
        String::new()
    });
    let dir = feed_dir(&g);
    let opts = crate::runner::LaunchOptions::from_config(&cfg);
    let interrupt = crate::runner::InterruptFlag::install()?;
    let mut collector = Collector::with_languages(dir.clone(), &src, &tgt)?;
    collector.track_activity(&g, &cfg, &src, &tgt)?;
    let collector = Arc::new(collector);
    let capture = Capture::start(&g, &wd)?;
    let mut process = crate::runner::launch_game(&wd, &opts, Some(&capture), log)?;
    let game_feed = crate::game_store::copy_path(wd.as_ref(), FEED_FILE);
    log(&format!(
        "feed: {} (mirrored to {})",
        game_feed.display(),
        dir.display()
    ));
    collector.coverage_started();
    let listener = (!learn).then(|| log_listener(&collector, port, log));
    log("Ctrl-C stops collecting and leaves the game running");
    let mut next_report = std::time::Instant::now();
    let mut report_failed = false;
    tail_and_display(
        &game_feed,
        &collector,
        || {
            let stopping = interrupt.is_set() || !process.is_running();
            let now = std::time::Instant::now();
            if stopping || now >= next_report {
                next_report = now + std::time::Duration::from_secs(1);
                let failure = process.report().err();
                if let Some(error) = failure.as_ref().filter(|_| !report_failed) {
                    activity::problem(
                        Some(&GameRef::from(&g)),
                        Severity::Warning,
                        &format!("Could not read the game error log: {error:#}"),
                        "Continuing to watch the game.",
                    );
                }
                report_failed = failure.is_some();
            }
            stopping
        },
        log,
    );
    drop(listener);
    let stopped = capture.stop();
    let measurement = collector.coverage_stopped()?;
    log(&format!(
        "collected {} distinct strings · {}",
        measurement.distinct,
        measurement.summary()
    ));
    stopped?;
    if learn {
        let session = collector
            .session
            .as_ref()
            .context("coverage session unavailable")?;
        learn_sinks(&g, &wd, &cfg, &session.feed, log)?;
    }
    if let Some(session) = &collector.session {
        // Safe to ignore: compaction is best-effort and logs any mismatch
        // without touching the original session files.
        let _ = compact::compact_session(&session.summary);
    }
    Ok(())
}
