//! Game folder discovery and translation progress.
//!
//! The folder the player points us at (`~/.steam/.../RPGM_games` on this
//! machine) is a mixed bag: RPG Maker MZ games, MV games, tools, archives, and
//! the `_EN` working copies this tool creates. A GUI that made the user browse
//! for a folder per action would be worse than the CLI, so the whole library is
//! classified once at start-up and that result is what the list shows.
//!
//! Classification never fails: an untranslatable folder gets a reason, not an
//! exception, because one `audacity-win-3.7.7-64bit` among 105 folders is
//! normal and must not be alarming.

mod check;
pub(crate) mod engines;
pub mod scan_summary;

pub use check::check_progress;
#[cfg(test)]
use check::check_progress_with_workers;

use crate::config::Settings;
use crate::detect::{Game, UnsupportedEngine};
use crate::engine::EngineKind;
use crate::workdir;
use rayon::prelude::*;
use std::path::{Path, PathBuf};

pub use crate::config::default_library;

pub fn library_path(cfg: &Settings) -> PathBuf {
    library_paths(cfg).into_iter().next().unwrap_or_default()
}

pub fn library_paths(cfg: &Settings) -> Vec<PathBuf> {
    if let Some(paths) = cfg.paths.library_paths.as_ref() {
        return paths
            .iter()
            .filter_map(serde_json::Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .map(expand_tilde)
            .collect();
    }
    match cfg.paths.library_path.as_deref() {
        Some(path) => vec![expand_tilde(path)],
        None => default_library()
            .iter()
            .map(|path| expand_tilde(path))
            .collect(),
    }
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

/// Where a game stands for the language pair in use.
///
/// Two groups, because the list answers one question: does this game hold any
/// translated text yet. A working copy that is behind the cache is still
/// translated — the next run injects, so there is nothing there for the user to
/// fix by hand, and a third group would only be a colour asking for one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    /// Not an RPG Maker MZ/MV game, or a folder this tool cannot read.
    Unsupported,
    /// No translated content for this pair yet.
    NeedTranslate,
    /// Any translated content at all: a cached string, or a working copy.
    Translated,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Unsupported => "not a game",
            Status::NeedTranslate => "untranslated",
            Status::Translated => "translated",
        }
    }

    pub fn needs_work(self) -> bool {
        self == Status::NeedTranslate
    }
}

#[derive(Clone)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub engine: EngineKind,
    pub title: String,
    pub progress: Option<Progress>,
    pub source: Option<String>,
    pub target: String,
    pub supported: bool,
    /// Why a folder cannot be translated, or what state it is in.
    pub note: String,
    pub status: Status,
    /// The working copy belonging to this game, under the translation directory,
    /// if it has one.
    pub copy: Option<PathBuf>,
    /// True when this folder *is* an old `<name>_EN` copy made beside its game.
    /// Never listed as a game: it is that tool's output, not a purchase.
    pub is_copy: bool,
    /// Translate was pressed on this game for the pair in use: the pair's game
    /// list names it. Only Clear translations takes it away.
    pub started: bool,
    /// When Translate was last pressed, to put the latest game first.
    pub last_started: Option<std::time::SystemTime>,
    /// The game sits in an unpacked `package.nw/` folder.
    pub package_nw: bool,
    pub native_linux: bool,
    /// A Unity game that needs the setting for IL2CPP games.
    pub il2cpp: bool,
}

/// Distinct extracted strings with a usable cached answer for the selected pair.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub total: usize,
    pub translated: usize,
    pub title: Option<String>,
    pub refused: usize,
    /// True when the game's files have not been looked at yet (e.g. a Mono
    /// Unity game before Translate scans its assets).
    pub unscanned: bool,
    pub tokens: crate::connections::TokenEstimate,
    /// Per-section counts (`Screen`, `Menus`, `Story`, `Other`) for the unified bar.
    pub sections: crate::pipeline::Sections,
}

impl Progress {
    pub fn complete(&self) -> bool {
        self.total > 0 && self.total == self.translated
    }

    pub fn percent(&self) -> usize {
        if self.total == 0 {
            return 0;
        }
        // Reserve 100% for completion even when only one line remains.
        (100 * self.translated / self.total).min(if self.complete() { 100 } else { 99 })
    }
}

impl Entry {
    pub fn is_game(&self) -> bool {
        self.supported && !self.is_copy
    }

    /// Belongs under Translated: started for this pair, or already complete
    /// from translations other games share. Partial shared coverage alone
    /// does not count, because common lines would put every game there.
    pub fn in_translated(&self) -> bool {
        self.is_game() && (self.started || self.progress.as_ref().is_some_and(Progress::complete))
    }

