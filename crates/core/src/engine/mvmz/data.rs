//! MV/MZ data files and byte-faithful editor JSON serialization.

use super::layout;
use crate::cache::TranslationCache;
use crate::detect::Game;
use crate::engine::FileEdits;
use crate::extract::{ScriptLit, Seg};
use crate::jslex;
use crate::scriptcheck::safe_to_inject;
use anyhow::Result;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;

const DATA_FILE_LIMIT: u64 = 64 << 20;

pub(super) fn read_data_bytes(path: &Path) -> Result<Vec<u8>> {
    let meta = std::fs::metadata(path)?;
    anyhow::ensure!(
        meta.is_file(),
        "expected a game data file: {}",
        path.display()
    );
    let too_large = || {
        format!(
            "data file exceeds {DATA_FILE_LIMIT} bytes: {}",
            path.display()
        )
    };
    anyhow::ensure!(meta.len() <= DATA_FILE_LIMIT, "{}", too_large());
    crate::engine::snapshot::record_disk_read(path);
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(DATA_FILE_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    anyhow::ensure!(bytes.len() as u64 <= DATA_FILE_LIMIT, "{}", too_large());
    Ok(bytes)
}

fn parse_data_bytes(path: &Path, bytes: &[u8]) -> Result<(Value, Option<String>)> {
    let raw = std::str::from_utf8(bytes)?;
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    if path.extension().map(|e| e == "json").unwrap_or(false) {
        return Ok((serde_json::from_str(raw)?, None));
    }
    static VAR_ASSIGN_RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^\s*var\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*").expect("var assign regex")
    });
    let caps = VAR_ASSIGN_RE
        .captures(raw)
        .ok_or_else(|| anyhow::anyhow!("unrecognized data file format"))?;
    let name = caps[1].to_string();
    let payload = raw[caps.get(0).unwrap().end()..].trim_end();
    let payload = payload.strip_suffix(';').unwrap_or(payload);
    Ok((serde_json::from_str(payload)?, Some(name)))
}

/// Shared, read-only handle to a parsed MV/MZ (or foreign VX Ace) data file.
/// Reuses the active run's [`crate::engine::snapshot::GameSnapshot`] when `path`
/// belongs to the snapshot's game root.
pub(crate) fn load_data_file_shared(
    path: &Path,
) -> Result<std::sync::Arc<crate::engine::snapshot::CachedDataFile>> {
    use crate::engine::snapshot::{self, CachedDataFile};
    use sha2::Digest;

    if let Some(value) = crate::engine::foreign_data_json_shared(path) {
        let value = value?;
        return Ok(std::sync::Arc::new(CachedDataFile {
            value: (*value).clone(),
            var_name: None,
            sha256: [0; 32],
        }));
    }
    if let Some(snap) = snapshot::for_path(path) {
        if let Some(cached) = snap.get_data_file(path) {
            return Ok(cached);
        }
        let bytes = read_data_bytes(path)?;
        let raw_len = bytes.len();
        let sha256: [u8; 32] = sha2::Sha256::digest(&bytes).into();
        let (value, var_name) = parse_data_bytes(path, &bytes)?;
        let entry = std::sync::Arc::new(CachedDataFile {
            value,
            var_name,
            sha256,
        });
        return Ok(snap.insert_data_file(path.to_path_buf(), entry, raw_len));
    }
    let bytes = read_data_bytes(path)?;
    let sha256: [u8; 32] = sha2::Sha256::digest(&bytes).into();
    let (value, var_name) = parse_data_bytes(path, &bytes)?;
    Ok(std::sync::Arc::new(CachedDataFile {
        value,
        var_name,
        sha256,
    }))
}

/// Borrow-friendly shared handle to a parsed data file's JSON [`Value`]
/// (either MV/MZ or VX Ace) with zero cloning when backed by a snapshot.
#[derive(Clone)]
pub(crate) enum SharedValue {
    Data(std::sync::Arc<crate::engine::snapshot::CachedDataFile>),
    Foreign(std::sync::Arc<Value>),
    Null,
}

impl From<Value> for SharedValue {
    fn from(value: Value) -> Self {
        if value.is_null() {
            Self::Null
        } else {
            Self::Foreign(std::sync::Arc::new(value))
        }
    }
}

impl std::ops::Deref for SharedValue {
    type Target = Value;

    fn deref(&self) -> &Value {
        static NULL: Value = Value::Null;
        match self {
            Self::Data(file) => &file.value,
            Self::Foreign(value) => value,
            Self::Null => &NULL,
        }
    }
}

/// Shared, read-only JSON value for a data file (MV/MZ or VX Ace) without
/// cloning when backed by a snapshot.
pub(crate) fn load_data_value_shared(path: &Path) -> Result<SharedValue> {
    if let Some(value) = crate::engine::foreign_data_json_shared(path) {
        return Ok(SharedValue::Foreign(value?));
    }
    Ok(SharedValue::Data(load_data_file_shared(path)?))
}

/// A standard MV/MZ JSON file or a custom MV `var DataXxx = ...;` file.
pub fn load_data_file(path: &Path) -> Result<(Value, Option<String>)> {
    if let Some(value) = crate::engine::foreign_data_json_shared(path) {
        return Ok(((*value?).clone(), None));
    }
    let cached = load_data_file_shared(path)?;
    Ok((cached.value.clone(), cached.var_name.clone()))
}

