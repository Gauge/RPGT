//! MV/MZ data traversal and display rules.
use super::text::{is_translatable, looks_like_code};
use super::{data, formatspec, layout, plugins_meta, text_codes, variables};
use crate::config::Settings;
use crate::detect::Game;
use crate::extract::{Extraction, ScriptLit, ScriptMode, Seg};
use crate::jslex;
use crate::rpgmaker::has_letter;
use crate::sinks;
use plugins_meta::{Dispatch, Field, Kind, Plugin};
use serde_json::Value;

pub(super) struct ScanCfg {
    pub translate_plugin_params: bool,
    translate_plugin_sources: bool,
    pub(super) plugins: std::sync::Arc<Vec<(Value, Option<std::sync::Arc<Plugin>>)>>,
    data_languages: Option<(String, String)>,
    dispatch: Dispatch,
    name_boxes: bool,
    variables: variables::Evidence,
    comment_evidence: std::sync::Mutex<std::collections::HashMap<String, bool>>,
    display_headers: super::comment_blocks::Headers,
    /// Script-command literals: see [`ScriptMode`].
    pub script_literals: ScriptMode,
    /// Sink names learned or hand-written for this game (`sinks.rs`).
    pub sinks: sinks::Sinks,
    /// Font-family names the game uses; see [`game_font_names`].
    font_names: std::collections::HashSet<String>,
}

impl Default for ScanCfg {
    fn default() -> Self {
        ScanCfg {
            translate_plugin_params: true,
            translate_plugin_sources: false,
            plugins: std::sync::Arc::new(Vec::new()),
            data_languages: None,
            dispatch: Dispatch::default(),
            name_boxes: false,
            variables: Default::default(),
            comment_evidence: Default::default(),
            display_headers: Default::default(),
            script_literals: ScriptMode::default(),
            sinks: sinks::Sinks::default(),
            font_names: Default::default(),
        }
    }
}

impl ScanCfg {
    pub(super) fn load(game: &Game, cfg: &Settings) -> anyhow::Result<Self> {
        let js = layout::js_path(game, "");
        let plugins = load_plugins(game);
        let font_names = game_font_names(game, &plugins);
        let sinks = sinks::Sinks::load(cfg, &game.path)?;
        let variables = variables::Evidence::load(game, &plugins, &sinks)?;
        let display_headers = super::comment_blocks::display_headers(
            plugins.iter().filter_map(|(_, plugin)| plugin.as_deref()),
            &sinks,
        );
        Ok(Self {
            plugins,
            variables,
            data_languages: crate::flow::effective_source_language(cfg, None, &game.path)?
                .map(|source| (source, crate::flow::target_language(cfg))),
            dispatch: Dispatch::load(&js, game.engine.as_str()),
            name_boxes: text_codes::has_name_boxes(game),
            comment_evidence: Default::default(),
            display_headers,
            translate_plugin_sources: cfg.translation.translate_plugin_sources.unwrap_or(false),
            translate_plugin_params: cfg.translation.translate_plugin_params.unwrap_or(true),
            script_literals: ScriptMode::parse(
                cfg.translation
                    .translate_script_literals
                    .as_deref()
                    .unwrap_or("allowlist"),
            ),
            font_names,
            sinks,
        })
    }

    /// Hand the game's font names to the extraction before any plugin value
    /// is judged.
    fn prime_fonts(&self, ex: &mut Extraction) {
        if ex.font_names.is_empty() {
            ex.font_names.clone_from(&self.font_names);
        }
    }
}

#[cfg(test)]
#[test]
fn comment_continuations_require_a_proven_display_header() {
    let plugin = Plugin::fixture(
        r#"function show(row) {
        if (row.code === 108) {
            visible = row.parameters[0] === "[panel]";
        } else if (row.code === 408) {
            if (visible) { new PIXI.Text(row.parameters[0]); }
        }
    }"#,
    );
    let cfg = ScanCfg {
        display_headers: super::comment_blocks::display_headers(
            std::iter::once(&plugin),
            &sinks::Sinks::default(),
        ),
        ..ScanCfg::default()
    };
    let rows = serde_json::json!([
        {"code":108,"parameters":["[panel]"]},
        {"code":408,"parameters":["Caption to translate"]},
        {"code":408,"parameters":["Next display paragraph"]},
        {"code":108,"parameters":["[logic]"]},
        {"code":408,"parameters":["Instruction for editor only"]},
        {"code":0,"parameters":[]}
    ]);
    let rows = rows.as_array().unwrap();
    let assets = super::layout::AssetIndex::build(std::path::Path::new("/nonexistent-game"), "");
    let mut ex = Extraction::new(&assets);
    cfg.scan_comment(&mut ex, &[], "Map001.json", 0, rows);
    cfg.scan_comment(&mut ex, &[], "Map001.json", 3, rows);
    assert_eq!(
        ex.unique,
        ["Caption to translate", "Next display paragraph"]
    );
    assert_eq!(
        ex.locations[0].1,
        [Seg::Idx(1), Seg::Key("parameters".into()), Seg::Idx(0)]
    );
    let message = Plugin::fixture(&plugin.source.replace("new PIXI.Text", "$gameMessage.add"));
    assert!(
        super::comment_blocks::display_headers(std::iter::once(&message), &cfg.sinks)
            .contains("[panel]")
    );
    let logic = Plugin::fixture(&plugin.source.replace("new PIXI.Text", "loadAsset"));
    assert!(
        !super::comment_blocks::display_headers(std::iter::once(&logic), &cfg.sinks)
            .contains("[panel]")
    );
    let quoted = Plugin::fixture(&format!("const stored = `{}`;", plugin.source));
    assert!(
        !super::comment_blocks::display_headers(std::iter::once(&quoted), &cfg.sinks)
            .contains("[panel]")
    );
}

pub(super) fn load_plugins(
    game: &Game,
) -> std::sync::Arc<Vec<(Value, Option<std::sync::Arc<Plugin>>)>> {
    let build = || {
        let js = layout::js_path(game, "");
        super::plugins::read_shared(game)
            .into_iter()
            .flat_map(|entries| (*entries).clone())
            .map(|entry| {
                let plugin = entry
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|_| plugins_meta::enabled(&entry))
                    .and_then(|name| Plugin::load(&js, name))
                    .map(|plugin| std::sync::Arc::new(plugin.with_parameter_names(&entry)));
                (entry, plugin)
            })
            .collect()
    };
    if let Some(snap) = crate::engine::snapshot::for_root(&game.path) {
        return snap.loaded_plugins(build);
    }
    std::sync::Arc::new(build())
}

/// Reuse the same parameter walk when Play must repair a reused copy even
/// without a selected source language or translation cache.
pub(super) fn extract_plugin_parameters(
    game: &Game,
    ex: &mut Extraction<'_>,
) -> anyhow::Result<()> {
    if (crate::config::try_load_config()?)
        .translation
        .translate_plugin_params
        .unwrap_or(true)
    {
        let plugins = load_plugins(game);
        extract_plugins(
            ex,
            &ScanCfg {
                font_names: game_font_names(game, &plugins),
                plugins,
                ..ScanCfg::default()
            },
        );
    }
    Ok(())
}

impl crate::engine::ScanCfg for ScanCfg {
    fn classify_script_literals(&mut self) {
        self.script_literals = ScriptMode::Allowlist;
    }

    fn scan_file(&self, game: &Game, file: &str, ex: &mut Extraction) {
        // A file beside the engine database is not itself an engine schema.
        // Plugins load tables from that directory, including dispatch keys and
        // expressions. The unknown schema has no proven writable fields.
        if formatspec::system_display(file, &[])
            .or_else(|| formatspec::database_display(file, &[]))
            .or_else(|| formatspec::map_display(file, &[]))
            .is_none()
        {
            return;
        }
        self.prime_fonts(ex);
        if let Ok(cached) = data::load_data_file_shared(&layout::data_path(game, file)) {
            walk_any(
                ex,
                &cached.value,
                &mut Vec::new(),
                file,
                game.engine.as_str(),
                self,
            );
        }
    }

