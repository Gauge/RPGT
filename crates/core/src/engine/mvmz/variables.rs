//! Whole-game evidence for strings stored in MV/MZ Game_Variables.
//! A read that can affect game state vetoes display uses of the same ID.
use super::{data, layout, plugins_meta};
use crate::detect::Game;
use crate::jslex::{self, Doc, Token};
use crate::sinks::{self, Sinks, Verdict};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

const VARIABLE: &str = "$gameVariables";

#[derive(Default)]
pub(super) struct Evidence {
    display: BTreeSet<i64>,
    refused: BTreeSet<i64>,
    numeric_ranges: Vec<(i64, i64)>,
    aliases: BTreeMap<String, Access>,
    opaque: bool,
    comment_tags: BTreeSet<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Write,
}

struct Call {
    access: Access,
    name: String,
    start: usize,
    open: usize,
    end: usize,
    args: Vec<Range<usize>>,
}

pub(super) struct VariableWrite {
    pub name: String,
    pub allowed: bool,
    pub offered: BTreeSet<usize>,
    pub denied: BTreeSet<usize>,
}

fn split_args(tokens: &[Token<'_>], open: usize) -> Option<(usize, Vec<Range<usize>>)> {
    let mut depth = 0usize;
    let mut start = open + 1;
    let mut args = Vec::new();
    for (i, token) in tokens.iter().enumerate().skip(start) {
        match token.text {
            ")" if depth == 0 => {
                if start < i || !args.is_empty() {
                    args.push(start..i);
                }
                return Some((i, args));
            }
            "," if depth == 0 => {
                args.push(start..i);
                start = i + 1;
            }
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    None
}

/// A decimal ID or the finite union of two conditional branches. The
/// condition itself is separately inspected for variable accesses.
fn id_set(tokens: &[Token<'_>]) -> Option<BTreeSet<i64>> {
    if let [token] = tokens {
        let id: i64 = token.text.parse().ok()?;
        return (id > 0 && id.to_string() == token.text).then_some(BTreeSet::from([id]));
    }
    let mut depth = 0usize;
    let mut branches = 0usize;
    let mut question = None;
    for (i, token) in tokens.iter().enumerate() {
        match token.text {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth = depth.checked_sub(1)?,
            "," | "=" | "=>" if depth == 0 => return None,
            "?" if depth == 0 => {
                question.get_or_insert(i);
                branches += 1;
            }
            ":" if depth == 0 && branches > 0 => {
                branches -= 1;
                if branches == 0 {
                    let mut ids = id_set(&tokens[question? + 1..i])?;
                    ids.extend(id_set(&tokens[i + 1..])?);
                    return Some(ids);
                }
            }
            _ => {}
        }
    }
    None
}

fn ids(tokens: &[Token<'_>], arg: Range<usize>) -> Option<BTreeSet<i64>> {
    let value = &tokens[arg];
    id_set(value)
        .or_else(|| table_ids(tokens, value))
        .or_else(|| {
            let [identifier] = value else { return None };
            let mut references = tokens.windows(4).enumerate().filter(|(_, words)| {
                words[0].text == "const" && words[1].text == identifier.text && words[2].text == "="
            });
            let (at, _) = references.next()?;
            if references.next().is_some()
                || !in_scope(tokens, at, identifier.start)
                || tokens.iter().filter(|t| t.text == identifier.text).count() != 2
            {
                return None;
            }
            let end = tokens[at + 3..].iter().position(|t| t.text == ";")? + at + 3;
            id_set(&tokens[at + 3..end])
        })
}

fn in_scope(tokens: &[Token<'_>], declaration: usize, use_at: usize) -> bool {
    let mut blocks = Vec::new();
    for token in &tokens[..declaration] {
        match token.text {
            "{" => blocks.push(token.start),
            "}" => {
                blocks.pop();
            }
            _ => (),
        }
    }
    let Some(&block) = blocks.last() else {
        return tokens[declaration].start < use_at;
    };
    let mut depth = 1;
    for token in &tokens[declaration..] {
        match token.text {
            "{" => depth += 1,
            "}" => depth -= 1,
            _ => (),
        }
        if token.start >= use_at {
            return depth > 0 && block < use_at && tokens[declaration].start < use_at;
        }
        if depth == 0 {
            return false;
        }
    }
    false
}

/// A for-of loop can name a fixed set of IDs from an unaliased table of
/// numeric records. No properties may be reassigned or passed by reference.
fn table_ids(tokens: &[Token<'_>], value: &[Token<'_>]) -> Option<BTreeSet<i64>> {
    let [row, dot, field] = value else {
        return None;
    };
    if dot.text != "." {
        return None;
    }
    let (loop_at, header) = tokens.windows(8).enumerate().find(|(_, t)| {
        t[0].text == "for"
            && t[1].text == "("
            && t[2].text == "const"
            && t[3].text == row.text
            && t[4].text == "of"
            && t[6].text == ")"
            && t[7].text == "{"
    })?;
    let table = header[5].text;
    let start = loop_at + 7;
    let mut depth = 0usize;
    let end = (start..tokens.len()).find(|&i| match tokens[i].text {
        "{" => {
            depth += 1;
            false
        }
        "}" => {
            depth -= 1;
            depth == 0
        }
        _ => false,
    })?;
    if !(tokens[start].start < row.start && row.start < tokens[end].end) {
        return None;
    }
    for (i, token) in tokens
        .iter()
        .enumerate()
        .filter(|(_, t)| t.text == row.text)
    {
        if i == loop_at + 3 {
            continue;
        }
        let tail = tokens.get(i + 1..i + 4)?;
        if i <= start
            || i >= end
            || tail[0].text != "."
            || !jslex::ascii_identifier(tail[1].text)
            || !matches!(
                tail[2].text,
                "," | ")" | ";" | "]" | ":" | "?" | "+" | "-" | "===" | "!=="
            )
            || i > 0 && matches!(tokens[i - 1].text, "." | "++" | "--" | "delete")
            || !jslex::ascii_identifier(token.text)
        {
            return None;
        }
    }
    let (declaration, _) = tokens.windows(4).enumerate().find(|(_, t)| {
        matches!(t[0].text, "const" | "let" | "var")
            && t[1].text == table
            && t[2].text == "="
            && t[3].text == "["
    })?;
    if tokens.iter().filter(|t| t.text == table).count() != 2
        || !in_scope(tokens, declaration, tokens[loop_at].start)
    {
        return None;
    }
    let stop = tokens[declaration + 4..]
        .iter()
        .position(|token| token.text == "]")?
        + declaration
        + 4;
    if tokens.get(stop + 1)?.text != ";" || stop >= loop_at {
        return None;
    }
    let mut entries = tokens[declaration + 4..stop].iter().peekable();
    let mut ids = BTreeSet::new();
    while let Some(start) = entries.next() {
        if start.text != "{" {
            return None;
        }
        let mut fields = BTreeMap::new();
        loop {
            let key = entries.next()?.text;
            if key == "}" {
                break;
            }
            if !jslex::ascii_identifier(key) || entries.next()?.text != ":" {
                return None;
            }
            let spelling = entries.next()?.text;
            let value: i64 = spelling.parse().ok()?;
            if value.to_string() != spelling || fields.insert(key, value).is_some() {
                return None;
            }
            match entries.next()?.text {
                "}" => break,
                "," => (),
                _ => return None,
            }
        }
        let id = *fields.get(field.text)?;
        if id <= 0 {
            return None;
        }
        ids.insert(id);
        if entries.peek().is_some() && entries.next()?.text != "," {
            return None;
        }
    }
    (!ids.is_empty()).then_some(ids)
}

fn text_expression(tokens: &[Token<'_>]) -> bool {
    !tokens.is_empty()
        && tokens.iter().enumerate().all(|(i, token)| {
            if i % 2 == 1 {
                token.text == "+"
            } else {
                token.literal.is_some_and(|_| !token.text.starts_with('`'))
                    || jslex::ascii_identifier(token.text)
                    || token.text.parse::<i64>().is_ok()
            }
        })
        && tokens.len() % 2 == 1
        && tokens.iter().any(|token| token.literal.is_some())
}

fn string_storage(tokens: &[Token<'_>], expression: &[Token<'_>]) -> bool {
    if text_expression(expression) {
        return true;
    }
    // Only read a local's type from a simple binding and its assignments.
    // An ambiguous write, increment, declaration or property name refuses it.
    let [binding] = expression else { return false };
    if !jslex::ascii_identifier(binding.text) {
        return false;
    }
    if tokens.iter().enumerate().any(|(i, token)| {
        token.text == "("
            && split_args(tokens, i).is_some_and(|(end, args)| {
                matches!(
                    tokens.get(end + 1).map(|token| token.text),
                    Some("{" | "=>")
                ) && args.iter().any(|arg| {
                    tokens[arg.clone()]
                        .iter()
                        .any(|token| token.text == binding.text)
                }) && !i.checked_sub(1).is_some_and(|prev| {
                    matches!(tokens[prev].text, "if" | "while" | "switch" | "for")
                })
            })
    }) {
        return false;
    }
    let mut declaration = None;
    for (i, token) in tokens.iter().enumerate() {
        if token.text != binding.text {
            continue;
        }
        let before = i.checked_sub(1).map_or("", |i| tokens[i].text);
        let after = tokens.get(i + 1).map_or("", |t| t.text);
        if matches!(before, "let" | "var" | "const") {
            if declaration.is_some() || after != "=" {
                return false;
            }
            declaration = Some(i - 1);
        }
        if declaration.is_none_or(|at| !in_scope(tokens, at, token.start)) {
            return false;
        }
        if matches!(after, "=" | "+=") {
            if !(matches!(
                before,
                "let" | "var" | "const" | ";" | "{" | "}" | ")" | "else"
            )) {
                return false;
            }
            let end = tokens[i + 2..]
                .iter()
                .position(|t| matches!(t.text, ";" | "}"))
                .map_or(tokens.len(), |n| i + 2 + n);
            if !text_expression(&tokens[i + 2..end]) {
                return false;
            }
        } else if token.start != binding.start {
            let copy_operand =
                matches!(before, "+" | "=") || matches!(after, "+" | ";" | ")" | ",");
            if !copy_operand || matches!(before, "++" | "--" | ".") {
                return false;
            }
        }
    }
    declaration.is_some()
}

fn calls(tokens: &[Token<'_>], aliases: &BTreeMap<String, Access>) -> Vec<Call> {
    let mut out = Vec::new();
    for (start, group) in tokens.windows(4).enumerate() {
        let [object, dot, method, open] = group else {
            continue;
        };
        if dot.text != "."
            || open.text != "("
            || (start > 0 && matches!(tokens[start - 1].text, "." | "?."))
        {
            continue;
        }
        let name = format!("{}.{}", object.text, method.text);
        let access = match (object.text, method.text) {
            (VARIABLE, "value") => Some(Access::Read),
            (VARIABLE, "setValue") => Some(Access::Write),
            _ => aliases.get(&name).copied(),
        };
        if let Some(access) = access {
            if let Some((end, args)) = split_args(tokens, start + 3) {
                out.push(Call {
                    access,
                    name,
                    start,
                    open: start + 3,
                    end,
                    args,
                });
            }
        }
    }
    out
}

/// One expression can only use a variable as display text if the existing
/// sink proof accepts it as a synthetic local. This also follows local copies.
fn read_displays(source: &str, start: usize, end: usize, sinks: &Sinks) -> bool {
    const NAME: &str = "__rpgmrt_variable_input";
    if source.contains(NAME) {
        return false;
    }
    let replaced = format!(
        "const {NAME} = 'input';\n{}{NAME}{}",
        &source[..start],
        &source[end..]
    );
    let doc = jslex::lex(&replaced);
    sinks::local_display(&replaced, &doc, sinks)[0].0 == Verdict::Display
}

struct Inputs {
    scripts: Vec<String>,
}

impl Evidence {
    pub(super) fn load(
        game: &Game,
        plugins: &[(Value, Option<std::sync::Arc<plugins_meta::Plugin>>)],
        sinks: &Sinks,
    ) -> anyhow::Result<Self> {
        let mut evidence = Self::default();
        let mut input = Inputs {
            scripts: Vec::new(),
        };
        for file in layout::data_files(game) {
            let stock = super::formatspec::database_display(&file, &[]).is_some()
                || super::formatspec::map_display(&file, &[]).is_some()
                || super::formatspec::system_display(&file, &[]).is_some();
            match data::load_data_file_shared(&layout::data_path(game, &file)) {
                Ok(cached) => evidence.walk(&cached.value, game.engine.as_str(), stock, &mut input),
                Err(_) => evidence.opaque = true,
            }
        }
        let mut sources = Vec::new();
        for (entry, plugin) in plugins {
            if let Some(plugin) = plugin {
                sources.push((&plugin.source, &plugin.doc));
            } else if plugins_meta::enabled(entry) {
                evidence.opaque = true;
            }
            if let Some(params) = plugins_meta::parameters(entry) {
                let value = Value::Object(params.clone());
                evidence.walk(&value, game.engine.as_str(), false, &mut input);
            }
        }
        // Preserve the manual popup policy for games that opt into it, but
        // a known numeric use is still a veto.
        if evidence.display.is_empty()
            && !sinks.has_display_variables()
            && !sources.iter().any(|(code, _)| code.contains(VARIABLE))
            && !input.scripts.iter().any(|code| code.contains(VARIABLE))
        {
            return Ok(evidence);
        }
        let mut definitions = BTreeMap::new();
        for (source, doc) in &sources {
            for (name, access, start, end) in wrappers(source, doc) {
                let key = name.clone();
                if evidence.aliases.insert(name, access).is_some() {
                    evidence.opaque = true;
                }
                definitions.insert((source.as_ptr(), key), start..end);
            }
        }
        // This proof depends on the stock parser's mapping from note
        // delimiters to metadata values.
        let stock_metadata = !sources.iter().any(|(source, doc)| {
            source.contains("extractMetadata")
                && doc
                    .tokens(source)
                    .windows(2)
                    .any(|pair| pair[0].text == "extractMetadata" && pair[1].text == "=")
        });
        let mut metadata = Vec::new();
        for (source, doc) in &sources {
            let mut code = (*source).clone();
            for ((ptr, _), range) in &definitions {
                if *ptr == source.as_ptr() {
                    code.replace_range(range.clone(), &" ".repeat(range.len()));
                }
            }
            let tags = stock_metadata
                .then(|| metadata_reads(source, doc))
                .into_iter()
                .flatten()
                .filter(|(tag, _)| {
                    sources
                        .iter()
                        .filter(|(other, _)| other.contains(tag))
                        .count()
                        == 1
                })
                .collect::<Vec<_>>();
            let mut bindings = Vec::new();
            for (tag, span) in tags.into_iter().rev() {
                let value = format!("'__rpgmrt_comment_value_{}'", span.start);
                code.replace_range(span, &value);
                bindings.push((tag, value));
            }
            if code == **source {
                evidence.inspect(source, doc, sinks);
            } else {
                let doc = jslex::lex(&code);
                evidence.inspect(&code, &doc, sinks);
                if !bindings.is_empty() {
                    metadata.push((code, doc, bindings));
                }
            }
        }
        for code in input.scripts {
            if evidence.may_access(&code) {
                evidence.inspect(&code, &jslex::lex(&code), sinks);
            }
        }
        for (code, doc, bindings) in metadata {
            let writes = evidence.writes(&code, &doc, sinks);
            let only_writes = Sinks::default();
            let flow = sinks::local_display_with(&code, &doc, &only_writes, |open, arg| {
                writes.get(&open).map(|write| arg == 1 && write.allowed)
            });
            for (tag, value) in bindings {
                if doc.lits.iter().enumerate().any(|(i, lit)| {
                    code[lit.start - 1..=lit.end] == value
                        && (flow[i].0 == Verdict::Display
                            || writes.values().any(|call| call.offered.contains(&i)))
                }) {
                    evidence.comment_tags.insert(tag);
                }
            }
        }
        Ok(evidence)
    }

    pub(super) fn displays(&self, id: i64) -> bool {
        self.display.contains(&id) && !self.opaque && !self.refuses(id)
    }

    pub(super) fn displays_comment(&self, tag: &str) -> bool {
        self.comment_tags.contains(tag)
    }

    pub(super) fn refuses(&self, id: i64) -> bool {
        self.refused.contains(&id)
            || self
                .numeric_ranges
                .iter()
                .any(|&(a, b)| (a..=b).contains(&id))
    }

    fn may_access(&self, source: &str) -> bool {
        source.contains(VARIABLE)
            || source.contains("Game_Variables.prototype")
            || self.aliases.keys().any(|name| {
                name.split_once('.')
                    .is_some_and(|(receiver, _)| source.contains(receiver))
            })
    }

    fn inspect(&mut self, source: &str, doc: &Doc, sinks: &Sinks) {
        if !self.may_access(source) {
            return;
        }
        let tokens = doc.tokens(source);
        let accesses = calls(&tokens, &self.aliases);
        if doc.broken
            || source.contains("Game_Variables.prototype")
            || doc.lits.iter().any(|lit| lit.value.contains(VARIABLE))
        {
            self.opaque = true;
        }
        let alias_objects: BTreeSet<_> = self
            .aliases
            .keys()
            .filter_map(|name| name.split_once('.').map(|(object, _)| object))
            .collect();
        for (i, token) in tokens.iter().enumerate() {
            if alias_objects.contains(token.text) {
                let declared_object = i > 0
                    && matches!(tokens[i - 1].text, "var" | "let" | "const")
                    && tokens.get(i + 1..i + 4).is_some_and(|tail| {
                        tail[0].text == "=" && tail[1].text == "{" && tail[2].text == "}"
                    });
                let member = tokens.get(i + 1).is_some_and(|next| next.text == ".")
                    && (i == 0 || !matches!(tokens[i - 1].text, "." | "?."));
                if !declared_object && !member {
                    self.opaque = true;
                }
            }
            let dotted = tokens
                .get(i + 1..i + 3)
                .filter(|pair| pair[0].text == ".")
                .map(|pair| format!("{}.{}", token.text, pair[1].text));
            if (token.text == VARIABLE
                || dotted.is_some_and(|name| self.aliases.contains_key(&name)))
                && !accesses.iter().any(|call| call.start == i)
            {
                self.opaque = true;
            }
        }
        for call in accesses {
            let Some(first) = call.args.first() else {
                self.opaque = true;
                continue;
            };
            let value_ids = ids(&tokens, first.clone());
            let safe = match call.access {
                Access::Read => {
                    call.args.len() == 1
                        && read_displays(
                            source,
                            tokens[call.start].start,
                            tokens[call.end].end,
                            sinks,
                        )
                }
                Access::Write => {
                    call.args.len() == 2 && string_storage(&tokens, &tokens[call.args[1].clone()])
                }
            };
            match (safe, value_ids, call.access) {
                (true, Some(ids), Access::Read) => self.display.extend(ids),
                (false, Some(ids), _) => self.refused.extend(ids),
                (false, None, _) => self.opaque = true,
                _ => (),
            }
        }
    }

    pub(super) fn writes(
        &self,
        source: &str,
        doc: &Doc,
        sinks: &Sinks,
    ) -> BTreeMap<usize, VariableWrite> {
        let mut out = BTreeMap::new();
        if doc.broken || !self.may_access(source) {
            return out;
        }
        let tokens = doc.tokens(source);
        for call in calls(&tokens, &self.aliases) {
            if call.access != Access::Write {
                continue;
            }
            let name = sinks::normalize(&call.name);
            let allowed = !self.opaque
                && !sinks.denies(&name)
                && !doc.lits.iter().any(|lit| lit.substitution)
                && call.args.len() == 2
                && ids(&tokens, call.args[0].clone())
                    .is_some_and(|ids| ids.iter().all(|id| self.displays(*id)))
                && string_storage(&tokens, &tokens[call.args[1].clone()]);
            let offered = if allowed && text_expression(&tokens[call.args[1].clone()]) {
                tokens[call.args[1].clone()]
                    .iter()
                    .filter_map(|token| token.literal)
                    .collect()
            } else {
                BTreeSet::new()
            };
            let denied = tokens[call.open + 1..call.end]
                .iter()
                .filter_map(|token| token.literal)
                .filter(|idx| !offered.contains(idx))
                .collect();
            out.insert(
                tokens[call.open].start,
                VariableWrite {
                    name,
                    allowed,
                    offered,
                    denied,
                },
            );
        }
        out
    }

    fn walk(&mut self, value: &Value, engine: &str, stock: bool, input: &mut Inputs) {
        if stock && super::scan::is_command_list(value) {
            self.commands(value.as_array().expect("command list"), engine, input);
            return;
        }
        match value {
            Value::Array(items) => {
                for element in items {
                    self.walk(element, engine, stock, input);
                }
            }
            Value::Object(obj) => {
                if stock && value["variableValid"] == true {
                    if let Some(id) = value["variableId"].as_i64() {
                        self.refused.insert(id);
                    }
                }
                for value in obj.values() {
                    self.walk(value, engine, stock, input);
                }
            }
            Value::String(source) => {
                self.codes(source, false);
                // Plugin parameters and database notes can embed code.
                if source.contains(VARIABLE) || source.contains('.') {
                    input.scripts.push(source.clone());
                }
            }
            _ => (),
        }
    }

    fn codes(&mut self, source: &str, display: bool) {
        static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"(?i)\\\\|\\v\[(\d+)\]").expect("static variable escape pattern")
        });
        let ids = RE
            .captures_iter(source)
            .filter_map(|capture| capture.get(1)?.as_str().parse::<i64>().ok());
        if display {
            self.display.extend(ids);
        } else {
            self.refused.extend(ids);
        }
    }

    fn commands(&mut self, list: &[Value], engine: &str, input: &mut Inputs) {
        let mut commands = list.iter().peekable();
        while let Some(command) = commands.next() {
            let code = command["code"].as_i64().unwrap_or_default();
            let params = command["parameters"]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            let int = |index: usize| params.get(index).and_then(Value::as_i64);
            let is = |index, expected| int(index) == Some(expected);
            let mut numeric = Vec::new();
            // These layouts are read from Game_Interpreter.commandNNN in MV
            // 1.6.1 and MZ. Destination values and range operands are numeric.
            match code {
                111 if is(0, 1) => {
                    numeric.push(1);
                    if is(2, 1) {
                        numeric.push(3);
                    }
                }
                122 => {
                    let operand = params.get(4).and_then(Value::as_str);
                    let plain_string = operand.is_some_and(|source| {
                        let doc = jslex::lex(source);
                        !doc.broken && text_expression(&doc.tokens(source))
                    });
                    if !(is(2, 0) && is(3, 4) && plain_string) {
                        if let (Some(first), Some(last)) = (int(0), int(1)) {
                            self.numeric_ranges.push((first, last));
                        }
                    }
                    if is(3, 1) {
                        numeric.push(4);
                    }
                }
                201 if is(0, 1) => numeric.extend([1, 2, 3]),
                202 if is(1, 1) => numeric.extend([2, 3, 4]),
                203 if is(1, 1) => numeric.extend([2, 3]),
                231 | 232 if is(3, 1) => numeric.extend([4, 5]),
                285 => {
                    numeric.push(0);
                    if is(2, 1) {
                        numeric.extend([3, 4]);
                    }
                }
                301 if is(0, 1) => numeric.push(1),
                103 | 104 => numeric.push(0),
                125 if is(1, 1) => numeric.push(2),
                126..=128 | 331 | 332 | 342 if is(2, 1) => numeric.push(3),
                311 | 312 | 315 | 316 | 326 if is(3, 1) => numeric.push(4),
                317 if is(4, 1) => numeric.push(5),
                _ => (),
            }
            if matches!(code, 311..=318 | 326) && is(0, 1) {
                numeric.push(1);
            }
            self.refused.extend(numeric.into_iter().filter_map(int));
            for (j, param) in params.iter().enumerate() {
                if super::scan::is_display_parameter(engine, code, j) {
                    if let Some(source) = param.as_str() {
                        self.codes(source, true);
                    }
                    for text in param
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        self.codes(text, true);
                    }
                } else if !matches!(code, 355 | 655) && (code != 402 || j != 1) {
                    self.walk(param, engine, false, input);
                }
            }
            if code == 355 {
                let mut script = params
                    .first()
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                while commands.peek().is_some_and(|row| row["code"] == 655) {
                    let continuation = commands.next().expect("peeked continuation");
                    script.push('\n');
                    script.push_str(continuation["parameters"][0].as_str().unwrap_or(""));
                }
                input.scripts.push(script);
            }
        }
    }
}

fn wrappers<'a>(
    source: &'a str,
    doc: &Doc,
) -> impl Iterator<Item = (String, Access, usize, usize)> + 'a {
    static FORWARD: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?x)
          ([$_a-zA-Z][$_a-zA-Z0-9]*\s*\.\s*[$_a-zA-Z][$_a-zA-Z0-9]*)\s*=\s*function\s*\(
          \s*([$_a-zA-Z][$_a-zA-Z0-9]*)\s*(?:,\s*([$_a-zA-Z][$_a-zA-Z0-9]*)\s*)?\)\s*\{
          \s*(?:(return)\s+)?\$gameVariables\s*\.\s*(setValue|value)\s*\(
          \s*([$_a-zA-Z][$_a-zA-Z0-9]*)\s*(?:,\s*([$_a-zA-Z][$_a-zA-Z0-9]*)\s*)?\)\s*;?\s*\}\s*;
        ",
        )
        .expect("static forwarding wrapper pattern")
    });
    let mut code: BTreeSet<_> = BTreeSet::new();
    if source.contains(VARIABLE) {
        code = doc.tokens(source).into_iter().map(|t| t.start).collect();
    }
    FORWARD.captures_iter(source).filter_map(move |cap| {
        let full = cap.get(0)?;
        if !code.contains(&full.start())
            || cap.get(2)?.as_str() != cap.get(6)?.as_str()
            || cap.get(3).map(|v| v.as_str()) != cap.get(7).map(|v| v.as_str())
        {
            return None;
        }
        let access = match (&cap[5], cap.get(3)) {
            ("setValue", Some(_)) => Access::Write,
            ("value", None) if cap.get(4).is_some() => Access::Read,
            _ => return None,
        };
        let name = cap[1].chars().filter(|ch| !ch.is_whitespace()).collect();
        Some((name, access, full.start(), full.end()))
    })
}

