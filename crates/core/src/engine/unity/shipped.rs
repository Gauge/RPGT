//! Disposable, versioned snapshots of the text shipped with a Unity player.
//! Only Translate opens the assets. Play, the editor and Library read the
//! last completed snapshot just as they read the append-only seen list.

use super::catalog;
use super::lines::Coded;
use crate::config::{self, Settings};
use crate::detect::Game;
use crate::lang::{self, selection as language};
use crate::pipeline::Ctl;
use anyhow::{ensure, Context, Result};
use rpgt_unity::assets::{self, Options, Report};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

std::thread_local! {
    static ACTIVE_SNAPSHOT: std::cell::RefCell<Option<(PathBuf, Arc<Snapshot>)>> =
        const { std::cell::RefCell::new(None) };
}

/// Share a freshly prepared snapshot on this thread for the duration of `f`
/// (e.g. injection and Unity translation publishing) so readers do not
/// re-parse the snapshot JSON file within the same run.
pub(crate) fn with_in_memory_snapshot<R>(
    game: &Path,
    snapshot: &Arc<Snapshot>,
    f: impl FnOnce() -> R,
) -> R {
    struct Restore(Option<(PathBuf, Arc<Snapshot>)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE_SNAPSHOT.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let previous = ACTIVE_SNAPSHOT.with(|slot| {
        slot.borrow_mut()
            .replace((game.to_path_buf(), Arc::clone(snapshot)))
    });
    let _restore = Restore(previous);
    f()
}

#[cfg(test)]
std::thread_local! {
    static TEST_SCAN_RUNS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TEST_READ_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_test_counters() {
    TEST_SCAN_RUNS.with(|c| c.set(0));
    TEST_READ_CALLS.with(|c| c.set(0));
}

#[cfg(test)]
pub(crate) fn test_scan_runs() -> usize {
    TEST_SCAN_RUNS.with(|c| c.get())
}

#[cfg(test)]
pub(crate) fn test_read_calls() -> usize {
    TEST_READ_CALLS.with(|c| c.get())
}

const VERSION: u32 = 2;
// More than the reader's total output budget, which includes JSON escapes.
const MAX_BYTES: u64 = 224 * 1024 * 1024;
const SCAN_LIMIT: &str =
    "The game's text reached a safety limit. Play can translate more as you see it.";

#[derive(Serialize, Deserialize)]
pub(crate) struct Snapshot {
    version: u32,
    stamp: String,
    locales: Vec<String>,
    pub source: Option<String>,
    pub target: String,
    pub lines: Vec<String>,
    #[serde(default)]
    catalog: Vec<catalog::Row>,
    #[serde(default)]
    limited: bool,
}

impl Snapshot {
    pub(super) fn ranks(&self, seen: &[&str]) -> Vec<crate::pipeline::SectionRank> {
        catalog::learn(&self.catalog, &self.lines, seen)
    }
    pub(super) fn has_unselected_tables(&self) -> bool {
        self.source.is_none() && !self.locales.is_empty()
    }
}

pub(super) fn read(game: &Path) -> Result<Option<Arc<Snapshot>>> {
    if let Some(cached) = ACTIVE_SNAPSHOT.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|(path, _)| path == game)
            .map(|(_, snapshot)| Arc::clone(snapshot))
    }) {
        return Ok(Some(cached));
    }
    let path = crate::game_store::unity_shipped(game)?;
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("reading the list of the game's text"),
    };
    let len = file.metadata()?.len();
    if len > MAX_BYTES {
        return Ok(None);
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    // Disposable extraction. Translate can rebuild it.
    if bytes.len() as u64 > MAX_BYTES {
        return Ok(None);
    }
    let parsed = serde_json::from_slice::<Snapshot>(&bytes).ok();
    #[cfg(test)]
    TEST_READ_CALLS.with(|c| c.set(c.get() + 1));
    Ok(parsed
        .filter(|record| record.version == VERSION)
        .map(Arc::new))
}

fn locale_key(label: &str) -> Option<String> {
    // Games often label a language with its country.
    let label = match label.trim().to_ascii_lowercase().as_str() {
        "jp" => "ja",
        "cn" => "zh-CN",
        "tw" => "zh-TW",
        "kr" => "ko",
        "cz" => "cs",
        "ua" => "uk",
        "vn" => "vi",
        _ => label,
    };
    let key = lang::canonical_lang_key(label);
    (key != "unknown" && lang::code(&key).is_some()).then_some(key)
}

