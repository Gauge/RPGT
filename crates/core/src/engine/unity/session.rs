//! One play session: the tools in the game copy, and a translator that answers
//! the running game from the cache first and the selected model second.

use super::lines::{self, Coded};
use super::live_cache::LiveCache;
use super::source::Source;
use crate::activity::{self, ActivityKind, GameRef, GameplayEvent, Severity};
use crate::cache::TranslationCache;
use crate::config::{self, Settings};
use crate::detect::Game;
use crate::engine::EngineKind;
use crate::lang::{self, selection as language};
use crate::pipeline::{Ctl, Guest, Guests, TurnWait};
use crate::runtime::{DownloadStore, Hardware, ManagedSession};
use anyhow::{Context, Result};
use rpgt_unity::{corlibs, install, packages, Batch, Bridge, GameCopy, Launch, Line};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

const PLUGIN: &str = "RPGTTranslate.dll";
/// Lines translated together, so that none waits long for the others.
const BATCH: usize = 24;

/// The translator a session shares with the rest of the app.
#[derive(Clone, Default)]
pub struct Translator {
    /// The game page's languages. Without them, the settings decide.
    pub source: Option<String>,
    pub target: Option<String>,
    /// Coordinates exclusive translator turns and lending to running games.
    pub guests: Arc<Guests>,
    pub session: Arc<ManagedSession>,
    pub hardware: Option<Arc<Hardware>>,
}

/// Ends when dropped: the game's remaining lines stay in their language.
pub(crate) struct Session {
    pub(super) bridge: Option<Bridge>,
    /// How often the game has asked for a translation.
    pub asked: Arc<AtomicUsize>,
    copy: PathBuf,
    game: GameRef,
    ctl: Ctl,
    guests: Arc<Guests>,
    worker: Option<std::thread::JoinHandle<()>>,
}

/// Downloads the tools this game needs, unless they are here already.
pub(crate) fn download(game: &Game, ctl: &Ctl, log: &mut dyn FnMut(&str)) -> Result<()> {
    if game.engine == EngineKind::Unity {
        for tool in tools(game)? {
            fetch(&tool, Some(&ctl.cancellation()), log)?;
        }
    }
    Ok(())
}

fn tools(game: &Game) -> Result<[packages::Package; 2]> {
    tools_at(&game.path)
}

fn tools_at(root: &Path) -> Result<[packages::Package; 2]> {
    super::tools(&rpgt_unity::detect(root)?).map_err(anyhow::Error::msg)
}

fn fetch(
    tool: &packages::Package,
    stop: Option<&AtomicBool>,
    log: &mut dyn FnMut(&str),
) -> Result<PathBuf> {
    let store = DownloadStore::new(config::app_dir());
    let file = store
        .unity_tool(
            tool,
            || log(&format!("Downloading {}", tool.name)),
            || stop.is_some_and(|stop| stop.load(Ordering::Relaxed)),
        )
        .context("Unity games need two tools that RPGT downloads once")?;
    Ok(file.path().to_owned())
}

/// Beside the program, or in the build folder it runs from.
fn plugin() -> Result<PathBuf> {
    let program = std::env::current_exe()?;
    let beside = program.with_file_name(PLUGIN);
    let built = program
        .ancestors()
        .find(|folder| folder.file_name().is_some_and(|name| name == "target"))
        .map(|target| target.join("unity").join(PLUGIN));
    std::iter::once(beside)
        .chain(built)
        .find(|path| path.is_file())
        .with_context(|| format!("{PLUGIN} is missing beside RPGT. Install RPGT again."))
}

pub(crate) enum Play {
    Translated(Box<Session>, Launch, super::failures::LoaderBuild),
    Plain(&'static str),
}

impl Play {
    fn plain(copy: &GameCopy<'_>, reason: &'static str) -> Result<Self> {
        install::disable_loader(copy)?;
        Ok(Self::Plain(reason))
    }
}

impl Session {
    pub(crate) fn live_progress(&self) -> crate::pipeline::LiveProgress {
        self.ctl.live_progress()
    }

