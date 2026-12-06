//! Text loaded through enabled plugin data-file loaders.

mod csv;
mod message;
mod shift_jis;

use super::{data, plugins_meta, scan::ScanCfg};
use crate::{
    cache::TranslationCache,
    detect::Game,
    extract::{Extraction, ScriptLit, Seg},
};
use anyhow::{ensure, Context, Result};
use csv::{Cell, Encoding, Quotes};
use message::Part;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path},
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Format {
    Extern {
        column: usize,
        names: bool,
        charset: String,
        lines: usize,
    },
    Usk,
    Generic,
}

struct Input {
    format: Format,
    plugins: BTreeSet<String>,
}

struct Table {
    encoding: Encoding,
    source: String,
    bytes: Vec<u8>,
    rows: Vec<Vec<Cell>>,
}

impl Table {
    fn read(game: &Game, file: &str, format: &Format) -> Result<Self> {
        let bytes = std::fs::read(checked_path(game, file)?)?;
        let (quotes, charset) = match format {
            Format::Extern { charset, .. } => (Quotes::Extern, charset.as_str()),
            _ => (Quotes::Doubled, "utf-8"),
        };
        let (encoding, source) = Encoding::decode(&bytes, charset)?;
        let rows = if file.ends_with(".csv") {
            csv::parse(&source, quotes)?
        } else {
            csv::text_lines(&source)
        };
        Ok(Self {
            encoding,
            source,
            bytes,
            rows,
        })
    }

    fn ids(&self) -> impl Iterator<Item = &str> {
        self.rows.iter().filter_map(|row| {
            let id = row.first()?.value.trim();
            (!id.is_empty()).then_some(id)
        })
    }
}

fn checked_path(game: &Game, file: &str) -> Result<std::path::PathBuf> {
    ensure!(
        !file.contains(['\\', ':', '\0'])
            && file.split('/').all(|c| !matches!(c, "" | "." | ".."))
            && Path::new(file)
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
        "invalid plugin data path"
    );
    let root = data_root(game)?;
    let path = root.join(file);
    ensure!(
        path.canonicalize()?.starts_with(&root),
        "plugin data path points outside data"
    );
    Ok(path)
}

fn data_root(game: &Game) -> Result<std::path::PathBuf> {
    let root = game.path.join(&game.data_base).canonicalize()?;
    ensure!(
        root.starts_with(game.path.canonicalize()?),
        "data directory points outside the game"
    );
    Ok(root)
}

pub(super) fn is_data_file(file: &str) -> bool {
    file.ends_with(".csv") || file.ends_with(".txt")
}

fn format_paths(plugin: &plugins_meta::Plugin, entry: &Value) -> Option<(Format, Vec<String>)> {
    let leaf = plugin.name.rsplit('/').next()?;
    let param = |key: &str| {
        plugins_meta::parameters(entry)
            .and_then(|fields| fields.get(key))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
    };
    if leaf == "ExternMessage"
        && plugin.source.contains("CsvImportor")
        && plugin.source.contains("ValueReferenceColumnIndex")
        && plugin.source.contains("loadCSVFile")
    {
        let paths =
            plugins_meta::selected_paths(param("Csv File Path").unwrap_or("ExternMessage.csv"));
        let format = Format::Extern {
            column: param("Default Reference Column Index")
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|&column| column != 0)
                .unwrap_or(1),
            names: param("Use Name Tag").unwrap_or("true") == "true",
            charset: param("Csv File Encode")
                .unwrap_or("shift_jis")
                .trim()
                .to_owned(),
            lines: param("Line Max")
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|&lines| lines != 0)
                .unwrap_or(4),
        };
        Some((format, paths))
    } else if leaf == "UskCsvLoader"
        && plugin.source.contains("parseUskCsv")
        && plugin.source.contains("fetch(url)")
        && plugin.source.contains("data/${fileName}.csv")
    {
        let paths = plugins_meta::selected_paths(param("csvFiles").unwrap_or_default())
            .into_iter()
            .map(|file| format!("{file}.csv"))
            .collect();
        Some((Format::Usk, paths))
    } else {
        None
    }
}