    fn finish_scan(&self, game: &Game, ex: &mut Extraction) {
        if self.translate_plugin_params {
            extract_plugins(ex, self);
        }
        if self.translate_plugin_sources {
            self.scan_plugin_sources(ex, game);
        }
        extract_titles(ex, game);
        let observed = super::datafiles::scan(game, self, ex, self.data_languages.as_ref());
        // A script can refer to a string in any file. The refusal set is only
        // complete once the scan has visited every file.
        ex.refuse_script_clashes();
        // Shared cache keys use the stricter grammar when the same text
        // reaches a display route other than Show Text.
        for (_, _, text) in &ex.locations {
            if let Some(remaining) = ex.escape_scopes.show_text.get_mut(text) {
                *remaining -= 1;
            }
        }
        ex.escape_scopes
            .show_text
            .retain(|_, remaining| *remaining == 0);
        for literal in &ex.script_lits {
            ex.escape_scopes.show_text.remove(&literal.value);
        }
        if !ex.escape_scopes.show_text.is_empty() {
            ex.escape_scopes.rules = super::escape_boundaries::load(game);
        }
        for (_, _, line) in &ex.name_box_locations {
            if ex.script_literals.contains(line) {
                continue;
            }
            for label in text_codes::name_boxes(line).map(|name| name.literal()) {
                if has_letter(&label) && !ex.script_literals.contains(&label) {
                    ex.name_box_names.insert(label);
                }
            }
        }
        ex.name_box_locations
            .retain(|(_, _, line)| !ex.script_literals.contains(line));
        for name in &ex.name_box_names {
            if ex.seen.insert(name.clone()) {
                ex.unique.push(name.clone());
            }
        }
        for text in observed {
            ex.add_candidate(&text);
        }
        if let Some((_, target)) = &self.data_languages {
            super::boot_guard::add_diagnostic_candidates(game, target, ex);
        }
    }
}

