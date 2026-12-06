//! RPG Maker Plugin Manager annotations and the dispatcher shapes supported here.

use crate::jslex;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Component, Path};
use std::sync::{LazyLock, OnceLock};

pub(super) const MAX_PLUGIN_PATH: usize = 64;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum Kind {
    #[default]
    Untyped,
    Text,
    Multiline,
    Note,
    Array(Box<Kind>),
    Struct(String),
    Token,
}

impl Kind {
    fn parse(mut ty: &str) -> Self {
        let mut arrays = 0;
        while let Some(item) = ty.strip_suffix("[]") {
            if arrays == MAX_PLUGIN_PATH {
                return Self::Token;
            }
            arrays += 1;
            ty = item.trim_end();
        }
        let element =
            if let Some(name) = ty.strip_prefix("struct<").and_then(|s| s.strip_suffix('>')) {
                Self::Struct(name.to_owned())
            } else {
                match ty {
                    "string" => Self::Text,
                    "multiline_string" => Self::Multiline,
                    "note" => Self::Note,
                    _ => Self::Token,
                }
            };
        (0..arrays).fold(element, |kind, _| Self::Array(Box::new(kind)))
    }
}

#[derive(Clone, Default)]
pub(super) struct Field {
    pub kind: Kind,
    pub label: String,
    pub description: String,
    pub default: String,
    pub options: Vec<String>,
    file_type: bool,
    actor_type: bool,
    pub directory: Option<String>,
}

impl Field {
    pub fn is_key_binding(&self, name: &str) -> bool {
        let words = |value: &str| {
            value
                .chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase()
        };
        let name = words(name);
        let label = words(&self.label);
        [name, label].into_iter().any(|word| {
            word.contains("keybind")
                || word.contains("hotkey")
                || word.contains("shortcutkey")
                || word.contains("keycode")
                || word.contains("keymapping")
                || matches!(
                    word.as_str(),
                    "key"
                        | "keys"
                        | "keyname"
                        | "keynames"
                        | "button"
                        | "buttonname"
                        | "triggerbutton"
                        | "inputbutton"
                )
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum SpeakerRole {
    Name,
    ActorId,
    FaceAsset,
    FaceIndex,
}

impl Field {
    pub fn speaker_role(&self, key: &str) -> Option<SpeakerRole> {
        // A generic actor/actorId can refer to a target or party member.
        // Require the documented argument to explicitly identify the speaker.
        let role = |text: &str| {
            text.chars()
                .filter(|ch| ch.is_ascii_alphanumeric())
                .map(|ch| ch.to_ascii_lowercase())
                .collect::<String>()
        };
        let key = role(key);
        let label = role(&self.label);
        if matches!(self.kind, Kind::Text)
            && [&key, &label].into_iter().any(|s| {
                matches!(
                    s.as_str(),
                    "speaker" | "speakername" | "messagename" | "namebox"
                )
            })
        {
            Some(SpeakerRole::Name)
        } else if matches!(self.kind, Kind::Token)
            && ([&key, &label]
                .into_iter()
                .any(|s| matches!(s.as_str(), "speakeractor" | "speakeractorid" | "speakerid"))
                || (self.actor_type && [&key, &label].into_iter().any(|s| s == "speaker")))
        {
            Some(SpeakerRole::ActorId)
        } else if self.file_type
            && self
                .directory
                .as_deref()
                .is_some_and(|dir| dir.trim_end_matches('/') == "img/faces")
            && [&key, &label]
                .into_iter()
                .any(|s| matches!(s.as_str(), "speakerface" | "messageface"))
        {
            Some(SpeakerRole::FaceAsset)
        } else if matches!(self.kind, Kind::Token)
            && [&key, &label]
                .into_iter()
                .any(|s| matches!(s.as_str(), "speakerfaceindex" | "messagefaceindex"))
        {
            Some(SpeakerRole::FaceIndex)
        } else {
            None
        }
    }
}

/// A terminal getter on the stock MV/MZ message-face draw path. Accept
/// complete literal selectors only, never arbitrary plugin expressions.
#[derive(Debug, PartialEq)]
pub(super) struct PortraitSelector {
    pub switch: bool,
    pub id: u64,
    pub expected: i64,
    pub matched: String,
    pub otherwise: String,
}

impl Plugin {
    pub(super) fn portrait_getter(&self) -> Option<Option<PortraitSelector>> {
        static GETTER: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(r"\bGame_Message\.prototype\.faceName\s*=").expect("face getter")
        });
        static SELECT: LazyLock<regex::Regex> = LazyLock::new(|| {
            regex::Regex::new(
                r#"(?x) ^\s*function\s*\(\s*\)\s*\{\s*return\s+
                \$game(Variables|Switches)\.value\(\s*(\d+)\s*\)
                (?:\s*===\s*(-?\d+))?\s*\?\s*(["'][^"'\\\r\n]*["'])
                \s*:\s*(["'][^"'\\\r\n]*["'])\s*;\s*\}\s*;"#,
            )
            .expect("literal face selector")
        });
        let mut getters = GETTER
            .find_iter(&self.source)
            .filter(|m| self.doc.is_code_at(m.start()));
        let first = getters.next()?;
        Some((|| {
            if getters.next().is_some() || !self.top_level_statement(first.start()) {
                return None;
            }
            let tail = &self.source[first.end()..];
            let parts = SELECT.captures(tail)?;
            let switch = &parts[1] == "Switches";
            let expected = match (switch, parts.get(3)) {
                (true, None) => 1,
                (false, Some(value)) => value.as_str().parse().ok()?,
                _ => return None,
            };
            let literal = |index| {
                let m: regex::Match<'_> = parts.get(index)?;
                self.doc
                    .lit_at(first.end() + m.start() + 1)
                    .filter(|lit| lit.end + 1 == first.end() + m.end())
                    .map(|lit| lit.value.clone())
            };
            Some(PortraitSelector {
                switch,
                id: parts[2].parse().ok()?,
                expected,
                matched: literal(4)?,
                otherwise: literal(5)?,
            })
        })())
    }

    fn top_level_statement(&self, start: usize) -> bool {
        if self.doc.broken {
            return false;
        }
        let mut depth = 0usize;
        let mut last = None;
        for (offset, ch) in self.source[..start].char_indices() {
            if ch.is_whitespace() || !self.doc.is_code_at(offset) {
                continue;
            }
            match ch {
                '{' | '(' | '[' => depth += 1,
                '}' | ')' | ']' if depth > 0 => depth -= 1,
                '}' | ')' | ']' => return false,
                _ => {}
            }
            last = Some(ch);
        }
        // A guarded assignment (even an unbraced if or a short-circuit
        // expression) cannot prove the getter that is actually installed.
        depth == 0 && matches!(last, None | Some(';' | '}'))
    }

    pub fn changes_face_draw(&self) -> bool {
        [
            "Window_Message.prototype.loadMessageFace",
            "Window_Message.prototype.drawMessageFace",
        ]
        .into_iter()
        .any(|hook| {
            self.source.match_indices(hook).any(|(at, _)| {
                self.doc.is_code_at(at)
                    && self.source[at + hook.len()..].trim_start().starts_with('=')
            })
        })
    }
}

pub(super) enum SpeakerCall {
    Positional(String, Vec<Value>),
    Named(String, String, Value),
}

/// Accept only a single literal dispatcher call. Normalizing its string
/// delimiters permits the JSON parser to reject expressions and side effects.
pub(super) fn speaker_script(source: &str) -> Option<SpeakerCall> {
    let source = source.trim().trim_end_matches(';').trim_end();
    let (named, tail) = if let Some(tail) = source.strip_prefix("this.pluginCommand(") {
        (false, tail)
    } else {
        let tail = source
            .strip_prefix("PluginManager.callCommand(")?
            .trim_start();
        (true, tail.strip_prefix("this,")?)
    };
    let args = tail.strip_suffix(')')?;
    let doc = jslex::lex(args);
    if doc.broken {
        return None;
    }
    static KEY: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"([,{]\s*)([A-Za-z_$][A-Za-z0-9_$]*)(\s*:)"#).expect("identifier key")
    });
    let code = |span: &str| KEY.replace_all(span, r#"$1"$2"$3"#).into_owned();
    let mut json = String::from("[");
    let mut last = 0;
    for lit in doc.lits {
        if lit.substitution || !matches!(lit.quote, '\'' | '"') {
            return None;
        }
        json.push_str(&code(&args[last..lit.start - 1]));
        json.push_str(&serde_json::to_string(&lit.value).ok()?);
        last = lit.end + 1;
    }
    json.push_str(&code(&args[last..]));
    json.push(']');
    let args: Vec<Value> = serde_json::from_str(&json).ok()?;
    match (named, args.as_slice()) {
        (false, [Value::String(command), Value::Array(args)]) => {
            Some(SpeakerCall::Positional(command.clone(), args.clone()))
        }
        (true, [Value::String(plugin), Value::String(command), args @ Value::Object(_)]) => Some(
            SpeakerCall::Named(plugin.clone(), command.clone(), args.clone()),
        ),
        _ => None,
    }
}

