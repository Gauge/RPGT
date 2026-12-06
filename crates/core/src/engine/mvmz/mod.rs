//! RPG Maker MV/MZ storage, display rules and NW.js plugins.

pub(crate) mod areas;
pub(crate) mod boot_guard;
mod comment_blocks;
#[doc(hidden)]
pub mod data;
mod datafiles;
mod escape_boundaries;
pub(crate) mod explorer;
mod formatspec;
mod layout;
pub(crate) mod loadtime;
mod loadtime_plugins;
pub(crate) mod lookahead;
mod observer;
pub(crate) mod play_events;
pub(crate) mod play_order;
mod plugins;
pub(crate) mod plugins_meta;
pub(crate) mod resolve;
pub(crate) mod retired_patches;
mod scan;
pub(crate) mod scenes;
pub(crate) mod shown;
mod text;
pub(crate) mod text_codes;
pub(crate) mod textfit;
pub(crate) mod translation_file;
mod variables;

#[doc(hidden)]
#[doc(hidden)]
pub use observer::{PLUGIN_JS, PLUGIN_NAME};
pub(crate) use scan::{is_html_title_file, is_prose_with_quotes};

use super::{AssetIndex, DataAdapter, FileEdits, RuntimeAdapter, RuntimeTranslation, ScanCfg};
use crate::cache::TranslationCache;
use crate::config::Settings;
use crate::detect::Game;
use anyhow::Result;
use std::path::{Component::Normal, Path};

pub(super) struct MvMzData;
pub(super) static ENGINE: MvMzData = MvMzData;

pub(super) struct MvMzRuntime;
pub(super) static RUNTIME: MvMzRuntime = MvMzRuntime;

/// Each folder under `game` that may hold the game's web files.
pub(crate) fn web_roots(game: &Path) -> Vec<std::path::PathBuf> {
    layout::WEB_ROOTS
        .iter()
        .map(|root| game.join(root))
        .collect()
}

/// Evidence linking an executable to the NW.js runtime shipped with the app.
pub(crate) fn launcher_evidence(
    root: &Path,
    bin_dir: &Path,
    binary: &crate::platform::exe::Binary,
) -> u8 {
    use crate::platform::exe::Format;
    let folders = [bin_dir, root];
    let app = folders.into_iter().any(|dir| {
        web_roots(dir)
            .iter()
            .any(|web| web.join("package.json").is_file())
            || dir.join("package.nw").is_file()
    });
    let engine = folders.into_iter().any(layout::has_launch_data);
    let bundled = |names: &[&str]| {
        folders
            .into_iter()
            .any(|dir| names.iter().any(|name| dir.join(name).is_file()))
    };
    let links = |names: &[&str]| {
        binary
            .libraries
            .iter()
            .any(|library| names.iter().any(|name| library.eq_ignore_ascii_case(name)))
    };
    match binary.format {
        Format::Linux if app && bundled(&["lib/libnw.so", "libnw.so"]) && links(&["libnw.so"]) => 3,
        Format::Windows
            if engine && bundled(&["nw.dll", "nw_elf.dll"]) && links(&["nw.dll", "nw_elf.dll"]) =>
        {
            3
        }
        Format::Windows
            if bundled(&["package.nw"])
                && bundled(&["nw.dll", "nw_elf.dll"])
                && links(&["nw.dll", "nw_elf.dll"]) =>
        {
            3
        }
        Format::Windows if engine && app && bundled(&["nw.dll", "nw_elf.dll"]) => 1,
        _ => 0,
    }
}

// NW.js keeps MV/MZ saves beside the loaded index.html, so in each web root.
const SAVE_ROOTS: &[&str] = layout::WEB_ROOTS;

impl DataAdapter for MvMzData {
    fn detect(&self, path: &str) -> Result<Game> {
        layout::detect(path)
    }

    fn text_codes(&self) -> &dyn super::TextCodes {
        &text_codes::TEXT_CODES
    }

    fn is_translatable(&self, text: &str) -> bool {
        text::is_translatable(text)
    }

    fn can_scan(&self, game: &Game) -> bool {
        game.engine.is_mv_mz()
    }

    fn check_scan(&self, game: &Game) -> Result<()> {
        if self.can_scan(game) {
            return Ok(());
        }
        // A folder with no RPG Maker layout: name the engine its files show.
        let engine = match game.engine {
            crate::engine::EngineKind::Unknown => {
                crate::library::engines::engine_of(&game.path).unwrap_or(game.engine)
            }
            engine => engine,
        };
        anyhow::bail!("Unsupported engine: {engine} (RPG Maker MV, MZ and VX Ace are supported).")
    }

