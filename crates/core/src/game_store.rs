//! Locations and persistence for state owned by a game and language pair.
use crate::{config, detect::Game};
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

pub use crate::detect::{copy_path, SOURCE_MARKER};
pub const BACKUP_DIR: &str = ".rpgmrt-backup";
pub(crate) const MANIFEST: &str = ".rpgmrt-copy.json";
pub(crate) const WRITTEN: &str = ".rpgmrt-written.json";
pub const LIVE_TABLE: &str = "rpgmrt-live.jsonl";
pub const FEED_FILE: &str = "rpgmrt-observe.jsonl";
pub const DIAG_FILE: &str = "rpgmrt-observe-diag.txt";
pub(crate) const CAPTURE_FILE: &str = ".rpgmrt-observe-active";
pub(crate) const LOG_FILE: &str = "rpgmrt-loadtime.jsonl";
pub const EVENTS_FILE: &str = "rpgmrt-events.jsonl";
pub(crate) const REPORTED: &str = "rpgmrt-loadtime.reported";
pub const GAME_ERRORS: &str = "rpgmrt-game-errors.jsonl";
pub(crate) const DIAGNOSTIC_FILE: &str = "rpgmrt-diagnostic-text.json";
pub(crate) const PROFILE: &str = ".rpgmrt/nw-profile";
/// The plain font configuration of an old native Linux NW.js build.
#[cfg(target_os = "linux")]
pub(crate) const FONTCONFIG: &str = ".rpgmrt/fontconfig";
pub const POLICY_FILE: &str = "rpgmrt-text-policy.json";
pub(crate) const LAUNCH_LOG: &str = "translator_launch.log";
const STRINGS_FILE: &str = "strings.jsonl";
const LATEST_SNAPSHOT: &str = "latest.json";

pub(crate) const QUEUE_FILE: &str = "queue.json";
pub(crate) const SEEN_FILE: &str = "seen.json";
pub(crate) const TRANSLATION_VERSION: u64 = 1;
const SOURCE_MARKER_VERSION: u32 = 1;

/// Where a line was drawn.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    /// The kind of window: `message`, `menu item`, `battle log`, `log`,
    /// `help text`, `name box` or `label`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The scene's class name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<String>,
    /// The name a message's name box shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

/// One queued line and how it maps to the game.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SeenEntry {
    /// The text as seen, or the extracted line queued for its area.
    pub text: String,
    /// The extracted line the drawn text resolved to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Drawn text that matches no extracted line.
    #[serde(default)]
    pub runtime_only: bool,
    /// The player saw it, rather than it being queued with its area.
    #[serde(default)]
    pub seen: bool,
    /// Times the model was asked and the answer failed the checks.
    #[serde(default)]
    pub tries: u32,
    /// Where the player saw it: the window kind, the scene, the speaker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shown: Option<Shown>,
}

/// How far the last stretch of work got before it stopped, so a paused card
/// comes back as it was.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stretch {
    pub done: usize,
    pub total: usize,
}

/// What a store holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SeenRecord {
    pub entries: Vec<SeenEntry>,
    pub stretch: Option<Stretch>,
}

fn create_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

pub(crate) fn pair_file(game: &Path, source: &str, target: &str, name: &str) -> Result<PathBuf> {
    Ok(coverage_dir(game, source, target)?.join(name))
}

/// Where one game and pair keeps its translation file: beside the launch
/// executable, or in the working copy's root when the game folder could not
/// be written.
#[derive(Clone, Debug)]
pub struct GameStore {
    pub game: PathBuf,
    pub dir: PathBuf,
    pub copy: PathBuf,
    pub name: String,
}

static DIRS: LazyLock<Mutex<HashMap<PathBuf, PathBuf>>> = LazyLock::new(Mutex::default);

impl GameStore {
    pub(crate) fn remember_translation_dir(game: &Game) {
        let dir = translation_dir(game);
        DIRS.lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(game.path.clone(), dir);
    }

    pub(crate) fn new(game: &Game, source: &str, target: &str) -> Self {
        let dir = translation_dir(game);
        Self::remember_translation_dir(game);
        Self {
            game: game.path.clone(),
            dir,
            copy: crate::workdir::copy_path_for(&game.path, target),
            name: file_name(source, target),
        }
    }

    /// The Library supplies the executable directory on its worker. A
    /// display lookup must remain cheap even before that entry is available.
    pub fn for_display(game: &Path, source: &str, target: &str) -> Self {
        let dir = DIRS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(game)
            .cloned()
            .unwrap_or_else(|| game.to_path_buf());
        Self {
            game: game.to_path_buf(),
            dir,
            copy: crate::workdir::copy_path_for(game, target),
            name: file_name(source, target),
        }
    }

    /// From the game folder alone: the launch executable's folder is read
    /// once per game and remembered.
    pub fn for_path(game: &Path, source: &str, target: &str) -> Self {
        let known = DIRS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(game)
            .cloned();
        if let Some(dir) = known {
            return Self {
                game: game.to_path_buf(),
                dir,
                copy: crate::workdir::copy_path_for(game, target),
                name: file_name(source, target),
            };
        }
        match game.to_str().map(Game::detect) {
            Some(Ok(detected)) => Self::new(&detected, source, target),
            _ => Self {
                game: game.to_path_buf(),
                dir: game.to_path_buf(),
                copy: crate::workdir::copy_path_for(game, target),
                name: file_name(source, target),
            },
        }
    }

    /// The file as it is now, beside the executable first.
    pub fn existing(&self) -> Option<PathBuf> {
        [self.dir.join(&self.name), self.copy.join(&self.name)]
            .into_iter()
            .find(|path| path.is_file())
    }
}

