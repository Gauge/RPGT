#[cfg(test)]
use super::catalogue_models;
use super::{CatalogueEntry, TESTED_LANGUAGES};
use crate::codes::BatchLiterals;
use crate::config;
use crate::connections::Connection;
use crate::lang::canonical_lang_key;
use crate::llm::Llm;
use crate::pipeline::{self, CheckedAnswer, Ctl};
use crate::scriptcheck::benchmark_completeness;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::sync::OnceLock;
use std::time::Instant;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct LanguagePair {
    source: String,
    target: String,
}

impl LanguagePair {
    pub fn new(source: &str, target: &str) -> Result<Self> {
        let source = canonical_lang_key(source);
        let target = canonical_lang_key(target);
        ensure!(
            TESTED_LANGUAGES.contains(&source.as_str())
                && TESTED_LANGUAGES.contains(&target.as_str()),
            "Choose two languages from the tested set"
        );
        ensure!(
            source != target,
            "Choose different source and target languages"
        );
        Ok(Self { source, target })
    }

    /// Whether `profile` translates this pair.
    pub fn supported_by(&self, profile: &super::PromptProfile) -> bool {
        profile.supports(&self.source, &self.target)
    }

    pub fn parse(pair: &str) -> Result<Self> {
        let (source, target) = pair.split_once(':').context("Expected SOURCE:TARGET")?;
        ensure!(!target.contains(':'), "Expected SOURCE:TARGET");
        Self::new(source, target)
    }
}

impl fmt::Display for LanguagePair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} → {}", self.source, self.target)
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum PairRating {
    Poor,
    Ok,
    Good,
}

impl fmt::Display for PairRating {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Poor => "Poor",
            Self::Ok => "OK",
            Self::Good => "Good",
        })
    }
}

/// Store raw counts over all selected lines and the reference control when
/// available. Code integrity measures the first properly sized reply.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairMeasurement {
    pub strings: usize,
    pub accepted: usize,
    pub complete: usize,
    #[serde(default)]
    pub reference_complete: Option<usize>,
    pub code_checks: usize,
    pub code_failures: usize,
    pub chrf: f64,
    pub lines_per_minute: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairMetric {
    Chrf2,
    AcceptancePercent,
    CompletenessPercent,
}

impl std::fmt::Display for PairMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Chrf2 => f.write_str("chrF2"),
            Self::AcceptancePercent => f.write_str("acceptance %"),
            Self::CompletenessPercent => f.write_str("completeness %"),
        }
    }
}

pub type ThresholdMiss = (PairMetric, f64, f64);

impl PairMeasurement {
    pub fn completeness_percent(&self) -> f64 {
        // A control with no complete verdicts cannot calibrate the metric.
        let denominator = self
            .reference_complete
            .filter(|&count| count > 0)
            .unwrap_or(self.strings);
        (100.0 * self.complete as f64 / denominator as f64).min(100.0)
    }

    pub fn rating(&self) -> PairRating {
        if self
            .measures_against(PairRating::Good)
            .into_iter()
            .all(|(_, value, minimum)| value >= minimum)
        {
            PairRating::Good
        } else if self
            .measures_against(PairRating::Ok)
            .into_iter()
            .all(|(_, value, minimum)| value >= minimum)
        {
            PairRating::Ok
        } else {
            PairRating::Poor
        }
    }

    fn measures_against(&self, rating: PairRating) -> [(PairMetric, f64, f64); 3] {
        let (quality, acceptance, completeness) = match rating {
            PairRating::Good => (38.0, 95.0, 85.0),
            PairRating::Ok | PairRating::Poor => (25.0, 85.0, 70.0),
        };
        [
            (PairMetric::Chrf2, self.chrf, quality),
            (
                PairMetric::AcceptancePercent,
                100.0 * self.accepted as f64 / self.strings as f64,
                acceptance,
            ),
            (
                PairMetric::CompletenessPercent,
                self.completeness_percent(),
                completeness,
            ),
        ]
    }