/// Match a final role word in camel case, Pascal case or delimited names.
fn ends_with_role(name: &str, roles: &[&str]) -> bool {
    let name = name.split(':').next().unwrap_or(name);
    roles.iter().any(|role| {
        let Some(start) = name.len().checked_sub(role.len()) else {
            return false;
        };
        name.get(start..).is_some_and(|tail| {
            tail.eq_ignore_ascii_case(role)
                && (start == 0
                    || tail.as_bytes()[0].is_ascii_uppercase()
                    || !name.as_bytes()[start - 1].is_ascii_alphanumeric())
        })
    })
}

pub(super) fn reference_field(name: &str) -> bool {
    ends_with_role(name, &["id", "key", "symbol"])
}

pub(super) fn display_field(name: &str, field: &Field) -> bool {
    !matches!(field.kind, Kind::Untyped | Kind::Token)
        && [name, &field.label].into_iter().any(|name| {
            ends_with_role(
                name,
                &[
                    "caption",
                    "label",
                    "title",
                    "text",
                    "message",
                    "help",
                    "description",
                ],
            )
        })
}

/// Gather keys before extracting any text, since uses can precede definitions
/// and the editor can put multiple JSON string layers around a nested value.
pub(super) fn parameter_references(
    params: &Map<String, Value>,
    plugin: Option<&Plugin>,
) -> BTreeSet<String> {
    fn visit(
        value: &Value,
        reference: bool,
        fields: &BTreeSet<&str>,
        keys: &mut BTreeSet<String>,
        depth: usize,
    ) {
        if depth == 0 {
            return;
        }
        match value {
            Value::String(text) => {
                let text = text.trim();
                if text.starts_with(['{', '[', '"']) {
                    if let Ok(decoded) = serde_json::from_str::<Value>(text) {
                        visit(&decoded, reference, fields, keys, depth - 1);
                        return;
                    }
                }
                if reference && !text.is_empty() {
                    keys.insert(text.to_owned());
                }
            }
            Value::Array(values) => {
                for value in values {
                    visit(value, reference, fields, keys, depth - 1);
                }
            }
            Value::Object(object) => {
                for (name, value) in object {
                    visit(
                        value,
                        reference_field(name) || fields.contains(name.as_str()),
                        fields,
                        keys,
                        depth - 1,
                    );
                }
            }
            _ => {}
        }
    }

    let mut keys = BTreeSet::new();
    let mut fields = BTreeSet::new();
    if let Some(plugin) = plugin {
        for (name, field) in plugin
            .meta
            .params
            .iter()
            .chain(plugin.meta.structs.values().flatten())
        {
            if !field.options.is_empty() || plugin.reads_as_lookup(name) {
                fields.insert(name.as_str());
                keys.extend(field.options.iter().map(|option| option.trim().to_owned()));
            }
        }
        for name in params.keys().filter(|name| plugin.reads_as_lookup(name)) {
            fields.insert(name);
        }
        keys.extend(
            plugin
                .doc
                .lits
                .iter()
                .filter(|lit| {
                    let before = plugin.source[..lit.start - 1].trim_end();
                    let after = plugin.source[lit.end + 1..].trim_start();
                    lookup_argument(before, after)
                })
                .map(|lit| lit.value.trim().to_owned()),
        );
    }
    for (name, value) in params {
        visit(
            value,
            reference_field(name) || fields.contains(name.as_str()),
            &fields,
            &mut keys,
            64,
        );
    }
    keys
}

