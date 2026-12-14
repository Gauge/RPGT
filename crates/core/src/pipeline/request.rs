//! Submit planned lines and keep their replies aligned with their inputs.

use super::plan::{BatchDependencies, SceneBatch};
use super::scene::Line;
use super::Ctl;
use crate::codes::PreparedLine;
use crate::extract::EscapeScopes;
use crate::llm::{self, Llm, ScenePrompt, ServiceRefusal};
use crate::{cache::TranslationCache, characters};

/// Resolve only the source subject while planning. The target name may arrive
/// later from a batch already in the plan.
pub(super) fn row_exchange_subject<'a>(
    batch: &SceneBatch<'_>,
    idx: usize,
    characters: &'a characters::Index,
    ctl: &Ctl,
) -> Option<&'a str> {
    if !characters.uses_exchange() {
        return None;
    }
    let line = batch.lines[idx];
    let source = &batch.texts[idx];
    let speaker = source_speaker(line);
    let shown = speaker.is_none().then(|| ctl.shown_for(source)).flatten();
    let speaker = speaker.or_else(|| shown.as_ref()?.speaker.as_deref());
    let with_context = batch.contexts.get(idx).is_some_and(|row| !row.is_empty());
    characters.exchange_source(source, line, speaker, with_context)
}

fn source_speaker(line: Option<&Line>) -> Option<&str> {
    line.filter(|line| !line.name)?
        .speaker
        .as_ref()?
        .name
        .as_deref()
}

pub(super) struct BatchPrompt {
    pub(super) speakers: Vec<Option<String>>,
    /// Where each on-screen line was drawn ("battle log (Scene_Battle)").
    pub(super) shown: Vec<Option<String>>,
    pub(super) header: Vec<String>,
    pub(super) row_headers: Vec<Vec<String>>,
    pub(super) glossary: Vec<(String, String)>,
    pub(super) exchanges: Vec<Option<crate::llm::CharacterExchange>>,
}

impl BatchPrompt {
    pub(super) fn new(
        scene_batch: &SceneBatch<'_>,
        characters: &characters::Index,
        cache: &TranslationCache,
        dependencies: &BatchDependencies<'_>,
        ctl: &Ctl,
    ) -> Self {
        let places: Vec<_> = scene_batch
            .texts
            .iter()
            .map(|text| ctl.shown_for(text))
            .collect();
        let speakers = scene_batch
            .lines
            .iter()
            .zip(&places)
            .map(|(&line, place)| {
                source_speaker(line)
                    .or_else(|| place.as_ref()?.speaker.as_deref())
                    .map(|name| characters.target_name(name, cache).to_owned())
            })
            .collect();
        let exchanges = dependencies
            .exchange_subjects
            .iter()
            .map(|subject| characters.exchange_for((*subject)?, cache))
            .collect();
        let shown = places
            .iter()
            .map(|place| place.as_ref().and_then(|place| place.line()))
            .collect();
        let header = characters.header(
            scene_batch
                .lines
                .iter()
                .flatten()
                .map(|line| line.key.as_str()),
            cache,
        );
        let glossary: Vec<_> = dependencies
            .terms
            .iter()
            .map(|&source| {
                let target = characters
                    .explicit_name(source, cache)
                    .or_else(|| cache.get(source))
                    .unwrap_or_default();
                (source.to_owned(), target.to_owned())
            })
            .collect();

        let row_headers = if scene_batch.lines.len() == 1 {
            vec![header.clone()]
        } else {
            scene_batch
                .lines
                .iter()
                .map(|line| characters.header(line.map(|line| line.key.as_str()), cache))
                .collect()
        };
        Self {
            speakers,
            shown,
            header,
            row_headers,
            glossary,
            exchanges,
        }
    }
}

pub(super) struct Request<'a> {
    pub pair: (&'a str, &'a str),
    pub escape_scopes: &'a EscapeScopes,
}

pub(super) struct RequestedBatch<'a> {
    pub items: Vec<PreparedLine<'a>>,
    pub results: Vec<anyhow::Result<Option<String>>>,
    pub first_reply_code_lines: usize,
    pub first_reply_code_ok: usize,
}