/// Back up and remove this game's translation file(s) for `(source, target)`
/// (beside the executable and/or inside the working copy), returning every
/// source hash found in those files so the pair cache can clear them too.
pub(crate) fn clear_translation_files(
    game: &Path,
    source: &str,
    target: &str,
) -> Result<std::collections::HashSet<String>> {
    let _lock = lock_translation(game)?;
    let files = GameStore::for_path(game, source, target);
    let candidates = [files.dir.join(&files.name), files.copy.join(&files.name)];
    let mut distinct: Vec<PathBuf> = Vec::new();
    'paths: for candidate in candidates {
        if !candidate.is_file() {
            continue;
        }
        for prev in &distinct {
            if crate::platform::same_file(prev, &candidate)? {
                continue 'paths;
            }
        }
        distinct.push(candidate);
    }
    let mut hashes = std::collections::HashSet::new();
    for path in distinct {
        let bytes = fs::read(&path)
            .with_context(|| format!("could not read translation file {}", path.display()))?;
        if let Ok(value) = serde_json::from_slice::<Value>(&bytes) {
            for field in ["translations", "entries"] {
                if let Some(map) = value.get(field).and_then(Value::as_object) {
                    hashes.extend(map.keys().cloned());
                }
            }
            if let Some(overrides) = value.get("overrides").and_then(Value::as_object) {
                for entry in overrides.values() {
                    if let Some(src) = entry.get("source").and_then(Value::as_str) {
                        hashes.insert(src.to_owned());
                    }
                }
            }
        }
        let backup = path.with_added_extension("bak");
        config::atomic_write(&backup, &bytes).with_context(|| {
            format!(
                "could not back up translation file {} to {}",
                path.display(),
                backup.display()
            )
        })?;
        fs::remove_file(&path)
            .with_context(|| format!("could not remove translation file {}", path.display()))?;
    }
    Ok(hashes)
}

/// Serialises every rewrite of one game's translation file, across threads
/// and processes. The lock lives in RPGT's state folder: the game folder
/// holds nothing but the file and its backup.
pub(crate) fn lock_translation(game: &Path) -> Result<std::fs::File> {
    let dir = crate::config::state_dir().join("locks");
    std::fs::create_dir_all(&dir)?;
    crate::config::lock_file(&dir.join(format!(
        "translation-{}.lock",
        crate::cache::game_key(game)?
    )))
}

// Shared with the MV/MZ runtime. Well above the live section's 32 MiB cap.
const PORTABLE_LIMIT_MIB: u64 = 256;
const PORTABLE_LIMIT: u64 = PORTABLE_LIMIT_MIB * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct PortableSize {
    kind: &'static str,
    path: PathBuf,
}

impl std::fmt::Display for PortableSize {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "The {} is larger than the {} MiB limit: {}",
            self.kind,
            PORTABLE_LIMIT_MIB,
            self.path.display()
        )
    }
}

impl std::error::Error for PortableSize {}

pub(crate) fn check_portable_size(path: &Path, size: u64, kind: &'static str) -> Result<()> {
    anyhow::ensure!(
        size <= PORTABLE_LIMIT,
        PortableSize {
            kind,
            path: path.into()
        }
    );
    Ok(())
}

pub(crate) fn read_portable(path: &Path, kind: &'static str) -> Result<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    check_portable_size(path, file.metadata()?.len(), kind)?;
    // The file can grow after the metadata check.
    let mut bytes = Vec::new();
    file.take(PORTABLE_LIMIT + 1).read_to_end(&mut bytes)?;
    check_portable_size(path, bytes.len() as u64, kind)?;
    Ok(Some(bytes))
}

/// Read a translation file, refusing any version but 1.
pub(crate) fn read_translation(path: &Path) -> Result<Value> {
    let bytes = translation_bytes(path)?;
    parse_translation(path, &bytes)
}

pub(crate) fn translation_bytes(path: &Path) -> Result<Vec<u8>> {
    read_portable(path, "translation file")?
        .with_context(|| format!("Translation file {} does not exist", path.display()))
}

pub(crate) fn parse_translation(path: &Path, bytes: &[u8]) -> Result<Value> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let json: Value = serde_json::from_slice(bytes)
        .with_context(|| format!("{} is not a translation file", path.display()))?;
    anyhow::ensure!(
        json["v"] == TRANSLATION_VERSION && json["files"].is_object(),
        "{} is not a version {} translation file",
        path.display(),
        TRANSLATION_VERSION
    );
    Ok(json)
}

pub(crate) fn file_name(source: &str, target: &str) -> String {
    let slug = |language: &str| -> String {
        crate::lang::canonical_lang_key(language)
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() {
                    ch.to_ascii_lowercase()
                } else {
                    '_'
                }
            })
            .collect()
    };
    format!("rpgmrt-translation.{}-{}.json", slug(source), slug(target))
}

/// The folder holding the game's launch executable, in the original game.
pub(crate) fn translation_dir(game: &Game) -> PathBuf {
    game.exe
        .as_deref()
        .and_then(|exe| game.path.join(exe).parent().map(Path::to_path_buf))
        .unwrap_or_else(|| game.path.clone())
}

/// Write `bytes` as `name` in `dir`, atomically, keeping the previous
/// version as `<name>.bak`. Unchanged content is left alone.
pub(crate) fn write_with_backup(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    let path = dir.join(name);
    check_portable_size(&path, bytes.len() as u64, "translation file")?;
    if let Some(previous) = read_portable(&path, "translation file")? {
        if previous == bytes {
            record_written(&path, bytes);
            return Ok(path);
        }
        let backup = dir.join(format!("{name}.bak"));
        if let Ok(file) = fs::metadata(&backup) {
            check_portable_size(&backup, file.len(), "translation file backup")?;
        }
        crate::config::atomic_write(&backup, &previous)?;
    }
    crate::config::atomic_write(&path, bytes)?;
    record_written(&path, bytes);
    Ok(path)
}

/// Where RPGT remembers what it last wrote to a translation file, so a file
/// it didn't write (copied in from another player) can be taken in.
fn written_record(path: &Path) -> PathBuf {
    let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    crate::config::state_dir()
        .join("translation-files")
        .join(format!(
            "{}.sha256",
            crate::rpgmaker::text_key(&path.to_string_lossy())
        ))
}

fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

fn record_written(path: &Path, bytes: &[u8]) {
    let record = written_record(path);
    let saved = (|| -> Result<()> {
        create_parent(&record)?;
        config::atomic_write(&record, digest(bytes).as_bytes())
    })();
    if let Err(error) = saved {
        eprintln!(
            "could not record the translation file {}: {error}",
            path.display()
        );
    }
}

/// Whether RPGT wrote the translation file at `path` as it is now.
pub(crate) fn translation_is_current(path: &Path) -> bool {
    let Ok(bytes) = translation_bytes(path) else {
        return false;
    };
    std::fs::read_to_string(written_record(path)).is_ok_and(|saved| saved.trim() == digest(&bytes))
}

#[derive(Serialize, Deserialize)]
struct SourceMarker {
    version: u32,
    original: PathBuf,
    target: String,
}

#[derive(Debug)]
pub(crate) struct CopySource {
    pub original: PathBuf,
    pub target: Option<String>,
}