impl Extraction<'_> {
    /// Port of `Extraction.add`: skip field names that never show, skip asset
    /// references, keep values that read as natural-language text.
    fn add(&mut self, relfile: &str, path: &[Seg], value: &str) {
        let hit_skip = path
            .iter()
            .any(|s| matches!(s, Seg::Key(k) if is_skip_key(k)));
        if !hit_skip {
            self.add_proven(relfile, path, value);
        }
    }

    pub(crate) fn add_proven(&mut self, relfile: &str, path: &[Seg], value: &str) {
        self.add_proven_when(relfile, path, value, is_translatable);
    }

    pub(crate) fn add_proven_when(
        &mut self,
        relfile: &str,
        path: &[Seg],
        value: &str,
        display_text: impl FnOnce(&str) -> bool,
    ) {
        if self.assets.is_asset(value) {
            self.skipped_assets += 1;
            return;
        }
        if let Some(reason) = crate::codes::code_scan_issue(value) {
            self.skipped_code += 1;
            eprintln!("  {relfile}: refused a text value: {reason}");
            return;
        }
        let map_name = relfile == "MapInfos.json"
            && matches!(path.last(), Some(Seg::Key(k)) if k == "name")
            && value.contains('_')
            && value.chars().all(|ch| ch.is_alphanumeric() || ch == '_');
        if map_name || display_text(value) {
            self.locations
                .push((relfile.to_string(), path.to_vec(), value.to_string()));
            if self.seen.insert(value.to_string()) {
                self.unique.push(value.to_string());
            }
            *self.stats.entry(relfile.to_string()).or_insert(0) += 1;
        } else if looks_like_code(value) {
            self.skipped_code += 1;
        }
    }

    /// Read a Script command (codes 355/655) as JavaScript and decide each of
    /// its string literals by the call that takes it — never by its shape.
    ///
    /// A literal that a display sink was proven to take becomes a rewrite
    /// candidate (`script_lits`) and joins the strings to translate
    /// (`add_candidate`). It lives *inside* a command string, so it must never
    /// enter `locations`: a whole-value write-back there would replace the code
    /// around it with a sentence.
    ///
    /// Every other literal joins the refusal set instead, spelled both ways it
    /// can appear — the author's escaped text and the value JavaScript builds
    /// from it — so `refuse_script_clashes` drops the data strings this command
    /// reads. That refusal is the whole reason this runs at all:
    ///
    /// ```javascript
    /// this.getItemIfNotFull('テストアイテムA', true)               // an item, by name
    /// items: [['テストアイテムD',50], ['テストアイテムB']]                    // a spawn table
    /// $gameVariables.setValue(938, 'テストトークンA')                          // a state token
    /// Test.Lookup.getIDsOfType('テストキーA')                             // a lookup key
    /// ```
    ///
    /// Translating either side of such a comparison silently stops the game
    /// working, and the game never says so. A literal a display sink takes is
    /// the one case where translating is safe — and it is then also *required*
    /// for the same text elsewhere to read the same way, so it no longer refuses.
    fn note_script(&mut self, relfile: &str, lines: &[(&str, Vec<Seg>)], cfg: &ScanCfg) {
        let command_index = |path: &[Seg]| {
            if let Some(Seg::Idx(index)) = path.len().checked_sub(3).and_then(|i| path.get(i)) {
                Some(*index)
            } else {
                None
            }
        };
        let command = command_index(&lines[0].1).zip(command_index(&lines[lines.len() - 1].1));
        self.note_code(relfile, lines, cfg, cfg.script_literals, command, None);
    }

    pub(super) fn note_code(
        &mut self,
        relfile: &str,
        lines: &[(&str, Vec<Seg>)],
        cfg: &ScanCfg,
        mode: ScriptMode,
        command: Option<(usize, usize)>,
        lexed: Option<&jslex::Doc>,
    ) {
        // What the engine evals: the 355 line and every 655 that follows it,
        // joined with newlines. Reading anything less would misread the code —
        // an author's `/*` on one stored line and `*/` on the next is a comment
        // to the engine and a broken document to a line-by-line scan.
        let joined = lines
            .iter()
            .map(|(text, _)| *text)
            .collect::<Vec<_>>()
            .join("\n");
        // Where each stored line begins inside that text, so a literal can be
        // traced back to the command string and byte range the write-back needs.
        let mut starts: Vec<usize> = Vec::with_capacity(lines.len());
        let mut sources = vec![None::<std::sync::Arc<str>>; lines.len()];
        let mut off = 0usize;
        for (text, _) in lines {
            starts.push(off);
            off += text.len() + 1; // the newline the engine joins with
        }
        let owned;
        let doc = if let Some(doc) = lexed {
            doc
        } else {
            owned = jslex::lex(&joined);
            &owned
        };
        if doc.broken {
            // Unlexable JavaScript has no trustworthy spans: nothing inside it
            // may be rewritten, though its literals still refuse data strings.
            self.script_broken += 1;
        }
        let command_source: Option<std::sync::Arc<str>> =
            command.map(|_| std::sync::Arc::from(joined.as_str()));
        let writes = cfg.variables.writes(&joined, doc, &cfg.sinks);
        let local = command.map(|_| {
            sinks::local_display_with(&joined, doc, &cfg.sinks, |open, arg| {
                writes.get(&open).map(|write| arg == 1 && write.allowed)
            })
        });
        for (i, lit) in doc.lits.iter().enumerate() {
            if !crate::rpgmaker::has_letter(&lit.value) {
                continue; // no letters to translate or protect in the refusal set
            }
            self.script_seen += 1;
            if let Some(reason) = crate::codes::code_scan_issue(&lit.value) {
                self.script_refused += 1;
                let location = crate::extract::format_location(&lines[0].1, command);
                eprintln!("  {relfile}{location}: refused a script literal: {reason}");
                continue;
            }
            // The stored line that holds this literal. A literal the author
            // broke across two stored lines is one string to the engine and two
            // JSON strings to us: it is read, and refused, but never rewritten.
            let line = starts.iter().rposition(|s| *s <= lit.start).unwrap_or(0);
            let base = starts[line];
            let held = lit.end <= base + lines[line].0.len();
            let (verdict, sink) = if doc.broken {
                (sinks::Verdict::Unknown, "unread".to_string())
            } else if !held {
                (sinks::Verdict::Unknown, "multiline".to_string())
            } else if mode == ScriptMode::Off {
                (sinks::Verdict::Unknown, "unread".to_string())
            } else {
                let (mut verdict, mut sink) = sinks::classify(&joined, doc, i, &cfg.sinks);
                if let Some(setter) = writes.values().find(|write| write.denied.contains(&i)) {
                    verdict = sinks::Verdict::Deny;
                    sink.clone_from(&setter.name);
                } else if let Some(setter) =
                    writes.values().find(|write| write.offered.contains(&i))
                {
                    verdict = sinks::Verdict::Display;
                    sink.clone_from(&setter.name);
                } else if verdict == sinks::Verdict::Unknown {
                    if let Some((proved, name)) = local.as_ref().map(|local| &local[i]) {
                        if *proved != sinks::Verdict::Unknown {
                            verdict = *proved;
                            sink.clone_from(name);
                        }
                    }
                }
                let verdict = cfg.sinks.learned_verdict(
                    relfile,
                    &lines[line].1,
                    lit.start - base,
                    &joined,
                    &sink,
                    verdict,
                );
                (verdict, sink)
            };
            let key = format!("{}\t{}", verdict.label(), sink);
            *self.script_sinks.entry(key.clone()).or_insert(0) += 1;
            let examples = self.script_examples.entry(key).or_default();
            if examples.len() < 3 && !examples.contains(&lit.value) {
                let mut one = lit.value.chars().take(70).collect::<String>();
                if one.chars().count() < lit.value.chars().count() {
                    one.push('…');
                }
                examples.push(one);
            }
            let (seen, display) = self
                .script_files
                .entry(relfile.to_string())
                .or_insert((0, 0));
            *seen += 1;
            if verdict.is_display() {
                *display += 1;
            }
            let rewrite = mode == ScriptMode::Allowlist
                && !doc.broken
                && held
                && verdict.is_display()
                && is_translatable(&lit.value)
                && !looks_like_code(&lit.value);
            if !rewrite {
                self.script_refused += 1;
                if sinks::protects_data_key(&joined, doc, i, &cfg.sinks) {
                    self.script_literals
                        .insert(joined[lit.start..lit.end].to_string());
                    self.script_literals.insert(lit.value.clone());
                }
                continue;
            }
            self.script_display += 1;
            self.script_lits.push(ScriptLit {
                relfile: relfile.to_string(),
                path: lines[line].1.clone(),
                command,
                command_source: command_source.clone(),
                start: lit.start - base,
                end: lit.end - base,
                quote: lit.quote,
                source: sources[line]
                    .get_or_insert_with(|| lines[line].0.into())
                    .clone(),
                value: lit.value.clone(),
                sink,
            });
            self.add_candidate(&lit.value);
        }
    }

    /// Read one Control-Variables **Script** operand (code 122, operand type
    /// 4 — the engine `eval`s it, `command122` in the shipped `rpg_objects.js`)
    /// that stores into a policy-declared display variable (`display_variables`,
    /// `sinks.rs`). Such an operand is a JavaScript document; the player's text
    /// is the string literal the whole operand is — `'"　テスト値"'` evaluates to
    /// the label a popup later draws through `\v[877]` — so the rewrite is the
    /// same in-place literal rewrite a Script command gets, quotes and all.
    ///
    /// Only an operand that is **exactly one string literal** qualifies: any
    /// expression (`'"テスト値" + n'`), any template, any unlexable operand is
    /// refused — and, like every refused literal, its strings join the refusal
    /// set, so an equal data string is never written over either.
    fn note_script_var(
        &mut self,
        var: i64,
        relfile: &str,
        source: &str,
        path: Vec<Seg>,
        cfg: &ScanCfg,
    ) {
        let sink = format!("variable:{var}");
        let doc = jslex::lex(source);
        if doc.broken {
            self.script_broken += 1;
        }
        let single = single_literal(source, &doc);
        for lit in &doc.lits {
            if !crate::rpgmaker::has_letter(&lit.value) {
                continue; // no letters to translate or protect in the refusal set
            }
            self.script_seen += 1;
            if let Some(reason) = crate::codes::code_scan_issue(&lit.value) {
                self.script_refused += 1;
                eprintln!("  {relfile}: refused a script literal: {reason}");
                continue;
            }
            let rewrite = cfg.script_literals == ScriptMode::Allowlist
                && !doc.broken
                && single
                && !lit.substitution
                && is_translatable(&lit.value)
                && !looks_like_code(&lit.value);
            let key = format!("{}\t{sink}", if rewrite { "translate" } else { "unknown" });
            *self.script_sinks.entry(key.clone()).or_insert(0) += 1;
            let examples = self.script_examples.entry(key).or_default();
            if examples.len() < 3 && !examples.contains(&lit.value) {
                let mut one = lit.value.chars().take(70).collect::<String>();
                if one.chars().count() < lit.value.chars().count() {
                    one.push('…');
                }
                examples.push(one);
            }
            let (seen, display) = self
                .script_files
                .entry(relfile.to_string())
                .or_insert((0, 0));
            *seen += 1;
            if !rewrite {
                self.script_refused += 1;
                self.script_literals
                    .insert(source[lit.start..lit.end].to_string());
                self.script_literals.insert(lit.value.clone());
                continue;
            }
            *display += 1;
            self.script_display += 1;
            self.script_lits.push(ScriptLit {
                relfile: relfile.to_string(),
                path: path.clone(),
                command: None,
                command_source: None,
                start: lit.start,
                end: lit.end,
                quote: lit.quote,
                source: source.into(),
                value: lit.value.clone(),
                sink: sink.clone(),
            });
            self.add_candidate(&lit.value);
        }
    }

    /// Read a JavaScript operand the engine evaluates for a value rather than
    /// for its effects: a Conditional Branch script (111, type 12), a
    /// Control Variables script operand (122, operand 4), a move-route script
    /// (route command 45, inside 205 or a page's own route) and a damage
    /// formula. None of them reaches the screen, so nothing in them is
    /// rewritten. Every lettered literal joins the refusal set, so
    /// `refuse_script_clashes` keeps the data string it equals in the source
    /// language: `$dataItems[n].name == 'Brass Key'` must keep matching.
    fn note_eval(&mut self, relfile: &str, source: &str) {
        let doc = jslex::lex(source);
        if doc.broken {
            self.script_broken += 1;
        }
        for lit in &doc.lits {
            if !crate::rpgmaker::has_letter(&lit.value) {
                continue;
            }
            self.script_seen += 1;
            self.script_refused += 1;
            *self
                .script_sinks
                .entry("unknown\teval".to_string())
                .or_insert(0) += 1;
            self.script_files
                .entry(relfile.to_string())
                .or_insert((0, 0))
                .0 += 1;
            self.note_eval_example(&lit.value);
            if let Some(raw) = source.get(lit.start..lit.end) {
                self.script_literals.insert(raw.to_string());
            }
            self.script_literals.insert(lit.value.clone());
        }
    }

    /// The examples `rpgt literals` prints for the value-only sink.
    fn note_eval_example(&mut self, value: &str) {
        let examples = self
            .script_examples
            .entry("unknown\teval".to_string())
            .or_default();
        if examples.len() < 3 && !examples.iter().any(|one| one == value) {
            let mut one = value.chars().take(70).collect::<String>();
            if one.chars().count() < value.chars().count() {
                one.push('…');
            }
            examples.push(one);
        }
    }

    /// A string to translate that is *not* a whole data value: it lives inside
    /// one, and `workdir` writes its translation back into that place only.
    fn add_candidate(&mut self, value: &str) {
        if self.seen.insert(value.to_string()) {
            self.unique.push(value.to_string());
        }
    }

    /// Drop every collected string that also appears verbatim inside one of the
    /// game's own Script commands, and rebuild the derived views. Applied once
    /// the whole data set has been walked, because the script that uses a name
    /// is usually in a different file from the name itself.
    ///
    /// Measured cost on the local library, per game: **0 in most titles, 9 in
    /// Sample Title D, 5 in Sample Title B, 3 in Sample Title C, 32 in the heaviest case** —
    /// that last one being a single word (`無し`, "none") repeated through one
    /// plugin's data table. Measured benefit: the difference between a game
    /// whose item names changed, and one that still hands items out at all.
    fn refuse_script_clashes(&mut self) {
        if self.script_literals.is_empty() {
            return;
        }
        let before = self.locations.len();
        // A refused string outside event commands is a database name or term
        // the menus draw. It stays in the source language on disk and is
        // still translated: the runtime backstop draws its answer.
        for (_, path, value) in &self.locations {
            if self.script_literals.contains(value)
                && !path
                    .iter()
                    .any(|seg| matches!(seg, Seg::Key(key) if key == "list"))
            {
                self.backstop_names.insert(value.clone());
            }
        }
        self.locations
            .retain(|(_, _, v)| !self.script_literals.contains(v));
        self.skipped_scripts = before - self.locations.len();
        // The rule that refuses always wins: a literal that looked like a
        // display sink but is *also* written somewhere the tool refuses to
        // write over is a string this game compares, and a half-translated
        // comparison is worse than an untranslated screen.
        let dropped = self.script_lits.len();
        let refusing = &self.script_literals;
        self.script_lits.retain(|l| !refusing.contains(&l.value));
        self.script_display -= dropped - self.script_lits.len();
        self.unique.clear();
        self.seen.clear();
        self.stats.clear();
        for (file, _, value) in &self.locations {
            if self.seen.insert(value.clone()) {
                self.unique.push(value.clone());
            }
            *self.stats.entry(file.clone()).or_insert(0) += 1;
        }
        for lit in &self.script_lits {
            if self.seen.insert(lit.value.clone()) {
                self.unique.push(lit.value.clone());
            }
        }
        for name in &self.backstop_names {
            if self.seen.insert(name.clone()) {
                self.unique.push(name.clone());
            }
        }
    }
}

