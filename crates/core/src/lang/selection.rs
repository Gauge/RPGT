//! Language selection and persisted source detection.

use crate::config::{self, Settings};
use crate::game_store::source_state_path;

fn explicit_source(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| {
            !s.is_empty() && !s.eq_ignore_ascii_case("auto") && !s.eq_ignore_ascii_case("unknown")
        })
        .map(str::to_owned)
}

/// An explicit source selection wins over config. An empty value means auto.
pub fn source_language(cfg: &Settings, pinned: Option<&str>) -> String {
    explicit_source(pinned.or(cfg.translation.source_language.as_deref())).unwrap_or_default()
}

/// The player's explicit source choice for `game`: a per-run pinned value
/// (`--lang`) or the per-game setting (`GameSettings.source_language`).
/// Does not read the legacy global `source_language` key.
pub fn game_chosen_source(
    cfg: &Settings,
    pinned: Option<&str>,
    game: &std::path::Path,
) -> Option<String> {
    if let Some(pinned) = explicit_source(pinned) {
        return Some(pinned);
    }
    crate::cache::game_key(game)
        .ok()
        .and_then(|key| cfg.game(&key))
        .and_then(|g| explicit_source(g.source_language.as_deref()))
}

pub const SOURCE_NOT_DETECTED: &str = "source language not detected yet";
pub const PICK_SOURCE: &str =
    "Could not confidently detect the source language. Pick it in the game page or pass --lang.";
const SOURCE_STATE_VERSION: u32 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
struct DetectedSource {
    version: u32,
    source: String,
}

/// Effective source language for `game`: a per-run pinned value (`--lang`),
/// else the player's per-game choice (`GameSettings.source_language`), else
/// the saved detected source. Never falls back to the legacy global
/// `source_language` setting.
pub fn game_source_language(
    cfg: &Settings,
    pinned: Option<&str>,
    game: &std::path::Path,
) -> anyhow::Result<Option<String>> {
    if let Some(chosen) = game_chosen_source(cfg, pinned, game) {
        return Ok(Some(chosen));
    }
    let path = source_state_path(game)?;
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let state: DetectedSource =
        config::parse_versioned(&bytes, "source state", SOURCE_STATE_VERSION.into())?;
    Ok(explicit_source(Some(&state.source)))
}

/// Like [`game_source_language`], falling back to the legacy global
/// `source_language` key when a game has neither a per-game choice nor a saved
/// detection. Used by scans, estimates, translation, Improve, and CLI
/// commands; Library display and the game page pair use [`game_source_language`].
pub fn effective_source_language(
    cfg: &Settings,
    pinned: Option<&str>,
    game: &std::path::Path,
) -> anyhow::Result<Option<String>> {
    if let Some(source) = game_source_language(cfg, pinned, game)? {
        return Ok(Some(source));
    }
    Ok(explicit_source(cfg.translation.source_language.as_deref()))
}

/// Record a per-game source language on an in-memory `Settings` for one run
/// without touching `config.json`.
pub fn pin_game_source(cfg: &mut Settings, game: &std::path::Path, source: &str) {
    let Some(source) = explicit_source(Some(source)) else {
        return;
    };
    if let Ok(key) = crate::cache::game_key(game) {
        cfg.playing
            .games
            .get_or_insert_default()
            .entry(key)
            .or_default()
            .source_language = Some(source);
    }
}

pub(crate) fn save_detected_source(game: &std::path::Path, source: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !source_language(&Settings::default(), Some(source)).is_empty(),
        "{SOURCE_NOT_DETECTED}"
    );
    let path = source_state_path(game)?;
    std::fs::create_dir_all(config::state_dir())?;
    let state = DetectedSource {
        version: SOURCE_STATE_VERSION,
        source: source.to_owned(),
    };
    config::atomic_write(&path, &serde_json::to_vec(&state)?)
}

pub fn target_language(cfg: &Settings) -> String {
    cfg.translation
        .target_language
        .as_deref()
        .unwrap_or("English")
        .to_string()
}

pub fn same_language(source: &str, target: &str) -> bool {
    let source = crate::lang::canonical_lang_key(source);
    source != "unknown" && source == crate::lang::canonical_lang_key(target)
}

pub fn already_in_language(target: &str) -> String {
    format!(
        "This game is already in {}.",
        crate::llm::detect_display_name(target)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `state/source-*.json` without a version reads as version
    /// 1, the current file reads, and a newer version is refused.
    #[test]
    fn detected_source_state_reads_old_and_current_files_and_refuses_newer() {
        let read = |text: &str| {
            config::parse_versioned::<DetectedSource>(
                text.as_bytes(),
                "source state",
                SOURCE_STATE_VERSION.into(),
            )
        };
        assert_eq!(read(r#"{"source":"Japanese"}"#).unwrap().version, 1);
        let current = serde_json::to_string(&DetectedSource {
            version: SOURCE_STATE_VERSION,
            source: "Turkish".into(),
        })
        .unwrap();
        assert_eq!(read(&current).unwrap().source, "Turkish");
        let error = read(r#"{"version":2,"source":"Japanese"}"#).err().unwrap();
        assert!(error.to_string().contains("version 2"), "{error}");
    }
}
