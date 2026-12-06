//! The lines seen during play, and the form the translation pipeline gets.

use crate::cache::TranslationCache;
use crate::extract::Seg;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

/// The name of the list in scans and translations.
pub(super) const FILE: &str = "lines";
pub(super) const SHIPPED: &str = "game text";

pub(super) fn shipped_location(text: &str) -> Vec<Seg> {
    vec![Seg::Key(crate::rpgmaker::text_key(text))]
}

pub(super) use rpgt_unity::assets::display_text as display;

/// Keep the escaped lookup's line breaks in the form the game passed in.
/// The expanded lookup gets actual control characters.
pub(super) fn matching_layout(source: &str, answer: &str) -> String {
    let mut answer = answer.to_owned();
    for (ch, literal) in [('\n', r"\n"), ('\r', r"\r"), ('\t', r"\t")] {
        if !source.contains(ch) && source.contains(literal) {
            answer = answer.replace(ch, literal);
        }
    }
    answer
}

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Seen {
    version: u32,
    /// As the game asked for them, in the order first seen. Only ever added to,
    /// because a line's place is its identity in the translation cache.
    lines: Vec<String>,
}

#[derive(Serialize)]
struct SeenRef<'a> {
    version: u32,
    lines: &'a [String],
}

#[cfg(test)]
static READ_COUNTS: std::sync::LazyLock<std::sync::Mutex<HashMap<PathBuf, usize>>> =
    std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(super) fn read_count(game: &Path) -> usize {
    let Ok(path) = crate::game_store::unity_lines(game) else {
        return 0;
    };
    READ_COUNTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&path)
        .copied()
        .unwrap_or(0)
}

fn read_at(path: &Path) -> Result<Vec<String>> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    #[cfg(test)]
    {
        *READ_COUNTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(path.to_path_buf())
            .or_default() += 1;
    }
    let seen: Seen = crate::config::parse_versioned(&bytes, "list of lines", VERSION.into())?;
    Ok(seen.lines)
}

pub(super) fn read(game: &Path) -> Result<Vec<String>> {
    let path = crate::game_store::unity_lines(game)?;
    read_at(&path)
}

/// In-memory seen-lines store for a live play session. Keeps the list and a
/// text→index map so batches append new lines without re-reading and re-parsing
/// `lines.json` (unless another process modified it on disk). Existing indexes
/// never change (A2).
pub(super) struct Store {
    path: PathBuf,
    lines: Vec<String>,
    index: HashMap<String, usize>,
    first_coded: HashMap<String, usize>,
    revision: Option<crate::cache::FileRevision>,
    loaded: bool,
}

impl Store {
    pub(super) fn new(game: &Path) -> Result<Self> {
        Ok(Self {
            path: crate::game_store::unity_lines(game)?,
            lines: Vec::new(),
            index: HashMap::new(),
            first_coded: HashMap::new(),
            revision: None,
            loaded: false,
        })
    }

    fn reload_locked(&mut self, current: Option<crate::cache::FileRevision>) -> Result<()> {
        let lines = read_at(&self.path)?;
        self.index.clear();
        self.first_coded.clear();
        for (idx, raw) in lines.iter().enumerate() {
            self.index.entry(raw.clone()).or_insert(idx);
            let coded = Coded::new(&display(raw)).text;
            self.first_coded.entry(coded).or_insert(idx);
        }
        self.lines = lines;
        self.revision = current;
        self.loaded = true;
        Ok(())
    }

    /// Appends any unseen lines under the file lock without re-reading
    /// `lines.json` when our in-memory snapshot matches the on-disk revision.
    pub(super) fn add<'a>(&mut self, new: impl Iterator<Item = &'a str>) -> Result<()> {
        let candidates: Vec<&str> = new.collect();
        if !self.loaded {
            let current = crate::cache::file_revision(&self.path)?;
            self.reload_locked(current)?;
        }
        let has_new = candidates
            .iter()
            .any(|line| !self.index.contains_key(*line));
        if !has_new {
            let current = crate::cache::file_revision(&self.path)?;
            if current != self.revision {
                self.reload_locked(current)?;
            } else {
                return Ok(());
            }
        }
        fs::create_dir_all(self.path.parent().context("no state folder")?)?;
        let _lock = crate::config::lock_file(&self.path.with_extension("lock"))?;
        let current = crate::cache::file_revision(&self.path)?;
        if current != self.revision {
            self.reload_locked(current)?;
        }
        let before = self.lines.len();
        for line in candidates {
            if !self.index.contains_key(line) {
                let idx = self.lines.len();
                let owned = line.to_owned();
                let coded = Coded::new(&display(line)).text;
                self.first_coded.entry(coded).or_insert(idx);
                self.index.insert(owned.clone(), idx);
                self.lines.push(owned);
            }
        }
        if self.lines.len() > before {
            let seen = SeenRef {
                version: VERSION,
                lines: &self.lines,
            };
            crate::config::atomic_write(&self.path, &serde_json::to_vec(&seen)?)?;
            self.revision = crate::cache::file_revision(&self.path)?;
        }
        Ok(())
    }

    pub(super) fn lines(&self) -> &[String] {
        &self.lines
    }

    pub(super) fn index_of(&self, raw: &str) -> Option<usize> {
        self.index.get(raw).copied()
    }

    /// Returns `(index, raw)` pairs for `only` matching the exact earliest-seen
    /// order that `Scan::live` produces, without reading `lines.json`.
    pub(super) fn seen_for_coded(&self, only: &HashSet<String>) -> Vec<(usize, String)> {
        let mut pairs: Vec<(usize, String)> = only
            .iter()
            .filter_map(|text| {
                let idx = *self.first_coded.get(text)?;
                Some((idx, self.lines[idx].clone()))
            })
            .collect();
        pairs.sort_unstable_by_key(|(idx, _)| *idx);
        pairs
    }
}