/// JSON keys whose value is never user-visible text (asset paths, logic,
/// editor metadata) — port of SKIP_FIELD_NAMES ∪ ASSET_FIELD_NAMES.
const SKIP_FIELD_NAMES: &[&str] = &[
    "characterName",
    "faceName",
    "battlerName",
    "bigIconName",
    "iconName",
    "tilesetNames",
    "battleback1Name",
    "battleback2Name",
    "title1Name",
    "title2Name",
    "mainFontFilename",
    "numberFontFilename",
    "fallbackFonts",
    "iconSet",
    "formula",
    "note",
    "locale",
    "maxLevel",
    "minLevel",
    "basePoints",
    "touchUI",
    "autoSave",
    "autosave",
    "commandRemember",
    "bgmName",
    "bgsName",
    "meName",
    "seName",
    "switchId",
    "variableId",
    "eventId",
    "mapId",
    "switchNames",
    "variableNames",
    "parallaxName",
    "animation1Name",
    "animation2Name",
    "effectName",
    "shadowName",
    "battlerHue",
    "spriteName",
    "fileName",
    "filename",
    "id",
];

/// Keys holding an {name, volume, pitch, pan} audio reference object.
const AUDIO_OBJECT_KEYS: &[&str] = &["se", "bgm", "bgs", "me"];

fn is_skip_key(k: &str) -> bool {
    SKIP_FIELD_NAMES.contains(&k)
}

fn is_audio_key(k: &str) -> bool {
    AUDIO_OBJECT_KEYS.contains(&k)
}

/// True for an event-command list: [{"code": int, "parameters": [...]}, ...].
/// Detecting the shape instead of the file name means a command list is never
/// walked as if it were plain text (troop pages hold lists too).
pub fn is_command_list(value: &Value) -> bool {
    match value.as_array() {
        None => false,
        Some(arr) => {
            let mut any_dict = false;
            for x in arr {
                if let Some(o) = x.as_object() {
                    any_dict = true;
                    if !o.contains_key("code") {
                        return false;
                    }
                }
            }
            any_dict
        }
    }
}

/// The role of one event-command parameter, from the shipped command bodies
/// (101 p4 = MZ speaker name; 401/405 = message lines; 102 p0 = the choice
/// list; scripts and plugin commands stay refused until typed — see M2b).
enum Role {
    Text,
    Other,
}

fn param_role(engine: &str, code: i64, j: usize) -> Role {
    use Role::*;
    match code {
        101 if engine == "MZ" && j == 4 => Text,
        401 if j == 0 => Text,
        405 if j == 0 => Text,
        102 if j == 0 => Text,
        // MV rpg_objects.js and MZ rmmz_objects.js call actor.setName,
        // setNickname and setProfile with parameter 1 respectively.
        320 | 324 | 325 if j == 1 => Text,
        _ => Other,
    }
}

pub(super) fn is_display_parameter(engine: &str, code: i64, index: usize) -> bool {
    matches!(param_role(engine, code, index), Role::Text)
}

/// Offer one parameter's strings to the extraction (lists included: Show
/// Choices keeps its labels in a list, each element a string the player reads).
fn add_value(ex: &mut Extraction, relfile: &str, path: &mut Vec<Seg>, value: &Value) {
    match value {
        Value::String(s) => ex.add(relfile, path, s),
        Value::Array(items) => {
            for (k, item) in items.iter().enumerate() {
                path.push(Seg::Idx(k));
                add_value(ex, relfile, path, item);
                path.pop();
            }
        }
        _ => {}
    }
}

pub(crate) fn is_prose_with_quotes(text: &str) -> bool {
    is_translatable(text)
        || serde_json::from_str::<String>(text).is_ok_and(|quoted| is_translatable(&quoted))
}

