//! Character context shared by Translate, the editor and scene-based review.

mod clues;
#[cfg(test)]
mod guess_tests;
#[cfg(test)]
mod typed_label_tests;
mod typed_labels;

use crate::{config::Settings, llm::CharacterExchange};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{ensure, Context, Result};
use chrono::{DateTime, FixedOffset};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::{
    cache::TranslationCache,
    detect::Game,
    engine::mvmz::scenes,
    extract,
    llm::Llm,
    pipeline::scene::{self, Scene},
    resources::{self, Character, ResourceFile},
    rpgmaker::text_key,
};

const MIN_LINES: usize = 3;
const MAX_INFERRED: usize = 40;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Authority {
    Inferred,
    Game,
    User,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pronouns {
    pub value: String,
    pub authority: Authority,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_at: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub name: String,
    pub target_name: String,
    pub pronouns: String,
    pub pronoun_source: &'static str,
    pub note: String,
    pub spoken: usize,
    pub mentioned: usize,
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Candidate {
    profile: String,
    spoken: usize,
    mentioned: usize,
    spoken_examples: Vec<String>,
    mentioned_examples: Vec<(Option<String>, String)>,
    guess: Option<clues::Guess>,
}

/// Character candidates and per-line mentions derived from the game's scan.
/// Depends only on the game files, not on the per-pair resource file, so a
/// play session builds it once and shares it across Auto fix rounds.
#[derive(Debug)]
pub(crate) struct Scanned {
    candidates: BTreeMap<String, Candidate>,
    names_by_line: HashMap<String, Vec<String>>,
    mentions_by_line: HashMap<String, Vec<String>>,
    typed_speakers: HashMap<String, String>,
    matcher: NameMatcher,
}

#[cfg(test)]
impl PartialEq for Scanned {
    fn eq(&self, other: &Self) -> bool {
        self.candidates == other.candidates
            && self.names_by_line == other.names_by_line
            && self.mentions_by_line == other.mentions_by_line
            && self.typed_speakers == other.typed_speakers
    }
}

#[derive(Debug)]
struct NameAlias {
    text: String,
    names: BTreeSet<String>,
    word: Option<regex::Regex>,
}

#[derive(Debug)]
struct NameMatcher {
    set: regex::RegexSet,
    aliases: Vec<NameAlias>,
    aliases_by_first: HashMap<char, Vec<usize>>,
    actor_codes: regex::Regex,
    actors_by_id: HashMap<usize, String>,
}

impl NameMatcher {
    fn appearances(&self, text: &str, label_end: usize) -> (Vec<&str>, usize) {
        let mut matches: Vec<_> = self
            .set
            .matches(text)
            .iter()
            .flat_map(|i| {
                let alias = &self.aliases[i];
                let start = match &alias.word {
                    Some(word) => word.find_iter(text).last().map(|hit| hit.start()),
                    None => text.rfind(&alias.text),
                }
                .expect("matched name");
                alias
                    .names
                    .iter()
                    .map(move |name| (start, start + alias.text.len(), name.as_str()))
            })
            .collect();
        matches.extend(self.actor_codes.captures_iter(text).filter_map(|capture| {
            let name = self.actors_by_id.get(&capture[1].parse::<usize>().ok()?)?;
            let hit = capture.get(0)?;
            Some((hit.start(), hit.end(), name.as_str()))
        }));
        matches.sort_unstable();
        let label_names = matches.partition_point(|(start, _, _)| *start < label_end);
        (
            matches.into_iter().map(|(_, _, name)| name).collect(),
            label_names,
        )
    }
}

struct LineMatch<'a> {
    names: Vec<&'a str>,
    label_names: usize,
    typed_speaker: Option<&'a str>,
    body: &'a str,
    bare_name: bool,
}

fn scan_lines<'a>(
    lines: &[&'a scene::Line],
    matcher: &'a NameMatcher,
    rules: Option<&crate::runtime::GenderClues>,
    counts: &mut clues::Counts<'a>,
    mut apply: impl FnMut(usize, &'a scene::Line, LineMatch<'a>),
) {
    let mut start = 0;
    for message in lines.chunk_by(|left, right| typed_labels::same_message(left, right)) {
        let mut typed_speaker = None;
        for (offset, &line) in message.iter().enumerate() {
            let mut label_end = 0;
            if let Some((name, end)) = typed_labels::for_row(matcher, line) {
                typed_speaker = Some(name);
                label_end = end;
            }
            let body = &line.source[label_end..];
            let (names, label_names) = matcher.appearances(&line.source, label_end);
            let speaker = typed_speaker.or_else(|| line.speaker.as_ref()?.name.as_deref());
            if let Some(rules) = rules {
                counts.record(rules, body, speaker, &names[label_names..]);
            }
            if !names.is_empty() || speaker.is_some() {
                let bare_name =
                    !names.is_empty() && typed_labels::is_bare_name(matcher, &line.source);
                apply(
                    start + offset,
                    line,
                    LineMatch {
                        names,
                        label_names,
                        typed_speaker,
                        body,
                        bare_name,
                    },
                );
            }
        }
        start += message.len();
    }
}

impl Scanned {
    pub(crate) fn new(
        game: &Game,
        source: &str,
        scenes: &[Scene],
        labels: &BTreeSet<String>,
    ) -> Result<Self> {
        let threads = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1);
        Self::new_with_threads(game, source, scenes, labels, threads)
    }

    pub(crate) fn new_with_threads(
        game: &Game,
        source: &str,
        scenes: &[Scene],
        labels: &BTreeSet<String>,
        threads: usize,
    ) -> Result<Self> {
        let mut candidates = BTreeMap::<String, Candidate>::new();
        let mut aliases = BTreeMap::<String, BTreeSet<String>>::new();
        let mut actors_by_id = HashMap::new();
        for actor in scenes::actors(game)? {
            actors_by_id.insert(actor.id, actor.name.clone());
            if !actor.nickname.is_empty() {
                aliases
                    .entry(actor.nickname)
                    .or_default()
                    .insert(actor.name.clone());
            }
            candidates.entry(actor.name).or_default().profile = actor.profile;
        }
        for name in scenes
            .iter()
            .flat_map(|scene| &scene.lines)
            .filter_map(|line| {
                let speaker = line.speaker.as_ref()?;
                speaker.name.as_ref()
            })
        {
            candidates.entry(name.clone()).or_default();
        }
        for name in labels {
            candidates.entry(name.clone()).or_default();
        }
        for name in candidates.keys() {
            aliases
                .entry(name.clone())
                .or_default()
                .insert(name.clone());
        }
        let aliases: Vec<_> = aliases.into_iter().collect();
        let patterns = aliases.iter().map(|(alias, _)| {
            let escaped = regex::escape(alias);
            if alias.chars().count() == 1 {
                format!(r"\b{escaped}\b")
            } else {
                escaped
            }
        });
        let set = regex::RegexSet::new(patterns).context("building character name index")?;
        let aliases = set
            .patterns()
            .iter()
            .zip(aliases)
            .map(|(pattern, (text, names))| {
                let word = (text.chars().count() == 1)
                    .then(|| regex::Regex::new(pattern))
                    .transpose()?;
                Ok(NameAlias { text, names, word })
            })
            .collect::<Result<Vec<_>>>()?;
        let mut aliases_by_first = HashMap::<char, Vec<usize>>::new();
        for (index, alias) in aliases.iter().enumerate() {
            if let Some(first) = alias.text.chars().next() {
                aliases_by_first.entry(first).or_default().push(index);
            }
        }
        for indices in aliases_by_first.values_mut() {
            indices.sort_unstable_by_key(|&index| std::cmp::Reverse(aliases[index].text.len()));
        }
        let matcher = NameMatcher {
            set,
            aliases,
            aliases_by_first,
            actor_codes: regex::Regex::new(r"\\[Nn]\[([0-9]+)\]").expect("actor code pattern"),
            actors_by_id,
        };
        let mut names_by_line = HashMap::new();
        let mut mentions_by_line = HashMap::new();
        let mut typed_speakers = HashMap::new();
        let lines: Vec<&scene::Line> = scenes
            .iter()
            .flat_map(|scene| &scene.lines)
            .filter(|line| !line.name)
            .collect();
        let workers = threads.clamp(1, 16);
        let rules = crate::runtime::gender_clues(source)?;
        let mut counts = clues::Counts::default();
        let mut apply_match = |line: &scene::Line, matched: LineMatch<'_>| {
            let original_speaker = line
                .speaker
                .as_ref()
                .and_then(|speaker| speaker.name.as_deref());
            let mut people: BTreeSet<_> = matched
                .names
                .iter()
                .copied()
                .chain(original_speaker)
                .collect();
            if !people.is_empty() {
                names_by_line.insert(
                    line.key.clone(),
                    people.iter().map(|name| (*name).to_owned()).collect(),
                );
            }
            let mentioned = if matched.bare_name {
                &matched.names[..]
            } else {
                &matched.names[matched.label_names..]
            };
            if !mentioned.is_empty() && !matched.bare_name {
                mentions_by_line.insert(
                    line.key.clone(),
                    mentioned.iter().map(|name| (*name).to_owned()).collect(),
                );
            }
            let mut speaker = original_speaker;
            if let Some(name) = matched.typed_speaker {
                typed_speakers.insert(line.key.clone(), name.to_owned());
                speaker = (!matched.body.trim().is_empty()).then_some(name);
                people.retain(|name| mentioned.contains(name));
                people.extend(speaker);
            }
            for &name in &people {
                let candidate = candidates.get_mut(name).expect("known character");
                let speaking = speaker == Some(name);
                candidate.spoken += usize::from(speaking);
                candidate.mentioned += usize::from(mentioned.contains(&name));
                if speaking {
                    if candidate.spoken_examples.len() >= 4 {
                        continue;
                    }
                    let excerpt: String = matched.body.chars().take(200).collect();
                    if !candidate.spoken_examples.contains(&excerpt) {
                        candidate.spoken_examples.push(excerpt);
                    }
                } else if candidate.mentioned_examples.len() < 8 && !matched.body.trim().is_empty()
                {
                    let excerpt: String = matched.body.chars().take(200).collect();
                    if !candidate
                        .mentioned_examples
                        .iter()
                        .any(|(_, text)| text == &excerpt)
                    {
                        candidate
                            .mentioned_examples
                            .push((speaker.map(str::to_owned), excerpt));
                    }
                }
            }
        };

        if workers <= 1 || lines.len() < 512 {
            scan_lines(&lines, &matcher, rules, &mut counts, |_, line, matched| {
                apply_match(line, matched)
            });
        } else {
            let chunk_size = lines.len().div_ceil(workers);
            let matcher_ref = &matcher;
            let mut ranges = Vec::new();
            let mut start = 0;
            while start < lines.len() {
                let mut end = (start + chunk_size).min(lines.len());
                while end < lines.len() && typed_labels::same_message(lines[end - 1], lines[end]) {
                    end += 1;
                }
                ranges.push((start, &lines[start..end]));
                start = end;
            }
            let chunks: Vec<_> = std::thread::scope(|scope| {
                let handles: Vec<_> = ranges
                    .into_iter()
                    .map(|(base, chunk)| {
                        scope.spawn(move || {
                            let mut out = Vec::new();
                            let mut counts = clues::Counts::default();
                            scan_lines(
                                chunk,
                                matcher_ref,
                                rules,
                                &mut counts,
                                |offset, _, matched| out.push((base + offset, matched)),
                            );
                            (out, counts)
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|h| h.join().expect("characters scan worker"))
                    .collect()
            });
            for (chunk, chunk_counts) in chunks {
                for (line_idx, matched) in chunk {
                    apply_match(lines[line_idx], matched);
                }
                counts.merge(chunk_counts);
            }
        }
        if let Some(rules) = rules {
            for (name, candidate) in &mut candidates {
                candidate.guess = counts.guess(
                    rules,
                    name,
                    &candidate.profile,
                    candidate.spoken,
                    candidate.mentioned,
                );
            }
        }
        Ok(Self {
            candidates,
            names_by_line,
            mentions_by_line,
            typed_speakers,
            matcher,
        })
    }
}

pub(crate) struct Index {
    scanned: std::sync::Arc<Scanned>,
    file: ResourceFile,
    path: std::path::PathBuf,
    exchange_profile: Option<&'static crate::runtime::PromptProfile>,
    exchange_neighbours: HashMap<String, Vec<String>>,
}

/// The earlier lines represented in the native adjacent context, nearest first.
fn exchange_neighbours(
    scenes: &[Scene],
    selected: Option<&HashSet<String>>,
    cap: usize,
    has_mentions: impl Fn(&str) -> bool,
) -> HashMap<String, Vec<String>> {
    let mut neighbours = HashMap::new();
    for scene in scenes {
        for (idx, line) in scene.lines.iter().enumerate() {
            let earlier = &scene.lines[idx.saturating_sub(2)..idx];
            if selected.is_some_and(|selected| !selected.contains(&line.source))
                || !earlier.iter().any(|line| has_mentions(&line.key))
            {
                continue;
            }
            let mut start = "before: ".len();
            let mut keys: Vec<_> = earlier
                .iter()
                .filter(|line| !line.source.trim().is_empty())
                .take_while(|line| {
                    let visible = start < cap;
                    start += crate::pipeline::plan::adjacent_text(&line.source)
                        .chars()
                        .count()
                        + " / ".len();
                    visible
                })
                .filter(|line| has_mentions(&line.key))
                .map(|line| line.key.clone())
                .collect();
            keys.reverse();
            if !keys.is_empty() {
                neighbours.insert(line.key.clone(), keys);
            }
        }
    }
    neighbours
}

fn explicit_pronouns(profile: &str) -> Option<&'static str> {
    // A written pronoun set is an explicit statement. A lone pronoun may refer
    // to somebody else, so regular profile prose is evidence for the judge.
    let profile = profile.to_lowercase();
    let matches: Vec<_> = [("he/him", "he"), ("she/her", "she"), ("they/them", "they")]
        .into_iter()
        .filter(|(set, _)| {
            profile
                .split(|ch: char| !ch.is_alphabetic() && ch != '/')
                .any(|part| part == *set)
        })
        .map(|(_, value)| value)
        .collect();
    matches.first().copied().filter(|_| matches.len() == 1)
}

pub fn keep_resources(game: &Game, pair: (&str, &str)) -> Result<ResourceFile> {
    resources::read_resource_file(&resources::resource_path(game, pair.0, pair.1)?)
}

pub fn kept_names(file: &ResourceFile) -> Vec<&str> {
    let glossary = file
        .resources
        .glossary
        .iter()
        .map(|(key, target)| (key, target.as_str()));
    let sheet = file
        .resources
        .character_sheet
        .iter()
        .filter(|(_, entry)| {
            entry
                .pronouns
                .as_ref()
                .is_none_or(|p| p.authority == Authority::User)
        })
        .map(|(key, entry)| (key, entry.target_name.as_str()));
    glossary
        .chain(sheet)
        .filter(|(key, target)| !target.is_empty() && **key == text_key(target))
        .map(|(_, target)| target)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

impl Index {
    pub(crate) fn from_scanned(
        scanned: std::sync::Arc<Scanned>,
        path: std::path::PathBuf,
        file: ResourceFile,
    ) -> Self {
        Self {
            scanned,
            file,
            path,
            exchange_profile: None,
            exchange_neighbours: HashMap::new(),
        }
    }

    pub(crate) fn new(
        game: &Game,
        pair: (&str, &str),
        scenes: &[Scene],
        labels: &BTreeSet<String>,
    ) -> Result<Self> {
        let scanned = std::sync::Arc::new(Scanned::new(game, pair.0, scenes, labels)?);
        let path = resources::resource_path(game, pair.0, pair.1)?;
        let file = resources::read_resource_file(&path)?;
        Ok(Self::from_scanned(scanned, path, file))
    }

    fn saved(&self, name: &str) -> Option<&Character> {
        self.file.resources.character_sheet.get(&text_key(name))
    }

    fn data_pronouns(&self, name: &str) -> Option<&'static str> {
        explicit_pronouns(&self.scanned.candidates.get(name)?.profile)
    }

    fn value(&self, name: &str) -> (&str, &'static str) {
        let saved = self.saved(name);
        let annotation = saved.and_then(|entry| entry.pronouns.as_ref());
        annotation
            .filter(|entry| entry.authority == Authority::User)
            .map(|entry| {
                let value = entry.value.as_str();
                (value, if value == "unknown" { "" } else { "user" })
            })
            .or_else(|| self.data_pronouns(name).map(|value| (value, "game")))
            .or_else(|| {
                annotation
                    .filter(|entry| {
                        entry.authority == Authority::Inferred
                            && entry.value != "unknown"
                            && entry
                                .confidence
                                .is_some_and(|confidence| confidence >= 0.75)
                    })
                    .map(|entry| (entry.value.as_str(), "model"))
            })
            .or_else(|| {
                let guess = self.scanned.candidates.get(name)?.guess?;
                Some((guess.value(), "guess"))
            })
            .unwrap_or(("unknown", ""))
    }

    pub(crate) fn pronouns(&self, name: &str) -> Option<&str> {
        let (value, _) = self.value(name);
        (value != "unknown").then_some(value)
    }

    pub(crate) fn names(&self, key: &str) -> &[String] {
        self.scanned
            .names_by_line
            .get(key)
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn target_name<'a>(&'a self, name: &'a str, cache: &'a TranslationCache) -> &'a str {
        self.explicit_name(name, cache)
            .or_else(|| cache.get(name))
            .unwrap_or(name)
    }

    pub(crate) fn explicit_name<'a>(
        &'a self,
        name: &'a str,
        cache: &TranslationCache,
    ) -> Option<&'a str> {
        explicit_name(&self.file.resources, name, cache)
    }

    pub(crate) fn header<'a>(
        &self,
        keys: impl IntoIterator<Item = &'a str>,
        cache: &TranslationCache,
    ) -> Vec<String> {
        let names: BTreeSet<_> = keys.into_iter().flat_map(|key| self.names(key)).collect();
        names
            .into_iter()
            .filter_map(|name| {
                let (value, _) = self.value(name);
                (value != "unknown").then(|| format!("{} ({value})", self.target_name(name, cache)))
            })
            .collect()
    }

    pub(crate) fn changed(&self, key: &str) -> Option<chrono::DateTime<chrono::FixedOffset>> {
        self.names(key)
            .iter()
            .filter_map(|name| self.pronoun_change(name))
            .max()
    }

    fn pronoun_change(&self, name: &str) -> Option<DateTime<FixedOffset>> {
        let time = self.saved(name)?.pronouns.as_ref()?.changed_at.as_deref()?;
        DateTime::parse_from_rfc3339(time).ok()
    }

    pub(crate) fn configure_exchanges(
        &mut self,
        profile: Option<&'static crate::runtime::PromptProfile>,
        pair: (&str, &str),
        scenes: &[Scene],
        selected: Option<&HashSet<String>>,
    ) {
        self.exchange_profile = profile.filter(|profile| {
            profile
                .character_exchange
                .as_ref()
                .is_some_and(|exchange| exchange.applies(pair))
        });
        self.exchange_neighbours = self
            .exchange_profile
            .filter(|profile| {
                profile.layout.adjacent_context == crate::runtime::ContextPlacement::TemplateKwarg
            })
            .map_or_else(HashMap::new, |profile| {
                exchange_neighbours(
                    scenes,
                    selected,
                    profile
                        .context_budget_chars
                        .min(profile.context.adjacent_chars_per_string),
                    |key| self.scanned.mentions_by_line.contains_key(key),
                )
            });
    }

    pub(crate) fn uses_exchange(&self) -> bool {
        self.exchange_profile.is_some()
    }

    fn exchange_subject<'a>(
        &'a self,
        source: &str,
        line: Option<&scene::Line>,
        speaker: Option<&str>,
        with_context: bool,
    ) -> Option<&'a str> {
        let actor = line
            .and_then(|line| line.speaker.as_ref()?.actor_id)
            .and_then(|id| self.scanned.matcher.actors_by_id.get(&id))
            .map(String::as_str);
        let drawn_label = if line.is_none() && speaker.is_none() {
            typed_labels::read(&self.scanned.matcher, source, false, None)
        } else {
            None
        };
        let typed_speaker = drawn_label.map(|(name, _)| name).or_else(|| {
            self.scanned
                .typed_speakers
                .get(&line?.key)
                .map(String::as_str)
        });
        let differs = |name: &&str| match typed_speaker {
            Some(typed) => *name != typed,
            None => Some(*name) != speaker && Some(*name) != actor,
        };
        let mentions = |key| {
            self.scanned
                .mentions_by_line
                .get(key)
                .into_iter()
                .flatten()
                .rev()
                .map(String::as_str)
        };
        match line {
            Some(line) => std::iter::once(&line.key)
                .chain(
                    self.exchange_neighbours
                        .get(&line.key)
                        .filter(|_| with_context)
                        .into_iter()
                        .flatten(),
                )
                .flat_map(mentions)
                .find(differs),
            None => {
                let label_end = drawn_label.map_or(0, |(_, end)| end);
                if label_end == 0 && typed_labels::is_bare_name(&self.scanned.matcher, source) {
                    return None;
                }
                let (names, label_names) = self.scanned.matcher.appearances(source, label_end);
                names.into_iter().skip(label_names).rev().find(differs)
            }
        }
    }

    pub(crate) fn exchange_source(
        &self,
        source: &str,
        line: Option<&scene::Line>,
        speaker: Option<&str>,
        with_context: bool,
    ) -> Option<&str> {
        let exchange = self.exchange_profile?.character_exchange.as_ref()?;
        let name = self.exchange_subject(source, line, speaker, with_context)?;
        exchange.templates(self.pronouns(name)?)?;
        exchange.safe_text(name).then_some(name)
    }

    pub(crate) fn exchange_for(
        &self,
        name: &str,
        cache: &TranslationCache,
    ) -> Option<CharacterExchange> {
        let exchange = self.exchange_profile?.character_exchange.as_ref()?;
        let target = self.target_name(name, cache);
        if target.trim().is_empty()
            || target.trim() == name.trim()
            || crate::scriptcheck::has_script_of(target, &cache.source_lang)
            || !exchange.safe_text(target)
        {
            return None;
        }
        let (user, assistant) = exchange.templates(self.pronouns(name)?)?;
        Some(CharacterExchange {
            user: user.replace("{source}", name),
            assistant: assistant.replace("{target}", target),
        })
    }

    pub(crate) fn exchange_changed(&self, line: &scene::Line) -> Option<DateTime<FixedOffset>> {
        self.exchange_neighbours.get(&line.key)?;
        let speaker = line
            .speaker
            .as_ref()
            .and_then(|speaker| speaker.name.as_deref());
        let name = self.exchange_subject(&line.source, Some(line), speaker, true)?;
        self.pronoun_change(name)
    }

    pub(crate) fn kept_names(&self) -> Vec<&str> {
        kept_names(&self.file)
    }

    pub(crate) fn needs_inference(&self) -> bool {
        self.inferred_count() < MAX_INFERRED
            && self.scanned.candidates.iter().any(|(name, entry)| {
                (entry.spoken >= MIN_LINES || entry.mentioned >= MIN_LINES)
                    && explicit_pronouns(&entry.profile).is_none()
                    && self.needs_model(name)
            })
    }

    fn inferred_count(&self) -> usize {
        self.file
            .resources
            .character_sheet
            .values()
            .filter(|entry| {
                entry.pronouns.as_ref().is_some_and(|entry| {
                    entry.authority == Authority::Inferred && entry.confidence.is_some()
                })
            })
            .count()
    }

    fn needs_model(&self, name: &str) -> bool {
        self.saved(name)
            .and_then(|entry| entry.pronouns.as_ref())
            .is_none_or(|entry| {
                entry.authority == Authority::Inferred && entry.confidence.is_none()
            })
    }

    pub(crate) fn prepare(
        &mut self,
        llm: Option<&Llm>,
        cancelled: impl Fn() -> bool,
        log: &mut dyn FnMut(&str),
    ) -> Result<()> {
        let mut next = self.file.clone();
        let mut names: Vec<_> = self
            .scanned
            .candidates
            .iter()
            .filter(|(_, entry)| entry.spoken >= MIN_LINES || entry.mentioned >= MIN_LINES)
            .collect();
        names.sort_by_key(|(name, entry)| {
            (std::cmp::Reverse(entry.spoken + entry.mentioned), *name)
        });
        let mut calls = self.inferred_count();
        for (name, entry) in names {
            if cancelled() {
                break;
            }
            let saved = self.saved(name).and_then(|entry| entry.pronouns.as_ref());
            if saved.is_some_and(|entry| entry.authority == Authority::User) {
                continue;
            }
            let (value, authority, confidence) = if let Some(value) =
                explicit_pronouns(&entry.profile)
            {
                (value.to_owned(), Authority::Game, None)
            } else if let Some(llm) = llm.filter(|_| self.needs_model(name) && calls < MAX_INFERRED)
            {
                calls += 1;
                match infer(llm, name, entry) {
                    Ok(reply) => (reply.pronouns, Authority::Inferred, Some(reply.confidence)),
                    Err(error) => {
                        log(&format!("Character inference failed: {error:#}"));
                        continue;
                    }
                }
            } else {
                continue;
            };
            character(&mut next, name).pronouns = Some(Pronouns {
                value,
                authority,
                note: saved.map_or_else(String::new, |entry| entry.note.clone()),
                confidence,
                changed_at: None,
            });
        }
        resources::save_character_resources(&self.path, &self.file, &next)?;
        self.file = next;
        Ok(())
    }

    fn rows(&self, cache: &TranslationCache) -> Vec<Row> {
        self.scanned
            .candidates
            .iter()
            .map(|(name, candidate)| {
                let (pronouns, pronoun_source) = self.value(name);
                Row {
                    name: name.clone(),
                    target_name: self.target_name(name, cache).into(),
                    pronouns: pronouns.into(),
                    pronoun_source,
                    note: self
                        .saved(name)
                        .and_then(|entry| entry.pronouns.as_ref())
                        .map_or_else(String::new, |entry| entry.note.clone()),
                    spoken: candidate.spoken,
                    mentioned: candidate.mentioned,
                }
            })
            .collect()
    }
}

