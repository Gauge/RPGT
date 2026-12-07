//! Disposable, versioned scan results. Dialogue is represented by cache keys
//! and the properties needed to evaluate a cache hit, without copying prose.

use super::Progress;
use crate::cache::{self, TranslationCache};
use crate::codes::{self, EscapeBoundaries};
use crate::config::Settings;
use crate::connections::TokenEstimate;
use crate::detect::Game;
use crate::extract::Extraction;
use crate::rpgmaker::text_key;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const VERSION: u32 = 3;
// Bump when extraction rules change, including script roles or asset names.
const SCAN_RULE_VERSION: u32 = 5;

#[derive(Deserialize, Serialize)]
pub(super) struct Summary {
    version: u32,
    pub fingerprint: String,
    engine: crate::engine::EngineKind,
    title: String,
    unique: usize,
    positions: usize,
    translated_percent: usize,
    refused: usize,
    lines: Vec<Line>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fixed_escapes: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Line {
    hash: String,
    codes: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    fixed_tokens: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    alignment: bool,
    #[serde(default, skip_serializing_if = "codes::AnswerStructure::is_empty")]
    structure: codes::AnswerStructure,
    bytes: usize,
    chars: usize,
    trimmed_chars: usize,
    has_visible_letter: bool,
    locations: Vec<String>,
}

impl Line {
    fn new(text: &str, locations: Vec<String>, rules: &EscapeBoundaries) -> Self {
        Self {
            hash: text_key(text),
            codes: codes::scoped_code_signature(rules, text),
            fixed_tokens: rules
                .fixed_tokens(text)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            alignment: rules.alignment,
            structure: codes::AnswerStructure::source(text),
            bytes: text.len(),
            chars: text.chars().count(),
            trimmed_chars: text.trim().chars().count(),
            has_visible_letter: crate::rpgmaker::has_letter(&codes::display_text(text)),
            locations,
        }
    }

    fn usable(
        &self,
        entry: Option<(&str, &Map<String, Value>)>,
        fixed: &std::sync::Arc<[String]>,
        pair: (&str, &str),
        terms: &[&str],
    ) -> bool {
        let Some((answer, meta)) = entry else {
            return false;
        };
        let flag = |key| meta.get(key).and_then(Value::as_bool) == Some(true);
        let rules = EscapeBoundaries {
            fixed: fixed.clone(),
            alignment: self.alignment,
        };
        let expected: Vec<_> = self.fixed_tokens.iter().map(String::as_str).collect();
        let comparison = rules.separated_tokens(&expected, answer);
        !flag("partial")
            && !answer.trim().is_empty()
            && self.codes.as_ref().is_some_and(|signature| {
                codes::scoped_code_signature(&rules, &comparison).as_ref() == Some(signature)
            })
            && codes::choice_prefixes_at_start(answer)
            && !codes::looks_like_meta_for_len(self.trimmed_chars, answer)
            && !self.structure.rejects(&comparison)
            && (flag("reviewed")
                || crate::cache::explicit_keep(meta)
                || if flag("kept") {
                    text_key(answer) == self.hash
                        && crate::scriptcheck::can_keep_unchanged(answer, pair.0, pair.1, terms)
                } else {
                    !self.has_visible_letter || text_key(answer) != self.hash
                })
    }
}

#[derive(Default)]
pub(super) struct PairCaches(HashMap<String, TranslationCache>);

impl PairCaches {
    fn for_game(&mut self, game: &Path, source: &str, target: &str) -> Result<&TranslationCache> {
        let key = crate::lang::cache_file_name(source, target);
        let cache = match self.0.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(TranslationCache::new(source, target)?)
            }
        };
        cache.read_game_overrides(game)?;
        Ok(cache)
    }
}

pub(super) struct Check {
    pub game: Game,
    pub cfg: Settings,
    pub recent: Option<SystemTime>,
    path: PathBuf,
    source: Option<String>,
    target: String,
}

impl Check {
    pub fn new(
        root: &Path,
        game: Game,
        cfg: Settings,
        source: Option<String>,
        target: String,
    ) -> Result<Self> {
        let key = cache::game_key(&game.path)?;
        let path = scan_summary_path(root, &key);
        let recent = match fs::metadata(recent_path(root, &key)) {
            Ok(meta) => Some(meta.modified()?),
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(err) => return Err(err.into()),
        };
        Ok(Self {
            game,
            cfg,
            recent,
            path,
            source,
            target,
        })
    }