    pub fn has_copy(&self) -> bool {
        self.copy.is_some()
    }
}

fn unsupported(
    path: &Path,
    name: String,
    engine: EngineKind,
    note: String,
    is_copy: bool,
) -> Entry {
    Entry {
        path: path.to_path_buf(),
        name,
        engine,
        title: String::new(),
        progress: None,
        source: None,
        target: String::new(),
        supported: false,
        note,
        status: Status::Unsupported,
        copy: None,
        is_copy,
        started: false,
        last_started: None,
        package_nw: false,
        native_linux: false,
        il2cpp: false,
    }
}

/// Classify one folder. `translated` names every game folder the language pair
/// in use already holds cached strings for (`cache::games_seen`); a working copy
/// counts on its own, because injected text is translated content whether or not
/// the marker list has caught up with it yet.
// Detection reads title metadata and locates the web root. Keep that result
// for the refresh worker so it need not traverse the same release twice.
pub type DiscoveredEntry = (Entry, Option<Game>);

fn classify(
    path: &Path,
    translated: &std::collections::HashSet<String>,
    target: &str,
) -> DiscoveredEntry {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());

    if let Some(base) = name.strip_suffix(workdir::SUFFIX) {
        if unity_folder(path) {
            if !base.is_empty() && path.with_file_name(base).is_dir() {
                return (
                    unsupported(
                        path,
                        name,
                        EngineKind::Unity,
                        "Unity folder with an _EN suffix. Choose the original game to play.".into(),
                        false,
                    ),
                    None,
                );
            }
        } else {
            // The old RPG Maker layout put generated copies beside the original.
            return (
                unsupported(
                    path,
                    name,
                    EngineKind::Unknown,
                    "an older working copy — the game it came from is translated on its own row"
                        .into(),
                    true,
                ),
                None,
            );
        }
    }

    match Game::detect(&path.display().to_string()) {
        Ok(g) if crate::engine::data_for(&g).can_scan(&g) => {
            crate::game_store::GameStore::remember_translation_dir(&g);
            let copy = workdir::copy_path_for(&g.path, target);
            let has_copy = workdir::has_target_copy(&copy, &g.path, target);
            let started = translated.contains(&crate::pipeline::folder_name(&g));
            let status = if has_copy || started {
                Status::Translated
            } else {
                Status::NeedTranslate
            };
            let exe = g
                .exe
                .as_deref()
                .map(|e| format!(" · {e}"))
                .unwrap_or_default();
            let note = if has_copy {
                format!("{} · working copy {}{exe}", g.engine, copy.display())
            } else {
                format!("{}{exe}", g.engine)
            };
            (
                Entry {
                    path: g.path.clone(),
                    name,
                    engine: g.engine,
                    title: g.title.clone(),
                    progress: None,
                    source: None,
                    target: target.into(),
                    supported: true,
                    note,
                    status,
                    copy: has_copy.then_some(copy),
                    is_copy: false,
                    started,
                    last_started: scan_summary::started_at(&scan_summary::directory(), &g.path),
                    package_nw: g.data_base.starts_with("package.nw"),
                    native_linux: g.exe.as_deref().is_some_and(|name| {
                        crate::platform::selected_program_is_native(&g.path.join(name))
                    }),
                    il2cpp: g.engine == EngineKind::Unity
                        && crate::engine::unity::is_il2cpp(&g.path),
                },
                Some(g),
            )
        }
        // Say which engine a folder is when its names show it.
        Ok(g) if matches!(g.engine, EngineKind::Unknown) => {
            let (engine, note) = engines::label(path);
            (unsupported(path, name, engine, note, false), None)
        }
        Ok(g) => (
            unsupported(
                path,
                name,
                g.engine,
                format!("engine {} is not supported (MZ, MV and VX Ace)", g.engine),
                false,
            ),
            None,
        ),
        Err(e) => match e.downcast_ref::<UnsupportedEngine>() {
            Some(old) => (
                unsupported(
                    path,
                    name,
                    old.kind,
                    format!("RPG Maker {} — not supported", old.name),
                    false,
                ),
                None,
            ),
            None => (
                unsupported(path, name, EngineKind::Unknown, e.to_string(), false),
                None,
            ),
        },
    }
}

fn unity_folder(path: &Path) -> bool {
    match Game::detect(&path.to_string_lossy()).map(|game| game.engine) {
        Ok(EngineKind::Unity) => true,
        Ok(EngineKind::Unknown) => engines::engine_of(path) == Some(EngineKind::Unity),
        _ => false,
    }
}

