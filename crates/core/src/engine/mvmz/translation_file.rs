//! The translation file after it is built: live answers written into its
//! `live` section while the game runs, the Auto fix seen list kept in its
//! `seen` section, and the file moved between installs (export and import).
//!
//! Every change is a read, modify and atomic rewrite of the whole file under
//! a lock in RPGT's state folder, so a live answer, a seen-list change and
//! a rebuild by Inject never lose each other's work. The plugin notices the
//! new version and applies it to the data the game already holds.
//! The format is in `docs/translation-file.md`.

use super::{data, layout, loadtime, textfit};
use crate::cache::TranslationCache;
use crate::config::Settings;
use crate::detect::Game;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use crate::game_store::write_at;
pub(crate) use crate::game_store::{read_translation as read, update, GameStore as Place};

/// Notice for a translation file kept in the working copy.
pub const IN_COPY: &str =
    "The game folder can't be written, so the translation file is kept in the working copy";

/// A translation file with no translations yet, so live answers and the
/// seen list have somewhere to go before the first Inject.
pub(crate) fn skeleton(engine: &str, fingerprint: &str, source: &str, target: &str) -> Value {
    json!({
        "v": loadtime::FORMAT_VERSION,
        "game": {"engine": engine, "fingerprint": fingerprint},
        "pair": {"source": source, "target": target},
        "files": {},
        "labels": {},
        "drawn": [],
        "seen": [],
    })
}

/// Inject's rebuild: the new file keeps the Auto fix entries of the seen
/// list (and how far that work got) from the version it replaces. Its live
/// section is folded in: the cache already holds those answers.
pub(crate) fn rebuild(
    game: &Game,
    copy: &Path,
    source: &str,
    target: &str,
    mut built: Value,
) -> Result<loadtime::Written> {
    let mut place = Place::new(game, source, target);
    place.copy = copy.to_path_buf();
    let _lock = crate::game_store::lock_translation(&game.path)?;
    let existing = place.existing();
    let previous = match existing.as_deref().map(read).transpose() {
        Ok(previous) => previous,
        Err(error) if error.is::<crate::game_store::PortableSize>() => return Err(error),
        Err(_) => None,
    };
    let prev_has_entries = previous.as_ref().is_some_and(|prev| {
        prev["seen"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|entry| entry.get("text").is_some())
    });
    if let Some(record) = crate::autofix::seen::pending_file_record(
        &game.path,
        source,
        target,
        existing.as_deref(),
        prev_has_entries,
    )? {
        apply_seen_record(&mut built, &record);
    } else if let Some(previous) = previous {
        let carried: Vec<Value> = previous["seen"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry.get("text").is_some())
            .cloned()
            .collect();
        if let Some(seen) = built["seen"].as_array_mut() {
            seen.extend(carried);
        }
        if let Some(stretch) = previous.get("stretch").filter(|value| !value.is_null()) {
            built["stretch"] = stretch.clone();
        }
    }
    let bytes = serde_json::to_vec(&built)?;
    // A file kept in the copy goes back beside the executable once the
    // game folder can be written again; the copy's version then retires.
    let (path, notice) = write_at(&place, None, &bytes)?;
    if notice.is_none() {
        if let Some(old) = existing.filter(|old| old.parent() == Some(place.copy.as_path())) {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(loadtime::Written {
        path,
        notice,
        bytes: bytes.len(),
    })
}

// ---------------------------------------------------------------------------
// Live answers
// ---------------------------------------------------------------------------

/// What one live write added.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct LiveWritten {
    pub files: usize,
    pub labels: usize,
    pub drawn: usize,
}

fn is_data_file(game: &Game, file: &str) -> bool {
    file.ends_with(".json")
        && file != "plugins.js"
        && !file.ends_with("package.json")
        && !super::is_html_title_file(file)
        && layout::data_path(game, file).is_file()
}

/// The data files holding any of `answered`.
fn affected_files(
    game: &Game,
    ex: &crate::extract::Extraction<'_>,
    answered: &BTreeSet<&str>,
) -> BTreeSet<String> {
    let candidates: BTreeSet<&str> = ex
        .locations
        .iter()
        .filter(|(_, _, source)| answered.contains(source.as_str()))
        .map(|(file, _, _)| file.as_str())
        .chain(
            ex.script_lits
                .iter()
                .filter(|lit| answered.contains(lit.value.as_str()))
                .map(|lit| lit.relfile.as_str()),
        )
        .chain(
            ex.name_box_locations
                .iter()
                .filter(|(_, _, line)| answered.contains(line.as_str()))
                .map(|(file, _, _)| file.as_str()),
        )
        .filter(|file| is_data_file(game, file))
        .collect();
    candidates
        .into_iter()
        // A data file wrapped in a script assignment is written into the
        // copy by Inject; nothing is written mid-game.
        .filter(|file| {
            matches!(
                data::load_data_file_shared(&layout::data_path(game, file)),
                Ok(cached) if cached.var_name.is_none()
            )
        })
        .map(str::to_owned)
        .collect()
}

/// A live answer in load-time mode. The data files holding the answered
/// lines are run through the injector in memory, exactly as Inject runs
/// them; a file whose operations changed gets its new list in the live
/// section, and so does a label with a new answer. `rows` (text fit's drawn
/// rows: the screen as it is now) join the live section's `drawn`. Nothing
/// in the working copy is written.
#[cfg(test)]
static WRITE_LIVE_CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(test)]
pub(crate) fn write_live_calls() -> usize {
    WRITE_LIVE_CALLS.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(test)]
