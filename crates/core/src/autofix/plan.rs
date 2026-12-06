//! What Auto fix does with one queued line, decided the way the pipeline
//! decides it.
//!
//! A batch, and `rpgt autofix-explain`, take each line through the same
//! stages: which source it is ([`Kind`]), whether the cache already answers
//! it by the pipeline's own checks ([`State`]), and which live rows put an
//! answer on screen ([`super::publish::rows_for`]). A line that cannot be asked at all is
//! [`Kind::Skip`] with a reason, and is neither fixed nor couldn't.

use super::{Item, Skipped};
use crate::cache::TranslationCache;
use crate::observe;
use crate::pipeline::{self, editor_outcomes::Outcome, scan_memo::Scan};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Why a line is not asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Skip {
    /// The text is not in the source language (already translated, or a
    /// number, a name or a symbol).
    NotSourceLanguage,
    /// Not drawable display text (control characters, too long).
    NotDisplayText,
    /// Runtime-only text with the backstop turned off in Settings.
    BackstopOff,
}

impl Skip {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::NotSourceLanguage => "not_source_language",
            Self::NotDisplayText => "not_display_text",
            Self::BackstopOff => "backstop_off",
        }
    }
}

/// Where a queued line comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// An extracted line, as the game's data holds it.
    Extracted(String),
    /// Drawn text that is an extracted line with its codes resolved; the
    /// extracted source is what is asked.
    Resolved {
        source: String,
        drawn: String,
    },
    /// Text that matches no extracted line: answered as a backstop row.
    Runtime(String),
    Skip(Skip),
}

impl Kind {
    /// The text asked and cached.
    pub(crate) fn source(&self) -> Option<&str> {
        match self {
            Self::Extracted(source) | Self::Resolved { source, .. } | Self::Runtime(source) => {
                Some(source)
            }
            Self::Skip(_) => None,
        }
    }

    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Extracted(_) => "extracted",
            Self::Resolved { .. } => "resolved_codes",
            Self::Runtime(_) => "runtime_only",
            Self::Skip(skip) => skip.code(),
        }
    }
}

/// What the cache holds for a line, by the pipeline's checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Answered,
    Fresh,
    /// Tried before without a usable answer; asked again.
    Retry,
}

/// The session's scan plus this batch's cache view.
pub(crate) struct Planner<'a> {
    scan: &'a Scan,
    src: &'a str,
    tgt: &'a str,
    backstop: bool,
    lookahead: HashSet<&'a str>,
}

pub(crate) struct Selected<'a> {
    pub planned: Vec<(&'a Item, Kind, String)>,
    pub ask: HashSet<String>,
    pub retried: usize,
    pub skipped: Skipped,
    pub not_needed: Vec<String>,
}

impl<'a> Planner<'a> {
    pub(crate) fn new(
        scan: &'a Scan,
        lookahead: &'a [crate::engine::mvmz::lookahead::Candidate],
        (src, tgt): (&'a str, &'a str),
        backstop: bool,
    ) -> Self {
        Self {
            scan,
            src,
            tgt,
            backstop,
            lookahead: lookahead
                .iter()
                .map(|candidate| candidate.text.as_str())
                .collect(),
        }
    }

    /// Distinct candidate source lines for `items`, for scoping location
    /// assessment to just this batch.
    pub(crate) fn candidate_sources(&self, items: &[Item]) -> HashSet<String> {
        items
            .iter()
            .filter_map(|item| self.kind_of(item).source().map(str::to_owned))
            .collect()
    }