/// The files the extractor reads for the game's plugins, as it names them.
pub(super) fn loaded_files(game: &Game) -> BTreeSet<String> {
    discover(game, &super::scan::load_plugins(game))
        .into_keys()
        .collect()
}

fn discover(
    game: &Game,
    plugins: &[(Value, Option<std::sync::Arc<plugins_meta::Plugin>>)],
) -> BTreeMap<String, Input> {
    let mut inputs: BTreeMap<String, Input> = BTreeMap::new();
    for (entry, plugin) in plugins {
        let Some(plugin) = plugin else { continue };
        let typed = format_paths(plugin, entry);
        let mut paths: BTreeMap<_, _> = plugins_meta::data_paths(plugin, entry)
            .into_iter()
            .filter(|path| path != "*.csv" || !matches!(typed, Some((Format::Usk, _))))
            .flat_map(|path| expand_path(game, path))
            .map(|path| (path, Format::Generic))
            .collect();
        if let Some((format, files)) = typed {
            paths.extend(files.into_iter().map(|path| (path, format.clone())));
        }
        for (path, format) in paths {
            if !is_data_file(&path) {
                continue;
            }
            let input = inputs.entry(path).or_insert_with(|| Input {
                format: format.clone(),
                plugins: BTreeSet::new(),
            });
            if input.format != format {
                // Another consumer can read the same cell as a token.
                input.format = Format::Generic;
            }
            input.plugins.insert(plugin.name.clone());
        }
    }
    inputs
}

fn expand_path(game: &Game, path: String) -> Vec<String> {
    let (dir, pattern) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
    let Some((prefix, suffix)) = pattern.split_once('*') else {
        return vec![path];
    };
    let directory = if dir.is_empty() {
        data_root(game)
    } else {
        checked_path(game, dir)
    };
    let directory = match directory {
        Ok(path) => path,
        Err(error) => {
            eprintln!("  {path}: could not resolve loader pattern: {error:#}");
            return Vec::new();
        }
    };
    let mut files = Vec::new();
    match std::fs::read_dir(&directory) {
        Ok(entries) => {
            for entry in entries {
                match entry {
                    Ok(entry) => {
                        let name = entry.file_name();
                        if let Some(name) = name.to_str().filter(|name| {
                            name.strip_prefix(prefix)
                                .is_some_and(|rest| rest.ends_with(suffix))
                        }) {
                            files.push(if dir.is_empty() {
                                name.into()
                            } else {
                                format!("{dir}/{name}")
                            });
                        }
                    }
                    Err(error) => {
                        eprintln!("  {path}: could not read a loader directory entry: {error}")
                    }
                }
            }
        }
        Err(error) => eprintln!("  {path}: could not read loader directory: {error}"),
    }
    files
}

fn active_cell(row: &[Cell], column: usize) -> Option<(usize, &Cell)> {
    if row.first()?.value.trim().is_empty() {
        return None;
    }
    row.get(column)
        .filter(|cell| !cell.value.is_empty())
        .map(|cell| (column, cell))
        .or_else(|| row.get(1).map(|cell| (1, cell)))
}

fn plugin_entries(
    game: &Game,
) -> std::sync::Arc<Vec<(Value, Option<std::sync::Arc<plugins_meta::Plugin>>)>> {
    super::scan::load_plugins(game)
}

fn indices(path: &[Seg]) -> Option<(usize, usize, usize)> {
    let [Seg::Idx(row), Seg::Idx(column), Seg::Idx(line)] = path else {
        return None;
    };
    Some((*row, *column, *line))
}

