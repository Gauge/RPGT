//! Game adapter scans and input from the play-session feeds.

use super::{scan_memo, Ctl};
use crate::config::Settings;
use crate::detect::Game;
use crate::engine::mvmz::textfit;
use crate::engine::{scan_cfg, AssetIndex, EngineKind, ScanCfg, TextFitMode};
use crate::extract::{self, Extraction};
use crate::observe;
use crate::telemetry::{log_error, log_pipeline_event};
use serde_json::json;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

pub(crate) struct Scan<'a> {
    pub game: &'a Game,
    pub ctl: &'a Ctl,
}

pub(super) struct Scanned<'a> {
    pub ex: Extraction<'a>,
    pub memo: Option<Arc<scan_memo::Scan>>,
}

pub(super) struct Sources {
    pub queued: BTreeSet<String>,
    pub draws: BTreeSet<String>,
    pub replayed_draws: bool,
    pub runtime: BTreeSet<String>,
    pub lookahead: Vec<String>,
    pub lookahead_set: BTreeSet<String>,
    /// All lookahead candidates excluding only the pre-diagnostic extracted
    /// strings, matching what `textfit::install_display` computes during inject.
    pub lookahead_for_inject: Option<BTreeSet<String>>,
    pub lookahead_files: HashMap<String, String>,
    pub lookahead_params: BTreeSet<String>,
}

