use super::{Backend, BackendCaps, BackendRequest, BackendResponse, StructuredOutput};
use crate::config::Settings;
use crate::provider::Profile;
use crate::runtime::{ct2::Sidecar, PromptProfile};
use anyhow::{bail, ensure, Context, Result};
use regex::Regex;
use std::sync::{atomic::AtomicBool, Arc, LazyLock};
use std::time::Duration;

#[derive(Clone)]
pub(crate) struct Ct2Backend {
    sidecar: Arc<Sidecar>,
    profile: &'static PromptProfile,
    cancellation: Arc<AtomicBool>,
}

impl Ct2Backend {
    pub(crate) fn new(sidecar: Arc<Sidecar>, profile: &'static PromptProfile) -> Self {
        Self {
            sidecar,
            profile,
            cancellation: Arc::default(),
        }
    }
}

impl Backend for Ct2Backend {
    fn capabilities(&self, _: &Profile, _: &Settings) -> BackendCaps {
        BackendCaps {
            output: StructuredOutput::Plain,
            judgment: None,
            template_options: false,
            max_parallel_requests: 1,
            context_window: Some(self.profile.context_budget_tokens as usize),
            streaming: Some(false),
            sampling: Some(false),
            batch_of_lines: true,
            conversation: false,
            tokenizer: true,
        }
    }

    fn fork(&self) -> Box<dyn Backend> {
        Box::new(self.clone())
    }

    fn request_address(&self, _: &Profile) -> String {
        "ctranslate2:local".into()
    }

    fn translate(
        &self,
        _: &Profile,
        request: BackendRequest<'_>,
        timeout: u64,
    ) -> Result<BackendResponse> {
        let (source, target) = request
            .languages
            .context("CTranslate2 only supports translation requests")?;
        if let Some(reason) = self.profile.pair_refusal(source, target) {
            bail!(reason);
        }
        let content = request.body["messages"][0]["content"]
            .as_str()
            .context("CTranslate2 requires a translation array")?;
        let rows: Vec<String> =
            serde_json::from_str(content).context("read CTranslate2 input array")?;
        let result = translate_segments(&rows, |pieces| {
            self.sidecar
                .translate(pieces, &self.cancellation, Duration::from_secs(timeout))
        })?;
        let answer = serde_json::to_string(&result)?;
        Ok(BackendResponse {
            status: 200,
            raw: answer.clone(),
            retry_after: None,
            answer: Some(answer),
        })
    }

    fn ensure(&self, profile: &mut Profile) -> Result<()> {
        self.health(profile, Duration::from_secs(120))?;
        profile.base = self.request_address(profile);
        profile.dialect = "ctranslate2".into();
        profile.server_version = "4.9.1".into();
        Ok(())
    }

    fn health(&self, _: &Profile, _: Duration) -> Result<()> {
        self.sidecar.health()
    }

    fn stop(&self) -> Result<()> {
        self.sidecar.shutdown()
    }

    fn count_source_tokens(&self, _: &Profile, source: &str) -> Option<u64> {
        self.sidecar
            .count(&[source], &self.cancellation)
            .ok()
            .map(u64::from)
    }

    fn bind_cancellation(&mut self, cancelled: Arc<AtomicBool>) {
        self.cancellation = cancelled;
    }
}

static MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"§[0-9]+§").expect("marker regex"));

enum Part<'a> {
    Text {
        index: usize,
        before: &'a str,
        after: &'a str,
    },
    Keep(&'a str),
}

fn translate_segments(
    rows: &[String],
    translate: impl FnOnce(&[&str]) -> Result<Vec<String>>,
) -> Result<Vec<String>> {
    let joined: Vec<_> = rows
        .iter()
        .map(|row| row.replace("\r\n", " ").replace(['\r', '\n'], " "))
        .collect();
    let mut pieces = Vec::new();
    let mut plans = Vec::with_capacity(rows.len());
    for row in &joined {
        let mut plan = Vec::new();
        let mut start = 0;
        for marker in MARKER.find_iter(row) {
            push_piece(&row[start..marker.start()], &mut plan, &mut pieces);
            plan.push(Part::Keep(marker.as_str()));
            start = marker.end();
        }
        push_piece(&row[start..], &mut plan, &mut pieces);
        plans.push(plan);
    }

    let answers = translate(&pieces)?;
    ensure!(
        answers.len() == pieces.len(),
        "CTranslate2 segment count mismatch"
    );
    Ok(plans
        .into_iter()
        .map(|plan| {
            let mut row = String::new();
            for part in plan {
                match part {
                    Part::Keep(text) => row.push_str(text),
                    Part::Text {
                        index,
                        before,
                        after,
                    } => {
                        let answer = answers[index].trim();
                        if !answer.is_empty() {
                            row.push_str(before);
                            row.push_str(answer);
                            row.push_str(after);
                        }
                    }
                }
            }
            row
        })
        .collect())
}