/// A single-line `<name: value>` tag. Offsets exclude the value's padding
/// so the rest of the stored comment survives a rewrite unchanged.
pub(crate) fn comment_tags(text: &str) -> impl Iterator<Item = (&str, std::ops::Range<usize>)> {
    let mut remaining = text;
    std::iter::from_fn(move || loop {
        let (_, open) = remaining.split_once('<')?;
        let (body, rest) = open.split_once('>')?;
        remaining = rest;
        if body.contains(['<', '\r', '\n']) {
            continue;
        }
        let Some((tag, value)) = body.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if tag.is_empty() || tag != tag.trim() || value.is_empty() {
            continue;
        }
        let start = value.as_ptr() as usize - text.as_ptr() as usize;
        return Some((tag, start..start + value.len()));
    })
}

/// MV/MZ's command108 gathers its own parameter and the following 408s.
pub(crate) fn comment_block(items: &[Value], first: usize) -> Option<Vec<&str>> {
    let mut lines = Vec::new();
    for (index, command) in items.get(first..)?.iter().enumerate() {
        let code = if index == 0 { 108 } else { 408 };
        if command.get("code").and_then(Value::as_i64) != Some(code) {
            break;
        }
        lines.push(command.get("parameters")?.get(0)?.as_str()?);
    }
    (!lines.is_empty()).then_some(lines)
}

/// Match JSON.stringify in the observer before hashing, including line boundaries.
pub(crate) fn comment_signature(lines: &[&str]) -> String {
    serde_json::json!(lines).to_string()
}

pub(super) fn apply_file(
    g: &Game,
    wd: &Path,
    relfile: &str,
    edits: FileEdits<'_>,
    cache: &TranslationCache,
    log: &mut dyn FnMut(&str),
) -> Result<(usize, usize, usize)> {
    let locs = edits.locations;
    let lits = edits.scripts;
    let (applied, refused) = match relfile {
        path if super::scan::is_html_title_file(path) => apply_html_title(wd, path, locs, cache)?,
        "plugins.js" => super::plugins::apply(g, wd, locs, cache)?,
        path if path.starts_with("plugins/") && path.ends_with(".js") => {
            return apply_plugin_source(g, wd, path, lits, cache, log);
        }
        path if path.ends_with("package.json") => apply_plain_json(wd, path, locs, cache)?,
        path if super::datafiles::is_data_file(path) => {
            return super::datafiles::apply(g, wd, path, locs, lits, cache, log);
        }
        _ => return apply_data_file(g, wd, relfile, edits, cache, log),
    };
    Ok((applied, refused, 0))
}

/// Restore refused plugin parameters even when no translation is applied.
pub(super) fn repair_plugin_parameters(game: &Game, copy: &Path) -> Result<()> {
    use anyhow::Context as _;
    use std::collections::VecDeque;

    let Some(original) = super::plugins::read(game) else {
        return Ok(());
    };
    let relative = format!("{}/plugins.js", game.js_base);
    let current = match std::fs::read_to_string(copy.join(&relative)) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("reading the working copy's plugin list"),
    };
    let (header, body, tail) =
        super::plugins::split(&current).context("unrecognized working copy plugins.js format")?;
    let mut entries: Vec<Value> = serde_json::from_str(&body)?;
    let mut by_name = BTreeMap::<String, VecDeque<usize>>::new();
    for (index, entry) in entries.iter().enumerate() {
        if let Some(name) = entry["name"].as_str() {
            by_name.entry(name.to_owned()).or_default().push_back(index);
        }
    }
    let paired: Vec<_> = original
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let destination = by_name.get_mut(entry["name"].as_str()?)?.pop_front()?;
            (entry["parameters"] != entries[destination]["parameters"])
                .then_some((index, destination))
        })
        .collect();
    if paired.is_empty() {
        return Ok(());
    }

    let assets = game.assets();
    let mut ex = crate::extract::Extraction::new(assets.as_ref());
    super::scan::extract_plugin_parameters(game, &mut ex)?;
    let mut paths = BTreeMap::<usize, Vec<_>>::new();
    for (_, path, original) in &ex.locations {
        if let [Seg::Idx(index), Seg::Key(key), path @ ..] = path.as_slice() {
            if key == "parameters" {
                paths.entry(*index).or_default().push((path, original));
            }
        }
    }
    let mut changed = false;
    for (index, destination) in paired {
        let Some(parameters) = original[index].get("parameters") else {
            // A removed parameter table must not stay active in an older copy.
            if let Some(entry) = entries[destination].as_object_mut() {
                changed |= entry.remove("parameters").is_some();
            }
            continue;
        };
        let mut restored = parameters.clone();
        let current = &entries[destination]["parameters"];
        for &(path, original_text) in paths.get(&index).into_iter().flatten() {
            if let Some(text) = read_parameter_text(current, path) {
                if text != *original_text && safe_to_inject(original_text, &text) {
                    replace_value(&mut restored, path, original_text, &text);
                }
            }
        }
        if &restored != current {
            entries[destination]["parameters"] = restored;
            changed = true;
        }
    }
    if changed {
        write_file(
            copy,
            &relative,
            &format!("{header}{}{tail}", dump_plugins_js(&entries)),
        )?;
    }
    Ok(())
}

pub(crate) fn read_parameter_text(value: &Value, path: &[Seg]) -> Option<String> {
    let Some((step, rest)) = path.split_first() else {
        return value.as_str().map(str::to_owned);
    };
    match step {
        Seg::Key(key) => read_parameter_text(value.get(key)?, rest),
        Seg::Idx(index) => read_parameter_text(value.get(index)?, rest),
        Seg::Json => read_parameter_text(&serde_json::from_str(value.as_str()?).ok()?, rest),
        Seg::Word(index) if rest.is_empty() => {
            value.as_str()?.split(' ').nth(*index).map(str::to_owned)
        }
        Seg::CommentTag(index, name) if rest.is_empty() => {
            let text = value.as_str()?;
            let (tag, range) = comment_tags(text).nth(*index)?;
            (tag == name).then(|| text[range].to_owned())
        }
        _ => None,
    }
}

