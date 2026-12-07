//! Submit planned lines and keep their replies aligned with their inputs.

use super::plan::{BatchPrompt, SceneBatch};
use crate::codes::PreparedLine;
use crate::extract::EscapeScopes;
use crate::llm::{self, Llm, ScenePrompt, ServiceRefusal};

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
