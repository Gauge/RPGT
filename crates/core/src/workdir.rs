//! The working copy: `<translation dir>/games/<game>.<target>`, and the only writer of it.
//!
//! Two rules dominate everything here.
//!
//! 1. **The original is never written.** Every write path is derived from
//!    `copy_path_for()`, and the guards below refuse to hand back anything that is
//!    not a folder under `<app dir>/games`, or that resolves to the original — a
//!    mistake here would destroy a purchase, not a scratch file. The copy used to
//!    sit beside the game as `<name>_EN`, which parked a writable clone inside
//!    the folder a purchase lives in, made a Steam library scan show one game
//!    twice, and left every game folder holding a second multi-gigabyte tree.
//! 2. **Patch from the original, write into the copy.** The extraction that
//!    produced the JSON paths is read from the untouched original, so
//!    re-applying the cache repairs a half-patched copy instead of stacking
//!    translations on top of each other.
//!
//! Rewritten files use a serializer that mimics the engine's own JSON style
//! (1-space indent, raw non-ASCII), because the game parses these at runtime
//! and people diff them.

use crate::cache::TranslationCache;
use crate::config;
use crate::detect::Game;
use crate::engine::{DataAdapter, EngineKind, FileEdits};
use crate::extract::{Extraction, ScriptLit, Seg};
use crate::lang::canonical_lang_key;
use crate::platform::browser;
use crate::rpgmaker::text_key;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{fs, io};

mod thin;
mod unicode_names;
mod unity_update;
pub(crate) use unity_update::loader_build as unity_loader_build;

pub use thin::{info as copy_info, recorded_layout, CopyInfo, Layout};

pub(crate) use thin::forget_linked;
pub(crate) use thin::report_after_session as report_links_after_session;
use thin::Plan as CopyPlan;

/// The suffix a working copy folder carried while it still sat beside its game.
/// Only two things still care: recognising an old copy, and moving it.
pub const SUFFIX: &str = "_EN";
pub const PREPARING_COPY: &str = "preparing the working copy";

/// Written inside every copy: the folder it was made from, so a name collision
/// between two libraries cannot silently aim a rebuild at the wrong game.
pub use crate::game_store::SOURCE_MARKER;