/// The translation must keep the shape of the field it lands in: an editor
/// that stored an indented, newline-terminated string should stay that way.
pub(crate) fn keep_layout(original: &str, translated: &str) -> String {
    let lead: String = original.chars().take_while(|c| c.is_whitespace()).collect();
    let trail: String = original
        .chars()
        .rev()
        .take_while(|c| c.is_whitespace())
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("{lead}{}{trail}", translated.trim())
}

/// One cached string per JSON path, written back into a working-copy file.
/// Returns (applied, refused): a cached value that no longer passes the checks
/// is counted as refused instead of corrupting the file.
pub(super) fn set_all(
    value: &mut Value,
    locs: &[(&Vec<Seg>, String)],
    cache: &TranslationCache,
    file: &str,
) -> (usize, usize) {
    set_values(
        value,
        locs.iter()
            .map(|(path, source)| (path.as_slice(), source.as_str())),
        cache,
        file,
        &crate::extract::EscapeScopes::default(),
    )
}

fn set_values<'a>(
    value: &mut Value,
    locs: impl Iterator<Item = (&'a [Seg], &'a str)>,
    cache: &TranslationCache,
    file: &str,
    escape_scopes: &crate::extract::EscapeScopes,
) -> (usize, usize) {
    let mut applied = 0usize;
    let mut refused = 0usize;
    for (path, original) in locs {
        let Some(tr) = cache.get_at(file, path, None, original) else {
            continue;
        };
        if tr == original {
            continue;
        }
        if !escape_scopes.for_source(original).safe(original, tr) {
            refused += 1;
            continue;
        }
        let tr = keep_layout(original, tr);
        if replace_value(value, path, original, &tr) {
            applied += 1;
        } else if path
            .iter()
            .any(|seg| matches!(seg, Seg::Word(_) | Seg::Json | Seg::CommentTag(..)))
        {
            refused += 1;
        }
    }
    (applied, refused)
}
/// Nested editor values are themselves strings containing JSON. Rebuild a
/// container only after a child was located and changed successfully.
fn replace_value(value: &mut Value, path: &[Seg], original: &str, translated: &str) -> bool {
    let Some((head, rest)) = path.split_first() else {
        if value.as_str() == Some(original) {
            *value = Value::String(translated.to_owned());
            return true;
        }
        return false;
    };
    match head {
        Seg::Key(key) => {
            if matches!(rest, [Seg::Idx(0), Seg::CommentTag(..)])
                && (key != "parameters"
                    || !matches!(value.get("code").and_then(Value::as_i64), Some(108 | 408)))
            {
                return false;
            }
            value
                .get_mut(key)
                .is_some_and(|child| replace_value(child, rest, original, translated))
        }
        Seg::Idx(index) => value
            .get_mut(index)
            .is_some_and(|child| replace_value(child, rest, original, translated)),
        Seg::Json => {
            let Some(mut decoded) = value
                .as_str()
                .and_then(|text| serde_json::from_str(text).ok())
            else {
                return false;
            };
            if !replace_value(&mut decoded, rest, original, translated) {
                return false;
            }
            let mut encoded = String::new();
            write_value_compact(&decoded, &mut encoded);
            *value = Value::String(encoded);
            true
        }
        Seg::Word(index) => {
            let Some(text) = value.as_str() else {
                return false;
            };
            if *index == 0 || !rest.is_empty() || translated.contains([' ', '\r', '\n']) {
                return false;
            }
            let mut words: Vec<_> = text.split(' ').collect();
            if words.get(*index) != Some(&original) {
                return false;
            }
            words[*index] = translated;
            *value = Value::String(words.join(" "));
            true
        }
        Seg::CommentTag(index, name) => {
            let Some(text) = value.as_str() else {
                return false;
            };
            if !rest.is_empty()
                || translated.is_empty()
                || translated.contains(['<', '>', '\r', '\n', '\u{2028}', '\u{2029}'])
            {
                return false;
            }
            let Some((tag, range)) = comment_tags(text).nth(*index) else {
                return false;
            };
            if tag != name || &text[range.clone()] != original {
                return false;
            }
            let mut text = text.to_owned();
            text.replace_range(range, translated);
            *value = Value::String(text);
            true
        }
    }
}

// ---------------------------------------------------------------------------
// Per-file writers
// ---------------------------------------------------------------------------

pub(super) fn write_file(wd: &Path, rel: &str, text: &str) -> Result<()> {
    write_bytes(wd, rel, text.as_bytes())
}

pub(super) fn write_bytes(wd: &Path, rel: &str, bytes: &[u8]) -> Result<()> {
    anyhow::ensure!(
        !rel.is_empty()
            && Path::new(rel)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
        "invalid injection path: {rel}"
    );
    crate::platform::verify_write(wd, Path::new(rel))?;
    let p = wd.join(rel);
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::config::atomic_write(&p, bytes).map_err(|error| {
        if let Some(io_error) = error.downcast_ref::<std::io::Error>() {
            if crate::platform::is_sharing_error(io_error) {
                return error.context(format!("close the game first: {} is in use", p.display()));
            }
        }
        error
    })?;
    Ok(())
}

