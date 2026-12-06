//! RPG Maker VX Ace: Ruby Marshal data in `Data/` or in an RGSS3A archive.
//!
//! VX Ace is always translated in a game copy. A packed game's copy gets
//! the archive's files unpacked and the archive itself left out, so RGSS3
//! loads the loose files; the original is never written. Translated text is
//! written straight into the copy's `.rvdata2` files and message text is
//! wrapped to the stock windows as it is written (`fit`).

pub(crate) mod archive;
pub(crate) mod fit;
pub(crate) mod marshal;
mod scan;

use super::{AssetIndex, DataAdapter, EngineKind, FileEdits, ScanCfg};
use crate::cache::TranslationCache;
use crate::detect::Game;
use crate::extract::Seg;
use anyhow::{bail, Context, Result};
use marshal::Doc;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(super) struct VxAce;
pub(super) static ENGINE: VxAce = VxAce;

const DATA_DIR: &str = "Data";
const EXTENSION: &str = "rvdata2";
use archive::MAX_RECORD;

/// The game's archive: an `.rgss3a` file in its root.
pub(crate) fn archive_path(root: &Path) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("rgss3a"))
                && path.is_file()
        })
        .collect();
    found.sort();
    // RGSS3 opens the archive named after its executable, Game.rgss3a by default.
    found
        .iter()
        .position(|path| {
            path.file_stem()
                .is_some_and(|stem| stem.eq_ignore_ascii_case("game"))
        })
        .map(|index| found.swap_remove(index))
        .or_else(|| found.into_iter().next())
}

type ArchiveKey = (PathBuf, Option<std::time::SystemTime>, u64);

/// Archive indexes stay open for the scan and the inject that follows.
fn open_archive(root: &Path) -> Result<Option<Arc<archive::Archive>>> {
    static OPEN: Mutex<Option<(ArchiveKey, Arc<archive::Archive>)>> = Mutex::new(None);
    let Some(path) = archive_path(root) else {
        return Ok(None);
    };
    let meta = path.metadata()?;
    let key = (path.clone(), meta.modified().ok(), meta.len());
    let mut open = OPEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached, archive)) = open.as_ref() {
        if *cached == key {
            return Ok(Some(Arc::clone(archive)));
        }
    }
    let archive = Arc::new(archive::Archive::open(&path)?);
    *open = Some((key, Arc::clone(&archive)));
    Ok(Some(archive))
}

/// The loose `Data/` file named `name`, matched without case.
fn loose_path(root: &Path, name: &str) -> Option<PathBuf> {
    let exact = root.join(DATA_DIR).join(name);
    if exact.is_file() {
        return Some(exact);
    }
    std::fs::read_dir(root.join(DATA_DIR))
        .ok()?
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case(name)
        })
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
}

fn read_data_disk(root: &Path, name: &str) -> Result<Vec<u8>> {
    if let Some(path) = loose_path(root, name) {
        anyhow::ensure!(
            path.metadata()?.len() <= MAX_RECORD,
            "oversize VX Ace record {name}"
        );
        crate::engine::snapshot::record_disk_read(&path);
        return Ok(std::fs::read(path)?);
    }
    if let Some(archive) = open_archive(root)? {
        if let Some(bytes) = archive.data_file(name)? {
            crate::engine::snapshot::record_disk_read(&root.join(DATA_DIR).join(name));
            return Ok(bytes);
        }
    }
    Err(std::io::Error::from(std::io::ErrorKind::NotFound).into())
}

/// A data file of the game at `root`: loose first, then from its archive.
/// Missing everywhere is a `NotFound` I/O error.
pub(crate) fn read_data(root: &Path, name: &str) -> Result<Vec<u8>> {
    if let Some(snap) = crate::engine::snapshot::for_root(root) {
        return Ok((*snap.vxace_entry(name, || read_data_disk(root, name))?.bytes).clone());
    }
    read_data_disk(root, name)
}

/// Shared raw bytes and parsed Marshal document for a VX Ace data file.
fn load_bytes_and_doc(
    root: &Path,
    name: &str,
) -> Result<(std::sync::Arc<Vec<u8>>, std::sync::Arc<Doc>)> {
    if let Some(snap) = crate::engine::snapshot::for_root(root) {
        let entry = snap.vxace_entry(name, || read_data_disk(root, name))?;
        let doc = snap.vxace_doc(&entry)?;
        return Ok((std::sync::Arc::clone(&entry.bytes), doc));
    }
    let bytes = std::sync::Arc::new(read_data_disk(root, name)?);
    let doc = std::sync::Arc::new(Doc::parse(&bytes)?);
    Ok((bytes, doc))
}