pub(crate) fn read_source(copy: &Path) -> Result<Option<CopySource>> {
    if !copy.is_dir() {
        return Ok(None);
    }
    let marker = copy_path(copy, SOURCE_MARKER);
    let Some(bytes) = config::read_regular(&marker)? else {
        return Ok(None);
    };
    let raw = std::str::from_utf8(&bytes)
        .with_context(|| format!("could not read {}", marker.display()))?;
    let raw = raw.trim();
    if raw.starts_with('{') {
        let record: SourceMarker = config::parse_versioned(
            raw.as_bytes(),
            "working-copy marker",
            SOURCE_MARKER_VERSION.into(),
        )?;
        if !record.original.is_absolute()
            || record.target.is_empty()
            || !record
                .target
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(anyhow!(
                "invalid original or target in {}",
                marker.display()
            ));
        }
        return Ok(Some(CopySource {
            original: record.original,
            target: Some(record.target),
        }));
    }
    let original = PathBuf::from(raw);
    if raw.lines().count() != 1 {
        return Err(anyhow!(
            "invalid legacy working-copy marker at {}",
            marker.display()
        ));
    }
    Ok(Some(CopySource {
        original,
        target: None,
    }))
}

/// The copy's provenance, in either marker format.
pub fn source_of(copy: &Path) -> Option<String> {
    read_source(copy)
        .ok()
        .flatten()
        .map(|s| s.original.to_string_lossy().into_owned())
}

pub(crate) fn record_source(copy: &Path, original: &Path, target: &str) -> Result<()> {
    let marker = copy_path(copy, SOURCE_MARKER);
    let record = SourceMarker {
        version: SOURCE_MARKER_VERSION,
        original: original.into(),
        target: target.into(),
    };
    config::atomic_write(&marker, &serde_json::to_vec(&record)?).with_context(|| {
        format!(
            "could not record the copy's origin and target in {}",
            marker.display()
        )
    })
}

fn coverage_game_dir(game: &Path) -> Result<PathBuf> {
    Ok(config::app_dir()
        .join("observe")
        .join("coverage")
        .join(crate::cache::game_key(game)?))
}

pub(crate) fn coverage_dir(game: &Path, src: &str, tgt: &str) -> Result<PathBuf> {
    Ok(coverage_game_dir(game)?.join(crate::lang::cache_file_name(src, tgt)))
}

#[derive(serde::Deserialize, serde::Serialize)]
struct QueueFile {
    /// A queue without `v` is version 1.
    #[serde(default = "queue_v1")]
    v: u64,
    pending: BTreeSet<String>,
}

fn queue_v1() -> u64 {
    1
}

pub(crate) fn read_queue(path: &Path) -> Result<BTreeSet<String>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error.into()),
    };
    let file: QueueFile =
        crate::config::parse_json_record_as(&bytes, "coverage queue", 1, |queue: &QueueFile| {
            queue.v
        })?;
    Ok(file.pending)
}

pub(crate) fn update_queue(path: &Path, update: impl FnOnce(&mut BTreeSet<String>)) -> Result<()> {
    create_parent(path)?;
    let _lock = crate::config::lock_file(&path.with_extension("json.lock"))?;
    let before = read_queue(path)?;
    let mut pending = before.clone();
    update(&mut pending);
    if pending != before {
        crate::config::atomic_write(path, &serde_json::to_vec(&QueueFile { v: 1, pending })?)?;
    }
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SeenFile {
    #[serde(default = "queue_v1")]
    v: u64,
    lines: Vec<FileLine>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stretch: Option<Stretch>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FileLine {
    #[serde(flatten)]
    entry: SeenEntry,
    /// Written for readers of the file; the fields above decide it.
    #[serde(default)]
    mapping: String,
}

pub(crate) fn read_seen(path: &Path) -> Result<SeenRecord> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(SeenRecord::default())
        }
        Err(error) => return Err(error.into()),
    };
    let file: SeenFile =
        crate::config::parse_json_record_as(&bytes, "Auto fix seen list", 1, |seen: &SeenFile| {
            seen.v
        })?;
    Ok(SeenRecord {
        entries: file.lines.into_iter().map(|line| line.entry).collect(),
        stretch: file.stretch,
    })
}

pub(crate) fn write_seen(path: &Path, record: &SeenRecord) -> Result<()> {
    write_seen_file(path, record, false)
}

/// Like [`write_seen`], but keeps an empty `seen.json` (`{"v":1,"lines":[]}`)
/// on disk so load-time crash recovery can tell that the session emptied the
/// seen list after the translation file was last written.
pub(crate) fn write_seen_keep_empty(path: &Path, record: &SeenRecord) -> Result<()> {
    write_seen_file(path, record, true)
}