/// What a load-time injection keeps in memory instead of writing to the copy.
#[derive(Default, Debug)]
pub(crate) struct Captured {
    /// The translated value of every changed `data/*.json`, keyed by its
    /// name under the data folder.
    pub data: BTreeMap<String, Value>,
    /// The translated plugin list, indexed like the original `plugins.js`.
    pub plugins: Option<Vec<Value>>,
    /// Plugin text files the injector edited, keyed by their path under the
    /// data folder.
    pub texts: BTreeMap<String, TextCapture>,
}

/// One edited plugin text file: the edited cells as spans of the decoded
/// original, and the bytes copy mode would have written.
#[derive(Debug, Clone)]
pub(crate) struct TextCapture {
    /// Decoded original text (a leading byte-order mark included).
    pub source: String,
    /// The original file's bytes.
    pub original: Vec<u8>,
    pub bytes: Vec<u8>,
    /// `utf-8`, `utf-16le`, `utf-16be`, `us-ascii` or `shift_jis`.
    pub charset: &'static str,
    pub cells: Vec<TextCell>,
}

#[derive(Debug, Clone)]
pub(crate) struct TextCell {
    pub row: usize,
    pub col: usize,
    /// The cell's raw span in the decoded `source`.
    pub span: std::ops::Range<usize>,
    /// The same span in the original file's bytes.
    pub bytes: std::ops::Range<usize>,
    /// The cell's value before and after the edit.
    pub value: String,
    pub translated: String,
    /// The raw replacement for `span`, quotes included, and its bytes in
    /// the file's encoding.
    pub to: String,
    pub raw: Vec<u8>,
}

struct CaptureState {
    files: Captured,
    suppress_writes: bool,
}

thread_local! {
    static CAPTURE: std::cell::RefCell<Option<CaptureState>> =
        const { std::cell::RefCell::new(None) };
}

fn run_with_capture<T>(
    suppress_writes: bool,
    run: impl FnOnce() -> Result<T>,
) -> Result<(T, Captured)> {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            CAPTURE.with(|capture| capture.borrow_mut().take());
        }
    }
    CAPTURE.with(|capture| {
        *capture.borrow_mut() = Some(CaptureState {
            files: Captured::default(),
            suppress_writes,
        });
    });
    let reset = Reset;
    let result = run()?;
    let files = CAPTURE.with(|capture| {
        capture
            .borrow_mut()
            .take()
            .map(|state| state.files)
            .unwrap_or_default()
    });
    drop(reset);
    Ok((result, files))
}

/// Run an injection with its results kept in memory instead of written to
/// the copy: `data/*.json`, plugin parameters and plugin text files.
pub(crate) fn capture_data_files<T>(run: impl FnOnce() -> Result<T>) -> Result<(T, Captured)> {
    run_with_capture(true, run)
}

/// Run a copy-mode injection: write files to the copy AND capture the
/// translated results in memory during the same pass so the translation file
/// is built without running the injector twice.
pub(crate) fn capture_and_write_data_files<T>(
    run: impl FnOnce() -> Result<T>,
) -> Result<(T, Captured)> {
    run_with_capture(false, run)
}

/// Whether a load-time injection is capturing on this thread: data files
/// are then kept in memory, not written.
pub(crate) fn capturing() -> bool {
    CAPTURE.with(|capture| {
        capture
            .borrow()
            .as_ref()
            .is_some_and(|state| state.suppress_writes)
    })
}

/// Keep a result in the capture when a load-time or copy-mode capture is
/// running. Returns true when writes to the working copy should be suppressed
/// (load-time mode), and false in copy mode so the caller still writes.
pub(super) fn capture(keep: impl FnOnce(&mut Captured)) -> bool {
    CAPTURE.with(|capture| {
        capture.borrow_mut().as_mut().is_some_and(|state| {
            keep(&mut state.files);
            state.suppress_writes
        })
    })
}

/// MV/MZ JSON data, or custom MV data wrapped in a JS variable assignment.
/// The original is parsed, patched, and re-serialized with the same wrapper.
fn apply_data_file(
    g: &Game,
    wd: &Path,
    fname: &str,
    edits: FileEdits<'_>,
    cache: &TranslationCache,
    log: &mut dyn FnMut(&str),
) -> Result<(usize, usize, usize)> {
    let orig = layout::data_path(g, fname);
    let (mut data, var_name) = match load_data_file(&orig) {
        Ok(v) => v,
        // Encrypted or unreadable: extraction skipped it too.
        Err(_) => return Ok((0, 0, 0)),
    };
    let before = dump_json(&data, " ");
    let names = apply_names(&mut data, fname, &edits, cache);
    let regular = edits.locations.iter().filter_map(|(path, source)| {
        (!names.handled.contains(path.as_slice())).then_some((path.as_slice(), source.as_str()))
    });
    let (applied, refused) = set_values(&mut data, regular, cache, fname, edits.escape_scopes);
    let literals = apply_script_lits(&mut data, edits.scripts, cache, log);
    let body = dump_json(&data, " ");
    let destination = format!("{}/{}", g.data_base, fname);
    let restored = if names.restore.is_empty() {
        0
    } else {
        load_data_file(&wd.join(&destination))
            .ok()
            .map_or(0, |(copy, _)| {
                names
                    .restore
                    .iter()
                    .filter(|(path, source)| {
                        get_by_path(&copy, path)
                            .and_then(Value::as_str)
                            .is_some_and(|text| text != *source)
                    })
                    .count()
            })
    };
    let captured = var_name.is_none()
        && fname.ends_with(".json")
        && capture(|files| {
            if body != before {
                files.data.insert(fname.to_owned(), data.clone());
            }
        });
    if captured {
        // Load-time mode: the copy keeps the original file and the
        // difference becomes operations in the translation file.
    } else if body != before || restored > 0 {
        let text = match &var_name {
            Some(v) => format!("var {v} = {body};"),
            None => body,
        };
        write_file(wd, &destination, &text)?;
    }
    Ok((
        applied + names.written + restored,
        refused + names.refused,
        literals,
    ))
}

