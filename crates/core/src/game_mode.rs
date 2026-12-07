//! How each game is translated: load-time translation with a thin working
//! copy (the default), "translate on screen only" (draw-time: the same
//! translation file and thin copy, every translation applied only where text
//! reaches the screen), or "Write translations into a game copy", a full
//! copy with the translations written into its files.
//!
//! The choice is per game, kept in the settings by game key. A game without a
//! choice takes one of:
//! - its existing working copy: a copy whose data files hold translations
//!   written by an earlier version is copy mode, so nothing changes under a
//!   player mid-game; a copy with the load-time plugin is load-time mode;
//! - the Settings → Playing games default ("Write new games into a game
//!   copy", off).
//!
//! Engines other than MV/MZ are always translated in a game copy.
//!
//! `translation_mode` set by hand (or by the command line's `--mode`)
//! wins over the per-game choice. `working_copy` sets the copy's layout.
//!
//! Switching a translated game updates the working copy in place and keeps
//! its saves. [`outside_changes`] compares the copy's data files with what
//! Inject last wrote, so [`switch`] can back up edits before replacing them.

use crate::config::{self, GameSettings, Settings, Value};
use crate::detect::Game;
use crate::engine::mvmz::loadtime;
use crate::engine::EngineCaps;
use crate::workdir::{self, Layout};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// "Write new games into a game copy" (Settings → Playing games).
pub const DEFAULT_KEY: &str = "copy_mode_default";
/// The placement of translations for a game.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub enum GameMode {
    #[serde(rename = "load_time")]
    LoadTime,
    #[serde(rename = "draw_time")]
    ScreenOnly,
    #[serde(rename = "copy")]
    GameCopy,
}

impl GameMode {
    /// The global override when set by hand or by `--mode`.
    pub fn explicit(cfg: &Settings) -> Result<Option<Self>> {
        if cfg.playing.translation_mode.is_some() {
            return Ok(cfg.playing.translation_mode);
        }
        match cfg.extra("translation_mode") {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(mode)) => Self::parse(mode).map(Some),
            Some(other) => bail!(
                "translation_mode must be \"copy\", \"load_time\" or \"draw_time\", not {other}"
            ),
        }
    }

    pub fn parse(mode: &str) -> Result<Self> {
        match mode {
            "copy" => Ok(Self::GameCopy),
            "load_time" => Ok(Self::LoadTime),
            "draw_time" => Ok(Self::ScreenOnly),
            other => bail!(
                "translation_mode must be \"copy\", \"load_time\" or \"draw_time\", not {other:?}"
            ),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::GameCopy => "copy",
            Self::LoadTime => "load_time",
            Self::ScreenOnly => "draw_time",
        }
    }

    pub fn uses_file(self) -> bool {
        self != Self::GameCopy
    }
}

/// What the copy's data files held when Inject last wrote them, in copy mode.
pub(crate) use crate::game_store::WRITTEN;
const WRITTEN_VERSION: u64 = 1;
/// Data files changed outside RPGT go here before a switch replaces them.
pub use crate::game_store::BACKUP_DIR;

/// The game's recorded choice, if it has one.
pub fn recorded(cfg: &Settings, game: &Path) -> Option<GameMode> {
    let key = crate::cache::game_key(game).ok()?;
    cfg.game(&key)?.mode
}

pub fn save_mode(game: &Path, mode: GameMode) -> Result<(String, GameSettings)> {
    let key = crate::cache::game_key(game)?;
    let settings = config::update_game(&key, |settings| settings.mode = Some(mode))?;
    Ok((key, settings))
}

pub fn copy_choice(copy: bool) -> GameMode {
    if copy {
        GameMode::GameCopy
    } else {
        GameMode::LoadTime
    }
}

/// The settings default for a game that has no choice and no copy.
pub fn default_copy(cfg: &Settings) -> bool {
    cfg.playing.copy_mode_default.unwrap_or(false)
}

/// What an existing working copy says about its mode: `Some(false)` when the
/// load-time plugin is installed, `Some(true)` when its data files hold
/// translations (an earlier version's copy mode), else nothing.
pub fn existing_mode(game: &Game, target: &str) -> Option<bool> {
    let copy = workdir::copy_path_for(&game.path, target);
    if !workdir::has_target_copy(&copy, &game.path, target) {
        return None;
    }
    if load_time_installed(game, &copy) {
        return Some(false);
    }
    data_files(game)
        .ok()?
        .iter()
        .any(|name| {
            let ours = std::fs::read(copy.join(&game.data_base).join(name)).ok();
            ours.is_some() && ours != std::fs::read(game.path.join(&game.data_base).join(name)).ok()
        })
        .then_some(true)
}