pub fn list(cfg: &Settings) -> Vec<Entry> {
    discover_with_fallback(cfg, true)
        .into_iter()
        .map(|(entry, _)| entry)
        .collect()
}

static DISCOVER_CALLS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<PathBuf, usize>>,
> = std::sync::LazyLock::new(Default::default);

/// Number of full-library [`discover`] calls that included `root` (for tests).
#[doc(hidden)]
pub fn discover_calls_for_root(root: &Path) -> usize {
    let key = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    DISCOVER_CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .copied()
        .unwrap_or(0)
}

pub fn discover(cfg: &Settings) -> Vec<DiscoveredEntry> {
    {
        let mut counts = DISCOVER_CALLS.lock().unwrap_or_else(|e| e.into_inner());
        for root in library_paths(cfg) {
            let key = root.canonicalize().unwrap_or(root);
            *counts.entry(key).or_insert(0) += 1;
        }
    }
    discover_with_fallback(cfg, false)
}

/// Classify and mark a single game folder without scanning the rest of the library.
pub fn discover_game(path: &Path, cfg: &Settings, unique_started: bool) -> DiscoveredEntry {
    let tgt = crate::flow::target_language(cfg);
    let (mut entry, game) = classify(path, &Default::default(), &tgt);
    if entry.is_game() {
        match crate::flow::game_source_language(cfg, None, &entry.path) {
            Ok(Some(src)) => {
                entry.source = Some(src.clone());
                match crate::cache::games_seen(&src, &tgt) {
                    Ok(games) if games.matches(&entry.path, unique_started) => {
                        entry.status = Status::Translated;
                        entry.started = true;
                    }
                    Ok(_) => (),
                    Err(e) => entry
                        .note
                        .push_str(&format!(" · could not read translated games: {e}")),
                }
            }
            Ok(None) => entry
                .note
                .push_str(&format!(" · {}", crate::flow::SOURCE_NOT_DETECTED)),
            Err(e) => entry
                .note
                .push_str(&format!(" · could not read source language: {e}")),
        }
    }
    (entry, game)
}

fn discover_with_fallback(cfg: &Settings, fallback_global: bool) -> Vec<DiscoveredEntry> {
    let mut seen = std::collections::HashSet::new();
    let tgt = crate::flow::target_language(cfg);
    let mut games: Vec<_> = library_paths(cfg)
        .iter()
        .flat_map(|root| collect_dir(root, &Default::default(), &tgt))
        .filter(|(entry, game)| {
            let path = if game.is_some() {
                entry.path.clone() // Detection already canonicalized this path.
            } else {
                entry
                    .path
                    .canonicalize()
                    .unwrap_or_else(|_| entry.path.clone())
            };
            seen.insert(path)
        })
        .collect();
    mark_started(&mut games, cfg, &tgt, fallback_global);
    sort_entries(&mut games);
    emit_library_loaded(&games);
    games
}

pub fn list_dir_with_config(root: &Path, cfg: &Settings) -> Vec<Entry> {
    let tgt = crate::flow::target_language(cfg);
    let mut entries = collect_dir(root, &Default::default(), &tgt);
    mark_started(&mut entries, cfg, &tgt, false);
    sort_entries(&mut entries);
    emit_library_loaded(&entries);
    entries.into_iter().map(|(entry, _)| entry).collect()
}

/// A basename-only marker can be assigned only when the library has a
/// single supported path with that name.
pub fn unique_started_name<'a>(game: &Path, entries: impl Iterator<Item = &'a Entry>) -> bool {
    let name = crate::cache::started_name(game);
    !entries
        .filter(|entry| entry.is_game())
        .any(|entry| entry.path != game && crate::cache::started_name(&entry.path) == name)
}

