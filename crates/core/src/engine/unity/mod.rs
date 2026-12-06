//! Unity shipped text and lines seen during play use the standard translation
//! pipeline. Answers are installed for the live plugin in the working copy.

mod catalog;
pub(crate) mod failures;
pub(crate) mod files;
mod lines;
mod live_cache;
pub(crate) mod save_identity;
pub mod session;
pub(crate) mod shipped;
mod source;

use super::{AssetIndex, DataAdapter, EngineKind, FileEdits, ScanCfg};
use crate::cache::TranslationCache;
use crate::config::Settings;
use crate::detect::Game;
use crate::extract::{Extraction, Seg};
use anyhow::{ensure, Result};
use rpgt_unity::{packages, Refusal};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub(super) struct Unity;
pub(super) static ENGINE: Unity = Unity;

fn find(root: &Path) -> Result<rpgt_unity::Game, Refusal> {
    match rpgt_unity::detect(root) {
        Err(Refusal::InFolder(inner)) => rpgt_unity::detect(&inner),
        found => found,
    }
}

/// The tools this game needs, or why it can't be translated.
fn tools(game: &rpgt_unity::Game) -> Result<[packages::Package; 2], &'static str> {
    if game.loader.is_some() && !rpgt_unity::install::is_installed(&game.root) {
        return Err("The game already has a mod loader.");
    }
    packages::for_game(game)
}

pub const IL2CPP_KEY: &str = "unity_il2cpp";
/// On the game's page, and for the command line.
pub const IL2CPP_OFF: &str =
    "This game is built with IL2CPP. Turn on “Unity IL2CPP games” in Settings → Games.";

/// Whether the game needs the player's setting for IL2CPP games.
pub(crate) fn is_il2cpp(root: &Path) -> bool {
    std::fs::read_dir(root).is_ok_and(|files| {
        files.flatten().any(|file| {
            let name = file.file_name();
            name.eq_ignore_ascii_case("GameAssembly.dll")
        })
    })
}

/// Whether the mod loader still has to read the game's code, which takes a
/// minute or more and happens before the game shows anything.
pub(crate) fn needs_preparing(copy: &Path) -> bool {
    let hash = copy.join(rpgt_unity::install::PREPARED).metadata();
    is_il2cpp(copy) && !hash.is_ok_and(|hash| hash.len() > 0)
}

/// Waits while the loader reads the game's code in a game started at `started`.
pub(crate) fn wait_prepared(
    copy: &Path,
    started: std::time::SystemTime,
    running: impl Fn() -> bool,
) -> Result<()> {
    use std::time::Duration;
    const LIMIT: Duration = Duration::from_secs(20 * 60);
    // The loader goes on without the game's code when it can't read it, and
    // only then starts its log.
    let log = copy.join("BepInEx/LogOutput.log");
    let gave_up = || {
        log.metadata()
            .and_then(|log| log.modified())
            .is_ok_and(|at| at > started)
    };
    let begun = std::time::Instant::now();
    loop {
        let ended = !running() || gave_up() || begun.elapsed() > LIMIT;
        if !needs_preparing(copy) {
            return Ok(());
        }
        ensure!(!ended, NOT_PREPARED);
        std::thread::sleep(Duration::from_millis(200));
    }
}

const NOT_PREPARED: &str = "The game could not be prepared for translation. \
     Check your internet connection, then choose Play again.";

/// Before anything is copied, downloaded or read.
pub(crate) fn check_setting(game: &Game) -> Result<()> {
    if game.engine == EngineKind::Unity {
        check_play_setting(&game.path)?;
    }
    Ok(())
}

fn check_play_setting(root: &Path) -> Result<()> {
    ensure!(
        !is_il2cpp(root) || crate::config::load_config().playing.unity_il2cpp == Some(true),
        IL2CPP_OFF
    );
    Ok(())
}

fn product_title(data: &Path) -> Option<String> {
    const MAX_BYTES: u64 = 4096;
    let path = data.join("app.info");
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return None;
    }
    // Two lines: the company and the product.
    let mut info = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_string(&mut info)
        .ok()?;
    let title = info.lines().nth(1)?.trim();
    (info.len() as u64 <= MAX_BYTES && !title.is_empty()).then(|| title.to_owned())
}

/// A Unity game that can be played, or `None`.
pub(crate) fn detect(root: &Path) -> Option<Game> {
    let found = find(root).ok()?;
    tools(&found).ok()?;
    let title = product_title(&found.root.join(&found.data))
        .or_else(|| Some(found.root.file_name()?.to_string_lossy().into_owned()));
    Some(Game {
        path: found.root,
        engine: EngineKind::Unity,
        exe: Some(found.program),
        title: title.unwrap_or_default(),
        js_base: String::new(),
        data_base: found.data,
    })
}

/// Why a Unity game can't be played.
pub(crate) fn refusal(root: &Path) -> Option<String> {
    match find(root) {
        Ok(game) => tools(&game).err().map(str::to_owned),
        Err(Refusal::NotUnity) => None,
        Err(reason) => Some(reason.to_string()),
    }
}

