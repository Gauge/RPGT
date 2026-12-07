//! The language a game is translated from. What was seen so far may be a menu
//! in another language than the rest, so an automatic choice is only the best
//! one yet: new text can change it, and it is never the language translated to.

use super::lines::Coded;
use crate::config::Settings;
use crate::detect::Game;
use crate::flow as language;
use crate::pipeline::Ctl;
use crate::scriptcheck;
use anyhow::Result;
use std::path::Path;
use std::sync::mpsc;

pub(super) struct Source {
    /// The player's choice for this game, if not automatic.
    pinned: Option<String>,
    target: String,
    found: Option<String>,
    title: Option<String>,
    provisional: Option<String>,
    /// How many of the seen lines were read.
    read: usize,
    /// Those that aren't in the target language already.
    texts: Vec<String>,
    /// The languages of the game's files, once they are read.
    languages: Vec<String>,
    files: Option<mpsc::Receiver<Vec<String>>>,
}

impl Source {
    pub fn new(game: &Game, pinned: Option<&str>, target: &str) -> Result<Self> {
        // An automatic choice from an earlier session.
        let found = language::game_source_language(&Settings::default(), None, &game.path)?;
        Ok(Self {
            pinned: pinned.map(str::to_owned),
            target: target.to_owned(),
            found: found.filter(|found| !language::same_language(found, target)),
            title: super::product_title(&game.path.join(&game.data_base)),
            provisional: None,
            read: 0,
            texts: Vec::new(),
            languages: Vec::new(),
            files: None,
        })
    }

    /// The first menu is often too short to tell its language. The game's files
    /// tell it while the game starts.
    pub fn read_files(&mut self, cfg: &Settings, game: &Game, ctl: &Ctl) {
        if self.found.is_some() || self.chosen(cfg).is_some() {
            return;
        }
        let (game, target, ctl) = (game.clone(), self.target.clone(), ctl.clone());
        let (send, files) = mpsc::channel();
        self.files = Some(files);
        std::thread::spawn(move || {
            // The game goes first.
            let _ = crate::platform::lower_thread_priority();
            let found = super::shipped::languages(&game, &target, &ctl);
            let _ = send.send(found.unwrap_or_default());
        });
    }

    pub fn is_reading_files(&self) -> bool {
        self.files.is_some()
    }

    pub fn chosen(&self, cfg: &Settings) -> Option<String> {
        let chosen = language::source_language(cfg, self.pinned.as_deref());
        (!chosen.is_empty()).then_some(chosen)
    }

    /// `seen` is the whole list of lines, which only grows.
    pub fn read(&mut self, cfg: &Settings, game: &Path, seen: &[String]) -> Result<Option<String>> {
        if let Some(chosen) = self.chosen(cfg) {
            return Ok(Some(chosen));
        }
        let before = self.texts.len();
        let new = seen
            .iter()
            .skip(self.read)
            .map(|line| Coded::new(&super::lines::display(line)).text);
        let new = new.filter(|text| !scriptcheck::written_in(text, &self.target));
        self.texts.extend(new);
        self.read = seen.len();
        let files = self.files.as_ref().map(mpsc::Receiver::try_recv);
        let read = files.filter(|read| *read != Err(mpsc::TryRecvError::Empty));
        let files_read = read.is_some();
        if let Some(read) = read {
            self.languages = read.unwrap_or_default();
            self.files = None;
        }
        if self.texts.len() > before || files_read {
            let found = scriptcheck::source_so_far(&self.texts, &self.target);
            if found.is_some() && found != self.found {
                language::save_detected_source(game, found.as_deref().unwrap_or_default())?;
                self.found = found;
            }
            // The game's title and files can tell the language of a short menu.
            // Keep that decision in this session until the actual text is enough.
            self.provisional = if self.found.is_none() {
                let title = self.title.as_deref().and_then(|title| {
                    scriptcheck::source_from_title(title, &self.texts, &self.target)
                });
                title.or_else(|| self.shown_language()).or_else(|| {
                    let menu = || scriptcheck::source_of_menu(&self.texts, &self.target);
                    self.files.is_none().then(menu).flatten()
                })
            } else {
                None
            };
        }
        Ok(self.found.as_ref().or(self.provisional.as_ref()).cloned())
    }

    /// Which of the languages in the game's files most of the text can be in.
    fn shown_language(&self) -> Option<String> {
        let shown = self.languages.iter().find(|language| {
            let texts = self.texts.iter();
            let count = texts.filter(|text| scriptcheck::has_script_of(text, language));
            count.count() * 2 > self.texts.len()
        });
        shown.cloned()
    }

    /// Text was seen that is not in the target language, but not which it is.
    pub fn is_unclear(&self) -> bool {
        self.found.is_none()
            && self.provisional.is_none()
            && scriptcheck::detect_source_locally(&self.texts)
                .is_none_or(|found| !language::same_language(&found, &self.target))
            && !self.texts.is_empty()
    }
}