    fn assets(&self, game: &Game) -> Box<dyn AssetIndex> {
        Box::new(layout::assets(game))
    }

    fn scan_cfg(&self, game: &Game, cfg: &Settings) -> Result<Box<dyn ScanCfg>> {
        Ok(Box::new(scan::ScanCfg::load(game, cfg)?))
    }

    fn data_files(&self, game: &Game) -> Vec<String> {
        layout::data_files(game)
    }

    fn glossary(&self, game: &Game) -> Vec<String> {
        data::glossary(game)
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
        data::apply_file(game, copy, file, edits, cache, log)
    }

    fn save_roots(&self) -> &[&str] {
        SAVE_ROOTS
    }

    fn injected_data_types(&self) -> &[&str] {
        &["json", "js", "csv", "txt"]
    }

    fn is_save_path(&self, rel: &Path) -> bool {
        SAVE_ROOTS.iter().any(|root| {
            let Ok(rest) = rel.strip_prefix(root) else {
                return false;
            };
            let mut parts = rest.components();
            match (parts.next(), parts.next()) {
                (Some(Normal(name)), None) => {
                    name.eq_ignore_ascii_case("save") || name.eq_ignore_ascii_case("savedata")
                }
                _ => false,
            }
        })
    }

    fn policy_file(&self) -> &str {
        crate::sinks::POLICY_FILE
    }
}

impl RuntimeAdapter for MvMzRuntime {
    fn verify_inject_paths(&self, game: &Game, copy: &Path) -> Result<()> {
        // Both managed plugins can write after the translated data.
        for relative in [
            "plugins.js",
            "plugins/TranslatorTextFit.js",
            "plugins/RPGMrtBootGuard.js",
        ] {
            crate::platform::verify_write(copy, &Path::new(&game.js_base).join(relative))?;
        }
        Ok(())
    }

    fn install_text_fit(
        &self,
        game: &Game,
        copy: &Path,
        cfg: &Settings,
        target: &str,
        injected: Option<crate::engine::TextFitInput<'_>>,
    ) -> Result<String> {
        if let Some(input) = &injected {
            boot_guard::install_diagnostic_text(game, copy, target, input.cache)?;
        }
        textfit::install_display(game, copy, cfg, target, injected)
    }

    fn install_boot_guard(&self, game: &Game, copy: &Path) -> Result<()> {
        boot_guard::install(game, copy)
    }

    fn observer_runtime<'a>(&self, game: &'a Game) -> &'a str {
        &game.js_base
    }

    fn install_observer(&self, copy: &Path, runtime_dir: &str) -> Result<()> {
        observer::install_plugin(copy, runtime_dir)
    }

    fn disable_observer(&self, copy: &Path, runtime_dir: &str) -> Result<()> {
        observer::disable_plugin(copy, runtime_dir)
    }

    fn disable_stale_observer(&self, copy: &Path, capture_file: &str, log: &mut dyn FnMut(&str)) {
        observer::disable_stale_plugin(copy, capture_file, log);
    }

    fn can_install_translation(&self, game: &Game) -> bool {
        game.path.join(&game.js_base).join("plugins.js").is_file()
    }

    fn install_translation_for_play(
        &self,
        game: &Game,
        copy: &Path,
        cfg: &Settings,
        source: Option<&str>,
        target: &str,
    ) -> Result<Option<String>> {
        loadtime::install_for_play(game, copy, cfg, source, target)
    }

    fn write_translation(
        &self,
        game: &Game,
        copy: &Path,
        translation: RuntimeTranslation<'_>,
        mode: Option<loadtime::TranslationMode>,
        log: &mut dyn FnMut(&str),
    ) -> Result<Option<String>> {
        let RuntimeTranslation {
            extraction,
            cache,
            captured,
        } = translation;
        if let Some(mode) = mode {
            loadtime::publish(game, copy, extraction, cache, captured, mode, log)
        } else {
            loadtime::write_file(game, copy, extraction, cache, captured, None, log)
        }
    }

    fn uninstall_translation(&self, game: &Game, copy: &Path) -> Result<()> {
        loadtime::uninstall(game, copy)
    }
}
