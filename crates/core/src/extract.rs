//! Orchestrates extraction across the files exposed by an engine.

use crate::detect::Game;
use crate::engine::{AssetIndex, ScanCfg};
use anyhow::Result;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Default)]
pub struct EscapeScopes {
    pub rules: crate::codes::EscapeBoundaries,
    pub show_text: BTreeMap<String, isize>,
}

impl EscapeScopes {
    pub fn for_source(&self, source: &str) -> &crate::codes::EscapeBoundaries {
        static STRICT: std::sync::LazyLock<crate::codes::EscapeBoundaries> =
            std::sync::LazyLock::new(crate::codes::EscapeBoundaries::default);
        if self.show_text.contains_key(source) {
            &self.rules
        } else {
            &STRICT
        }
    }
}

/// One segment of a path to a value in engine data.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Seg {
    Idx(usize),
    Key(String),
    /// Enter a JSON value serialized inside an RPG Maker string.
    Json,
    /// One element of a command356 string split on ASCII space.
    Word(usize),
    /// One named tag in an event comment, indexed among all tags on the line.
    CommentTag(usize, String),
}

/// How to handle string literals in Script commands.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScriptMode {
    /// Ignore them entirely: every literal refuses the data strings that
    /// happen to equal it, and none is offered for translation.
    Off,
    /// Translate only the literals a **display sink** was proven to take —
    /// the engine ones, plus whatever the game's own policy file names.
    #[default]
    Allowlist,
    /// Decide nothing: report every literal with its sink and tier, which is
    /// the document a person writes a game's policy file from.
    Review,
}

impl ScriptMode {
    /// The `translate_script_literals` config value: `off`, `allowlist`
    /// (the default) or `review`. Anything else is the default, because a typo
    /// must not silently switch a game's code over to being rewritten.
    pub fn parse(v: &str) -> ScriptMode {
        match v.trim().to_ascii_lowercase().as_str() {
            "off" | "no" | "false" | "never" => ScriptMode::Off,
            "review" | "report" | "on:review" => ScriptMode::Review,
            _ => ScriptMode::Allowlist,
        }
    }
}

/// One literal inside a Script command that a display sink takes: a rewrite
/// candidate. `path` is the JSON path of the **command string that contains it**
/// and `start`/`end` the byte range of its content inside that string, so the
/// write-back can splice a translation without touching a byte of the code
/// around it. `source` records the command string as extraction saw it: when the
/// file no longer reads the same, the rewrite is skipped rather than guessed.
#[derive(Clone, Debug)]
pub struct ScriptLit {
    pub relfile: String,
    pub path: Vec<Seg>,
    /// Inclusive event indices of the Script command, including continuations.
    pub command: Option<(usize, usize)>,
    pub command_source: Option<std::sync::Arc<str>>,
    pub start: usize,
    pub end: usize,
    pub quote: char,
    pub source: std::sync::Arc<str>,
    /// The literal's value — what the engine would show, and the cache key.
    pub value: String,
    /// The sink that justified translating it (for the log and telemetry).
    pub sink: String,
}

impl ScriptLit {
    pub fn location(&self) -> String {
        format_location(&self.path, self.command)
    }
}

pub fn format_location(path: &[Seg], command: Option<(usize, usize)>) -> String {
    let mut out = String::new();
    for (i, segment) in path.iter().enumerate() {
        if let Some((first, last)) = command {
            if i + 3 == path.len() {
                if first == last {
                    out.push_str(&format!("/{first}"));
                } else {
                    out.push_str(&format!("/{first}..={last}"));
                }
                break;
            }
        }
        match segment {
            Seg::Idx(n) => out.push_str(&format!("/{n}")),
            Seg::Key(key) => {
                out.push('/');
                out.push_str(&key.replace('~', "~0").replace('/', "~1"));
            }
            Seg::Json => out.push_str("/(JSON)"),
            Seg::Word(n) => out.push_str(&format!("/word[{n}]")),
            Seg::CommentTag(n, _) => out.push_str(&format!("/comment-tag[{n}]")),
        }
    }
    out
}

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
pub(crate) struct SectionRank {
    pub section: Section,
    pub weight: u8,
}

