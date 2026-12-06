//! Durable, text-free diagnostics for the editor.

use crate::{cache::TranslationCache, config};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Failed,
    Partial,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Outcome {
    pub status: Status,
    pub reason: String,
    pub time: i64,
}

#[derive(Deserialize, Serialize)]
struct Record {
    version: u64,
    entries: BTreeMap<String, Outcome>,
}

use crate::game_store::editor_outcomes_path as path;

fn read(path: &Path) -> Result<Record> {
    let Some(data) = config::read_object(path)? else {
        return Ok(Record {
            version: 1,
            entries: BTreeMap::new(),
        });
    };
    config::check_version(data.get("version"), &path.display().to_string(), 1)?;
    Ok(serde_json::from_value(serde_json::Value::Object(data))?)
}

pub fn load(game: &Path, source: &str, target: &str) -> Result<BTreeMap<String, Outcome>> {
    Ok(read(&path(game, source, target)?)?.entries)
}

#[derive(Default)]
pub(crate) struct Run {
    updates: BTreeMap<String, Update>,
}

struct Update {
    time: i64,
    problem: Option<Problem>,
}

struct Problem {
    outcome: Outcome,
    source: String,
    location: Option<String>,
    started_at: Option<chrono::DateTime<chrono::FixedOffset>>,
}

impl Problem {
    fn has_newer_answer(&self, hash: &str, cache: &TranslationCache) -> bool {
        let entry = match &self.location {
            Some(location) => cache.override_by_hash(location, hash),
            None => cache.get_by_hash(hash),
        };
        let Some((answer, meta)) = entry else {
            return false;
        };
        let newer = meta
            .get("time")
            .and_then(serde_json::Value::as_str)
            .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
            .is_some_and(|time| {
                // Scene answers carry their run's start time so a character edit
                // made during the run can invalidate them.
                self.started_at.map_or_else(
                    || time.timestamp_millis() > self.outcome.time,
                    |started_at| time > started_at,
                )
            });
        newer
            && (super::assess(Some((answer, meta)), &self.source).0
                || (answer == self.source
                    && meta.get("kept").and_then(serde_json::Value::as_bool) == Some(true)
                    && meta.get("partial").and_then(serde_json::Value::as_bool) != Some(true)))
    }
}

impl Run {
    pub(super) fn record(
        &mut self,
        text: &str,
        answer: &super::CheckedAnswer,
        retried: bool,
        scene: Option<(&str, &str)>,
    ) {
        use super::CheckedAnswer::*;
        let time = chrono::Utc::now().timestamp_millis();
        let problem = match answer {
            Stopped => return,
            Translated(_) | Kept(_) => None,
            Partial(_) => Some((Status::Partial, "Source-language text remains.")),
            Failed(reason) if retried => Some((Status::Failed, reason.as_str())),
            // Provider errors can carry a raw response body. Activity carries
            // the original report in memory under the existing privacy rules.
            Failed(_) => Some((
                Status::Failed,
                "The request failed before an answer could be checked.",
            )),
            Refused => Some((Status::Failed, "The service refused this line.")),
        };
        self.update(text, time, problem, scene);
    }

    #[cfg(test)]
    pub(crate) fn record_failure(&mut self, text: &str, reason: &str) {
        let time = chrono::Utc::now().timestamp_millis();
        self.update(text, time, Some((Status::Failed, reason)), None);
    }

    fn update(
        &mut self,
        text: &str,
        time: i64,
        problem: Option<(Status, &str)>,
        scene: Option<(&str, &str)>,
    ) {
        self.updates.insert(
            crate::rpgmaker::text_key(text),
            Update {
                time,
                problem: problem.map(|(status, reason)| Problem {
                    outcome: Outcome {
                        status,
                        reason: reason.into(),
                        time,
                    },
                    source: text.to_owned(),
                    location: scene.map(|(key, _)| key.to_owned()),
                    started_at: scene
                        .and_then(|(_, time)| chrono::DateTime::parse_from_rfc3339(time).ok()),
                }),
            },
        );
    }

    pub(super) fn merge(&mut self, mut batch: Self) {
        self.updates.append(&mut batch.updates);
    }

    pub(crate) fn publish(self, game: &Path, source: &str, target: &str) -> Result<()> {
        if self.updates.is_empty() {
            return Ok(());
        }
        let path = path(game, source, target)?;
        let has_problems = self.updates.values().any(|update| update.problem.is_some());
        if !has_problems && !path.exists() {
            return Ok(());
        }
        std::fs::create_dir_all(config::state_dir())?;
        self.write(&path, || {
            crate::cache::TranslationCache::for_game(game, source, target)
        })
    }

    fn write(
        self,
        path: &Path,
        load_cache: impl FnOnce() -> Result<TranslationCache>,
    ) -> Result<()> {
        let _lock = config::lock_file(&path.with_extension("json.lock"))?;
        let mut state = read(path)?;
        // A successful run removes the diagnostics row after flushing its
        // answer. Read that durable answer while holding the diagnostics lock.
        let cache = self
            .updates
            .values()
            .any(|update| update.problem.is_some())
            .then(load_cache)
            .transpose()?;
        let mut changed = false;
        for (hash, Update { time, problem }) in self.updates {
            if state.entries.get(&hash).is_some_and(|old| old.time > time) {
                continue;
            }
            if let Some(problem) = problem.filter(|problem| {
                !cache
                    .as_ref()
                    .is_some_and(|cache| problem.has_newer_answer(&hash, cache))
            }) {
                state.entries.insert(hash, problem.outcome);
                changed = true;
            } else if state.entries.remove(&hash).is_some() {
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
        config::atomic_write(path, &serde_json::to_vec(&state)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{Entry, Pass, Provenance, TranslationCache};

    #[test]
    fn an_old_failure_cannot_reappear_after_a_newer_answer() {
        let home = crate::runtime::tests::TestHome::new();
        let path = home.path().join("editor-outcomes.json");
        let cache_path = home.path().join("cache.json");
        let open_cache = || TranslationCache::at(cache_path.clone(), "Japanese", "English");
        let text = "扉を開けた。";
        let hash = crate::rpgmaker::text_key(text);
        let failure = |time| {
            let mut run = Run::default();
            run.update(
                text,
                time,
                Some((Status::Failed, "The answer failed.")),
                None,
            );
            run
        };
        failure(500).write(&path, open_cache).unwrap();
        assert_eq!(read(&path).unwrap().entries[&hash].time, 500);

        let mut cache = open_cache().unwrap();
        let mut provenance = Provenance::new(Pass::Fast, Some("fixture"), false);
        provenance.time = Some("1970-01-01T00:00:02Z".into());
        cache.put_entry(text, Entry::new("I opened the door.", provenance));
        cache.flush().unwrap();
        let mut success = Run::default();
        success.update(text, 2000, None, None);
        success.write(&path, open_cache).unwrap();
        failure(1000).write(&path, open_cache).unwrap();
        assert!(read(&path).unwrap().entries.is_empty());

        failure(3000).write(&path, open_cache).unwrap();
        assert_eq!(read(&path).unwrap().entries[&hash].time, 3000);

        let mut stopped = Run::default();
        stopped.record(text, &super::super::CheckedAnswer::Stopped, false, None);
        stopped.record("次の扉", &super::super::CheckedAnswer::Stopped, false, None);
        stopped.write(&path, open_cache).unwrap();
        let outcomes = read(&path).unwrap().entries;
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[&hash].time, 3000);
    }
}
