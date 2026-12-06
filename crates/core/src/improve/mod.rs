//! Location-aware line suggestions for the editor and `rpgt improve`.
//! When the CLI applies lines to a copy the monitor is watching, it publishes
//! them to the running game.

use crate::pipeline::scene;

use crate::config::Settings;
use crate::{
    activity::{self, ActivityKind, GameRef, Location, Translation, TranslationResult},
    cache::{self, EditSnapshot, Entry, Pass, Provenance, TranslationCache},
    characters,
    codes::{self, BatchLiterals},
    config,
    detect::Game,
    extract, flow,
    llm::{self, Llm},
    pipeline::Ctl,
    rpgmaker::text_key,
    runtime,
    scriptcheck::translation_ok_with_names,
};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::HashSet, path::Path};

#[derive(Clone, Debug)]
pub struct Request {
    pub selector: String,
    pub window: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Outcome {
    Suggestion(Suggestion),
    Kept(String),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Suggestion {
    pub entry: Entry,
    pub reason: String,
}

#[derive(Clone, Debug)]
pub struct ResultLine {
    pub source: String,
    pub current: String,
    pub location: Location,
    pub outcome: Outcome,
    pub(crate) saved: bool,
    location_key: String,
    before: EditSnapshot,
}

impl ResultLine {
    /// Compare both entries under the cache lock. A review, manual edit or
    /// translation that landed during inference takes precedence.
    pub(crate) fn apply(&self, game: &Game, pair: (&str, &str)) -> Result<bool> {
        let Outcome::Suggestion(suggestion) = &self.outcome else {
            return Ok(false);
        };
        let hash = text_key(&self.source);
        let mut after = self.before.clone();
        after.replace(&hash, true, suggestion.entry.clone());
        cache::edit_update(
            &game.path,
            pair,
            (&hash, &self.location_key),
            &self.before,
            &after,
            true,
        )?;
        Ok(true)
    }

    pub fn snapshot(&self) -> &EditSnapshot {
        &self.before
    }

    pub(crate) fn emit(&self, game: &Game, applied: bool) {
        let (translation, result) = match &self.outcome {
            Outcome::Suggestion(suggestion) if applied => (
                Some(suggestion.entry.t.clone()),
                TranslationResult::Improved {
                    before: self.current.clone(),
                    reason: suggestion.reason.clone(),
                },
            ),
            Outcome::Suggestion(suggestion) => (
                Some(suggestion.entry.t.clone()),
                TranslationResult::KeptUnchanged {
                    reason: format!("suggestion ready · {}", suggestion.reason),
                },
            ),
            Outcome::Kept(reason) => (
                Some(self.current.clone()),
                TranslationResult::KeptUnchanged {
                    reason: reason.clone(),
                },
            ),
            Outcome::Failed(reason) => (
                Some(self.current.clone()),
                TranslationResult::Failed {
                    reason: reason.clone(),
                },
            ),
        };
        activity::emit(Some(&GameRef::from(game)), || {
            ActivityKind::Translation(Translation {
                source: self.source.clone(),
                translation,
                location: self.location.clone(),
                result,
            })
        });
    }
}

#[derive(Clone, Copy)]
pub enum Use<'a> {
    Suggest,
    Unattended(Option<&'a Path>),
}

pub fn cli(
    game: &Game,
    cfg: &Settings,
    requests: &[Request],
    apply: bool,
    log: &mut dyn FnMut(&str),
) -> Result<Vec<ResultLine>> {
    let target = flow::target_language(cfg);
    let source = flow::effective_source_language(cfg, None, &game.path)?
        .context("Choose a source language or translate the game first")?;
    let ctl = Ctl::silent();
    let copy = crate::workdir::copy_path_for(&game.path, &target);
    let monitoring = crate::observe::capture_active(&copy)?;
    let results = run(
        game,
        cfg,
        (&source, &target),
        Input::Locations(requests),
        if apply {
            Use::Unattended(monitoring.then_some(copy.as_path()))
        } else {
            Use::Suggest
        },
        None,
        log,
        &ctl,
        |_| {},
    )?;
    if apply && !monitoring && results.iter().any(|line| line.saved) {
        let pending = flow::PendingInjection::for_pair(cfg.clone(), source, target);
        pending.when_closed(game, false, log, &ctl)?;
    }
    Ok(results)
}

#[derive(Default)]
struct LineContext {
    scene: Value,
    previous: Vec<(String, String)>,
    names: Vec<(String, String)>,
    kept_names: Vec<String>,
    characters: Vec<String>,
    other: Vec<String>,
}

fn is_database_name(line: &scene::Line) -> bool {
    let file = line.file.rsplit('/').next().unwrap_or(&line.file);
    let table = file.split('.').next().unwrap_or(file);
    matches!(
        table,
        "Actors" | "Classes" | "Items" | "Skills" | "States" | "Enemies" | "MapInfos"
    ) && matches!(line.path.last(), Some(extract::Seg::Key(key)) if key == "name")
}

impl LineContext {
    fn new(
        scene: &scene::Scene,
        index: usize,
        cache: &TranslationCache,
        names: &[(String, String)],
        characters: &characters::Index,
        window: Option<&str>,
    ) -> Self {
        let line = &scene.lines[index];
        let start = index.saturating_sub(12);
        let end = (index + 13).min(scene.lines.len());
        let speaker = |line: &scene::Line| {
            let mut context = json!(line.speaker);
            if let Some(name) = line
                .speaker
                .as_ref()
                .and_then(|speaker| speaker.name.as_deref())
            {
                context["target_name"] = json!(characters.target_name(name, cache));
                if let Some(pronouns) = characters.pronouns(name) {
                    context["pronouns"] = json!(pronouns);
                }
            }
            context
        };
        let row = |line: &scene::Line| {
            json!({
                "source": line.source, "translation": line.answer(cache), "speaker": speaker(line)
            })
        };
        let kept_names = characters
            .kept_names()
            .into_iter()
            .filter(|name| line.source.contains(name))
            .map(str::to_owned)
            .collect();
        let characters = characters.header(
            scene.lines[start..end].iter().map(|line| line.key.as_str()),
            cache,
        );
        let names = crate::harness::glossary_hits(&line.source, None, names)
            .into_iter()
            .map(|(source, target)| (source.to_owned(), target.to_owned()))
            .collect::<Vec<_>>();
        let other = scene.lines[start..end]
            .iter()
            .enumerate()
            .filter(|(i, _)| start + i != index)
            .flat_map(|(_, line)| {
                [Some(line.source.as_str()), line.answer(cache)]
                    .into_iter()
                    .flatten()
            })
            .map(str::to_owned)
            .collect();
        let previous = scene.lines[start..index]
            .iter()
            .filter_map(|line| {
                line.answer(cache)
                    .map(|answer| (line.source.to_owned(), answer.to_owned()))
            })
            .collect();
        let scene = json!({
            "kind": scene.kind, "window": window, "place": scene.context,
            "speaker": speaker(line), "names": names, "characters": characters,
            "page": line.page, "name_field": line.name,
            "before": scene.lines[start..index].iter().map(row).collect::<Vec<_>>(),
            "after": scene.lines[index+1..end].iter().map(row).collect::<Vec<_>>(),
        });
        Self {
            scene,
            previous,
            names,
            kept_names,
            characters,
            other,
        }
    }
}

struct Draft {
    result: ResultLine,
    context: LineContext,
    candidates: Vec<codes::Restored>,
    rejected: Vec<String>,
}

fn complete(source: &str, text: &str, pair: (&str, &str), kept: &[&str]) -> bool {
    text != source
        && !codes::is_request_wrapper(text)
        && translation_ok_with_names(source, text, pair.0, pair.1, kept)
}

fn candidate_messages(
    layout: &runtime::RequestLayout,
    pair: (&str, &str),
    context: &LineContext,
    masked: &str,
) -> Vec<Value> {
    let mut system = layout.render("improve_system", &[("src", pair.0), ("tgt", pair.1)]);
    system.push_str(&context.scene.to_string());
    let mut messages = vec![json!({"role": "system", "content": system})];
    for (source, translation) in &context.previous {
        messages.push(json!({"role": "user", "content": source}));
        messages.push(json!({"role": "assistant", "content": translation}));
    }
    messages.push(json!({"role": "user", "content": masked}));
    messages
}

fn generate(draft: &mut Draft, llm: &Llm, pair: (&str, &str), scopes: &extract::EscapeScopes) {
    let source = &draft.result.source;
    let kept: Vec<_> = draft
        .context
        .kept_names
        .iter()
        .map(String::as_str)
        .collect();
    let boundaries = scopes.for_source(source);
    let prepared = llm.prepare_line_with_boundaries(source, boundaries.clone());
    let mut literals = vec![source.clone()];
    literals.extend(draft.context.other.iter().cloned());
    let literals = BatchLiterals::new(&literals);
    // A model with its own request shape (a dedicated translation model)
    // gets only the line, with the earlier lines in its context option: it
    // would translate the instructions above as text.
    let native_context = llm.native_improve().then(|| {
        let mut lines: Vec<String> = draft
            .context
            .previous
            .iter()
            .map(|(source, _)| source.clone())
            .collect();
        lines.push(source.clone());
        crate::pipeline::adjacency_context(&lines, lines.len() - 1)
    });
    for temperature in llm.request_layout().improve_temperatures() {
        let answer = match &native_context {
            Some(context) => llm
                .improve_native(&prepared.masked, pair.0, pair.1, context, temperature)
                .and_then(|answer| answer.context("The model has no native request")),
            None => llm.improve_chat(
                &candidate_messages(llm.request_layout(), pair, &draft.context, &prepared.masked),
                temperature,
                "stage improve candidates",
                None,
            ),
        };
        let candidate = answer.and_then(|answer| {
            let answer = answer.trim();
            ensure!(
                !codes::is_request_wrapper(answer)
                    && !llm::echoes_speaker(
                        source,
                        answer,
                        draft.context.scene["speaker"]["target_name"].as_str(),
                        &draft.context.characters,
                    ),
                "The model echoed the request"
            );
            ensure!(
                !literals.leaks(0, source, answer),
                "The model copied another scene line"
            );
            let answer = prepared
                .restore_recorded(answer)
                .context("Control codes were changed")?;
            ensure!(
                complete(source, &boundaries.separated(source, &answer), pair, &kept),
                "The translation failed the language or completeness checks"
            );
            ensure!(
                draft
                    .context
                    .names
                    .iter()
                    .all(|(_, name)| answer.to_lowercase().contains(&name.to_lowercase())),
                "The translation changed a game name"
            );
            Ok(answer)
        });
        match candidate {
            Ok(candidate)
                if candidate.text != draft.result.current
                    && !draft
                        .candidates
                        .iter()
                        .any(|answer| answer.text == candidate.text) =>
            {
                draft.candidates.push(candidate);
            }
            Ok(_) => {}
            Err(error) => draft.rejected.push(error.to_string()),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Verdict {
    best: usize,
    reason: String,
}

fn parse_verdict(raw: &str, count: usize) -> Result<Verdict> {
    let mut verdict: Verdict =
        serde_json::from_str(raw).context("The judge returned invalid JSON")?;
    verdict.reason = verdict.reason.trim().to_owned();
    ensure!(verdict.best <= count, "The judge chose an unknown answer");
    ensure!(
        !verdict.reason.is_empty()
            && !verdict.reason.contains(['\n', '\r'])
            && verdict.reason.chars().count() <= 300,
        "The judge did not give a short reason"
    );
    Ok(verdict)
}

pub(crate) fn judge_request(
    judge: &Llm,
    source: &str,
    current: &str,
    candidates: &[&str],
    context: &Value,
) -> Result<String> {
    let defaults = runtime::request_defaults();
    let payload = json!({
        "source": source, "current": current, "candidates": candidates, "context": context,
    });
    let mut schema = defaults.judge_schema.clone();
    schema["properties"]["best"]["enum"] = json!((0..=candidates.len()).collect::<Vec<_>>());
    judge.improve_chat(
        &[
            json!({"role": "system", "content": judge.request_layout().text("judge_system")}),
            json!({"role": "user", "content": payload.to_string()}),
        ],
        judge.request_layout().judge_temperature(),
        "stage improve judge",
        Some(&schema),
    )
}

#[cfg(test)]
pub(crate) fn golden_candidate_messages(
    layout: &runtime::RequestLayout,
    masked: &str,
) -> Vec<Value> {
    let context = LineContext {
        scene: json!({"speaker": {"target_name": "Guide"}}),
        previous: vec![("前の行".into(), "Earlier line".into())],
        ..Default::default()
    };
    candidate_messages(layout, ("Japanese", "English"), &context, masked)
}

fn choose(draft: &Draft, translator: &str, judge: Option<&Llm>) -> Result<Outcome> {
    if draft.candidates.is_empty() {
        return Ok(if draft.rejected.len() == 2 {
            Outcome::Failed(draft.rejected.join(" · "))
        } else {
            Outcome::Kept("Both samples kept the current wording.".into())
        });
    }
    let (best, reason) = if let Some(judge) = judge {
        let candidates: Vec<_> = draft
            .candidates
            .iter()
            .map(|answer| answer.text.as_str())
            .collect();
        let answer = judge_request(
            judge,
            &draft.result.source,
            &draft.result.current,
            &candidates,
            &draft.context.scene,
        )?;
        let verdict = parse_verdict(&answer, draft.candidates.len())?;
        (verdict.best, verdict.reason)
    } else {
        (1, "Not checked by a judge.".into())
    };
    if best == 0 {
        return Ok(Outcome::Kept(format!("already right · {reason}")));
    }
    let mut meta = Provenance::new(Pass::Improved, Some(translator), false);
    meta.judge = judge.map(|judge| judge.model.clone());
    let answer = &draft.candidates[best - 1];
    meta.escape_spaces = answer.spaces;
    Ok(Outcome::Suggestion(Suggestion {
        entry: Entry::new(&answer.text, meta),
        reason,
    }))
}

fn connect(
    cfg: &Settings,
    session: Option<flow::TranslationSession<'_>>,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
) -> Result<Llm> {
    match config::translator(cfg)? {
        config::Translator::Endpoint => {
            let llm = Llm::new(cfg, log)?;
            llm.emit_translator_identity(None);
            Ok(llm)
        }
        config::Translator::Managed(id) => flow::connect_managed_session(
            cfg,
            session.context("The managed translator session is missing")?,
            id,
            log,
            ctl,
        ),
    }
}

/// The model Improve writes and judges candidates with: the selected
/// translator, the one model that does everything. A leftover
/// `improve_model` setting from an older version is ignored.
fn improve_model(cfg: &Settings) -> Result<config::Translator<'_>> {
    config::translator(cfg)
}

/// The translator judges its own candidates when it can return a checked
/// verdict. A translation-only model, or one without JSON schema support,
/// leaves the suggestions "Not checked by a judge".
fn judge(cfg: &Settings, translator: Llm, log: &mut dyn FnMut(&str)) -> Option<Llm> {
    let endpoint_specialist = matches!(config::translator(cfg), Ok(config::Translator::Endpoint))
        && cfg.connection.endpoint_translation_only.unwrap_or(false);
    if endpoint_specialist || translator.translation_only().unwrap_or(true) {
        log(&format!(
            "{} only translates, so suggestions are not checked by a judge.",
            translator.model
        ));
        None
    } else if translator.supports_improve_judgment() {
        log(&format!("Improve judge: {}", translator.model));
        Some(translator)
    } else {
        log(&format!(
            "{} cannot return a checked verdict (it needs JSON schema support), so \
             suggestions are not checked by a judge.",
            translator.model
        ));
        None
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    game: &Game,
    cfg: &Settings,
    pair: (&str, &str),
    input: Input<'_>,
    usage: Use<'_>,
    session: Option<flow::TranslationSession<'_>>,
    log: &mut dyn FnMut(&str),
    ctl: &Ctl,
    mut progress: impl FnMut(&ResultLine),
) -> Result<Vec<ResultLine>> {
    // The same refusal as Translate for a pair-specific model.
    if let config::Translator::Managed(id) = improve_model(cfg)? {
        let profile = runtime::prompt_profile(&runtime::catalogue_model(id)?.prompt_profile)?;
        if let Some(refusal) = profile.pair_refusal(pair.0, pair.1) {
            anyhow::bail!(refusal);
        }
    }
    let scan = flow::scan_cfg(cfg, game)?;
    let assets = game.assets();
    let extraction = extract::extract(game, scan.as_ref(), assets.as_ref())?;
    let scenes = scene::assemble(game, &extraction)?;
    let cache = TranslationCache::for_game(&game.path, pair.0, pair.1)?;
    let characters = characters::Index::new(game, pair, &scenes, &extraction.name_box_names)?;
    let names = scenes
        .iter()
        .flat_map(|scene| &scene.lines)
        .filter(|line| is_database_name(line))
        .filter_map(|line| {
            line.answer(&cache)
                .map(|answer| (line.source.clone(), answer.into()))
        })
        .collect::<Vec<_>>();
    let Input::Locations(requests) = input;
    let mut seen = HashSet::new();
    let mut drafts = Vec::new();
    for request in requests.iter().cloned() {
        let found = scenes
            .iter()
            .flat_map(|scene| {
                scene
                    .lines
                    .iter()
                    .enumerate()
                    .map(move |(index, line)| (scene, index, line))
            })
            .filter(|(_, _, line)| matches_selector(game, line, &request.selector))
            .collect::<Vec<_>>();
        ensure!(
            !found.is_empty(),
            "No extracted line matches {}",
            request.selector
        );
        ensure!(
            found.len() == 1,
            "Several lines match {}. Pass a location or location hash.",
            request.selector
        );
        let (scene, index, line) = found[0];
        if !seen.insert(&line.key) {
            continue;
        }
        let hash = text_key(&line.source);
        let before = cache.edit_snapshot(&hash, &line.key);
        let effective = before.entry(&hash);
        let current = effective
            .as_ref()
            .map_or(line.source.as_str(), |entry| entry.t.as_str());
        let protected = effective
            .as_ref()
            .is_some_and(|entry| entry.meta.reviewed || entry.meta.pass == Pass::Manual)
            || cache
                .entry(&hash)
                .is_some_and(|entry| entry.meta.reviewed || entry.meta.pass == Pass::Manual)
            || before.local.as_ref().is_some_and(|local| {
                local.source == hash
                    && (local.entry.meta.reviewed || local.entry.meta.pass == Pass::Manual)
            });
        let outcome = if matches!(usage, Use::Unattended(_)) && protected {
            Outcome::Kept("This line was reviewed or edited by hand.".into())
        } else {
            Outcome::Kept(String::new())
        };
        drafts.push(Draft {
            result: ResultLine {
                source: line.source.clone(),
                current: current.into(),
                location: line.location(),
                outcome,
                location_key: line.key.clone(),
                before,
                saved: false,
            },
            context: LineContext::new(
                scene,
                index,
                &cache,
                &names,
                &characters,
                request.window.as_deref(),
            ),
            candidates: Vec::new(),
            rejected: Vec::new(),
        });
    }
    let local_session;
    let local_hardware;
    let session =
        if session.is_none() && matches!(improve_model(cfg)?, config::Translator::Managed(_)) {
            local_session = runtime::ManagedSession::default();
            local_hardware = runtime::Hardware::detect().with_preference(cfg);
            Some((&local_session, &local_hardware))
        } else {
            session
        };
    let ready =
        |draft: &Draft| matches!(&draft.result.outcome, Outcome::Kept(reason) if reason.is_empty());
    let _rate_limit = llm::RateLimitProgress::install(ctl);
    let mut model = String::new();
    let mut reviewer = None;
    if drafts.iter().any(ready) && !ctl.cancelled() {
        let translator = connect(cfg, session, log, ctl)?.with_cancellation(ctl);
        model.clone_from(&translator.model);
        for draft in drafts.iter_mut().filter(|draft| ready(draft)) {
            if ctl.cancelled() {
                break;
            }
            generate(draft, &translator, pair, &extraction.escape_scopes);
        }
        translator.save_profile();
        if !ctl.cancelled() && drafts.iter().any(|draft| !draft.candidates.is_empty()) {
            reviewer = judge(cfg, translator, log);
        }
    }
    let mut results = Vec::with_capacity(drafts.len());
    for mut draft in drafts {
        if ready(&draft) {
            draft.result.outcome = if ctl.cancelled() {
                Outcome::Kept("Improve stopped.".into())
            } else {
                choose(&draft, &model, reviewer.as_ref())
                    .unwrap_or_else(|error| Outcome::Failed(error.to_string()))
            };
        }
        let mut applied = false;
        if let Use::Unattended(copy) = usage {
            if matches!(&draft.result.outcome, Outcome::Suggestion(suggestion) if suggestion.entry.meta.judge.is_none())
            {
                draft.result.outcome = Outcome::Kept(
                    "Not checked by a judge. The unattended run kept the current text.".into(),
                );
            }
            match draft.result.apply(game, pair) {
                Ok(saved) => {
                    applied = saved;
                    draft.result.saved = saved;
                    if let (true, Some(copy)) = (saved, copy) {
                        if let Err(error) = crate::game_store::publish_live(copy, log, |_| {
                            publish_live(game, copy, &draft.result, &scenes, &cache)
                        }) {
                            draft.result.outcome =
                                Outcome::Failed(format!("Saved for the next launch. {error:#}"));
                        }
                    }
                }
                Err(error) => draft.result.outcome = Outcome::Failed(error.to_string()),
            }
        }
        draft.result.emit(game, applied);
        progress(&draft.result);
        results.push(draft.result);
    }
    if let Some(reviewer) = reviewer {
        reviewer.save_profile();
    }
    Ok(results)
}

pub enum Input<'a> {
    Locations(&'a [Request]),
}

fn matches_selector(game: &Game, line: &scene::Line, selector: &str) -> bool {
    if line.key == selector || text_key(&line.source) == selector {
        return true;
    }
    let file = if line.file == "plugins.js" {
        format!("{}/plugins.js", game.js_base)
    } else if line.file.contains('/') || matches!(line.file.as_str(), "package.json" | "index.html")
    {
        line.file.clone()
    } else {
        format!("{}/{}", game.data_base, line.file)
    };
    let pointer = extract::format_location(&line.path, None);
    let offset = line
        .offset
        .map_or_else(String::new, |offset| format!("@{offset}"));
    selector == format!("{file}#{pointer}{offset}")
        || selector == format!("{}#{pointer}{offset}", line.file)
}

fn publish_live(
    game: &Game,
    copy: &Path,
    result: &ResultLine,
    scenes: &[scene::Scene],
    cache: &TranslationCache,
) -> Result<()> {
    use crate::engine::mvmz::textfit;
    let Outcome::Suggestion(suggestion) = &result.outcome else {
        return Ok(());
    };
    // The live table keys on drawn text. Do not replace other occurrences
    // that only happen to share the same wording.
    let rows: Vec<_> = [&result.current, &result.source]
        .into_iter()
        .enumerate()
        .filter(|(index, key)| *index == 0 || *key != &result.current)
        .filter(|(_, key)| {
            !scenes.iter().flat_map(|scene| &scene.lines).any(|line| {
                line.key != result.location_key
                    && (line.source == **key || line.answer(cache) == Some(key.as_str()))
            })
        })
        .flat_map(|(_, key)| textfit::live_rows(key, &suggestion.entry.t))
        .collect();
    ensure!(
        !rows.is_empty(),
        "This wording cannot be replaced safely in the running game."
    );
    textfit::append_live(game, copy, &rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn improve_refuses_a_pair_the_selected_model_does_not_translate() {
        let dir = std::env::temp_dir().join(format!("rpgt-improve-pair-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::create_dir_all(dir.join("js")).unwrap();
        std::fs::write(dir.join("js/rmmz_core.js"), "// engine stub").unwrap();
        std::fs::write(dir.join("data/Map001.json"), r#"{"events":[]}"#).unwrap();
        let game = Game::detect(dir.to_str().unwrap()).unwrap();
        let cfg = Settings::from_iter([(
            config::TRANSLATOR_KEY.into(),
            config::Translator::Managed("plamo-3-translate-0-8b").setting(),
        )]);
        let error = run(
            &game,
            &cfg,
            ("Japanese", "French"),
            Input::Locations(&[]),
            Use::Suggest,
            None,
            &mut |_| {},
            &Ctl::silent(),
            |_| {},
        )
        .err()
        .unwrap()
        .to_string();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(
            error.contains("translates only Japanese → English, not Japanese → French"),
            "{error}"
        );
    }

    #[test]
    fn improve_uses_the_selected_translator_and_ignores_a_leftover_improve_model() {
        let mut cfg = Settings::from_iter([(
            config::TRANSLATOR_KEY.into(),
            config::Translator::Managed("index-translate-2b").setting(),
        )]);
        assert_eq!(
            improve_model(&cfg).unwrap(),
            config::Translator::Managed("index-translate-2b")
        );
        // A config written by 1.0.0 still has the key.
        cfg.insert(
            "improve_model".into(),
            serde_json::json!({"managed": "index-translate-9b"}),
        );
        assert_eq!(
            improve_model(&cfg).unwrap(),
            config::Translator::Managed("index-translate-2b")
        );
        cfg.insert(
            config::TRANSLATOR_KEY.into(),
            config::Translator::Endpoint.setting(),
        );
        assert_eq!(improve_model(&cfg).unwrap(), config::Translator::Endpoint);
    }

    #[test]
    fn no_judge_labels_the_first_valid_candidate() {
        let draft = Draft {
            result: ResultLine {
                source: "こんにちは".into(),
                current: "Hi".into(),
                location: Location {
                    file: String::new(),
                    path: String::new(),
                    script_offset: None,
                },
                outcome: Outcome::Kept(String::new()),
                saved: false,
                location_key: String::new(),
                before: EditSnapshot::default(),
            },
            context: LineContext {
                scene: json!({}),
                previous: Vec::new(),
                names: Vec::new(),
                kept_names: Vec::new(),
                characters: Vec::new(),
                other: Vec::new(),
            },
            candidates: vec![codes::Restored {
                text: "Hello".into(),
                spaces: 0,
            }],
            rejected: Vec::new(),
        };
        let Outcome::Suggestion(suggestion) = choose(&draft, "index-translate-9b", None).unwrap()
        else {
            panic!("expected a suggestion");
        };
        assert_eq!(suggestion.reason, "Not checked by a judge.");
        assert_eq!(suggestion.entry.meta.judge, None);
    }
}