    pub fn read(&self) -> Result<Option<Summary>> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let summary: Summary = serde_json::from_slice(&bytes).context("invalid scan summary")?;
        Ok((summary.version == VERSION).then_some(summary))
    }

    pub fn fingerprint(&self) -> Result<String> {
        fingerprint(
            &self.game,
            &self.cfg,
            self.source.as_deref(),
            &self.target,
            SCAN_RULE_VERSION,
        )
    }

    pub fn scan(&self, ctl: &crate::pipeline::Ctl, caches: &mut PairCaches) -> Result<Progress> {
        let fingerprint = self.fingerprint()?;
        let scan = crate::engine::scan_cfg(&self.cfg, &self.game)?;
        let assets = self.game.assets();
        let ex = crate::extract::extract_with_step(
            &self.game,
            scan.as_ref(),
            assets.as_ref(),
            Some(|_: &crate::extract::ExtractStep| {
                anyhow::ensure!(!ctl.cancelled(), "scan cancelled");
                Ok(())
            }),
        )?;
        anyhow::ensure!(!ctl.cancelled(), "scan cancelled");
        let mut summary = self.summarize(&ex, fingerprint);
        let progress = self.progress(&summary, caches)?;
        summary.translated_percent = progress.percent();
        anyhow::ensure!(
            summary.fingerprint == self.fingerprint()?,
            "scan inputs changed during the scan"
        );
        let dir = self.path.parent().expect("scan cache directory");
        fs::create_dir_all(dir)?;
        crate::config::atomic_write(&self.path, &serde_json::to_vec(&summary)?)?;
        Ok(progress)
    }

    fn summarize(&self, ex: &Extraction<'_>, fingerprint: String) -> Summary {
        let mut locations = HashMap::<&str, Vec<String>>::new();
        for (file, path, source) in &ex.locations {
            locations
                .entry(source)
                .or_default()
                .push(cache::location_key(file, path, None));
        }
        for lit in &ex.script_lits {
            locations
                .entry(&lit.value)
                .or_default()
                .push(cache::location_key(
                    &lit.relfile,
                    &lit.path,
                    Some(lit.start),
                ));
        }
        Summary {
            version: VERSION,
            fingerprint,
            engine: self.game.engine,
            title: self.game.title.clone(),
            unique: ex.unique.len(),
            positions: ex.total(),
            translated_percent: 0,
            refused: ex.script_refused,
            fixed_escapes: ex.escape_scopes.rules.fixed.to_vec(),
            lines: ex
                .unique
                .iter()
                .map(|text| {
                    Line::new(
                        text,
                        locations.remove(text.as_str()).unwrap_or_default(),
                        ex.escape_scopes.for_source(text),
                    )
                })
                .collect(),
        }
    }

    pub fn progress(&self, summary: &Summary, caches: &mut PairCaches) -> Result<Progress> {
        let cache = self
            .source
            .as_deref()
            .map(|source| caches.for_game(&self.game.path, source, &self.target))
            .transpose()?;
        let pair = (
            self.source.as_deref().unwrap_or_default(),
            self.target.as_str(),
        );
        let resources = self
            .source
            .as_ref()
            .map(|_| crate::characters::keep_resources(&self.game, pair))
            .transpose()?;
        let terms = resources
            .as_ref()
            .map(crate::characters::kept_names)
            .unwrap_or_default();
        let mut translated = 0;
        let mut pending = Vec::new();
        let fixed = std::sync::Arc::from(summary.fixed_escapes.clone());
        for line in &summary.lines {
            let shared = cache
                .as_ref()
                .and_then(|cache| cache.get_by_hash(&line.hash));
            let shared_usable = line.usable(shared, &fixed, pair, &terms);
            if !shared_usable {
                pending.push((line.bytes, line.chars));
            }
            let usable = match cache.as_ref().filter(|cache| cache.has_overrides()) {
                Some(cache) if !line.locations.is_empty() => line.locations.iter().all(|key| {
                    cache
                        .override_by_hash(key, &line.hash)
                        .map_or(shared_usable, |entry| {
                            line.usable(Some(entry), &fixed, pair, &terms)
                        })
                }),
                _ => shared_usable,
            };
            translated += usize::from(usable);
        }
        let title = cache
            .as_ref()
            .and_then(|cache| cache.get_with_meta(&summary.title))
            .and_then(|entry| {
                (entry.0 != summary.title && crate::pipeline::assess(Some(entry), &summary.title).0)
                    .then(|| entry.0.to_owned())
            });
        let unscanned = self.game.engine == crate::engine::EngineKind::Unity
            && !crate::engine::unity::is_il2cpp(&self.game.path)
            && summary.unique == 0
            && !crate::engine::unity::has_shipped(
                &self.game.path,
                self.source.as_deref(),
                &self.target,
            )?;
        Ok(Progress {
            total: summary.unique,
            translated,
            title,
            refused: summary.refused,
            unscanned,
            tokens: TokenEstimate::for_line_sizes(pending, &self.cfg),
            sections: Default::default(),
        })
    }
}