fn mark_started(entries: &mut [DiscoveredEntry], cfg: &Settings, tgt: &str, fallback_global: bool) {
    let mut names = std::collections::HashMap::new();
    for (entry, _) in entries.iter().filter(|(entry, _)| entry.is_game()) {
        *names
            .entry(crate::cache::started_name(&entry.path))
            .or_insert(0) += 1;
    }
    let mut by_source = std::collections::HashMap::new();
    for (entry, _) in entries.iter_mut().filter(|(entry, _)| entry.is_game()) {
        let source = if fallback_global {
            crate::flow::effective_source_language(cfg, None, &entry.path)
        } else {
            crate::flow::game_source_language(cfg, None, &entry.path)
        };
        match source {
            Ok(Some(src)) => {
                entry.source = Some(src.clone());
                let games = by_source
                    .entry(crate::lang::canonical_lang_key(&src))
                    .or_insert_with(|| {
                        let games = crate::cache::games_seen(&src, tgt);
                        if let Err(e) = &games {
                            eprintln!("could not read translated games: {e:#}");
                        }
                        games
                    });
                match games {
                    Ok(games)
                        if games.matches(
                            &entry.path,
                            names[&crate::cache::started_name(&entry.path)] == 1,
                        ) =>
                    {
                        entry.status = Status::Translated;
                        entry.started = true;
                    }
                    Ok(_) => (),
                    Err(e) => entry
                        .note
                        .push_str(&format!(" · could not read translated games: {e}")),
                }
            }
            Ok(None) => entry
                .note
                .push_str(&format!(" · {}", crate::flow::SOURCE_NOT_DETECTED)),
            Err(e) => entry
                .note
                .push_str(&format!(" · could not read source language: {e}")),
        }
    }
}

pub fn list_dir(root: &Path) -> Vec<Entry> {
    list_dir_with_translated(root, &std::collections::HashSet::new(), "English")
}

/// Every immediate subfolder, classified, and the folder itself if it's a game.
///
/// Only an RPG Maker MZ or MV game is reported as a game. Everything else a
/// Steam `common/` folder holds — tools, archives, an old `_EN` copy — is
/// classified with a reason and left out of the list rather than hidden behind a
/// "show folders" toggle nobody asked for.
pub fn list_dir_with_translated(
    root: &Path,
    translated: &std::collections::HashSet<String>,
    target: &str,
) -> Vec<Entry> {
    let entries = collect_dir(root, translated, target);
    emit_library_loaded(&entries);
    entries.into_iter().map(|(entry, _)| entry).collect()
}

fn collect_dir(
    root: &Path,
    translated: &std::collections::HashSet<String>,
    target: &str,
) -> Vec<DiscoveredEntry> {
    collect_dir_inner(root, translated, target, true)
}

fn collect_dir_inner(
    root: &Path,
    translated: &std::collections::HashSet<String>,
    target: &str,
    parallel: bool,
) -> Vec<DiscoveredEntry> {
    let direct = root
        .canonicalize()
        .ok()
        .filter(|selected| !crate::detect::has_copy_marker(selected))
        .map(|selected| (classify(&selected, translated, target), selected))
        .filter(|((entry, _), selected)| entry.is_game() && entry.path == *selected)
        .map(|(direct, _)| direct);
    let rd = match std::fs::read_dir(root) {
        Ok(rd) => rd,
        Err(err) => {
            if crate::activity::session().is_some() {
                crate::activity::problem(
                    None,
                    crate::activity::Severity::Warning,
                    &format!("could not read library folder {}: {err}", root.display()),
                    "showing an empty library",
                );
            }
            return Vec::new();
        }
    };
    let dirs: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| !is_part_of(direct.as_ref(), p))
        .collect();
    let mut out: Vec<DiscoveredEntry> = if parallel && dirs.len() > 1 {
        dirs.into_par_iter()
            .map(|p| classify(&p, translated, target))
            // The other folders of a game are its own.
            .filter(|(entry, _)| direct.is_none() || entry.is_game())
            .collect()
    } else {
        dirs.into_iter()
            .map(|p| classify(&p, translated, target))
            // The other folders of a game are its own.
            .filter(|(entry, _)| direct.is_none() || entry.is_game())
            .collect()
    };
    out.extend(direct);
    sort_entries(&mut out);
    out
}

/// Whether a subfolder holds the game's own files, such as MV's `www`.
fn is_part_of(game: Option<&DiscoveredEntry>, folder: &Path) -> bool {
    let (Some((_, Some(game))), Some(name)) = (game, folder.file_name()) else {
        return false;
    };
    [&game.data_base, &game.js_base]
        .iter()
        .any(|base| Path::new(base).starts_with(name))
}

fn emit_library_loaded(out: &[DiscoveredEntry]) {
    crate::activity::emit(None, || {
        use crate::activity::{ActivityKind, AppEvent};
        let games = out.iter().filter(|(entry, _)| entry.is_game()).count();
        ActivityKind::App(AppEvent::LibraryLoaded {
            games,
            unsupported: out
                .iter()
                .filter(|(entry, _)| !entry.supported && !entry.is_copy)
                .count(),
        })
    });
}