#[derive(Default)]
struct AppliedNames<'a> {
    written: usize,
    refused: usize,
    handled: BTreeSet<&'a [Seg]>,
    restore: Vec<(&'a [Seg], &'a str)>,
}

fn apply_names<'a>(
    data: &mut Value,
    file: &str,
    edits: &'a FileEdits<'a>,
    cache: &TranslationCache,
) -> AppliedNames<'a> {
    use super::text_codes::{name_boxes, translate_name_boxes};
    let mut names = AppliedNames::default();
    if edits.names.is_empty() {
        return names;
    }
    let boxes = edits.name_boxes.iter().filter_map(|&(path, source)| {
        name_boxes(source)
            .any(|label| edits.names.contains_key(&label.literal()))
            .then_some((path, source, None))
    });
    let actors = edits
        .locations
        .iter()
        .filter(|(path, _)| crate::characters::is_database_actor_name(file, path))
        .filter_map(|(path, source)| {
            Some((
                *path,
                source.as_str(),
                Some(edits.names.get(source.trim())?.as_str()),
            ))
        });
    for (path, source, actor_name) in boxes.chain(actors) {
        if get_by_path(data, path).and_then(Value::as_str) != Some(source) {
            continue;
        }
        let answer = if let Some(name) = actor_name {
            name.to_owned()
        } else {
            let cached = cache.get_at(file, path, None, source).unwrap_or(source);
            let base = if edits.escape_scopes.for_source(source).safe(source, cached) {
                cached
            } else {
                names.refused += 1;
                source
            };
            translate_name_boxes(source, base, |name| {
                edits.names.get(name).map(String::as_str)
            })
        };
        if !edits.escape_scopes.for_source(source).safe(source, &answer) {
            continue;
        }
        names.handled.insert(path);
        let answer = keep_layout(source, &answer);
        if answer == source {
            names.restore.push((path, source));
        } else if set_by_path(data, path, &answer) {
            names.written += 1;
        }
    }
    names
}

/// Verify a whole JavaScript document exactly once after editing. The
/// per-line results preserve the event editor's original JSON boundaries.
pub(super) fn rewrite_code(
    lines: &[&str],
    edits: &[(usize, &ScriptLit)],
    cache: &TranslationCache,
    require_all: bool,
) -> Result<Option<(Vec<String>, usize)>, &'static str> {
    let mut offsets = Vec::with_capacity(lines.len());
    let mut offset = 0;
    for line in lines {
        offsets.push(offset);
        offset += line.len() + 1;
    }
    let source = lines.join("\n");
    let before = jslex::lex(&source);
    if before.broken {
        return Err("the original JavaScript could not be read");
    }
    let mut replacements = Vec::new();
    let mut wanted = BTreeMap::new();
    for &(line, lit) in edits {
        if lit.source.as_ref() != lines[line]
            || lit
                .command_source
                .as_deref()
                .is_some_and(|expected| expected != source)
        {
            return Err("the source changed after scanning");
        }
        let Some(translated) = cache.get_at(&lit.relfile, &lit.path, Some(lit.start), &lit.value)
        else {
            continue;
        };
        if translated == lit.value {
            continue;
        }
        if !safe_to_inject(&lit.value, translated) {
            if require_all {
                return Err("a cached translation failed the safety checks");
            }
            continue;
        }
        let start = offsets[line] + lit.start;
        let index = before
            .lits
            .binary_search_by_key(&start, |l| l.start)
            .map_err(|_| "a literal was no longer at its scanned location")?;
        let current = &before.lits[index];
        if current.end != offsets[line] + lit.end
            || current.value != lit.value
            || current.quote != lit.quote
            || current.substitution
        {
            return Err("a literal was changed after scanning");
        }
        if wanted.insert(index, translated).is_some() {
            return Err("two edits point to the same literal");
        }
        replacements.push((line, lit, translated));
    }
    if replacements.is_empty() {
        return Ok(None);
    }
    replacements.sort_by_key(|(line, lit, _)| (*line, lit.start));
    let mut replacements = replacements.into_iter().peekable();
    let edited: Vec<_> = lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let mut patched = String::new();
            let mut from = 0;
            while replacements
                .peek()
                .is_some_and(|(line, _, _)| *line == index)
            {
                let (_, lit, translation) = replacements.next().expect("peeked edit");
                patched.push_str(&line[from..lit.start]);
                patched.push_str(&jslex::encode(translation, lit.quote));
                from = lit.end;
            }
            patched.push_str(&line[from..]);
            patched
        })
        .collect();
    let after = jslex::lex(&edited.join("\n"));
    if after.broken
        || after.skeleton != before.skeleton
        || after.lits.len() != before.lits.len()
        || after
            .lits
            .iter()
            .zip(&before.lits)
            .enumerate()
            .any(|(i, (now, old))| {
                now.value != wanted.get(&i).copied().unwrap_or(&old.value)
                    || now.substitution != old.substitution
            })
    {
        return Err("the JavaScript changed shape");
    }
    Ok(Some((edited, wanted.len())))
}