/// Shared parsed Marshal document for a VX Ace data file, cached in the active
/// run snapshot when present.
pub(crate) fn load_doc_shared(root: &Path, name: &str) -> Result<std::sync::Arc<Doc>> {
    Ok(load_bytes_and_doc(root, name)?.1)
}

fn data_names_uncached(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(root.join(DATA_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    if let Ok(Some(archive)) = open_archive(root) {
        for name in archive.data_names() {
            if !names.iter().any(|known| known.eq_ignore_ascii_case(name)) {
                names.push(name.to_owned());
            }
        }
    }
    names.retain(|name| {
        Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(EXTENSION))
    });
    names.sort();
    names
}

/// Shared list of VX Ace data file names, cached in the active run snapshot.
pub(crate) fn data_names_shared(root: &Path) -> std::sync::Arc<Vec<String>> {
    if let Some(snap) = crate::engine::snapshot::for_root(root) {
        return snap.vxace_data_names(|| data_names_uncached(root));
    }
    std::sync::Arc::new(data_names_uncached(root))
}

/// The names of the game's data files, loose and archived.
pub(crate) fn data_names(root: &Path) -> Vec<String> {
    (*data_names_shared(root)).clone()
}

/// Shared JSON view of an `.rvdata2` path, cached in the active run snapshot.
pub(crate) fn json_at_shared(path: &Path) -> Result<std::sync::Arc<Value>> {
    let name = path
        .file_name()
        .context("data path without a file name")?
        .to_string_lossy();
    let root = path
        .parent()
        .and_then(Path::parent)
        .context("data path without a game folder")?;
    if let Some(snap) = crate::engine::snapshot::for_root(root) {
        let entry = snap.vxace_entry(&name, || read_data_disk(root, &name))?;
        return snap.vxace_json(&entry);
    }
    Ok(std::sync::Arc::new(
        Doc::parse(&read_data_disk(root, &name)?)?.to_json()?,
    ))
}

#[cfg(test)]
pub(crate) fn json_at(path: &Path) -> Result<Value> {
    Ok((*json_at_shared(path)?).clone())
}

/// Whether an error is a missing file, through any added context.
fn is_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
    })
}

pub(crate) fn is_data_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(EXTENSION))
}

/// A data file is a save when it sits in the game root as `SaveNN.rvdata2`.
fn is_save_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower
        .strip_prefix("save")
        .and_then(|rest| rest.strip_suffix(".rvdata2"))
        .is_some_and(|digits| !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
}

