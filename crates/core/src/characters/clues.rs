use super::MIN_LINES;
use crate::runtime::GenderClues;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Guess {
    He,
    She,
}

impl Guess {
    pub(super) fn value(self) -> &'static str {
        match self {
            Self::He => "he",
            Self::She => "she",
        }
    }
}

type SpokenClues = [u8; 4];
const MIN_SPOKEN_CLUE_PERCENT: usize = 1;

struct SpokenLine {
    weights: SpokenClues,
    in_script: bool,
}

#[derive(Default)]
pub(super) struct Counts<'a> {
    own: HashMap<&'a str, HashMap<&'a str, SpokenLine>>,
    called: HashSet<&'a str>,
}

impl<'a> Counts<'a> {
    pub(super) fn record(
        &mut self,
        rules: &GenderClues,
        text: &'a str,
        speaker: Option<&'a str>,
        mentioned: &[&'a str],
    ) {
        if speaker.is_none() && mentioned.is_empty() {
            return;
        }
        let mut in_script = None;
        if let Some(speaker) = speaker.filter(|_| !text.trim().is_empty()) {
            let spoken = self
                .own
                .entry(speaker)
                .or_default()
                .entry(text)
                .or_insert_with(|| {
                    let matches = rules.lines.matches(text);
                    let in_script = matches.matched(0);
                    let hit = |index| u8::from(in_script && matches.matched(index));
                    SpokenLine {
                        weights: [2 * hit(1) + hit(2), 2 * hit(3), hit(4), hit(5)],
                        in_script,
                    }
                });
            if !spoken.in_script {
                return;
            }
            in_script = Some(true);
        }
        for &name in mentioned {
            if Some(name) == speaker || self.called.contains(name) {
                continue;
            }
            if let Some(first) = name.chars().next() {
                if text.match_indices(first).any(|(pos, _)| {
                    text[pos..].strip_prefix(name).is_some_and(|tail| {
                        rules.call_she.iter().any(|suffix| tail.starts_with(suffix))
                    })
                }) && *in_script.get_or_insert_with(|| rules.line_script.is_match(text))
                {
                    self.called.insert(name);
                }
            }
        }
    }

    pub(super) fn merge(&mut self, other: Self) {
        use std::collections::hash_map::Entry;
        for (speaker, lines) in other.own {
            match self.own.entry(speaker) {
                Entry::Vacant(entry) => {
                    entry.insert(lines);
                }
                Entry::Occupied(mut entry) => entry.get_mut().extend(lines),
            }
        }
        self.called.extend(other.called);
    }

    pub(super) fn guess(
        &self,
        rules: &GenderClues,
        name: &str,
        profile: &str,
        spoken: usize,
        mentioned: usize,
    ) -> Option<Guess> {
        if spoken.max(mentioned) < MIN_LINES {
            return None;
        }
        let mut own = [0; 4];
        let lines = self.own.get(name);
        for line in lines.into_iter().flat_map(HashMap::values) {
            for (total, weight) in own.iter_mut().zip(line.weights) {
                *total += usize::from(weight);
            }
        }
        let name_hits = rules.roles.matches(name);
        let profile_hits = rules.roles.matches(profile);
        let role = match (
            name_hits.matched(0) || profile_hits.matched(0),
            name_hits.matched(1) || profile_hits.matched(1),
        ) {
            (true, false) => Some(Guess::He),
            (false, true) => Some(Guess::She),
            _ => None,
        };
        let [self_he, self_she, end_he, end_she] = own;
        let minimum_share = lines.map_or(0, HashMap::len) * MIN_SPOKEN_CLUE_PERCENT;
        let mut families = [
            // Two units per full first-person hit.
            dominant(self_he, self_she, 4.max((2 * minimum_share).div_ceil(100))),
            dominant(end_he, end_she, 3.max(minimum_share.div_ceil(100))),
            self.called.contains(name).then_some(Guess::She),
            role,
        ]
        .into_iter()
        .flatten();
        let first = families.next()?;
        families.all(|guess| guess == first).then_some(first)
    }
}

fn dominant(he: usize, she: usize, minimum: usize) -> Option<Guess> {
    let total = he + she;
    (total >= minimum && he.max(she) * 5 >= total * 4).then_some(if he > she {
        Guess::He
    } else {
        Guess::She
    })
}