fn apply_script_lits(
    data: &mut Value,
    lits: &[&ScriptLit],
    cache: &TranslationCache,
    log: &mut dyn FnMut(&str),
) -> usize {
    let mut by_command: BTreeMap<Vec<Seg>, Vec<&ScriptLit>> = BTreeMap::new();
    for lit in lits {
        let mut path = lit.path.clone();
        if let Some((first, _)) = lit.command {
            let index = path.len() - 3;
            path[index] = Seg::Idx(first);
        }
        by_command.entry(path).or_default().push(lit);
    }

    let mut applied = 0;
    for (path, group) in by_command {
        let head = group[0];
        let (paths, edits) = if let Some((first, last)) = head.command {
            let index = path.len() - 3;
            let paths = (first..=last)
                .map(|i| {
                    let mut line = path.clone();
                    line[index] = Seg::Idx(i);
                    line
                })
                .collect::<Vec<_>>();
            let edits = group
                .into_iter()
                .map(|lit| match lit.path[index] {
                    Seg::Idx(i) => (i - first, lit),
                    _ => unreachable!("event command index"),
                })
                .collect::<Vec<_>>();
            (paths, edits)
        } else {
            (vec![path], group.into_iter().map(|lit| (0, lit)).collect())
        };
        let result = paths
            .iter()
            .map(|path| get_by_path(data, path)?.as_str())
            .collect::<Option<Vec<_>>>()
            .ok_or("the command could no longer be located")
            .and_then(|lines| rewrite_code(&lines, &edits, cache, false));
        match result {
            Ok(Some((patched, count))) => {
                for (path, line) in paths.iter().zip(patched) {
                    set_by_path(data, path, &line);
                }
                applied += count;
            }
            Ok(None) => {}
            Err(reason) => log(&format!(
                "    refused a Script rewrite at {}{} — {reason}",
                head.relfile,
                head.location()
            )),
        }
    }
    applied
}

fn apply_plugin_source(
    game: &Game,
    copy: &Path,
    file: &str,
    lits: &[&ScriptLit],
    cache: &TranslationCache,
    log: &mut dyn FnMut(&str),
) -> Result<(usize, usize, usize)> {
    use anyhow::Context as _;
    let source = std::fs::read_to_string(layout::js_path(game, file))
        .with_context(|| format!("could not read original plugin source {file}"))?;
    crate::workdir::guard_copy(copy, &game.path)?;
    let target = copy.join(&game.js_base).join(file);
    anyhow::ensure!(
        target.canonicalize()?.starts_with(copy.canonicalize()?),
        "plugin target escaped the working copy: {file}"
    );
    let edits = lits.iter().map(|lit| (0, *lit)).collect::<Vec<_>>();
    match rewrite_code(&[&source], &edits, cache, true) {
        Ok(Some((patched, count))) => {
            if std::fs::read(&target)? != patched[0].as_bytes() {
                crate::config::atomic_write(&target, patched[0].as_bytes())?;
            }
            Ok((0, 0, count))
        }
        Ok(None) => Ok((0, 0, 0)),
        Err(reason) => {
            log(&format!(
                "    refused a plugin source rewrite at {file} — {reason}"
            ));
            // A reused copy may still carry a previously translated revision.
            // Publish the original as a whole when this revision is refused.
            if std::fs::read(&target)? != source.as_bytes() {
                crate::config::atomic_write(&target, source.as_bytes())?;
            }
            Ok((0, 0, 0))
        }
    }
}

/// Read a value by the same path grammar `set_by_path` writes with.
pub(crate) fn get_by_path<'a>(value: &'a Value, path: &[Seg]) -> Option<&'a Value> {
    let mut cur = value;
    for seg in path {
        cur = match (seg, cur) {
            (Seg::Key(k), Value::Object(o)) => o.get(k)?,
            (Seg::Idx(i), Value::Array(a)) => a.get(*i)?,
            _ => return None,
        };
    }
    Some(cur)
}

/// `package.json` / `www/package.json`.
fn apply_plain_json(
    wd: &Path,
    rel: &str,
    locs: &[(&Vec<Seg>, String)],
    cache: &TranslationCache,
) -> Result<(usize, usize)> {
    let path = wd.join(rel);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok((0, 0));
    };
    let Ok(mut data) = serde_json::from_str::<Value>(&raw) else {
        return Ok((0, 0));
    };
    let (applied, refused) = set_all(&mut data, locs, cache, rel);
    if applied > 0 {
        let mut text = dump_json(&data, "    ");
        if raw.ends_with('\n') {
            text.push('\n');
        }
        write_file(wd, rel, &text)?;
    }
    Ok((applied, refused))
}

/// The `<title>` in index.html: located by tag rather than by the offset the
/// extractor recorded, so a second run finds the already-translated title and
/// leaves it alone instead of writing at a stale byte range.
fn apply_html_title(
    wd: &Path,
    rel: &str,
    locs: &[(&Vec<Seg>, String)],
    cache: &TranslationCache,
) -> Result<(usize, usize)> {
    let Some((location, source)) = locs.first() else {
        return Ok((0, 0));
    };
    let path = wd.join(rel);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok((0, 0));
    };
    let Some(open) = raw.find("<title>") else {
        return Ok((0, 0));
    };
    let start = open + "<title>".len();
    let Some(rel_end) = raw[start..].find("</title>") else {
        return Ok((0, 0));
    };
    let end = start + rel_end;
    let Some(tr) = cache.get_at(rel, location, None, source) else {
        return Ok((0, 0));
    };
    if tr != source && !safe_to_inject(source, tr) {
        return Ok((0, 1));
    }
    // HTML title content is text. Encode it so an answer cannot close the
    // title element or introduce markup into the game's launch page.
    let title = if tr == source {
        std::borrow::Cow::Borrowed(source.as_str())
    } else {
        std::borrow::Cow::Owned(tr.trim().replace('&', "&amp;").replace('<', "&lt;"))
    };
    if title == raw[start..end] {
        return Ok((0, 0));
    }
    let text = format!("{}{}{}", &raw[..start], title, &raw[end..]);
    write_file(wd, rel, &text)?;
    Ok((1, 0))
}
// ---------------------------------------------------------------------------
// Path writing and serialization
// ---------------------------------------------------------------------------