impl Scan<'_> {
    pub(crate) fn read<'a>(
        &self,
        scancfg: &dyn ScanCfg,
        assets: &'a dyn AssetIndex,
    ) -> anyhow::Result<Extraction<'a>> {
        extract::extract_with_progress(
            self.game,
            scancfg,
            assets,
            Some(&mut |st| {
                self.ctl.set_progress(st.done, st.total);
            }),
        )
    }

    pub(super) fn run<'a>(
        &self,
        cfg: &Settings,
        scancfg: &dyn ScanCfg,
        assets: &'a dyn AssetIndex,
        memo: Option<&scan_memo::ScanMemo>,
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<Scanned<'a>> {
        // Auto fix reuses the play session's scan: the original game does not
        // change while it is played.
        let mut memo_scan = None;
        let ex = match memo {
            Some(memo) => {
                // The batch checked the session's scan against the files just now.
                let (scan, reused) = match memo.current() {
                    Some(scan) => (scan, true),
                    None => session_scan(self.game, cfg, self.ctl, memo)?,
                };
                if reused {
                    log("Scan reused from this play session");
                }
                let ex = scan.ex.detached();
                memo_scan = Some(scan);
                ex
            }
            None => extract_logged(self.game, scancfg, assets, self.ctl)?,
        };
        Ok(Scanned {
            ex,
            memo: memo_scan,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn sources(
        &self,
        cfg: &Settings,
        ex: &mut Extraction<'_>,
        assets: &dyn AssetIndex,
        memo_scan: Option<&scan_memo::Scan>,
        (src, tgt): (&str, &str),
        only: Option<&HashSet<String>>,
        log: &mut dyn FnMut(&str),
    ) -> anyhow::Result<Sources> {
        let g = self.game;
        if g.engine == EngineKind::Unity && only.is_some() {
            // Unity live batches only translate the lines the plugin asked for;
            // there is no RPG Maker boot guard, screen monitor, or JS lookahead.
            return Ok(Sources {
                queued: BTreeSet::new(),
                draws: BTreeSet::new(),
                replayed_draws: false,
                runtime: BTreeSet::new(),
                lookahead: Vec::new(),
                lookahead_set: BTreeSet::new(),
                lookahead_for_inject: None,
                lookahead_files: HashMap::new(),
                lookahead_params: BTreeSet::new(),
            });
        }
        let extracted_before_diag: HashSet<String> = ex.seen.iter().cloned().collect();
        crate::engine::mvmz::boot_guard::add_diagnostic_candidates(g, tgt, ex);
        let backstop_enabled = textfit::backstop_enabled(cfg);
        let queued = observe::queued(&g.path, src, tgt)?;
        let mut draws = BTreeSet::new();
        let mut replayed_draws = false;
        if only.is_none() && backstop_enabled && !src.is_empty() {
            let sightings = match memo_scan {
                Some(scan) => scan.drawn_sightings(g, src, tgt),
                None => observe::drawn_sightings(g, src, tgt),
            };
            match sightings {
                Ok(sightings) => {
                    draws = sightings;
                    replayed_draws = true;
                }
                Err(error) => log(&format!(
                    "Screen monitor history could not be read: {error:#}"
                )),
            }
        }
        let extracted: HashSet<_> = ex.unique.iter().map(String::as_str).collect();
        let runtime: BTreeSet<_> = draws
            .iter()
            .filter(|text| {
                !extracted.contains(text.as_str())
                    && observe::runtime_display(text)
                    && observe::runtime_source_language(text, src, tgt)
            })
            .cloned()
            .collect();
        if !runtime.is_empty() {
            log(&format!(
                "Screen monitor: {} runtime-only source strings",
                runtime.len()
            ));
        }
        // The lookahead pass: source-language text in the game's own
        // code, asked after the data and answered as backstop rows. The code
        // is never edited.
        let mut lookahead_files: HashMap<String, String> = HashMap::new();
        let mut lookahead_params = BTreeSet::new();
        let engine_has_runtime_text_fit = g.engine.caps().text_fit == TextFitMode::Runtime;
        let mut lookahead_for_inject = None;
        let lookahead: Vec<String> =
            if backstop_enabled && !src.is_empty() && engine_has_runtime_text_fit {
                let all_found: Vec<_> = match memo_scan {
                    Some(scan) => session_lookahead(g, cfg, scan, (src, tgt)).to_vec(),
                    None => crate::engine::mvmz::lookahead::candidates(
                        g,
                        (src, tgt),
                        &|text| extracted_before_diag.contains(text),
                        assets,
                    ),
                };
                lookahead_for_inject = Some(all_found.iter().map(|c| c.text.clone()).collect());
                let found: Vec<_> = all_found
                    .into_iter()
                    .filter(|candidate| {
                        !extracted.contains(candidate.text.as_str())
                            && !runtime.contains(&candidate.text)
                    })
                    .collect();
                let patterns = found.iter().filter(|c| c.pattern).count();
                if !found.is_empty() {
                    log(&format!(
                        "Plugin text: {} lookahead candidates ({patterns} patterns)",
                        found.len()
                    ));
                }
                found
                    .into_iter()
                    .map(|c| {
                        if c.source == crate::engine::mvmz::lookahead::Source::Parameter {
                            lookahead_params.insert(c.text.clone());
                        }
                        if let Some(file) = c.file {
                            lookahead_files.insert(c.text.clone(), file);
                        }
                        c.text
                    })
                    .collect()
            } else {
                Vec::new()
            };
        let lookahead_set: BTreeSet<String> = lookahead.iter().cloned().collect();
        // Auto fix asks for runtime-only lines the monitor saw in this
        // play session, which may not be in the saved history yet.
        let mut runtime = runtime;
        if let Some(only) = only.filter(|_| backstop_enabled) {
            runtime.extend(
                only.iter()
                    .filter(|text| {
                        !extracted.contains(text.as_str())
                            && !lookahead_set.contains(text.as_str())
                            && observe::runtime_display(text)
                            && observe::runtime_source_language(text, src, tgt)
                    })
                    .cloned(),
            );
        }
        Ok(Sources {
            queued,
            draws,
            replayed_draws,
            runtime,
            lookahead,
            lookahead_set,
            lookahead_for_inject,
            lookahead_files,
            lookahead_params,
        })
    }
}

fn extract_logged<'a>(
    g: &Game,
    scancfg: &dyn ScanCfg,
    assets: &'a dyn crate::engine::AssetIndex,
    ctl: &Ctl,
) -> anyhow::Result<Extraction<'a>> {
    let t0 = Instant::now();
    let gpath = g.path.display().to_string();
    match (Scan { game: g, ctl }).read(scancfg, assets) {
        Ok(ex) => {
            log_pipeline_event(
                "game_extract",
                Some(&gpath),
                Some(&g.title),
                Some(EngineKind::as_str(g.engine)),
                Some(json!({"total_count": ex.total(), "unique_count": ex.unique.len()})),
                Some(t0.elapsed().as_secs_f64()),
                true,
                None,
            );
            Ok(ex)
        }
        Err(e) => {
            log_pipeline_event(
                "game_extract",
                Some(&gpath),
                Some(&g.title),
                Some(EngineKind::as_str(g.engine)),
                None,
                Some(t0.elapsed().as_secs_f64()),
                false,
                Some(&e.to_string()),
            );
            log_error(
                "ExtractionError",
                &e.to_string(),
                Some(&gpath),
                Some(&g.title),
                "extract",
                None,
            );
            Err(e)
        }
    }
}