fn explicit_name<'a>(
    resources: &'a resources::Resources,
    name: &'a str,
    cache: &TranslationCache,
) -> Option<&'a str> {
    let key = text_key(name);
    let glossary = resources.glossary.get(&key).map(String::as_str);
    let character = resources
        .character_sheet
        .get(&key)
        .map(|entry| entry.target_name.as_str());
    if glossary == Some(name)
        || character == Some(name)
        || cache
            .get_with_meta(name)
            .is_some_and(|entry| kept_cached_name(name, entry))
    {
        return Some(name);
    }
    character
        .filter(|name| !name.is_empty())
        .or_else(|| glossary.filter(|name| !name.is_empty()))
}

fn kept_cached_name(name: &str, (target, meta): (&str, &Map<String, Value>)) -> bool {
    target.trim() == name.trim()
        && (["kept", "reviewed", "manual"]
            .iter()
            .any(|flag| meta.get(*flag).and_then(Value::as_bool) == Some(true))
            || meta.get("pass").and_then(Value::as_str) == Some("manual"))
}

pub(crate) fn name_box_translations(
    game: &Game,
    cache: &TranslationCache,
    ex: &extract::Extraction<'_>,
) -> Result<HashMap<String, String>> {
    if ex.name_box_names.is_empty() {
        return Ok(HashMap::new());
    }
    let resource = resources::read_resource_file(&resources::resource_path(
        game,
        &cache.source_lang,
        &cache.target_lang,
    )?)?;
    let mut actor_names = HashMap::new();
    for (file, path, name) in &ex.locations {
        if is_database_actor_name(file, path) && ex.name_box_names.contains(name.trim()) {
            if let Some((target, meta)) =
                cache.override_at(&crate::cache::location_key(file, path, None), name)
            {
                let kept = kept_cached_name(name, (target, meta));
                if kept || crate::pipeline::assess(Some((target, meta)), name).0 {
                    actor_names
                        .entry(name.trim())
                        .and_modify(|entry| {
                            if kept {
                                *entry = (target, true);
                            }
                        })
                        .or_insert((target, kept));
                }
            }
        }
    }
    Ok(ex
        .name_box_names
        .iter()
        .filter_map(|name| {
            let actor = actor_names.get(name.as_str()).copied();
            let target = actor
                .filter(|(_, kept)| *kept)
                .map(|_| name.as_str())
                .or_else(|| explicit_name(&resource.resources, name, cache))
                .or_else(|| actor.map(|(target, _)| target))
                .or_else(|| {
                    cache
                        .get_with_meta(name)
                        .filter(|entry| crate::pipeline::assess(Some(*entry), name).0)
                        .map(|(text, _)| text)
                })?;
            crate::engine::mvmz::text_codes::is_name_box_label(target)
                .then(|| (name.clone(), target.to_owned()))
        })
        .collect())
}