/// Set `root[*path] = value`. False when the path no longer resolves — which is
/// how a file that changed underneath the extraction is refused rather than
/// half-written.
pub fn set_by_path(root: &mut Value, path: &[Seg], value: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    let mut cur = root;
    for seg in &path[..path.len() - 1] {
        cur = match (cur, seg) {
            (Value::Array(a), Seg::Idx(i)) => match a.get_mut(*i) {
                Some(v) => v,
                None => return false,
            },
            (Value::Object(o), Seg::Key(k)) => match o.get_mut(k.as_str()) {
                Some(v) => v,
                None => return false,
            },
            _ => return false,
        };
    }
    match (cur, &path[path.len() - 1]) {
        (Value::Array(a), Seg::Idx(i)) => match a.get_mut(*i) {
            Some(v) => {
                *v = Value::String(value.to_string());
                true
            }
            None => false,
        },
        (Value::Object(o), Seg::Key(k)) => match o.get_mut(k.as_str()) {
            Some(v) => {
                *v = Value::String(value.to_string());
                true
            }
            None => false,
        },
        _ => false,
    }
}

/// Serialize JSON the way the engine does.
///
/// `unit` is the indent for nested structures (data files use one space);
/// `compact_entries` is how the engine writes `plugins.js`: every top-level
/// object on its own line with no indentation inside it.
pub fn dump_json(v: &Value, unit: &str) -> String {
    let mut out = String::new();
    write_value(v, unit, 0, &mut out);
    out
}

/// `plugins.js` body style: one entry per line, each entry compact.
/// Matches `[` + `",\n".join(json.dumps(e))` + `]`.
pub fn dump_plugins_js(entries: &[Value]) -> String {
    if entries.is_empty() {
        return "[]".to_string();
    }
    let mut out = String::from("[");
    for (i, e) in entries.iter().enumerate() {
        if i > 0 {
            out.push_str(",\n");
        }
        write_value_compact(e, &mut out);
    }
    out.push(']');
    out
}

pub(super) fn write_value_compact(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_json_string(s, out),
        Value::Array(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_value_compact(x, out);
            }
            out.push(']');
        }
        Value::Object(o) => {
            if o.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_json_string(k, out);
                out.push_str(": ");
                write_value_compact(x, out);
            }
            out.push('}');
        }
    }
}

fn write_value(v: &Value, unit: &str, level: usize, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_json_string(s, out),
        Value::Array(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            let pad = unit.repeat(level + 1);
            let close = unit.repeat(level);
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push('\n');
                out.push_str(&pad);
                write_value(x, unit, level + 1, out);
            }
            out.push('\n');
            out.push_str(&close);
            out.push(']');
        }
        Value::Object(o) => {
            if o.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            let pad = unit.repeat(level + 1);
            let close = unit.repeat(level);
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push('\n');
                out.push_str(&pad);
                write_json_string(k, out);
                out.push_str(": ");
                write_value(x, unit, level + 1, out);
            }
            out.push('\n');
            out.push_str(&close);
            out.push('}');
        }
    }
}

fn write_json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