/// The play session's scan, read once and reused by each Auto fix batch.
pub(crate) fn session_scan(
    g: &Game,
    cfg: &Settings,
    ctl: &Ctl,
    memo: &scan_memo::ScanMemo,
) -> anyhow::Result<(std::sync::Arc<scan_memo::Scan>, bool)> {
    memo.get_or_scan(g, cfg, || {
        // The scan settings load the game's plugins; only a new scan needs them.
        let scancfg = scan_cfg(cfg, g)?;
        let assets = g.assets();
        extract_logged(g, scancfg.as_ref(), assets.as_ref(), ctl).map(|ex| ex.detached())
    })
}

/// The lookahead candidates of a session's scan that are not extracted
/// lines, computed once. Empty where the backstop does not run.
pub(crate) fn session_lookahead<'a>(
    g: &Game,
    cfg: &Settings,
    scan: &'a scan_memo::Scan,
    (src, tgt): (&str, &str),
) -> &'a [crate::engine::mvmz::lookahead::Candidate] {
    if !crate::engine::mvmz::textfit::backstop_enabled(cfg)
        || src.is_empty()
        || g.engine.caps().text_fit != TextFitMode::Runtime
    {
        return &[];
    }
    scan.lookahead(|| {
        let mut ex = scan.ex.detached();
        crate::engine::mvmz::boot_guard::add_diagnostic_candidates(g, tgt, &mut ex);
        let extracted: HashSet<_> = ex.unique.iter().map(String::as_str).collect();
        let assets = g.assets();
        crate::engine::mvmz::lookahead::candidates(
            g,
            (src, tgt),
            &|text| extracted.contains(text),
            assets.as_ref(),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::tests::TestHome;

    #[test]
    fn adapter_scan_keeps_positions_and_deduplicates_source_text() {
        let home = TestHome::new();
        let root = home.path();
        std::fs::create_dir(root.join("js")).unwrap();
        std::fs::create_dir(root.join("data")).unwrap();
        std::fs::write(root.join("js/rmmz_core.js"), "// engine stub").unwrap();
        let command = json!({"code": 401, "parameters": ["鍵を探してください。"]});
        let map = json!({"events": [null, {"pages": [{"list": [command.clone(), command]}]}]});
        std::fs::write(root.join("data/Map001.json"), map.to_string()).unwrap();
        let game = Game::detect(root.to_str().unwrap()).unwrap();
        let cfg = Settings::default();
        let options = scan_cfg(&cfg, &game).unwrap();
        let ctl = Ctl::default();
        let assets = game.assets();
        let ex = Scan {
            game: &game,
            ctl: &ctl,
        }
        .read(options.as_ref(), assets.as_ref())
        .unwrap();
        assert_eq!(ex.unique, ["鍵を探してください。"]);
        assert_eq!(ex.locations.len(), 2);
        let progress = ctl.snapshot();
        assert!(progress.total > 0);
        assert_eq!(progress.done, progress.total);
    }

    #[test]
    fn session_sources_reuses_monitor_history_and_resets_for_new_session_or_pair() {
        let home = TestHome::new();
        // Use a unique folder basename so `game.title` (and `feed_dir(&game)`)
        // cannot collide with parallel tests sharing `app_dir()`.
        let root = home.path().join(home.path().file_name().unwrap());
        std::fs::create_dir_all(root.join("js")).unwrap();
        std::fs::create_dir_all(root.join("data")).unwrap();
        std::fs::write(root.join("js/rmmz_core.js"), "// synthetic MZ core").unwrap();
        std::fs::write(root.join("data/Map001.json"), r#"{"events":[]}"#).unwrap();
        let game = Game::detect(root.to_str().unwrap()).unwrap();

        let src = "Japanese";
        let tgt = "English";
        let cov_dir = crate::game_store::coverage_dir(&game.path, src, tgt).unwrap();
        std::fs::create_dir_all(&cov_dir).unwrap();
        let line = json!({
            "v": 3,
            "scene": "Scene_Map",
            "mapId": 1,
            "rendered_windows": true,
            "windows": [],
            "lines": [{"w": "Window_Base", "bitmap": 1, "x": 10, "y": 20, "t": "冒険を始める"}],
            "drawn": [{"w": "Window_Base", "b": 1, "x": 10, "y": 20, "t": "冒険を始める"}],
            "visible": []
        });
        let raw = format!("{line}\n");
        std::fs::write(cov_dir.join("session-0001.jsonl"), &raw).unwrap();
        std::fs::write(
            cov_dir.join("session-0001.json"),
            json!({
                "v": 1,
                "measurement": {"distinct": 0, "judged": 0, "untranslated": 0},
                "diagnostic": [],
                "bytes": raw.len() as u64,
            })
            .to_string(),
        )
        .unwrap();

        let cfg = Settings::default();
        let ctl = Ctl::default();
        let memo = scan_memo::ScanMemo::default();
        let (scan, _) = session_scan(&game, &cfg, &ctl, &memo).unwrap();
        let scanner = Scan {
            game: &game,
            ctl: &ctl,
        };
        let assets = game.assets();

        // First Auto fix batch decodes the history once.
        let before1 = observe::sighting_rows_decoded();
        let mut ex1 = scan.ex.detached();
        let s1 = scanner
            .sources(
                &cfg,
                &mut ex1,
                assets.as_ref(),
                Some(&scan),
                (src, tgt),
                None,
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(observe::sighting_rows_decoded() - before1, 1);
        assert!(s1.draws.contains("冒険を始める"));

        // Second Auto fix batch in the same session decodes 0 snapshots.
        let before2 = observe::sighting_rows_decoded();
        let mut ex2 = scan.ex.detached();
        let s2 = scanner
            .sources(
                &cfg,
                &mut ex2,
                assets.as_ref(),
                Some(&scan),
                (src, tgt),
                None,
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(observe::sighting_rows_decoded() - before2, 0);
        assert_eq!(s1.draws, s2.draws);

        // A full Translate run without a play session keeps its single read.
        let before_full = observe::sighting_rows_decoded();
        let mut ex_full = scan.ex.detached();
        let s_full = scanner
            .sources(
                &cfg,
                &mut ex_full,
                assets.as_ref(),
                None,
                (src, tgt),
                None,
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(observe::sighting_rows_decoded() - before_full, 1);
        assert_eq!(s1.draws, s_full.draws);

        // A new play session starts fresh.
        let fresh_memo = scan_memo::ScanMemo::default();
        let (fresh_scan, _) = session_scan(&game, &cfg, &ctl, &fresh_memo).unwrap();
        let before_fresh = observe::sighting_rows_decoded();
        let mut ex_fresh = fresh_scan.ex.detached();
        let s_fresh = scanner
            .sources(
                &cfg,
                &mut ex_fresh,
                assets.as_ref(),
                Some(&fresh_scan),
                (src, tgt),
                None,
                &mut |_| {},
            )
            .unwrap();
        assert_eq!(observe::sighting_rows_decoded() - before_fresh, 1);
        assert_eq!(s1.draws, s_fresh.draws);
    }
}