pub(crate) fn is_database_actor_name(file: &str, path: &[extract::Seg]) -> bool {
    file == "Actors.json"
        && matches!(path, [extract::Seg::Idx(_), extract::Seg::Key(key)] if key == "name")
}

fn character<'a>(file: &'a mut ResourceFile, name: &str) -> &'a mut Character {
    file.resources
        .character_sheet
        .entry(text_key(name))
        .or_default()
}

#[derive(Deserialize)]
struct Inference {
    pronouns: String,
    confidence: f64,
}

fn infer(llm: &Llm, name: &str, entry: &Candidate) -> Result<Inference> {
    let mentions: Vec<_> = entry
        .mentioned_examples
        .iter()
        .map(|(speaker, text)| json!({"speaker": speaker, "line": text}))
        .collect();
    let evidence = json!({
        "name": name,
        "profile": entry.profile.chars().take(400).collect::<String>(),
        "own_lines": entry.spoken_examples,
        "mentions_by_others": mentions
    });
    let raw = llm.character_pronouns(&evidence)?;
    let text = raw.trim();
    let text = text
        .strip_prefix("```json")
        .or_else(|| text.strip_prefix("```"))
        .and_then(|inner| inner.strip_suffix("```"))
        .map_or(text, str::trim);
    let answer: Inference = serde_json::from_str(text).context("invalid character reply")?;
    ensure!(
        matches!(answer.pronouns.as_str(), "he" | "she" | "they" | "unknown")
            && (0.0..=1.0).contains(&answer.confidence),
        "invalid pronoun or confidence"
    );
    Ok(answer)
}