fn scan(
    game: &Game,
    locale: Option<&str>,
    pair: Option<(&str, &str)>,
    ctl: &Ctl,
) -> Result<Report> {
    #[cfg(test)]
    TEST_SCAN_RUNS.with(|c| c.set(c.get() + 1));
    let report = assets::read_game_until(
        &game.path,
        Options {
            source_locale: locale,
            locale_key: Some(&locale_key),
            is_translatable: &|text| {
                let text = Coded::new(text).text;
                crate::engine::is_translatable(&text)
                    && pair.is_none_or(|(source, target)| {
                        crate::scriptcheck::may_be_source(&text, source, target)
                    })
            },
        },
        &|| ctl.cancelled(),
    );
    ensure!(!ctl.cancelled(), "scan cancelled");
    Ok(report)
}

fn scan_staged(game: &Game, pair: Option<(&str, &str)>, ctl: &Ctl) -> Result<assets::StagedReport> {
    #[cfg(test)]
    TEST_SCAN_RUNS.with(|c| c.set(c.get() + 1));
    let staged = assets::read_game_staged_until(
        &game.path,
        Options {
            source_locale: None,
            locale_key: Some(&locale_key),
            is_translatable: &|text| {
                let text = Coded::new(text).text;
                crate::engine::is_translatable(&text)
                    && pair.is_none_or(|(source, target)| {
                        crate::scriptcheck::may_be_source(&text, source, target)
                    })
            },
        },
        &|| ctl.cancelled(),
    );
    ensure!(!ctl.cancelled(), "scan cancelled");
    Ok(staged)
}

fn table_locale<'a>(locales: &'a [String], source: &str) -> Option<&'a str> {
    let key = locale_key(source)?;
    if let Some(exact) = locales.iter().find(|label| {
        label.eq_ignore_ascii_case(source)
            || lang::code(source).is_some_and(|code| label.eq_ignore_ascii_case(code))
    }) {
        return Some(exact);
    }
    let mut matches = locales
        .iter()
        .filter(|label| locale_key(label).as_ref() == Some(&key));
    let selected = matches.next()?;
    matches.next().is_none().then_some(selected.as_str())
}

fn sample(len: usize, line: impl Fn(usize) -> String) -> impl Iterator<Item = String> {
    let count = len.min(120);
    (0..count).map(move |index| line(index * len / count))
}

fn warn_if_limited(game: &Game, record: &Snapshot, log: &mut dyn FnMut(&str)) {
    if record.limited {
        log(SCAN_LIMIT);
        crate::activity::problem(
            Some(&crate::activity::GameRef::from(game)),
            crate::activity::Severity::Warning,
            "The game's text reached a safety limit.",
            "Play can translate more as you see it.",
        );
    }
}

fn detect_source(
    game: &Game,
    report: &Report,
    locales: &[String],
    saved: Option<String>,
    target: &str,
) -> Result<Option<String>> {
    let seen = super::lines::read(&game.path)?;
    Ok(source_from_evidence(report, &seen, locales, saved, target))
}

fn source_from_evidence(
    report: &Report,
    seen: &[String],
    locales: &[String],
    saved: Option<String>,
    target: &str,
) -> Option<String> {
    let scenes = sample(seen.len(), |i| {
        Coded::new(&super::lines::display(&seen[i])).text
    })
    .collect::<Vec<_>>();
    let ranked = report.lines.chunk_by(|a, b| a.priority() == b.priority());
    // A large file of incidental prose must not outvote what was drawn,
    // or evidence from a more likely display source.
    let samples = std::iter::once(scenes)
        .chain(ranked.map(|rows| {
            sample(rows.len(), |i| Coded::new(&rows[i].display_text()).text).collect()
        }));
    let could_be_target = report.lines.len() >= 30
        && locales.len() == 1
        && locale_key(&locales[0]) == locale_key(target)
        && locale_key(target).is_some();
    let mut known_target = false;
    for rows in samples {
        let other: Vec<_> = rows
            .iter()
            .filter(|text| !crate::scriptcheck::written_in(text, target))
            .cloned()
            .collect();
        if let Some(source) = crate::scriptcheck::source_so_far(&other, target) {
            return Some(source);
        }
        known_target |= could_be_target
            && crate::scriptcheck::identify_source(&rows)
                .is_some_and(|source| language::same_language(&source, target));
    }
    saved
        .filter(|name| !language::same_language(name, target))
        .or_else(|| known_target.then(|| target.to_owned()))
}