use crate::game_store::BACKUP_DIR as SAVE_BACKUPS;
use crate::game_store::REBUILD_PREFIX;
const REBUILD_JOURNAL_VERSION: u32 = 1;
const RETAINED_PATHS: &[&str] = &[".proton", SAVE_BACKUPS];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CopyMode {
    Existing,
    Reuse,
    Rebuild,
    ReplaceSaves,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RebuildMode {
    Refresh,
    KeepSaves,
    ReplaceSaves,
}

/// Where working copies live, one folder per game and target language.
pub fn copies_dir() -> PathBuf {
    config::app_dir().join("games")
}

/// The folder name a copy takes. Filesystem-hostile characters become `_`
/// because this is also the name a player sees when they go looking for the game.
fn copy_name(path: &Path) -> String {
    let raw = path.to_string_lossy().trim_end_matches('/').to_string();
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(&raw).to_string();
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches(|c| c == '.' || c == '_').to_string();
    if cleaned.is_empty() {
        "game".into()
    } else {
        cleaned
    }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let ca = a.canonicalize().unwrap_or_else(|_| a.to_path_buf());
    let cb = b.canonicalize().unwrap_or_else(|_| b.to_path_buf());
    ca == cb
}

pub use crate::game_store::source_of;
pub(crate) use crate::game_store::{read_source, record_source};

/// The working copy for the configured target.
pub fn workdir_path(g: &Game) -> PathBuf {
    copy_path_for(
        &g.path,
        &crate::flow::target_language(&config::load_config()),
    )
}

/// The working copy for a game folder and target language.
pub fn copy_path_for(original: &Path, target: &str) -> PathBuf {
    copy_path_in(&copies_dir(), original, Some(&canonical_lang_key(target)))
}

pub fn has_target_copy(copy: &Path, original: &Path, target: &str) -> bool {
    fs::symlink_metadata(copy).is_ok_and(|m| m.is_dir())
        && target_copy_matches(copy, original, &canonical_lang_key(target)).unwrap_or(false)
}

fn target_copy_matches(copy: &Path, original: &Path, key: &str) -> Result<bool> {
    Ok(read_source(copy)?
        .is_some_and(|s| same_path(&s.original, original) && s.target.as_deref() == Some(key)))
}

/// Markers decide ownership. Keep using an owned suffixed copy if the other
/// game that originally occupied the unsuffixed name is removed.
fn copy_path_in(copies: &Path, original: &Path, target: Option<&str>) -> PathBuf {
    let original = original
        .canonicalize()
        .unwrap_or_else(|_| original.to_path_buf());
    let name = copy_name(&original);
    let ending = target.map(|key| format!(".{key}")).unwrap_or_default();
    let hash = text_key(&original.to_string_lossy());
    let base = copies.join(format!("{name}{ending}"));
    let suffixed = copies.join(format!("{name}-{}{ending}", &hash[..6]));
    if read_source(&suffixed).is_ok_and(|s| {
        s.is_some_and(|s| {
            same_path(&s.original, &original) && (target.is_none() || s.target.as_deref() == target)
        })
    }) || read_source(&base).is_ok_and(|s| s.is_some_and(|s| !same_path(&s.original, &original)))
    {
        suffixed
    } else {
        base
    }
}

/// Where this game's copy used to be made: beside the original.
pub fn legacy_workdir_path(g: &Game) -> PathBuf {
    let s = g.path.to_string_lossy().trim_end_matches('/').to_string();
    PathBuf::from(s + SUFFIX)
}

fn migrate_legacy(
    g: &Game,
    old: &Path,
    wd: &Path,
    original: &Path,
    target: &str,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let beside = legacy_workdir_path(g);
    let in_app = directory_at(old)?;
    // RPGT's beside-game layout predates Unity support.
    let beside_exists = g.engine != EngineKind::Unity && directory_at(&beside)?;
    if in_app && beside_exists {
        return Err(anyhow!(
            "cannot adopt both {} and {}; both copies have been kept",
            old.display(),
            beside.display()
        ));
    }
    let source = if in_app {
        let Some(source) = read_source(old)? else {
            return Err(anyhow!("cannot adopt {} without a working-copy marker; preserve it and verify its origin before retrying", old.display()));
        };
        if !same_path(&source.original, original) {
            return Err(anyhow!(
                "cannot adopt {} because its marker names another game",
                old.display()
            ));
        }
        if source.target.as_deref().is_some_and(|key| key != target) {
            return Ok(()); // An interrupted adoption already assigned this copy.
        }
        old
    } else if beside_exists {
        if read_source(&beside)?.is_some_and(|s| {
            !same_path(&s.original, original)
                || s.target.as_deref().is_some_and(|key| key != target)
        }) {
            return Err(anyhow!(
                "cannot adopt {} because its marker names a different game or target",
                beside.display()
            ));
        }
        &beside
    } else {
        return Ok(());
    };

    if metadata_at(wd)?.is_some() {
        return Err(anyhow!(
            "cannot adopt {} because {} already exists; both copies have been kept",
            source.display(),
            wd.display()
        ));
    }
    save_paths(crate::engine::data_for(g), source)?;
    #[cfg(target_os = "linux")]
    let _lease = in_app
        .then(|| crate::platform::reserve_play(source))
        .transpose()?;
    #[cfg(target_os = "windows")]
    let _lease = in_app
        .then(|| crate::platform::windows::reserve_rebuild(source))
        .transpose()?;
    if in_app {
        // Record the assignment first, so an interrupted rename can be retried
        // for the same target even if the user's configuration changes.
        record_source(source, original, target)?;
        move_path(source, wd)?;
    } else {
        // The old copy is outside our data directory. Move it before writing
        // the marker, and restore its location if recording the target fails.
        move_path(source, wd)?;
        if let Err(error) = record_source(wd, original, target) {
            move_path(wd, source).with_context(|| {
                format!("{error:#}; could not return the older copy to its former location")
            })?;
            return Err(error);
        }
    }
    log(&format!(
        "moved the existing working copy {} → {}",
        source.display(),
        wd.display()
    ));
    Ok(())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    same_path(a, b)
}

/// The guard that used to read "the path must end `_EN`" now reads "the path is
/// a folder inside the copies directory, and is not, and does not contain, the
/// original". Same purpose — a wrong path here deletes a purchase — new shape,
/// because a suffix proves nothing about where a write lands once the copy has
/// moved out of the game's own folder.
pub(crate) fn guard_copy(wd: &Path, original: &Path) -> Result<()> {
    guard_copy_in(wd, original, &copies_dir())?;
    anyhow::ensure!(
        directory_at(wd)?,
        "working copy does not exist: {}",
        wd.display()
    );
    Ok(())
}

/// The guards, with the copies folder named rather than read from the app dir:
/// the checks that keep this tool off a person's purchase have to be testable
/// without pointing the whole binary at a temporary home, and a guard nobody can
/// test is a guard that quietly gets relaxed.
fn guard_copy_in(wd: &Path, original: &Path, copies: &Path) -> Result<()> {
    if same_dir(wd, original) {
        return Err(anyhow!("refusing to overwrite the original game folder"));
    }
    let parent = wd
        .parent()
        .ok_or_else(|| anyhow!("working copy has no parent folder: {}", wd.display()))?;
    if !same_dir(parent, copies) {
        return Err(anyhow!(
            "refusing to write outside {}: {}",
            copies.display(),
            wd.display()
        ));
    }
    if fs::symlink_metadata(wd).is_ok_and(|m| crate::platform::is_link(&m)) {
        return Err(anyhow!("working copy is a symbolic link: {}", wd.display()));
    }
    let resolved = wd.canonicalize().unwrap_or_else(|_| wd.to_path_buf());
    let original_resolved = original
        .canonicalize()
        .unwrap_or_else(|_| original.to_path_buf());
    if original_resolved.starts_with(&resolved) || resolved.starts_with(&original_resolved) {
        return Err(anyhow!(
            "refusing to write to a working copy that overlaps the original game: {}",
            wd.display()
        ));
    }
    if directory_at(wd)? {
        let owner = read_source(wd)?
            .with_context(|| format!("working copy has no source marker: {}", wd.display()))?
            .original;
        browser::managed_profile_exists(wd)?;
        save_directory_at(&wd.join(".proton"))?;
        if !same_path(&owner, original) {
            return Err(anyhow!(
                "{} was made from {}, not from this game — nothing is written there",
                wd.display(),
                owner.display()
            ));
        }
    }
    Ok(())
}

/// Resolve, create or rebuild the selected target's copy. A copy from before
/// target folders existed belongs to the configured target on its first use.
pub fn prepare_with_mode(
    g: &Game,
    target: &str,
    configured_target: &str,
    mode: CopyMode,
    log: &mut dyn FnMut(&str),
) -> Result<PathBuf> {
    let wd = prepare(g, target, configured_target, mode, log).inspect_err(|error| {
        crate::activity::game_problem(g, error, "stopping working copy preparation")
    })?;
    crate::engine::mvmz::retired_patches::remove_logged(g, &wd, log);
    Ok(wd)
}

fn prepare(
    g: &Game,
    target: &str,
    configured_target: &str,
    mode: CopyMode,
    log: &mut dyn FnMut(&str),
) -> Result<PathBuf> {
    let engine = crate::engine::data_for(g);
    let plan = CopyPlan::for_game(g);
    let target_key = canonical_lang_key(target);
    let key = target_key.as_str();
    let original = g
        .path
        .canonicalize()
        .with_context(|| format!("game folder not found: {}", g.path.display()))?;
    let copies = copies_dir();
    let resolved_copies = copies
        .ancestors()
        .find_map(|ancestor| {
            let canonical = ancestor.canonicalize().ok()?;
            let suffix = copies.strip_prefix(ancestor).ok()?;
            Some(canonical.join(suffix))
        })
        .unwrap_or_else(|| copies.clone());
    if resolved_copies.starts_with(&original) {
        return Err(anyhow!("the copies directory is inside the original game"));
    }
    fs::create_dir_all(&copies)?;
    // A legacy folder name can coincide with another game's new path. Serialize
    // path selection, migration and recovery across all games.
    let lock_path = crate::game_store::copy_path(&copies, crate::game_store::PREPARE_LOCK);
    let _lock = config::lock_file(&lock_path)?;

    let wd = copy_path_in(&copies, &original, Some(key));
    guard_copy_in(&wd, &original, &copies)?;
    recover_rebuild(engine, &copies, &wd, &original, Some(key), log)?;
    let old = copy_path_in(&copies, &original, None);
    if key == canonical_lang_key(configured_target)
        || read_source(&old)?.is_some_and(|s| s.target.as_deref() == Some(key))
    {
        guard_copy_in(&old, &original, &copies)?;
        recover_rebuild(engine, &copies, &old, &original, None, log)?;
        if plan.unity && directory_at(&old)? {
            unity_update::Build::read(&original)
                .context("Working copy kept. Check the original game and try Play again.")?;
        }
        migrate_legacy(g, &old, &wd, &original, key, log)?;
    }

    if directory_at(&wd)? {
        if !target_copy_matches(&wd, &original, key)? {
            return Err(anyhow!("cannot verify the original and target of {}; preserve the folder and inspect its working-copy marker", wd.display()));
        }
        match mode {
            CopyMode::Rebuild | CopyMode::ReplaceSaves => {
                let mode = if mode == CopyMode::ReplaceSaves {
                    RebuildMode::ReplaceSaves
                } else {
                    RebuildMode::KeepSaves
                };
                rebuild(engine, &plan, &original, &wd, &copies, key, mode, log)?;
                use crate::activity::{self, ActivityKind, AppEvent};
                if activity::session().is_some() {
                    activity::emit(Some(&g.into()), || {
                        ActivityKind::App(AppEvent::WorkingCopyRebuilt { path: wd.clone() })
                    });
                }
            }
            CopyMode::Existing | CopyMode::Reuse => {
                save_paths(engine, &wd).context("could not inspect the working copy's saves")?;
            }
        }
    } else if mode == CopyMode::Existing {
        return Err(anyhow!(
            "no working copy at {} — run `rpgt inject {:?} --target {:?}` first",
            wd.display(),
            g.path,
            target
        ));
    } else {
        log(&format!(
            "Creating working copy (original files stay untouched): {}",
            wd.display()
        ));
        save_paths(engine, &original)?;
        let nw_storage = browser::uses_nw(&original)?;
        let browser_seed = browser::find_original(&original, log)?;
        let staging = copies.join(format!(
            ".rpgmrt-create-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir(&staging)?;
        let stage = staging.join("next");
        let outcome = (|| {
            let unity = plan
                .unity
                .then(|| unity_update::Build::read(&original))
                .transpose()?;
            copy_tree(&plan, &original, &stage, log)?;
            engine.prepare_copy(&stage, log)?;
            if nw_storage {
                browser::initialize(&stage, browser_seed.as_ref())?;
            }
            strip_injection_artifacts(&stage, log);
            strip_translation_files(g, &stage)?;
            if let Some(unity) = unity {
                unity.record(&original, &stage)?;
            }
            record_source(&stage, &original, key)?;
            move_path(&stage, &wd)
        })();
        if let Err(error) = outcome {
            match fs::remove_dir_all(&staging) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(error).context(format!(
                        "could not remove incomplete copy {}: {e}",
                        stage.display()
                    ))
                }
            }
            return Err(error);
        }
        fs::remove_dir(&staging)?;
        use crate::activity::{self, ActivityKind, AppEvent};
        if activity::session().is_some() {
            activity::emit(Some(&g.into()), || {
                ActivityKind::App(AppEvent::WorkingCopyCreated { path: wd.clone() })
            });
        }
    }
    alias_unicode_names(g, &wd, &original, log)?;
    if plan.unity && matches!(mode, CopyMode::Rebuild | CopyMode::ReplaceSaves) {
        crate::engine::unity::failures::LoaderBuild::clear(&original).context(
            "The working copy was rebuilt, but RPGT could not reset its translation startup status",
        )?;
    }
    Ok(wd)
}

/// Play can be called with a copy directly, so check it at the launch
/// boundary as well as copies resolved from a Library entry.
pub(crate) fn refresh_unity_for_play(
    wd: &Path,
    log: &mut dyn FnMut(&str),
) -> Result<(PathBuf, bool)> {
    let Some(source) = read_source(wd)? else {
        return Ok((wd.to_owned(), false));
    };
    if !is_unity_copy(wd)? {
        return Ok((wd.to_owned(), false));
    }
    let copies = copies_dir();
    let _lock = config::lock_file(&copies.join(crate::game_store::PREPARE_LOCK))?;
    guard_copy(wd, &source.original)?;
    let mut working = wd.to_owned();
    let mut recovery_failed = false;
    let refresh = (|| {
        let build = unity_update::Build::read(&source.original)?;
        build.check_player(wd)?;
        if build.current(wd)? {
            return Ok(());
        }
        let game = crate::engine::unity::detect(&source.original)
            .context("The original Unity game is unavailable")?;
        let engine = crate::engine::data_for(&game);
        let target = if let Some(target) = &source.target {
            target.clone()
        } else {
            let original = &source.original;
            let old = copy_path_in(&copies, original, None);
            anyhow::ensure!(
                same_path(wd, &old),
                "The older working copy needs to be selected from the Library"
            );
            let target = canonical_lang_key(&crate::flow::target_language(&config::load_config()));
            let next = copy_path_in(&copies, original, Some(&target));
            guard_copy_in(&next, original, &copies)?;
            recover_rebuild(engine, &copies, &next, original, Some(&target), log)?;
            migrate_legacy(&game, &old, &next, original, &target, log)?;
            working = next;
            target
        };
        let recover = |log: &mut dyn FnMut(&str)| {
            recover_rebuild(
                engine,
                &copies,
                &working,
                &source.original,
                Some(&target),
                log,
            )
        };
        recover(log).inspect_err(|_| recovery_failed = true)?;
        log("The Unity working copy needs to be updated.");
        if let Err(error) = rebuild(
            engine,
            &CopyPlan::for_game(&game),
            &source.original,
            &working,
            &copies,
            &target,
            RebuildMode::Refresh,
            log,
        ) {
            recover(log).inspect_err(|_| recovery_failed = true)
                .with_context(|| format!("Could not recover the previous Unity version after a failed rebuild: {error:#}"))?;
            return Err(error).context("The rebuild failed");
        }
        Ok(())
    })();
    if let Err(error) = refresh {
        if recovery_failed {
            return Err(error);
        }
        guard_copy(&working, &source.original).with_context(|| format!("{error:#}"))?;
        unity_update::Build::read(&working).with_context(|| format!("{error:#}"))?;
        crate::engine::unity::detect(&working)
            .with_context(|| format!("{error:#}. The previous Unity version cannot start."))?;
        log(&format!(
            "Playing the previous Unity version ({}).",
            error.to_string().trim_end_matches('.')
        ));
        return Ok((working, false));
    }
    Ok((working, true))
}

pub(crate) fn unity_build_is_current(original: &Path, copy: &Path) -> bool {
    unity_update::Build::read(original)
        .and_then(|build| build.current(copy))
        .unwrap_or(false)
}

pub(crate) fn is_unity_copy(path: &Path) -> Result<bool> {
    Ok(path.join(unity_update::FILE).try_exists()?
        || path.join(crate::game_store::UNITY_FILES).try_exists()?
        || rpgt_unity::detect(path).is_ok())
}

/// Give every asset name in the copy both Unicode forms (see `unicode_names`).
/// Runs on every prepare, on every launch of an existing copy, and on the
/// disposable diagnostics copy, so every copy a game starts from has them.
/// `original` must be the untouched game the copy mirrors: it decides which
/// names are the release's own.
pub(crate) fn alias_unicode_names(
    g: &Game,
    wd: &Path,
    original: &Path,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let web_root = Path::new(&g.data_base).parent().unwrap_or(Path::new(""));
    let added = unicode_names::alias(wd, original, web_root)
        .context("could not give the copy's asset names both Unicode forms")?;
    if added == 0 {
        return Ok(());
    }
    log(&format!(
        "  made {added} file name(s) available in both Unicode forms"
    ));
    use crate::activity::{self, ActivityKind, AppEvent};
    if activity::session().is_some() {
        activity::emit(Some(&g.into()), || {
            ActivityKind::App(AppEvent::UnicodeNamesAliased { names: added })
        });
    }
    Ok(())
}

/// The launch-time pass for a copy that may not have gone through prepare
/// (an explicit copy path, an explorer input). Skipped when the original is
/// not reachable, because the original decides which names are aliases.
pub(crate) fn alias_launch_copy(
    wd: &Path,
    original: &Path,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    if !original.is_dir() {
        return Ok(());
    }
    let g = Game::detect(&original.to_string_lossy())?;
    alias_unicode_names(&g, wd, &g.path, log)
}

/// Probe without following a symlink, and distinguish absent from inaccessible.
fn metadata_at(path: &Path) -> Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("could not inspect {}", path.display())),
    }
}