impl SectionRank {
    pub(crate) const fn base(section: Section) -> Self {
        Self { section, weight: 1 }
    }
}

pub struct Extraction<'a> {
    pub locations: Vec<(String, Vec<Seg>, String)>,
    pub unique: Vec<String>,
    pub(crate) seen: HashSet<String>,
    pub(crate) sections: HashMap<String, SectionRank>,
    pub stats: BTreeMap<String, usize>,
    pub skipped_assets: usize,
    pub skipped_code: usize,
    /// Plugin parameters refused because the plugin compares or evaluates them.
    pub skipped_params: usize,
    pub plugin_params_typed_accepted: usize,
    pub plugin_params_typed_refused: usize,
    pub plugin_command_args: usize,
    pub actor_changes: usize,
    pub actor_names: std::collections::BTreeSet<String>,
    /// Standalone name terms from engine-proven name-box fields.
    pub(crate) name_box_names: std::collections::BTreeSet<String>,
    /// Show Text continuations that may need a name spliced into cached prose.
    /// This also includes continuations containing only a name box.
    pub(crate) name_box_locations: Vec<(String, Vec<Seg>, String)>,
    pub escape_scopes: EscapeScopes,
    /// Strings refused because the game's own Script commands also contain
    /// them verbatim — see `refuse_script_clashes`.
    pub skipped_scripts: usize,
    /// Strings typed inside Script commands (codes 355/655), collected while
    /// the data is walked and applied as a refusal set once it is complete.
    /// Every literal counts one, except the ones a display sink was proven to
    /// take: those are translated too, so refusing the data string that equals
    /// them would only leave one copy of a sentence in two languages.
    pub(crate) script_literals: HashSet<String>,
    /// Data strings outside event commands (database names, terms) that a
    /// script compares and so are kept in the source language on disk. They
    /// are still translated, and the runtime backstop draws the answer as an
    /// exact row.
    pub backstop_names: std::collections::BTreeSet<String>,
    /// Font-family names the game itself uses (CSS, `fonts/`, font
    /// parameters), lower-cased: a plugin value made only of these is a CSS
    /// font list, not text.
    pub(crate) font_names: HashSet<String>,
    /// Literals inside Script commands that a display sink takes: rewrite
    /// candidates, written back by `workdir` one literal at a time.
    pub script_lits: Vec<ScriptLit>,
    /// Files with display text and script literals interleaved in scene order.
    pub(crate) ordered_dialogue_files: std::collections::BTreeSet<String>,
    /// Literals seen inside Script commands, whatever their tier.
    pub script_seen: usize,
    /// …of which a display sink justified translating.
    pub script_display: usize,
    /// …of which this tool refuses to write over.
    pub script_refused: usize,
    /// Script commands whose JavaScript this tool could not lex at all; none of
    /// their literals were offered.
    pub script_broken: usize,
    /// Literals per sink (`sinks.rs`) and per data file, for `rpgt literals`.
    pub script_sinks: BTreeMap<String, usize>,
    /// Up to three example literals per sink, so the report shows a human what
    /// a sink actually receives instead of only its name.
    pub script_examples: BTreeMap<String, Vec<String>>,
    pub script_files: BTreeMap<String, (usize, usize)>,
    pub(crate) assets: &'a dyn AssetIndex,
}

impl<'a> Extraction<'a> {
    pub fn new(assets: &'a dyn AssetIndex) -> Self {
        Extraction {
            locations: Vec::new(),
            unique: Vec::new(),
            seen: HashSet::new(),
            sections: HashMap::new(),
            stats: BTreeMap::new(),
            skipped_assets: 0,
            skipped_code: 0,
            skipped_params: 0,
            plugin_params_typed_accepted: 0,
            plugin_params_typed_refused: 0,
            plugin_command_args: 0,
            actor_changes: 0,
            actor_names: Default::default(),
            name_box_names: Default::default(),
            name_box_locations: Vec::new(),
            escape_scopes: EscapeScopes::default(),
            skipped_scripts: 0,
            script_literals: HashSet::new(),
            backstop_names: Default::default(),
            font_names: HashSet::new(),
            script_lits: Vec::new(),
            ordered_dialogue_files: Default::default(),
            script_seen: 0,
            script_display: 0,
            script_refused: 0,
            script_broken: 0,
            script_sinks: BTreeMap::new(),
            script_examples: BTreeMap::new(),
            script_files: BTreeMap::new(),
            assets,
        }
    }