/// Match the engine metadata extractor only when fed the text of an event
/// Comment command. The sentinel used by the proof never reaches game code.
fn metadata_reads(source: &str, doc: &Doc) -> Vec<(String, Range<usize>)> {
    static TAG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?x)
            if\s*\(\s*([A-Za-z_$][A-Za-z0-9_$]*)\.code\s*===\s*(?:108|408)\s*\)\s*\{
            \s*const\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*\{\s*note\s*:
            \s*([A-Za-z_$][A-Za-z0-9_$]*)\.parameters\[0\]\s*\}\s*;
            \s*DataManager\.extractMetadata\(\s*([A-Za-z_$][A-Za-z0-9_$]*)\s*\)\s*;
            \s*(?:const|let|var)\s+[A-Za-z_$][A-Za-z0-9_$]*\s*=\s*
            (([A-Za-z_$][A-Za-z0-9_$]*)\.meta\.([A-Za-z_$][A-Za-z0-9_$]*))\s*;
        ",
        )
        .expect("static comment metadata pattern")
    });
    TAG.captures_iter(source)
        .filter_map(|row| {
            let tag = row.get(7)?.as_str();
            if row[1] != row[3]
                || row[2] != row[4]
                || row[2] != row[6]
                || !doc.is_code_at(row.get(0)?.start())
                || source.matches(tag).count() != 1
            {
                return None;
            }
            Some((tag.to_owned(), row.get(5)?.range()))
        })
        .collect()
}