fn directory_at(path: &Path) -> Result<bool> {
    match metadata_at(path)? {
        Some(m) if m.is_dir() => Ok(true),
        None => Ok(false),
        _ => Err(anyhow!("expected a real directory at {}", path.display())),
    }
}

fn linked_save_error(path: &Path) -> anyhow::Error {
    anyhow!(
        "{} is a link to another location. RPGT cannot copy or rebuild a game with linked save \
         storage because the game could write outside the working copy. First back up the saves. \
         Then use a real folder containing a copy of the saves in place of the link.",
        path.display()
    )
}

fn save_directory_at(path: &Path) -> Result<bool> {
    match metadata_at(path)? {
        Some(m) if crate::platform::is_link(&m) => Err(linked_save_error(path)),
        Some(m) if m.is_dir() => Ok(true),
        None => Ok(false),
        _ => Err(anyhow!("expected a real directory at {}", path.display())),
    }
}

fn check_save_tree(path: &Path) -> Result<()> {
    for entry in fs::read_dir(path).with_context(|| format!("could not read {}", path.display()))? {
        let entry = entry?;
        let metadata = entry.path().symlink_metadata()?;
        if crate::platform::is_link(&metadata) {
            return Err(linked_save_error(&entry.path()));
        }
        if metadata.is_dir() {
            check_save_tree(&entry.path())?;
        }
    }
    Ok(())
}

fn save_paths(engine: &dyn DataAdapter, root: &Path) -> Result<Vec<PathBuf>> {
    // Proton writes the browser's profile into this directory. A link here
    // would make otherwise independent copies share storage.
    save_directory_at(&root.join(".proton"))?;
    if let Some(saves) = engine.save_files(root)? {
        return Ok(saves);
    }
    let mut saves = Vec::new();
    for &base in engine.save_roots() {
        let dir = root.join(base);
        if !save_directory_at(&dir)? {
            continue;
        }
        for entry in
            fs::read_dir(&dir).with_context(|| format!("could not read {}", dir.display()))?
        {
            let name = entry?.file_name();
            let rel = Path::new(base).join(name);
            if engine.is_save_path(&rel) {
                let path = root.join(&rel);
                if engine.save_paths_are_files() {
                    match metadata_at(&path)? {
                        Some(meta) if crate::platform::is_link(&meta) => {
                            return Err(linked_save_error(&path));
                        }
                        Some(meta) if meta.is_file() => saves.push(rel),
                        None => {}
                        _ => return Err(anyhow!("expected a real file at {}", path.display())),
                    }
                } else if save_directory_at(&path)? {
                    // A copied link could otherwise make the game write to the original.
                    check_save_tree(&path)?;
                    saves.push(rel);
                }
            }
        }
    }
    Ok(saves)
}