    /// Structured threshold misses below the next rating tier, for GUI localization.
    pub fn threshold_misses(&self) -> Option<(PairRating, Vec<ThresholdMiss>)> {
        let next = match self.rating() {
            PairRating::Good => return None,
            PairRating::Ok => PairRating::Good,
            PairRating::Poor => PairRating::Ok,
        };
        let misses = self
            .measures_against(next)
            .into_iter()
            .filter(|(_, value, minimum)| value < minimum)
            .collect();
        Some((next, misses))
    }

    pub fn rating_detail(&self) -> String {
        let mut detail = self.summary();
        let Some((next, misses)) = self.threshold_misses() else {
            return detail;
        };
        let misses: Vec<_> = misses
            .into_iter()
            .map(|(metric, value, minimum)| format!("{metric} {value:.1} < {minimum:.0}"))
            .collect();
        detail.push_str(&format!("\nBelow {next} · {}", misses.join(" · ")));
        detail
    }

    pub fn summary(&self) -> String {
        let mut summary = format!(
            "chrF2 {:.1} · {}/{} accepted · {}/{} complete · {}/{} codes intact on first reply · {:.0} lines/min",
            self.chrf,
            self.accepted,
            self.strings,
            self.complete,
            self.strings,
            self.code_checks - self.code_failures,
            self.code_checks,
            self.lines_per_minute,
        );
        if let Some(reference) = self
            .reference_complete
            .filter(|&count| count != self.strings)
        {
            summary.push_str(&format!(
                " · {reference}/{} reference complete",
                self.strings
            ));
            if reference > 0 {
                summary.push_str(&format!(
                    " · {:.1}% calibrated complete",
                    self.completeness_percent()
                ));
            }
        }
        summary
    }

    fn valid(&self) -> bool {
        self.strings > 0
            && self.complete <= self.accepted
            && self.accepted <= self.strings
            && self
                .reference_complete
                .is_none_or(|count| count <= self.strings)
            && self.code_failures <= self.code_checks
            && self.code_checks <= self.strings
            && (0.0..=100.0).contains(&self.chrf)
            && self.lines_per_minute.is_finite()
            && self.lines_per_minute > 0.0
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairEvidence {
    pub host: String,
    pub source: String,
    pub target: String,
    pub synthetic: PairMeasurement,
    #[serde(default)]
    pub human: Option<PairMeasurement>,
    #[serde(default)]
    pub quality_score: Option<f64>,
}

impl PairEvidence {
    pub fn rating(&self) -> PairRating {
        self.human.map_or(self.synthetic.rating(), |human| {
            self.synthetic.rating().min(human.rating())
        })
    }

    pub(super) fn key(&self) -> Result<LanguagePair> {
        let pair = LanguagePair::new(&self.source, &self.target)?;
        ensure!(
            super::one_line(&self.host)
                && self.source == pair.source
                && self.target == pair.target
                && self.synthetic.valid()
                && self.human.is_none_or(|human| human.valid())
                && self
                    .quality_score
                    .is_none_or(|score| (0.0..=100.0).contains(&score)),
            "invalid language-pair evidence for {pair}"
        );
        Ok(pair)
    }
}

impl CatalogueEntry {
    pub fn evidence_for(&self, pair: &LanguagePair) -> Option<&PairEvidence> {
        self.pair_evidence
            .iter()
            .find(|row| row.source == pair.source && row.target == pair.target)
    }
}

const SYNTHETIC: &str = include_str!("../../../../../bench/synthetic-v1.json");

#[derive(Deserialize)]
struct SyntheticSet {
    version: u32,
    items: Vec<SyntheticLine>,
}

#[derive(Deserialize)]
struct SyntheticLine {
    id: String,
    source_language: String,
    text: String,
    category: String,
    #[serde(default)]
    constraint: String,
    #[serde(default)]
    keep: Vec<String>,
}

type SyntheticIndex = HashMap<String, Vec<SyntheticLine>>;

fn synthetic() -> Result<&'static SyntheticIndex> {
    static INDEX: OnceLock<Result<SyntheticIndex>> = OnceLock::new();
    INDEX
        .get_or_init(|| {
            let set: SyntheticSet = serde_json::from_str(SYNTHETIC)?;
            ensure!(set.version == 1, "Unsupported synthetic test set version");
            let mut index: SyntheticIndex = HashMap::new();
            for item in set.items {
                index
                    .entry(canonical_lang_key(&item.source_language))
                    .or_default()
                    .push(item);
            }
            Ok(index)
        })
        .as_ref()
        .map_err(|error| anyhow::anyhow!("{error:#}"))
}

/// The synthetic scenarios the quick check before Translate sends: a
/// dialogue line and a line with two colour codes.
const PREFLIGHT_SCENARIOS: [&str; 2] = ["03", "31"];

/// Two invented lines in `language` for the model check before Translate,
/// from the synthetic set, or `None` for a language it does not cover.
pub fn preflight_samples(language: &str) -> Option<[&'static str; 2]> {
    let rows = synthetic().ok()?.get(&canonical_lang_key(language))?;
    let pick = |scenario: &str| {
        rows.iter()
            .find(|row| {
                row.id
                    .rsplit_once('-')
                    .is_some_and(|(_, id)| id == scenario)
            })
            .map(|row| row.text.as_str())
    };
    Some([pick(PREFLIGHT_SCENARIOS[0])?, pick(PREFLIGHT_SCENARIOS[1])?])
}

// Within v1 the locale prefixes differ, and the final numeric ID identifies
// the same scenario in each edition. Category matching catches misalignment.
pub fn synthetic_reference(target: &str, id: &str, category: &str) -> Result<&'static str> {
    let key = canonical_lang_key(target);
    let (_, scenario) = id
        .rsplit_once('-')
        .context("Invalid synthetic scenario ID")?;
    synthetic()?
        .get(&key)
        .into_iter()
        .flatten()
        .find(|row| {
            row.category == category
                && row
                    .id
                    .rsplit_once('-')
                    .is_some_and(|(_, suffix)| suffix == scenario)
        })
        .map(|row| row.text.as_str())
        .with_context(|| format!("No synthetic reference for {id} in {target}"))
}