/// Adds the new ones and returns the whole list.
#[cfg(test)]
pub(super) fn add<'a>(game: &Path, new: impl Iterator<Item = &'a str>) -> Result<Vec<String>> {
    let path = crate::game_store::unity_lines(game)?;
    fs::create_dir_all(path.parent().context("no state folder")?)?;
    let _lock = crate::config::lock_file(&path.with_extension("lock"))?;
    let mut lines = read_at(&path)?;
    let before = lines.len();
    let mut known: HashSet<String> = lines.iter().cloned().collect();
    for line in new {
        if known.insert(line.to_owned()) {
            lines.push(line.to_owned());
        }
    }
    let seen = Seen {
        version: VERSION,
        lines,
    };
    if seen.lines.len() > before {
        crate::config::atomic_write(&path, &serde_json::to_vec(&seen)?)?;
    }
    Ok(seen.lines)
}

/// Whether text that the game shows can be translated. A slash makes a value in
/// a game's files look like a path. On the screen it is part of `Level 3/10`.
pub(super) fn is_translatable(text: &str) -> bool {
    let path = text.starts_with('/') || text.ends_with('/') || text.contains("://");
    let shown = text.replace('/', " ");
    !rpgt_unity::too_many_numbers(text)
        && (crate::engine::is_translatable(text)
            || !path && shown != text && crate::engine::is_translatable(&shown))
}

/// A line with Unity's codes written as RPG Maker's, which the pipeline
/// already protects: tags as `\C[1]`, numbers as `\V[1]`. Tags around the
/// whole line are left out.
pub(super) struct Coded {
    pub text: String,
    before: String,
    after: String,
    codes: Vec<(String, String)>,
}

impl Coded {
    pub fn new(line: &str) -> Self {
        let mut codes = rpgt_unity::codes(line);
        let (mut inner, mut before, mut after) = (line, String::new(), String::new());
        while let Some(code) = codes.first().filter(|code| code.starts_with('<')) {
            let Some(rest) = inner.strip_prefix(*code) else {
                break;
            };
            before.push_str(code);
            inner = rest;
            codes.remove(0);
        }
        while let Some(code) = codes.last().filter(|code| code.starts_with('<')) {
            let Some(rest) = inner.strip_suffix(*code) else {
                break;
            };
            after.insert_str(0, code);
            inner = rest;
            codes.pop();
        }
        let mut coded = Self {
            text: String::with_capacity(inner.len()),
            before,
            after,
            codes: Vec::new(),
        };
        let mut number = 0;
        for code in codes {
            let (start, end) = inner.split_once(code).expect("codes are parts of the line");
            let name = if code.starts_with('<') { 'C' } else { 'V' };
            let token = loop {
                number += 1;
                let token = format!("\\{name}[{number}]");
                if !line.contains(&token) {
                    break token;
                }
            };
            coded.text += start;
            coded.text += &token;
            coded.codes.push((token, code.to_owned()));
            inner = end;
        }
        coded.text += inner;
        coded
    }

    pub fn restore(&self, answer: &str) -> String {
        let mut text = answer.to_owned();
        for (token, code) in &self.codes {
            text = text.replace(token, code);
        }
        format!("{}{text}{}", self.before, self.after)
    }
}

/// The cached answer to `text`, if it can be shown. `index` is its place in
/// the list, where the player may have edited it.
pub(super) fn answer(cache: &TranslationCache, index: Option<usize>, text: &str) -> Option<String> {
    let at = |file, path: &[Seg]| {
        cache
            .override_at(&crate::cache::location_key(file, path, None), text)
            .map(|(answer, _)| answer)
    };
    let answer = at(SHIPPED, &shipped_location(text))
        .or_else(|| index.and_then(|index| at(FILE, &[Seg::Idx(index)])))
        .or_else(|| cache.get(text))?;
    let usable = answer != text
        && !answer.trim().is_empty()
        && crate::codes::EscapeBoundaries::default().safe(text, answer);
    usable.then(|| crate::engine::mvmz::data::keep_layout(text, answer))
}