fn move_path(from: &Path, to: &Path) -> Result<()> {
    crate::platform::write_result(from, fs::rename(from, to))
        .with_context(|| format!("could not move {} to {}", from.display(), to.display()))
}

fn move_into(from: &Path, to: &Path, rel: &Path) -> Result<()> {
    let dst = to.join(rel);
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    if metadata_at(&dst)?.is_some() {
        return Err(anyhow!(
            "cannot preserve {} because it already exists",
            dst.display()
        ));
    }
    move_path(&from.join(rel), &dst)
}

#[derive(Serialize, Deserialize)]
struct RebuildJournal {
    version: u32,
    original: PathBuf,
    moves: Vec<RebuildMove>,
}

#[derive(Serialize, Deserialize)]
struct RebuildMove {
    rel: PathBuf,
    in_backup: bool,
}

impl RebuildMove {
    fn target(&self, backup: &Path) -> PathBuf {
        if self.in_backup {
            backup.join(&self.rel)
        } else {
            self.rel.clone()
        }
    }

    fn valid(&self, engine: &dyn DataAdapter) -> bool {
        let retained = RETAINED_PATHS.iter().copied().chain([engine.policy_file()]);
        (!self.in_backup && retained.into_iter().any(|name| self.rel == Path::new(name)))
            || (self.in_backup && self.rel == Path::new(".proton"))
            || engine.is_save_path(&self.rel)
            || self.rel == Path::new(browser::PROFILE)
    }
}

fn write_rebuild_journal(stage: &Path, journal: &RebuildJournal) -> Result<()> {
    config::atomic_write(
        &crate::game_store::copy_path(stage, crate::game_store::REBUILD_JOURNAL),
        &serde_json::to_vec(journal)?,
    )
}

fn preserve_rebuild_path(
    stage: &Path,
    backup: &Path,
    journal: &mut RebuildJournal,
    rel: PathBuf,
    in_backup: bool,
) -> Result<()> {
    let entry = RebuildMove { rel, in_backup };
    let target = stage.join("next").join(entry.target(backup));
    if metadata_at(&target)?.is_some() {
        return Err(anyhow!(
            "cannot preserve {} because it already exists",
            target.display()
        ));
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create {}", parent.display()))?;
    }
    let source = stage.join("previous").join(&entry.rel);
    // Record intent atomically before the move. On recovery the presence of
    // the two paths tells us whether the rename happened, even after a crash.
    journal.moves.push(entry);
    write_rebuild_journal(stage, journal)?;
    move_path(&source, &target)
}

fn rebuild_stage_name(name: &str) -> Option<(&str, &str)> {
    let mut parts = name.strip_prefix(REBUILD_PREFIX)?.rsplitn(3, '-');
    parts.next()?.parse::<u32>().ok()?;
    let timestamp = parts.next()?;
    timestamp.parse::<u128>().ok()?;
    Some((parts.next()?, timestamp))
}

fn recover_rebuild(
    engine: &dyn DataAdapter,
    copies: &Path,
    wd: &Path,
    original: &Path,
    target: Option<&str>,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let mut pending = Vec::new();
    for entry in fs::read_dir(copies)? {
        let entry = entry?;
        let stage = entry.path();
        let name = stage
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if !name.starts_with(REBUILD_PREFIX) {
            continue;
        }
        let named = rebuild_stage_name(name);
        let matches_name = named.is_some_and(|(copy, _)| wd.file_name().is_some_and(|n| n == copy));
        if matches_name {
            let meta = entry.metadata()?;
            if meta.is_dir()
                && !crate::platform::is_link(&meta)
                && fs::read_dir(&stage)?.next().is_none()
            {
                // An initial journal write may have failed. Remove only an
                // empty directory, even if something arrived after the check.
                fs::remove_dir(&stage)?;
                continue;
            }
            pending.push(stage);
        } else if entry.file_type()?.is_dir() {
            // Older stages have no game name. Use the old copy's provenance to
            // flag them for manual recovery instead of dropping their saves.
            let previous = stage.join("previous");
            if let Ok(Some(source)) = read_source(&previous) {
                if same_path(&source.original, original)
                    && (named.is_none() || source.target.as_deref() == target)
                {
                    pending.push(stage);
                }
            } else if named.is_none() && metadata_at(&previous)?.is_some() {
                pending.push(stage);
            }
        }
    }
    let Some(stage) = pending.first() else {
        return Ok(());
    };
    let instructions = || {
        format!(
        "Manual recovery required for {}. Back up the staging folder and inspect previous and next \
         to recover the working copy and its player data. Then move the staging folder out of {} \
         before retrying.",
        stage.display(), copies.display()
    )
    };
    if pending.len() > 1 {
        let paths = pending
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(anyhow!(
            "{} Multiple staging folders exist: {paths}",
            instructions()
        ));
    }
    #[cfg(target_os = "linux")]
    let _lease = directory_at(wd)?
        .then(|| crate::platform::reserve_play(wd))
        .transpose()?;
    #[cfg(target_os = "windows")]
    let _lease = crate::platform::windows::reserve_rebuild(wd)?;
    restore_rebuild(engine, stage, wd, original, target, log).with_context(instructions)
}

fn stage_path_exists(root: &Path, rel: &Path) -> Result<bool> {
    let path = root.join(rel);
    // Refuse intermediate links so a target outside the copy cannot count
    // as preserved player data.
    for parent in rel.ancestors().skip(1) {
        directory_at(&root.join(parent))?;
    }
    Ok(metadata_at(&path)?.is_some())
}