pub(super) fn scan(
    game: &Game,
    cfg: &ScanCfg,
    ex: &mut Extraction<'_>,
    languages: Option<&(String, String)>,
) -> Vec<String> {
    let inputs = discover(game, &cfg.plugins);
    let mut observed = BTreeSet::new();
    if inputs
        .values()
        .any(|input| !matches!(input.format, Format::Extern { .. }))
    {
        if let Some((source, target)) = languages {
            match crate::observe::runtime_sightings(&game.path, source, target) {
                Ok(draws) => observed = draws,
                Err(error) => eprintln!("  Plugin data monitor evidence unavailable: {error:#}"),
            }
        }
    }
    let mut tables = BTreeMap::new();
    let mut ids = BTreeSet::new();
    let mut lookup = BTreeSet::new();
    for (file, input) in &inputs {
        match Table::read(game, file, &input.format) {
            Ok(table) => {
                if let Format::Extern { column, .. } = input.format {
                    ids.extend(table.ids().map(str::to_owned));
                    for (_, cell) in table.rows.iter().filter_map(|row| active_cell(row, column)) {
                        lookup.extend(message::logic_arguments(&cell.value));
                    }
                }
                tables.insert(file, table);
            }
            Err(error) => eprintln!("  {file} ({}): refused: {error:#}", labels(input)),
        }
    }
    let mut runtime = BTreeMap::<String, Vec<&String>>::new();
    let mut totals = BTreeMap::new();
    for (file, table) in &tables {
        let input = &inputs[*file];
        let mut stats = message::Stats::default();
        if let Format::Extern { column, names, .. } = input.format {
            ex.ordered_dialogue_files.insert((*file).clone());
            for (row_index, row) in table.rows.iter().enumerate() {
                let Some((column, cell)) = active_cell(row, column) else {
                    continue;
                };
                if lookup.contains(row[0].value.trim()) {
                    stats.logic_rows += 1;
                    continue;
                }
                let plan = message::parts(&cell.value, names, &ids, &mut stats);
                for part in &plan {
                    let path = |line| vec![Seg::Idx(row_index), Seg::Idx(column), Seg::Idx(line)];
                    match part {
                        Part::Text { line, range, .. } => {
                            let before = ex.locations.len();
                            ex.add_proven(file, &path(*line), &cell.value[range.clone()]);
                            stats.offered += ex.locations.len() - before;
                            stats.filtered += usize::from(ex.locations.len() == before);
                        }
                        Part::Script { first, lines, .. } => {
                            let lines: Vec<_> = lines
                                .iter()
                                .enumerate()
                                .map(|(i, span)| (&cell.value[span.clone()], path(first + i)))
                                .collect();
                            if !lines.is_empty() {
                                let before = ex.script_lits.len();
                                let refused = ex.script_refused;
                                ex.note_code(file, &lines, cfg, cfg.script_literals, None, None);
                                stats.script_offered += ex.script_lits.len() - before;
                                stats.script_refused += ex.script_refused - refused;
                            }
                        }
                    }
                }
            }
        } else {
            // The generic CSV loader can read values back as logic. A matching
            // draw proves display only at draw time, so use the runtime backstop.
            for row in &table.rows {
                let skip = usize::from(file.ends_with(".csv"));
                for cell in row.iter().skip(skip) {
                    let value = cell.value.trim();
                    if crate::rpgmaker::is_translatable(value) {
                        runtime.entry(value.to_owned()).or_default().push(file);
                    }
                }
            }
        }
        totals.insert(*file, stats);
    }
    let mut candidates = Vec::new();
    for (text, files) in runtime {
        if let [file] = files.as_slice() {
            if observed.contains(&text) {
                totals.get_mut(file).expect("scanned data file").offered += 1;
                candidates.push(text);
                continue;
            }
        }
        for file in files {
            totals.get_mut(file).expect("scanned data file").filtered += 1;
        }
    }
    for (file, stats) in totals {
        eprintln!("  {file} ({}): {stats}", labels(&inputs[file]));
    }
    candidates
}

fn labels(input: &Input) -> String {
    input.plugins.iter().cloned().collect::<Vec<_>>().join(", ")
}