/// Whether the copy's installed plugin runs in draw-time mode.
fn draw_time_installed(game: &Game, copy: &Path) -> bool {
    std::fs::read_to_string(copy.join(&game.js_base).join("plugins.js")).is_ok_and(|text| {
        text.contains(&format!("\"{}\"", loadtime::PLUGIN_NAME)) && text.contains("\"draw_time\"")
    })
}

fn load_time_installed(game: &Game, copy: &Path) -> bool {
    std::fs::read_to_string(copy.join(&game.js_base).join("plugins.js")).is_ok_and(|text| {
        text.contains(&format!("\"{}\"", loadtime::PLUGIN_NAME))
            || text.contains(&format!("\"{}\"", loadtime::EARLY_NAME))
    })
}

/// Whether this game can be translated as it loads: an MV/MZ game with a
/// plugin list for RPGT's plugin to join.
pub fn can_load_time(game: &Game) -> bool {
    game.engine.caps().load_time
        && crate::engine::runtime_for(game)
            .is_some_and(|runtime| runtime.can_install_translation(game))
}

/// Whether `translation_mode` is set in the settings, overriding every game.
pub fn set_by_hand(cfg: &Settings) -> Result<bool> {
    Ok(GameMode::explicit(cfg)?.is_some())
}

/// Resolve the global override, per-game choice, inferred copy mode and
/// default in that order, subject to what this engine and game support.
fn resolve_mode(
    cfg: &Settings,
    game: &Path,
    caps: EngineCaps,
    can_load: bool,
    infer: impl FnOnce() -> Option<GameMode>,
) -> GameMode {
    if !can_load {
        return GameMode::GameCopy;
    }
    let selected = GameMode::explicit(cfg)
        .ok()
        .flatten()
        .or_else(|| recorded(cfg, game))
        .or_else(infer)
        .unwrap_or_else(|| copy_choice(default_copy(cfg)));
    if selected == GameMode::ScreenOnly && !caps.screen_only {
        GameMode::LoadTime
    } else {
        selected
    }
}

/// The library has already classified the game. Its existing copy mode is
/// remembered separately when the game page first sees the copy.
pub fn library_mode(cfg: &Settings, game: &Path, caps: EngineCaps) -> GameMode {
    resolve_mode(cfg, game, caps, caps.load_time, || None)
}

pub fn wants_copy(cfg: &Settings, game: &Game) -> bool {
    mode(cfg, game) == GameMode::GameCopy
}

pub fn mode(cfg: &Settings, game: &Game) -> GameMode {
    resolve_mode(
        cfg,
        &game.path,
        game.engine.caps(),
        can_load_time(game),
        || {
            let target = crate::flow::target_language(cfg);
            let copy = workdir::copy_path_for(&game.path, &target);
            if workdir::has_target_copy(&copy, &game.path, &target)
                && draw_time_installed(game, &copy)
            {
                Some(GameMode::ScreenOnly)
            } else {
                existing_mode(game, &target).map(copy_choice)
            }
        },
    )
}

pub fn layout_for(cfg: &Settings, caps: EngineCaps, mode: GameMode) -> Layout {
    match cfg.playing.working_copy.as_deref() {
        Some(value) => Layout::from_setting(value),
        None if caps.thin_copy && (mode.uses_file() || caps.untouched_data) => Layout::Thin,
        None => Layout::Full,
    }
}

/// The layout a new or rebuilt working copy of this game gets.
pub fn layout(cfg: &Settings, game: &Game) -> Layout {
    layout_for(cfg, game.engine.caps(), mode(cfg, game))
}

pub fn apply_mode(cfg: &mut Settings, mode: GameMode, layout: Layout) {
    cfg.playing.translation_mode = Some(mode);
    cfg.playing.working_copy = Some(
        match layout {
            Layout::Thin => "thin",
            Layout::Full => "full",
        }
        .into(),
    );
}

/// Settings with this game's mode written in, for a job on this game.
pub fn apply(cfg: &mut Settings, game: &Game) {
    let mode = mode(cfg, game);
    let layout = layout_for(cfg, game.engine.caps(), mode);
    apply_mode(cfg, mode, layout);
}

/// The names of the original's data files, under its data folder.
fn data_files(game: &Game) -> Result<Vec<std::ffi::OsString>> {
    let dir = game.path.join(&game.data_base);
    let mut names = Vec::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(names),
        Err(error) => return Err(error).with_context(|| format!("reading {}", dir.display())),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if name.as_encoded_bytes().ends_with(b".json") && entry.file_type()?.is_file() {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Serialize, Deserialize, Default)]