fn restore_rebuild(
    engine: &dyn DataAdapter,
    stage: &Path,
    wd: &Path,
    original: &Path,
    target: Option<&str>,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let name = stage
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let (copy, timestamp) = rebuild_stage_name(name)
        .filter(|(copy, _)| wd.file_name().is_some_and(|n| n == *copy))
        .ok_or_else(|| anyhow!("staging folder does not identify this copy"))?;
    directory_at(stage)?;
    let journal_path = crate::game_store::copy_path(stage, crate::game_store::REBUILD_JOURNAL);
    if !metadata_at(&journal_path)?.is_some_and(|m| m.is_file()) {
        return Err(anyhow!(
            "missing rebuild journal at {}",
            journal_path.display()
        ));
    }
    let journal: RebuildJournal = config::parse_versioned(
        &fs::read(&journal_path)?,
        "rebuild journal",
        REBUILD_JOURNAL_VERSION.into(),
    )?;
    if !same_path(&journal.original, original) {
        return Err(anyhow!("the rebuild journal names a different original"));
    }

    let mut seen = std::collections::HashSet::new();
    for entry in &journal.moves {
        if !entry.valid(engine) || !seen.insert(&entry.rel) {
            return Err(anyhow!(
                "unexpected path in rebuild journal: {}",
                entry.rel.display()
            ));
        }
    }

    let previous = stage.join("previous");
    let next = stage.join("next");
    let backup = PathBuf::from(SAVE_BACKUPS).join(format!("saves-{timestamp}"));
    if directory_at(wd)? {
        if metadata_at(&next)?.is_none() {
            if !read_source(wd)?
                .is_some_and(|s| same_path(&s.original, original) && s.target.as_deref() == target)
            {
                return Err(anyhow!(
                    "could not verify the published working copy at {}",
                    wd.display()
                ));
            }
            for entry in &journal.moves {
                let target = entry.target(&backup);
                if !stage_path_exists(wd, &target)? {
                    return Err(anyhow!(
                        "the working copy is missing preserved path {}",
                        wd.join(target).display()
                    ));
                }
                if stage_path_exists(&previous, &entry.rel)? {
                    return Err(anyhow!(
                        "staging still contains preserved path {}",
                        previous.join(&entry.rel).display()
                    ));
                }
            }
            fs::remove_dir_all(stage)?;
            log(&format!(
                "Cleaned up completed rebuild for {copy} at {}",
                stage.display()
            ));
            return Ok(());
        }
        if journal.moves.is_empty() && !directory_at(&previous)? {
            // Copying the candidate failed before any old data was moved.
            fs::remove_dir_all(stage)?;
            return Ok(());
        }
        return Err(anyhow!(
            "the working copy already exists at {}",
            wd.display()
        ));
    }
    if !directory_at(&previous)? {
        return Err(anyhow!("no previous copy to restore"));
    }
    if !read_source(&previous)?
        .is_some_and(|s| same_path(&s.original, original) && s.target.as_deref() == target)
    {
        return Err(anyhow!(
            "cannot verify the original and target of the previous copy"
        ));
    }
    directory_at(&next)?;
    let mut restore = Vec::new();
    for entry in journal.moves.iter().rev() {
        let target = entry.target(&backup);
        let from = next.join(&target);
        let to = previous.join(&entry.rel);
        match (
            stage_path_exists(&next, &target)?,
            stage_path_exists(&previous, &entry.rel)?,
        ) {
            (true, false) => {
                if !directory_at(to.parent().expect("path is under the previous copy"))? {
                    return Err(anyhow!("the parent of {} is missing", to.display()));
                }
                restore.push((from, to));
            }
            (false, true) => {}
            _ => {
                return Err(anyhow!(
                    "cannot determine which copy of {} to restore",
                    entry.rel.display()
                ))
            }
        }
    }
    // Verify every move is unambiguous before modifying either tree. Backup
    // children come before their parent directory in this reverse order.
    for (from, to) in restore {
        move_path(&from, &to)?;
    }
    move_path(&previous, wd)?;
    fs::remove_dir_all(stage)?;
    log(&format!(
        "Recovered working copy {copy} at {}",
        wd.display()
    ));
    Ok(())
}

// The rebuild needs the copy's plan beside its own paths and mode.
#[allow(clippy::too_many_arguments)]
fn rebuild(
    engine: &dyn DataAdapter,
    plan: &CopyPlan,
    original: &Path,
    wd: &Path,
    copies: &Path,
    target: &str,
    mode: RebuildMode,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    #[cfg(target_os = "windows")]
    let _lease = crate::platform::windows::reserve_rebuild(wd)?;
    // A fallback translation may exist only in this copy. Do not retire
    // the old copy if its translation or backup exceeds the read limit.
    for entry in fs::read_dir(wd)? {
        let entry = entry?;
        if crate::game_store::is_translation_artifact(&entry.file_name().to_string_lossy())
            && entry.file_type()?.is_file()
        {
            crate::game_store::check_portable_size(
                &entry.path(),
                entry.metadata()?.len(),
                "translation file or backup",
            )?;
        }
    }
    crate::platform::rebuilding_check(wd)?;
    #[cfg(target_os = "linux")]
    let _lease = crate::platform::reserve_play(wd)
        .context("close the game first before rebuilding the working copy")?;
    let _capture_edit = crate::observe::lock_capture_edit(wd)?;
    save_paths(engine, wd).context("could not inspect the working copy's saves")?;
    save_paths(engine, original).context("could not inspect the original's saves")?;
    let browser_seed = if mode == RebuildMode::ReplaceSaves {
        browser::find_original(original, log)?
    } else {
        None
    };
    let have_profile = browser::managed_profile_exists(wd)?;
    log(&format!("Rebuilding working copy: {}", wd.display()));

    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let id = format!("{timestamp}-{}", std::process::id());
    let copy = wd.file_name().unwrap_or_default().to_string_lossy();
    let stage = copies.join(format!("{REBUILD_PREFIX}{copy}-{id}"));
    fs::create_dir(&stage).with_context(|| format!("could not create {}", stage.display()))?;
    let next = stage.join("next");
    let previous = stage.join("previous");

    // Stage the whole old copy with one checked move. After that, leave the
    // staging tree intact on any failure so every move can be recovered.
    let mut carried = 0;
    let mut journal = RebuildJournal {
        version: REBUILD_JOURNAL_VERSION,
        original: original.to_path_buf(),
        moves: Vec::new(),
    };
    let backup = PathBuf::from(SAVE_BACKUPS).join(format!("saves-{timestamp}"));
    (|| -> Result<()> {
        write_rebuild_journal(&stage, &journal)?;
        let unity = plan
            .unity
            .then(|| unity_update::Build::read(original))
            .transpose()?;
        if let Some(unity) = &unity {
            unity.check_player(wd)?;
        }
        let extra_assets = if unity.is_some() {
            unity_update::extras(wd, original, &plan.data_base.to_string_lossy())?
        } else {
            Vec::new()
        };
        copy_tree(plan, original, &next, log)?;
        engine.prepare_copy(&next, log)?;
        strip_translation_files_in(std::slice::from_ref(&next))?;
        if unity.is_some() {
            strip_injection_artifacts(&next, log);
        }
        let replace_saves = mode == RebuildMode::ReplaceSaves;
        let proton_stage = stage.join("proton-restore");
        #[cfg(target_os = "linux")]
        let replace_proton = plan.unity
            && replace_saves
            && crate::platform::stage_unity_replacement(
                original,
                &plan.data_base,
                &proton_stage,
                log,
            )?;
        #[cfg(target_os = "windows")]
        let replace_proton = false;
        let original_saves = save_paths(engine, &next)?;
        #[cfg(target_os = "windows")]
        if plan.unity && mode != RebuildMode::Refresh {
            crate::platform::backup_unity_saves(original, &next, &plan.data_base, true, log);
        }
        if let Some(unity) = unity {
            unity.record(original, &next)?;
        }
        move_path(wd, &previous)?;
        let mut copy_saves = save_paths(engine, &previous)?;
        let original_state = stage.join("original-state");
        let loose_prefix = plan.unity && crate::engine::unity::files::loose_prefix(&previous)?;
        for name in RETAINED_PATHS
            .iter()
            .copied()
            .chain([engine.policy_file()])
            .chain(loose_prefix.then_some("pfx"))
        {
            let rel = Path::new(name);
            if name == "pfx" {
                save_directory_at(&previous.join(rel))?;
            }
            let keep = metadata_at(&previous.join(rel))?.is_some();
            if (keep || name != engine.policy_file()) && metadata_at(&next.join(rel))?.is_some() {
                move_into(&next, &original_state, rel)?;
            }
            if keep && !(replace_proton && name == ".proton") {
                preserve_rebuild_path(&stage, &backup, &mut journal, rel.to_path_buf(), false)?;
                carried += 1;
            }
        }
        if !replace_saves {
            for rel in original_saves {
                move_into(&next, &original_state, &rel)?;
            }
        }
        if have_profile && browser_seed.is_none() {
            preserve_rebuild_path(
                &stage,
                &backup,
                &mut journal,
                browser::PROFILE.into(),
                false,
            )?;
            carried += 1;
        }
        if let Some(seed) = &browser_seed {
            if have_profile {
                copy_saves.push(browser::PROFILE.into());
            }
            browser::initialize(&next, Some(seed))?;
        }
        if replace_proton && metadata_at(&previous.join(".proton"))?.is_some() {
            copy_saves.push(".proton".into());
        }
        if replace_saves && !copy_saves.is_empty() {
            let backups = crate::game_store::copy_path(next.as_ref(), SAVE_BACKUPS);
            directory_at(&backups)?;
            fs::create_dir_all(&backups)?;
            fs::create_dir(next.join(&backup))?;
        }
        for rel in copy_saves {
            // The new copy may hold the original's version of a changed file.
            if !replace_saves && stage_path_exists(&next, &rel)? {
                move_into(&next, &original_state, &rel)?;
            }
            preserve_rebuild_path(&stage, &backup, &mut journal, rel, replace_saves)?;
            if !replace_saves {
                carried += 1;
            }
        }
        for rel in extra_assets {
            preserve_rebuild_path(&stage, &backup, &mut journal, rel, false)?;
            carried += 1;
        }
        if replace_proton {
            move_into(&proton_stage, &next, Path::new(".proton"))?;
        }
        if !plan.unity {
            strip_injection_artifacts(&next, log);
        }
        record_source(&next, original, target)?;
        #[cfg(target_os = "linux")]
        {
            // Publish the same locked inode under the new copy. While the
            // directory is staged away, a launch cannot open its lease.
            // A failed rebuild need not recover the lock file itself.
            let name = crate::game_store::PLAY_LOCK;
            fs::rename(previous.join(name), next.join(name))?;
        }
        move_path(&next, wd)?;
        if replace_saves && wd.join(&backup).is_dir() {
            log(&format!(
                "  backed up the previous saves to {}",
                wd.join(backup).display()
            ));
        }
        Ok(())
    })()
    .with_context(|| {
        format!(
            "rebuild failed; recover the staged data from {}",
            stage.display()
        )
    })?;

    let cleanup = fs::remove_dir_all(&stage).with_context(|| {
        format!(
            "rebuilt the copy, but could not clean up {}",
            stage.display()
        )
    });
    if plan.unity {
        if let Err(error) = cleanup {
            log(&format!("{error:#}"));
        }
    } else {
        cleanup?;
    }
    if carried > 0 {
        log(&format!("  carried over {carried} player-data path(s)"));
    }
    Ok(())
}