fn write_seen_file(path: &Path, record: &SeenRecord, keep_empty: bool) -> Result<()> {
    let entries = &record.entries;
    if entries.is_empty() && !keep_empty {
        return match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = SeenFile {
        v: 1,
        lines: entries
            .iter()
            .map(|entry| FileLine {
                mapping: entry.mapping().into(),
                entry: entry.clone(),
            })
            .collect(),
        stretch: record.stretch.filter(|_| !entries.is_empty()),
    };
    crate::config::atomic_write(path, &serde_json::to_vec(&file)?)
}
pub fn feed_dir_for(title: &str) -> PathBuf {
    let slug: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    let slug = slug.trim_matches('_').to_string();
    crate::config::app_dir()
        .join("observe")
        .join(if slug.is_empty() { "game".into() } else { slug })
}

pub(crate) const PRIVATE_DIR: &str = ".rpgmrt";
/// In a Unity copy: its files when it was made.
pub(crate) const UNITY_FILES: &str = "rpgmrt-unity-files.json";
pub(crate) const PLAY_LOCK: &str = ".rpgmrt-play.lock";
pub(crate) const PREPARE_LOCK: &str = ".rpgmrt-prepare.lock";
pub(crate) const REBUILD_PREFIX: &str = ".rpgmrt-rebuild-";
pub(crate) const DIAGNOSTICS_PREFIX: &str = ".rpgmrt-diagnostics-";
pub(crate) const REBUILD_JOURNAL: &str = "rebuild.json";

pub(crate) fn is_translation_name(name: &str) -> bool {
    name.starts_with("rpgmrt-translation.") && name.ends_with(".json")
}

pub(crate) fn is_translation_artifact(name: &str) -> bool {
    is_translation_name(name.strip_suffix(".bak").unwrap_or(name))
}

/// Files that change as RPGT writes them and are irrelevant to extraction.
pub(crate) fn written_by_rpgt(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let temp = name.rsplit_once(".tmp-").filter(|(_, id)| !id.is_empty());
    let temp_stem = temp.and_then(|(base, _)| {
        let (stem, extension) = base.rsplit_once('.')?;
        (!stem.is_empty() && matches!(extension, "json" | "jsonl")).then_some(stem)
    });
    is_translation_artifact(&name)
        || temp.is_some_and(|(base, _)| is_translation_name(base))
        || [
            SOURCE_MARKER,
            BACKUP_DIR,
            MANIFEST,
            WRITTEN,
            LIVE_TABLE,
            FEED_FILE,
            DIAG_FILE,
            CAPTURE_FILE,
            // Earlier development builds wrote this lock in the copy.
            ".rpgmrt-observe.lock",
            LOG_FILE,
            EVENTS_FILE,
            REPORTED,
            GAME_ERRORS,
            DIAGNOSTIC_FILE,
            LAUNCH_LOG,
            PRIVATE_DIR,
            PLAY_LOCK,
            PREPARE_LOCK,
            UNITY_FILES,
            "rpgmrt-play-state.json",
        ]
        .iter()
        .any(|file| {
            *file == name
                || temp_stem.is_some_and(|stem| Path::new(file).file_stem() == Some(stem.as_ref()))
        })
        || matches!(
            name.as_str(),
            "rpgmrt-fonts"
                | "rpgmrtloadtime.js"
                | "rpgmrtloadtimeearly.js"
                | "rpgmrtobserve.js"
                | "rpgmrtbootguard.js"
                | "rpgmrtexplorer.js"
                | "rpgmrtplayer.js"
                | "translatortextfit.js"
                | "rpgmrt-observe-boot.txt"
                | "rpgmrt-observe-error.txt"
                | ".proton"
        )
        || [
            REBUILD_PREFIX,
            DIAGNOSTICS_PREFIX,
            ".rpgmrt-create-",
            ".rpgmrt-stderr-",
            ".rpgmrt-place-",
            ".rpgmrt-unlink-",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

pub(crate) fn proton_logs(copy: &Path, run: &str) -> PathBuf {
    copy.join(PRIVATE_DIR).join("proton-logs").join(run)
}

pub(crate) fn stderr_path(copy: &Path, run: &str) -> PathBuf {
    copy.join(format!(".rpgmrt-stderr-{run}"))
}

pub(crate) fn diagnostics_dir(home: &Path) -> PathBuf {
    home.join("diagnostics")
}

pub(crate) fn play_issues(game: &Path) -> Result<PathBuf> {
    Ok(diagnostics_dir(&config::app_dir())
        .join("play")
        .join(crate::cache::game_key(game)?)
        .join("issues.jsonl"))
}

pub(crate) fn diagnostic_scratch(games: &Path, id: &str) -> PathBuf {
    games.join(format!("{DIAGNOSTICS_PREFIX}{id}"))
}

pub(crate) fn monitor_strings(dir: &Path) -> PathBuf {
    dir.join(STRINGS_FILE)
}

pub(crate) fn latest_snapshot(dir: &Path) -> PathBuf {
    dir.join(LATEST_SNAPSHOT)
}

pub(crate) fn daily_feed(dir: &Path, day: &str) -> PathBuf {
    dir.join(format!("feed-{day}.jsonl"))
}

pub(crate) fn append_jsonl(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut stream = fs::OpenOptions::new()
        .read(true)
        .create(true)
        .append(true)
        .open(path)?;
    // Serialize the boundary check and append. Preserve a torn record for
    // readers to handle as before, but keep it from swallowing the new row.
    stream.lock()?;
    if stream.metadata()?.len() > 0 {
        stream.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        stream.read_exact(&mut last)?;
        if last[0] != b'\n' {
            stream.write_all(b"\n")?;
        }
    }
    stream.write_all(bytes)?;
    Ok(())
}

/// Cursor for the plugin's rolling window of complete monitor snapshots.
#[derive(Default)]
pub(crate) struct MonitorRead {
    offset: u64,
    last_row: Vec<u8>,
}

impl MonitorRead {
    pub(crate) fn read(&mut self, path: &Path) -> io::Result<Vec<u8>> {
        let mut file = fs::File::open(path)?;
        let mut bytes = Vec::new();
        let anchor_size = self.last_row.len() as u64;
        if anchor_size != 0 {
            file.seek(SeekFrom::Start(self.offset - anchor_size))?;
            Read::by_ref(&mut file)
                .take(anchor_size)
                .read_to_end(&mut bytes)?;
        }
        let replaced = bytes != self.last_row;
        bytes.clear();
        let start = if replaced { 0 } else { self.offset };
        file.seek(SeekFrom::Start(start))?;
        file.read_to_end(&mut bytes)?;
        let Some(end) = bytes.iter().rposition(|&byte| byte == b'\n').map(|i| i + 1) else {
            if replaced {
                *self = Self::default();
            }
            return Ok(Vec::new());
        };
        bytes.truncate(end);
        let last_start = bytes[..end - 1]
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |i| i + 1);
        // The replacement keeps recent rows. Skip our overlap when the last
        // delivered row is still present, and resume at the next whole row.
        let skip = if replaced {
            let mut through = 0;
            let mut overlap = 0;
            for row in bytes.split_inclusive(|&byte| byte == b'\n') {
                through += row.len();
                if row == self.last_row {
                    overlap = through;
                }
            }
            overlap
        } else {
            0
        };
        self.last_row = bytes[last_start..].to_vec();
        self.offset = start + end as u64;
        if skip != 0 {
            bytes.drain(..skip);
        }
        Ok(bytes)
    }
}

// Keep the effective map of answers intact when compacting the live table.
// Pattern priority follows the first occurrence of its source pattern.
const LIVE_LIMIT: u64 = 32 * 1024 * 1024;

#[derive(Debug)]
struct LiveLimitReached;

impl std::fmt::Display for LiveLimitReached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the live table has reached its size limit")
    }
}

impl std::error::Error for LiveLimitReached {}

pub(crate) fn check_live_section(live: &Value) -> Result<()> {
    anyhow::ensure!(
        serde_json::to_vec(live)?.len() as u64 <= LIVE_LIMIT,
        LiveLimitReached
    );
    Ok(())
}