pub(crate) type WriteLiveHook = std::sync::Arc<dyn Fn(&Path) + Send + Sync>;

#[cfg(test)]
static WRITE_LIVE_HOOK: Mutex<Option<WriteLiveHook>> = Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_write_live_hook(hook: Option<WriteLiveHook>) -> Option<WriteLiveHook> {
    std::mem::replace(
        &mut *WRITE_LIVE_HOOK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()),
        hook,
    )
}

type FileLiveResult = (String, Vec<loadtime::Op>, loadtime::Labels);

fn live_file_entry(
    game: &Game,
    copy: &Path,
    ex: &crate::extract::Extraction<'_>,
    cache: &TranslationCache,
    file: &str,
) -> Result<FileLiveResult> {
    let single = BTreeSet::from([file.to_owned()]);
    let mut quiet = |_: &str| {};
    let ((), captured) = data::capture_data_files(|| {
        crate::workdir::apply_data_files(game, ex, cache, copy, &single, &mut quiet)
    })?;
    let original;
    let translated = match captured.data.get(file) {
        Some(value) => value,
        None => {
            original = data::load_data_file_shared(&layout::data_path(game, file))?;
            &original.value
        }
    };
    let mut file_labels = loadtime::Labels::default();
    let (_, ops) = loadtime::file_entry(game, file, translated, &mut file_labels)?;
    Ok((file.to_owned(), ops, file_labels))
}

