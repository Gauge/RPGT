//! Line counts for the translation bar. A section plans the order of work
//! while dispatch still moves complete, context-preserving batches.

use super::{scene::Scene, SceneBatch};
use crate::{cache::TranslationCache, engine::EngineKind, extract::Extraction};
use std::collections::BTreeSet;
use std::time::Duration;

#[derive(
    Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum Section {
    OnScreen,
    Menus,
    Story,
    Other,
    Area,
}

#[derive(Clone, Copy)]
pub(crate) struct Rank {
    pub section: Section,
    pub weight: u8,
}

impl Rank {
    pub(crate) const fn base(section: Section) -> Self {
        Self { section, weight: 1 }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SectionProgress {
    pub section: Section,
    /// Lines translated (excluding failures).
    pub done: usize,
    pub total: usize,
    /// Lines found on screen and queued for translation in this section.
    pub queued: usize,
    /// Lines that failed, were refused, or stayed partial in this section.
    pub failed: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CurrentWork {
    pub section: Section,
    pub place: Option<String>,
    pub time_left: Option<Duration>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Sections {
    pub progress: Vec<SectionProgress>,
    pub current: Option<CurrentWork>,
}

impl Sections {
    /// The four standard bar sections, always in order: Screen, Menus, Story, Other.
    pub fn standard() -> Self {
        Self::with_sections([
            Section::OnScreen,
            Section::Menus,
            Section::Story,
            Section::Other,
        ])
    }

    pub fn with_sections(sections: impl IntoIterator<Item = Section>) -> Self {
        Self {
            progress: sections
                .into_iter()
                .map(|section| SectionProgress {
                    section,
                    done: 0,
                    total: 0,
                    queued: 0,
                    failed: 0,
                })
                .collect(),
            current: None,
        }
    }

    pub fn count(&mut self, section: Section) -> &mut SectionProgress {
        let target = match section {
            Section::Area => Section::OnScreen,
            other => other,
        };
        if let Some(pos) = self.progress.iter().position(|p| p.section == target) {
            return &mut self.progress[pos];
        }
        self.progress.push(SectionProgress {
            section: target,
            done: 0,
            total: 0,
            queued: 0,
            failed: 0,
        });
        self.progress.last_mut().expect("just pushed")
    }

    pub fn get(&self, section: Section) -> Option<&SectionProgress> {
        self.progress.iter().find(|p| p.section == section)
    }

    pub(crate) fn work(
        &mut self,
        section: Section,
        place: Option<String>,
        lines_per_second: Option<f64>,
    ) {
        // Time left covers everything remaining across all sections (C20).
        let left: usize = self
            .progress
            .iter()
            .map(|p| p.total.saturating_sub(p.done + p.failed))
            .sum();
        self.current = Some(CurrentWork {
            section,
            place,
            time_left: lines_per_second
                .filter(|speed| speed.is_finite() && *speed > 0.0)
                .and_then(|speed| Duration::try_from_secs_f64(left as f64 / speed).ok()),
        });
    }
}

/// Map each extracted line to its section (`Menus`, `Story`, or `Other`) for
/// both Unity and RPG Maker games. Lines absent from this map belong to `Screen`.
pub fn section_map(extraction: &Extraction<'_>) -> std::collections::HashMap<String, Section> {
    let mut map = std::collections::HashMap::new();
    for (text, rank) in &extraction.sections {
        let sec = match rank.section {
            Section::Menus => Section::Menus,
            Section::Story => Section::Story,
            Section::Other => Section::Other,
            Section::OnScreen | Section::Area => Section::OnScreen,
        };
        map.insert(text.clone(), sec);
    }
    for (file, _, text) in &extraction.locations {
        map.entry(text.clone()).or_insert_with(|| {
            if extraction.name_box_names.contains(text) {
                Section::Menus
            } else {
                rpg_section(
                    Some(file.as_str()),
                    None,
                    extraction.ordered_dialogue_files.contains(file.as_str()),
                    false,
                )
            }
        });
    }
    map
}

/// Build the four standard sections (`Screen`, `Menus`, `Story`, `Other`) from
/// an extraction and a predicate telling whether each line is translated.
pub fn sections_from_extraction(
    extraction: &Extraction<'_>,
    is_done: impl Fn(&str) -> bool,
) -> Sections {
    let map = section_map(extraction);
    let mut sections = Sections::standard();
    for text in &extraction.unique {
        let sec = map.get(text).copied().unwrap_or(Section::Other);
        let row = sections.count(sec);
        row.total += 1;
        if is_done(text) {
            row.done += 1;
        }
    }
    sections
}

pub(super) struct Run {
    rows: Vec<Vec<Rank>>,
    promoted: std::collections::HashSet<String>,
    pub(super) view: Sections,
}

impl Run {
    pub(super) fn new(
        batches: &[SceneBatch<'_>],
        extraction: &Extraction<'_>,
        engine: EngineKind,
        live: bool,
        ctl: &super::Ctl,
        lookahead: &BTreeSet<String>,
        lookahead_params: &BTreeSet<String>,
    ) -> Self {
        use Section::*;
        let mut view = Sections::standard();
        let rows = batches
            .iter()
            .map(|batch| {
                batch
                    .texts
                    .iter()
                    .enumerate()
                    .map(|(i, text)| {
                        let rank = if live {
                            let base = extraction
                                .sections
                                .get(text)
                                .map(|r| match r.section {
                                    Menus => Menus,
                                    Story => Story,
                                    Other => Other,
                                    OnScreen | Area => OnScreen,
                                })
                                .or_else(|| {
                                    batch.files[i].map(|file| {
                                        rpg_section(
                                            Some(file),
                                            batch.lines[i].and_then(|line| line.command),
                                            extraction.ordered_dialogue_files.contains(file),
                                            batch.lines[i].is_some(),
                                        )
                                    })
                                })
                                .unwrap_or(OnScreen);
                            Rank::base(base)
                        } else if batch.priority {
                            Rank::base(OnScreen)
                        } else if let Some(rank) = extraction.sections.get(text) {
                            *rank
                        } else if batch.names
                            || extraction.name_box_names.contains(text)
                            || batch.lines[i].is_some_and(|line| line.name)
                            || lookahead_params.contains(text)
                        {
                            Rank::base(Menus)
                        } else if lookahead.contains(text) {
                            Rank::base(Other)
                        } else if engine != EngineKind::Unity && batch.files[i].is_none() {
                            Rank::base(Story)
                        } else {
                            let file = batch.files[i];
                            Rank::base(rpg_section(
                                file,
                                batch.lines[i].and_then(|line| line.command),
                                file.is_some_and(|file| {
                                    extraction.ordered_dialogue_files.contains(file)
                                }),
                                batch.lines[i].is_some(),
                            ))
                        };
                        let _ = ctl;
                        view.count(rank.section).total += 1;
                        rank
                    })
                    .collect()
            })
            .collect();
        Self {
            rows,
            promoted: std::collections::HashSet::new(),
            view,
        }
    }

    /// Add already-cached lines per section so the bar shows the whole game's
    /// progress rather than only the pending subset.
    pub(super) fn add_already_done(&mut self, cached_sections: &Sections) {
        for row in &cached_sections.progress {
            if row.done > 0 {
                let target = self.view.count(row.section);
                target.done += row.done;
                target.total += row.done;
            }
        }
    }

    pub(super) fn key(&self, index: usize) -> (Section, u8) {
        self.rows[index]
            .iter()
            .map(|rank| (rank.section, rank.weight))
            .min()
            .unwrap_or((Section::Other, 1))
    }

    pub(super) fn title(&mut self) {
        if let Some(rank) = self.rows.first_mut().and_then(|rows| rows.first_mut()) {
            self.view.count(rank.section).total -= 1;
            *rank = Rank::base(Section::Menus);
            self.view.count(rank.section).total += 1;
        }
    }

    pub(super) fn promote(
        &mut self,
        remaining: &[usize],
        batches: &[SceneBatch<'_>],
        lines: &std::collections::HashSet<&str>,
    ) {
        if lines.is_empty() {
            return;
        }
        // Keep each line in its own section and count it as queued there (C23).
        for &index in remaining {
            for (rank, text) in self.rows[index].iter().zip(&batches[index].texts) {
                if lines.contains(text.as_str()) && self.promoted.insert(text.clone()) {
                    self.view.count(rank.section).queued += 1;
                }
            }
        }
    }

    pub(super) fn finish(
        &mut self,
        index: usize,
        texts: &[String],
        failed: &std::collections::HashSet<&str>,
    ) {
        for (rank, text) in self.rows[index].iter().zip(texts) {
            let sec = self.view.count(rank.section);
            if self.promoted.remove(text) {
                sec.queued = sec.queued.saturating_sub(1);
            }
            if failed.contains(text.as_str()) {
                sec.failed += 1;
            } else {
                sec.done += 1;
            }
        }
    }

    pub(super) fn working(
        &mut self,
        index: Option<usize>,
        batches: &[SceneBatch<'_>],
        scenes: &[Scene],
        cache: &TranslationCache,
        speed: Option<f64>,
    ) {
        let Some(index) = index else {
            self.view.current = None;
            return;
        };
        let section = self.key(index).0;
        let place = batches[index]
            .scenes
            .iter()
            .zip(&self.rows[index])
            .filter(|(_, rank)| rank.section == section)
            .filter_map(|(scene, _)| scenes.get((*scene)?))
            .find_map(|scene| scene.context.map.as_deref())
            .filter(|name| !name.is_empty())
            .map(|name| {
                cache
                    .get(name)
                    .filter(|answer| !answer.trim().is_empty())
                    .unwrap_or(name)
                    .to_owned()
            });
        self.view.work(section, place, speed);
    }
}

fn rpg_section(
    file: Option<&str>,
    command: Option<(usize, usize)>,
    dialogue_file: bool,
    verified: bool,
) -> Section {
    let Some(file) = file else {
        return Section::Other;
    };
    let stem = std::path::Path::new(file)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file);
    if command.is_some()
        || dialogue_file
        || crate::engine::mvmz::play_events::map_of(file).is_some()
        || stem.eq_ignore_ascii_case("CommonEvents")
    {
        Section::Story
    } else if verified
        || ["plugins.js", "Scripts.rvdata2"].iter().any(|name| {
            std::path::Path::new(file)
                .file_name()
                .and_then(|file| file.to_str())
                .is_some_and(|file| file.eq_ignore_ascii_case(name))
        })
        || [
            "Actors",
            "Classes",
            "Skills",
            "Items",
            "Weapons",
            "Armors",
            "Enemies",
            "Troops",
            "States",
            "System",
            "MapInfos",
            "Tilesets",
            "Animations",
        ]
        .iter()
        .any(|name| stem.eq_ignore_ascii_case(name))
    {
        Section::Menus
    } else {
        Section::Other
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{
        mvmz::play_events::{Batch, Priority},
        AssetIndex,
    };

    struct Empty;
    impl AssetIndex for Empty {
        fn is_asset(&self, _value: &str) -> bool {
            false
        }
    }

    #[test]
    fn mv_and_unity_sections_reuse_every_request_and_preserve_prompt_dependencies() {
        for engine in [EngineKind::Mv, EngineKind::Unity] {
            let mut extraction = Extraction::new(&Empty);
            let batches = vec![
                SceneBatch::unlocated(vec!["Old Harbor".into()], Some("Map001.json"), false),
                SceneBatch::unlocated(
                    vec!["The scene takes place beyond the gate.".into()],
                    Some("Map003.json"),
                    false,
                ),
                SceneBatch::unlocated(
                    vec!["Open".into(), "Close".into()],
                    Some("System.json"),
                    false,
                ),
                SceneBatch::unlocated(vec!["Left over".into()], None, false),
            ];
            if engine == EngineKind::Unity {
                for (batch, section) in batches.iter().zip([
                    Section::Other,
                    Section::Story,
                    Section::Menus,
                    Section::Other,
                ]) {
                    for text in &batch.texts {
                        extraction
                            .sections
                            .insert(text.clone(), Rank::base(section));
                    }
                }
            }
            let mut progress = Run::new(
                &batches,
                &extraction,
                engine,
                false,
                &super::super::Ctl::silent(),
                &BTreeSet::from(["Left over".into()]),
                &BTreeSet::new(),
            );
            let priority = Priority::new(
                batches
                    .iter()
                    .enumerate()
                    .map(|(i, batch)| Batch {
                        fixed: false,
                        maps: Vec::new(),
                        scenes: batch.scenes.clone(),
                        texts: &batch.texts,
                        reads: if i == 2 {
                            vec!["Old Harbor"]
                        } else {
                            Vec::new()
                        },
                        writes: batch.texts.iter().map(String::as_str).collect(),
                    })
                    .collect(),
            );
            let before = [0, 1, 2, 3];
            let mut after = before;
            priority.reorder_by(&mut after, |index| (progress.key(index), index));
            assert_eq!(after, [0, 2, 1, 3], "the menu reads the first answer");
            let requests = |order: &[usize]| {
                order
                    .iter()
                    .map(|&i| batches[i].texts.clone())
                    .collect::<Vec<_>>()
            };
            let mut new = requests(&after);
            new.sort();
            let mut original = requests(&before);
            original.sort();
            assert_eq!(new, original);
            assert_eq!(new.len(), 4, "four planned requests in both orders");
            progress.promote(&after[1..], &batches, &["Open"].into_iter().collect());
            // "Open" belongs to Menus (C23): it stays in Menus and counts as queued there.
            assert_eq!(progress.view.count(Section::OnScreen).total, 0);
            assert_eq!(progress.view.count(Section::Menus).total, 2);
            assert_eq!(progress.view.count(Section::Menus).queued, 1);
            let failed = std::collections::HashSet::from(["Close"]);
            progress.finish(2, &batches[2].texts, &failed);
            assert_eq!(progress.view.count(Section::Menus).queued, 0);
            assert_eq!(progress.view.count(Section::Menus).done, 1);
            assert_eq!(progress.view.count(Section::Menus).failed, 1);
        }
    }

    #[test]
    fn plugin_parameters_and_vocab_precede_verified_story_and_unverified_candidates() {
        let mut extraction = Extraction::new(&Empty);
        extraction
            .ordered_dialogue_files
            .insert("fixture.csv".into());
        let batches = [
            SceneBatch::unlocated(vec!["Open menu".into()], Some("js/plugins.js"), false),
            SceneBatch::unlocated(vec!["Load game".into()], Some("Scripts.rvdata2"), false),
            SceneBatch::unlocated(vec!["The next scene".into()], Some("fixture.csv"), false),
            SceneBatch::unlocated(vec!["Raw candidate".into()], Some("Map001.json"), false),
            SceneBatch::unlocated(vec!["Plugin command label".into()], None, false),
        ];
        let lookahead = BTreeSet::from(["Raw candidate".into(), "Plugin command label".into()]);
        let params = BTreeSet::from(["Plugin command label".into()]);
        for engine in [EngineKind::Mv, EngineKind::Mz, EngineKind::VxAce] {
            let run = Run::new(
                &batches,
                &extraction,
                engine,
                false,
                &super::super::Ctl::silent(),
                &lookahead,
                &params,
            );
            assert_eq!(
                (0..batches.len())
                    .map(|index| run.key(index).0)
                    .collect::<Vec<_>>(),
                [
                    Section::Menus,
                    Section::Menus,
                    Section::Story,
                    Section::Other,
                    Section::Menus
                ],
            );
        }
    }

    #[test]
    fn host_snapshot_does_not_replace_sections_with_the_old_bar_during_a_copy() {
        let ctl = super::super::Ctl::default();
        let mut sections = Sections::with_sections([Section::Story]);
        sections.count(Section::Story).total = 5;
        ctl.set_sections(&sections);
        let lock = ctl.progress.sections.lock().unwrap();
        let (started, waiting) = std::sync::mpsc::channel();
        let (ready, reply) = std::sync::mpsc::channel();
        let worker = std::thread::spawn({
            let ctl = ctl.clone();
            move || {
                started.send(()).unwrap();
                ready.send(ctl.snapshot().sections).unwrap();
            }
        });
        waiting.recv().unwrap();
        let early = reply.recv_timeout(Duration::from_millis(100));
        drop(lock);
        worker.join().unwrap();
        assert_eq!(early, Err(std::sync::mpsc::RecvTimeoutError::Timeout));
        assert_eq!(reply.recv().unwrap(), sections);
    }

    #[test]
    fn unity_screen_batches_have_separate_live_views_and_a_busy_view_does_not_block() {
        let ctl = super::super::Ctl::default();
        let view = ctl.live_progress();
        ctl.start_live_batch();
        let mut sections = Sections::with_sections([Section::OnScreen]);
        sections.count(Section::OnScreen).total = 5;
        sections.work(Section::OnScreen, None, None);
        ctl.set_sections(&sections);
        let first = view.read().unwrap();
        assert_eq!(first.sections.progress[0].total, 5);

        let guard = ctl.progress.sections.lock().unwrap();
        assert!(view.read().is_none());
        drop(guard);

        ctl.clear_current_section();
        assert!(view.read().is_none());
        ctl.start_live_batch();
        sections.count(Section::OnScreen).total = 3;
        ctl.set_sections(&sections);
        let second = view.read().unwrap();
        assert!(second.id > first.id);
        assert_eq!(second.sections.progress[0].total, 3);
    }

    #[test]
    fn elapsed_speed_is_per_section_and_the_place_stays_available() {
        let mut sections = Sections::with_sections([Section::Story]);
        sections.count(Section::Story).total = 90;
        sections.count(Section::Story).done = 30;
        sections.work(Section::Story, Some("Old Harbor".into()), None);
        assert_eq!(sections.current.as_ref().unwrap().time_left, None);
        sections.work(Section::Story, Some("Old Harbor".into()), Some(2.0));
        assert_eq!(
            sections.current.unwrap().time_left,
            Some(Duration::from_secs(30))
        );
    }
}