// Shared by Translate, Auto fix and Improve on the same playing copy.
static PAUSED_LIVE: LazyLock<Mutex<HashSet<PathBuf>>> = LazyLock::new(Mutex::default);

pub(crate) fn resume_live(copy: &Path) {
    let copy = copy.canonicalize().unwrap_or_else(|_| copy.to_path_buf());
    PAUSED_LIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&copy);
}

/// Capacity exhaustion is advisory. Other storage failures still reach the
/// caller, and no old answers are removed to make a new batch fit.
pub(crate) fn publish_live(
    copy: &Path,
    log: &mut dyn FnMut(&str),
    publish: impl FnOnce(&mut dyn FnMut(&str)) -> Result<()>,
) -> Result<bool> {
    let copy = copy.canonicalize().unwrap_or_else(|_| copy.to_path_buf());
    if PAUSED_LIVE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(&copy)
    {
        return Ok(false);
    }
    match publish(log) {
        Ok(()) => Ok(true),
        Err(error) if error.is::<LiveLimitReached>() => {
            if PAUSED_LIVE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(copy)
            {
                log("Live updates paused until the next launch or inject.");
            }
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn live_key(row: &Value) -> Option<(&'static str, String)> {
    if row["v"] != 1 || row.as_object()?.len() != 2 {
        return None;
    }
    ["exact", "rich", "pattern", "numeric"]
        .into_iter()
        .find_map(|kind| {
            row.get(kind)?
                .get(0)
                .map(|source| (kind, source.to_string()))
        })
}

fn compact_live(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut indices = HashMap::new();
    let mut rows = Vec::new();
    for line in bytes.split_inclusive(|&byte| byte == b'\n') {
        anyhow::ensure!(line.ends_with(b"\n"), "incomplete live table row");
        let row = serde_json::from_slice::<Value>(line)?;
        let key = live_key(&row).context("unsupported live table row")?;
        let index = *indices.entry(key).or_insert(rows.len());
        if index == rows.len() {
            rows.push(line);
        } else {
            rows[index] = line;
        }
    }
    Ok(rows.concat())
}

pub(crate) fn append_live(game: &Game, copy: &Path, rows: &[Value]) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    crate::workdir::guard_copy(copy, &game.path)?;
    crate::platform::verify_write(copy, Path::new(LIVE_TABLE))?;
    let _lock = lock_translation(&game.path)?;
    let path = copy_path(copy, LIVE_TABLE);
    let mut bytes = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut bytes, row)?;
        bytes.push(b'\n');
    }
    write_live(&path, &bytes, LIVE_LIMIT)
        .with_context(|| format!("could not append live translations to {}", path.display()))
}

fn write_live(path: &Path, bytes: &[u8], limit: u64) -> Result<()> {
    let length = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => meta.len(),
        Ok(_) => anyhow::bail!("the live table is not a regular file"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error.into()),
    };
    if length.saturating_add(bytes.len() as u64) <= limit {
        if length == 0 {
            return config::atomic_write(path, bytes);
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        if let Err(error) = file.write_all(bytes) {
            file.set_len(length)
                .context("could not recover the previous live table")?;
            return Err(error.into());
        }
        return Ok(());
    }
    let mut combined = config::read_regular(path)?.unwrap_or_default();
    combined.extend_from_slice(bytes);
    let compact = compact_live(&combined)?;
    anyhow::ensure!(compact.len() as u64 <= limit, LiveLimitReached);
    config::atomic_write(path, &compact)
}

/// Read only the rows published during a batch, or the current effective
/// table if it was compacted while the batch was running.
pub(crate) struct LiveCursor {
    path: PathBuf,
    offset: u64,
    anchor: Vec<u8>,
}

impl LiveCursor {
    pub(crate) fn at_end(copy: &Path) -> Self {
        let path = copy_path(copy, LIVE_TABLE);
        let (offset, anchor) = (|| -> io::Result<_> {
            let mut file = fs::File::open(&path)?;
            let end = file.metadata()?.len();
            let size = end.min(128);
            file.seek(SeekFrom::Start(end - size))?;
            let mut anchor = Vec::new();
            Read::by_ref(&mut file)
                .take(size)
                .read_to_end(&mut anchor)?;
            Ok((end, anchor))
        })()
        .unwrap_or_default();
        Self {
            path,
            offset,
            anchor,
        }
    }

    pub(crate) fn rows(self) -> HashSet<String> {
        let Ok(mut file) = fs::File::open(self.path) else {
            return HashSet::new();
        };
        let size = self.anchor.len() as u64;
        let mut bytes = Vec::new();
        let matches = file.seek(SeekFrom::Start(self.offset - size)).is_ok()
            && Read::by_ref(&mut file)
                .take(size)
                .read_to_end(&mut bytes)
                .is_ok()
            && bytes == self.anchor;
        bytes.clear();
        if !matches && file.rewind().is_err() || file.read_to_end(&mut bytes).is_err() {
            return HashSet::new();
        }
        bytes
            .split(|&byte| byte == b'\n')
            .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
            .map(|row| row.to_string())
            .collect()
    }
}

/// A hard link as it was when the copy was built.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct LinkedFile {
    pub size: u64,
    /// Nanoseconds since the Unix epoch.
    pub modified: u128,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub version: u32,
    pub layout: crate::workdir::Layout,
    #[serde(default)]
    pub load_time: bool,
    pub built: crate::platform::PlacedCounts,
    /// Hard-linked files by path relative to the copy, with forward slashes.
    #[serde(default)]
    pub linked: std::collections::BTreeMap<String, LinkedFile>,
}

pub(crate) const MANIFEST_VERSION: u32 = 2;

pub(crate) fn read_manifest(copy: &Path) -> Result<Option<Manifest>> {
    let path = copy_path(copy, MANIFEST);
    config::read_regular(&path)?
        .map(|bytes| {
            config::parse_versioned(&bytes, "working-copy manifest", MANIFEST_VERSION.into())
        })
        .transpose()
}

pub(crate) fn write_manifest(copy: &Path, manifest: &Manifest) -> Result<()> {
    config::atomic_write(&copy_path(copy, MANIFEST), &serde_json::to_vec(manifest)?)
        .with_context(|| format!("could not record how {} was built", copy.display()))
}

/// Where the files a session was seen writing are kept, per original game.
/// Outside the copy, so a rebuild or a deleted copy keeps them.
pub(crate) fn written_list(original: &Path) -> Option<PathBuf> {
    let key = crate::cache::game_key(original).ok()?;
    Some(
        crate::config::state_dir()
            .join("copy-written")
            .join(format!("{key}.json")),
    )
}