fn collect_live_files(
    game: &Game,
    copy: &Path,
    ex: &crate::extract::Extraction<'_>,
    cache: &TranslationCache,
    files: &BTreeSet<String>,
    parallel: bool,
) -> Result<(BTreeMap<String, Value>, loadtime::Labels)> {
    let mut ops_by_file = BTreeMap::new();
    let mut labels = loadtime::Labels::default();
    if files.is_empty() {
        return Ok((ops_by_file, labels));
    }
    let entries: Vec<FileLiveResult> = if !parallel || files.len() == 1 {
        files
            .iter()
            .map(|file| live_file_entry(game, copy, ex, cache, file))
            .collect::<Result<_>>()?
    } else {
        let file_list: Vec<&String> = files.iter().collect();
        let active_snap = crate::engine::snapshot::for_root(&game.path);
        let workers = std::thread::available_parallelism()
            .map_or(4, usize::from)
            .clamp(1, file_list.len());
        let next_idx = std::sync::atomic::AtomicUsize::new(0);
        let results: Mutex<Vec<Option<Result<FileLiveResult>>>> =
            Mutex::new((0..file_list.len()).map(|_| None).collect());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let file_list = &file_list;
                let next_idx = &next_idx;
                let results = &results;
                let active_snap = active_snap.clone();
                scope.spawn(move || {
                    let _guard = active_snap.map(crate::engine::snapshot::enter);
                    loop {
                        let idx = next_idx.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(&file) = file_list.get(idx) else {
                            break;
                        };
                        let outcome = live_file_entry(game, copy, ex, cache, file);
                        results.lock().unwrap_or_else(|poison| poison.into_inner())[idx] =
                            Some(outcome);
                    }
                });
            }
        });
        results
            .into_inner()
            .unwrap_or_else(|poison| poison.into_inner())
            .into_iter()
            .map(|slot| slot.expect("every file processed"))
            .collect::<Result<_>>()?
    };
    for (file, ops, file_labels) in entries {
        ops_by_file.insert(
            format!("data/{file}"),
            Value::Array(ops.iter().map(loadtime::Op::to_json).collect()),
        );
        labels.merge(file_labels);
    }
    Ok((ops_by_file, labels))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_live(
    game: &Game,
    copy: &Path,
    ex: &crate::extract::Extraction<'_>,
    cache: &TranslationCache,
    answered: &BTreeSet<&str>,
    rows: &[Value],
    log: &mut dyn FnMut(&str),
) -> Result<LiveWritten> {
    let started = std::time::Instant::now();
    #[cfg(test)]
    {
        WRITE_LIVE_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let hook = WRITE_LIVE_HOOK
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook(&game.path);
        }
    }
    // Reuse a single parsed copy of each affected data file across
    // affected_files, apply_data_files, and loadtime::file_entry (and across
    // publishes when the caller holds an outer snapshot for the run).
    let _snapshot = crate::engine::snapshot::enter_for_game(game);
    let files = affected_files(game, ex, answered);
    let (ops_by_file, mut labels) = collect_live_files(game, copy, ex, cache, &files, true)?;
    if answered
        .iter()
        .any(|text| ex.backstop_names.contains(*text))
    {
        loadtime::compared_names(game, ex, cache, &mut labels);
    }
    let labels = labels.to_json();
    let mut place = Place::new(game, &cache.source_lang, &cache.target_lang);
    place.copy = copy.to_path_buf();
    let fresh = || {
        skeleton(
            game.engine.as_str(),
            &loadtime::fingerprint(game),
            &cache.source_lang,
            &cache.target_lang,
        )
    };
    let mut written = LiveWritten::default();
    update(&place, fresh, |json| {
        written = merge_live(json, &ops_by_file, &labels, rows);
        let changed = written != LiveWritten::default();
        if changed {
            crate::game_store::check_live_section(&json["live"])?;
            let has_entries = json["seen"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|entry| entry.get("text").is_some());
            if let Some(record) = crate::autofix::seen::pending_file_record(
                &place.game,
                &cache.source_lang,
                &cache.target_lang,
                place.existing().as_deref(),
                has_entries,
            )? {
                apply_seen_record(json, &record);
            }
        }
        Ok(changed)
    })?;
    if written != LiveWritten::default() {
        log(&format!(
            "  load-time live: {} file(s), {} answer(s), {} label(s), {} drawn row(s) in {} ms",
            written.files,
            answered.len(),
            written.labels,
            written.drawn,
            started.elapsed().as_millis()
        ));
    }
    Ok(written)
}