impl Request<'_> {
    pub(super) fn run<'a>(
        &self,
        scene_batch: &'a SceneBatch<'_>,
        llm: &Llm,
        prompt: &BatchPrompt,
        cancelled: impl Fn() -> bool,
        failed: impl FnOnce(&str),
    ) -> RequestedBatch<'a> {
        let BatchPrompt {
            speakers,
            shown,
            header,
            row_headers,
            glossary,
            exchanges,
        } = prompt;
        let batch = &scene_batch.texts;
        let items: Vec<_> = batch
            .iter()
            .map(|s| llm.prepare_line_with_boundaries(s, self.escape_scopes.for_source(s).clone()))
            .collect();
        let masked_list: Vec<_> = items.iter().map(|line| line.masked.clone()).collect();
        let lab_batch = llm.record_lab_batch(batch, &scene_batch.contexts);

        let first_request = llm.translate_scene(
            &masked_list,
            self.pair.0,
            self.pair.1,
            Some(&scene_batch.contexts),
            glossary,
            &[],
            ScenePrompt {
                speakers,
                characters: header,
                shown,
                exchanges,
            },
            0,
        );
        let first = llm.take_first_batch_reply();
        if let Some(first) = &first {
            llm.record_lab_first_reply(lab_batch, &first.answers);
        }
        let mut first_reply_code_lines = 0;
        let mut first_reply_code_ok = 0;
        for (idx, line) in items
            .iter()
            .enumerate()
            .filter(|(_, line)| !crate::codes::code_tokens(line.source()).is_empty())
        {
            first_reply_code_lines += 1;
            if first
                .as_ref()
                .and_then(|first| first.answers.get(idx))
                .and_then(|reply| line.restore(reply))
                .is_some()
            {
                first_reply_code_ok += 1;
            }
        }
        let results: Vec<anyhow::Result<Option<String>>> = match first_request {
            Ok(results) => results,
            Err(error) if error.is::<ServiceRefusal>() && batch.len() > 1 => {
                llm::wire("The service refused the batch. Checking each line separately.");
                masked_list
                    .iter()
                    .enumerate()
                    .map(|(idx, masked)| {
                        if cancelled() {
                            return Err(llm::TranslationStopped.into());
                        }
                        let header = &row_headers[idx];
                        let answers = llm.translate_scene(
                            std::slice::from_ref(masked),
                            self.pair.0,
                            self.pair.1,
                            scene_batch.contexts.get(idx).map(std::slice::from_ref),
                            glossary,
                            &[],
                            ScenePrompt {
                                speakers: &speakers[idx..=idx],
                                characters: header,
                                shown: &shown[idx..=idx],
                                exchanges: exchanges
                                    .get(idx)
                                    .map(std::slice::from_ref)
                                    .unwrap_or_default(),
                            },
                            0,
                        )?;
                        answers.into_iter().next().unwrap_or(Ok(None))
                    })
                    .collect::<Vec<_>>()
            }
            Err(error) => {
                if !error.is::<ServiceRefusal>() && !llm::stopped(&error) {
                    failed(&error.to_string());
                }
                llm::failed_rows(batch.len(), error).collect()
            }
        };
        RequestedBatch {
            items,
            results,
            first_reply_code_lines,
            first_reply_code_ok,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_server::{Reply, Script, CHAT};
    use serde_json::{json, Value};

    use crate::characters::Index;
    use crate::pipeline::{plan, scene::Scene};

    const PAIR: (&str, &str) = ("Japanese", "English");
    const HE: &str = "トリオ";
    const SHE: &str = "ミレア";
    const DROPPED: &str = "先に帰ってしまった。";
    const HE_EXCHANGE: (&str, &str) = (
        "トリオの話をしよう。彼は男性だ。",
        "Let's talk about Torio. He is a man.",
    );
    const SHE_EXCHANGE: (&str, &str) = (
        "ミレアの話をしよう。彼女は女性だ。",
        "Let's talk about Milea. She is a woman.",
    );

    fn exchange_fixture(
        root: &std::path::Path,
        rows: &[(&str, Option<&str>)],
    ) -> (crate::detect::Game, Vec<Scene>) {
        let game = crate::detect::Game {
            path: root.to_owned(),
            engine: crate::engine::EngineKind::Mz,
            exe: None,
            title: String::new(),
            data_base: "data".into(),
            js_base: "js".into(),
        };
        let db = root.join("data");
        std::fs::create_dir_all(&db).unwrap();
        std::fs::write(
            db.join("Actors.json"),
            json!([null, {"name": HE, "profile": "he/him"}, {"name": SHE, "profile": "she/her"}])
                .to_string(),
        )
        .unwrap();
        let lines = rows
            .iter()
            .enumerate()
            .map(|(idx, &(source, speaker))| Line {
                source: source.into(),
                file: "Map001.json".into(),
                path: vec![crate::extract::Seg::Idx(idx)],
                offset: None,
                key: idx.to_string(),
                command: None,
                message_row: None,
                speaker: speaker.map(|name| crate::engine::mvmz::scenes::Speaker {
                    name: Some(name.into()),
                    ..Default::default()
                }),
                name: false,
                page: None,
            })
            .collect();
        (
            game,
            vec![Scene {
                kind: "Conversation".into(),
                context: Default::default(),
                lines,
            }],
        )
    }

    fn fixture_profile(edit: impl FnOnce(&mut Value)) -> &'static crate::runtime::PromptProfile {
        let mut profiles: Value =
            serde_json::from_str(include_str!("../../../../catalogue/prompt-profiles.json"))
                .unwrap();
        let rows = profiles["profiles"].as_array_mut().unwrap();
        rows.retain(|profile| profile["id"] == "plamo-3-translate-0-8b");
        edit(&mut rows[0]);
        Box::leak(Box::new(
            crate::runtime::parse_prompt_profiles(&profiles.to_string())
                .unwrap()
                .pop()
                .unwrap(),
        ))
    }

    #[test]
    fn first_translate_uses_the_name_translated_in_the_same_run() {
        const MENTION: &str = "トリオに知らせた。";
        let home = crate::runtime::tests::TestHome::new();
        let (game, _) = exchange_fixture(home.path(), &[]);
        std::fs::create_dir_all(game.path.join("js")).unwrap();
        std::fs::write(game.path.join("js/rmmz_core.js"), "// synthetic MZ core").unwrap();
        std::fs::write(
            game.path.join("data/Actors.json"),
            json!([null, {"id": 1, "name": HE, "profile": "he/him"}]).to_string(),
        )
        .unwrap();
        std::fs::write(
            game.path.join("data/Map001.json"),
            json!({"events": [null, {"pages": [{"list": [
                {"code": 101, "parameters": ["", 0, 0, 2, ""]},
                {"code": 401, "parameters": [MENTION]},
                {"code": 401, "parameters": [DROPPED]},
                {"code": 0, "parameters": []},
            ]}]}]})
            .to_string(),
        )
        .unwrap();
        let mut script = Script::default();
        script.respond(|request| match request.path.as_str() {
            "/tokenize" => Reply::json(200, json!({"tokens":[1]})),
            CHAT => match request.user() {
                HE => Reply::chat("Torio").delay(std::time::Duration::from_millis(100)),
                MENTION => Reply::chat("I told Torio."),
                DROPPED => Reply::chat("He left early."),
                other => Reply::chat(other),
            },
            _ => Reply::raw(404, "fixture route unavailable"),
        });
        let server = script.start();
        let profile = crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap();
        let mut cfg = crate::config::defaults();
        cfg.insert("source_language".into(), PAIR.0.into());
        cfg.insert("target_language".into(), PAIR.1.into());
        let scan = crate::engine::scan_cfg(&cfg, &game).unwrap();
        let mut cache =
            TranslationCache::at(home.path().join("cache.json"), PAIR.0, PAIR.1).unwrap();
        assert_eq!(cache.len(), 0);
        let mut ctl = Ctl::silent();
        ctl.set_model_checked(true);
        let mut connect = |cfg: &crate::config::Settings, log: &mut dyn FnMut(&str)| {
            let mut llm = Llm::with_prompt_profile(cfg, &server.url(), "fixture", profile, log)?;
            llm.set_lab_dispatch(4, None);
            Ok(llm)
        };
        crate::pipeline::translate_game_inner(
            &game,
            &mut cfg,
            scan.as_ref(),
            plan::Scope::Translate {
                again: false,
                limit: None,
            },
            &mut |_| {},
            &ctl,
            Some(crate::pipeline::ManagedTranslation {
                profile,
                connect: &mut connect,
                judge: None,
            }),
            Some(&mut cache),
            None,
        )
        .unwrap();
        assert_eq!(cache.get(HE), Some("Torio"));
        assert_eq!(cache.get(DROPPED), Some("He left early."));
        let requests = server.finish();
        let chat: Vec<_> = requests
            .iter()
            .filter(|request| {
                request.path == CHAT && matches!(request.user(), HE | MENTION | DROPPED)
            })
            .collect();
        assert_eq!(chat.len(), 3);
        assert_eq!(chat.first().unwrap().user(), HE);
        for text in [MENTION, DROPPED] {
            let request = chat.iter().find(|request| request.user() == text).unwrap();
            assert_eq!(
                request.body["messages"],
                json!([
                    {"role": "user", "content": HE_EXCHANGE.0},
                    {"role": "assistant", "content": HE_EXCHANGE.1},
                    {"role": "user", "content": text},
                ]),
                "{text}"
            );
        }
    }

    #[test]
    fn translate_sends_a_guessed_exchange_without_changing_the_resource_file() {
        const FIRST: &str = "俺は封筒を折る。";
        const SECOND: &str = "俺が切手を貼る。";
        const THIRD: &str = "これで送れる。";
        const MENTION: &str = "トリオはもう出発した。";
        let home = crate::runtime::tests::TestHome::new();
        let (game, _) = exchange_fixture(home.path(), &[]);
        std::fs::write(
            game.path.join("data/Actors.json"),
            json!([null, {"id": 1, "name": HE, "profile": ""}]).to_string(),
        )
        .unwrap();
        std::fs::write(
            game.path.join("data/Map001.json"),
            json!({"events": [null, {"pages": [{"list": [
                {"code": 101, "parameters": ["", 0, 0, 2, HE]},
                {"code": 401, "parameters": [FIRST]},
                {"code": 401, "parameters": [SECOND]},
                {"code": 401, "parameters": [THIRD]},
                {"code": 101, "parameters": ["", 0, 0, 2, ""]},
                {"code": 401, "parameters": [MENTION]},
                {"code": 0, "parameters": []},
            ]}]}]})
            .to_string(),
        )
        .unwrap();
        // Seed a resource file through the editor API, with a note on the
        // candidate and no user or model choice to mask the guess.
        crate::characters::set(&game, PAIR, HE, None, Some("Folds envelopes")).unwrap();
        let path = crate::resources::resource_path(&game, PAIR.0, PAIR.1).unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut script = Script::default();
        script.respond(|request| match request.path.as_str() {
            "/tokenize" => Reply::json(200, json!({"tokens":[1]})),
            CHAT => Reply::chat(match request.user() {
                HE => "Torio",
                FIRST => "I'll fold the envelope.",
                SECOND => "I'll put on the stamp.",
                THIRD => "Now I can send it.",
                MENTION => "Torio already left.",
                other => panic!("unexpected user message {other:?}"),
            }),
            _ => Reply::raw(404, "fixture route unavailable"),
        });
        let server = script.start();
        let profile = crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap();
        let mut cfg = crate::config::defaults();
        cfg.insert("source_language".into(), PAIR.0.into());
        cfg.insert("target_language".into(), PAIR.1.into());
        let scan = crate::engine::scan_cfg(&cfg, &game).unwrap();
        let mut cache =
            TranslationCache::at(home.path().join("cache.json"), PAIR.0, PAIR.1).unwrap();
        let mut ctl = Ctl::silent();
        ctl.set_model_checked(true);
        let mut connect = |cfg: &crate::config::Settings, log: &mut dyn FnMut(&str)| {
            Llm::with_prompt_profile(cfg, &server.url(), "fixture", profile, log)
        };
        crate::pipeline::translate_game_inner(
            &game,
            &mut cfg,
            scan.as_ref(),
            plan::Scope::Translate {
                again: false,
                limit: None,
            },
            &mut |_| {},
            &ctl,
            Some(crate::pipeline::ManagedTranslation {
                profile,
                connect: &mut connect,
                judge: None,
            }),
            Some(&mut cache),
            None,
        )
        .unwrap();
        assert_eq!(cache.get(MENTION), Some("Torio already left."));
        let requests = server.finish();
        let mention = requests
            .iter()
            .find(|request| request.path == CHAT && request.user() == MENTION)
            .unwrap();
        assert_eq!(
            mention.body["messages"],
            json!([
                {"role": "user", "content": HE_EXCHANGE.0},
                {"role": "assistant", "content": HE_EXCHANGE.1},
                {"role": "user", "content": MENTION},
            ])
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn character_exchange_request_goldens() {
        struct Case {
            label: &'static str,
            source: &'static str,
            before: Option<&'static str>,
            speaker: Option<&'static str>,
            annotation: Option<&'static str>,
            target: Option<&'static str>,
            profile: &'static crate::runtime::PromptProfile,
            context: Option<&'static str>,
            exchange: Option<(&'static str, &'static str)>,
        }
        let profile = crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap();
        let without = fixture_profile(|profile| {
            profile
                .as_object_mut()
                .unwrap()
                .remove("character_exchange");
        });
        let small_budget = fixture_profile(|profile| profile["context_budget_chars"] = json!(55));
        let he = Case {
            label: "he",
            source: "トリオを見かけた。",
            before: None,
            speaker: None,
            annotation: None,
            target: Some("Torio"),
            profile,
            context: None,
            exchange: Some(HE_EXCHANGE),
        };
        let cases = [
            Case {
                label: "she",
                source: "ミレアを見かけた。",
                exchange: Some(SHE_EXCHANGE),
                ..he
            },
            Case {
                label: "unknown",
                annotation: Some("unknown"),
                exchange: None,
                ..he
            },
            Case {
                label: "they",
                annotation: Some("they"),
                exchange: None,
                ..he
            },
            Case {
                label: "custom",
                annotation: Some("ze"),
                exchange: None,
                ..he
            },
            Case {
                label: "speaker",
                speaker: Some(HE),
                exchange: None,
                ..he
            },
            Case {
                label: "previous",
                source: DROPPED,
                before: Some(he.source),
                context: Some("before: トリオを見かけた。"),
                ..he
            },
            Case {
                label: "nearest previous with a name",
                source: DROPPED,
                before: Some("ミレアが来た。"),
                context: Some("before: ミレアが来た。"),
                exchange: Some(SHE_EXCHANGE),
                ..he
            },
            Case {
                label: "two names and a repeated name",
                source: "トリオとミレアが話した。トリオは帰った。",
                ..he
            },
            Case {
                label: "last name",
                source: "トリオとミレアが話した。",
                exchange: Some(SHE_EXCHANGE),
                ..he
            },
            Case {
                label: "skip the last name when it is the speaker",
                source: "トリオとミレアが話した。",
                speaker: Some(SHE),
                ..he
            },
            Case {
                label: "untranslated",
                target: None,
                exchange: None,
                ..he
            },
            Case {
                label: "source script",
                target: Some("Torioトリオ"),
                exchange: None,
                ..he
            },
            Case {
                label: "reserved token",
                target: Some("Torio<|plamo:op|>"),
                exchange: None,
                ..he
            },
            Case {
                label: "game code",
                target: Some(r"Torio\V[1]"),
                exchange: None,
                ..he
            },
            Case {
                label: "over budget",
                source: DROPPED,
                before: Some(he.source),
                context: Some("before: トリオを見かけた。"),
                profile: small_budget,
                exchange: None,
                ..he
            },
            Case {
                label: "no profile field",
                profile: without,
                exchange: None,
                ..he
            },
            he,
        ];
        let mut mismatches = Vec::new();
        for case in cases {
            let home = crate::runtime::tests::TestHome::new();
            let mut rows = Vec::new();
            rows.extend(case.before.map(|text| (text, None)));
            rows.push((case.source, case.speaker));
            let (game, scenes) = exchange_fixture(home.path(), &rows);
            let mut cache =
                TranslationCache::at(home.path().join("cache.json"), PAIR.0, PAIR.1).unwrap();
            if let Some(target) = case.target {
                cache.put(HE, target);
            }
            cache.put(SHE, "Milea");
            // Keep the test's resource writes in its own fixture root.
            let mut characters = Index::new(&game, PAIR, &scenes, &Default::default()).unwrap();
            if let Some(pronoun) = case.annotation {
                crate::characters::set(&game, PAIR, HE, Some(pronoun), None).unwrap();
                characters = Index::new(&game, PAIR, &scenes, &Default::default()).unwrap();
            }
            characters.configure_exchanges(Some(case.profile), PAIR, &scenes, None);
            let [batch] = plan::scene_batches(
                &scenes,
                &[case.source.into()],
                &Default::default(),
                &[case.source].into(),
                &Default::default(),
                (1, 1600),
                true,
            )
            .try_into()
            .ok()
            .unwrap();
            let ctl = Ctl::default();
            let deps =
                BatchDependencies::new(&batch, &characters, &plan::GlossaryMatcher::new(&[]), &ctl);
            let prompt = BatchPrompt::new(&batch, &characters, &cache, &deps, &ctl);
            let mut messages = Vec::new();
            if let Some((user, assistant)) = case.exchange {
                messages.push(json!({"role": "user", "content": user}));
                messages.push(json!({"role": "assistant", "content": assistant}));
            }
            messages.push(json!({"role": "user", "content": case.source}));
            let mut kwargs = json!({"source_lang": "ja", "target_lang": "en"});
            if let Some(context) = case.context {
                kwargs["context"] = json!(context);
            }
            let golden = json!({
                "model": "fixture",
                "messages": messages,
                "temperature": 0.0,
                "top_p": 1.0,
                "top_k": 0,
                "min_p": 0.0,
                "repeat_penalty": 1.0,
                "max_tokens": 128,
                "chat_template_kwargs": kwargs,
            })
            .to_string();
            let mut script = Script::default();
            script.expect("POST", "/tokenize", |_| {
                Reply::json(200, json!({"tokens":[1]}))
            });
            script.chat(Reply::chat("She left early."));
            let server = script.start();
            let llm = Llm::with_prompt_profile(
                &crate::config::defaults(),
                &server.url(),
                "fixture",
                case.profile,
                &mut |_| {},
            )
            .unwrap();
            let requested = (Request {
                pair: PAIR,
                escape_scopes: &EscapeScopes::default(),
            })
            .run(&batch, &llm, &prompt, || false, |reason| panic!("{reason}"));
            assert_eq!(
                requested.results[0].as_ref().unwrap().as_deref(),
                Some("She left early.")
            );
            let requests = server.finish();
            let raw = &requests
                .iter()
                .find(|request| request.path == CHAT)
                .unwrap()
                .raw;
            if raw != golden.as_bytes() {
                mismatches.push(format!(
                    "{}: expected {golden} but got {}",
                    case.label,
                    String::from_utf8_lossy(raw)
                ));
            }
        }
        assert!(mismatches.is_empty(), "{}", mismatches.join("\n"));
    }

    #[test]
    fn exchange_echo_is_rejected_and_the_single_line_retry_keeps_the_exchange() {
        let home = crate::runtime::tests::TestHome::new();
        let (game, scenes) = exchange_fixture(
            home.path(),
            &[("トリオに知らせた。", None), (DROPPED, None)],
        );
        let profile = crate::runtime::prompt_profile("plamo-3-translate-2b").unwrap();
        let mut cache =
            TranslationCache::at(home.path().join("cache.json"), PAIR.0, PAIR.1).unwrap();
        cache.put(HE, "Torio");
        let mut characters = Index::new(&game, PAIR, &scenes, &Default::default()).unwrap();
        characters.configure_exchanges(Some(profile), PAIR, &scenes, None);
        let batch = plan::scene_batches(
            &scenes,
            &[DROPPED.into()],
            &Default::default(),
            &[DROPPED].into(),
            &Default::default(),
            (1, 1600),
            true,
        )
        .pop()
        .unwrap();
        let ctl = Ctl::default();
        let deps =
            BatchDependencies::new(&batch, &characters, &plan::GlossaryMatcher::new(&[]), &ctl);
        let prompt = BatchPrompt::new(&batch, &characters, &cache, &deps, &ctl);
        let mut script = Script::default();
        for _ in 0..2 {
            script.expect("POST", "/tokenize", |_| {
                Reply::json(200, json!({"tokens":[1]}))
            });
        }
        for answer in [HE_EXCHANGE.1, HE_EXCHANGE.1, "He left early."] {
            script.chat(Reply::chat(answer));
        }
        let server = script.start();
        let llm = Llm::with_prompt_profile(
            &crate::config::defaults(),
            &server.url(),
            "fixture",
            profile,
            &mut |_| {},
        )
        .unwrap();
        let requested = (Request {
            pair: PAIR,
            escape_scopes: &EscapeScopes::default(),
        })
        .run(&batch, &llm, &prompt, || false, |reason| panic!("{reason}"));
        assert!(
            requested.results[0].as_ref().unwrap().is_none(),
            "the batch echo must be rejected"
        );
        let verified = (super::super::verify::Verify {
            pair: PAIR,
            kept_names: &[],
            runtime: &Default::default(),
        })
        .run(&batch, &llm, &prompt, requested, false, |_, _, _| {});
        assert!(
            matches!(&verified.answers[0].0, super::super::CheckedAnswer::Translated(text) if text == "He left early.")
        );
        assert!(verified.answers[0].1);
        let requests = server.finish();
        for request in requests.iter().filter(|request| request.path == CHAT) {
            assert_eq!(
                request.body["messages"],
                json!([
                    {"role": "user", "content": HE_EXCHANGE.0},
                    {"role": "assistant", "content": HE_EXCHANGE.1},
                    {"role": "user", "content": DROPPED},
                ])
            );
            assert_eq!(
                request.body["chat_template_kwargs"]["context"],
                "before: トリオに知らせた。"
            );
        }
    }

    #[test]
    fn only_an_affected_neighbour_and_direct_mentions_become_stale_after_a_pronoun_change() {
        let home = crate::runtime::tests::TestHome::new();
        let rows = [
            ("トリオに知らせた。", None),
            (DROPPED, None),
            ("合図を待っていた。", None),
            ("ミレアが扉に戻った。", None),
            ("赤い窓を開けた。", None),
        ];
        let (game, scenes) = exchange_fixture(home.path(), &rows);
        let profile = crate::runtime::prompt_profile("plamo-3-translate-0-8b").unwrap();
        let mut cache =
            TranslationCache::at(home.path().join("cache.json"), PAIR.0, PAIR.1).unwrap();
        cache.put(HE, "Torio");
        cache.put(SHE, "Milea");
        for (i, (text, _)) in rows.into_iter().enumerate() {
            cache.put_with_meta(
                text,
                "A fixture translation.",
                json!({
                    "time": "2000-01-01T00:00:00Z",
                    "reviewed": i == 2,
                })
                .as_object()
                .unwrap()
                .clone(),
            );
        }
        crate::characters::set(&game, PAIR, HE, Some("they"), None).unwrap();
        let mut characters = Index::new(&game, PAIR, &scenes, &Default::default()).unwrap();
        characters.configure_exchanges(Some(profile), PAIR, &scenes, None);
        struct NoAssets;
        impl crate::engine::AssetIndex for NoAssets {
            fn is_asset(&self, _: &str) -> bool {
                false
            }
        }
        let mut ex = crate::extract::Extraction::new(&NoAssets);
        ex.unique = rows.iter().map(|(text, _)| (*text).into()).collect();
        let unique = ex.unique.iter().collect::<Vec<_>>();
        let cache_plan = plan::CachePlan::read_with_options(
            &cache,
            &ex,
            &unique,
            &scenes,
            &characters,
            &Default::default(),
            None,
            None,
            1,
            None,
        );
        assert_eq!(
            cache_plan.stale,
            std::collections::HashSet::from(["0", "1"])
        );
        let selected = plan::Selection {
            scope: plan::Scope::Translate {
                again: false,
                limit: None,
            },
            unique: &unique,
            usable_flags: &cache_plan
                .flags
                .iter()
                .map(|(usable, _)| *usable)
                .collect::<Vec<_>>(),
            reviewed_flags: &cache_plan
                .flags
                .iter()
                .map(|(_, reviewed)| *reviewed)
                .collect::<Vec<_>>(),
            stale_sources: &cache_plan.stale_sources,
            priority: &Default::default(),
            resume: None,
        }
        .run(None, &cache);
        assert_eq!(selected.pending, [rows[0].0, DROPPED]);
    }

    fn recover(split: bool, stop: bool) {
        let ctl = crate::pipeline::Ctl::silent();
        let cancel = ctl.cancel_trigger();
        let mut script = Script::default();
        const FIRST: &str = "地下室の扉を開けてください。";
        const SECOND: &str = "鍵を探してください。";
        const HEAD: &str = "Please open the cellar door.";
        let inputs = |request: &crate::test_server::Request| {
            serde_json::from_str::<Vec<String>>(request.user().lines().last().unwrap()).unwrap()
        };
        if split {
            script.expect("POST", CHAT, move |request| {
                assert_eq!(inputs(request), [FIRST, SECOND]);
                Reply::raw(400, "context length exceeded")
            });
        }
        script.expect("POST", CHAT, move |request| {
            assert_eq!(
                inputs(request),
                if split {
                    vec![FIRST]
                } else {
                    vec![FIRST, SECOND]
                }
            );
            if stop {
                cancel();
            }
            if split {
                Reply::chat(&json!([HEAD]).to_string())
            } else {
                Reply::completion(&format!("[\"{HEAD}\", \"cut"), "length", None)
            }
        });
        if !stop {
            script.expect("POST", CHAT, move |request| {
                assert_eq!(inputs(request), [SECOND]);
                Reply::raw(400, "could not translate the tail")
            });
        }
        let server = script.start();
        let llm = Llm::from_backend(
            &crate::config::defaults(),
            crate::provider::Profile {
                base: server.url(),
                model: "fixture".into(),
                ..Default::default()
            },
            None,
            Box::new(crate::provider::EndpointBackend::default()),
        )
        .unwrap();
        let batch = SceneBatch::unlocated(vec![FIRST.into(), SECOND.into()], None, false);
        let prompt = BatchPrompt {
            exchanges: Vec::new(),
            speakers: vec![None; 2],
            shown: vec![None; 2],
            header: Vec::new(),
            row_headers: vec![Vec::new(); 2],
            glossary: Vec::new(),
        };
        let _progress = llm::RateLimitProgress::install(&ctl);
        let requested = (Request {
            pair: ("Japanese", "English"),
            escape_scopes: &EscapeScopes::default(),
        })
        .run(
            &batch,
            &llm,
            &prompt,
            || ctl.cancelled(),
            |reason| panic!("{reason}"),
        );
        let verified = (super::super::verify::Verify {
            pair: ("Japanese", "English"),
            kept_names: &[],
            runtime: &Default::default(),
        })
        .run(&batch, &llm, &prompt, requested, false, |_, reason, _| {
            panic!("{reason}")
        });
        use super::super::CheckedAnswer;
        assert!(matches!(&verified.answers[0].0, CheckedAnswer::Translated(text) if text == HEAD));
        assert!(if stop {
            matches!(verified.answers[1].0, CheckedAnswer::Stopped)
        } else {
            matches!(&verified.answers[1].0, CheckedAnswer::Failed(reason) if reason.contains("http 400"))
        });
        server.finish();
    }

    #[test]
    fn stop_preserves_the_verified_prefix_of_a_cutoff_reply() {
        recover(false, true);
    }

    #[test]
    fn stop_preserves_the_first_half_of_a_split() {
        recover(true, true);
    }

    #[test]
    fn a_failed_second_request_preserves_the_first_answers() {
        recover(false, false);
        recover(true, false);
    }

    #[test]
    fn sends_only_masked_sources_as_rows_and_preserves_reply_alignment() {
        let mut script = Script::default();
        script.expect("POST", CHAT, |request| {
            let rows: Value = serde_json::from_str(request.user().lines().last().unwrap()).unwrap();
            assert_eq!(
                rows,
                json!([
                    {"t": "最初 §1§", "c": "before"},
                    {"t": "次", "c": "after"},
                ])
            );
            Reply::chat(r#"["First §1§","Second"]"#)
        });
        let server = script.start();
        let llm = Llm::with_prompt_profile(
            &crate::config::defaults(),
            &server.url(),
            "fixture",
            crate::runtime::prompt_profile("gemma-4-12b").unwrap(),
            &mut |_| {},
        )
        .unwrap();
        let mut batch = SceneBatch::unlocated(vec![r"最初 \V[1]".into(), "次".into()], None, false);
        batch.contexts = vec!["before".into(), "after".into()];
        let prompt = BatchPrompt {
            exchanges: Vec::new(),
            speakers: vec![None; 2],
            shown: vec![None; 2],
            header: Vec::new(),
            row_headers: vec![Vec::new(); 2],
            glossary: Vec::new(),
        };
        let stage = Request {
            pair: ("Japanese", "English"),
            escape_scopes: &EscapeScopes::default(),
        };
        let requested = stage.run(&batch, &llm, &prompt, || false, |reason| panic!("{reason}"));
        assert_eq!(
            requested
                .results
                .iter()
                .map(|answer| answer.as_ref().unwrap().as_deref())
                .collect::<Vec<_>>(),
            [Some("First §1§"), Some("Second")],
        );
        server.finish();
    }
}