pub(crate) fn source_state_path(game: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    use sha2::{Digest, Sha256};
    let game = game.canonicalize()?;
    let key = Sha256::digest(game.as_os_str().as_encoded_bytes());
    Ok(config::state_dir().join(format!("source-{key:x}.json")))
}

/// The lines seen while playing a Unity game.
pub(crate) fn unity_lines(game: &Path) -> Result<PathBuf> {
    let key = crate::cache::game_key(game)?;
    Ok(config::state_dir()
        .join("unity-lines")
        .join(format!("{key}.json")))
}

/// Cached read-only extraction from a Unity build.
pub(crate) fn unity_shipped(game: &Path) -> Result<PathBuf> {
    let key = crate::cache::game_key(game)?;
    Ok(config::state_dir()
        .join("unity-shipped")
        .join(format!("{key}.json")))
}

pub(crate) fn editor_outcomes_path(game: &Path, source: &str, target: &str) -> Result<PathBuf> {
    Ok(config::state_dir().join(format!(
        "editor-outcomes-{}-{}",
        crate::cache::game_key(game)?,
        crate::lang::cache_file_name(source, target)
    )))
}

pub(crate) fn resource_path(game: &Game, source: &str, target: &str) -> Result<PathBuf> {
    let pair = crate::lang::cache_file_name(source, target);
    Ok(config::state_dir().join(format!(
        "pack-{}-{pair}",
        crate::cache::game_key(&game.path)?
    )))
}

pub fn scan_summary_dir() -> PathBuf {
    crate::config::app_dir().join("scan-summaries")
}

pub(crate) fn recent_path(root: &Path, key: &str) -> PathBuf {
    root.join("recent").join(format!("{key}.json"))
}

pub(crate) fn started_path(root: &Path, key: &str) -> PathBuf {
    root.join("started").join(format!("{key}.json"))
}

pub(crate) fn scan_summary_path(root: &Path, key: &str) -> PathBuf {
    root.join(format!("{key}.json"))
}

/// Write `bytes` where the file is, or beside the executable with the
/// working copy as the fallback. Returns the path and the game-page notice.
pub(crate) fn write_at(
    place: &GameStore,
    at: Option<&Path>,
    bytes: &[u8],
) -> Result<(PathBuf, Option<String>)> {
    let in_copy = |dir: &Path| dir == place.copy;
    let first = at
        .and_then(Path::parent)
        .map_or_else(|| place.dir.clone(), Path::to_path_buf);
    if in_copy(&first) {
        crate::workdir::guard_copy(&place.copy, &place.game)?;
        crate::platform::verify_write(&place.copy, Path::new(&place.name))?;
        return Ok((write_with_backup(&place.copy, &place.name, bytes)?, None));
    }
    match write_with_backup(&first, &place.name, bytes) {
        Ok(path) => Ok((path, None)),
        Err(error) if error.is::<PortableSize>() => Err(error),
        Err(error) => {
            crate::workdir::guard_copy(&place.copy, &place.game)?;
            crate::platform::verify_write(&place.copy, Path::new(&place.name))?;
            let path = write_with_backup(&place.copy, &place.name, bytes)?;
            Ok((
                path,
                Some(format!(
                    "The game folder can't be written ({}), so the translation file is kept in the working copy",
                    error.root_cause()
                )),
            ))
        }
    }
}

/// Change the translation file under the lock. `change` returns whether it
/// changed anything; only then is the file rewritten (atomically, with the
/// previous version kept as the backup). `fresh` starts a missing file.
pub(crate) fn update(
    place: &GameStore,
    fresh: impl FnOnce() -> Value,
    change: impl FnOnce(&mut Value) -> Result<bool>,
) -> Result<Option<PathBuf>> {
    let _lock = lock_translation(&place.game)?;
    let existing = place.existing();
    let mut json = match &existing {
        Some(path) => read_translation(path)?,
        None => fresh(),
    };
    if !change(&mut json)? {
        return Ok(existing);
    }
    let bytes = serde_json::to_vec(&json)?;
    Ok(Some(write_at(place, existing.as_deref(), &bytes)?.0))
}

pub(crate) fn cache_sidecar_dir(pair: &Path, kind: &str) -> PathBuf {
    pair.with_file_name(kind)
        .join(pair.file_stem().expect("pair has a filename"))
}

pub(crate) fn cache_sidecar(dir: &Path, game: &Path) -> Result<PathBuf> {
    Ok(dir.join(format!("{}.json", crate::cache::game_key(game)?)))
}