    /// Puts the tools and the known translations in the copy and waits for the game.
    pub(crate) fn start(
        game: &Game,
        copy: &Path,
        translator: Option<&Translator>,
        stop: Option<&AtomicBool>,
        log: &mut dyn FnMut(&str),
    ) -> Result<Play> {
        let player = match rpgt_unity::detect(copy) {
            Ok(player) => player,
            Err(error) => {
                super::check_setting(game)?;
                return Err(error.into());
            }
        };
        super::check_play_setting(copy)?;
        let guard = |path: &Path| crate::platform::verify_write(copy, path);
        let guarded = GameCopy::new(copy, &guard);
        let build = super::failures::LoaderBuild::new(&player, &game.path)?;
        if build.failed()? {
            return Play::plain(&guarded, "The translation tools failed to start last time. The game opens without translation. Choose Rebuild for this game to try translation again.");
        }
        let libraries = if player.has_mono_loader_api() {
            None
        } else {
            let Some(package) = corlibs::for_game(&player) else {
                return Play::plain(&guarded, "The translation tools need files that RPGT doesn't have for this Unity version. The game opens without translation.");
            };
            let store = DownloadStore::new(config::app_dir());
            let files = store
                .unity_corlibs(
                    &package,
                    || log("Downloading the Unity files this game needs for translation (11 MB)"),
                    || stop.is_some_and(|stop| stop.load(Ordering::Relaxed)),
                )
                .and_then(|download| corlibs::read(&package, download.path()));
            match files {
                Ok(files) => Some(files),
                Err(error) => {
                    log(&format!(
                        "Could not get the Unity core libraries: {error:#}"
                    ));
                    return Play::plain(&guarded, "The Unity files needed for translation are unavailable. The game opens without translation. Check your internet connection and try Play again.");
                }
            }
        };
        let mut translator = translator.cloned().unwrap_or_default();
        let cfg = config::try_load_config()?;
        let target = match &translator.target {
            Some(target) => target.clone(),
            None => copy_target(copy, &cfg)?,
        };
        translator.target = Some(target.clone());
        let mut source = Source::new(game, translator.source.as_deref(), &target)?;
        let chosen = source.chosen(&cfg);
        let source = source.read(&cfg, &game.path, &lines::read(&game.path)?)?;
        install_tools(copy, &guarded, &target, libraries, stop, log)?;

        // With an explicit language, the game asks for nothing in another
        // script. Automatic play can revise its source as new text appears.
        seed(
            game,
            &guarded,
            chosen.as_deref(),
            source.as_deref(),
            &target,
            log,
        )?;

        let session = Self::listen(game, copy, translator)?;
        let bridge = session.bridge.as_ref().expect("a new session");
        let launch = Launch::new(&player, bridge.connection(), fit(&cfg));
        install::start_session(&guarded, &launch)?;
        Ok(Play::Translated(Box::new(session), launch, build))
    }