/// Read-only lookup arguments, without mistaking an array literal for an
/// object access or using method names tied to a particular plugin.
fn lookup_argument(before: &str, after: &str) -> bool {
    if let Some(object) = before.strip_suffix('[') {
        after.starts_with(']')
            && object
                .trim_end()
                .ends_with(|ch: char| identifier(ch) || matches!(ch, ']' | ')'))
    } else {
        after.starts_with(')')
            && [".get(", ".has(", ".hasOwnProperty("]
                .iter()
                .any(|call| before.ends_with(call))
    }
}

type Fields = BTreeMap<String, Field>;

#[derive(Clone, Default)]
pub(super) struct Command {
    pub args: Fields,
    pub order: Vec<String>,
}

#[derive(Default)]
pub(super) struct Metadata {
    pub params: Fields,
    pub structs: BTreeMap<String, Fields>,
    pub commands: BTreeMap<String, Command>,
    pub has_params: bool,
    pub comment_text: BTreeSet<String>,
}

enum Scope<'a> {
    Param,
    Arg(&'a str),
    Struct(&'a str),
}

impl Metadata {
    pub fn parse(source: &str, doc: &jslex::Doc) -> Self {
        let mut meta = Self::default();
        let mut blocks = doc
            .block_comments(source)
            .filter_map(|comment| {
                let header = comment.strip_prefix("/*")?.strip_suffix("*/")?;
                let (tag, body) = header.split_once('\n')?;
                let tag = tag.trim();
                if let Some(name) = tag.strip_prefix("~struct~") {
                    let (name, locale) = name.split_once(':')?;
                    return Some((Some(name), locale, body));
                }
                Some((None, tag.strip_prefix(':')?, body))
            })
            .collect::<Vec<_>>();
        // Prefer the default header. Localized copies may add missing fields
        // but do not override machine roles declared by the primary one.
        blocks.sort_by_key(|(_, locale, _)| !locale.is_empty());
        for (structure, _, body) in blocks {
            let mut scope = structure.map_or(Scope::Param, Scope::Struct);
            let mut current = None::<(&str, Field)>;
            let mut in_help = false;
            let mut in_comment_help = false;
            let mut help_example: Option<(&str, &str)> = None;
            for line in body.lines() {
                let line = line.trim().trim_start_matches('*').trim_start();
                if structure.is_none() {
                    if line.starts_with('@') {
                        in_help = line == "@help" || line.starts_with("@help ");
                        in_comment_help = false;
                        help_example = None;
                    } else if in_help {
                        if line.eq_ignore_ascii_case("Comment Tags") {
                            in_comment_help = true;
                        } else if in_comment_help {
                            if let Some((name, placeholder)) = help_example.take() {
                                let statement = format!("This will display the '{placeholder}' ");
                                if line.starts_with(&statement) {
                                    meta.comment_text.insert(name.to_owned());
                                }
                            }
                            help_example = comment_example(line);
                        }
                    }
                }
                let Some(tag) = line.strip_prefix('@') else {
                    continue;
                };
                let (tag, value) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
                let value = value.trim();
                match tag {
                    "rpgmrtCommentText" if structure.is_none() => {
                        if let Some((name, _)) = comment_example(value) {
                            meta.comment_text.insert(name.to_owned());
                        }
                    }
                    "param" | "arg" | "command" => {
                        meta.store(&scope, current.take());
                        if value.is_empty() {
                            continue;
                        }
                        match (tag, structure) {
                            ("param", None) => {
                                meta.has_params = true;
                                scope = Scope::Param;
                                current = Some((value, Field::default()));
                            }
                            ("param", Some(_)) => current = Some((value, Field::default())),
                            ("command", None) => {
                                meta.commands.entry(value.to_owned()).or_default();
                                scope = Scope::Arg(value);
                            }
                            ("arg", None) if matches!(scope, Scope::Arg(_)) => {
                                current = Some((value, Field::default()));
                            }
                            _ => {}
                        }
                    }
                    _ => {
                        let Some((_, field)) = &mut current else {
                            continue;
                        };
                        match tag {
                            "type" => {
                                field.kind = Kind::parse(value);
                                field.file_type = matches!(value, "file" | "file[]");
                                field.actor_type = value == "actor";
                            }
                            "dir" => field.directory = Some(value.to_owned()),
                            "text" => field.label = value.to_owned(),
                            "desc" => field.description = value.to_owned(),
                            "default" => field.default = value.to_owned(),
                            "option" | "value" => field.options.push(value.to_owned()),
                            _ => {}
                        }
                    }
                }
            }
            meta.store(&scope, current);
        }
        meta
    }

    fn store(&mut self, scope: &Scope<'_>, current: Option<(&str, Field)>) {
        let Some((name, field)) = current else { return };
        let fields = match *scope {
            Scope::Param => &mut self.params,
            Scope::Struct(name) => self.structs.entry(name.to_owned()).or_default(),
            Scope::Arg(command) => {
                let command = self.commands.entry(command.to_owned()).or_default();
                if !command.args.contains_key(name) {
                    command.order.push(name.to_owned());
                }
                &mut command.args
            }
        };
        match fields.entry(name.to_owned()) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(field);
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                let primary = entry.get_mut();
                // Any locale declaring a machine field can veto a text role.
                primary.actor_type &= field.actor_type;
                if primary.kind != field.kind
                    || !field.options.is_empty()
                    || field.directory.is_some()
                    || field.is_key_binding(name)
                {
                    primary.kind = Kind::Token;
                }
            }
        }
    }
}