fn test_model(
    llm: &Llm,
    pair: &LanguagePair,
    ctl: &Ctl,
    log: &mut dyn FnMut(&str),
) -> Result<PairMeasurement> {
    let _progress = crate::llm::RateLimitProgress::install(ctl);
    let index = synthetic()?;
    let rows = index
        .get(&pair.source)
        .filter(|rows| !rows.is_empty())
        .context("No synthetic test lines for this source language")?;
    let source = rows[0].source_language.as_str();
    let target = index
        .get(&pair.target)
        .and_then(|rows| rows.first())
        .context("No synthetic test lines for this target language")?
        .source_language
        .as_str();
    let texts: Vec<_> = rows.iter().map(|row| row.text.clone()).collect();
    let references: Vec<_> = rows
        .iter()
        .map(|row| synthetic_reference(target, &row.id, &row.category))
        .collect::<Result<_>>()?;
    let reference_complete = rows
        .iter()
        .zip(&references)
        .filter(|(row, reference)| {
            benchmark_completeness(&row.text, reference, source, target, &row.keep) == "complete"
        })
        .count();
    let (max_batch, max_chars) = llm.batch_limits();
    let batches = pipeline::make_batches(&texts, max_batch, max_chars);
    let mut stats = PairMeasurement {
        strings: rows.len(),
        accepted: 0,
        complete: 0,
        reference_complete: Some(reference_complete),
        code_checks: 0,
        code_failures: 0,
        chrf: 0.0,
        lines_per_minute: 0.0,
    };
    let mut done = 0;
    let mut translated_batch = false;
    let start = Instant::now();
    llm.start_measurement();
    ctl.stage("Testing synthetic translations");
    ctl.set_progress(0, rows.len());
    for batch in &batches {
        ensure!(!ctl.cancelled(), "Language-pair test cancelled");
        let selected = &rows[done..done + batch.len()];
        let others = BatchLiterals::new(batch);
        let prepared: Vec<_> = batch.iter().map(|text| llm.prepare_line(text)).collect();
        let masked: Vec<_> = prepared.iter().map(|line| line.masked.clone()).collect();
        let contexts: Vec<_> = selected.iter().map(|row| row.constraint.clone()).collect();
        let fixed_names: Vec<_> = selected
            .iter()
            .flat_map(|row| &row.keep)
            .map(|term| (term.clone(), term.clone()))
            .collect();
        let replies = llm.translate_batch(
            &masked,
            source,
            target,
            Some(&contexts),
            &fixed_names,
            &[],
            0,
        );
        if let Some(reply) = llm
            .take_first_batch_reply()
            .filter(|reply| reply.answers.len() == batch.len())
        {
            stats.code_checks += batch.len();
            stats.code_failures += prepared
                .iter()
                .zip(reply.answers)
                .filter(|(line, answer)| line.restore(answer).is_none())
                .count();
        }
        match replies {
            Ok(replies) => {
                translated_batch = true;
                for (i, row) in selected.iter().enumerate() {
                    let reference = references[done + i];
                    let verdict = |answer| {
                        benchmark_completeness(&row.text, answer, source, target, &row.keep)
                    };
                    let (answer, _) = pipeline::check_batch_answer(
                        llm,
                        &prepared[i],
                        replies.get(i).map(String::as_str),
                        Some((&others, i)),
                        source,
                        target,
                        &contexts[i],
                    );
                    match answer {
                        CheckedAnswer::Translated(text)
                        | CheckedAnswer::Kept(text)
                        | CheckedAnswer::Partial(text) => {
                            stats.accepted += 1;
                            stats.complete += usize::from(verdict(&text) == "complete");
                            stats.chrf += super::pair_chrf(&text, reference);
                        }
                        CheckedAnswer::Failed(reason) => {
                            log(&format!("Synthetic line {} failed: {reason}", row.id))
                        }
                        CheckedAnswer::Refused => {
                            log(&format!("Synthetic line {} was refused", row.id))
                        }
                        CheckedAnswer::Stopped => return Err(crate::llm::TranslationStopped.into()),
                    }
                }
            }
            Err(error) if crate::llm::stopped(&error) => return Err(error),
            Err(error) => log(&format!(
                "Synthetic batch ending at line {} failed: {error:#}",
                done + batch.len()
            )),
        }
        done += batch.len();
        ctl.set_progress(done, rows.len());
    }
    ensure!(!ctl.cancelled(), "Language-pair test cancelled");
    ensure!(
        translated_batch,
        "The endpoint did not return a usable test batch. See the test log for details."
    );
    stats.chrf /= rows.len() as f64;
    stats.lines_per_minute = 60.0 * rows.len() as f64 / start.elapsed().as_secs_f64();
    Ok(stats)
}