pub(super) fn apply(
    game: &Game,
    wd: &Path,
    file: &str,
    locs: &[(&Vec<Seg>, String)],
    lits: &[&ScriptLit],
    cache: &TranslationCache,
    log: &mut dyn FnMut(&str),
) -> Result<(usize, usize, usize)> {
    let inputs = discover(game, &plugin_entries(game));
    let Some(Input {
        format: format @ Format::Extern { names, column, .. },
        ..
    }) = inputs.get(file)
    else {
        return Ok((0, locs.len(), 0));
    };
    let table = Table::read(game, file, format).with_context(|| format!("Reading {file}"))?;
    let mut ids = BTreeSet::new();
    let mut lookup = BTreeSet::new();
    for (path, input) in &inputs {
        if let Format::Extern { column, .. } = input.format {
            match Table::read(game, path, &input.format) {
                Ok(peer) => {
                    ids.extend(peer.ids().map(str::to_owned));
                    for (_, cell) in peer.rows.iter().filter_map(|row| active_cell(row, column)) {
                        lookup.extend(message::logic_arguments(&cell.value));
                    }
                }
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                        && std::fs::symlink_metadata(
                            game.path.join(&game.data_base).join(path),
                        )
                        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
                {
                    log(&format!("  {file}: peer message table {path} is missing"));
                }
                Err(error) => {
                    // An unreadable peer cannot establish whether a name is also a key.
                    log(&format!(
                        "  {file}: refused: could not check peer message IDs in {path}: {error:#}"
                    ));
                    return Ok((0, locs.len() + lits.len(), 0));
                }
            }
        }
    }
    let mut replacements = Vec::new();
    let mut applied = 0;
    let mut refused = 0;
    let mut scripts = 0;
    let mut cells = Vec::new();
    let mut texts = BTreeMap::new();
    for (path, original) in locs {
        if let Some((row, col, line)) = indices(path) {
            texts.insert((row, col, line), (*path, original));
        }
    }
    let mut literals = BTreeMap::<_, Vec<_>>::new();
    for &lit in lits {
        if let Some(key) = indices(&lit.path) {
            literals.entry(key).or_default().push(lit);
        }
    }
    for (row_index, row) in table.rows.iter().enumerate() {
        let Some((col, cell)) = active_cell(row, *column) else {
            continue;
        };
        if lookup.contains(row[0].value.trim()) {
            continue;
        }
        let mut edits = Vec::new();
        let mut cell_texts = 0;
        let mut cell_scripts = 0;
        for part in message::parts(&cell.value, *names, &ids, &mut message::Stats::default()) {
            match part {
                Part::Text {
                    line, range, name, ..
                } => {
                    let Some((path, original)) = texts.remove(&(row_index, col, line)) else {
                        continue;
                    };
                    let Some(tr) = cache.get_at(file, path, None, original) else {
                        continue;
                    };
                    if tr == original {
                        continue;
                    }
                    let patched = data::keep_layout(original, tr);
                    if cell.value[range.clone()] == *original
                        && message::safe_replacement(original, &patched, name, &ids)
                        && table.encoding.encode(&patched).is_ok()
                    {
                        edits.push((range, patched));
                        cell_texts += 1;
                    } else {
                        refused += 1;
                    }
                }
                Part::Script { first, lines, .. } => {
                    let mut patches = Vec::new();
                    let parts: Vec<_> = lines
                        .iter()
                        .enumerate()
                        .map(|(i, range)| {
                            patches.extend(
                                literals
                                    .remove(&(row_index, col, first + i))
                                    .into_iter()
                                    .flatten()
                                    .map(|lit| (i, lit)),
                            );
                            &cell.value[range.clone()]
                        })
                        .collect();
                    if patches.is_empty() {
                        continue;
                    }
                    match data::rewrite_code(&parts, &patches, cache, true) {
                        Ok(Some((patched, count)))
                            if patched
                                .iter()
                                .all(|line| table.encoding.encode(line).is_ok()) =>
                        {
                            edits.extend(
                                lines
                                    .into_iter()
                                    .zip(patched)
                                    .filter(|(range, after)| cell.value[range.clone()] != *after),
                            );
                            cell_scripts += count;
                        }
                        Ok(None) => {}
                        Ok(Some(_)) => refused += patches.len(),
                        Err(reason) => {
                            refused += patches.len();
                            log(&format!("  {file}: refused script CSV block: {reason}"));
                        }
                    }
                }
            }
        }
        if edits.is_empty() {
            continue;
        }
        edits.sort_by_key(|(range, _)| range.start);
        let mut value = cell.value.clone();
        let raw = &table.source[cell.span.clone()];
        let mut candidate = raw.to_owned();
        for (range, text) in edits.iter().rev() {
            value.replace_range(range.clone(), text);
            let span = cell.raw(range.clone());
            candidate.replace_range(
                span.start - cell.span.start..span.end - cell.span.start,
                text,
            );
        }
        let needs_quotes = !cell.quoted && !matches_extern_cell(&candidate, &value);
        if needs_quotes {
            candidate = format!("\"{candidate}\"");
        }
        if !matches_extern_cell(&candidate, &value) {
            refused += cell_texts + cell_scripts;
            continue;
        }
        cells.push(data::TextCell {
            row: row_index,
            col,
            span: cell.span.clone(),
            bytes: table.encoding.byte_offset(&table.source, cell.span.start)
                ..table.encoding.byte_offset(&table.source, cell.span.end),
            value: cell.value.clone(),
            translated: value.clone(),
            raw: table.encoding.encode(&candidate)?,
            to: candidate.clone(),
        });
        if needs_quotes {
            replacements.push((cell.span.start..cell.span.start, "\"".into()));
        }
        replacements.extend(
            edits
                .into_iter()
                .map(|(range, text)| (cell.raw(range), text)),
        );
        if needs_quotes {
            replacements.push((cell.span.end..cell.span.end, "\"".into()));
        }
        applied += cell_texts;
        scripts += cell_scripts;
    }
    refused += texts.len() + literals.values().map(Vec::len).sum::<usize>();
    if replacements.is_empty() {
        return Ok((0, refused, 0));
    }
    let bytes = csv::patch(&table.source, &table.bytes, &table.encoding, replacements)?;
    // Load-time mode: the copy keeps the original file, and the edited
    // cells become `cell` operations in the translation file.
    let charset = table.encoding.charset();
    let Table {
        source,
        bytes: original,
        ..
    } = table;
    let kept = data::capture(|files| {
        files.texts.insert(
            file.to_owned(),
            data::TextCapture {
                source,
                original,
                bytes: bytes.clone(),
                charset,
                cells,
            },
        );
    });
    if kept {
        return Ok((applied, refused, scripts));
    }
    let rel = format!("{}/{file}", game.data_base);
    if std::fs::read(wd.join(&rel))? == bytes {
        return Ok((0, refused, 0));
    }
    data::write_bytes(wd, &rel, &bytes)?;
    Ok((applied, refused, scripts))
}