    pub(super) fn listen(game: &Game, copy: &Path, translator: Translator) -> Result<Self> {
        let (queue, batches) = mpsc::channel();
        let asked = Arc::new(AtomicUsize::new(0));
        let guests = translator.guests.clone();
        let bridge = Bridge::start(Arc::new(Queue {
            batches: queue,
            asked: asked.clone(),
            guests: guests.clone(),
        }))?;
        let ctl = Ctl::silent();
        let target = translator.target.as_deref().unwrap_or_default();
        let mut source = Source::new(game, translator.source.as_deref(), target)?;
        let cfg_path = config::config_path();
        let cfg_rev = crate::cache::file_revision(&cfg_path)?;
        let cfg = config::try_load_config()?;
        source.read_files(&cfg, game, &ctl);
        let lines = lines::Store::new(&game.path)?;
        let game_key = crate::cache::game_key(&game.path)?;
        let worker = Worker {
            source,
            game: game.clone(),
            game_key,
            translator,
            ctl: ctl.clone(),
            failed: HashSet::new(),
            failed_with: String::new(),
            batches,
            place: None,
            cache: LiveCache::default(),
            lines,
            config: Some((cfg_rev, cfg)),
            noted_pair: None,
        };
        Ok(Self {
            bridge: Some(bridge),
            asked,
            copy: copy.to_owned(),
            game: game.into(),
            ctl,
            guests,
            worker: Some(std::thread::spawn(move || worker.run())),
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        (self.ctl.cancel_trigger())();
        self.guests.notify();
        // The worker ends with the bridge.
        drop(self.bridge.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let guard = |path: &Path| crate::platform::verify_write(&self.copy, path);
        // Left behind, its files name a server that is gone. The next start replaces them.
        let unfit = install::end_session(&GameCopy::new(&self.copy, &guard)).unwrap_or_default();
        if let Some(first) = unfit.first() {
            activity::problem(
                Some(&self.game),
                Severity::Warning,
                &format!(
                    "Translated text was larger than its place in the game ({}×), such as: {first}",
                    unfit.len()
                ),
                "It was shown whole, and may cover what is beside it.",
            );
        }
    }
}

/// The text fitting settings that Unity's text has a use for.
fn fit(cfg: &Settings) -> serde_json::Value {
    let mut fit = crate::engine::mvmz::textfit::params(cfg);
    if let Some(fit) = fit.as_object_mut() {
        for rpg_maker_only in ["fitMessages", "excludedWindows", "cellWidths"] {
            fit.remove(rpg_maker_only);
        }
    }
    fit
}

/// The copy was made for one language, whatever the settings say now.
fn copy_target(copy: &Path, cfg: &Settings) -> Result<String> {
    let configured = language::target_language(cfg);
    let made_for = crate::workdir::read_source(copy)?.and_then(|source| source.target);
    Ok(made_for
        .filter(|key| *key != lang::canonical_lang_key(&configured))
        .unwrap_or(configured))
}

fn install_tools(
    root: &Path,
    copy: &GameCopy<'_>,
    target: &str,
    libraries: Option<packages::Files>,
    stop: Option<&AtomicBool>,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let plugin = std::fs::read(plugin()?)?;
    let mut files = packages::collect(&tools_at(root)?, &plugin, |tool| fetch(tool, stop, log))?;
    if let Some((font, licence)) = crate::engine::mvmz::textfit::display_font(target) {
        packages::add_font(&mut files, font, licence);
    }
    if let Some(libraries) = libraries {
        corlibs::add(&mut files, libraries)?;
    }
    install::install(copy, &files)?;
    Ok(())
}

fn seed(
    game: &Game,
    copy: &GameCopy<'_>,
    chosen: Option<&str>,
    source: Option<&str>,
    target: &str,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let code = lang::canonical_lang_key(target);
    let code = lang::code(target).unwrap_or(&code);
    install::configure(copy, chosen.and_then(lang::code).unwrap_or("auto"), code)?;
    let known = source
        .map(|source| known(&game.path, source, target))
        .transpose()?
        .unwrap_or_default();
    log(&format!("{} translation entries ready", known.len()));
    install::translations(
        copy,
        code,
        known.iter().map(|(from, to)| (from.as_str(), to.as_str())),
    )?;
    Ok(())
}

/// Publish the same file Play uses, on the checked working copy only.
pub(crate) fn publish(
    game: &Game,
    copy: &Path,
    cfg: &Settings,
    source: &str,
    target: &str,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    if source.is_empty() || language::same_language(source, target) {
        return Ok(());
    }
    let guard = |path: &Path| crate::platform::verify_write(copy, path);
    let guarded = GameCopy::new(copy, &guard);
    if !install::is_installed(copy) {
        install_tools(&game.path, &guarded, target, None, None, log)?;
    }
    let chosen = language::source_language(cfg, None);
    seed(
        game,
        &guarded,
        (!chosen.is_empty()).then_some(chosen.as_str()),
        Some(source),
        target,
        log,
    )
}

/// Shipped and seen lines share one cache answer and as many exact plugin
/// lookup forms as needed. The snapshot belongs to one language pair.
pub(super) fn known(game: &Path, source: &str, target: &str) -> Result<Vec<(String, String)>> {
    if language::same_language(source, target) {
        return Ok(Vec::new());
    }
    let seen = lines::read(game)?;
    let shipped = super::shipped::read(game)?.filter(|record| {
        record
            .source
            .as_ref()
            .is_some_and(|chosen| language::same_language(chosen, source))
            && language::same_language(&record.target, target)
    });
    let shipped = shipped.iter().flat_map(|record| &record.lines);
    let places: HashMap<String, usize> = seen
        .iter()
        .enumerate()
        .map(|(index, line)| (Coded::new(&lines::display(line)).text, index))
        .collect();
    let cache = TranslationCache::for_game(game, source, target)?;
    let mut written = HashSet::new();
    let mut answers = Vec::new();
    for raw in shipped.chain(&seen) {
        let expanded = lines::display(raw);
        let coded = Coded::new(&expanded);
        let index = places.get(&coded.text).copied();
        let Some(answer) = answer_raw(&cache, index, raw, &coded) else {
            continue;
        };
        if written.insert(raw.clone()) {
            answers.push((raw.clone(), lines::matching_layout(raw, &answer)));
        }
        if expanded.as_ref() != raw && written.insert(expanded.to_string()) {
            answers.push((expanded.to_string(), answer.clone()));
        }
        let literal = |text: &str| text.replace('\r', r"\r").replace('\n', r"\n");
        if expanded.contains(['\r', '\n']) {
            let literal_source = literal(&expanded);
            if written.insert(literal_source.clone()) {
                answers.push((literal_source, literal(&answer)));
            }
        }
    }
    Ok(answers)
}

fn answer_raw(
    cache: &TranslationCache,
    index: Option<usize>,
    raw: &str,
    coded: &Coded,
) -> Option<String> {
    if let Some(answer) = lines::answer(cache, index, &coded.text) {
        return Some(coded.restore(&answer));
    }
    // Older seen lists could have a cache key with unexpanded escapes.
    let old = Coded::new(raw);
    let answer = (old.text != coded.text)
        .then(|| lines::answer(cache, index, &old.text))
        .flatten()?;
    Some(lines::display(&old.restore(&answer)).into_owned())
}

struct Queue {
    batches: mpsc::Sender<Batch>,
    asked: Arc<AtomicUsize>,
    guests: Arc<Guests>,
}

impl rpgt_unity::Translator for Queue {
    fn translate(&self, batch: Batch) {
        // After the session, the lines are dropped with the error.
        self.asked.fetch_add(1, Ordering::Relaxed);
        let _ = self.batches.send(batch);
        self.guests.notify();
    }
}

struct Worker {
    game: Game,
    game_key: String,
    translator: Translator,
    ctl: Ctl,
    /// Not asked again until the model or the source language changes.
    failed: HashSet<String>,
    failed_with: String,
    source: Source,
    batches: mpsc::Receiver<Batch>,
    /// Kept while lines wait for the model.
    place: Option<Guest>,
    cache: LiveCache,
    lines: lines::Store,
    config: Option<(Option<crate::cache::FileRevision>, Settings)>,
    noted_pair: Option<(String, String)>,
}

impl Worker {
    fn run(mut self) {
        let mut waiting: Vec<Line> = Vec::new();
        loop {
            if waiting.is_empty() {
                let Ok(batch) = self.batches.recv() else {
                    if self.source.is_unclear() {
                        activity::problem(
                            Some(&GameRef::from(&self.game)),
                            Severity::Warning,
                            "The game's text was not translated",
                            language::PICK_SOURCE,
                        );
                    }
                    return;
                };
                waiting = batch.lines;
            }
            waiting.extend(self.batches.try_iter().flat_map(|batch| batch.lines));
            waiting.retain(Line::wanted);
            // The newest are what the player is looking at.
            let lines = waiting.split_off(waiting.len().saturating_sub(BATCH));
            if lines.is_empty() || self.ctl.cancelled() {
                self.place = None;
                continue;
            }
            // Lines left without an answer are dropped, so the game asks again.
            match self.answer(lines) {
                Ok(left) => waiting.extend(left),
                Err(error) if !self.ctl.cancelled() => activity::problem(
                    Some(&GameRef::from(&self.game)),
                    Severity::Warning,
                    &format!("Text in the game could not be translated: {error:#}"),
                    "The game keeps running and asks again.",
                ),
                Err(_) => {}
            }
        }
    }

    fn load_config(&mut self) -> Result<Settings> {
        let rev = crate::cache::file_revision(&config::config_path())?;
        if let Some((prev, cfg)) = &self.config {
            if *prev == rev {
                return Ok(cfg.clone());
            }
        }
        let cfg = config::try_load_config()?;
        self.config = Some((rev, cfg.clone()));
        Ok(cfg)
    }

    /// Returns lines that still wait for the model when the game asks for more.
    fn answer(&mut self, asked: Vec<Line>) -> Result<Vec<Line>> {
        let place = self.place.take();
        // Reload only when config.json changed: the player may have chosen another model.
        let mut cfg = self.load_config()?;
        let target = self.translator.target.clone().unwrap_or_default();
        let mut waiting: Vec<(Line, Coded, Option<usize>)> = Vec::new();
        for line in asked {
            let coded = Coded::new(&lines::display(line.text()));
            if lines::is_translatable(&coded.text) {
                waiting.push((line, coded, None));
            } else {
                line.refuse();
            }
        }
        self.lines
            .add(waiting.iter().map(|(line, _, _)| line.text()))?;
        for (line, _, index) in &mut waiting {
            *index = self.lines.index_of(line.text());
        }
        let Some(source) = self
            .source
            .read(&cfg, &self.game.path, self.lines.lines())?
        else {
            if !self.source.is_reading_files() {
                return Ok(Vec::new());
            }
            // They are answered as soon as their language is known.
            std::thread::sleep(FILES);
            return Ok(waiting.into_iter().map(|(line, _, _)| line).collect());
        };
        // Only the player can have chosen it.
        if language::same_language(&source, &target) {
            waiting.into_iter().for_each(|(line, _, _)| line.refuse());
            return Ok(Vec::new());
        }
        cfg.insert("source_language".into(), source.clone().into());
        cfg.insert("target_language".into(), target.clone().into());

        answer_known(
            &mut waiting,
            self.cache.read(&self.game.path, &source, &target)?,
        );
        // The others stay open, in case the language found so far is wrong.
        waiting.retain(|(_, coded, _)| {
            crate::scriptcheck::may_be_source(&coded.text, &source, &target)
        });
        if waiting.is_empty() {
            return Ok(Vec::new());
        }
        let hardware = if matches!(config::translator(&cfg), Ok(config::Translator::Managed(_))) {
            let detect = || Arc::new(Hardware::detect());
            Some(self.translator.hardware.get_or_insert_with(detect).clone())
        } else {
            None
        };
        let blocked = crate::autofix::hardware_reason(&cfg, hardware.as_deref()).is_some();
        if !crate::autofix::enabled_for(&cfg, &self.game_key, true, blocked) {
            return Ok(Vec::new());
        }
        let model = format!("{} {source}", crate::flow::translator_name(&cfg));
        if model != self.failed_with {
            self.failed.clear();
            self.failed_with = model;
            self.ctl.model_checked = false;
        }
        let guests = self.translator.guests.clone();
        let mut place = place.unwrap_or_else(|| guests.enter());
        let mut extra_batch: Option<Batch> = None;
        let (waited, _turn) = match place.wait_for_turn(
            &guests,
            || self.ctl.cancelled(),
            || match self.batches.try_recv() {
                Ok(batch) => {
                    extra_batch = Some(batch);
                    true
                }
                Err(_) => false,
            },
        ) {
            TurnWait::Cancelled => return Ok(Vec::new()),
            TurnWait::Interrupted => {
                self.place = Some(place);
                let left = waiting.into_iter().map(|(line, _, _)| line);
                let extra = extra_batch.into_iter().flat_map(|batch| batch.lines);
                return Ok(left.chain(extra).collect());
            }
            TurnWait::Turn(guard, waited) => (waited, Some(guard)),
            TurnWait::Served => (true, None),
        };
        if waited {
            // Translate may have finished some of them meanwhile.
            answer_known(
                &mut waiting,
                self.cache.read(&self.game.path, &source, &target)?,
            );
        }
        let texts = waiting.iter().map(|(_, coded, _)| coded.text.clone());
        let only: HashSet<String> = texts.filter(|text| !self.failed.contains(text)).collect();
        if only.is_empty() {
            return Ok(Vec::new());
        }
        let scan = super::Scan::from_seen(self.lines.seen_for_coded(&only));
        let started = Instant::now();
        // The game gets each answer once it is checked, before it is saved.
        let waiting = Arc::new(Mutex::new(waiting));
        let open = waiting.clone();
        let mut ctl = self.ctl.clone();
        ctl.start_live_batch();
        place.track(&ctl);
        let checked = std::mem::take(&mut self.ctl.model_checked);
        ctl.game_noted = self
            .noted_pair
            .as_ref()
            .is_some_and(|(s, t)| s == &source && t == &target);
        ctl.answered = Some(Arc::new(move |cache| {
            answer_known(&mut lock(&open), cache);
        }));
        let stats = crate::flow::translate_set_with_scan(
            &self.game,
            &cfg,
            (&source, &target),
            &only,
            Some(&scan),
            &mut |_| {},
            &ctl,
            hardware
                .as_deref()
                .map(|hardware| (self.translator.session.as_ref(), hardware)),
            None,
        );
        ctl.clear_current_section();
        let stats = stats?;
        if self.ctl.cancelled() {
            return Ok(Vec::new());
        }
        if stats.pending > 0 {
            self.noted_pair = Some((source.clone(), target.clone()));
        }
        let waiting = lock(&waiting);
        let left = waiting.iter().map(|(_, coded, _)| coded.text.clone());
        let left: HashSet<String> = left.filter(|text| only.contains(text)).collect();
        activity::emit(Some(&GameRef::from(&self.game)), || {
            ActivityKind::Gameplay(GameplayEvent::AutoFix {
                lines: only.len(),
                fixed: only.len() - left.len(),
                couldnt: left.len(),
                improve: None,
                retried: 0,
                millis: started.elapsed().as_millis() as u64,
                asked: None,
                translate_millis: None,
                skipped: Default::default(),
                requests: stats.summary.as_ref().map(|summary| summary.calls),
                slots: None,
            })
        });
        // Unchecked, it may be the model that failed. It is checked before they are asked again.
        self.ctl.model_checked = !checked || left.is_empty();
        if !checked {
            self.failed.extend(left);
        }
        Ok(Vec::new())
    }
}

/// How often lines look whether their language is known.
const FILES: Duration = Duration::from_millis(200);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn answer_known(waiting: &mut Vec<(Line, Coded, Option<usize>)>, cache: &TranslationCache) {
    waiting.retain_mut(|(line, coded, index)| {
        let answer = answer_raw(cache, *index, line.text(), coded);
        !answer.is_some_and(|answer| line.answer(&lines::matching_layout(line.text(), &answer)))
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_plugin_gets_the_text_fitting_settings() {
        let cfg = serde_json::json!({ "text_fit_enabled": false, "text_fit_min_font_size": 14 });
        let cfg: super::Settings = serde_json::from_value(cfg).unwrap();
        assert_eq!(
            super::fit(&cfg),
            serde_json::json!({
                "enabled": false, "minFontSize": 14, "fitSingleLine": true, "fitMultiLine": true
            })
        );
    }
}