pub fn test_connection_pair(
    cfg: &crate::config::Settings,
    connection: Option<&Connection>,
    pair: &LanguagePair,
    ctl: &Ctl,
    log: &mut dyn FnMut(&str),
) -> Result<PairMeasurement> {
    let mut settings = config::defaults();
    settings.connection.timeout = cfg.connection.timeout.or(settings.connection.timeout);
    settings.translation.thinking_effort = cfg
        .translation
        .thinking_effort
        .clone()
        .or(settings.translation.thinking_effort);
    settings.translation.no_thinking = cfg
        .translation
        .no_thinking
        .or(settings.translation.no_thinking);
    settings.translation.batch_strings = cfg
        .translation
        .batch_strings
        .or(settings.translation.batch_strings);
    settings.translation.batch_chars = cfg
        .translation
        .batch_chars
        .or(settings.translation.batch_chars);
    if let Some(connection) = connection {
        settings.connection.api_url = Some(connection.address.clone());
        settings.connection.model = Some(connection.model.clone());
        settings.connection.api_key = Some(config::connection_key(connection)?);
    } else {
        settings
            .connection
            .connections
            .clone_from(&cfg.connection.connections);
        settings
            .connection
            .active_connection
            .clone_from(&cfg.connection.active_connection);
        settings.connection.api_url = cfg
            .connection
            .api_url
            .clone()
            .or(settings.connection.api_url);
        settings.connection.model = cfg.connection.model.clone().or(settings.connection.model);
        settings.connection.api_key = cfg
            .connection
            .api_key
            .clone()
            .or(settings.connection.api_key);
    }
    if let Some(profile) =
        crate::runtime::endpoint_prompt_profile(settings.connection.model.as_deref().unwrap_or(""))?
    {
        ensure_supported(profile, pair)?;
    }
    let llm = Llm::new(&settings, log)?.with_cancellation(ctl);
    if let Some(connection) = connection.filter(|c| !c.model.trim().is_empty()) {
        ensure!(
            llm.model == connection.model.trim(),
            "Endpoint selected '{}' instead of '{}'",
            llm.model,
            connection.model
        );
    }
    if let Some(profile) = llm.prompt_profile() {
        ensure_supported(profile, pair)?;
    }
    test_model(&llm, pair, ctl, log)
}