struct Written {
    v: u64,
    /// Data file name (under the data folder) → hash of what Inject wrote.
    files: BTreeMap<String, String>,
}

fn read_written(copy: &Path) -> Option<Written> {
    let bytes = std::fs::read(crate::game_store::copy_path(copy, WRITTEN)).ok()?;
    config::parse_json_record_as(
        &bytes,
        "written-files record",
        WRITTEN_VERSION,
        |w: &Written| w.v,
    )
    .ok()
}

/// After a copy-mode Inject: remember what the copy's data files hold. The
/// files Inject visited are what it wrote; any other file keeps its earlier
/// record only while it still matches, so a change made outside RPGT is
/// never taken for RPGT's own.
pub(crate) fn record_written(game: &Game, copy: &Path, visited: &BTreeSet<String>) -> Result<()> {
    let before = read_written(copy).unwrap_or_default();
    let mut files = BTreeMap::new();
    for name in data_files(game)? {
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(ours) = config::read_regular(&copy.join(&game.data_base).join(name))? else {
            continue;
        };
        let now = hash(&ours);
        if visited.contains(name) || before.files.get(name) == Some(&now) {
            files.insert(name.to_owned(), now);
        }
    }
    let record = Written {
        v: WRITTEN_VERSION,
        files,
    };
    config::atomic_write(
        &crate::game_store::copy_path(copy, WRITTEN),
        &serde_json::to_vec(&record)?,
    )
}

/// Load-time mode keeps the copy's data files original: nothing to remember.
pub(crate) fn forget_written(copy: &Path) -> Result<()> {
    match std::fs::remove_file(crate::game_store::copy_path(copy, WRITTEN)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Data files in the copy that differ from the original, as paths from the
/// game root, split by whether RPGT wrote them.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes<P = String> {
    /// Changed outside RPGT: a switch to load-time translation asks first.
    pub outside: Vec<P>,
    /// No record of what Inject wrote (a copy from an older version): backed
    /// up without asking, because RPGT can't tell.
    pub unrecorded: Vec<P>,
}

/// The copy's data files that a switch to load-time translation would
/// replace and that RPGT can't account for.
pub fn outside_changes(game: &Game, copy: &Path) -> Result<Changes> {
    let changes = outside_data_paths(game, copy)?;
    let display = |paths: Vec<PathBuf>| {
        paths
            .into_iter()
            .map(|path| {
                let text = path.display().to_string();
                if cfg!(windows) {
                    text.replace(std::path::MAIN_SEPARATOR, "/")
                } else {
                    text
                }
            })
            .collect()
    };
    Ok(Changes {
        outside: display(changes.outside),
        unrecorded: display(changes.unrecorded),
    })
}

fn outside_data_paths(game: &Game, copy: &Path) -> Result<Changes<PathBuf>> {
    let record = read_written(copy);
    let mut changes = Changes::default();
    for name in data_files(game)? {
        let relative = Path::new(&game.data_base).join(&name);
        let Some(ours) = config::read_regular(&copy.join(&relative))? else {
            continue;
        };
        let original = std::fs::read(game.path.join(&relative))?;
        if ours == original {
            continue;
        }
        match &record {
            Some(record)
                if name.to_str().and_then(|name| record.files.get(name)) == Some(&hash(&ours)) => {}
            Some(_) => changes.outside.push(relative),
            None => changes.unrecorded.push(relative),
        }
    }
    Ok(changes)
}

/// Copy the named files (paths from the game root) into
/// `<copy>/.rpgmrt-backup/data-<timestamp>/`, keeping their paths.
pub(crate) fn back_up(copy: &Path, files: &[PathBuf]) -> Result<Option<PathBuf>> {
    if files.is_empty() {
        return Ok(None);
    }
    crate::platform::verify_write(copy, Path::new(BACKUP_DIR))?;
    let root = crate::game_store::copy_path(copy, BACKUP_DIR);
    std::fs::create_dir_all(&root)?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let mut dir = root.join(format!("data-{stamp}"));
    let mut n = 1;
    loop {
        match std::fs::create_dir(&dir) {
            Ok(()) => break,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                n += 1;
                dir = root.join(format!("data-{stamp}-{n}"));
            }
            Err(error) => return Err(error).with_context(|| format!("creating {}", dir.display())),
        }
    }
    for file in files {
        let to = dir.join(file);
        std::fs::create_dir_all(to.parent().context("a backed-up file has a folder")?)?;
        std::fs::copy(copy.join(file), &to)
            .with_context(|| format!("backing up {} to {}", file.display(), to.display()))?;
    }
    Ok(Some(dir))
}