pub(super) fn glossary(g: &Game) -> Vec<String> {
    const WANTED: [&str; 7] = [
        "Actors.json",
        "Classes.json",
        "Enemies.json",
        "Skills.json",
        "Items.json",
        "Weapons.json",
        "Armors.json",
    ];
    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for fname in WANTED {
        let path = layout::data_path(g, fname);
        let Ok(cached) = load_data_file_shared(&path) else {
            continue;
        };
        let entries = match cached.value.as_array() {
            Some(a) => a,
            None => continue,
        };
        for ent in entries {
            if let Some(name) = ent.get("name").and_then(|n| n.as_str()) {
                if super::text::is_translatable(name) {
                    let n = name.trim().to_string();
                    if !n.is_empty() && seen.insert(n.clone()) {
                        out.push(n);
                        if out.len() >= 400 {
                            return out;
                        }
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn audit_write_refuses_to_create_directories_through_link() {
        let root = std::env::temp_dir().join(format!("rpgt-write-link-{}", std::process::id()));
        let copy = root.join("copy");
        let original = root.join("original");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&copy).unwrap();
        std::fs::create_dir(&original).unwrap();
        std::os::unix::fs::symlink(&original, copy.join("data")).unwrap();
        assert!(write_bytes(&copy, "data/new/Map001.json", b"{}").is_err());
        let created = original.join("new").exists();
        std::fs::remove_dir_all(root).unwrap();
        assert!(!created);
    }

    #[test]
    fn audit_refuses_oversized_game_json() {
        let path =
            std::env::temp_dir().join(format!("rpgt-large-data-{}.json", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        file.set_len((64 << 20) + 1).unwrap();
        drop(file);
        let error = load_data_file(&path).unwrap_err();
        std::fs::remove_file(path).unwrap();
        assert!(error.to_string().contains("data file exceeds"), "{error:#}");
    }

    #[test]
    fn set_by_path_writes_only_resolving_paths() {
        let mut root: Value =
            serde_json::json!({"events": [null, {"pages": [{"list": [{"parameters": ["a"]}]}]}]});
        let p = [
            Seg::Key("events".into()),
            Seg::Idx(1),
            Seg::Key("pages".into()),
            Seg::Idx(0),
            Seg::Key("list".into()),
            Seg::Idx(0),
            Seg::Key("parameters".into()),
            Seg::Idx(0),
        ];
        assert!(set_by_path(&mut root, &p, "hello"));
        assert_eq!(
            root["events"][1]["pages"][0]["list"][0]["parameters"][0],
            "hello"
        );
        // an index past the end is refused, never grown
        let bad = [Seg::Key("events".into()), Seg::Idx(99)];
        assert!(!set_by_path(&mut root, &bad, "x"));
        assert!(root["events"].as_array().unwrap().len() == 2);
    }

    /// Injected files are rewritten whole, so the serializer must reproduce the
    /// engine's exact style: 1-space indent, `", "` between items,
    /// raw non-ASCII, and —
    /// crucially — the key order of the file it read, not alphabetical order.
    #[test]
    fn serializer_matches_the_engine_style() {
        let value: Value =
            serde_json::from_str(r#"{"z":1,"name":"スキル","notes":[],"arr":[1,{"z":1,"a":2}],"b":{"c":[]},"f":1.0,"g":-1.25,"on":true}"#).unwrap();
        let want = "{\n \"z\": 1, \n \"name\": \"スキル\", \n \"notes\": [], \n \"arr\": [\n  1, \n  {\n   \"z\": 1, \n   \"a\": 2\n  }\n ], \n \"b\": {\n  \"c\": []\n }, \n \"f\": 1.0, \n \"g\": -1.25, \n \"on\": true\n}";
        assert_eq!(dump_json(&value, " "), want);
    }

    /// Strings keep the escapes JSON requires and nothing more; a raw newline
    /// inside a data file would corrupt it.
    #[test]
    fn strings_are_escaped_like_the_reference() {
        let value: Value =
            serde_json::from_str(&format!("{{\"text\": \"{}\"}}", "a\\nb\\tc\\\"d\\\\e")).unwrap();
        let out = dump_json(&value, " ");
        assert_eq!(out, "{\n \"text\": \"a\\nb\\tc\\\"d\\\\e\"\n}");
    }

    /// Control characters survive as \uXXXX, never as raw bytes.
    #[test]
    fn control_characters_are_escaped() {
        let mut m = serde_json::Map::new();
        m.insert("c".into(), Value::String("a\u{7}b".into()));
        let out = dump_json(&Value::Object(m), " ");
        assert!(out.contains("\\u0007"), "{out}");
    }

    /// keep_layout: the model translates the text, it does not re-format the
    /// field the editor stored it in. Leading and trailing whitespace of the
    /// original are restored around the trimmed translation.
    #[test]
    fn layout_is_kept() {
        assert_eq!(
            keep_layout("  \n hello \n ", "Hello there"),
            "  \n Hello there \n "
        );
        assert_eq!(keep_layout("hello", "  Translated  "), "Translated");
        assert_eq!(keep_layout("hello\n", "Translated"), "Translated\n");
    }

    /// Numbers must round trip the way the engine wrote them: an integer stays
    /// an integer, a float keeps a decimal point, and a big game id is not
    /// printed in scientific notation.
    #[test]
    fn numbers_round_trip() {
        let v: Value =
            serde_json::from_str(r#"{"a":0.5,"b":-1.25,"c":1.0,"d":88533436,"e":100}"#).unwrap();
        let out = dump_json(&v, " ");
        assert!(out.contains("\"a\": 0.5"), "{out}");
        assert!(out.contains("\"b\": -1.25"), "{out}");
        assert!(out.contains("\"c\": 1.0"), "{out}");
        assert!(out.contains("\"d\": 88533436"), "{out}");
        assert!(out.contains("\"e\": 100"), "{out}");
        assert!(!out.contains("1e"), "{out}");
    }

    /// A data file is rewritten whole, so a float that does not survive the
    /// round trip is data corruption. serde_json's default parser is not
    /// correctly rounded and moved these by one ULP; the literals must come
    /// back byte for byte (MapInfos scroll positions hit exactly this).
    #[test]
    fn floats_survive_byte_for_byte() {
        for lit in [
            "1850.1818181818182",
            "1017.5999999999999",
            "3185.4545454545455",
            "0.1",
            "1752",
            "-0.5",
        ] {
            let text = format!("{{\"v\":{lit}}}");
            let v: Value = serde_json::from_str(&text).unwrap();
            let out = dump_json(&v, " ");
            assert!(out.contains(lit), "{lit} became {out}");
        }
    }

    /// Exponent notation is the one form Rust normalizes (`1e5` → `1e+5`),
    /// which is exactly what the engine's own JSON.stringify writes, so the
    /// value must match even though the spelling differs.
    #[test]
    fn exponent_notation_keeps_its_value() {
        for lit in ["1e5", "1.7976931348623157e308", "1.5e-7"] {
            let text = format!("{{\"v\":{lit}}}");
            let before: f64 = serde_json::from_str::<Value>(&text).unwrap()["v"]
                .as_f64()
                .unwrap();
            let out = dump_json(&serde_json::from_str::<Value>(&text).unwrap(), " ");
            let after: f64 = serde_json::from_str::<Value>(&out).unwrap()["v"]
                .as_f64()
                .unwrap();
            assert_eq!(before.to_bits(), after.to_bits(), "{lit} became {out}");
        }
    }
}