pub fn test_managed_pair(
    model: &super::ManagedModel,
    pair: &LanguagePair,
    ctl: &Ctl,
    log: &mut dyn FnMut(&str),
) -> Result<PairMeasurement> {
    ensure_supported(model.profile(), pair)?;
    let llm = Llm::new_managed(&config::defaults(), model, log)?.with_cancellation(ctl);
    test_model(&llm, pair, ctl, log)
}

/// Refuse a pair the profile does not translate before any model starts.
pub fn ensure_supported(profile: &super::PromptProfile, pair: &LanguagePair) -> Result<()> {
    match profile.pair_refusal(&pair.source, &pair.target) {
        Some(refusal) => anyhow::bail!(refusal),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_a_pair_test_cancels_http_retries() {
        use crate::test_server::{Reply, Script, CHAT};

        let ctl = Ctl::silent();
        let cancel = ctl.cancel_trigger();
        let mut script = Script::default();
        script.expect("POST", CHAT, move |_| {
            cancel();
            Reply::raw(503, "Unavailable").retry_after(0)
        });
        let server = script.start();
        let llm = Llm::from_backend(
            &config::defaults(),
            crate::provider::Profile {
                base: server.url(),
                model: "fixture".into(),
                ..Default::default()
            },
            None,
            Box::new(crate::provider::EndpointBackend::default()),
        )
        .unwrap();
        let pair = LanguagePair::parse("ja:en").unwrap();
        let error = test_model(&llm, &pair, &ctl, &mut |_| {}).unwrap_err();
        assert!(crate::llm::stopped(&error), "{error:#}");
        assert_eq!(server.finish().len(), 1);
    }

    #[test]
    fn a_pair_test_is_refused_for_a_pair_the_profile_does_not_translate() {
        let plamo = crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap();
        let reversed = LanguagePair::new("english", "japanese").unwrap();
        let error = ensure_supported(plamo, &reversed).unwrap_err().to_string();
        assert!(error.contains("not English → Japanese"), "{error}");
        ensure_supported(plamo, &LanguagePair::new("japanese", "english").unwrap()).unwrap();
        let any = crate::runtime::prompt_profile("index-translate-2b").unwrap();
        ensure_supported(any, &reversed).unwrap();
    }

    #[test]
    fn every_tested_direction_has_aligned_synthetic_references() {
        let by_language = synthetic().unwrap();
        for &source in TESTED_LANGUAGES {
            assert!(by_language[source].len() >= 30);
            for &target in TESTED_LANGUAGES {
                if source == target {
                    continue;
                }
                for item in &by_language[source] {
                    let reference = synthetic_reference(target, &item.id, &item.category).unwrap();
                    assert!(
                        crate::codes::raw_codes_ok(&item.text, reference),
                        "{} to {target}",
                        item.id
                    );
                }
            }
        }
    }

    #[test]
    fn embedded_controls_match_live_synthetic_scoring_in_all_directions() {
        // The embedded results pair each model's observed count with the
        // reference control measured by the same version of the check.
        // The expanded Latin-script evidence improves these live controls.
        const GERMAN_SOURCES: &[&str] = &[
            "english",
            "french",
            "indonesian",
            "portuguese",
            "spanish",
            "vietnamese",
        ];
        let by_language = synthetic().unwrap();
        let models: Vec<_> = catalogue_models().unwrap().collect();
        for &source in TESTED_LANGUAGES {
            for &target in TESTED_LANGUAGES.iter().filter(|&&target| target != source) {
                let pair = LanguagePair::new(source, target).unwrap();
                let count = by_language[source]
                    .iter()
                    .filter(|row| {
                        let reference =
                            synthetic_reference(target, &row.id, &row.category).unwrap();
                        benchmark_completeness(&row.text, reference, source, target, &row.keep)
                            == "complete"
                    })
                    .count();
                // Results recorded before that expansion keep their own control.
                let archived = if target == "german" && GERMAN_SOURCES.contains(&source) {
                    assert_eq!(count, 28, "{pair}");
                    24
                } else {
                    count
                };
                for model in &models {
                    let Some(evidence) = model.evidence_for(&pair) else {
                        let profile =
                            crate::runtime::prompt_profile(&model.prompt_profile).unwrap();
                        assert!(!profile.supports(source, target), "{pair}");
                        continue;
                    };
                    let control = evidence.synthetic.reference_complete;
                    assert!(
                        control == Some(archived) || control == Some(count),
                        "{} {pair}: {control:?}",
                        model.id
                    );
                    assert!(evidence
                        .human
                        .is_none_or(|human| human.reference_complete.is_some()));
                }
            }
        }
    }

    #[test]
    fn rating_checks_each_metric_and_keeps_pair_variants_distinct() {
        let good = PairMeasurement {
            strings: 100,
            accepted: 95,
            complete: 85,
            reference_complete: None,
            chrf: 38.0,
            code_checks: 95,
            code_failures: 1,
            lines_per_minute: 100.0,
        };
        assert_eq!(good.rating(), PairRating::Good);
        for ok in [
            PairMeasurement { chrf: 37.9, ..good },
            PairMeasurement {
                accepted: 94,
                ..good
            },
            PairMeasurement {
                complete: 84,
                ..good
            },
        ] {
            assert_eq!(ok.rating(), PairRating::Ok);
        }
        assert_eq!(
            PairMeasurement {
                complete: 69,
                ..good
            }
            .rating(),
            PairRating::Poor
        );
        assert_eq!(
            LanguagePair::parse("ja:EN").unwrap(),
            LanguagePair::parse("Japanese:English").unwrap()
        );
        assert!(LanguagePair::parse("zh-Hant:zh-Hans").is_ok());
        assert!(LanguagePair::parse("ja:Japanese").is_err());
    }

    #[test]
    fn calibrates_only_completeness_against_the_matching_reference() {
        let measurement = PairMeasurement {
            strings: 34,
            accepted: 33,
            complete: 23,
            reference_complete: Some(27),
            chrf: 38.0,
            code_checks: 34,
            code_failures: 0,
            lines_per_minute: 100.0,
        };
        assert_eq!(measurement.rating(), PairRating::Good);
        assert!(measurement
            .rating_detail()
            .contains("27/34 reference complete"));
        assert_eq!(
            PairMeasurement {
                accepted: 32,
                ..measurement
            }
            .rating(),
            PairRating::Ok
        );
        assert_eq!(
            PairMeasurement {
                chrf: 37.9,
                ..measurement
            }
            .rating(),
            PairRating::Ok
        );
        assert_eq!(
            PairMeasurement {
                complete: 22,
                ..measurement
            }
            .rating(),
            PairRating::Ok
        );
        for absent in [None, Some(0), Some(34)] {
            assert_eq!(
                PairMeasurement {
                    reference_complete: absent,
                    ..measurement
                }
                .rating(),
                PairRating::Poor
            );
        }
        assert!(!PairMeasurement {
            reference_complete: Some(35),
            ..measurement
        }
        .valid());
    }
}