fn sort_entries(out: &mut [DiscoveredEntry]) {
    out.sort_by(|(a, _), (b, _)| {
        b.is_game()
            .cmp(&a.is_game())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

/// Events from a background progress check. Discovery is separate so a
/// caller can present playable games while the check is still running.
pub enum CheckUpdate {
    Count(usize, usize),
    Game(Box<Entry>),
    Error(String),
}

/// Measure the current game's extracted strings and pass the positions on
/// to the caller when the editor needs them.
pub fn measure_and_retain(
    game: &Game,
    cfg: &Settings,
    source: Option<&str>,
    target: &str,
    ctl: &crate::pipeline::Ctl,
    retain: impl FnOnce(crate::extract::Extraction<'_>),
) -> anyhow::Result<Progress> {
    let scan = crate::engine::scan_cfg(cfg, game)?;
    let assets = game.assets();
    let extracted = crate::extract::extract_with_step(
        game,
        scan.as_ref(),
        assets.as_ref(),
        Some(|step: &crate::extract::ExtractStep| {
            anyhow::ensure!(!ctl.cancelled(), "scan cancelled");
            ctl.set_progress(step.done, step.total);
            Ok(())
        }),
    )?;
    anyhow::ensure!(!ctl.cancelled(), "scan cancelled");
    let cache = source
        .map(|source| crate::cache::TranslationCache::for_game(&game.path, source, target))
        .transpose()?;
    let cached = |text: &str| {
        let entry = cache.as_ref()?.get_with_meta(text)?;
        crate::pipeline::assess(Some(entry), text)
            .0
            .then_some(entry.0)
    };
    let locations = cache
        .as_ref()
        .map(|cache| crate::pipeline::assess_game_locations(game, cache, &extracted))
        .transpose()?
        .unwrap_or_default();
    let unscanned = game.engine == EngineKind::Unity
        && !crate::engine::unity::is_il2cpp(&game.path)
        && extracted.unique.is_empty()
        && !crate::engine::unity::has_shipped(&game.path, source, target)?;
    let is_translated = |text: &str| {
        locations
            .get(text)
            .map_or_else(|| cached(text).is_some(), |flags| flags.0)
    };
    let sections = crate::pipeline::sections_from_extraction(&extracted, is_translated);
    let progress = Progress {
        total: extracted.unique.len(),
        translated: extracted
            .unique
            .iter()
            .filter(|text| is_translated(text))
            .count(),
        title: cached(&game.title)
            .filter(|title| *title != game.title)
            .map(str::to_owned),
        refused: extracted.script_refused,
        unscanned,
        tokens: crate::connections::TokenEstimate::for_lines(
            extracted
                .unique
                .iter()
                .filter(|text| cached(text).is_none())
                .map(String::as_str),
            cfg,
        ),
        sections,
    };
    retain(extracted);
    Ok(progress)
}

/// The game a working-copy folder was made from, if it is one.
pub fn original_of(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy().to_string();
    let base = name.strip_suffix(workdir::SUFFIX)?;
    let parent = path.parent()?;
    let cand = parent.join(base);
    (cand.is_dir() && !unity_folder(path)).then_some(cand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn native_launcher_status_is_stored_by_discovery() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::platform::tests::TestDir::new();
        let dir = &root.0;
        std::fs::create_dir(dir.join("js")).unwrap();
        std::fs::create_dir(dir.join("data")).unwrap();
        std::fs::write(dir.join("js/rmmz_core.js"), b"").unwrap();
        std::fs::write(dir.join("Game.desktop"), b"[Desktop Entry]").unwrap();
        let launcher = dir.join("nw");
        std::fs::write(&launcher, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (entry, _) = classify(dir, &std::collections::HashSet::new(), "English");
        std::fs::remove_file(launcher).unwrap();
        assert!(entry.native_linux);
    }

    #[test]
    fn the_default_library_is_a_path_of_this_platform() {
        let defaults = crate::config::defaults();
        let listed = defaults.paths.library_paths.unwrap();
        #[cfg(target_os = "linux")]
        assert_eq!(
            listed,
            vec![serde_json::json!(
                "~/.steam/steam/steamapps/common/RPGM_games"
            )]
        );
        // The test prefix has no Steam: no default, not the Linux path.
        #[cfg(target_os = "windows")]
        assert!(listed.is_empty(), "{listed:?}");
        // Without either key the same default applies.
        assert_eq!(
            library_paths(&Settings::default()),
            listed
                .iter()
                .map(|path| expand_tilde(path.as_str().unwrap()))
                .collect::<Vec<_>>()
        );
    }

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rpgt-lib-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mz_game(dir: &Path, name: &str) -> PathBuf {
        let g = dir.join(name);
        std::fs::create_dir_all(g.join("www/data")).unwrap();
        std::fs::create_dir_all(g.join("www/js")).unwrap();
        std::fs::write(g.join("www/data/System.json"), "{}").unwrap();
        std::fs::write(g.join("www/js/rmmz_objects.js"), "//").unwrap();
        g
    }

    /// A working copy the way inject leaves it: a full tree plus the stamp.
    fn mz_copy(dir: &Path, name: &str) -> PathBuf {
        let c = mz_game(dir, name);
        std::fs::write(c.join("www/js/plugins.js"), "// stamped").unwrap();
        c
    }

    /// A Steam `common/` folder is a mixed bag, and only the games may be
    /// offered as games: a tool folder must not look translatable, and neither
    /// must the `<name>_EN` copy this tool used to leave beside a game.
    #[test]
    fn only_rpg_maker_games_are_listed() {
        let dir = tmp("list");
        mz_game(&dir, "MyGame");
        mz_copy(&dir, "MyGame_EN");
        std::fs::create_dir_all(dir.join("audacity-3.7")).unwrap();
        let entries = list_dir(&dir);
        let games: Vec<&str> = entries
            .iter()
            .filter(|e| e.is_game())
            .map(|e| e.name.as_str())
            .collect();
        assert_eq!(games, vec!["MyGame"], "one game, no folders beside it");
        let copy = entries.iter().find(|e| e.name == "MyGame_EN").unwrap();
        assert!(copy.is_copy && !copy.is_game());
        assert!(copy.note.contains("older working copy"));
        let tool = entries.iter().find(|e| e.name == "audacity-3.7").unwrap();
        assert!(!tool.is_game() && tool.status == Status::Unsupported);
        // Games sort before the folders that are not games.
        assert!(entries[0].is_game());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unity_play_leaves_the_en_sibling_and_lists_it_as_a_separate_folder() {
        let home = crate::runtime::tests::TestHome::new();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "library::tests::unity_en_sibling_child",
            ])
            .env("RPGMRT_HOME", home.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{stderr}"
        );
    }

    #[test]
    #[ignore = "runs as a child with an isolated app home"]
    fn unity_en_sibling_child() {
        let library = crate::config::app_dir().join("library");
        let original = library.join("Example");
        let sibling = library.join("Example_EN");
        let english_edition = library.join("EnglishEdition_EN");
        const ASSETS: [&str; 2] = ["Game_Data/resources.assets", "Game_Data/level0"];
        for (folder, payload) in [
            (&original, b"original"),
            (&sibling, b"modified"),
            (&english_edition, b"original"),
        ] {
            std::fs::create_dir_all(folder.join("Game_Data/Managed")).unwrap();
            std::fs::write(folder.join("Game_Data/globalgamemanagers"), "2022.3.62f2").unwrap();
            std::fs::write(folder.join("Game_Data/Managed/a.dll"), b"MZ").unwrap();
            std::fs::write(folder.join("UnityPlayer.dll"), b"MZ").unwrap();
            std::fs::write(
                folder.join("Game.exe"),
                include_bytes!("../../../tests/fixtures/windows_program.bin"),
            )
            .unwrap();
            for file in ASSETS {
                std::fs::write(folder.join(file), payload).unwrap();
            }
        }

        let copy = crate::runner::select_launch_copy(
            original.to_str().unwrap(),
            None,
            "English",
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(copy, workdir::copy_path_for(&original, "English"));
        for file in ASSETS {
            assert_eq!(std::fs::read(copy.join(file)).unwrap(), b"original");
            assert_eq!(std::fs::read(original.join(file)).unwrap(), b"original");
            assert_eq!(std::fs::read(sibling.join(file)).unwrap(), b"modified");
        }
        assert!(!sibling.join(workdir::SOURCE_MARKER).exists());
        let rows = list_dir(&library);
        let game = rows.iter().find(|row| row.name == "Example").unwrap();
        assert!(game.is_game());
        assert_eq!(game.copy.as_deref(), Some(copy.as_path()));
        let other = rows.iter().find(|row| row.name == "Example_EN").unwrap();
        assert_eq!(other.engine, EngineKind::Unity);
        assert!(!other.is_copy && !other.is_game() && other.copy.is_none());
        assert_eq!(original_of(&sibling), None);
        let edition = rows
            .iter()
            .find(|row| row.name == "EnglishEdition_EN")
            .unwrap();
        assert!(edition.is_game() && !edition.is_copy);
        let edition_copy = crate::runner::select_launch_copy(
            english_edition.to_str().unwrap(),
            None,
            "English",
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(
            workdir::source_of(&edition_copy).as_deref(),
            english_edition.canonicalize().unwrap().to_str()
        );
    }

    /// The grouping rule: one cached string for the pair in use is enough. A game
    /// does not have to have been finished to belong under Translated, and a
    /// working copy counts the same way — both are translated content.
    #[test]
    fn any_cached_translation_groups_a_game_as_translated() {
        let dir = tmp("group");
        mz_game(&dir, "HalfDone");
        mz_game(&dir, "Untouched");
        let seen: std::collections::HashSet<String> =
            ["HalfDone".to_string()].into_iter().collect();
        let entries = list_dir_with_translated(&dir, &seen, "English");
        assert_eq!(
            entries
                .iter()
                .find(|e| e.name == "HalfDone")
                .unwrap()
                .status,
            Status::Translated
        );
        let untouched = entries.iter().find(|e| e.name == "Untouched").unwrap();
        assert_eq!(untouched.status, Status::NeedTranslate);
        assert!(untouched.status.needs_work());
        assert_eq!(untouched.copy, None, "no copy exists yet");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Translated holds every started game, whatever its progress, and
    /// complete games. Partial coverage from other games' shared lines alone
    /// does not move a game there. Clearing the pair empties the game list,
    /// which is all it takes to move a game back.
    #[test]
    fn started_and_complete_games_are_translated() {
        let dir = tmp("started");
        for name in ["Zero", "Partial", "Done", "Shared", "Untouched"] {
            mz_game(&dir, name);
        }
        let seen: std::collections::HashSet<String> = ["Zero", "Partial", "Done"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let progress = |translated| Progress {
            total: 10,
            translated,
            ..Progress::default()
        };
        let mut entries = list_dir_with_translated(&dir, &seen, "English");
        for entry in &mut entries {
            entry.progress = match entry.name.as_str() {
                "Zero" => Some(progress(0)),
                "Partial" => Some(progress(6)),
                "Done" => Some(progress(10)),
                "Shared" => Some(progress(3)),
                _ => None,
            };
        }
        let translated = |entries: &[Entry]| -> Vec<String> {
            entries
                .iter()
                .filter(|entry| entry.in_translated())
                .map(|entry| entry.name.clone())
                .collect()
        };
        assert_eq!(translated(&entries), ["Done", "Partial", "Zero"]);
        let zero = entries.iter().find(|entry| entry.name == "Zero").unwrap();
        assert!(zero.started && zero.progress.as_ref().unwrap().translated == 0);

        // Cleared: the pair's game list is gone, and with it the cache.
        let mut cleared = list_dir_with_translated(&dir, &Default::default(), "English");
        for entry in &mut cleared {
            entry.progress = Some(progress(0));
        }
        assert!(translated(&cleared).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// An unpacked `package.nw/` folder holds the game, the way
    /// `www/` does for MV, and the row says so.
    #[test]
    fn a_package_nw_game_is_a_game() {
        let dir = tmp("package-nw");
        let game = dir.join("Packaged");
        std::fs::create_dir_all(game.join("package.nw/data")).unwrap();
        std::fs::create_dir_all(game.join("package.nw/js")).unwrap();
        std::fs::write(game.join("package.nw/data/System.json"), "{}").unwrap();
        std::fs::write(game.join("package.nw/js/rmmz_core.js"), "//").unwrap();
        std::fs::write(
            game.join("Game.exe"),
            include_bytes!("../../../tests/fixtures/windows_program.bin"),
        )
        .unwrap();
        let entries = list_dir(&dir);
        assert!(
            entries[0].is_game() && entries[0].package_nw,
            "{}",
            entries[0].note
        );
        assert_eq!(entries[0].engine, EngineKind::Mz);
        assert_eq!(
            entries[0].path,
            game.canonicalize().unwrap(),
            "the release is the root"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn copy_points_back_at_its_original() {
        let dir = tmp("original");
        let game = mz_game(&dir, "CopyGame");
        let copy = dir.join("CopyGame_EN");
        std::fs::create_dir_all(&copy).unwrap();
        assert_eq!(original_of(&copy), Some(game));
        assert_eq!(original_of(&dir.join("CopyGame")), None);
        assert_eq!(original_of(&dir.join("Somewhere")), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tilde_is_home() {
        if let Some(home) = dirs::home_dir() {
            assert_eq!(expand_tilde("~/x/y"), home.join("x/y"));
        }
        assert_eq!(expand_tilde("/abs/path"), PathBuf::from("/abs/path"));
    }

    #[test]
    fn discover_and_check_progress_match_between_serial_and_parallel() {
        let dir = tmp("par-lib");
        for i in 1..=8 {
            let g = mz_game(&dir, &format!("Game{i:02}"));
            std::fs::write(
                g.join("www/data/System.json"),
                format!(
                    r#"{{"gameTitle":"Title {i}","currencyUnit":"G","terms":{{"basic":["HP","MP"]}}}}"#
                ),
            )
            .unwrap();
            let mut lines = Vec::new();
            for j in 0..i {
                lines.push(serde_json::json!({"code": 401, "indent": 0, "parameters": [format!("Dialogue {i}-{j}")]}));
            }
            lines.push(serde_json::json!({"code": 0, "indent": 0, "parameters": []}));
            std::fs::write(
                g.join("www/data/CommonEvents.json"),
                serde_json::to_string(
                    &serde_json::json!([null, {"id": 1, "name": "CE", "list": lines}]),
                )
                .unwrap(),
            )
            .unwrap();
        }
        mz_copy(&dir, "Game01_EN");
        std::fs::create_dir_all(dir.join("NotAGame")).unwrap();
        std::fs::create_dir_all(dir.join("UnknownApp")).unwrap();
        std::fs::write(dir.join("UnknownApp/app.exe"), b"MZ").unwrap();

        let empty = std::collections::HashSet::new();
        let serial_entries = collect_dir_inner(&dir, &empty, "English", false);
        let parallel_entries = collect_dir_inner(&dir, &empty, "English", true);

        let proj = |list: &[DiscoveredEntry]| -> Vec<_> {
            list.iter()
                .map(|(e, g)| {
                    (
                        (
                            e.path.clone(),
                            e.name.clone(),
                            e.engine,
                            e.title.clone(),
                            e.supported,
                            e.note.clone(),
                            e.status,
                        ),
                        (
                            e.copy.clone(),
                            e.is_copy,
                            e.started,
                            e.package_nw,
                            e.native_linux,
                            e.il2cpp,
                            g.is_some(),
                        ),
                    )
                })
                .collect()
        };
        assert_eq!(proj(&serial_entries), proj(&parallel_entries));

        let cfg = Settings::default();
        let run_check = |workers: usize| {
            let entries = collect_dir_inner(&dir, &empty, "English", workers > 1);
            let ctl = crate::pipeline::Ctl::default();
            let mut games = std::collections::BTreeMap::new();
            let mut last_count = (0, 0);
            let mut errors = Vec::new();
            check_progress_with_workers(entries, &cfg, &ctl, workers, |u| match u {
                CheckUpdate::Count(d, t) => last_count = (d, t),
                CheckUpdate::Game(entry) => {
                    if let Some(p) = entry.progress {
                        games.insert(
                            entry.name,
                            (p.total, p.translated, p.refused, p.title, p.unscanned),
                        );
                    }
                }
                CheckUpdate::Error(e) => errors.push(e),
            });
            (games, last_count, errors)
        };

        let clear_summaries = |entries: &[DiscoveredEntry]| {
            let root = scan_summary::directory();
            for (e, g) in entries {
                if g.is_some() {
                    if let Ok(key) = crate::cache::game_key(&e.path) {
                        let _ =
                            std::fs::remove_file(crate::game_store::scan_summary_path(&root, &key));
                    }
                }
            }
        };

        clear_summaries(&serial_entries);
        let (serial_prog, serial_count, serial_errs) = run_check(1);
        clear_summaries(&serial_entries);
        let (parallel_cold_prog, parallel_cold_count, parallel_cold_errs) = run_check(4);
        let (parallel_warm_prog, parallel_warm_count, parallel_warm_errs) = run_check(4);
        assert!(serial_errs.is_empty(), "{serial_errs:?}");
        assert!(parallel_cold_errs.is_empty(), "{parallel_cold_errs:?}");
        assert!(parallel_warm_errs.is_empty(), "{parallel_warm_errs:?}");
        assert_eq!(serial_count, (8, 8));
        assert_eq!(parallel_cold_count, (8, 8));
        assert_eq!(parallel_warm_count, (8, 8));
        assert_eq!(serial_prog, parallel_cold_prog);
        assert_eq!(serial_prog, parallel_warm_prog);
        assert_eq!(serial_prog.len(), 8);
        clear_summaries(&serial_entries);

        // Cancellation stops parallel check_progress immediately.
        let cancelled = crate::pipeline::Ctl::default();
        cancelled.cancel_trigger()();
        let mut updates = 0usize;
        check_progress_with_workers(parallel_entries, &cfg, &cancelled, 4, |u| {
            if matches!(u, CheckUpdate::Game(_)) {
                updates += 1;
            }
        });
        assert_eq!(updates, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