pub(crate) fn learned_policy_path(game: &Path) -> Result<PathBuf> {
    Ok(coverage_game_dir(game)?.join(POLICY_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::tests::TestDir;
    use serde_json::json;

    #[test]
    fn oversized_translation_fails_before_replacing_it_or_its_backup() {
        let dir = TestDir::new();
        let name = file_name("ja", "en");
        let path = dir.0.join(&name);
        let backup = dir.0.join(format!("{name}.bak"));
        fs::File::create(&path)
            .unwrap()
            .set_len(PORTABLE_LIMIT + 1)
            .unwrap();
        fs::write(&backup, b"previous snapshot").unwrap();
        let before = fs::metadata(&path).unwrap().len();
        let error = read_translation(&path).unwrap_err();
        assert!(error.is::<PortableSize>(), "{error}");
        let place = GameStore {
            game: dir.0.clone(),
            dir: dir.0.clone(),
            copy: dir.0.join("never-used"),
            name,
        };
        let error = write_at(&place, None, br#"{"v":1,"files":{}}"#).unwrap_err();
        assert!(error.is::<PortableSize>(), "{error}");
        assert_eq!(fs::metadata(&path).unwrap().len(), before);
        assert_eq!(fs::read(&backup).unwrap(), b"previous snapshot");
        assert!(!place.copy.exists());
    }

    #[test]
    fn atomic_snapshots_can_replace_a_file_held_open_for_reading() {
        let dir = TestDir::new();
        let path = copy_path(&dir.0, WRITTEN);
        let before = vec![b'a'; 32 * 1024];
        let after = vec![b'b'; 32 * 1024];
        config::atomic_write(&path, &before).unwrap();
        let mut open = fs::File::open(&path).unwrap();
        config::atomic_write(&path, &after).unwrap();
        let mut old_snapshot = Vec::new();
        open.read_to_end(&mut old_snapshot).unwrap();
        assert_eq!(old_snapshot, before);
        assert_eq!(fs::read(&path).unwrap(), after);
    }

    #[test]
    fn atomic_write_cleans_up_after_a_failed_rename() {
        let dir = TestDir::new();
        let blocked = dir.0.join("blocked.json");
        fs::create_dir(&blocked).unwrap();
        assert!(config::atomic_write(&blocked, b"replacement").is_err());
        assert!(blocked.is_dir());
        assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn jsonl_appends_a_new_record_after_a_torn_record() {
        let dir = TestDir::new();
        let path = dir.0.join("issues.jsonl");
        let before = b"{\"v\":1,\"text\":\"first\"}\n{\"v\":1,\"text\":\"torn";
        fs::write(&path, before).unwrap();
        let next = b"{\"v\":1,\"text\":\"next\"}\n";
        append_jsonl(&path, next).unwrap();
        append_jsonl(&path, next).unwrap();
        assert_eq!(
            fs::read(&path).unwrap(),
            [&before[..], b"\n", next, next].concat()
        );
    }

    #[test]
    fn owned_files_are_distinguished_from_game_and_user_inputs() {
        for name in [
            LIVE_TABLE,
            FEED_FILE,
            DIAG_FILE,
            CAPTURE_FILE,
            ".rpgmrt-observe.lock",
            LOG_FILE,
            EVENTS_FILE,
            REPORTED,
            GAME_ERRORS,
            SOURCE_MARKER,
            MANIFEST,
            WRITTEN,
            PRIVATE_DIR,
            "RPGMrtLoadTimeEarly.js",
            "rpgmrt-translation.fr-en.json",
            "rpgmrt-translation.fr-en.json.bak",
            "rpgmrt-translation.fr-en.json.json.tmp-10-4",
            "rpgmrt-live.json.tmp-10-4",
            "rpgmrt-live.jsonl.tmp-10-4",
            "rpgmrt-observe.jsonl.tmp-10-4",
            ".rpgmrt-source.json.tmp-10-4",
            ".rpgmrt-observe-active.json.tmp-10-4",
            "rpgmrt-play-state.json.tmp-10-4",
        ] {
            assert!(written_by_rpgt(name), "{name}");
        }
        for name in [
            POLICY_FILE,
            "RPGMrtFanPatch.js",
            "data.bak",
            "Map001.json",
            "System.json",
            ".json.tmp-10-4",
            ".jsonl.tmp-10-4",
            "rpgmrt-observe.jsonl.tmp-",
            "rpgt-fan-mod.jsonl.tmp-10-4",
        ] {
            assert!(!written_by_rpgt(name), "{name}");
        }
    }

    #[test]
    fn legacy_records_read_and_future_versions_are_refused() {
        let dir = TestDir::new();
        let queue = dir.0.join(QUEUE_FILE);
        fs::write(&queue, br#"{"pending":["first"]}"#).unwrap();
        assert_eq!(
            read_queue(&queue).unwrap(),
            BTreeSet::from(["first".into()])
        );
        fs::write(&queue, br#"{"v":999,"pending":[]}"#).unwrap();
        assert!(read_queue(&queue).is_err());

        let seen = dir.0.join(SEEN_FILE);
        fs::write(&seen, br#"{"lines":[{"text":"first"}]}"#).unwrap();
        assert_eq!(read_seen(&seen).unwrap().entries[0].text, "first");
        fs::write(&seen, br#"{"v":999,"lines":[]}"#).unwrap();
        assert!(read_seen(&seen).is_err());

        let manifest = copy_path(&dir.0, MANIFEST);
        let mut body = json!({"layout":"full", "built":crate::platform::PlacedCounts::default()});
        fs::write(&manifest, body.to_string()).unwrap();
        assert_eq!(read_manifest(&dir.0).unwrap().unwrap().version, 1);
        body["version"] = json!(999);
        fs::write(&manifest, body.to_string()).unwrap();
        assert!(read_manifest(&dir.0).is_err());
    }

    #[test]
    fn monitor_cursor_reads_each_complete_snapshot_through_rotation() {
        let dir = TestDir::new();
        let feed = copy_path(&dir.0, FEED_FILE);
        fs::write(&feed, b"one\ntwo\nth").unwrap();
        let mut cursor = MonitorRead::default();
        assert_eq!(cursor.read(&feed).unwrap(), b"one\ntwo\n");
        fs::OpenOptions::new()
            .append(true)
            .open(&feed)
            .unwrap()
            .write_all(b"ree\n")
            .unwrap();
        assert_eq!(cursor.read(&feed).unwrap(), b"three\n");
        config::atomic_write(&feed, b"two\nthree\nfour\nfive\n").unwrap();
        assert_eq!(cursor.read(&feed).unwrap(), b"four\nfive\n");
        assert!(cursor.read(&feed).unwrap().is_empty());
        config::atomic_write(&feed, b"six\n").unwrap();
        assert_eq!(cursor.read(&feed).unwrap(), b"six\n");
    }

    #[test]
    fn monitor_cursor_recovers_from_any_replacement_size() {
        let dir = TestDir::new();
        let feed = copy_path(&dir.0, FEED_FILE);
        let mut cursor = MonitorRead::default();
        fs::write(&feed, b"old\none\ntwo\n").unwrap();
        assert_eq!(cursor.read(&feed).unwrap(), b"old\none\ntwo\n");
        config::atomic_write(&feed, b"two\nnew\nrow\n").unwrap();
        assert_eq!(cursor.read(&feed).unwrap(), b"new\nrow\n");
        config::atomic_write(&feed, b"row\nrepeated\nrow\nlonger\n").unwrap();
        assert_eq!(cursor.read(&feed).unwrap(), b"longer\n");
        config::atomic_write(&feed, b"").unwrap();
        assert!(cursor.read(&feed).unwrap().is_empty());
        config::atomic_write(&feed, b"longer\n").unwrap();
        assert_eq!(cursor.read(&feed).unwrap(), b"longer\n");
        config::atomic_write(&feed, b"a partial row").unwrap();
        assert!(cursor.read(&feed).unwrap().is_empty());
        fs::OpenOptions::new()
            .append(true)
            .open(&feed)
            .unwrap()
            .write_all(b" completed\n")
            .unwrap();
        assert_eq!(cursor.read(&feed).unwrap(), b"a partial row completed\n");
    }

    #[test]
    fn live_limit_pauses_only_publication_and_reports_once_until_resume() {
        let dir = TestDir::new();
        let live = copy_path(&dir.0, LIVE_TABLE);
        let old = b"{\"v\":1,\"exact\":[\"one\",\"first\"]}\n";
        let new = b"{\"v\":1,\"exact\":[\"two\",\"second\"]}\n";
        fs::write(&live, old).unwrap();
        let mut messages = Vec::new();
        let mut log = |text: &str| messages.push(text.to_owned());
        assert!(!publish_live(&dir.0, &mut log, |_| {
            write_live(&live, new, old.len() as u64).context("appending a live answer")
        })
        .unwrap());
        assert!(!publish_live(&dir.0, &mut log, |_| panic!("already paused")).unwrap());
        assert_eq!(fs::read(&live).unwrap(), old);
        resume_live(&dir.0);
        assert!(publish_live(&dir.0, &mut log, |_| {
            write_live(&live, new, (old.len() + new.len()) as u64)
        })
        .unwrap());
        let error = publish_live(&dir.0, &mut log, |_| {
            anyhow::bail!("unrelated writer error")
        });
        assert_eq!(error.unwrap_err().to_string(), "unrelated writer error");
        assert_eq!(
            messages,
            ["Live updates paused until the next launch or inject."]
        );
        assert_eq!(
            fs::read(&live).unwrap(),
            [old.as_slice(), new.as_slice()].concat()
        );
    }

    #[test]
    fn live_compaction_keeps_latest_answers_and_first_pattern_order() {
        let dir = TestDir::new();
        let path = copy_path(&dir.0, LIVE_TABLE);
        let old = concat!(
            "{\"v\":1,\"exact\":[\"word\",\"old\"]}\n",
            "{\"v\":1,\"pattern\":[[\"a\",0,\"\"],[\"old\",0,\"\"]]}\n",
            "{\"v\":1,\"pattern\":[[\"ab\",0,\"\"],[\"other\",0,\"\"]]}\n",
        );
        let current = concat!(
            "{\"v\":1,\"exact\":[\"word\",\"new\"]}\n",
            "{\"v\":1,\"pattern\":[[\"a\",0,\"\"],[\"new\",0,\"\"]]}\n",
        );
        let expected = [
            current.lines().next().unwrap(),
            current.lines().nth(1).unwrap(),
            old.lines().nth(2).unwrap(),
            "",
        ]
        .join("\n");
        fs::write(&path, old).unwrap();
        let cursor = LiveCursor::at_end(&dir.0);
        let limit = expected.len() as u64;
        write_live(&path, current.as_bytes(), limit).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        assert_eq!(cursor.rows().len(), 3);
        assert!(write_live(&path, b"{\"v\":1,\"exact\":[\"other\",\"new\"]}\n", limit).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    }

    #[test]
    fn read_queue_and_read_seen_pin_version_and_parse_errors() {
        let dir = TestDir::new();
        let queue = dir.0.join(QUEUE_FILE);

        // Valid v1 — parsed once without an intermediate Value map
        fs::write(&queue, br#"{"v":1,"pending":["alpha"]}"#).unwrap();
        let (result, parses, map_parses) =
            crate::config::count_json_record_parses(|| read_queue(&queue));
        assert_eq!(result.unwrap(), BTreeSet::from(["alpha".into()]));
        assert_eq!((parses, map_parses), (1, 0));
        // Missing version -> accepted as v1, still parsed once
        fs::write(&queue, br#"{"pending":["beta"]}"#).unwrap();
        let (result, parses, map_parses) =
            crate::config::count_json_record_parses(|| read_queue(&queue));
        assert_eq!(result.unwrap(), BTreeSet::from(["beta".into()]));
        assert_eq!((parses, map_parses), (1, 0));
        // Newer format version (same schema and changed schema)
        for payload in [
            br#"{"v":2,"pending":[]}"#.as_slice(),
            br#"{"v":2}"#.as_slice(),
        ] {
            fs::write(&queue, payload).unwrap();
            let err = read_queue(&queue).unwrap_err().to_string();
            assert!(
                err.contains("unsupported coverage queue version 2 (supports 1 through 1)"),
                "unexpected error: {err}"
            );
        }
        // Corrupt JSON
        fs::write(&queue, b"{not json").unwrap();
        let err = read_queue(&queue).unwrap_err().to_string();
        assert!(
            err.contains("could not parse coverage queue JSON record"),
            "unexpected error: {err}"
        );
        // Empty file
        fs::write(&queue, b"").unwrap();
        let err = read_queue(&queue).unwrap_err().to_string();
        assert!(
            err.contains("could not parse coverage queue JSON record"),
            "unexpected error: {err}"
        );

        let seen = dir.0.join(SEEN_FILE);
        // Valid v1 — parsed once without an intermediate Value map
        fs::write(&seen, br#"{"v":1,"lines":[{"text":"alpha"}]}"#).unwrap();
        let (result, parses, map_parses) =
            crate::config::count_json_record_parses(|| read_seen(&seen));
        assert_eq!(result.unwrap().entries[0].text, "alpha");
        assert_eq!((parses, map_parses), (1, 0));
        // Missing version -> accepted as v1, still parsed once
        fs::write(&seen, br#"{"lines":[{"text":"beta"}]}"#).unwrap();
        let (result, parses, map_parses) =
            crate::config::count_json_record_parses(|| read_seen(&seen));
        assert_eq!(result.unwrap().entries[0].text, "beta");
        assert_eq!((parses, map_parses), (1, 0));
        // Newer format version (same schema and changed schema)
        for payload in [
            br#"{"v":2,"lines":[]}"#.as_slice(),
            br#"{"v":2}"#.as_slice(),
        ] {
            fs::write(&seen, payload).unwrap();
            let err = read_seen(&seen).unwrap_err().to_string();
            assert!(
                err.contains("unsupported Auto fix seen list version 2 (supports 1 through 1)"),
                "unexpected error: {err}"
            );
        }
        // Corrupt JSON
        fs::write(&seen, b"{not json").unwrap();
        let err = read_seen(&seen).unwrap_err().to_string();
        assert!(
            err.contains("could not parse Auto fix seen list JSON record"),
            "unexpected error: {err}"
        );
        // Empty file
        fs::write(&seen, b"").unwrap();
        let err = read_seen(&seen).unwrap_err().to_string();
        assert!(
            err.contains("could not parse Auto fix seen list JSON record"),
            "unexpected error: {err}"
        );
    }
}