/// The program that starts a playable Unity game.
pub(crate) fn program(root: &Path) -> Option<String> {
    let game = rpgt_unity::detect(root).ok()?;
    tools(&game).is_ok().then_some(game.program)
}

/// The file whose changes mean new text to translate.
pub(crate) fn scanned_file(game: &Game) -> Result<PathBuf> {
    crate::game_store::unity_lines(&game.path)
}

pub(crate) fn shipped_file(game: &Game) -> Result<PathBuf> {
    crate::game_store::unity_shipped(&game.path)
}

/// Whether the game's shipped text has been scanned for this language pair.
pub(crate) fn has_shipped(game: &Path, source: Option<&str>, target: &str) -> Result<bool> {
    use crate::lang::selection as language;
    Ok(shipped::read(game)?.is_some_and(|record| {
        language::same_language(target, &record.target)
            && source.is_none_or(|source| {
                record
                    .source
                    .as_ref()
                    .is_some_and(|prepared| language::same_language(source, prepared))
            })
    }))
}

/// A few short labels cannot supply the two independent samples the
/// language detector needs. A longer line can still be meaningful dialogue.
pub(crate) fn too_little_source_text(lines: &[String]) -> bool {
    lines.len() <= 4
        && lines
            .iter()
            .map(|line| {
                crate::codes::display_text(line)
                    .chars()
                    .filter(|ch| ch.is_alphabetic())
                    .take(40)
                    .count()
            })
            .sum::<usize>()
            < 40
}

pub(crate) struct Scan {
    seen: Vec<(usize, String)>,
    shipped: Option<Arc<shipped::Snapshot>>,
    legacy_edits: std::collections::HashMap<String, usize>,
    prechecked: bool,
}

impl Scan {
    pub(crate) fn load(game: &Game, cfg: &Settings) -> Result<Self> {
        let shipped = shipped::read(&game.path)?;
        Self::with_shipped(game, cfg, shipped)
    }

    pub(crate) fn from_snapshot(
        game: &Game,
        cfg: &Settings,
        snapshot: Arc<shipped::Snapshot>,
    ) -> Result<Self> {
        Self::with_shipped(game, cfg, Some(snapshot))
    }

    fn with_shipped(
        game: &Game,
        cfg: &Settings,
        shipped: Option<Arc<shipped::Snapshot>>,
    ) -> Result<Self> {
        let seen: Vec<_> = lines::read(&game.path)?.into_iter().enumerate().collect();
        use crate::lang::selection as language;
        let source = language::effective_source_language(cfg, None, &game.path)?;
        let target = language::target_language(cfg);
        let shipped = shipped.filter(|record| {
            language::same_language(&target, &record.target)
                && source.as_ref().is_none_or(|source| {
                    record
                        .source
                        .as_ref()
                        .is_some_and(|prepared| language::same_language(source, prepared))
                })
        });
        // A row promoted into shipped text keeps any existing local edit.
        // Shipped edits already have a text-based location and take precedence.
        let mut legacy_edits = std::collections::HashMap::new();
        if let (Some(record), false) = (&shipped, seen.is_empty()) {
            if let Some(source) = &record.source {
                use crate::cache::{game_overrides, location_key};
                let edits = game_overrides(&game.path, source, &target)?;
                for (index, raw) in &seen {
                    let key = location_key(lines::FILE, &[Seg::Idx(*index)], None);
                    if let Some(edit) = edits.get(&key) {
                        let text = lines::Coded::new(&lines::display(raw)).text;
                        let path = lines::shipped_location(&text);
                        let shipped_key = location_key(lines::SHIPPED, &path, None);
                        if matches!(path.as_slice(), [Seg::Key(hash)] if *hash == edit.source)
                            && edits
                                .get(&shipped_key)
                                .is_none_or(|other| other.source != edit.source)
                        {
                            legacy_edits.entry(text).or_insert(*index);
                        }
                    }
                }
            }
        }
        Ok(Self {
            seen,
            shipped,
            legacy_edits,
            prechecked: false,
        })
    }

    pub(crate) fn snapshot(&self) -> Option<Arc<shipped::Snapshot>> {
        self.shipped.clone()
    }

    /// Live requests have already been appended to the seen list. Their
    /// location stays stable without opening the shipped inventory.
    pub(crate) fn live(game: &Game, only: &std::collections::HashSet<String>) -> Result<Self> {
        let seen = lines::read(&game.path)?
            .into_iter()
            .enumerate()
            .filter(|(_, raw)| only.contains(&lines::Coded::new(&lines::display(raw)).text))
            .collect();
        Ok(Self {
            seen,
            shipped: None,
            legacy_edits: Default::default(),
            prechecked: false,
        })
    }

    /// Build a live scan from already-known `(index, raw)` pairs held in memory
    /// by the play session worker, avoiding a second read of `lines.json`.
    pub(crate) fn from_seen(seen: Vec<(usize, String)>) -> Self {
        Self {
            seen,
            shipped: None,
            legacy_edits: Default::default(),
            prechecked: true,
        }
    }