pub fn list(game: &Game, cfg: &Settings, source: &str, target: &str) -> Result<Vec<Row>> {
    let assets = game.assets();
    let scan = crate::engine::scan_cfg(cfg, game)?;
    let extraction = extract::extract_with_progress(game, scan.as_ref(), assets.as_ref(), None)?;
    let scenes = scene::assemble(game, &extraction)?;
    let index = Index::new(game, (source, target), &scenes, &extraction.name_box_names)?;
    let cache = TranslationCache::for_game(&game.path, source, target)?;
    Ok(index.rows(&cache))
}

/// Save either field independently so typing a note cannot overwrite a
/// pronoun choice made in another editor.
pub fn set(
    game: &Game,
    pair: (&str, &str),
    name: &str,
    pronouns: Option<&str>,
    note: Option<&str>,
) -> Result<()> {
    ensure!(!name.trim().is_empty(), "A character name is required");
    let pronouns = pronouns.map(str::trim);
    if let Some(value) = pronouns {
        ensure!(
            !value.is_empty()
                && value.chars().count() <= 60
                && !value.chars().any(char::is_control),
            "Pronouns must be one line of 1–60 characters"
        );
    }
    let path = resources::resource_path(game, pair.0, pair.1)?;
    let old = resources::read_resource_file(&path)?;
    let mut next = old.clone();
    let entry = character(&mut next, name);
    let previous = entry.pronouns.take();
    let previous_value = previous
        .as_ref()
        .map_or("unknown", |entry| entry.value.as_str());
    let value = pronouns.unwrap_or(previous_value);
    let authority = if pronouns.is_some() {
        Authority::User
    } else {
        previous
            .as_ref()
            .map_or(Authority::Inferred, |entry| entry.authority)
    };
    let changed_at = if pronouns.is_some()
        && (value != previous_value
            || previous
                .as_ref()
                .is_none_or(|entry| entry.authority != Authority::User))
    {
        Some(chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true))
    } else {
        previous.as_ref().and_then(|entry| entry.changed_at.clone())
    };
    entry.pronouns = Some(Pronouns {
        value: value.into(),
        authority,
        note: note
            .unwrap_or_else(|| previous.as_ref().map_or("", |entry| entry.note.as_str()))
            .into(),
        confidence: previous.and_then(|entry| entry.confidence),
        changed_at,
    });
    resources::save_character_resources(&path, &old, &next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pronoun_edits_preserve_the_version_one_resource_fields() {
        let home = crate::runtime::tests::TestHome::new();
        let game = Game {
            path: home.path().to_owned(),
            engine: crate::engine::EngineKind::Mz,
            exe: None,
            title: String::new(),
            js_base: "js".into(),
            data_base: "data".into(),
        };
        let pair = ("Japanese", "English");
        let name = "トリオ";
        set(&game, pair, name, Some("he"), Some("Guide")).unwrap();
        set(&game, pair, name, Some("she"), None).unwrap();

        let path = resources::resource_path(&game, pair.0, pair.1).unwrap();
        let file: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(file["version"], 1);
        let pronouns = &file["resources"]["character_sheet"][text_key(name)]["pronouns"];
        let known = json!({
            "value": "she",
            "authority": "user",
            "note": "Guide",
            "changed_at": pronouns["changed_at"],
        });
        assert!(known["changed_at"].is_string());
        assert_eq!(pronouns, &known);
    }

    #[test]
    fn profiles_only_supply_unambiguous_explicit_sets() {
        assert_eq!(explicit_pronouns("Akari · she/her."), Some("she"));
        assert_eq!(explicit_pronouns("She knows him."), None);
        assert_eq!(explicit_pronouns("he/him or they/them"), None);
    }

    #[test]
    fn a_source_script_choice_overrides_other_name_translations() {
        let mut cache = TranslationCache::at(
            std::env::temp_dir().join(format!("rpgt-name-box-choice-{}.json", std::process::id())),
            "Japanese",
            "English",
        )
        .unwrap();
        let source = "エミ";
        let key = text_key(source);
        let mut resources = resources::Resources::default();
        resources.glossary.insert(key.clone(), "Emmy".into());
        cache.put(source, "Emi");
        assert_eq!(explicit_name(&resources, source, &cache), Some("Emmy"));

        resources.character_sheet.insert(
            key.clone(),
            Character {
                target_name: "Emilia".into(),
                ..Character::default()
            },
        );
        assert_eq!(explicit_name(&resources, source, &cache), Some("Emilia"));

        resources.glossary.insert(key, source.into());
        assert_eq!(explicit_name(&resources, source, &cache), Some(source));
    }
    #[test]
    fn managed_character_judge_requests_an_object_instead_of_an_array() {
        use crate::test_server::{Reply, Script, CHAT, MODEL};
        let mut script = Script::default();
        script.expect("POST", CHAT, |request| {
            let schema = &request.body["json_schema"];
            assert_eq!(schema["type"], "object");
            assert_eq!(schema["required"], json!(["pronouns", "confidence"]));
            assert!(request.user().contains("I am a knight."));
            assert!(request.user().contains(r#""speaker":"Bryn""#));
            assert!(!request.body["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("translations"));
            Reply::chat(r#"{"pronouns":"unknown","confidence":0.2}"#)
        });
        let server = script.start();
        let profile = crate::runtime::prompt_profile("fixture-schema").unwrap();
        let client = Llm::with_prompt_profile(
            &Settings::default(),
            &server.url(),
            MODEL,
            profile,
            &mut |_| {},
        )
        .unwrap();
        let candidate = Candidate {
            spoken_examples: vec!["I am a knight.".into()],
            mentioned_examples: vec![(Some("Bryn".into()), "Ask Mira.".into())],
            ..Candidate::default()
        };
        let answer = infer(&client, "Mira", &candidate).unwrap();
        assert_eq!(answer.pronouns, "unknown");
        server.finish();
    }
}