#[cfg(test)]
thread_local! {
    static WALK_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Walk a data file: text anywhere except editor paths; command lists are
/// left to `walk_commands`, the only function allowed to touch parameters.
fn walk_any(
    ex: &mut Extraction,
    obj: &Value,
    path: &mut Vec<Seg>,
    relfile: &str,
    engine: &str,
    cfg: &ScanCfg,
) {
    #[cfg(test)]
    WALK_VISITS.with(|c| c.set(c.get() + 1));
    match obj {
        Value::String(s) => {
            if formatspec::is_editor(relfile, path) {
                return; // author-facing: can never reach the screen
            }
            match formatspec::system_display(relfile, path)
                .or_else(|| formatspec::database_display(relfile, path))
                .or_else(|| formatspec::map_display(relfile, path))
            {
                Some(true) => ex.add_proven(relfile, path, s),
                Some(false) => {}
                None => ex.add(relfile, path, s),
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if formatspec::system_display(relfile, path).is_none()
                    && (is_skip_key(k) || is_audio_key(k))
                {
                    if k == "formula" {
                        // A damage formula is evaluated JavaScript.
                        if let Some(text) = v.as_str() {
                            ex.note_eval(relfile, text);
                        }
                    }
                    continue;
                }
                path.push(Seg::Key(k.clone()));
                if formatspec::skip_subtree(relfile, path) {
                    path.pop();
                    continue;
                }
                if k == "list" && is_command_list(v) {
                    walk_commands(ex, v, path, relfile, engine, cfg);
                } else {
                    walk_any(ex, v, path, relfile, engine, cfg);
                }
                path.pop();
            }
        }
        Value::Array(items) => {
            if is_command_list(obj) {
                walk_commands(ex, obj, path, relfile, engine, cfg);
                return;
            }
            for (i, v) in items.iter().enumerate() {
                path.push(Seg::Idx(i));
                walk_any(ex, v, path, relfile, engine, cfg);
                path.pop();
            }
        }
        _ => {}
    }
}

/// Judge one event command list parameter by parameter.
fn walk_commands(
    ex: &mut Extraction,
    lst: &Value,
    path: &[Seg],
    relfile: &str,
    engine: &str,
    cfg: &ScanCfg,
) {
    let Some(items) = lst.as_array() else { return };
    let mut show_text = false;
    for (i, cmd) in items.iter().enumerate() {
        let code = match cmd.get("code").and_then(|c| c.as_i64()) {
            Some(c) => c,
            None => {
                show_text = false;
                continue;
            }
        };
        show_text = code == 101 || (show_text && code == 401);
        let params = cmd
            .get("parameters")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        let mut display_var = false;
        if code == 108 {
            cfg.scan_comment(ex, path, relfile, i, items);
        }
        if matches!(code, 356 | 357) {
            cfg.scan_plugin_command(ex, path, relfile, i, code, params);
        }
        // Script (355 MV/MZ). The engine joins this line with every 655 that
        // follows it and evals the result (`rpg_objects.js`:
        // `var script = … + '\n'; while (nextEventCode() === 655) script += …`),
        // so that joined text — and nothing less — is what gets read as
        // JavaScript: its display text is translated in place, its keys and
        // tokens refuse the data strings they point at.
        if code == 355 {
            let mut lines: Vec<(&str, Vec<Seg>)> = Vec::new();
            let mut j = i;
            while j < items.len() {
                let cmd = &items[j];
                let c = cmd.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
                if j != i && c != 655 {
                    break;
                }
                let text = cmd
                    .get("parameters")
                    .and_then(|p| p.as_array())
                    .and_then(|p| p.first())
                    .and_then(|p| p.as_str());
                let Some(text) = text else { break };
                let mut p = path.to_vec();
                p.push(Seg::Idx(j));
                p.push(Seg::Key("parameters".into()));
                p.push(Seg::Idx(0));
                lines.push((text, p));
                j += 1;
            }
            if !lines.is_empty() {
                ex.note_script(relfile, &lines, cfg);
            }
        }
        // Value-only scripts: refused whole, they only protect data strings.
        if code == 111 && params.first().and_then(Value::as_i64) == Some(12) {
            if let Some(text) = params.get(1).and_then(Value::as_str) {
                ex.note_eval(relfile, text);
            }
        }
        if code == 45 {
            // A move-route Script (`Game_Character.processMoveCommand`).
            if let Some(text) = params.first().and_then(Value::as_str) {
                ex.note_eval(relfile, text);
            }
        }
        if code == 205 {
            if let Some(route) = params.get(1).and_then(|r| r.get("list")) {
                if is_command_list(route) {
                    let mut p = path.to_vec();
                    p.extend([
                        Seg::Idx(i),
                        Seg::Key("parameters".into()),
                        Seg::Idx(1),
                        Seg::Key("list".into()),
                    ]);
                    walk_commands(ex, route, &p, relfile, engine, cfg);
                }
            }
        }
        // Control Variables (122) with a Script operand (params[3] == 4):
        // `value = eval(params[4])` (`command122`, shipped `rpg_objects.js`).
        // When the game's policy lists the target variable among its display
        // variables, a single-literal operand stores text the game draws — the
        // popup label behind a `\v[id]` argument the observer has seen read.
        if code == 122
            && params.len() >= 5
            && params.get(3).and_then(|p| p.as_i64()) == Some(4)
            && params[0].as_i64() == params[1].as_i64()
        {
            if let (Some(id), Some(text)) = (params[0].as_i64(), params[4].as_str()) {
                if cfg.variables.displays(id)
                    || (cfg.sinks.shows_variable(id) && !cfg.variables.refuses(id))
                {
                    let mut p = path.to_vec();
                    p.push(Seg::Idx(i));
                    p.push(Seg::Key("parameters".into()));
                    p.push(Seg::Idx(4));
                    ex.note_script_var(id, relfile, text, p, cfg);
                    display_var = true;
                }
            }
        }
        // Any other Script operand is read for the refusal set, except one
        // that is exactly a string literal: a stored label, which the
        // display-variable evidence above decides.
        if code == 122 && params.get(3).and_then(Value::as_i64) == Some(4) && !display_var {
            if let Some(text) = params.get(4).and_then(Value::as_str) {
                if !single_literal(text, &jslex::lex(text)) {
                    ex.note_eval(relfile, text);
                }
            }
        }
        for (j, v) in params.iter().enumerate() {
            if matches!(param_role(engine, code, j), Role::Text) {
                let mut p = path.to_vec();
                p.push(Seg::Idx(i));
                p.push(Seg::Key("parameters".into()));
                p.push(Seg::Idx(j));
                let before = ex.total();
                match (code, v) {
                    (401 | 405, Value::String(line)) => {
                        // MV 1.6.1 and MZ 1.3.3 pass continuation text to Game_Message.add.
                        ex.add_proven_when(relfile, &p, line, is_prose_with_quotes);
                        if code == 401
                            && show_text
                            && ex.total() > before
                            && (line.contains('\\') || line.contains("</"))
                        {
                            *ex.escape_scopes.show_text.entry(line.clone()).or_default() += 1;
                        }
                        if code == 401
                            && show_text
                            && cfg.name_boxes
                            && crate::codes::code_scan_issue(line).is_none()
                            && text_codes::name_boxes(line).any(|name| has_letter(&name.literal()))
                        {
                            ex.name_box_locations
                                .push((relfile.into(), p, line.clone()));
                        }
                    }
                    (102, Value::Array(choices)) => {
                        // In MV 1.6.1 and MZ 1.3.3, setupChoices sends these
                        // strings to Game_Message.setChoices. Preserve authored
                        // quotes and leave command402's branch metadata alone.
                        for (index, choice) in choices.iter().enumerate() {
                            p.push(Seg::Idx(index));
                            match choice {
                                Value::String(text) => {
                                    ex.add_proven_when(relfile, &p, text, is_prose_with_quotes);
                                }
                                _ => add_value(ex, relfile, &mut p, choice),
                            }
                            p.pop();
                        }
                    }
                    _ => add_value(ex, relfile, &mut p, v),
                }
                if matches!(code, 320 | 324 | 325) {
                    ex.actor_changes += ex.total() - before;
                    if matches!(code, 320 | 324) && ex.total() > before {
                        if let Some(name) = v.as_str() {
                            ex.actor_names.insert(name.trim().to_owned());
                        }
                    }
                }
            }
        }
    }
}

/// The whole trimmed operand is one quoted string literal, quotes included:
/// rewriting it keeps an operand that still evaluates to a string.
fn single_literal(source: &str, doc: &jslex::Doc) -> bool {
    !doc.broken && doc.lits.len() == 1 && doc.lits[0].quote != '`' && {
        let l = &doc.lits[0];
        let q = l.quote as u8;
        l.start >= 1
            && l.end < source.len()
            && source.as_bytes()[l.start - 1] == q
            && source.as_bytes()[l.end] == q
            && source[..l.start - 1].trim().is_empty()
            && source[l.end + 1..].trim().is_empty()
    }
}

/// A plugin value shaped like configuration: no translatable text, a JS
/// property list, or comma-delimited identifiers and numbers.
pub(super) fn plugin_machine_shape(value: &str) -> bool {
    let value = value.trim();
    // Comma-delimited identifiers and numeric options are common plugin
    // configuration syntax, even when the author inserts spaces after commas.
    !is_translatable(value)
        || plugin_property_list(value)
        || (value.contains(',')
            && value.split(',').all(|part| {
                !part.trim().is_empty()
                    && part
                        .trim()
                        .chars()
                        .all(|ch| ch.is_alphanumeric() || "_$.-".contains(ch))
            }))
}

fn plugin_value_is_prose(value: &str) -> bool {
    let value = value.trim();
    if plugin_machine_shape(value) {
        return false;
    }
    let words: Vec<_> = value.split_whitespace().collect();
    let cased = value
        .chars()
        .any(|ch| ch.is_uppercase() || ch.is_lowercase());
    let marked_prose = value.ends_with(['.', '?', '!', '。', '？', '！']);
    if !cased {
        return (marked_prose || !value.chars().any(|ch| ch.is_numeric() || "_$".contains(ch)))
            && has_letter(value);
    }
    let lower_word = words
        .iter()
        .skip(1)
        .any(|word| word.starts_with(char::is_lowercase));
    marked_prose || (words.len() > 1 && lower_word)
}

fn plugin_property_list(value: &str) -> bool {
    // Some @type note parameters store JS object properties. The plugin
    // parses individual fields, while the whole value need not parse as a
    // program. Treat the braced and unbraced forms as object expressions.
    let body = value
        .strip_prefix('{')
        .and_then(|text| text.strip_suffix('}'))
        .unwrap_or(value);
    let mut lines = body
        .lines()
        .filter(|line| !line.trim().is_empty())
        .peekable();
    let mut properties = 0;
    while let Some(line) = lines.next() {
        if !line
            .split_once(':')
            .is_some_and(|(name, _)| jslex::ascii_identifier(name.trim()))
            || (lines.peek().is_some() && !line.trim_end().ends_with(','))
        {
            return false;
        }
        properties += 1;
    }
    properties >= 2 && jslex::is_plugin_code(&format!("({{{body}}})"), false)
}

/// CSS generic families (CSS Fonts 4) and the engines' own family names.
const GENERIC_FONT_FAMILIES: &[&str] = &[
    "serif",
    "sans-serif",
    "monospace",
    "cursive",
    "fantasy",
    "system-ui",
    "ui-serif",
    "ui-sans-serif",
    "ui-monospace",
    "ui-rounded",
    "emoji",
    "math",
    "fangsong",
    "gamefont",
    "rmmz-mainfont",
    "rmmz-numberfont",
];

/// A plugin parameter whose name says it holds a font: `Chinese Font`,
/// `Font Name CH`, `fontFamily`, `Message Font Face`.
fn font_parameter(key: &str) -> bool {
    let words = key
        .chars()
        .flat_map(|ch| {
            if ch.is_uppercase() {
                vec![' ', ch]
            } else if ch.is_alphanumeric() {
                vec![ch]
            } else {
                vec![' ']
            }
        })
        .collect::<String>()
        .to_lowercase();
    let words: Vec<&str> = words.split_whitespace().collect();
    words
        .last()
        .is_some_and(|last| matches!(*last, "font" | "fonts"))
        || words
            .windows(2)
            .any(|pair| pair[0] == "font" && matches!(pair[1], "name" | "family" | "face"))
}

/// The family names of a CSS `font-family` value, quotes removed.
fn font_tokens(value: &str) -> impl Iterator<Item = String> + '_ {
    value
        .split(',')
        .map(|part| part.trim().trim_matches(['"', '\'']).trim().to_lowercase())
}