/// An example must be one whole tag with a single placeholder. A tag listed
/// in the help by itself says nothing about how its value is used.
fn comment_example(line: &str) -> Option<(&str, &str)> {
    let body = line.strip_prefix('<')?.strip_suffix('>')?;
    let (name, placeholder) = body.split_once(':')?;
    let placeholder = placeholder.trim();
    if name.is_empty()
        || name != name.trim()
        || body.contains(['<', '>'])
        || placeholder.is_empty()
        || !placeholder
            .chars()
            .all(|ch| ch.is_alphabetic() || ch == '_')
    {
        return None;
    }
    Some((name, placeholder))
}

/// Recognize one regex capture of the comment's value, and require its uses
/// to stay in the same lexical block and terminate at proven text arguments.
pub(super) fn comment_capture(
    source: &str,
    doc: &jslex::Doc,
    tag: &str,
    sinks: &crate::sinks::Sinks,
) -> bool {
    use crate::sinks::{local_display, Verdict};
    if doc.broken || source.matches(tag).count() != 1 {
        return false;
    }
    let pattern = format!("<{tag}:");
    let tokens = doc.tokens(source);
    let word = |i: usize| tokens.get(i).map_or("", |token| token.text);
    let Some(regex) = tokens.iter().position(|token| {
        token
            .text
            .strip_prefix('/')
            .and_then(|text| text.strip_prefix(&pattern))
            .is_some_and(|rest| matches!(rest, "([^>]+)>/" | "([^>]*)>/"))
    }) else {
        return false;
    };
    if regex < 6
        || word(regex - 2) != "match"
        || word(regex - 1) != "("
        || word(regex - 3) != "."
        || word(regex - 5) != "="
        || word(regex + 1) != ")"
        || word(regex + 2) != ";"
        || !matches!(word(regex.wrapping_sub(7)), "let" | "var" | "const")
        || !jslex::ascii_identifier(word(regex - 6))
    {
        return false;
    }
    let binding = word(regex - 6);
    let capture = "__rpgmrt_comment_capture";
    if tokens.iter().any(|token| token.text == capture) {
        return false;
    }
    // Substitute a single synthetic input into the same flow pass used for
    // scripts. Reject any use of the match object beyond a truthiness guard
    // or reading element 1, so returning or aliasing the array cannot escape.
    let mut body = format!(r#"const {capture} = "capture";"#);
    let mut at = tokens[regex + 2].end;
    let mut stop = source.len();
    let mut depth = 0;
    for i in regex + 3..tokens.len() {
        match word(i) {
            "{" => depth += 1,
            "}" if depth == 0 => {
                stop = tokens[i].start;
                break;
            }
            "}" => depth -= 1,
            _ => {}
        }
        if word(i) != binding {
            continue;
        }
        if word(i + 1) == "[" && word(i + 2) == "1" && word(i + 3) == "]" {
            if matches!(word(i + 4), "=" | "+=" | "-=" | "++" | "--") {
                return false;
            }
            body.push_str(&source[at..tokens[i].start]);
            body.push_str(capture);
            at = tokens[i + 3].end;
        } else if word(i - 2) != "if" || word(i - 1) != "(" || word(i + 1) != ")" {
            return false;
        }
    }
    if tokens.iter().filter(|token| token.text == binding).count()
        != tokens[regex - 6..]
            .iter()
            .take_while(|token| token.start < stop)
            .filter(|token| token.text == binding)
            .count()
    {
        return false;
    }
    body.push_str(&source[at..stop]);
    let doc = jslex::lex(&body);
    local_display(&body, &doc, sinks)[0].0 == Verdict::Display
}

pub(crate) struct Plugin {
    pub name: String,
    pub relfile: String,
    pub source: String,
    pub doc: jslex::Doc,
    pub(super) meta: Metadata,
    positional_text: BTreeMap<String, BTreeSet<usize>>,
    named_text: BTreeMap<(String, String), BTreeSet<String>>,
    field_names: BTreeSet<String>,
    parameter_keys: BTreeSet<String>,
    field_uses: OnceLock<BTreeMap<String, FieldUses>>,
}

fn read_plugin_source_disk(js: &Path, relfile: &str) -> Option<String> {
    let dir = js.join("plugins").canonicalize().ok()?;
    let joined = js.join(relfile);
    let path = joined.canonicalize().ok()?;
    if !path.starts_with(dir) {
        return None;
    }
    crate::engine::snapshot::record_disk_read(&joined);
    std::fs::read_to_string(path).ok()
}

pub(super) fn load_plugin_source(
    js: &Path,
    name: &str,
    relfile: &str,
) -> Option<std::sync::Arc<String>> {
    if let Some(snap) = crate::engine::snapshot::for_path(js) {
        return snap.plugin_source(name, || read_plugin_source_disk(js, relfile));
    }
    read_plugin_source_disk(js, relfile).map(std::sync::Arc::new)
}

impl Plugin {
    pub fn load(js: &Path, name: &str) -> Option<Self> {
        let name = name.replace('\\', "/");
        if name.is_empty()
            || !Path::new(&name)
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
        {
            return None;
        }
        let relfile = format!("plugins/{name}.js");
        let source = load_plugin_source(js, &name, &relfile)?;
        Some(Self::from_source(name, relfile, (*source).clone()))
    }

    fn from_source(name: String, relfile: String, source: String) -> Self {
        let doc = jslex::lex(&source);
        let meta = Metadata::parse(&source, &doc);
        let (positional_text, named_text) = if meta.commands.is_empty() {
            (BTreeMap::new(), BTreeMap::new())
        } else {
            (positional_text(&source, &doc), named_text(&source, &doc))
        };
        Self {
            name,
            relfile,
            source,
            doc,
            meta,
            positional_text,
            named_text,
            field_names: BTreeSet::new(),
            parameter_keys: BTreeSet::new(),
            field_uses: OnceLock::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn fixture(source: &str) -> Self {
        Self::from_source("Fixture".into(), "plugins/Fixture.js".into(), source.into())
    }

    pub fn with_parameter_names(mut self, entry: &Value) -> Self {
        if let Some(params) = parameters(entry) {
            self.field_names.extend(params.keys().cloned());
            self.parameter_keys = parameter_references(params, Some(&self));
        }
        self
    }

    pub fn parameter_value_is_reference(&self, value: &str) -> bool {
        self.parameter_keys.contains(value.trim())
    }

    /// Restrict identifier-shaped, untyped values to a direct display use.
    /// Any other observed reference to the same field vetoes the decision.
    pub fn direct_display(&self, field: &str) -> bool {
        self.field_uses(field).direct_display
    }

    pub fn displays_positional(&self, command: &str, index: usize) -> bool {
        self.positional_text
            .get(command)
            .is_some_and(|args| args.contains(&index))
    }

    pub fn displays_named(&self, plugin: &str, command: &str, key: &str) -> bool {
        self.named_text
            .iter()
            .any(|((registered_plugin, registered_command), fields)| {
                registered_plugin == plugin && registered_command == command && fields.contains(key)
            })
    }

    fn field_uses(&self, field: &str) -> FieldUses {
        let uses = self.field_uses.get_or_init(|| {
            let mut fields = self.field_names.clone();
            fields.extend(self.meta.params.keys().cloned());
            fields.extend(
                self.meta
                    .structs
                    .values()
                    .flat_map(|fields| fields.keys())
                    .cloned(),
            );
            fields.extend(
                self.meta
                    .commands
                    .values()
                    .flat_map(|cmd| cmd.args.keys())
                    .cloned(),
            );
            index_field_uses(&self.source, &self.doc, &fields)
        });
        uses.get(field).copied().unwrap_or_else(|| {
            // Callers with no Plugin Manager entry can still query an
            // undeclared field, e.g. a standalone plugin loaded by a fixture.
            index_field_uses(&self.source, &self.doc, &BTreeSet::from([field.to_owned()]))[field]
        })
    }

    pub fn reads_as_token(&self, field: &str) -> bool {
        self.field_uses(field).token
    }

    fn reads_as_lookup(&self, field: &str) -> bool {
        self.field_uses(field).lookup
    }

    pub fn reads_as_asset(&self, field: &str) -> bool {
        self.field_uses(field).asset
    }

    /// Code evaluation vetoes even an explicit @type string declaration.
    pub fn evaluates(&self, field: &str) -> bool {
        self.field_uses(field).evaluates
    }
}

#[derive(Clone, Copy, Default)]
struct FieldUses {
    evaluates: bool,
    token: bool,
    lookup: bool,
    asset: bool,
    direct_display: bool,
}

fn identifier(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '$'
}

fn index_field_uses(
    source: &str,
    doc: &jslex::Doc,
    fields: &BTreeSet<String>,
) -> BTreeMap<String, FieldUses> {
    use aho_corasick::AhoCorasick;
    if fields.is_empty() {
        return BTreeMap::new();
    }
    static BINDING: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"^\s*(?:const|let|var)\s+([\p{L}_$][\p{L}\p{N}_$]*)\s*=\s*(?:[\w$.]+\s*\(\s*)*$",
        )
        .expect("static parameter binding pattern")
    });
    static EVAL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"\b(?:eval|Function)\s*\(([^;\n]*)").expect("static evaluation pattern")
    });
    let evaluations: Vec<_> = EVAL
        .captures_iter(source)
        .filter(|capture| doc.is_code_at(capture.get_match().start()))
        .map(|capture| capture.get(1).expect("evaluation body").range())
        .collect();
    let tokens: HashSet<_> = evaluations
        .iter()
        .flat_map(|body| source[body.clone()].split(|ch| !identifier(ch)))
        .collect();
    let inside_eval = |span: std::ops::Range<usize>| {
        let index = evaluations.partition_point(|body| body.start <= span.start);
        index > 0 && span.end <= evaluations[index - 1].end
    };

    static PARAMETER_ALIAS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"\b(?:const|let|var)\s+([\p{L}_$][\p{L}\p{N}_$]*)\s*=\s*PluginManager\s*\.\s*parameters\s*\(",
        )
        .expect("static plugin-parameter alias pattern")
    });
    let mut parameter_objects = BTreeSet::from(["parameters", "args"]);
    parameter_objects.extend(
        PARAMETER_ALIAS
            .captures_iter(source)
            .filter(|capture| doc.is_code_at(capture.get_match().start()))
            .map(|capture| capture.get(1).expect("alias name").as_str()),
    );
    let mut patterns = BTreeMap::<String, Vec<(usize, bool)>>::new();
    for (index, field) in fields.iter().enumerate() {
        for object in &parameter_objects {
            for pattern in [
                format!("{object}.{field}"),
                format!("{object}['{field}']"),
                format!(r#"{object}["{field}"]"#),
            ] {
                patterns.entry(pattern).or_default().push((index, true));
            }
        }
        patterns
            .entry(format!(".{field}"))
            .or_default()
            .push((index, false));
        if !evaluations.is_empty() {
            // Match the original raw substring check, including access to
            // fields through local objects and longer names sharing a prefix.
            for pattern in [format!("'{field}'"), format!("\"{field}\"")] {
                patterns.entry(pattern).or_default().push((index, false));
            }
        }
    }
    let uses = AhoCorasick::new(patterns.keys()).expect("plugin field pattern index");
    let pattern_fields: Vec<_> = patterns.into_values().collect();
    let mut last_end = vec![0; pattern_fields.len()];
    let mut flags = vec![FieldUses::default(); fields.len()];
    let mut seen = vec![false; fields.len()];
    for m in uses.find_overlapping_iter(source) {
        let id = m.pattern().as_usize();
        let evaluated_here = inside_eval(m.start()..m.end());
        // match_indices advanced past overlapping matches, even when a
        // candidate was subsequently rejected by the boundary checks.
        let parameter = m.start() >= last_end[id];
        if parameter {
            last_end[id] = m.end();
        }
        for &(index, parameter_pattern) in &pattern_fields[id] {
            let flags = &mut flags[index];
            if !parameter_pattern {
                flags.evaluates |= evaluated_here;
                if source[m.start()..].starts_with('.') && doc.is_code_at(m.start()) {
                    let receiver = source[..m.start()].trim_end_matches(identifier);
                    let after = source[m.end()..].trim_start();
                    if lookup_argument(receiver.trim_end(), after) {
                        flags.lookup = true;
                    }
                }
                continue;
            }
            let before = &source[..m.start()];
            let after = &source[m.end()..];
            if !parameter
                || before.ends_with(identifier)
                || after.starts_with(identifier)
                || !doc.is_code_at(m.start())
            {
                continue;
            }
            let prefix = before.trim_end();
            let suffix = after.trim_start();
            let direct =
                !doc.broken && prefix.ends_with("$gameMessage.add(") && suffix.starts_with(')');
            flags.direct_display = if seen[index] {
                flags.direct_display && direct
            } else {
                direct
            };
            seen[index] = true;
            flags.lookup |= lookup_argument(prefix, suffix);
            flags.token |= ["==", "!=", "<", ">"]
                .iter()
                .any(|op| suffix.starts_with(op))
                || ["==", "!=", "===", "!=="]
                    .iter()
                    .any(|op| prefix.ends_with(op))
                || [
                    "Input.isPressed(",
                    "Input.isTriggered(",
                    "Input.isRepeated(",
                    "Input.isLongPressed(",
                ]
                .iter()
                .any(|call| prefix.ends_with(call));
            if let Some(call) = prefix.strip_suffix('(') {
                let callee = call
                    .trim_end()
                    .rsplit(|ch: char| !ch.is_ascii_alphanumeric() && ch != '.')
                    .next()
                    .unwrap_or_default();
                flags.asset |= crate::sinks::asset_callee(&callee.to_ascii_lowercase());
            }
            flags.evaluates |= evaluated_here
                || (!tokens.is_empty()
                    && BINDING
                        .captures(
                            before
                                .rsplit([';', '{', '}', '\n'])
                                .next()
                                .unwrap_or(before),
                        )
                        .is_some_and(|capture| tokens.contains(&capture[1])));
        }
    }
    fields.iter().cloned().zip(flags).collect()
}