/// Script sources from `Scripts.rvdata2`: [id, name, zlib-compressed code].
pub(crate) fn scripts(root: &Path) -> Result<Vec<String>> {
    let doc = load_doc_shared(root, "Scripts.rvdata2")?;
    let mut out = Vec::new();
    for &entry in doc.items(doc.root()) {
        let Some(&code) = doc.items(entry).get(2) else {
            continue;
        };
        let marshal::Node::Str(bytes) = doc.node(code) else {
            continue;
        };
        if let Some(text) = inflate(bytes) {
            out.push(text);
        }
    }
    Ok(out)
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn inflate(bytes: &[u8]) -> Option<String> {
    use std::io::Read;
    let mut text = Vec::new();
    flate2::read::ZlibDecoder::new(bytes)
        .take(16 << 20)
        .read_to_end(&mut text)
        .ok()?;
    Some(String::from_utf8_lossy(&text).into_owned())
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn inflate(_bytes: &[u8]) -> Option<String> {
    None
}

/// The number of script sections, reported but never translated.
pub(crate) fn script_count(root: &Path) -> usize {
    read_data(root, "Scripts.rvdata2")
        .ok()
        .and_then(|bytes| Doc::parse(&bytes).ok())
        .map_or(0, |doc| doc.items(doc.root()).len())
}

/// Extracted text per category, and the script sections left untranslated.
pub(crate) fn report(game: &Game) -> (Vec<(&'static str, usize)>, usize) {
    let categories = scan::categories(game)
        .into_iter()
        .map(|(category, count)| (category.label(), count))
        .collect();
    (categories, script_count(&game.path))
}

/// Font metrics per game, measured once per process.
fn metrics(root: &Path) -> Arc<fit::Metrics> {
    static BY_GAME: Mutex<Vec<(PathBuf, Arc<fit::Metrics>)>> = Mutex::new(Vec::new());
    let mut known = BY_GAME.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, metrics)) = known.iter().find(|(path, _)| path == root) {
        return Arc::clone(metrics);
    }
    let sources = scripts(root).unwrap_or_default();
    let settings = fit::font_settings(sources.iter().map(String::as_str));
    let metrics = Arc::new(fit::Metrics::for_game(root, &settings));
    known.push((root.to_owned(), Arc::clone(&metrics)));
    metrics
}

/// Detection: the archive, `.rvdata2` data, or `Game.ini` naming RGSS3.
pub(crate) fn is_game_folder(root: &Path) -> bool {
    if has_game_data(root) {
        return true;
    }
    ini_value(root, "Library").is_some_and(|library| {
        let file = library.rsplit(['\\', '/']).next().unwrap_or_default();
        file.to_ascii_uppercase().starts_with("RGSS3")
    })
}

fn has_game_data(root: &Path) -> bool {
    archive_path(root).is_some() || loose_path(root, "System.rvdata2").is_some()
}

/// VX Ace's RGSS3 runtime is a Windows DLL, including under Proton.
pub(crate) fn launcher_evidence(
    root: &Path,
    bin_dir: &Path,
    binary: &crate::platform::exe::Binary,
) -> u8 {
    if binary.format != crate::platform::exe::Format::Windows || !has_game_data(root) {
        return 0;
    }
    if binary
        .libraries
        .iter()
        .any(|name| name.to_ascii_lowercase().starts_with("rgss3"))
    {
        return 3;
    }
    for dir in [bin_dir, root] {
        let Some(library) = ini_value(dir, "Library") else {
            continue;
        };
        let library = library.replace('\\', "/");
        let relative = Path::new(&library);
        if relative
            .components()
            .all(|component| matches!(component, std::path::Component::Normal(_)))
            && relative.file_name().is_some_and(|name| {
                name.to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with("rgss3")
            })
            && dir.join(relative).is_file()
        {
            return 2;
        }
    }
    0
}

/// Stronger evidence for selecting a game automatically from sibling folders.
pub(crate) fn is_launchable_game_folder(root: &Path) -> bool {
    has_game_data(root) && crate::platform::find_exe(root).is_some()
}

/// A `[Game]` value from `Game.ini`. Keys are ASCII, so the file is read
/// as bytes: a Shift-JIS file still yields its ASCII values (`Library=`),
/// and a value that is not UTF-8 (a Shift-JIS title) is None.
fn ini_value(root: &Path, key: &str) -> Option<String> {
    let path = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .eq_ignore_ascii_case("game.ini")
        })?
        .path();
    let mut bytes = Vec::new();
    use std::io::Read;
    std::fs::File::open(path)
        .ok()?
        .take(64 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
    let mut section = false;
    for line in bytes.split(|&b| b == b'\n') {
        let line = line.trim_ascii();
        if line.starts_with(b"[") {
            section = line.eq_ignore_ascii_case(b"[game]");
        } else if let Some(split) = line.iter().position(|&b| b == b'=') {
            let (name, value) = (&line[..split], &line[split + 1..]);
            if section && name.trim_ascii().eq_ignore_ascii_case(key.as_bytes()) {
                return String::from_utf8(value.trim_ascii().to_vec()).ok();
            }
        }
    }
    None
}