/// Put new operations, labels and drawn rows into the live section where
/// they differ from what the file already says.
pub(crate) fn merge_live(
    json: &mut Value,
    ops_by_file: &BTreeMap<String, Value>,
    labels: &Value,
    rows: &[Value],
) -> LiveWritten {
    let mut written = LiveWritten::default();
    let current_ops: BTreeMap<String, Value> = ops_by_file
        .keys()
        .map(|key| {
            let now = json["live"]["files"]
                .get(key)
                .or_else(|| json["files"].get(key))
                .cloned()
                .unwrap_or_else(|| json!([]));
            (key.clone(), now)
        })
        .collect();
    let current_label = |json: &Value, original: &str| -> Option<Value> {
        json["live"]["labels"]
            .get(original)
            .or_else(|| json["labels"].get(original))
            .and_then(|row| row.get("to"))
            .cloned()
    };
    let new_labels: Vec<(String, Value)> = labels
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(original, row)| current_label(json, original).as_ref() != row.get("to"))
        .map(|(original, row)| (original.clone(), row.clone()))
        .collect();
    if !json["live"].is_object() {
        json["live"] = json!({});
    }
    let live = json["live"].as_object_mut().expect("an object");
    for (key, ops) in ops_by_file {
        if current_ops.get(key) != Some(ops) {
            live.entry("files")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .map(|files| files.insert(key.clone(), ops.clone()));
            written.files += 1;
        }
    }
    for (original, row) in new_labels {
        live.entry("labels")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .map(|labels| labels.insert(original, row));
        written.labels += 1;
    }
    if !rows.is_empty() {
        let drawn = live
            .entry("drawn")
            .or_insert_with(|| json!([]))
            .as_array_mut();
        if let Some(drawn) = drawn {
            let have: BTreeSet<String> = drawn.iter().map(Value::to_string).collect();
            let mut added = BTreeSet::new();
            for row in rows {
                let key = row.to_string();
                if !have.contains(&key) && added.insert(key) {
                    drawn.push(row.clone());
                    written.drawn += 1;
                }
            }
        }
    }
    if live.is_empty() {
        json.as_object_mut().map(|object| object.remove("live"));
    }
    written
}

/// Whether live answers for this game go into the translation file.
pub fn load_time(game: &Game, cfg: &Settings) -> bool {
    crate::game_mode::mode(cfg, game).uses_file()
}

/// A live answer in either mode: the translation file's live section in
/// load-time mode, else text fit's live table in the working copy.
#[allow(clippy::too_many_arguments)]
pub(crate) fn publish_live(
    game: &Game,
    cfg: &Settings,
    copy: &Path,
    ex: &crate::extract::Extraction<'_>,
    cache: &TranslationCache,
    answered: &BTreeSet<&str>,
    rows: &[Value],
    log: &mut dyn FnMut(&str),
) -> Result<bool> {
    crate::game_store::publish_live(copy, log, |log| {
        if load_time(game, cfg) {
            if answered.is_empty() && rows.is_empty() {
                return Ok(());
            }
            write_live(game, copy, ex, cache, answered, rows, log).map(|_| ())
        } else {
            textfit::append_live(game, copy, rows)
        }
    })
}

// ---------------------------------------------------------------------------
// Mismatches into the issue log
// ---------------------------------------------------------------------------

/// How far into the plugin's log the issue log has been brought, beside it
/// in the working copy.
use crate::game_store::REPORTED;

/// Operations the plugin skipped because their original changed, not yet in
/// the local issue log: recorded there now. Returns how many.
pub(crate) fn report_mismatches(original: &Path, copy: &Path) -> Result<usize> {
    use std::io::{Read, Seek, SeekFrom};
    let log = crate::game_store::copy_path(copy, loadtime::LOG_FILE);
    let Ok(mut file) = std::fs::File::open(&log) else {
        return Ok(0);
    };
    let len = file.metadata().map_or(0, |meta| meta.len()) as usize;
    let marker = crate::game_store::copy_path(copy, REPORTED);
    let from = std::fs::read_to_string(&marker)
        .ok()
        .and_then(|text| text.trim().parse::<usize>().ok())
        .filter(|from| *from <= len)
        .unwrap_or(0);
    // Only the part not reported yet is read: the log grows all session.
    let mut raw = Vec::new();
    if file.seek(SeekFrom::Start(from as u64)).is_err() || file.read_to_end(&mut raw).is_err() {
        return Ok(0);
    }
    // Only whole lines: the plugin may be writing the last one.
    let Some(end) = raw.iter().rposition(|b| *b == b'\n') else {
        return Ok(0);
    };
    let whole = end + 1;
    let end = from + whole;
    let mut found = Vec::new();
    let mut ambiguous = Vec::new();
    for line in String::from_utf8_lossy(&raw[..whole]).lines() {
        let Ok(row) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if row["kind"] == "ambiguous" {
            if let (Some(file), Some(at)) = (row["file"].as_str(), row["at"].as_str()) {
                ambiguous.push((
                    file.to_owned(),
                    at.to_owned(),
                    row["answers"].as_u64().unwrap_or(2),
                    row["locations"].as_u64().unwrap_or(2),
                ));
            }
            continue;
        }
        if row["kind"] != "mismatch" {
            continue;
        }
        if let (Some(file), Some(at)) = (row["file"].as_str(), row["at"].as_str()) {
            found.push((
                file.to_owned(),
                at.to_owned(),
                row["op"].as_str().unwrap_or("set").to_owned(),
                row["live"] == true,
            ));
        }
    }
    if !found.is_empty() || !ambiguous.is_empty() {
        let mut issues = crate::diagnostics::PlayIssues::for_game(original, copy)?;
        for (file, at, op, live) in &found {
            issues.load_time_mismatch(file, at, op, *live)?;
        }
        for (file, at, answers, locations) in &ambiguous {
            issues.draw_time_ambiguous(file, at, *answers, *locations)?;
        }
    }
    crate::workdir::guard_copy(copy, original)?;
    crate::platform::verify_write(copy, Path::new(REPORTED))?;
    crate::config::atomic_write(&marker, end.to_string().as_bytes())?;
    Ok(found.len())
}