/// MV's editor has no @arg contract. A dual-format plugin can declare a
/// different order for MZ, so require a branch that sends its positional words
/// directly to the message window. Calls and control flow outside this simple
/// handler shape establish no annotation-to-index mapping.
fn positional_text(source: &str, doc: &jslex::Doc) -> BTreeMap<String, BTreeSet<usize>> {
    static HANDLER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?x) \b Game_Interpreter\.prototype\.pluginCommand \s* = \s*
            function \s* \( \s* command \s* , \s* args \s* \) \s* \{
                \s* if \s* \( \s* command \s* === \s* ("[^"]+"|'[^']+') \s* \) \s* \{
                  ((?:\s* \$gameMessage\.add\( \s* args\[ \s* [0-9]+ \s* \] \s* \) \s* ;)+)
                \s* \}
            \s* \} \s* ;"#,
        )
        .expect("static plugin command pattern")
    });
    static INDEX: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"args\[\s*([0-9]+)\s*\]").expect("static argument pattern")
    });

    let mut map = BTreeMap::new();
    for captures in HANDLER.captures_iter(source) {
        let (Some(assignment), Some(name), Some(body)) =
            (captures.get(0), captures.get(1), captures.get(2))
        else {
            continue;
        };
        if !doc.is_code_at(assignment.start()) {
            continue;
        }
        let Some(literal) = doc
            .lit_at(name.start() + 1)
            .filter(|lit| lit.end + 1 == name.end())
        else {
            continue;
        };
        let indices = INDEX
            .captures_iter(body.as_str())
            .filter_map(|capture| capture[1].parse::<usize>().ok())
            .collect();
        map.insert(literal.value.clone(), indices);
    }
    map
}