    pub fn total(&self) -> usize {
        self.locations.len()
    }

    /// Merge a per-file shard into `self` in deterministic file order.
    fn merge_shard(&mut self, shard: Extraction<'a>) {
        self.locations.extend(shard.locations);
        for s in shard.unique {
            if self.seen.insert(s.clone()) {
                self.unique.push(s);
            }
        }
        for (k, rank) in shard.sections {
            self.sections
                .entry(k)
                .and_modify(|e| {
                    if (rank.section, rank.weight) < (e.section, e.weight) {
                        *e = rank;
                    }
                })
                .or_insert(rank);
        }
        for (k, v) in shard.stats {
            *self.stats.entry(k).or_insert(0) += v;
        }
        self.skipped_assets += shard.skipped_assets;
        self.skipped_code += shard.skipped_code;
        self.skipped_params += shard.skipped_params;
        self.plugin_params_typed_accepted += shard.plugin_params_typed_accepted;
        self.plugin_params_typed_refused += shard.plugin_params_typed_refused;
        self.plugin_command_args += shard.plugin_command_args;
        self.actor_changes += shard.actor_changes;
        self.actor_names.extend(shard.actor_names);
        self.name_box_names.extend(shard.name_box_names);
        self.name_box_locations.extend(shard.name_box_locations);
        for (k, v) in shard.escape_scopes.show_text {
            *self.escape_scopes.show_text.entry(k).or_insert(0) += v;
        }
        self.skipped_scripts += shard.skipped_scripts;
        self.script_literals.extend(shard.script_literals);
        self.backstop_names.extend(shard.backstop_names);
        self.font_names.extend(shard.font_names);
        self.script_lits.extend(shard.script_lits);
        self.ordered_dialogue_files
            .extend(shard.ordered_dialogue_files);
        self.script_seen += shard.script_seen;
        self.script_display += shard.script_display;
        self.script_refused += shard.script_refused;
        self.script_broken += shard.script_broken;
        for (k, v) in shard.script_sinks {
            *self.script_sinks.entry(k).or_insert(0) += v;
        }
        for (k, exs) in shard.script_examples {
            let entry = self.script_examples.entry(k).or_default();
            for one in exs {
                if entry.len() < 3 && !entry.contains(&one) {
                    entry.push(one);
                }
            }
        }
        for (k, (seen, display)) in shard.script_files {
            let entry = self.script_files.entry(k).or_insert((0, 0));
            entry.0 += seen;
            entry.1 += display;
        }
    }

    /// A copy that outlives the asset index it was scanned with. The index
    /// is only read while the data is walked, so a finished extraction can be
    /// kept for a play session and handed to each Auto fix batch.
    pub(crate) fn detached(&self) -> Extraction<'static> {
        struct NoAssets;
        impl AssetIndex for NoAssets {
            fn is_asset(&self, _value: &str) -> bool {
                false
            }
        }
        static NO_ASSETS: NoAssets = NoAssets;
        Extraction {
            locations: self.locations.clone(),
            unique: self.unique.clone(),
            seen: self.seen.clone(),
            sections: self.sections.clone(),
            stats: self.stats.clone(),
            skipped_assets: self.skipped_assets,
            skipped_code: self.skipped_code,
            skipped_params: self.skipped_params,
            plugin_params_typed_accepted: self.plugin_params_typed_accepted,
            plugin_params_typed_refused: self.plugin_params_typed_refused,
            plugin_command_args: self.plugin_command_args,
            actor_changes: self.actor_changes,
            actor_names: self.actor_names.clone(),
            name_box_names: self.name_box_names.clone(),
            name_box_locations: self.name_box_locations.clone(),
            escape_scopes: self.escape_scopes.clone(),
            skipped_scripts: self.skipped_scripts,
            script_literals: self.script_literals.clone(),
            backstop_names: self.backstop_names.clone(),
            font_names: self.font_names.clone(),
            script_lits: self.script_lits.clone(),
            ordered_dialogue_files: self.ordered_dialogue_files.clone(),
            script_seen: self.script_seen,
            script_display: self.script_display,
            script_refused: self.script_refused,
            script_broken: self.script_broken,
            script_sinks: self.script_sinks.clone(),
            script_examples: self.script_examples.clone(),
            script_files: self.script_files.clone(),
            assets: &NO_ASSETS,
        }
    }
}