    pub(crate) fn shipped_source(&self) -> Option<&str> {
        self.shipped.as_ref()?.source.as_deref()
    }

    pub(crate) fn has_unselected_tables(&self) -> bool {
        self.shipped
            .as_deref()
            .is_some_and(shipped::Snapshot::has_unselected_tables)
    }
}

impl ScanCfg for Scan {
    fn classify_script_literals(&mut self) {}

    fn scan_file(&self, _game: &Game, _file: &str, ex: &mut Extraction) {
        let shipped = self.shipped.iter().flat_map(|record| {
            let seen: Vec<_> = self.seen.iter().map(|(_, text)| text.as_str()).collect();
            let ranks = record.ranks(&seen);
            record
                .lines
                .iter()
                .enumerate()
                .map(move |(i, text)| (None, text, ranks.get(i).copied()))
        });
        let known = shipped.chain(self.seen.iter().map(|(index, text)| {
            (
                Some(*index),
                text,
                Some(crate::pipeline::SectionRank::base(
                    crate::pipeline::Section::Story,
                )),
            )
        }));
        for (index, raw, rank) in known {
            let text = lines::Coded::new(&lines::display(raw)).text;
            if !lines::is_translatable(&text) {
                continue;
            }
            if let Some(rank) = rank {
                let entry = ex.sections.entry(text.clone()).or_insert(rank);
                if index.is_none() && (rank.section, rank.weight) < (entry.section, entry.weight) {
                    *entry = rank;
                }
            }
            if !ex.seen.insert(text.clone()) {
                continue;
            }
            let (file, path) = match index.or_else(|| self.legacy_edits.get(&text).copied()) {
                Some(index) => (lines::FILE, vec![Seg::Idx(index)]),
                None => (lines::SHIPPED, lines::shipped_location(&text)),
            };
            *ex.stats.entry(file.to_owned()).or_default() += 1;
            ex.unique.push(text.clone());
            ex.locations.push((file.to_owned(), path, text));
        }
    }

    fn finish_scan(&self, _game: &Game, _ex: &mut Extraction) {}

    fn already_checked(&self) -> bool {
        self.prechecked
    }
}

struct NoAssets;

impl AssetIndex for NoAssets {
    fn is_asset(&self, _value: &str) -> bool {
        false
    }
}

impl DataAdapter for Unity {
    fn detect(&self, path: &str) -> Result<Game> {
        super::detect(path)
    }

    fn text_codes(&self) -> &dyn super::TextCodes {
        super::text_codes()
    }

    fn is_translatable(&self, text: &str) -> bool {
        super::is_translatable(text)
    }

    fn can_scan(&self, game: &Game) -> bool {
        game.engine == EngineKind::Unity
    }

    fn check_scan(&self, game: &Game) -> Result<()> {
        ensure!(self.can_scan(game), "Unsupported engine: {}", game.engine);
        lines::read(&game.path).map(drop)
    }

    fn assets(&self, _game: &Game) -> Box<dyn AssetIndex> {
        Box::new(NoAssets)
    }

    fn scan_cfg(&self, game: &Game, cfg: &Settings) -> Result<Box<dyn ScanCfg>> {
        Ok(Box::new(Scan::load(game, cfg)?))
    }

    fn data_files(&self, _game: &Game) -> Vec<String> {
        vec![lines::FILE.to_owned()]
    }

    fn glossary(&self, _game: &Game) -> Vec<String> {
        Vec::new()
    }

    /// Counts the answers. The game gets them when it starts.
    fn apply_file(
        &self,
        _game: &Game,
        _copy: &Path,
        _file: &str,
        edits: FileEdits<'_>,
        cache: &TranslationCache,
        _log: &mut dyn FnMut(&str),
    ) -> Result<(usize, usize, usize)> {
        let answered = edits.locations.iter().filter(|(path, text)| {
            let index = match path.as_slice() {
                [Seg::Idx(index)] => Some(*index),
                [Seg::Key(_)] => None,
                _ => return false,
            };
            lines::answer(cache, index, text).is_some()
        });
        Ok((answered.count(), 0, 0))
    }

    fn save_roots(&self) -> &[&str] {
        &[""]
    }

    fn injected_data_types(&self) -> &[&str] {
        &[]
    }

    fn is_save_path(&self, rel: &Path) -> bool {
        files::is_games(rel)
    }

    fn is_built(&self, rel: &Path, data_base: &Path) -> bool {
        files::is_built(rel, &data_base.to_string_lossy())
    }

    fn save_files(&self, root: &Path) -> Result<Option<Vec<PathBuf>>> {
        files::changed(root).map(Some)
    }

    fn policy_file(&self) -> &str {
        crate::sinks::POLICY_FILE
    }

    fn prepare_copy(&self, copy: &Path, _log: &mut dyn FnMut(&str)) -> Result<()> {
        files::record(copy)
    }
}

#[cfg(test)]
mod tests;