/// An untyped MZ argument needs direct evidence from the registered
/// callback for that specific plugin and command.
fn named_text(source: &str, doc: &jslex::Doc) -> BTreeMap<(String, String), BTreeSet<String>> {
    static HANDLER: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?x) \b PluginManager\.registerCommand \s* \( \s* ("[^"]+"|'[^']+') \s* ,
                \s* ("[^"]+"|'[^']+') \s* , \s* function \s* \( \s* args \s* \) \s* \{
                    ((?:\s* \$gameMessage\.add\( \s* args\.[\p{L}_$][\p{L}\p{N}_$]* \s* \) \s* ;)+)
                \s* \} \s* \) \s* ;"#,
        )
        .expect("static named plugin command pattern")
    });
    static FIELD: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"args\.([\p{L}_$][\p{L}\p{N}_$]*)")
            .expect("static named argument pattern")
    });

    let mut map = BTreeMap::new();
    for captures in HANDLER.captures_iter(source) {
        let (Some(call), Some(plugin), Some(command), Some(body)) = (
            captures.get(0),
            captures.get(1),
            captures.get(2),
            captures.get(3),
        ) else {
            continue;
        };
        if !doc.is_code_at(call.start()) {
            continue;
        }
        let literal = |m: regex::Match<'_>| {
            doc.lit_at(m.start() + 1)
                .filter(|lit| lit.end + 1 == m.end())
        };
        let (Some(plugin), Some(command)) = (literal(plugin), literal(command)) else {
            continue;
        };
        let fields = FIELD
            .captures_iter(body.as_str())
            .map(|capture| capture[1].to_string())
            .collect();
        map.insert((plugin.value.clone(), command.value.clone()), fields);
    }
    map
}