/// The log was taken by a rebuild: start counting from its beginning.
pub(crate) fn forget_reported(copy: &Path) {
    let _ = std::fs::remove_file(crate::game_store::copy_path(copy, REPORTED));
}

// ---------------------------------------------------------------------------
// The seen list
// ---------------------------------------------------------------------------

type Stamp = (u64, Option<std::time::SystemTime>);

static SEEN_READS: LazyLock<Mutex<HashMap<PathBuf, (Stamp, Value)>>> =
    LazyLock::new(Mutex::default);

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

/// The `seen` section and `stretch`, read again only when the file changed:
/// the game page asks every frame.
fn seen_part(path: &Path) -> Result<Value> {
    let now = stamp(path);
    if let Some(now) = now {
        if let Some((was, part)) = SEEN_READS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(path)
        {
            if *was == now {
                return Ok(part.clone());
            }
        }
    }
    let json = read(path)?;
    let part = json!({"seen": json["seen"], "stretch": json.get("stretch").cloned().unwrap_or(Value::Null)});
    if let Some(now) = now {
        SEEN_READS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(path.to_path_buf(), (now, part.clone()));
    }
    Ok(part)
}

/// The seen list in the translation file's `seen` section. Entries Auto
/// fix queued carry their `text`; entries Translate queued for a changed
/// original carry `where` and are left as they are.
pub(crate) struct TranslationFileStore {
    place: Place,
    pair: (String, String),
}

impl TranslationFileStore {
    pub(crate) fn for_game(game: &Path, source: &str, target: &str) -> Self {
        Self {
            place: Place::for_path(game, source, target),
            pair: (source.to_owned(), target.to_owned()),
        }
    }

    pub(crate) fn existing(&self) -> Option<PathBuf> {
        self.place.existing()
    }

    fn fresh(&self) -> Value {
        let game = self
            .place
            .game
            .to_str()
            .and_then(|path| Game::detect(path).ok());
        let (engine, fingerprint) = game
            .as_ref()
            .map(|game| (game.engine.as_str(), loadtime::fingerprint(game)))
            .unwrap_or_default();
        skeleton(engine, &fingerprint, &self.pair.0, &self.pair.1)
    }
}

fn entry_json(entry: &crate::autofix::seen::SeenEntry) -> Value {
    let mut value = serde_json::to_value(entry).unwrap_or_else(|_| json!({}));
    value["state"] = if entry.tries > 0 { "failed" } else { "queued" }.into();
    value["mapping"] = entry.mapping().into();
    value
}

fn apply_seen_record(json: &mut Value, record: &crate::autofix::seen::SeenRecord) -> bool {
    let wanted: Vec<Value> = record.entries.iter().map(entry_json).collect();
    let stretch = record
        .stretch
        .filter(|_| !record.entries.is_empty())
        .map(|stretch| serde_json::to_value(stretch).unwrap_or(Value::Null));
    let mut seen: Vec<Value> = json["seen"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry.get("text").is_none())
        .cloned()
        .collect();
    seen.extend(wanted);
    let changed = json["seen"].as_array() != Some(&seen)
        || json.get("stretch").filter(|value| !value.is_null()) != stretch.as_ref();
    json["seen"] = Value::Array(seen);
    match &stretch {
        Some(stretch) => json["stretch"] = stretch.clone(),
        None => {
            json.as_object_mut().map(|object| object.remove("stretch"));
        }
    }
    changed
}