/// A CSS font-family list is a lookup the
/// browser makes, so a translated one names no installed font and that
/// language's text falls back to the default font. Refused when:
///
/// - the parameter is named as a font and the value has no sentence
///   punctuation;
/// - every comma-separated part is a generic family or a name the game itself
///   uses (`known`, lower-cased: its CSS, its `fonts/` folder, its other font
///   parameters);
/// - or it is a short comma list ending in a generic family (`Arial, sans-serif`).
fn font_family_value(key: &str, value: &str, known: &std::collections::HashSet<String>) -> bool {
    let value = value.trim();
    if value.is_empty() || value.contains('\n') {
        return false;
    }
    let sentence = value.contains(['.', '!', '?', ':', ';', '。', '！', '？', '…', '：']);
    if font_parameter(key) && !sentence {
        return true;
    }
    if sentence && !value.contains(['"', '\'']) {
        return false;
    }
    let tokens: Vec<String> = font_tokens(value).collect();
    if tokens.iter().any(|token| token.is_empty()) {
        return false;
    }
    let generic = |token: &str| GENERIC_FONT_FAMILIES.contains(&token);
    if tokens
        .iter()
        .all(|token| generic(token) || known.contains(token))
    {
        return true;
    }
    tokens.len() >= 2
        && tokens.last().is_some_and(|last| generic(last))
        && tokens
            .iter()
            .all(|token| token.split_whitespace().count() <= 4 && !token.contains(['.', '!', '?']))
}

/// The font-family names a game uses: `font-family` and `@font-face`
/// declarations in its CSS, the file stems in its `fonts/` folder, MZ's
/// System font files, and the values of its font-named plugin parameters.
fn game_font_names(
    game: &Game,
    plugins: &[(Value, Option<std::sync::Arc<Plugin>>)],
) -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    let js = layout::js_path(game, "");
    let Some(root) = js.parent() else {
        return names;
    };
    for dir in ["fonts", "css"] {
        let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let ext = path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(str::to_ascii_lowercase);
            match ext.as_deref() {
                Some("css") => {
                    let Ok(css) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    let lower = css.to_lowercase();
                    let mut rest = lower.as_str();
                    while let Some(at) = rest.find("font-family") {
                        rest = &rest[at + "font-family".len()..];
                        let Some(colon) = rest.trim_start().strip_prefix(':') else {
                            continue;
                        };
                        let end = colon.find([';', '}']).unwrap_or(colon.len());
                        names.extend(font_tokens(&colon[..end]).filter(|t| !t.is_empty()));
                    }
                }
                Some("ttf" | "otf" | "woff" | "woff2" | "ttc") => {
                    if let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) {
                        names.insert(stem.to_lowercase());
                    }
                }
                _ => {}
            }
        }
    }
    if let Ok(cached) = data::load_data_file_shared(&layout::data_path(game, "System.json")) {
        let advanced = &cached.value["advanced"];
        for key in ["mainFontFilename", "numberFontFilename"] {
            if let Some(file) = advanced[key].as_str() {
                let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
                names.insert(stem.to_lowercase());
            }
        }
        if let Some(fallback) = advanced["fallbackFonts"].as_str() {
            names.extend(font_tokens(fallback).filter(|t| !t.is_empty()));
        }
    }
    for (entry, _) in plugins {
        let Some(params) = plugins_meta::parameters(entry) else {
            continue;
        };
        for (key, value) in params {
            if let Some(text) = value.as_str().filter(|_| font_parameter(key)) {
                if !text.contains(['.', '!', '?', '。', '\n']) {
                    names.extend(font_tokens(text).filter(|t| !t.is_empty()));
                }
            }
        }
    }
    names
}