fn matches_extern_cell(raw: &str, expected: &str) -> bool {
    csv::parse(raw, Quotes::Extern).is_ok_and(|rows| {
        matches!(rows.as_slice(), [row] if matches!(row.as_slice(), [cell] if cell.value == expected))
    })
}

pub(super) struct Scene {
    pub speaker: message::Speaker,
    pub name: bool,
    pub page: usize,
}

pub(super) type Scenes = BTreeMap<String, BTreeMap<(usize, usize, usize), Scene>>;

pub(super) fn scenes(game: &Game) -> Scenes {
    let inputs = discover(game, &plugin_entries(game));
    let mut tables = Vec::new();
    let mut ids = BTreeSet::new();
    for (file, input) in inputs {
        if let Format::Extern {
            column,
            names,
            lines,
            ..
        } = &input.format
        {
            // Match the scanner: unreadable tables contribute no locations.
            if let Ok(table) = Table::read(game, &file, &input.format) {
                ids.extend(table.ids().map(str::to_owned));
                tables.push((file, table, *column, *names, *lines));
            }
        }
    }
    tables
        .into_iter()
        .map(|(file, table, column, names, lines)| {
            (file, table_scenes(table, column, names, lines, &ids))
        })
        .collect()
}

fn table_scenes(
    table: Table,
    column: usize,
    names: bool,
    lines: usize,
    ids: &BTreeSet<String>,
) -> BTreeMap<(usize, usize, usize), Scene> {
    let mut result = BTreeMap::new();
    for (row_index, row) in table.rows.iter().enumerate() {
        let Some((col, cell)) = active_cell(row, column) else {
            continue;
        };
        let mut previous = 0;
        let mut page = 0;
        let mut used = 0;
        for part in message::parts(&cell.value, names, ids, &mut message::Stats::default()) {
            let (line, name, speaker, boundary) = part.context();
            if boundary != previous || used >= lines {
                page += 1;
                used = 0;
                previous = boundary;
            }
            let span = match &part {
                Part::Script { lines, .. } => lines.len(),
                Part::Text { .. } => 1,
            };
            for offset in 0..span {
                result.insert(
                    (row_index, col, line + offset),
                    Scene {
                        speaker: speaker.clone(),
                        name,
                        page,
                    },
                );
            }
            if !name && matches!(part, Part::Text { .. }) {
                used += 1;
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn discovers_loader_paths_and_typed_parameters_only() {
        let plugin = plugins_meta::Plugin::fixture(
            r#"/*:
             * @param Tables
             * @type file[]
             * @dir data/tables
             */
            const url = "data/nested/notes.txt";
            const request = new XMLHttpRequest();
            request.open("GET", url);
            fs.readFileSync("data/direct.csv", "utf8");
            DataManager.loadDataFile("$table", "events/extra.csv");
            fetch(`data/scenes/chapter-${slot}.csv`);
            const expected = "data/unused.csv";
            // fetch("data/comment.csv")
            "#,
        );
        let entry = json!({"parameters": {"Tables":"[\"first.csv\",\"second.txt\"]"}});
        assert_eq!(
            plugins_meta::data_paths(&plugin, &entry),
            [
                "nested/notes.txt",
                "direct.csv",
                "events/extra.csv",
                "tables/first.csv",
                "tables/second.txt",
                "scenes/chapter-*.csv"
            ]
            .into_iter()
            .map(str::to_owned)
            .collect()
        );
    }

    #[test]
    fn extension_csv_quote_semantics_and_column_fallback() {
        let text = "\u{feff}row,\"first, \"\"quoted\"\"\",\"third\r\nline\",\r\nother,,\r\n";
        let standard = csv::parse(text, Quotes::Doubled).unwrap();
        let external = csv::parse(text, Quotes::Extern).unwrap();
        assert_eq!(standard[0][1].value, "first, \"quoted\"");
        assert_eq!(external[0][1].value, "first, \"\"quoted\"\"");
        assert_eq!(
            active_cell(&external[0], 2).unwrap().1.value,
            "third\r\nline"
        );
        assert_eq!(active_cell(&external[0], 3).unwrap().0, 1);
        assert_eq!(active_cell(&external[0], 100).unwrap().0, 1);
        assert_eq!(active_cell(&external[1], 2).unwrap().1.value, "");
        let target = &standard[0][1];
        assert_eq!(&text[target.raw(7..8)], "\"\"");
        assert!(csv::parse("row,\"unfinished", Quotes::Doubled).is_err());
    }

    #[test]
    fn legacy_encoding_preserves_original_duplicate_byte_sequences() {
        // Windows-31J maps both FA40 and EEEF to U+2170.
        let bytes = b"row,\xfa\x40\r\nother,old\r\n";
        let (encoding, text) = Encoding::decode(bytes, "shift_jis").unwrap();
        assert_eq!(text, "row,ⅰ\r\nother,old\r\n");
        let start = text.find("old").unwrap();
        let output = csv::patch(
            &text,
            bytes,
            &encoding,
            vec![(start..start + 3, "灯火".into())],
        )
        .unwrap();
        assert!(output.starts_with(b"row,\xfa\x40\r\n"));
        assert_eq!(
            Encoding::decode(&output, "shift_jis").unwrap().1,
            "row,ⅰ\r\nother,灯火\r\n"
        );
        assert!(encoding.encode("🕯").is_err());
    }

    #[test]
    fn refuses_changes_that_could_expand_a_message_or_speaker_argument() {
        let ids = BTreeSet::from(["StateKey".into()]);
        for bad in [
            "New\n:script",
            "Wait\u{c}now",
            ":fadeout",
            "StateKey",
            "Ending \\",
        ] {
            assert!(!message::safe_replacement("A message", bad, false, &ids));
        }
        for bad in ["Mira, face", "Mira]", "<Mira>"] {
            assert!(!message::safe_replacement("A speaker", bad, true, &ids));
        }
        assert!(message::safe_replacement(
            "A message",
            "Please wait, Mira.",
            false,
            &ids
        ));
        assert!(message::safe_replacement(
            r"Lady \P[1]",
            r"Captain \P[1]",
            true,
            &ids
        ));
    }
}