impl crate::autofix::seen::SeenStore for TranslationFileStore {
    fn load(&self) -> Result<crate::autofix::seen::SeenRecord> {
        let Some(path) = self.place.existing() else {
            return Ok(Default::default());
        };
        let part = seen_part(&path)?;
        let entries = part["seen"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry.get("text").is_some())
            .map(|entry| serde_json::from_value(entry.clone()))
            .collect::<Result<_, _>>()
            .context("reading the seen list in the translation file")?;
        let stretch = serde_json::from_value(part["stretch"].clone()).unwrap_or(None);
        Ok(crate::autofix::seen::SeenRecord { entries, stretch })
    }

    fn save(&mut self, record: &crate::autofix::seen::SeenRecord) -> Result<()> {
        if record.entries.is_empty() && self.place.existing().is_none() {
            return Ok(());
        }
        update(
            &self.place,
            || self.fresh(),
            |json| Ok(apply_seen_record(json, record)),
        )?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Export and import
// ---------------------------------------------------------------------------

/// What importing a translation file did.
#[derive(Debug, Default)]
pub(crate) struct Imported {
    pub path: PathBuf,
    pub source: String,
    pub target: String,
    pub fingerprint_matches: bool,
    /// Answers recovered into the cache, so a later rebuild keeps them.
    pub answers: usize,
    /// Operations whose line could not be recovered.
    pub unmatched: usize,
}

impl std::fmt::Display for Imported {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Translation file installed for {} → {}: {} answer(s) added to the cache.",
            self.source, self.target, self.answers
        )?;
        if self.unmatched > 0 {
            write!(
                formatter,
                " {} change(s) match no line of this game and stay in the file until the next Translate.",
                self.unmatched
            )?;
        }
        if !self.fingerprint_matches {
            write!(
                formatter,
                " It was made for a different version of the game."
            )?;
        }
        Ok(())
    }
}

/// "Import" of a translation file: it is checked, installed beside the
/// game's launch executable (with the usual backup), and its answers are
/// recovered into the cache where a line maps cleanly: every label, every
/// `set` of a whole extracted line, and every `param` whose original is
/// unchanged. The rest (splices, plugin text-file cells) stays in the file.
/// Take in the translation files beside the game's launch executable that
/// RPGT didn't write (copied in from another player): their answers go
/// into the cache as an import does, below any line the player edited or
/// reviewed. Each file taken in is one Activity entry. Returns the lines
/// taken in.
pub(crate) fn take_in(game: &Game, cfg: &Settings) -> Result<usize> {
    if !game.engine.is_mv_mz() {
        return Ok(0);
    }
    let dir = loadtime::translation_dir(game);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(0);
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(crate::game_store::is_translation_name)
                && path.is_file()
        })
        .filter(|path| !crate::game_store::translation_is_current(path))
        .collect();
    found.sort();
    let mut lines = 0;
    for path in found {
        let imported = import(&game.path, &path, cfg)
            .with_context(|| format!("taking in {}", path.display()))?;
        lines += imported.answers;
        use crate::activity::{self, ActivityKind, AppEvent};
        if activity::session().is_some() {
            activity::emit(Some(&game.into()), || {
                ActivityKind::App(AppEvent::TranslationFileFound {
                    lines: imported.answers,
                })
            });
        }
    }
    Ok(lines)
}