fn offer_plugin_text(
    ex: &mut Extraction,
    file: &str,
    path: &[Seg],
    text: &str,
    plugin: &Plugin,
    kind: &Kind,
    (key, field): (&str, &Field),
) {
    if file == "plugins.js" {
        let value = text.trim();
        let multiline = matches!(kind, Kind::Multiline | Kind::Note);
        let display = plugins_meta::display_field(key, field) || plugin.direct_display(key);
        let hex_color = value.strip_prefix('#').is_some_and(|hex| {
            matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
        });
        if jslex::ascii_identifier(value)
            || font_family_value(key, value, &ex.font_names)
            || plugin.parameter_value_is_reference(value)
            || (!display && hex_color)
            || (multiline && plugin_property_list(value))
            || ((multiline || !display) && jslex::is_plugin_code(value, multiline))
        {
            return;
        }
    } else {
        // An MZ plugin-command (357) argument. A typed string can still be a
        // key the plugin looks up (a font name registered in its own
        // parameters) or a prefix it matches against image file names, so
        // the plugins.js identifier and reference guards apply here too.
        let value = text.trim();
        if jslex::ascii_identifier(value)
            || font_family_value(key, value, &ex.font_names)
            || plugin.parameter_value_is_reference(value)
            || ex.assets.is_image_prefix(value)
        {
            return;
        }
    }
    ex.add_proven(file, path, text);
}

/// Follow only declared fields, including the editor's nested JSON strings.
fn typed_value(
    ex: &mut Extraction,
    file: &str,
    path: &mut Vec<Seg>,
    value: &Value,
    plugin: &Plugin,
    kind: &Kind,
    role: (&str, &Field),
) {
    if path.len() > plugins_meta::MAX_PLUGIN_PATH {
        return;
    }
    match (kind, value) {
        (Kind::Note, Value::String(text)) if text.trim_start().starts_with('"') => {
            if let Ok(Value::String(decoded)) = serde_json::from_str(text) {
                path.push(Seg::Json);
                offer_plugin_text(ex, file, path, &decoded, plugin, kind, role);
                path.pop();
            }
        }
        (Kind::Text | Kind::Multiline | Kind::Note, Value::String(text)) => {
            offer_plugin_text(ex, file, path, text, plugin, kind, role);
        }
        (Kind::Array(_) | Kind::Struct(_), Value::String(text)) => {
            if let Ok(decoded @ (Value::Array(_) | Value::Object(_))) = serde_json::from_str(text) {
                path.push(Seg::Json);
                typed_value(ex, file, path, &decoded, plugin, kind, role);
                path.pop();
            }
        }
        (Kind::Array(item), Value::Array(values)) => {
            for (index, value) in values.iter().enumerate() {
                path.push(Seg::Idx(index));
                typed_value(ex, file, path, value, plugin, item, role);
                path.pop();
            }
        }
        (Kind::Struct(name), Value::Object(fields)) => {
            let Some(known) = plugin.meta.structs.get(name) else {
                return;
            };
            for (key, value) in fields {
                if let Some(field) = known.get(key) {
                    path.push(Seg::Key(key.clone()));
                    annotated_value(ex, file, path, value, plugin, key, field);
                    path.pop();
                }
            }
        }
        _ => {}
    }
}

pub(super) fn plugin_program_field(key: &str) -> bool {
    // Some plugin loaders encode the runtime type in the parameter name.
    // Their :eval expressions and :func bodies can be annotated as notes.
    key.rsplit_once(':')
        .is_some_and(|(_, suffix)| matches!(suffix, "eval" | "func"))
}

fn field_may_display(field: &Field, key: &str, plugin: &Plugin) -> bool {
    !plugin_program_field(key)
        && field.directory.is_none()
        && field.options.is_empty()
        && !field.is_key_binding(key)
        && !plugin.evaluates(key)
        && !plugin.reads_as_token(key)
        && !plugin.reads_as_asset(key)
}

fn annotated_value(
    ex: &mut Extraction,
    file: &str,
    path: &mut Vec<Seg>,
    value: &Value,
    plugin: &Plugin,
    key: &str,
    field: &Field,
) {
    if !field_may_display(field, key, plugin)
        || (file == "plugins.js" && plugins_meta::reference_field(key))
    {
        return;
    }
    if field.kind == Kind::Untyped {
        if let Some(text) = value.as_str().filter(|_| plugin.direct_display(key)) {
            offer_plugin_text(ex, file, path, text, plugin, &field.kind, (key, field));
        }
    } else {
        typed_value(ex, file, path, value, plugin, &field.kind, (key, field));
    }
}

fn extract_plugins(ex: &mut Extraction, cfg: &ScanCfg) {
    cfg.prime_fonts(ex);
    for (i, (entry, plugin)) in cfg.plugins.iter().enumerate() {
        if !plugins_meta::enabled(entry) {
            continue;
        }
        let Some(params) = plugins_meta::parameters(entry) else {
            continue;
        };
        let reference_values = plugin
            .is_none()
            .then(|| plugins_meta::parameter_references(params, None));
        let mut path = vec![Seg::Idx(i), Seg::Key("parameters".into())];
        for (key, value) in params {
            // Match the historical counter's scope: letter-bearing values.
            if !value.as_str().is_some_and(has_letter) && !value.is_array() && !value.is_object() {
                continue;
            }
            path.push(Seg::Key(key.clone()));
            let before = ex.total();
            if let Some(plugin) = plugin.as_ref().filter(|p| p.meta.has_params) {
                if let Some(field) = plugin.meta.params.get(key) {
                    annotated_value(ex, "plugins.js", &mut path, value, plugin, key, field);
                }
                if ex.total() > before {
                    ex.plugin_params_typed_accepted += 1;
                } else {
                    ex.plugin_params_typed_refused += 1;
                }
            } else if let Some(text) = value.as_str().filter(|text| plugin_value_is_prose(text)) {
                if !plugin_program_field(key)
                    && !font_family_value(key, text, &ex.font_names)
                    && !plugins_meta::reference_field(key)
                    && !crate::jslex::ascii_identifier(text.trim())
                    && !crate::jslex::is_plugin_code(text.trim(), false)
                    && !reference_values
                        .as_ref()
                        .is_some_and(|keys| keys.contains(text.trim()))
                    && !Field::default().is_key_binding(key)
                    && !plugin.as_ref().is_some_and(|p| {
                        p.evaluates(key)
                            || p.reads_as_token(key)
                            || p.reads_as_asset(key)
                            || p.parameter_value_is_reference(text)
                    })
                {
                    ex.add_proven("plugins.js", &path, text);
                }
            }
            if ex.total() == before {
                ex.skipped_params += 1;
            }
            path.pop();
        }
    }
}

impl ScanCfg {
    fn scan_comment(
        &self,
        ex: &mut Extraction,
        list: &[Seg],
        file: &str,
        first: usize,
        items: &[Value],
    ) {
        let Some(lines) = data::comment_block(items, first) else {
            return;
        };
        let source = data::comment_signature(&lines);
        let header = lines[0];
        if self.display_headers.contains(header) {
            for (offset, payload) in lines.iter().copied().enumerate().skip(1) {
                let mut path = list.to_vec();
                path.extend([
                    Seg::Idx(first + offset),
                    Seg::Key("parameters".into()),
                    Seg::Idx(0),
                ]);
                if self
                    .sinks
                    .displays_comment(file, &path, &source, header, true)
                {
                    ex.add_proven(file, &path, payload);
                }
            }
            return;
        }
        for (line, comment) in lines.into_iter().enumerate() {
            for (index, (name, range)) in data::comment_tags(comment).enumerate() {
                let mut path = list.to_vec();
                path.extend([
                    Seg::Idx(first + line),
                    Seg::Key("parameters".into()),
                    Seg::Idx(0),
                    Seg::CommentTag(index, name.into()),
                ]);
                let documented = {
                    let cached = self
                        .comment_evidence
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(name)
                        .copied();
                    match cached {
                        Some(v) => v,
                        None => {
                            let mut mentions = self
                                .plugins
                                .iter()
                                .filter_map(|(_, plugin)| plugin.as_ref())
                                .filter(|plugin| plugin.source.contains(name));
                            let first = mentions.next();
                            let value = self.plugins.iter().any(|(_, plugin)| {
                                plugin.as_ref().is_some_and(|plugin| {
                                    !plugin.doc.broken && plugin.meta.comment_text.contains(name)
                                })
                            }) || (mentions.next().is_none()
                                && first.is_some_and(|plugin| {
                                    plugins_meta::comment_capture(
                                        &plugin.source,
                                        &plugin.doc,
                                        name,
                                        &self.sinks,
                                    )
                                }));
                            *self
                                .comment_evidence
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .entry(name.into())
                                .or_insert(value)
                        }
                    }
                };
                if self.sinks.displays_comment(
                    file,
                    &path,
                    &source,
                    name,
                    documented || self.variables.displays_comment(name),
                ) {
                    ex.add_proven(file, &path, &comment[range]);
                }
            }
        }
    }