/// Which way a switch goes, for the hint under the action row.
pub fn switch_hint(to_copy: bool) -> &'static str {
    if to_copy {
        "Writing translations into the game copy…"
    } else {
        "Switching to load-time translation…"
    }
}

/// What a switch did.
#[derive(Debug, Default)]
pub struct Switched {
    pub backup: Option<PathBuf>,
    pub notice: Option<String>,
    pub copy: PathBuf,
}

/// Switch a game that has a working copy to the other mode. `cfg` holds the
/// game's settings; `source` is its source language, when known. The
/// working copy's saves are never touched.
///
/// - To a game copy: the copy becomes a full copy (every hard-linked file
///   gets its own inode), then Inject writes the data files, plugin
///   parameters and plugin text files, and removes the load-time plugin.
/// - To load-time translation: data files changed outside RPGT are backed
///   up, the data files go back to the original's (cloned where the file
///   system can), the read-only assets are linked again, then Inject writes
///   the translation file and installs the load-time plugin.
pub fn switch(
    game: &Game,
    cfg: &Settings,
    to_copy: bool,
    source: Option<&str>,
    log: &mut dyn FnMut(&str),
    ctl: &crate::pipeline::Ctl,
) -> Result<Switched> {
    anyhow::ensure!(
        can_load_time(game) || to_copy,
        "This game is always translated in a game copy."
    );
    let target = crate::flow::target_language(cfg);
    let file_mode = match GameMode::explicit(cfg) {
        Ok(Some(GameMode::ScreenOnly)) => GameMode::ScreenOnly,
        _ if recorded(cfg, &game.path) == Some(GameMode::ScreenOnly) => GameMode::ScreenOnly,
        _ => GameMode::LoadTime,
    };
    let mut cfg = cfg.clone();
    let layout = if to_copy { Layout::Full } else { Layout::Thin };
    apply_mode(
        &mut cfg,
        if to_copy {
            GameMode::GameCopy
        } else {
            file_mode
        },
        layout,
    );
    ctl.stage(workdir::PREPARING_COPY);
    let copy = workdir::prepare_with_mode(game, &target, &target, workdir::CopyMode::Reuse, log)?;
    let mut done = Switched {
        copy: copy.clone(),
        ..Default::default()
    };
    if !to_copy {
        let changes = outside_data_paths(game, &copy)?;
        let mut files = changes.outside;
        files.extend(changes.unrecorded);
        done.backup = back_up(&copy, &files)?;
        if let Some(dir) = &done.backup {
            log(&format!(
                "backed up {} data file(s) changed outside RPGT to {}",
                files.len(),
                dir.display()
            ));
        }
        let restored = workdir::restore_data_shared(game, &copy)?;
        if restored > 0 {
            log(&format!("  put back {restored} original data file(s)"));
        }
    }
    let counts = workdir::relayout(game, &copy, layout, !to_copy, &mut |done, total| {
        ctl.set_progress(done as usize, total as usize);
    })?;
    log(&format!(
        "  working copy is now {}: {} cloned, {} linked, {} copied",
        if to_copy { "a full copy" } else { "thin" },
        counts.cloned,
        counts.linked,
        counts.copied
    ));
    if let Some(source) = source.filter(|source| !source.is_empty()) {
        let report = crate::pipeline::publish::inject_game_with_mode(
            game,
            &cfg,
            source,
            &target,
            workdir::CopyMode::Reuse,
            log,
            ctl,
        )?;
        done.notice = report.notice;
    } else if let Some(runtime) = crate::engine::runtime_for(game) {
        // Nothing translated yet: the copy only needs the right plugins.
        if to_copy {
            runtime.uninstall_translation(game, &copy)?;
        } else {
            loadtime::restore_data_files(game, &copy)?;
        }
    }
    if !to_copy {
        forget_written(&copy)?;
    }
    ctl.set_progress(1, 1);
    Ok(done)
}

#[cfg(test)]
mod tests;

#[doc(hidden)]
pub fn record_fixture(cfg: &mut Settings, path: &Path, mode: GameMode) {
    let key = crate::cache::game_key(path).unwrap();
    cfg.playing
        .games
        .get_or_insert_default()
        .entry(key)
        .or_default()
        .mode = Some(mode);
}