    pub(crate) fn select<'b>(
        &self,
        items: &'b [Item],
        cache: &TranslationCache,
        locations: &HashMap<&str, (bool, bool)>,
        failures: &BTreeMap<String, Outcome>,
    ) -> Selected<'b> {
        let mut skipped = Skipped::new();
        let mut not_needed = Vec::new();
        let mut planned = Vec::new();
        let mut ask = HashSet::new();
        let mut retried = HashSet::new();
        for item in items {
            let kind = self.kind_of(item);
            if let Kind::Skip(skip) = kind {
                *skipped.entry(skip.code().into()).or_default() += 1;
                not_needed.push(item.text.clone());
                continue;
            }
            let line = kind
                .source()
                .expect("a planned line has a source")
                .to_owned();
            match self.state(&kind, cache, locations, failures) {
                State::Answered => {}
                State::Retry => {
                    retried.insert(line.clone());
                    ask.insert(line.clone());
                }
                State::Fresh => {
                    ask.insert(line.clone());
                }
            }
            planned.push((item, kind, line));
        }
        Selected {
            planned,
            ask,
            retried: retried.len(),
            skipped,
            not_needed,
        }
    }

    /// Which source a queued line is. The screen monitor may already have
    /// resolved a drawn text to its extracted line.
    pub(crate) fn kind_of(&self, item: &super::Item) -> Kind {
        match item.source.as_deref() {
            Some(source) if crate::codes::text_key_only(source) => Kind::Skip(Skip::NotDisplayText),
            Some(source) if source == item.text => Kind::Extracted(item.text.clone()),
            Some(source) if self.scan.ex.seen.contains(source) => Kind::Resolved {
                source: source.to_owned(),
                drawn: item.text.clone(),
            },
            _ => self.kind(&item.text),
        }
    }

    /// Which source a text is.
    pub(crate) fn kind(&self, text: &str) -> Kind {
        if crate::codes::text_key_only(text) {
            return Kind::Skip(Skip::NotDisplayText);
        }
        if self.scan.ex.seen.contains(text) {
            return Kind::Extracted(text.to_owned());
        }
        if let Some(source) = self.scan.resolver.source_for(text) {
            return Kind::Resolved {
                source: source.to_owned(),
                drawn: text.to_owned(),
            };
        }
        if !observe::runtime_display(text) {
            return Kind::Skip(Skip::NotDisplayText);
        }
        if !self.lookahead.contains(text)
            && !observe::runtime_source_language(text, self.src, self.tgt)
        {
            return Kind::Skip(Skip::NotSourceLanguage);
        }
        if !self.backstop {
            return Kind::Skip(Skip::BackstopOff);
        }
        Kind::Runtime(text.to_owned())
    }

    /// Whether the cache answers a source the way the pipeline judges it:
    /// per location for extracted lines, as a drawn line for the rest.
    pub(crate) fn answered(
        &self,
        kind: &Kind,
        cache: &TranslationCache,
        locations: &HashMap<&str, (bool, bool)>,
    ) -> bool {
        let Some(source) = kind.source() else {
            return false;
        };
        let (usable, reviewed) = pipeline::plan::assess_source(
            cache,
            locations,
            source,
            matches!(kind, Kind::Runtime(_)) || self.scan.ex.backstop_names.contains(source),
        );
        usable || reviewed
    }

    pub(crate) fn state(
        &self,
        kind: &Kind,
        cache: &TranslationCache,
        locations: &HashMap<&str, (bool, bool)>,
        failures: &BTreeMap<String, Outcome>,
    ) -> State {
        let Some(source) = kind.source() else {
            return State::Fresh;
        };
        if self.answered(kind, cache, locations) {
            State::Answered
        } else if super::tried(cache, failures, source) {
            State::Retry
        } else {
            State::Fresh
        }
    }
}

/// The location checks the pipeline applies to extracted lines, for this
/// cache.
pub(crate) fn locations<'a>(
    game: &crate::detect::Game,
    scan: &'a Scan,
    cache: &TranslationCache,
    (src, tgt): (&str, &str),
) -> HashMap<&'a str, (bool, bool)> {
    locations_for(game, scan, cache, (src, tgt), None)
}

/// Location checks scoped to `only` when `Some`, reusing the scan's cached
/// resource file.
pub(crate) fn locations_for<'a>(
    game: &crate::detect::Game,
    scan: &'a Scan,
    cache: &TranslationCache,
    (src, tgt): (&str, &str),
    only: Option<&HashSet<String>>,
) -> HashMap<&'a str, (bool, bool)> {
    let resources = scan.resource_file(game, (src, tgt)).ok();
    let terms = resources
        .as_ref()
        .map(|(_, file)| crate::characters::kept_names(file))
        .unwrap_or_default();
    pipeline::assess_locations_for(cache, &scan.ex, &terms, only)
}