/// Collect up to `limit` translatable lines from a Unity game for fast local
/// source-language detection during Library scanning. Uses already-saved play
/// or shipped lines when available, otherwise reads assets until `limit` lines
/// are seen (or `ctl` is cancelled).
pub(crate) fn sample_lines(game: &Game, limit: usize, ctl: &Ctl) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    for line in super::lines::read(&game.path)? {
        if lines.len() >= limit {
            return Ok(lines);
        }
        let text = Coded::new(&super::lines::display(&line)).text;
        if crate::engine::is_translatable(&text) {
            lines.push(text);
        }
    }
    if let Some(record) = read(&game.path)? {
        for line in &record.lines {
            if lines.len() >= limit {
                return Ok(lines);
            }
            let text = Coded::new(&super::lines::display(line)).text;
            if crate::engine::is_translatable(&text) {
                lines.push(text);
            }
        }
    }
    if lines.len() >= limit {
        return Ok(lines);
    }
    let seen = std::sync::atomic::AtomicUsize::new(lines.len());
    let report = assets::read_game_until(
        &game.path,
        Options {
            source_locale: None,
            locale_key: None,
            is_translatable: &|text| {
                let text = Coded::new(text).text;
                if crate::engine::is_translatable(&text) {
                    seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    true
                } else {
                    false
                }
            },
        },
        &|| ctl.cancelled() || seen.load(std::sync::atomic::Ordering::Relaxed) >= limit,
    );
    ensure!(!ctl.cancelled(), "scan cancelled");
    lines.extend(
        report
            .lines
            .into_iter()
            .take(limit.saturating_sub(lines.len()))
            .map(|line| Coded::new(&line.display_text()).text),
    );
    Ok(lines)
}

/// The languages of the game's text, the likeliest first. Each has its own
/// script. Keeps none of the text.
pub(super) fn languages(game: &Game, target: &str, ctl: &Ctl) -> Result<Vec<String>> {
    let mut report = scan(game, None, None, ctl)?;
    let mut languages = Vec::new();
    while let Some(found) = source_from_evidence(&report, &[], &[], None, target) {
        let text = |line: &assets::Line| Coded::new(&line.display_text()).text;
        let before = report.lines.len();
        report
            .lines
            .retain(|line| !crate::scriptcheck::has_script_of(&text(line), &found));
        if report.lines.len() == before {
            break;
        }
        languages.push(found);
    }
    Ok(languages)
}