pub(crate) fn import(game: &Path, from: &Path, cfg: &Settings) -> Result<Imported> {
    let bytes = crate::game_store::translation_bytes(from)?;
    let json = crate::game_store::parse_translation(from, &bytes)?;
    let source = json["pair"]["source"]
        .as_str()
        .context("the translation file has no source language")?
        .to_owned();
    let target = json["pair"]["target"]
        .as_str()
        .context("the translation file has no target language")?
        .to_owned();
    anyhow::ensure!(
        !crate::lang::selection::same_language(&source, &target),
        "the translation file's languages are the same"
    );
    let game = Game::detect(game.to_str().context("game path is not valid Unicode")?)?;
    anyhow::ensure!(
        !crate::detect::has_copy_marker(&game.path),
        "choose the original game folder"
    );
    let fingerprint_matches = json["game"]["fingerprint"] == loadtime::fingerprint(&game).as_str();
    let scan_cfg = crate::engine::scan_cfg(cfg, &game)?;
    let assets = game.assets();
    let ex = crate::extract::extract(&game, scan_cfg.as_ref(), assets.as_ref())?;
    let (answers, unmatched) = recover_answers(&game, &ex, &json);
    let mut imported = Imported {
        source: source.clone(),
        target: target.clone(),
        fingerprint_matches,
        unmatched,
        ..Imported::default()
    };
    let safe: BTreeMap<String, crate::cache::Entry> = answers
        .into_iter()
        .filter(|(line, answer)| line != answer && crate::scriptcheck::safe_to_inject(line, answer))
        .map(|(line, answer)| {
            (
                crate::rpgmaker::text_key(&line),
                crate::cache::Entry {
                    t: answer,
                    meta: crate::cache::Provenance::new(crate::cache::Pass::Imported, None, false),
                },
            )
        })
        .collect();
    // Lines the player edited or reviewed rank above an import and stay.
    let merged = crate::cache::import_entries(&game.path, &source, &target, safe, BTreeMap::new())?;
    imported.answers = merged.new + merged.replaced;
    let place = Place::new(&game, &source, &target);
    let _lock = crate::game_store::lock_translation(&game.path)?;
    imported.path = write_at(&place, place.existing().as_deref(), &bytes)?.0;
    Ok(imported)
}

/// (line, answer) pairs a translation file states plainly, and how many of
/// its operations state no whole line.
fn recover_answers(
    game: &Game,
    ex: &crate::extract::Extraction<'_>,
    json: &Value,
) -> (Vec<(String, String)>, usize) {
    let mut answers = Vec::new();
    for (original, row) in json["labels"].as_object().into_iter().flatten() {
        if let Some(to) = row["to"].as_str() {
            answers.push((original.clone(), to.to_owned()));
        }
    }
    let mut at_location: HashMap<(String, String), &str> = HashMap::new();
    for (file, path, source) in &ex.locations {
        if let Some(pointer) = plain_pointer(path) {
            at_location.insert((format!("data/{file}"), pointer), source.as_str());
        }
    }
    let mut unmatched = 0;
    let plugins = super::plugins::read(game).unwrap_or_default();
    for (key, ops) in json["files"].as_object().into_iter().flatten() {
        if key == super::loadtime_plugins::PLUGINS_KEY {
            for op in ops.as_array().into_iter().flatten() {
                match super::loadtime_plugins::recover_param(&plugins, op) {
                    Some(pair) => answers.push(pair),
                    None => unmatched += 1,
                }
            }
            continue;
        }
        let original = key
            .strip_prefix("data/")
            .and_then(|file| data::load_data_file(&layout::data_path(game, file)).ok())
            .map(|(value, _)| value);
        for op in ops.as_array().into_iter().flatten() {
            let recovered = (|| {
                let at = op["at"].as_str()?;
                let line = at_location.get(&(key.clone(), at.to_owned()))?;
                let to = op["to"].as_str().filter(|_| op["op"] == "set")?;
                // The original still says what the operation was made for.
                let now = original.as_ref()?.pointer(at)?;
                (loadtime::was_hash(now) == op["was"].as_str()? && now == *line)
                    .then(|| ((*line).to_owned(), to.to_owned()))
            })();
            match recovered {
                Some(pair) => answers.push(pair),
                None => unmatched += 1,
            }
        }
    }
    (answers, unmatched)
}

/// A location path as a JSON pointer, when it is one (no embedded JSON,
/// words or comment tags).
fn plain_pointer(path: &[crate::extract::Seg]) -> Option<String> {
    use crate::extract::Seg;
    let mut segments = Vec::new();
    for seg in path {
        match seg {
            Seg::Idx(index) => segments.push(index.to_string()),
            Seg::Key(key) => segments.push(key.clone()),
            _ => return None,
        }
    }
    Some(loadtime::pointer(&segments))
}

#[cfg(test)]
#[path = "translation_file_tests.rs"]
mod tests;