fn push_piece<'a>(text: &'a str, plan: &mut Vec<Part<'a>>, pieces: &mut Vec<&'a str>) {
    let trimmed_start = text.trim_start();
    if trimmed_start.is_empty() {
        plan.push(Part::Keep(text));
        return;
    }
    let trimmed = trimmed_start.trim_end();
    plan.push(Part::Text {
        index: pieces.len(),
        before: &text[..text.len() - trimmed_start.len()],
        after: &trimmed_start[trimmed.len()..],
    });
    pieces.push(trimmed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::prompt_profile;
    use serde_json::json;

    const MODEL: &str = "quickmt-ja-en-v2";

    fn backend(sidecar: Sidecar) -> Ct2Backend {
        Ct2Backend::new(Arc::new(sidecar), prompt_profile(MODEL).unwrap())
    }

    #[test]
    fn capabilities_describe_batched_translation_only() {
        let backend = backend(Sidecar::new("unused".into(), ".".into()));
        let caps = backend.capabilities(&Profile::default(), &crate::config::defaults());
        assert!(caps.batch_of_lines && caps.tokenizer);
        assert_eq!(caps.max_parallel_requests, 1);
        assert_eq!(caps.output, StructuredOutput::Plain);
        assert_eq!(caps.sampling, Some(false));
        assert_eq!(caps.streaming, Some(false));
        assert!(!caps.conversation && !caps.template_options && caps.judgment.is_none());
        assert!(caps
            .validate(&backend.profile.layout, Some(backend.profile), true)
            .is_ok());
        let body = json!({"messages": [{"role": "user", "content": "[\"次\"]"}]});
        assert!(backend
            .translate(
                &Profile::default(),
                BackendRequest {
                    body: &body,
                    languages: Some(("Japanese", "French"))
                },
                1,
            )
            .err()
            .unwrap()
            .to_string()
            .contains("Japanese"));
    }

    #[test]
    fn marked_batch_joins_breaks_and_round_trips_rpg_maker_codes() {
        let source = r"\C[3]青い
印\C[0]を見て\!";
        let (masked, tokens) = crate::codes::mask_codes(source);
        let rows = [masked, "§10§ §11§".into(), "次".into()];
        let result = translate_segments(&rows, |pieces| {
            assert_eq!(pieces, ["青い 印", "を見て", "次"]);
            Ok(["Blue mark", "Look", "Next"].map(String::from).to_vec())
        })
        .unwrap();
        assert_eq!(result, ["§1§Blue mark§2§Look§3§", "§10§ §11§", "Next"]);
        let restored = crate::codes::unmask(&result[0], &tokens).unwrap();
        assert!(crate::codes::codes_ok(source, &restored));
        assert_eq!(crate::codes::code_tokens(&restored), tokens);
    }

    #[test]
    fn segmentation_preserves_marker_spacing_and_joins_crlf_once() {
        let rows = ["§1§甲\r\n乙  §2§  §3§ 消える §4§丙".to_owned()];
        let result = translate_segments(&rows, |pieces| {
            assert_eq!(pieces, ["甲 乙", "消える", "丙"]);
            Ok(["Alpha", "", "Beta"].map(String::from).to_vec())
        })
        .unwrap();
        assert_eq!(result, ["§1§Alpha  §2§  §3§§4§Beta"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cancellation_during_a_batch_reaches_the_worker_and_reaps_the_child() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::Ordering::Relaxed;
        use std::time::Instant;

        let home = crate::runtime::tests::TestHome::new();
        let launcher = home.path().join("sidecar");
        let started = home.path().join("started");
        std::fs::write(&launcher, "#!/bin/bash\nprintf RCT1\nIFS= read -r -N 1 op\nprintf '%s' \"$$\" > started\nIFS= read -r -N 1000000 tail\n").unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut backend = backend(Sidecar::new(launcher, home.path().to_owned()));
        let cancelled = Arc::new(AtomicBool::new(false));
        backend.bind_cancellation(cancelled.clone());
        let sidecar = backend.sidecar.clone();
        let fork = backend.fork();
        let worker = std::thread::spawn(move || {
            let body = json!({"messages": [{"role": "user", "content": "[\"最初\",\"次\"]"}]});
            fork.translate(
                &Profile::default(),
                BackendRequest {
                    body: &body,
                    languages: Some(("Japanese", "English")),
                },
                10,
            )
        });
        let deadline = Instant::now() + Duration::from_secs(15);
        while !started.exists() {
            assert!(Instant::now() < deadline, "sidecar never started the batch");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(backend.health(&Profile::default(), Duration::ZERO).is_ok());
        let own_stop = Arc::new(AtomicBool::new(false));
        let error = sidecar
            .translate(&["別"], &own_stop, Duration::from_millis(35))
            .unwrap_err();
        assert!(error.to_string().contains("Timed out"), "{error}");
        let waiter = {
            let own_stop = own_stop.clone();
            std::thread::spawn(move || {
                sidecar.translate(&["別"], &own_stop, Duration::from_secs(5))
            })
        };
        std::thread::sleep(Duration::from_millis(25));
        own_stop.store(true, Relaxed);
        assert!(waiter
            .join()
            .unwrap()
            .unwrap_err()
            .is::<crate::runtime::ct2::Cancelled>());
        assert!(!worker.is_finished());
        cancelled.store(true, Relaxed);
        let error = worker.join().unwrap().err().expect("batch was cancelled");
        assert!(error.is::<crate::runtime::ct2::Cancelled>());
        assert!(backend.health(&Profile::default(), Duration::ZERO).is_err());
    }
}