fn copy_tree(plan: &CopyPlan, from: &Path, to: &Path, log: &mut dyn FnMut(&str)) -> Result<()> {
    let t0 = std::time::Instant::now();
    let counts = thin::build(from, to, plan)?;
    let layout = match plan.layout {
        Layout::Full => "full",
        Layout::Thin => "thin",
    };
    log(&format!(
        "Working copy ready in {:.1}s ({layout}: {} cloned, {} linked, {} copied)",
        t0.elapsed().as_secs_f64(),
        counts.cloned,
        counts.linked,
        counts.copied
    ));
    Ok(())
}
/// Remove third-party runtime-injection tooling (MTool and friends) from the
/// copy: a game that loads someone else's translation DLL while also carrying
/// ours is undebuggable, and that DLL can crash it.
/// The game's translation file lives beside its executable in the original
/// and is read from there; a new copy must not carry a stale clone of it.
fn strip_translation_files(g: &Game, wd: &Path) -> Result<()> {
    let exe_dir = g
        .exe
        .as_deref()
        .and_then(|exe| Path::new(exe).parent())
        .unwrap_or(Path::new(""));
    strip_translation_files_in(&[wd.to_path_buf(), wd.join(exe_dir)])
}

/// A rebuild knows only the folders: the Inject that follows writes the
/// translation file again wherever it belongs.
fn strip_translation_files_in(dirs: &[PathBuf]) -> Result<()> {
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if crate::game_store::is_translation_artifact(&name) && entry.file_type()?.is_file() {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

fn strip_injection_artifacts(wd: &Path, log: &mut dyn FnMut(&str)) {
    let mut artifacts: Vec<&str> = vec![
        "injectPath",
        "lastLoadedTrsFile",
        "StartWithTool.bat",
        "Remove Tool files from game.bat",
        "MTool_Game.exe",
        "MTool_Config.exe",
        "LocaleEmulator.dll",
        "LELoaderDll.dll",
        "winmm.dll",
        "debug.log",
        "GuruGuruSMF4.dll_mtoolbak",
    ];
    let mut removed = 0usize;
    if wd.join("injectPath").exists() {
        // version.dll is a normal system DLL: only strip it when the injector
        // is clearly present (the injectPath marker says it is).
        artifacts.push("version.dll");
    }
    for a in artifacts {
        if std::fs::remove_file(wd.join(a)).is_ok() {
            removed += 1;
        }
    }
    if let Ok(rd) = std::fs::read_dir(wd) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("TrsData") && name.ends_with(".bin") {
                let _ = std::fs::remove_file(e.path());
                removed += 1;
            }
        }
    }
    if std::fs::remove_dir_all(wd.join("Dictionaries")).is_ok() {
        removed += 1;
    }
    if removed > 0 {
        log(&format!(
            "  removed {removed} third-party injection artifact(s) from the copy"
        ));
    }
}

type FileProgress<'a> = dyn FnMut(&str, usize) + 'a;

/// Apply the cache to the working copy. Returns per-file counts.
///
/// Every value is re-read from the ORIGINAL (that is where `ex` came from),
/// checked with the same safety rules the translate path used, and only then
/// written into the copy — a stale or corrupt cache entry must not be able to
/// damage a data file.
pub fn apply(
    g: &Game,
    ex: &Extraction,
    cache: &TranslationCache,
    wd: &Path,
    src: &str,
    tgt: &str,
    log: &mut dyn FnMut(&str),
) -> Result<(BTreeMap<String, usize>, usize)> {
    apply_with_progress(g, ex, cache, wd, src, tgt, log, None)
}

/// Put the original's data files back in the copy, cloned where the file
/// system can, so they share the original's bytes again. Returns how many
/// were replaced.
pub(crate) fn restore_data_shared(g: &Game, wd: &Path) -> Result<usize> {
    guard_copy(wd, &g.path)?;
    let from = g.path.join(&g.data_base);
    let Ok(entries) = fs::read_dir(&from) else {
        return Ok(0);
    };
    let mut restored = 0;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        if !name.to_string_lossy().ends_with(".json") || !entry.file_type()?.is_file() {
            continue;
        }
        let relative = Path::new(&g.data_base).join(&name);
        let to = wd.join(&relative);
        let original = fs::read(entry.path())?;
        if fs::read(&to).ok().as_deref() == Some(original.as_slice()) {
            continue;
        }
        crate::platform::verify_write(wd, &relative)?;
        crate::platform::replace_from(&entry.path(), &to, false)?;
        restored += 1;
    }
    Ok(restored)
}