/// The game's title: `Game.ini`, else the System title, else the folder.
pub(crate) fn title(root: &Path) -> String {
    ini_value(root, "Title")
        .filter(|title| !title.is_empty())
        .or_else(|| {
            let doc = Doc::parse(&read_data(root, "System.rvdata2").ok()?).ok()?;
            let id = doc.field(doc.root(), "game_title")?;
            doc.str(id)
                .map(str::to_owned)
                .filter(|t| !t.trim().is_empty())
        })
        .unwrap_or_else(|| {
            root.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

pub(crate) fn game(root: PathBuf) -> Game {
    Game {
        exe: crate::platform::find_exe(&root),
        title: title(&root),
        engine: EngineKind::VxAce,
        js_base: String::new(),
        data_base: DATA_DIR.into(),
        path: root,
    }
}

struct NoAssets;

impl AssetIndex for NoAssets {
    fn is_asset(&self, _value: &str) -> bool {
        false
    }
}

/// Where a location's text is drawn, for wrapping.
fn slot(doc: &Doc, file: &str, path: &[Seg]) -> Option<fit::Slot> {
    if let [list @ .., Seg::Key(key), Seg::Idx(index), Seg::Key(parameters), Seg::Idx(0)] = path {
        if key != "list" || parameters != "parameters" {
            return None;
        }
        let mut list_path = list.to_vec();
        list_path.push(Seg::Key("list".into()));
        let commands = doc.items(doc.at(&list_path)?);
        let code = |i: usize| {
            commands
                .get(i)
                .and_then(|&command| doc.field(command, "code"))
                .and_then(|code| doc.int(code))
        };
        return match code(*index)? {
            401 => {
                let mut start = *index;
                while start > 0 && code(start - 1) == Some(401) {
                    start -= 1;
                }
                let face = (start > 0 && code(start - 1) == Some(101))
                    .then(|| {
                        let parameters = doc.field(commands[start - 1], "parameters")?;
                        let face = *doc.items(parameters).first()?;
                        Some(doc.str(face).is_some_and(|name| !name.is_empty()))
                    })
                    .flatten()
                    .unwrap_or(false);
                Some(fit::Slot::Message { face })
            }
            405 => Some(fit::Slot::Scroll),
            _ => None,
        };
    }
    if let [.., Seg::Key(key), Seg::Idx(_), Seg::Key(parameters), Seg::Idx(0), Seg::Idx(_)] = path {
        return (key == "list" && parameters == "parameters").then_some(fit::Slot::Choice);
    }
    match path {
        [Seg::Idx(_), Seg::Key(field)] if field == "description" && file != "System.rvdata2" => {
            Some(fit::Slot::Help)
        }
        _ => None,
    }
}

#[derive(Default)]
struct FitCounts {
    wrapped: usize,
    overflow: usize,
}

fn apply_file(
    game: &Game,
    copy: &Path,
    file: &str,
    edits: FileEdits<'_>,
    cache: &TranslationCache,
    log: &mut dyn FnMut(&str),
) -> Result<(usize, usize, usize)> {
    let (original, cached_doc) = match load_bytes_and_doc(&game.path, file) {
        Ok(pair) => pair,
        Err(error) if is_not_found(&error) => return Ok((0, 0, 0)),
        Err(error) => return Err(error.context(format!("reading {file}"))),
    };
    let mut doc = (*cached_doc).clone();
    let metrics = metrics(&game.path);
    let mut applied = 0;
    let mut refused = 0;
    let mut counts = FitCounts::default();
    for (path, source) in edits.locations {
        let Some(answer) = cache.get_at(file, path, None, source) else {
            continue;
        };
        if answer == source {
            continue;
        }
        if !edits.escape_scopes.for_source(source).safe(source, answer) {
            refused += 1;
            continue;
        }
        let mut answer = super::mvmz::data::keep_layout(source, answer);
        let fitted = slot(&doc, file, path).map(|slot| fit::fit(&metrics, slot, &answer));
        if let Some(fitted) = &fitted {
            answer.clone_from(&fitted.text);
        }
        if answer == *source {
            continue;
        }
        if doc.replace_str(path, source, &answer) {
            applied += 1;
            if let Some(fitted) = fitted {
                counts.wrapped += usize::from(fitted.breaks > 0);
                counts.overflow += usize::from(fitted.overflow);
            }
        } else {
            refused += 1;
        }
    }
    let bytes = if applied == 0 {
        (*original).clone()
    } else {
        doc.to_bytes().with_context(|| format!("writing {file}"))?
    };
    let relative = Path::new(DATA_DIR).join(file);
    let destination = copy.join(&relative);
    if std::fs::read(&destination).ok().as_deref() != Some(bytes.as_slice()) {
        crate::platform::verify_write(copy, &relative)?;
        let parent = destination.parent().context("data file without a folder")?;
        std::fs::create_dir_all(parent)?;
        crate::config::atomic_write(&destination, &bytes)?;
    }
    if counts.wrapped + counts.overflow > 0 {
        log(&format!(
            "  {file}: text fit wrapped {} line(s); {} still overflow",
            counts.wrapped, counts.overflow
        ));
    }
    Ok((applied, refused, 0))
}

/// Unpack a packed game in its new copy: every archived file is written
/// loose (a loose file already there wins) and the copy's archive is
/// removed, so RGSS3 loads the loose files. Only the copy is written.
pub(crate) fn unpack_copy(copy: &Path, log: &mut dyn FnMut(&str)) -> Result<()> {
    let Some(packed) = archive_path(copy) else {
        return Ok(());
    };
    let archive = archive::Archive::open(&packed)?;
    let written = archive.extract_all(copy, &mut |relative| {
        crate::platform::verify_write(copy, relative)
    })?;
    let relative = packed.strip_prefix(copy)?.to_owned();
    // Removing the copy's own entry never touches the original, even when it
    // is a hard link to it, so the archive is not unlinked into a copy first.
    anyhow::ensure!(
        packed.symlink_metadata()?.file_type().is_file(),
        "the copy's archive is not a regular file: {}",
        packed.display()
    );
    std::fs::remove_file(&packed)?;
    crate::workdir::forget_linked(copy, &relative)?;
    log(&format!(
        "  unpacked {written} file(s) from {} into the working copy",
        relative.display()
    ));
    Ok(())
}

impl DataAdapter for VxAce {
    fn detect(&self, path: &str) -> Result<Game> {
        super::mvmz::ENGINE.detect(path)
    }

    fn text_codes(&self) -> &dyn super::TextCodes {
        &super::mvmz::text_codes::TEXT_CODES
    }

    fn is_translatable(&self, text: &str) -> bool {
        super::mvmz::ENGINE.is_translatable(text)
    }

    fn can_scan(&self, game: &Game) -> bool {
        game.engine == EngineKind::VxAce
    }

    fn check_scan(&self, game: &Game) -> Result<()> {
        if !self.can_scan(game) {
            bail!("Unsupported engine: {}", game.engine);
        }
        match read_data(&game.path, "System.rvdata2") {
            Ok(_) => Ok(()),
            Err(error) if is_not_found(&error) => {
                bail!("this VX Ace game has no data (no Data/System.rvdata2 or archive)")
            }
            Err(error) => Err(error.context("reading this VX Ace game's data")),
        }
    }

    fn assets(&self, _game: &Game) -> Box<dyn AssetIndex> {
        Box::new(NoAssets)
    }

    fn scan_cfg(&self, _game: &Game, _cfg: &crate::config::Settings) -> Result<Box<dyn ScanCfg>> {
        Ok(Box::new(scan::Scan))
    }

    fn data_files(&self, game: &Game) -> Vec<String> {
        data_names(&game.path)
            .into_iter()
            .filter(|name| scan::wanted(name))
            .collect()
    }

    fn glossary(&self, game: &Game) -> Vec<String> {
        scan::glossary(game)
    }

    fn apply_file(
        &self,
        game: &Game,
        copy: &Path,
        file: &str,
        edits: FileEdits<'_>,
        cache: &TranslationCache,
        log: &mut dyn FnMut(&str),
    ) -> Result<(usize, usize, usize)> {
        apply_file(game, copy, file, edits, cache, log)
    }

    fn save_roots(&self) -> &[&str] {
        &[""]
    }

    fn injected_data_types(&self) -> &[&str] {
        &[EXTENSION]
    }

    fn is_save_path(&self, rel: &Path) -> bool {
        let mut parts = rel.components();
        match (parts.next(), parts.next()) {
            (Some(std::path::Component::Normal(name)), None) => {
                is_save_name(&name.to_string_lossy())
            }
            _ => false,
        }
    }

    fn save_paths_are_files(&self) -> bool {
        true
    }

    fn policy_file(&self) -> &str {
        crate::sinks::POLICY_FILE
    }

    fn inject_wrap_note(&self, game: &Game) -> Option<String> {
        Some(format!(
            "text fit: wrapped as written, measured with {}",
            metrics(&game.path).source
        ))
    }

    fn prepare_copy(&self, copy: &Path, log: &mut dyn FnMut(&str)) -> Result<()> {
        unpack_copy(copy, log)
    }
}

#[cfg(test)]
mod tests;