/// One step of a scan: the data file just finished, and how much text so far.
///
/// `strings` rides along with the file name because a file is a poor proxy for
/// the work: `MapInfos.json` names every map a game has and `System.json` holds
/// its message and switch tables, while a small map can carry a single line — so
/// a bar that counted only files reads "almost done" long before the text is.
pub struct ExtractStep {
    pub done: usize,
    pub total: usize,
    pub file: String,
    pub strings: usize,
}

/// Extract every translatable string from the original game folder.
pub fn extract<'a>(
    g: &Game,
    cfg: &dyn ScanCfg,
    assets: &'a dyn AssetIndex,
) -> Result<Extraction<'a>> {
    extract_with_progress(g, cfg, assets, None)
}

/// [`extract`], reporting one [`ExtractStep`] per data file as it finishes.
///
/// `progress` is an observer and nothing else: `total` is fixed from
/// [`Game::data_files`] *before* the walk so a caller can draw a real bar
/// instead of a spinner, the hook fires at most once per file, and it decides
/// neither which files are visited nor what is taken from them — a scan run with
/// a hook and a scan run without one produce the same `Extraction`, byte for
/// byte. The GUI's scan/inject jobs are where the hook goes; everything else
/// keeps calling [`extract`] with `None`.
pub fn extract_with_progress<'a>(
    g: &Game,
    cfg: &dyn ScanCfg,
    assets: &'a dyn AssetIndex,
    mut progress: Option<&mut dyn FnMut(&ExtractStep)>,
) -> Result<Extraction<'a>> {
    extract_with_step(
        g,
        cfg,
        assets,
        progress.as_mut().map(|progress| {
            move |step: &ExtractStep| {
                progress(step);
                Ok(())
            }
        }),
    )
}