/// Turn an existing copy into the given layout in place, without touching
/// saves or anything RPGT wrote: a full copy gives every hard-linked file
/// its own inode; a thin copy links (or clones) the read-only assets that
/// still match the original. `progress` gets files done and the total.
pub(crate) fn relayout(
    g: &Game,
    wd: &Path,
    layout: Layout,
    load_time: bool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<crate::platform::PlacedCounts> {
    guard_copy(wd, &g.path)?;
    let counts = thin::relayout(
        &g.path,
        wd,
        &CopyPlan::for_mode(g, layout, load_time),
        progress,
    )?;
    crate::engine::mvmz::retired_patches::remove(g, wd)?;
    Ok(counts)
}

/// `apply`, reporting each data file as it is written so a progress bar can
/// count files instead of guessing. Extraction already knows the file list when
/// it hands `ex` over, which is why Inject can promise a total and Scan cannot.
// Keep the public signature compatible with callers of the progress-reporting API.
#[allow(clippy::too_many_arguments)]
pub fn apply_with_progress(
    g: &Game,
    ex: &Extraction,
    cache: &TranslationCache,
    wd: &Path,
    _src: &str,
    _tgt: &str,
    log: &mut dyn FnMut(&str),
    on_file: Option<&mut FileProgress<'_>>,
) -> Result<(BTreeMap<String, usize>, usize)> {
    apply_selected(g, ex, cache, wd, None, log, on_file)
}

/// Run the injector over the named data files only. Load-time mode runs it
/// with the results captured in memory, for a live answer.
pub(crate) fn apply_data_files(
    g: &Game,
    ex: &Extraction,
    cache: &TranslationCache,
    wd: &Path,
    files: &std::collections::BTreeSet<String>,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    apply_selected(g, ex, cache, wd, Some(files), log, None).map(|_| ())
}

fn apply_selected(
    g: &Game,
    ex: &Extraction,
    cache: &TranslationCache,
    wd: &Path,
    only: Option<&std::collections::BTreeSet<String>>,
    log: &mut dyn FnMut(&str),
    mut on_file: Option<&mut FileProgress<'_>>,
) -> Result<(BTreeMap<String, usize>, usize)> {
    // Group locations by the file that holds them.
    let mut by_file: BTreeMap<String, Vec<(&Vec<Seg>, String)>> = BTreeMap::new();
    for (relfile, path, value) in &ex.locations {
        by_file
            .entry(relfile.clone())
            .or_default()
            .push((path, value.clone()));
    }
    // Script-command literals are grouped the same way. A data file can hold
    // literals and no translatable whole value at all, so they join the file
    // list instead of riding on it.
    let mut lits_by_file: BTreeMap<String, Vec<&ScriptLit>> = BTreeMap::new();
    for lit in &ex.script_lits {
        lits_by_file
            .entry(lit.relfile.clone())
            .or_default()
            .push(lit);
    }
    for relfile in lits_by_file.keys() {
        by_file.entry(relfile.clone()).or_default();
    }
    let names = crate::characters::name_box_translations(g, cache, ex)?;
    let mut name_boxes = BTreeMap::<&str, Vec<_>>::new();
    for (file, path, line) in &ex.name_box_locations {
        by_file.entry(file.clone()).or_default();
        name_boxes
            .entry(file)
            .or_default()
            .push((path, line.as_str()));
    }
    if let Some(only) = only {
        by_file.retain(|file, _| only.contains(file));
    }

    // A load-time injection keeps the data files in memory: checking them
    // here would give every hard-linked data file of a thin copy its own
    // inode for nothing. Each real write still checks (`data::write_bytes`).
    let capturing = crate::engine::mvmz::data::capturing();
    let capture_mode = crate::engine::mvmz::loadtime::capture_mode();
    debug_assert_eq!(capturing, capture_mode == Some(true));
    for file in by_file.keys().filter(|_| !capturing) {
        let relative = match file.as_str() {
            _ if crate::engine::mvmz::is_html_title_file(file) => PathBuf::from(file),
            "plugins.js" => Path::new(&g.js_base).join(file),
            _ if file.ends_with("package.json") => PathBuf::from(file),
            _ => Path::new(&g.data_base).join(file),
        };
        crate::platform::verify_write(wd, &relative)?;
    }

    struct FileOutcome {
        n: usize,
        rejected: usize,
        literals: usize,
        shard: Option<crate::engine::mvmz::data::Captured>,
        logs: Vec<String>,
    }

    let jobs: Vec<_> = by_file.into_iter().collect();
    let snapshot = crate::engine::snapshot::for_path(&g.path);
    let run_job = |idx: usize| -> (usize, Result<FileOutcome>) {
        let _snap = snapshot
            .as_ref()
            .map(|s| crate::engine::snapshot::enter(std::sync::Arc::clone(s)));
        let (relfile, locs) = &jobs[idx];
        let lits = lits_by_file
            .get(relfile)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let edits = FileEdits {
            locations: locs,
            scripts: lits,
            name_boxes: name_boxes.get(relfile.as_str()).map_or(&[], Vec::as_slice),
            names: &names,
            escape_scopes: &ex.escape_scopes,
        };
        let mut file_logs = Vec::new();
        let mut file_log = |msg: &str| file_logs.push(msg.to_owned());
        let apply =
            || crate::engine::data_for(g).apply_file(g, wd, relfile, edits, cache, &mut file_log);
        let res = match capture_mode {
            Some(_) if crate::engine::mvmz::loadtime::capture_mode().is_some() => {
                apply().map(|counts| (counts, None))
            }
            Some(true) => crate::engine::mvmz::data::capture_data_files(apply)
                .map(|(counts, shard)| (counts, Some(shard))),
            Some(false) => crate::engine::mvmz::data::capture_and_write_data_files(apply)
                .map(|(counts, shard)| (counts, Some(shard))),
            None => apply().map(|counts| (counts, None)),
        };
        (
            idx,
            res.map(|((n, rejected, literals), shard)| FileOutcome {
                n,
                rejected,
                literals,
                shard,
                logs: file_logs,
            }),
        )
    };

    let mut outcomes: Vec<(usize, Result<FileOutcome>)> = if jobs.len() > 1 {
        use rayon::prelude::*;
        let mut order: Vec<usize> = (0..jobs.len()).collect();
        order.sort_by(|&a, &b| {
            let wa = jobs[a].1.len() + lits_by_file.get(&jobs[a].0).map_or(0, Vec::len);
            let wb = jobs[b].1.len() + lits_by_file.get(&jobs[b].0).map_or(0, Vec::len);
            wb.cmp(&wa).then_with(|| a.cmp(&b))
        });
        let mut results: Vec<_> = order.into_par_iter().map(run_job).collect();
        results.sort_by_key(|(idx, _)| *idx);
        results
    } else {
        (0..jobs.len()).map(run_job).collect()
    };

    let mut changed: BTreeMap<String, usize> = BTreeMap::new();
    let mut applied_lits = 0usize;
    for (idx, outcome) in outcomes.drain(..) {
        let relfile = &jobs[idx].0;
        let outcome = outcome?;
        if let Some(shard) = outcome.shard {
            crate::engine::mvmz::loadtime::merge_captured(shard);
        }
        for msg in &outcome.logs {
            log(msg);
        }
        if outcome.rejected > 0 {
            log(&format!(
                "  {relfile}: refused {} cached value(s) that failed the safety checks",
                outcome.rejected
            ));
        }
        applied_lits += outcome.literals;
        if outcome.n + outcome.literals > 0 {
            changed.insert(relfile.clone(), outcome.n);
            if outcome.literals > 0 {
                log(&format!(
                    "  patched {relfile} ({} strings, {} Script literal(s))",
                    outcome.n, outcome.literals
                ));
            } else {
                log(&format!("  patched {relfile} ({} strings)", outcome.n));
            }
        }
        // Reported for every file visited, including the ones that turn out to
        // hold nothing new — a bar that only moves on hits would stall on a game
        // whose bulk of maps is already fully cached.
        if let Some(cb) = on_file.as_mut() {
            cb(relfile, outcome.n + outcome.literals);
        }
    }
    Ok((changed, applied_lits))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch folder for one test, clean to start with.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rpgt-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(dir: &Path) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("game.rmmzproject"), "{}").unwrap();
        dir.to_path_buf()
    }

    #[test]
    fn source_of_reads_both_marker_formats_and_the_recorded_target() {
        let root = scratch("source-marker");
        let original = touch(&root.join("Example Game"));
        let copy = touch(&root.join("display-name.spanish"));
        fs::write(
            crate::game_store::copy_path(copy.as_ref(), SOURCE_MARKER),
            format!("{}\n", original.display()),
        )
        .unwrap();
        assert_eq!(source_of(&copy).as_deref(), original.to_str());
        assert_eq!(read_source(&copy).unwrap().unwrap().target, None);

        record_source(&copy, &original, "english").unwrap();
        assert_eq!(source_of(&copy).as_deref(), original.to_str());
        assert_eq!(
            read_source(&copy).unwrap().unwrap().target.as_deref(),
            Some("english")
        );

        fs::write(
            crate::game_store::copy_path(copy.as_ref(), SOURCE_MARKER),
            serde_json::json!({
                "original": original, "target": "english"
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            read_source(&copy).unwrap().unwrap().target.as_deref(),
            Some("english")
        );

        fs::write(
            crate::game_store::copy_path(copy.as_ref(), SOURCE_MARKER),
            r#"{"version":2,"different_layout":[]}"#,
        )
        .unwrap();
        assert!(read_source(&copy)
            .unwrap_err()
            .to_string()
            .contains("unsupported working-copy marker version 2"));
        fs::remove_dir_all(root).unwrap();
    }

    /// The copy is named after its folder and lives under the copies folder —
    /// never beside the game it came from, which is what used to happen.
    #[test]
    fn a_copy_is_the_game_folder_under_the_copies_dir() {
        let copies = Path::new("/home/player/.rpg-translator/games");
        let named = |p: &str| copy_path_in(copies, Path::new(p), Some("english"));
        assert_eq!(named("/games/Example"), copies.join("Example.english"));
        // A trailing slash names the same folder, so it must reach the same copy.
        assert_eq!(named("/games/Example/"), copies.join("Example.english"));
        // Characters a filesystem would refuse cannot escape into the name — and
        // a refused character at the end does not leave a dangling separator.
        assert_eq!(named("/games/A:B*C?"), copies.join("A_B_C.english"));
    }

    /// Two libraries can each hold a folder called `Sample Game`. The marker says
    /// which game owns the copy, and the other one gets a folder of its own —
    /// otherwise `rebuild` would copy the wrong game over someone's translated
    /// text, which is the worst thing this module could do quietly.
    #[test]
    fn a_same_named_game_from_another_library_gets_its_own_copy() {
        let root = scratch("collision");
        let copies = root.join("games");
        std::fs::create_dir_all(&copies).unwrap();
        let a = touch(&root.join("libA/Sample Game"));
        let b = touch(&root.join("libB/Sample Game"));
        let owned = copies.join("Sample Game.english");
        std::fs::create_dir_all(&owned).unwrap();
        record_source(&owned, &a, "english").unwrap();

        // The copy that owns the name keeps the plain folder …
        assert_eq!(copy_path_in(&copies, &a, Some("english")), owned);
        // … and the namesake is given one of its own, tagged with a hash of where
        // it came from so the two can never point at the same files.
        let other = copy_path_in(&copies, &b, Some("english"));
        assert_ne!(other, owned);
        assert!(other.starts_with(&copies));
        let stem = other.file_name().unwrap().to_string_lossy().to_string();
        let suffix = stem
            .strip_prefix("Sample Game-")
            .unwrap()
            .strip_suffix(".english")
            .unwrap();
        assert_eq!(suffix.len(), 6);
        assert!(suffix.bytes().all(|b| b.is_ascii_hexdigit()));
        std::fs::create_dir(&other).unwrap();
        record_source(&other, &b, "english").unwrap();
        std::fs::remove_dir_all(&owned).unwrap();
        assert_eq!(copy_path_in(&copies, &b, Some("english")), other);
        assert_eq!(
            copy_path_in(&copies, &b, Some("spanish")),
            copies.join("Sample Game.spanish")
        );
        // A third game with no collision takes the plain folder as usual.
        assert_eq!(
            copy_path_in(&copies, &root.join("libC/Other Game"), Some("english")),
            copies.join("Other Game.english")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// One assertion per way a write could be wrong. These are the only things
    /// standing between a bug and a lost purchase, so each refusal is pinned.
    #[test]
    fn every_path_that_is_not_an_owning_copy_is_refused() {
        let root = scratch("guards");
        let copies = root.join("games");
        std::fs::create_dir_all(&copies).unwrap();
        let original = touch(&root.join("library/Example"));

        // 1 · the original folder itself.
        assert!(guard_copy_in(&original, &original, &copies).is_err());
        // 2 · anywhere that is not inside the copies folder.
        let elsewhere = touch(&root.join("elsewhere/Example"));
        assert!(guard_copy_in(&elsewhere, &original, &copies).is_err());
        // 3 · a copy whose marker names a different game.
        let mine = copies.join("Example.english");
        std::fs::create_dir_all(&mine).unwrap();
        assert!(guard_copy_in(&mine, &original, &copies).is_err());
        let other_owner = touch(&root.join("other-library/Example"));
        std::fs::write(
            mine.join(SOURCE_MARKER),
            format!("{}\n", other_owner.display()),
        )
        .unwrap();
        assert!(guard_copy_in(&mine, &original, &copies).is_err());
        // 4 · the copy that says it came from this game is exactly what is allowed.
        std::fs::write(
            mine.join(SOURCE_MARKER),
            format!("{}\n", original.display()),
        )
        .unwrap();
        assert!(guard_copy_in(&mine, &original, &copies).is_ok());
        // 5 · a "copy" that would delete the game inside it on rebuild: only
        // reachable if a library folder sits inside the copies dir, which is
        // exactly the layout a mistyped setting produces.
        let nested = touch(&copies.join("NestedGame/Example"));
        assert!(guard_copy_in(&copies.join("NestedGame"), &nested, &copies).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The inject bar needs a denominator, so the callback fires for every file
    /// the walk visits — including the ones that hold nothing new, which are most
    /// of them on a game that is already mostly cached. A bar that only moved on
    /// hits would look frozen for the whole of a rebuild.
    #[test]
    fn every_visited_file_is_reported_even_with_nothing_to_apply() {
        let root = scratch("progress");
        let data = root.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(root.join("game.rmmzproject"), "{}").unwrap();
        std::fs::write(data.join("System.json"), r#"{"gameTitle":"タイトル"}"#).unwrap();
        std::fs::write(data.join("Actors.json"), r#"[null,{"name":"誰か"}]"#).unwrap();
        std::fs::write(data.join("Classes.json"), "[null,{}]").unwrap();
        std::fs::write(data.join("Map001.json"), r#"{"events":[]}"#).unwrap();

        let g = Game {
            path: root.clone(),
            engine: crate::engine::EngineKind::Mz,
            exe: None,
            title: "Sample".into(),
            js_base: "js".into(),
            data_base: "data".into(),
        };
        let assets = g.assets();
        let scfg = crate::flow::scan_cfg(&Default::default(), &g).unwrap();
        let ex = crate::extract::extract(&g, scfg.as_ref(), assets.as_ref()).unwrap();

        let wd = root.join("copy");
        std::fs::create_dir_all(wd.join("data")).unwrap();
        for f in ["System.json", "Actors.json", "Classes.json", "Map001.json"] {
            std::fs::copy(data.join(f), wd.join("data").join(f)).unwrap();
        }
        // An empty cache: nothing at all is applied, which is exactly the case a
        // bar most needs to keep moving through.
        let cache =
            crate::cache::TranslationCache::at(root.join("cache.json"), "Japanese", "English")
                .unwrap();
        let mut visited: Vec<(String, usize)> = Vec::new();
        let mut log = |_: &str| {};
        apply_with_progress(
            &g,
            &ex,
            &cache,
            &wd,
            "Japanese",
            "English",
            &mut log,
            Some(&mut |name, n| visited.push((name.to_string(), n))),
        )
        .unwrap();

        let mut files: std::collections::BTreeSet<String> = Default::default();
        for (f, _, _) in &ex.locations {
            files.insert(f.clone());
        }
        assert!(!files.is_empty(), "the fixture holds no translatable file");
        for f in &files {
            assert!(
                visited.iter().any(|(v, _)| v == f),
                "{f} was read but never reported to the bar"
            );
        }
        assert!(
            visited.iter().all(|(_, n)| *n == 0),
            "an empty cache applied {visited:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod inject_tests;