    fn scan_plugin_command(
        &self,
        ex: &mut Extraction,
        list: &[Seg],
        file: &str,
        index: usize,
        code: i64,
        params: &[Value],
    ) {
        let mut path = list.to_vec();
        path.extend([Seg::Idx(index), Seg::Key("parameters".into())]);
        let before = ex.total();
        if code == 357 && (self.dispatch.named || self.dispatch.named_basename) {
            if let (Some(plugin), Some(command), Some(args)) = (
                params.first().and_then(Value::as_str),
                params.get(1).and_then(Value::as_str),
                params.get(3).and_then(Value::as_object),
            ) {
                let name = plugin.replace('\\', "/");
                let dispatch_name = |p: &str| p.rsplit('/').next().unwrap_or(p).to_owned();
                let name = if self.dispatch.named_basename {
                    dispatch_name(&name)
                } else {
                    name
                };
                let mut matches = self
                    .plugins
                    .iter()
                    .filter_map(|(_, p)| p.as_ref())
                    .filter(|p| {
                        if self.dispatch.named_basename {
                            dispatch_name(&p.name) == name
                        } else {
                            p.name == name
                        }
                    });
                if let Some(plugin) = matches.next().filter(|_| matches.next().is_none()) {
                    if let Some(meta) = plugin.meta.commands.get(command) {
                        path.push(Seg::Idx(3));
                        for (key, value) in args {
                            if let Some(field) = meta.args.get(key) {
                                path.push(Seg::Key(key.clone()));
                                if field.kind != Kind::Untyped {
                                    annotated_value(ex, file, &mut path, value, plugin, key, field);
                                } else if field_may_display(field, key, plugin)
                                    && plugin.displays_named(&name, command, key)
                                {
                                    if let Some(text) = value.as_str() {
                                        ex.add_proven(file, &path, text);
                                    }
                                }
                                path.pop();
                            }
                        }
                    }
                }
            }
        } else if code == 356 && self.dispatch.positional {
            if let Some(text) = params.first().and_then(Value::as_str) {
                let mut words = text.split(' ');
                let Some(name) = words.next() else { return };
                let matches = self.plugins.iter().filter_map(|(_, p)| {
                    let p = p.as_ref()?;
                    Some((p, p.meta.commands.get(name)?))
                });
                let mut matches = matches.peekable();
                if let Some((plugin, command)) = matches.next().filter(|_| matches.peek().is_none())
                {
                    path.push(Seg::Idx(0));
                    for (i, word) in words.enumerate() {
                        let Some(key) = command.order.get(i) else {
                            break;
                        };
                        let Some(field) = command.args.get(key) else {
                            continue;
                        };
                        // 356 is positional and the engine has no quoting.
                        if !matches!(
                            field.kind,
                            Kind::Text | Kind::Multiline | Kind::Note | Kind::Untyped
                        ) || !field_may_display(field, key, plugin)
                            || !plugin.displays_positional(name, i)
                        {
                            continue;
                        }
                        path.push(Seg::Word(i + 1));
                        ex.add_proven(file, &path, word);
                        path.pop();
                    }
                }
            }
        }
        ex.plugin_command_args += ex.total() - before;
    }

    fn scan_plugin_sources(&self, ex: &mut Extraction, game: &Game) {
        let js = layout::js_path(game, "");
        let Ok(entries) = std::fs::read_dir(js.join("plugins")) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        let mut visit = |plugin: &Plugin| {
            self.scan_one_plugin_source(ex, plugin);
        };
        for (_, plugin) in self.plugins.iter() {
            if let Some(plugin) = plugin.as_ref().filter(|p| p.name.contains('/')) {
                visit(plugin);
            }
        }
        for entry in entries {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|ty| ty.is_file())
                || path.extension().and_then(|e| e.to_str()) != Some("js")
            {
                continue;
            }
            let Some(name) = path.file_stem().and_then(|name| name.to_str()) else {
                continue;
            };
            if let Some(plugin) = self
                .plugins
                .iter()
                .filter_map(|(_, p)| p.as_deref())
                .find(|p| p.name == name)
            {
                visit(plugin);
            } else if let Some(plugin) = Plugin::load(&js, name) {
                visit(&plugin);
            }
        }
    }

    fn scan_one_plugin_source(&self, ex: &mut Extraction, plugin: &Plugin) {
        ex.note_code(
            &plugin.relfile,
            &[(plugin.source.as_str(), Vec::new())],
            self,
            ScriptMode::Allowlist,
            None,
            Some(&plugin.doc),
        );
    }
}

/// NW.js package display metadata and the index.html <title>.
fn extract_titles(ex: &mut Extraction, g: &Game) {
    for root in super::layout::WEB_ROOTS {
        let pj_rel = &if root.is_empty() {
            "package.json".to_owned()
        } else {
            format!("{root}/package.json")
        };
        let pj = g.path.join(pj_rel);
        let Ok(raw) = std::fs::read_to_string(&pj) else {
            continue;
        };
        let Ok(d) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        // NW.js uses package.name for application identity and profile lookup.
        for k in ["title", "description"] {
            if let Some(v) = d.get(k).and_then(|v| v.as_str()) {
                ex.add(pj_rel, &[Seg::Key(k.into())], v);
            }
        }
        // `window.title` is the desktop window's title until the page sets
        // its own.
        if let Some(v) = d["window"]["title"].as_str() {
            ex.add(
                pj_rel,
                &[Seg::Key("window".into()), Seg::Key("title".into())],
                v,
            );
        }
    }
    // The launch page's `<title>` is the window title until Scene_Boot sets
    // `document.title`; MV deployments keep that page in `www/`.
    for root in super::layout::WEB_ROOTS {
        let rel = html_title_file(root);
        let Ok(raw) = std::fs::read_to_string(g.path.join(&rel)) else {
            continue;
        };
        if let Some(pos) = raw.find("<title>") {
            let start = pos + "<title>".len();
            if let Some(end) = raw[start..].find("</title>") {
                let title = &raw[start..start + end];
                // A marker, not a writable path: the writer re-locates the tag
                // (byte offsets recorded here would be stale after any edit).
                let path = [Seg::Key(TITLE_MARKER.into())];
                ex.add(&rel, &path, title);
            }
        }
    }
}

/// The launch page of one web root, as the extraction names its file.
pub(crate) fn html_title_file(root: &str) -> String {
    if root.is_empty() {
        "index.html".to_owned()
    } else {
        format!("{root}/index.html")
    }
}

/// True for a launch page the extraction recorded a `<title>` from.
pub(crate) fn is_html_title_file(file: &str) -> bool {
    super::layout::WEB_ROOTS
        .iter()
        .any(|root| html_title_file(root) == file)
}

/// Marker path recorded for the index.html `<title>`.
pub const TITLE_MARKER: &str = "__title__";

#[cfg(test)]
mod tests;