/// A fallible progress hook lets a caller stop after a completed data file.
pub(crate) fn extract_with_step<'a>(
    g: &Game,
    cfg: &dyn ScanCfg,
    assets: &'a dyn AssetIndex,
    mut progress: Option<impl FnMut(&ExtractStep) -> Result<()>>,
) -> Result<Extraction<'a>> {
    let engine = crate::engine::data_for(g);
    if !cfg.already_checked() {
        engine.check_scan(g)?;
    }
    let mut ex = Extraction::new(assets);
    let files = engine.data_files(g);
    let total = files.len();
    if total <= 1 {
        for (i, fname) in files.iter().enumerate() {
            // A file this reader cannot open (encrypted, corrupted) is still a step:
            // skipping it would leave the bar short of its own total for a reason
            // the user can neither see nor act on.
            cfg.scan_file(g, fname, &mut ex);
            if let Some(p) = progress.as_mut() {
                p(&ExtractStep {
                    done: i + 1,
                    total,
                    file: fname.clone(),
                    strings: ex.unique.len(),
                })?;
            }
        }
    } else if progress.is_none() {
        let shards: Vec<Extraction<'a>> = files
            .par_iter()
            .map(|fname| {
                let mut shard = Extraction::new(assets);
                cfg.scan_file(g, fname, &mut shard);
                shard
            })
            .collect();
        for shard in shards {
            ex.merge_shard(shard);
        }
    } else {
        // Scan in parallel chunks and merge in walk order so the progress hook
        // receives every file in order and cancellation stops promptly.
        let chunk_size = (rayon::current_num_threads().max(1) * 4).max(32);
        for (chunk_idx, chunk) in files.chunks(chunk_size).enumerate() {
            let base = chunk_idx * chunk_size;
            let shards: Vec<Extraction<'a>> = chunk
                .par_iter()
                .map(|fname| {
                    let mut shard = Extraction::new(assets);
                    cfg.scan_file(g, fname, &mut shard);
                    shard
                })
                .collect();
            for (offset, shard) in shards.into_iter().enumerate() {
                let i = base + offset;
                ex.merge_shard(shard);
                if let Some(p) = progress.as_mut() {
                    p(&ExtractStep {
                        done: i + 1,
                        total,
                        file: files[i].clone(),
                        strings: ex.unique.len(),
                    })?;
                }
            }
        }
    }
    cfg.finish_scan(g, &mut ex);
    Ok(ex)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn canonical_extraction(ex: &Extraction<'_>) -> String {
        let mut sections: Vec<_> = ex
            .sections
            .iter()
            .map(|(k, r)| (k.clone(), r.section, r.weight))
            .collect();
        sections.sort();
        let mut seen: Vec<_> = ex.seen.iter().cloned().collect();
        seen.sort();
        let mut script_literals: Vec<_> = ex.script_literals.iter().cloned().collect();
        script_literals.sort();
        let mut font_names: Vec<_> = ex.font_names.iter().cloned().collect();
        font_names.sort();
        let script_lits: Vec<_> = ex
            .script_lits
            .iter()
            .map(|l| {
                serde_json::json!({
                    "relfile": l.relfile,
                    "path": format!("{:?}", l.path),
                    "command": l.command,
                    "command_source": l.command_source.as_deref(),
                    "start": l.start,
                    "end": l.end,
                    "quote": l.quote,
                    "source": l.source.as_ref(),
                    "value": l.value,
                    "sink": l.sink,
                })
            })
            .collect();
        let locations: Vec<_> = ex
            .locations
            .iter()
            .map(|(f, p, v)| (f, format!("{p:?}"), v))
            .collect();
        let name_box_locations: Vec<_> = ex
            .name_box_locations
            .iter()
            .map(|(f, p, v)| (f, format!("{p:?}"), v))
            .collect();
        serde_json::to_string(&serde_json::json!({
            "locations": locations,
            "unique": ex.unique,
            "seen": seen,
            "sections": sections,
            "stats": ex.stats,
            "skipped_assets": ex.skipped_assets,
            "skipped_code": ex.skipped_code,
            "skipped_params": ex.skipped_params,
            "plugin_params_typed_accepted": ex.plugin_params_typed_accepted,
            "plugin_params_typed_refused": ex.plugin_params_typed_refused,
            "plugin_command_args": ex.plugin_command_args,
            "actor_changes": ex.actor_changes,
            "actor_names": ex.actor_names,
            "name_box_names": ex.name_box_names,
            "name_box_locations": name_box_locations,
            "escape_show_text": ex.escape_scopes.show_text,
            "skipped_scripts": ex.skipped_scripts,
            "script_literals": script_literals,
            "backstop_names": ex.backstop_names,
            "font_names": font_names,
            "script_lits": script_lits,
            "ordered_dialogue_files": ex.ordered_dialogue_files,
            "script_seen": ex.script_seen,
            "script_display": ex.script_display,
            "script_refused": ex.script_refused,
            "script_broken": ex.script_broken,
            "script_sinks": ex.script_sinks,
            "script_examples": ex.script_examples,
            "script_files": ex.script_files,
        }))
        .unwrap()
    }

    #[test]
    fn parallel_and_serial_extraction_are_identical() {
        let dir = std::env::temp_dir().join(format!("rpgt-extract-det-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data")).unwrap();
        std::fs::create_dir_all(dir.join("js")).unwrap();
        std::fs::write(dir.join("js/rmmz_core.js"), "//").unwrap();
        std::fs::write(
            dir.join("data/System.json"),
            r#"{"gameTitle":"Test Title","currencyUnit":"G","terms":{"basic":["LV","HP"]}}"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("data/Actors.json"),
            r#"[null,{"id":1,"name":"Hero","nickname":"Brave","profile":"A traveler."}]"#,
        )
        .unwrap();
        std::fs::write(
            dir.join("data/CommonEvents.json"),
            r#"[null,{"id":1,"name":"CE1","list":[
                {"code":101,"indent":0,"parameters":["",0,0,2,"Speaker"]},
                {"code":401,"indent":0,"parameters":["Shared line across files."]},
                {"code":355,"indent":0,"parameters":["$gameMessage.add('Script display line');"]},
                {"code":355,"indent":0,"parameters":["if (x === 'Refused token') {}"]},
                {"code":0,"indent":0,"parameters":[]}
            ]}]"#,
        )
        .unwrap();

        let mut map_infos = vec![serde_json::Value::Null];
        for id in 1..=20 {
            map_infos.push(serde_json::json!({"id": id, "name": format!("Map {id}"), "order": id}));
            let map = serde_json::json!({
                "displayName": format!("Area {id}"),
                "events": [null, {
                    "id": 1,
                    "name": "EV001",
                    "pages": [{
                        "list": [
                            {"code": 101, "indent": 0, "parameters": ["", 0, 0, 2, "Guide"]},
                            {"code": 401, "indent": 0, "parameters": [format!("Line from map {id}.")]},
                            {"code": 401, "indent": 0, "parameters": ["Shared line across files."]},
                            {"code": 102, "indent": 0, "parameters": [[format!("Go to {id}"), "Cancel"], 1, 0, 2, 0]},
                            {"code": 355, "indent": 0, "parameters": [format!("$gameMessage.add('Map {id} script');")]},
                            {"code": 0, "indent": 0, "parameters": []}
                        ]
                    }]
                }]
            });
            std::fs::write(
                dir.join(format!("data/Map{id:03}.json")),
                serde_json::to_string(&map).unwrap(),
            )
            .unwrap();
        }
        std::fs::write(
            dir.join("data/MapInfos.json"),
            serde_json::to_string(&map_infos).unwrap(),
        )
        .unwrap();

        let game = Game::detect(dir.to_str().unwrap()).unwrap();
        let cfg = crate::engine::scan_cfg(&crate::config::Settings::default(), &game).unwrap();
        let assets = game.assets();

        let serial_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let parallel_pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();

        let ex_serial = serial_pool
            .install(|| extract(&game, cfg.as_ref(), assets.as_ref()))
            .unwrap();
        let ex_parallel = parallel_pool
            .install(|| extract(&game, cfg.as_ref(), assets.as_ref()))
            .unwrap();

        // Reference: single-loop serial walk without sharding or merging.
        let mut ex_direct = Extraction::new(assets.as_ref());
        for fname in crate::engine::data_for(&game).data_files(&game) {
            cfg.scan_file(&game, &fname, &mut ex_direct);
        }
        cfg.finish_scan(&game, &mut ex_direct);

        assert!(ex_direct.unique.len() > 40);
        assert!(!ex_direct.script_lits.is_empty());
        let direct_canon = canonical_extraction(&ex_direct);
        assert_eq!(
            direct_canon,
            canonical_extraction(&ex_serial),
            "direct serial and 1-thread sharded extractions must be identical"
        );
        assert_eq!(
            direct_canon,
            canonical_extraction(&ex_parallel),
            "1-thread and 4-thread extractions must be byte-for-byte identical"
        );

        let mut steps_serial = Vec::new();
        let ex_step_serial = serial_pool
            .install(|| {
                extract_with_progress(
                    &game,
                    cfg.as_ref(),
                    assets.as_ref(),
                    Some(&mut |st: &ExtractStep| {
                        steps_serial.push((st.done, st.total, st.file.clone(), st.strings));
                    }),
                )
            })
            .unwrap();
        let mut steps_parallel = Vec::new();
        let ex_step_parallel = parallel_pool
            .install(|| {
                extract_with_progress(
                    &game,
                    cfg.as_ref(),
                    assets.as_ref(),
                    Some(&mut |st: &ExtractStep| {
                        steps_parallel.push((st.done, st.total, st.file.clone(), st.strings));
                    }),
                )
            })
            .unwrap();
        assert_eq!(steps_serial, steps_parallel);
        assert_eq!(
            canonical_extraction(&ex_step_serial),
            canonical_extraction(&ex_step_parallel)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