pub(crate) fn prepare(
    game: &Game,
    cfg: &Settings,
    ctl: &Ctl,
    log: &mut dyn FnMut(&str),
) -> Result<Arc<Snapshot>> {
    let path = crate::game_store::unity_shipped(&game.path)?;
    fs::create_dir_all(path.parent().context("missing Unity state folder")?)?;
    let _lock = config::lock_file(&path.with_extension("lock"))?;
    let stamp = assets::input_stamp(&game.path)?;
    let target = language::target_language(cfg);
    let chosen = language::source_language(cfg, None);
    let saved = language::game_source_language(&Settings::default(), None, &game.path)?;

    if let Some(record) = read(&game.path)?.filter(|record| record.stamp == stamp) {
        let wanted = if chosen.is_empty() {
            saved.as_deref().or(record.source.as_deref())
        } else {
            Some(chosen.as_str())
        };
        let same_source = match (wanted, record.source.as_deref()) {
            (Some(wanted), Some(cached)) => language::same_language(wanted, cached),
            (None, None) => true,
            _ => false,
        };
        if same_source && language::same_language(&record.target, &target) {
            warn_if_limited(game, &record, log);
            return Ok(record);
        }
    }

    ctl.stage("Reading the game's text");
    log("Reading the game's text");
    let explicit_pair = (!chosen.is_empty() && !language::same_language(&chosen, &target))
        .then_some((chosen.as_str(), target.as_str()));
    let staged = scan_staged(game, explicit_pair, ctl)?;
    let locales: Vec<_> = staged.report().locales.iter().cloned().collect();
    let source = if chosen.is_empty() {
        detect_source(game, staged.report(), &locales, saved, &target)?
    } else {
        Some(chosen.clone())
    };
    let locale = source
        .as_deref()
        .and_then(|name| table_locale(&locales, name));
    let pair = source
        .as_deref()
        .filter(|source| !language::same_language(source, &target))
        .map(|source| (source, target.as_str()));
    let needs_rescan = (staged.tables_limited() && locale.is_some())
        || (staged.report().output_limited
            && (locale.is_some() || explicit_pair.is_none() && pair.is_some()));
    let report = if needs_rescan {
        // Filter before retaining text so a large set in another language
        // cannot fill the budget ahead of the selected source.
        drop(staged);
        scan(game, locale, pair, ctl)?
    } else if locale.is_some() {
        let filter_pair = pair.filter(|_| explicit_pair.is_none());
        staged.finish(locale, Some(&locale_key), &|text| {
            !ctl.cancelled()
                && filter_pair.is_none_or(|(source, target)| {
                    crate::scriptcheck::may_be_source(&Coded::new(text).text, source, target)
                })
        })
    } else {
        let mut report = staged.into_report();
        if let Some((source, target)) = pair.filter(|_| explicit_pair.is_none()) {
            report.lines.retain(|line| {
                !ctl.cancelled()
                    && crate::scriptcheck::may_be_source(
                        &Coded::new(&line.display_text()).text,
                        source,
                        target,
                    )
            });
        }
        report
    };
    ensure!(!ctl.cancelled(), "scan cancelled");
    ensure!(
        stamp == assets::input_stamp(&game.path)?,
        "the game's files changed while RPGT was reading them"
    );
    if chosen.is_empty() {
        if let Some(source) = source
            .as_deref()
            .filter(|source| !language::same_language(source, &target))
        {
            language::save_detected_source(&game.path, source)?;
        }
    }
    let record = Snapshot {
        version: VERSION,
        stamp,
        locales,
        source,
        target,
        limited: report.hit_limit(),
        catalog: catalog::describe(&report),
        lines: report.lines.into_iter().map(|line| line.text).collect(),
    };
    let encoded = serde_json::to_vec(&record)?;
    ensure!(
        encoded.len() as u64 <= MAX_BYTES,
        "the game has too much text to keep a list of"
    );
    config::atomic_write(&path, &encoded)?;
    warn_if_limited(game, &record, log);
    log(&format!(
        "{} lines found in the game's files",
        record.lines.len()
    ));
    Ok(Arc::new(record))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn likely_display_text_tells_the_source_before_bulk_plain_text() {
        use assets::{FileLocation, Line, Origin, Source};
        use std::sync::Arc;

        let file = Arc::new(FileLocation {
            file: "synthetic.assets".into(),
            entry: None,
        });
        let line = |id, text, source| Line {
            text,
            origins: vec![Origin {
                file: Arc::clone(&file),
                object_id: id,
                source,
                field: String::new(),
            }],
        };
        let mut report = Report::default();
        report.lines.extend((0..300).map(|i| {
            line(
                i,
                format!("この先には別の道があります。標識その{i}。"),
                Source::Ugui,
            )
        }));
        report.lines.extend((0..30_000).map(|i| {
            line(
                300 + i,
                format!(
                    "Encontramos una advertencia escrita al otro lado de la puerta número {i}."
                ),
                Source::TextAssetPlain,
            )
        }));
        assert_eq!(
            source_from_evidence(&report, &[], &[], None, "English").as_deref(),
            Some("Japanese")
        );
        report.lines.drain(..300);
        assert_eq!(
            source_from_evidence(&report, &[], &[], None, "English").as_deref(),
            Some("Spanish")
        );
    }

    #[test]
    fn country_labels_name_a_table_language() {
        let labels: Vec<String> = ["jp", "en", "cn"].map(Into::into).to_vec();
        assert_eq!(table_locale(&labels, "Japanese"), Some("jp"));
        assert_eq!(table_locale(&labels, "Simplified Chinese"), Some("cn"));
        for label in ["axe-01", "mag-hp", "sc-equip", "up"] {
            assert_eq!(locale_key(label), None, "{label}");
        }
    }
}