pub use crate::game_store::scan_summary_dir as directory;
use crate::game_store::{recent_path, scan_summary_path, started_path};

pub fn note_used(root: &Path, game: &Path) -> Result<()> {
    let key = cache::game_key(game)?;
    let path = recent_path(root, &key);
    fs::create_dir_all(path.parent().expect("recent directory"))?;
    // Recency is disposable and the mtime is the only input used for sorting.
    crate::config::atomic_write(&path, b"{\"version\":1}")?;
    Ok(())
}

/// When Translate was last pressed on `game`. Like recency, this only orders
/// the Translated section; whether the game is started for a pair is read
/// from the pair's game list, which Clear translations removes.
pub(crate) fn note_started(root: &Path, game: &Path) -> Result<()> {
    let key = cache::game_key(game)?;
    let path = started_path(root, &key);
    fs::create_dir_all(path.parent().expect("started directory"))?;
    crate::config::atomic_write(&path, b"{\"version\":1}")?;
    Ok(())
}

pub(crate) fn started_at(root: &Path, game: &Path) -> Option<SystemTime> {
    let key = cache::game_key(game).ok()?;
    fs::metadata(started_path(root, &key)).ok()?.modified().ok()
}

fn fingerprint(
    game: &Game,
    cfg: &Settings,
    source: Option<&str>,
    target: &str,
    rule_version: u32,
) -> Result<String> {
    let mut hash = Sha256::new();
    // Auto detection can finish in a foreground job while this check runs.
    let discovered;
    let source = match source {
        Some(source) => Some(source),
        None => {
            discovered = crate::flow::effective_source_language(cfg, None, &game.path)?;
            discovered.as_deref()
        }
    };
    let settings = serde_json::json!([
        rule_version,
        game.engine,
        game.js_base,
        game.data_base,
        source,
        target,
        cfg.translation.translate_plugin_params.unwrap_or(true),
        cfg.translation.translate_plugin_sources.unwrap_or(false),
        cfg.translation
            .translate_script_literals
            .as_deref()
            .unwrap_or("allowlist"),
        cfg.extra("display_sinks"),
        cfg.extra("never_sinks"),
        cfg.extra("plugin_commands"),
        cfg.extra("display_variables"),
    ]);
    hash.update(serde_json::to_vec(&settings)?);
    if game.engine == crate::engine::EngineKind::Unity {
        stamp(&mut hash, &crate::engine::unity::scanned_file(game)?)?;
        stamp(&mut hash, &crate::engine::unity::shipped_file(game)?)?;
        return Ok(format!("{:x}", hash.finalize()));
    }
    let data = game.path.join(&game.data_base);
    let mut json = Vec::new();
    let mut mv_wrappers = Vec::new();
    visit(&data, false, &mut |path, kind| {
        if !kind.is_file() && !(kind.is_symlink() && path.is_file()) {
            return Ok(());
        }
        let root_file = path.parent() == Some(data.as_path());
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("csv" | "txt") => stamp(&mut hash, path)?,
            Some("json") if root_file => json.push(path.to_owned()),
            Some("js") if root_file && matches!(game.engine, crate::engine::EngineKind::Mv) => {
                mv_wrappers.push(path.to_owned())
            }
            _ => {}
        }
        Ok(())
    })?;
    // MV's legacy JS wrappers are inputs only when the JSON layout is absent.
    for path in if json.is_empty() { mv_wrappers } else { json } {
        stamp(&mut hash, &path)?;
    }
    let js = game.path.join(&game.js_base);
    for name in ["plugins.js", "rpg_objects.js", "rmmz_objects.js"] {
        stamp(&mut hash, &js.join(name))?;
    }
    visit(&js.join("plugins"), true, &mut |path, _| {
        if path.extension().is_some_and(|ext| ext == "js") {
            stamp(&mut hash, path)?;
        }
        Ok(())
    })?;

    let web = data.parent().expect("game data folder");
    let roots = crate::engine::mvmz::web_roots(&game.path);
    for root in roots.iter().map(PathBuf::as_path).chain([web]) {
        for name in ["package.json", "index.html"] {
            stamp(&mut hash, &root.join(name))?;
        }
    }
    for root in [game.path.as_path(), web] {
        for name in ["img", "audio", "fonts", "icon", "effects"] {
            visit(&root.join(name), false, &mut |path, _| {
                // Extraction uses asset names only. Visiting names avoids
                // invalidating a summary when asset contents are replaced.
                hash_path(&mut hash, path);
                Ok(())
            })?;
        }
        if root == web {
            break;
        }
    }
    stamp(&mut hash, &game.path.join(crate::sinks::POLICY_FILE))?;
    stamp(&mut hash, &crate::sinks::learned_policy_path(&game.path)?)?;
    if let Some(source) = source {
        let coverage = crate::observe::coverage_dir(&game.path, source, target)?;
        visit(&coverage, false, &mut |path, _| {
            if path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("session-"))
            {
                stamp(&mut hash, path)?;
            }
            Ok(())
        })?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn hash_path(hash: &mut Sha256, path: &Path) {
    let bytes = path.as_os_str().as_encoded_bytes();
    hash.update(bytes.len().to_le_bytes());
    hash.update(bytes);
}