pub(super) fn enabled(entry: &Value) -> bool {
    entry.get("status").and_then(Value::as_bool) != Some(false)
}

pub(super) fn parameters(entry: &Value) -> Option<&Map<String, Value>> {
    entry.get("parameters")?.as_object()
}

#[derive(Default)]
pub(super) struct Dispatch {
    pub positional: bool,
    pub named: bool,
    pub named_basename: bool,
}

impl Dispatch {
    pub fn load(js: &Path, engine: &str) -> Self {
        let file = if engine == "MZ" {
            "rmmz_objects.js"
        } else {
            "rpg_objects.js"
        };
        let Ok(source) = std::fs::read_to_string(js.join(file)) else {
            return Self::default();
        };
        Self::parse(&source)
    }

    fn parse(source: &str) -> Self {
        // Match the complete shipped implementations (MV 1.6.x and MZ's
        // legacy 356 and native 357). A replaced or patched body with extra
        // processing does not establish these roles.
        let doc = jslex::lex(source);
        let mut bodies = [BTreeSet::new(), BTreeSet::new()];
        for (index, code) in [356, 357].into_iter().enumerate() {
            let lhs = format!("Game_Interpreter.prototype.command{code}");
            for (at, _) in source.match_indices(&lhs) {
                if !doc.is_code_at(at) {
                    continue;
                }
                let tail = source[at + lhs.len()..].trim_start();
                let Some(tail) = tail.strip_prefix('=') else {
                    continue;
                };
                let Some((header, body)) = tail.split_once('{') else {
                    continue;
                };
                let Some((body, _)) = body.split_once('}') else {
                    continue;
                };
                let compact = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
                bodies[index].insert(format!("{} {{ {} }}", compact(header), compact(body)));
            }
        }
        let one = |i: usize, pattern: &str| bodies[i].len() == 1 && bodies[i].contains(pattern);
        Self {
            positional: one(0, r#"function() { var args = this._params[0].split(" "); var command = args.shift(); this.pluginCommand(command, args); return true; }"#)
                || one(0, r#"function(params) { const args = params[0].split(" "); const command = args.shift(); this.pluginCommand(command, args); return true; }"#),
            named: one(1, "function(params) { PluginManager.callCommand(this, params[0], params[1], params[3]); return true; }"),
            named_basename: one(1, "function(params) { const pluginName = Utils.extractFileName(params[0]); PluginManager.callCommand(this, pluginName, params[1], params[3]); return true; }"),
        }
    }
}

/// Paths with a statically identifiable loader or Plugin Manager file picker.
pub(super) fn data_paths(plugin: &Plugin, entry: &Value) -> BTreeSet<String> {
    static CALL: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?x)\b(?:fetch|readFileSync|readFile|loadDataFile|loadCSVFile|open)\s*\(\s*
                (?:['"][^'"\r\n]*['"]\s*,\s*)?(['"`])$"#,
        )
        .expect("loader call expression")
    });
    static BINDING: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"\b(?:const|let)\s+([\w$]+)\s*=\s*['"`]$"#).expect("loader URL binding")
    });
    static TEMPLATE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"^data/([^\\:*?]+/)?([^/\\:*?$]*)\$\{[A-Za-z_$][A-Za-z0-9_$]*\}([^/\\:*?$]*)$",
        )
        .expect("one file-name interpolation")
    });
    let mut paths = BTreeSet::new();
    for lit in &plugin.doc.lits {
        let value = if lit.substitution {
            let Some(template) = TEMPLATE.captures(&plugin.source[lit.start..lit.end]) else {
                continue;
            };
            format!(
                "data/{}{}*{}",
                template.get(1).map_or("", |m| m.as_str()),
                &template[2],
                &template[3]
            )
        } else {
            lit.value.clone()
        };
        if (!lit.substitution && value.contains('*')) || !super::datafiles::is_data_file(&value) {
            continue;
        }
        let prefix = &plugin.source[..lit.start];
        let prefix = prefix
            .char_indices()
            .rev()
            .nth(240)
            .map_or(prefix, |(at, _)| &prefix[at..]);
        let direct = CALL.find(prefix).is_some_and(|m| {
            let start = lit.start - prefix.len() + m.start();
            plugin.doc.is_code_at(start)
        });
        let bound = BINDING.captures(prefix).is_some_and(|m| {
            let name = regex::escape(&m[1]);
            let uses = format!(
                r#"\b(?:fetch|readFileSync|readFile|loadDataFile|loadCSVFile|open)\s*\(\s*(?:['"][^'"\r\n]*['"]\s*,\s*)?{name}\s*[,)]"#
            );
            regex::Regex::new(&uses).is_ok_and(|uses| {
                uses.find_iter(&plugin.source)
                    .any(|m| plugin.doc.is_code_at(m.start()))
            })
        });
        if let Some(path) = value.strip_prefix("data/").filter(|_| direct || bound) {
            paths.insert(path.to_owned());
        } else if direct && (prefix.contains("loadDataFile(") || prefix.contains("loadCSVFile(")) {
            paths.insert(value);
        }
    }
    if let Some(params) = parameters(entry) {
        for (name, field) in &plugin.meta.params {
            let Some(directory) = field.directory.as_deref() else {
                continue;
            };
            let dir = directory.trim_end_matches('/');
            if !field.file_type || !(dir == "data" || dir.starts_with("data/")) {
                continue;
            }
            let selected = params
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or(&field.default);
            for file in selected_paths(selected) {
                paths.insert(format!("{dir}/{file}").trim_start_matches("data/").into());
            }
        }
    }
    paths.retain(|path| super::datafiles::is_data_file(path));
    paths
}

pub(super) fn selected_paths(value: &str) -> Vec<String> {
    if value.trim_start().starts_with('[') {
        serde_json::from_str(value).unwrap_or_default()
    } else if value.is_empty() {
        Vec::new()
    } else {
        vec![value.to_owned()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overnested_types_are_refused_before_building_the_type_tree() {
        let source = format!(
            "/*:\n * @param Field\n * @type string{}\n */",
            "[]".repeat(65)
        );
        let plugin = Plugin::fixture(&source);
        assert!(matches!(plugin.meta.params["Field"].kind, Kind::Token));
    }

    #[test]
    fn large_plugin_indexes_field_uses_once() {
        let mut source = String::from("/*:\n");
        for number in 0..1_500 {
            source.push_str(&format!(" * @param Field{number:04}\n * @type string\n"));
        }
        source.push_str(" */\n");
        source.push_str("const formula = parameters['Field0000']; eval(formula);\n");
        source.push_str("$gameMessage.add(args.Field0001);\n");
        source.push_str("args.Field0002 === 'tag';\n");
        let filler = "parameters['Unrelated']; args.Unrelated; model.Unrelated;\n";
        source.push_str(&filler.repeat((1_500_000 - source.len()).div_ceil(filler.len())));
        let (finished, completion) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let plugin = Plugin::fixture(&source);
            assert!(plugin.evaluates("Field0000"));
            assert!(plugin.direct_display("Field0001"));
            assert!(plugin.reads_as_token("Field0002"));
            for number in 3..1_500 {
                let field = format!("Field{number:04}");
                assert!(!plugin.evaluates(&field));
                assert!(!plugin.reads_as_token(&field));
                assert!(!plugin.reads_as_asset(&field));
            }
            finished.send(()).unwrap();
        });
        completion
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the 1.5 MB plugin must be checked within five seconds");
        worker.join().unwrap();
    }
}
