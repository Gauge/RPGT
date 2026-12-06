//! Boundary between the shared workflow and a game's storage and runtime.
//!
//! File names and extraction paths are identifiers chosen by the engine. The
//! workflow can group edits by file and track progress without knowing how an
//! engine stores a file or loads it at runtime.

mod kind;
#[doc(hidden)]
pub mod mvmz;
#[doc(hidden)]
pub mod snapshot;
pub mod unity;
pub(crate) mod vxace;

use crate::cache::TranslationCache;
use crate::config::Settings;
use crate::detect::Game;
use crate::extract::{Extraction, ScriptLit, Seg};
use anyhow::Result;
pub use kind::{EngineCaps, EngineKind, TextFitMode};
pub use mvmz::areas::Area;
pub use mvmz::scenes::{Group, SceneIndex};
pub use mvmz::translation_file::{load_time, IN_COPY};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(crate) fn launcher_evidence(
    root: &Path,
    bin_dir: &Path,
    binary: &crate::platform::exe::Binary,
) -> u8 {
    mvmz::launcher_evidence(root, bin_dir, binary)
        .max(vxace::launcher_evidence(root, bin_dir, binary))
}

pub trait AssetIndex: Send + Sync {
    fn is_asset(&self, value: &str) -> bool;
    /// True when `value` starts the base name of a file under `img/`, so a
    /// plugin that matches image names by prefix would lose the match.
    fn is_image_prefix(&self, _value: &str) -> bool {
        false
    }
}

/// An engine's configured data reader and cross-file scan rules.
pub trait ScanCfg {
    fn classify_script_literals(&mut self);
    fn scan_file(&self, game: &Game, file: &str, ex: &mut Extraction);
    fn finish_scan(&self, game: &Game, ex: &mut Extraction);
    /// True when the caller already verified scan prerequisites (e.g. a Unity
    /// live worker that holds the validated seen-lines list in memory).
    fn already_checked(&self) -> bool {
        false
    }
}

/// The extraction switches, read from the shared config and the game folder.
///
/// `translate_script_literals` is `off`, `allowlist` (the default) or `review`;
/// `display_sinks` / `never_sinks` in the config and the game's own
/// `rpgmrt-text-policy.json` add the sinks this tool's stock engine table
/// cannot know about (`sinks.rs`).
pub fn scan_cfg(cfg: &Settings, g: &Game) -> Result<Box<dyn ScanCfg>> {
    data_for(g).scan_cfg(g, cfg)
}

/// Whether the detected layout can be scanned by its data adapter.
pub fn can_scan(game: &Game) -> bool {
    data_for(game).can_scan(game)
}

/// Apply the configured translation runtime to an existing working copy.
pub fn install_translation_for_play(
    game: &Game,
    copy: &Path,
    cfg: &Settings,
    source: Option<&str>,
    target: &str,
) -> Result<Option<String>> {
    let runtime = runtime_for(game)
        .ok_or_else(|| anyhow::anyhow!("This engine is always translated in a game copy."))?;
    runtime.install_translation_for_play(game, copy, cfg, source, target)
}

pub(crate) struct FileEdits<'a> {
    pub locations: &'a [(&'a Vec<Seg>, String)],
    pub scripts: &'a [&'a ScriptLit],
    pub name_boxes: &'a [(&'a Vec<Seg>, &'a str)],
    pub names: &'a std::collections::HashMap<String, String>,
    pub escape_scopes: &'a crate::extract::EscapeScopes,
}

pub(crate) trait DataAdapter: Sync {
    fn detect(&self, path: &str) -> Result<Game>;
    fn text_codes(&self) -> &dyn TextCodes;
    fn is_translatable(&self, text: &str) -> bool;
    fn can_scan(&self, game: &Game) -> bool;
    fn check_scan(&self, game: &Game) -> Result<()>;
    fn assets(&self, game: &Game) -> Box<dyn AssetIndex>;
    fn scan_cfg(&self, game: &Game, cfg: &Settings) -> Result<Box<dyn ScanCfg>>;
    fn data_files(&self, game: &Game) -> Vec<String>;
    fn glossary(&self, game: &Game) -> Vec<String>;
    fn apply_file(
        &self,
        game: &Game,
        copy: &Path,
        file: &str,
        edits: FileEdits<'_>,
        cache: &TranslationCache,
        log: &mut dyn FnMut(&str),
    ) -> Result<(usize, usize, usize)>;
    fn save_roots(&self) -> &[&str];
    /// Extensions of the data files the injector rewrites in a game copy.
    fn injected_data_types(&self) -> &[&str];
    fn is_save_path(&self, rel: &Path) -> bool;
    fn save_paths_are_files(&self) -> bool {
        false
    }
    /// Whether a running game only reads `rel`, though it could be a save by
    /// its place. `data_base` is the game's data folder.
    fn is_built(&self, _rel: &Path, _data_base: &Path) -> bool {
        false
    }
    /// The saves in `root`, for an engine that can't tell them by name.
    fn save_files(&self, _root: &Path) -> Result<Option<Vec<PathBuf>>> {
        Ok(None)
    }
    fn policy_file(&self) -> &str;
    /// Finish a freshly copied tree before anything is written into it.
    fn prepare_copy(&self, _copy: &Path, _log: &mut dyn FnMut(&str)) -> Result<()> {
        Ok(())
    }
    fn inject_wrap_note(&self, _game: &Game) -> Option<String> {
        None
    }
}