fn stamp(hash: &mut Sha256, path: &Path) -> Result<()> {
    hash_path(hash, path);
    match fs::metadata(path) {
        Ok(meta) => {
            let modified = meta.modified()?;
            let elapsed = modified.duration_since(UNIX_EPOCH);
            hash.update([1, u8::from(elapsed.is_ok())]);
            let elapsed = elapsed.unwrap_or_else(|before_epoch| before_epoch.duration());
            hash.update(meta.len().to_le_bytes());
            hash.update(elapsed.as_nanos().to_le_bytes());
        }
        Err(error) if error.kind() == ErrorKind::NotFound => hash.update([0]),
        Err(error) => {
            return Err(error).with_context(|| format!("could not check {}", path.display()))
        }
    }
    Ok(())
}

/// Walk in a deterministic order. Only the plugin lookup follows directory
/// symlinks, and its canonical containment check excludes external trees.
fn visit(
    root: &Path,
    follow_inside: bool,
    file: &mut impl FnMut(&Path, fs::FileType) -> Result<()>,
) -> Result<()> {
    fn walk(
        path: &Path,
        plugin_root: Option<&Path>,
        ancestors: &mut HashSet<PathBuf>,
        file: &mut impl FnMut(&Path, fs::FileType) -> Result<()>,
    ) -> Result<()> {
        let canonical = if let Some(root) = plugin_root {
            let canonical = path.canonicalize()?;
            if !canonical.starts_with(root) || !ancestors.insert(canonical.clone()) {
                return Ok(());
            }
            Some(canonical)
        } else {
            None
        };
        let entries = fs::read_dir(path)?;
        let mut entries = entries.collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_cached_key(|entry| entry.file_name());
        for entry in entries {
            let kind = entry.file_type()?;
            let path = entry.path();
            if let Some(root) = plugin_root.filter(|_| kind.is_symlink()) {
                match path.canonicalize() {
                    Ok(canonical) if canonical.starts_with(root) => {}
                    Ok(_) => continue,
                    Err(error) if error.kind() == ErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                }
            }
            if kind.is_dir() || (plugin_root.is_some() && kind.is_symlink() && path.is_dir()) {
                walk(&path, plugin_root, ancestors, file)?;
            } else {
                file(&path, kind)?;
            }
        }
        if let Some(canonical) = canonical {
            ancestors.remove(&canonical);
        }
        Ok(())
    }

    match fs::metadata(root) {
        Ok(meta) if meta.is_dir() => {
            let canonical = follow_inside.then(|| root.canonicalize()).transpose()?;
            walk(root, canonical.as_deref(), &mut HashSet::new(), file)
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("could not check {}", root.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn current(check: &Check) -> bool {
        check
            .read()
            .unwrap()
            .is_some_and(|summary| check.fingerprint().unwrap() == summary.fingerprint)
    }

    /// The start time is read back after a restart, per game.
    #[test]
    fn start_time_is_kept_per_game() {
        let root = std::env::temp_dir().join(format!("rpgt-started-at-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let game = root.join("game");
        fs::create_dir_all(&game).unwrap();
        let other = root.join("other");
        fs::create_dir_all(&other).unwrap();
        assert!(started_at(&root, &game).is_none());
        note_started(&root, &game).unwrap();
        assert!(started_at(&root, &game).is_some());
        assert!(started_at(&root, &other).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn data_plugins_and_rule_changes_invalidate_the_saved_scan() {
        let temp = crate::platform::tests::TestDir::new();
        let game = temp.0.join("game");
        let data = game.join("data/System.json");
        let plugin = game.join("js/plugins/Fixture.js");
        fs::create_dir_all(data.parent().unwrap()).unwrap();
        fs::create_dir_all(plugin.parent().unwrap()).unwrap();
        fs::write(game.join("js/rmmz_objects.js"), "// engine marker").unwrap();
        fs::write(&data, r#"{"gameTitle":"An unnamed village"}"#).unwrap();
        fs::write(&plugin, "// fixture").unwrap();
        let root = temp.0.join("summaries");
        let check = |cfg| {
            Check::new(
                &root,
                Game::detect(game.to_str().unwrap()).unwrap(),
                cfg,
                None,
                "English".into(),
            )
            .unwrap()
        };
        let initial = check(Settings::default());
        assert!(!current(&initial));
        initial
            .scan(&crate::pipeline::Ctl::default(), &mut PairCaches::default())
            .unwrap();

        assert!(current(&check(Settings::default())));
        fs::write(game.join("readme.txt"), "unrelated").unwrap();
        let mut unrelated_config = Settings::default();
        unrelated_config.insert("batch_strings".into(), 3.into());
        assert!(current(&check(unrelated_config)));

        for path in [&data, &plugin] {
            let before = fs::metadata(path).unwrap().modified().unwrap();
            let file = fs::OpenOptions::new().write(true).open(path).unwrap();
            file.set_modified(before + std::time::Duration::from_secs(2))
                .unwrap();
            let changed = check(Settings::default());
            assert!(!current(&changed), "changed {}", path.display());
            changed
                .scan(&crate::pipeline::Ctl::default(), &mut PairCaches::default())
                .unwrap();
            assert!(current(&check(Settings::default())));
        }

        let next_rules = check(Settings::default());
        let changed_rules = fingerprint(
            &next_rules.game,
            &next_rules.cfg,
            None,
            "English",
            SCAN_RULE_VERSION + 1,
        )
        .unwrap();
        assert_ne!(
            next_rules.read().unwrap().unwrap().fingerprint,
            changed_rules
        );

        let mut extraction_option = Settings::default();
        extraction_option.insert("translate_plugin_params".into(), false.into());
        assert!(!current(&check(extraction_option)));
    }

    #[test]
    fn new_translations_update_cached_progress_without_changing_the_summary() {
        let temp = crate::platform::tests::TestDir::new();
        let game_dir = temp.0.join("game");
        fs::create_dir_all(game_dir.join("data")).unwrap();
        fs::create_dir_all(game_dir.join("js")).unwrap();
        fs::write(game_dir.join("js/rmmz_objects.js"), "// engine marker").unwrap();
        let title = "Un village tranquille";
        fs::write(
            game_dir.join("data/System.json"),
            serde_json::json!({ "gameTitle": title }).to_string(),
        )
        .unwrap();
        let cfg = Settings::from_iter([("source_language".into(), "French".into())]);
        let check = Check::new(
            &temp.0.join("summaries"),
            Game::detect(game_dir.to_str().unwrap()).unwrap(),
            cfg,
            Some("French".into()),
            "English".into(),
        )
        .unwrap();
        let key = crate::lang::cache_file_name("French", "English");
        let mut caches = PairCaches::default();
        caches.0.insert(
            key.clone(),
            TranslationCache::at(temp.0.join("pair.json"), "French", "English").unwrap(),
        );
        let progress = check
            .scan(&crate::pipeline::Ctl::default(), &mut caches)
            .unwrap();
        assert_eq!(progress.percent(), 0);
        let before = fs::read(&check.path).unwrap();
        caches
            .0
            .get_mut(&key)
            .unwrap()
            .put(title, "A quiet village");
        let summary = check.read().unwrap().unwrap();
        assert_eq!(summary.fingerprint, check.fingerprint().unwrap());
        let progress = check.progress(&summary, &mut caches).unwrap();
        assert_eq!(progress.percent(), 100);
        assert_eq!(progress.title.as_deref(), Some("A quiet village"));
        assert_eq!(fs::read(&check.path).unwrap(), before);
    }

    #[test]
    fn cached_line_verdicts_match_live_assessment() {
        let meta = Map::new();
        let mut reviewed = Map::new();
        reviewed.insert("reviewed".into(), true.into());
        for (source, answer, meta) in [
            ("Hello", "Hello", &meta),
            ("Hello", "Hello", &reviewed),
            ("Hello", "Bonjour", &meta),
            (
                "Hello",
                "Here is the translation: This is definitely not a short greeting.",
                &meta,
            ),
            (r"Found %1 and %2!", r"%2 and %1 appeared!", &meta),
            (r"\C[2]Watch out!\C[0]", r"\C[0]Attention !\C[2]", &meta),
            (r"\C[2]Watch out!\C[0]", r"\C[2]Attention !\C[0]", &meta),
        ] {
            let entry = Some((answer, meta));
            assert_eq!(
                Line::new(source, Vec::new(), &EscapeBoundaries::default()).usable(
                    entry,
                    &Default::default(),
                    ("", ""),
                    &[]
                ),
                crate::pipeline::assess(entry, source).0,
                "{source:?} → {answer:?}"
            );
        }
    }

    #[test]
    fn unity_progress_distinguishes_unscanned_mono_from_scanned_empty_and_il2cpp() {
        let root = crate::platform::tests::TestDir::new();
        let mono_dir = root.0.join("MonoGame");
        let il2cpp_dir = root.0.join("Il2cppGame");
        fs::create_dir_all(mono_dir.join("MonoGame_Data/Managed")).unwrap();
        fs::create_dir_all(il2cpp_dir.join("Il2cppGame_Data")).unwrap();
        fs::write(il2cpp_dir.join("GameAssembly.dll"), b"").unwrap();

        let make_game = |path: PathBuf, data: &str| Game {
            path,
            engine: crate::engine::EngineKind::Unity,
            exe: Some("Game.exe".into()),
            title: "Fixture".into(),
            js_base: String::new(),
            data_base: data.into(),
        };
        let mono = make_game(mono_dir.clone(), "MonoGame_Data");
        let il2cpp = make_game(il2cpp_dir.clone(), "Il2cppGame_Data");
        let cfg = crate::config::defaults();
        let ctl = crate::pipeline::Ctl::silent();

        // Unscanned Mono game: 0 lines, marked unscanned.
        let p =
            crate::library::measure_and_retain(&mono, &cfg, None, "English", &ctl, |_| {}).unwrap();
        assert_eq!(p.total, 0);
        assert!(p.unscanned);

        // Unscanned IL2CPP game: 0 lines, NOT marked unscanned (keeps "Play first").
        let p = crate::library::measure_and_retain(&il2cpp, &cfg, None, "English", &ctl, |_| {})
            .unwrap();
        assert_eq!(p.total, 0);
        assert!(!p.unscanned);

        // Mono game after an empty shipped scan for English: 0 lines, NOT unscanned.
        let shipped = crate::engine::unity::shipped_file(&mono).unwrap();
        fs::create_dir_all(shipped.parent().unwrap()).unwrap();
        fs::write(
            &shipped,
            serde_json::json!({
                "version": 2,
                "stamp": "test",
                "neutral": [],
                "locales": [],
                "localized": null,
                "source": null,
                "target": "English",
                "lines": []
            })
            .to_string(),
        )
        .unwrap();
        let p =
            crate::library::measure_and_retain(&mono, &cfg, None, "English", &ctl, |_| {}).unwrap();
        assert_eq!(p.total, 0);
        assert!(!p.unscanned);
        let _ = fs::remove_file(&shipped);
    }
}