pub(crate) struct RuntimeTranslation<'a> {
    pub extraction: &'a Extraction<'a>,
    pub cache: &'a TranslationCache,
    pub captured: &'a mvmz::data::Captured,
}

pub(crate) struct TextFitInput<'a> {
    pub cache: Option<&'a TranslationCache>,
    pub extraction: &'a Extraction<'a>,
    pub lookahead: Option<&'a std::collections::BTreeSet<String>>,
}

pub(crate) trait RuntimeAdapter: Sync {
    fn verify_inject_paths(&self, game: &Game, copy: &Path) -> Result<()>;
    fn install_text_fit(
        &self,
        game: &Game,
        copy: &Path,
        cfg: &Settings,
        target: &str,
        injected: Option<TextFitInput<'_>>,
    ) -> Result<String>;
    fn install_boot_guard(&self, game: &Game, copy: &Path) -> Result<()>;
    fn observer_runtime<'a>(&self, game: &'a Game) -> &'a str;
    fn install_observer(&self, copy: &Path, runtime_dir: &str) -> Result<()>;
    fn disable_observer(&self, copy: &Path, runtime_dir: &str) -> Result<()>;
    fn disable_stale_observer(&self, copy: &Path, capture_file: &str, log: &mut dyn FnMut(&str));
    fn can_install_translation(&self, game: &Game) -> bool;
    /// Install the selected load-time or screen-only mode for an existing copy.
    fn install_translation_for_play(
        &self,
        game: &Game,
        copy: &Path,
        cfg: &Settings,
        source: Option<&str>,
        target: &str,
    ) -> Result<Option<String>>;
    /// Write the translation file and, when requested, install its runtime hooks.
    fn write_translation(
        &self,
        game: &Game,
        copy: &Path,
        translation: RuntimeTranslation<'_>,
        mode: Option<mvmz::loadtime::TranslationMode>,
        log: &mut dyn FnMut(&str),
    ) -> Result<Option<String>>;
    fn uninstall_translation(&self, game: &Game, copy: &Path) -> Result<()>;
}

/// Shared operations without a detected game (e.g. cache validation) use the
/// text conventions of the currently supported engine.
pub(crate) trait TextCodes: Sync {
    fn token_pattern(&self) -> &'static regex::Regex;
    fn comparison_token<'a>(&self, code: &'a str) -> std::borrow::Cow<'a, str>;
    fn could_contain_code(&self, text: &str) -> bool;
    fn is_choice_prefix(&self, code: &str) -> bool;
    fn is_movable(&self, code: &str) -> bool;
    fn is_timing(&self, code: &str) -> bool;
    fn is_position(&self, code: &str) -> bool;
}

pub(crate) fn text_codes() -> &'static dyn TextCodes {
    default_data().text_codes()
}

/// The app-facing adapters for one engine. A standalone engine crate can
/// be wrapped here without depending on the application's workflow.
struct EngineAdapter {
    data: &'static dyn DataAdapter,
    runtime: Option<&'static dyn RuntimeAdapter>,
}

const MV_MZ: EngineAdapter = EngineAdapter {
    data: &mvmz::ENGINE,
    runtime: Some(&mvmz::RUNTIME),
};

fn adapter_for(kind: EngineKind) -> EngineAdapter {
    match kind {
        EngineKind::Mv | EngineKind::Mz => MV_MZ,
        EngineKind::VxAce => EngineAdapter {
            data: &vxace::ENGINE,
            runtime: None,
        },
        EngineKind::Unity => EngineAdapter {
            data: &unity::ENGINE,
            runtime: None,
        },
        // Preserve the historical inspection path for unknown layouts.
        _ => EngineAdapter {
            data: default_data(),
            runtime: None,
        },
    }
}

pub(crate) fn data_for(game: &Game) -> &'static dyn DataAdapter {
    adapter_for(game.engine).data
}

pub(crate) fn default_data() -> &'static dyn DataAdapter {
    MV_MZ.data
}

pub(crate) fn runtime_for(game: &Game) -> Option<&'static dyn RuntimeAdapter> {
    adapter_for(game.engine).runtime
}

/// Shared (cached) binary-format data file as JSON for read-only passes.
pub(crate) fn foreign_data_json_shared(path: &Path) -> Option<Result<std::sync::Arc<Value>>> {
    vxace::is_data_path(path).then(|| vxace::json_at_shared(path))
}

/// Extracted text per category and the number of script sections, for the
/// engines that report them (VX Ace).
pub fn scan_report(game: &Game) -> Option<(Vec<(&'static str, usize)>, usize)> {
    (game.engine == EngineKind::VxAce).then(|| vxace::report(game))
}

pub(crate) fn is_translatable(text: &str) -> bool {
    default_data().is_translatable(text)
}

pub(crate) fn detect(path: &str) -> Result<Game> {
    let game = default_data().detect(path)?;
    if game.engine == EngineKind::Unknown {
        if let Some(unity) = unity::detect(&game.path) {
            return Ok(unity);
        }
    }
    Ok(game)
}

pub(crate) fn disable_stale_observer(copy: &Path, capture_file: &str, log: &mut dyn FnMut(&str)) {
    // Plain launches may only have a copy path and historically check both
    // MV/MZ runtime roots for a plugin left by an older capture.
    mvmz::RUNTIME.disable_stale_observer(copy, capture_file, log);
}
