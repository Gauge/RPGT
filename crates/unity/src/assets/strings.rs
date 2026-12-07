//! Candidate filtering, display normalization, and locale matching for Unity assets.
//!
//! Owns `candidate`, `display_text`, `technical_field`, `match_locale_group`,
//! `ObjectText`, and `member` extraction over decoded `TypeValue` trees.
//! Docs: `crates/unity/src/assets/README.md`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;

use super::format::type_tree::TypeValue;
use serde_json::Value;

use super::{
    FileLocation, IssueKind, LocaleGroup, LocaleGuard, LocaleKey, PlainArtifact, Scan, Source,
};

pub(super) fn candidate(text: &str, source: Source) -> bool {
    let text = text.trim();
    if text.is_empty()
        || text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || starts_any(
            text,
            ["//", "/*", "#include", "#pragma", "#define", "Shader "].as_slice(),
        )
        || text.contains("://")
        || windows_path(text)
    {
        return false;
    }
    let display = display_text(text);
    let text = display.as_ref();
    let compact = !text.chars().any(char::is_whitespace);
    let ascii_id = compact && text.is_ascii();
    if ascii_id && (text.contains(['=', '_']) || text.matches('.').count() > 1)
        || text.len() == 32 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
        || guid(text)
        || type_name(text)
    {
        return false;
    }
    if matches!(
        source,
        Source::ScriptField
            | Source::TextAssetPlain
            | Source::TextAssetScript
            | Source::TextAssetJson
            | Source::TextAssetCsv
            | Source::TextAssetLocale
    ) {
        if compact && text.contains('/') {
            return false;
        }
        if ascii_id
            && text
                .as_bytes()
                .windows(2)
                .any(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase())
        {
            return false;
        }
        if text.ends_with(';') && text.contains(['(', '=', '{']) {
            return false;
        }
    }
    true
}

fn guid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

// `Namespace.Type, Assembly`, with or without a version after it.
fn type_name(text: &str) -> bool {
    let Some((name, assembly)) = text.split_once(", ") else {
        return false;
    };
    let assembly = assembly.split(", ").next().unwrap_or_default();
    let identifier = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '`' | '-'))
    };
    (name.contains('.') || assembly.starts_with("Assembly-CSharp"))
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.split('.').all(identifier)
        && assembly.split('.').all(identifier)
}

// Test path syntax before interpreting control escapes. For example,
// `C:\new\note.txt` begins with the same bytes as a newline escape.
fn windows_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    if starts_any(text, &["\\\\", ".\\", "..\\"])
        || matches!(bytes, [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
    {
        return true;
    }
    let Some((_, tail)) = text.rsplit_once('\\') else {
        return false;
    };
    if tail.rsplit_once('.').is_some_and(|(_, ext)| {
        (2..=8).contains(&ext.len()) && ext.bytes().all(|byte| byte.is_ascii_alphanumeric())
    }) && !tail.chars().any(char::is_whitespace)
    {
        return true;
    }
    if text.chars().any(char::is_whitespace) {
        return false;
    }
    let segments = text.split('\\').skip(1);
    segments
        .into_iter()
        .any(|part| !part.starts_with(['n', 'r', 't']) && !part.is_empty())
}

pub(super) fn display_text(text: &str) -> Cow<'_, str> {
    if !text.contains('\\') {
        return Cow::Borrowed(text);
    }
    let mut chars = text.chars().peekable();
    let mut display = String::with_capacity(text.len());
    let mut changed = false;
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek() {
                Some('\\') => {
                    display.push(c);
                    display.push(c);
                    chars.next();
                    continue;
                }
                Some('n' | 'r' | 't') => {
                    display.push(match chars.next() {
                        Some('n') => '\n',
                        Some('r') => '\r',
                        _ => '\t',
                    });
                    changed = true;
                    continue;
                }
                _ => {}
            }
        }
        display.push(c);
    }
    if changed {
        Cow::Owned(display)
    } else {
        Cow::Borrowed(text)
    }
}

fn text_asset_json(text: &str) -> serde_json::Result<Value> {
    serde_json::from_str(text).or_else(|error| {
        let Some(text) = null_numeric_sentinels(text) else {
            return Err(error);
        };
        serde_json::from_str(&text)
    })
}

// Some Unity serializers emit bare NaN for unset numeric data. It has no
// text to collect. Accept only that token in a value position, then let the
// JSON parser check the entire document again.
fn null_numeric_sentinels(text: &str) -> Option<String> {
    if !text.contains("NaN") {
        return None;
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut previous = None;
    let mut output = None;
    let mut copied = 0;
    for (offset, byte) in text.bytes().enumerate() {
        if quoted {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                quoted = false;
                previous = Some(byte);
            }
            continue;
        }
        if byte == b'"' {
            quoted = true;
        }
        if byte == b'N'
            && matches!(previous, Some(b':' | b',' | b'['))
            && text.as_bytes()[offset..].starts_with(b"NaN")
            && text.as_bytes()[offset + 3..]
                .iter()
                .copied()
                .find(|byte| !byte.is_ascii_whitespace())
                .is_some_and(|byte| matches!(byte, b',' | b']' | b'}'))
        {
            let output = output.get_or_insert_with(|| String::with_capacity(text.len()));
            output.push_str(&text[copied..offset]);
            output.push_str("null");
            copied = offset + 3;
        }
        if !byte.is_ascii_whitespace() {
            previous = Some(byte);
        }
    }
    let mut output = output?;
    output.push_str(&text[copied..]);
    Some(output)
}

fn starts_any(text: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| text.starts_with(prefix))
}

pub(super) fn technical_field(field: &str) -> bool {
    let camel_id = field
        .strip_suffix("Id")
        .or_else(|| field.strip_suffix("ID"))
        .is_some_and(|stem| stem.ends_with(|ch: char| ch.is_ascii_lowercase()));
    let field = field.to_ascii_lowercase();
    if camel_id || field.ends_with("_id") || field.ends_with("-id") {
        return true;
    }
    matches!(
        field.as_str(),
        "m_name"
            | "key"
            | "keys"
            | "id"
            | "guid"
            | "hash"
            | "path"
            | "url"
            | "uri"
            | "code"
            | "shader"
            | "namespace"
            | "assembly"
            | "class"
            | "tag"
            | "m_tagstring"
            | "address"
            | "addressable"
            | "locale"
            | "language"
            | "term"
            | "sheet"
            | "filename"
            | "file_name"
            | "sprite"
            | "icon"
            | "event"
            | "eventname"
            | "m_eventname"
            | "m_spriteasset"
    ) || [
        "path",
        "guid",
        "filename",
        "hash",
        "address",
        "url",
        "key",
        "identifier",
    ]
    .iter()
    .any(|suffix| field.ends_with(suffix))
}

fn locale_tag(value: &str) -> Option<String> {
    let value = value.trim().replace('_', "-").to_ascii_lowercase();
    let mut parts = value.split('-');
    let language = parts.next()?;
    if !(language.len() == 2 || (language.len() == 3 && value.contains('-')))
        || !language.bytes().all(|c| c.is_ascii_lowercase())
        || !parts.all(|part| {
            (2..=8).contains(&part.len()) && part.bytes().all(|c| c.is_ascii_alphanumeric())
        })
    {
        return None;
    }
    Some(value)
}

fn locale_index<'a>(
    source: Option<&str>,
    tags: impl IntoIterator<Item = &'a str>,
    locale_key: Option<LocaleKey<'_>>,
) -> Option<usize> {
    let normalize = |s: &str| s.trim().replace('_', "-").to_ascii_lowercase();
    let source_label = source?;
    let source_key = locale_key.and_then(|key| key(source_label));
    let source = normalize(source_label);
    let base = source.split('-').next()?;
    let mut exact = None;
    let mut related = None;
    let mut ambiguous = false;
    for (index, tag) in tags.into_iter().enumerate() {
        let tag_label = tag;
        let tag = normalize(tag_label);
        if tag == source && exact.replace(index).is_some() {
            return None;
        }
        // A base locale can select its only table variant. Two distinct
        // explicit variants are never treated as interchangeable.
        let alias = source_key.as_ref().is_some_and(|source_key| {
            // A locale name can match a code. Keep explicitly different
            // regional/script tags distinct even if a caller groups them.
            (locale_tag(&source).is_none() || locale_tag(&tag).is_none())
                && locale_key.and_then(|key| key(tag_label)).as_ref() == Some(source_key)
        });
        if (tag == base || source == base && tag.split('-').next() == Some(base) || alias)
            && related.replace(index).is_some()
        {
            ambiguous = true;
        }
    }
    exact.or(if ambiguous { None } else { related })
}

fn unity_string_table_matches(
    source: Option<&str>,
    tag: &str,
    locale_key: Option<LocaleKey<'_>>,
) -> bool {
    let Some(source) = source else {
        return false;
    };
    // Match explicit variants exactly when multiple separate tables
    // could exist. A base table also serves an explicitly regional source.
    let tag_key = tag.replace('_', "-");
    let source_key = source.replace('_', "-");
    let known_alias = locale_tag(source).is_none()
        && locale_key.is_some_and(|key| {
            key(source).is_some_and(|source| key(tag).as_ref() == Some(&source))
        });
    known_alias
        || source_key.eq_ignore_ascii_case(&tag_key)
        || !tag_key.contains('-')
            && source_key
                .split('-')
                .next()
                .is_some_and(|base| base.eq_ignore_ascii_case(&tag_key))
}

pub(super) fn match_locale_group(
    group: &LocaleGroup,
    source_locale: Option<&str>,
    locale_key: Option<LocaleKey<'_>>,
) -> Option<usize> {
    match group {
        LocaleGroup::Table { tags, .. } => {
            locale_index(source_locale, tags.iter().map(String::as_str), locale_key)
        }
        LocaleGroup::Single { tag, .. } => locale_index(source_locale, [tag.as_str()], locale_key),
        LocaleGroup::UnityStringTable { tag, .. } => {
            unity_string_table_matches(source_locale, tag, locale_key).then_some(0)
        }
    }
}

#[derive(Clone, Copy)]
enum FieldChoice {
    Keep,
    Skip,
    Guard(LocaleGuard),
}

pub(super) struct ObjectText<'a, 'b> {
    pub scan: &'a mut Scan<'b>,
    pub file: &'a Arc<FileLocation>,
    pub id: i64,
}

impl ObjectText<'_, '_> {
    fn add(&mut self, field: &str, source: Source, text: &str) {
        let _ = self.scan.add(self.file, self.id, field, source, text);
    }

    pub fn display(
        &mut self,
        field: &str,
        source: Source,
        result: Result<Option<TypeValue>, IssueKind>,
    ) {
        let decoded = matches!(result, Ok(Some(TypeValue::String(_))));
        let outcome = match result {
            Ok(Some(TypeValue::String(text))) => {
                self.scan.add(self.file, self.id, field, source, &text)
            }
            Ok(_) => {
                self.issue(IssueKind::MissingTextField);
                Err(IssueKind::MissingTextField)
            }
            Err(kind) => {
                self.issue(kind);
                Err(kind)
            }
        };
        let stats = self.scan.report.display.entry(source).or_default();
        stats.found += 1;
        stats.decoded += usize::from(decoded);
        match outcome {
            Ok(true) => stats.retained += 1,
            Ok(false) => stats.rejected += 1,
            Err(kind) => *stats.failed.entry(kind).or_default() += 1,
        }
    }

    fn skip_artifact(&mut self, kind: PlainArtifact, text: &str) {
        let (files, lines) = self.scan.report.plain_artifacts.entry(kind).or_default();
        *files += 1;
        *lines += text.lines().count();
    }

    fn record_locale(&mut self, tag: &str) {
        if tag.len() <= 64 && self.scan.report.locales.len() < 128 {
            self.scan.report.locales.insert(tag.to_owned());
        }
    }

    fn issue(&mut self, kind: IssueKind) {
        self.scan.issue(self.file, kind);
    }

    // A suffix like "_id" is a locale only when another field supplies a
    // different recognized locale for the same stem.
    fn localized_fields<'a>(
        &mut self,
        fields: impl IntoIterator<Item = &'a str>,
    ) -> BTreeMap<&'a str, FieldChoice> {
        let key = self.scan.options.locale_key;
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        for field in fields {
            if field.len() > 128 {
                continue;
            }
            if let Some((stem, tag)) = field.match_indices(['_', '-']).find_map(|(at, _)| {
                let stem = &field[..at];
                (!stem.is_empty() && !technical_field(stem))
                    .then(|| header_locale(&field[at + 1..], key))
                    .flatten()
                    .map(|tag| (stem, tag))
            }) {
                groups.entry(stem).or_default().push((field, tag));
            }
        }
        let mut selected = BTreeMap::new();
        for group in groups.into_values().filter(|group| {
            group.iter().any(|(field, _)| technical_field(field))
                && group.iter().any(|(_, tag)| tag != &group[0].1)
        }) {
            for (_, tag) in &group {
                self.record_locale(tag);
            }
            if self.scan.can_stage() {
                let tags = group.iter().map(|(_, tag)| tag.clone()).collect();
                if let Some(group_id) = self.scan.register_group(LocaleGroup::Table {
                    file: self.file.clone(),
                    tags,
                }) {
                    selected.extend(group.into_iter().enumerate().map(|(i, (name, _))| {
                        (
                            name,
                            FieldChoice::Guard(LocaleGuard {
                                group: group_id,
                                index: i,
                            }),
                        )
                    }));
                    continue;
                }
            }
            let column = locale_index(
                self.scan.options.source_locale,
                group.iter().map(|(_, tag)| tag.as_str()),
                key,
            );
            if column.is_none() {
                self.issue(IssueKind::SourceLocaleUnavailable);
            }
            selected.extend(group.into_iter().enumerate().map(|(i, (name, _))| {
                (
                    name,
                    if column == Some(i) {
                        FieldChoice::Keep
                    } else {
                        FieldChoice::Skip
                    },
                )
            }));
        }
        selected
    }

    pub fn text_asset(&mut self, name: &str, bytes: &[u8]) {
        let extension = name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase());
        if matches!(
            extension.as_deref(),
            Some("js" | "cs" | "lua" | "xml" | "shader" | "hlsl" | "cginc" | "dll" | "bytes")
        ) || name.starts_with("LineBreaking ")
        // TextMesh Pro's lists of characters.
        {
            return;
        }
        let utf16;
        let text = if let Some(raw) = bytes
            .strip_prefix(&[0xff, 0xfe])
            .or_else(|| bytes.strip_prefix(&[0xfe, 0xff]))
        {
            let to_u16 = if bytes[0] == 0xff {
                u16::from_le_bytes
            } else {
                u16::from_be_bytes
            };
            let (chunks, remainder) = raw.as_chunks::<2>();
            if !remainder.is_empty() {
                self.issue(IssueKind::InvalidData);
                return;
            }
            let Ok(decoded) = char::decode_utf16(chunks.iter().copied().map(to_u16))
                .collect::<Result<String, _>>()
            else {
                self.issue(IssueKind::InvalidData);
                return;
            };
            utf16 = decoded;
            &utf16
        } else {
            let Ok(decoded) =
                std::str::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes))
            else {
                // Unity uses TextAsset for binary assets as well.
                return;
            };
            decoded
        };
        if text.contains('\0')
            || text.lines().take(20).any(|line| {
                starts_any(
                    line.trim_start(),
                    [
                        "Shader \"",
                        "CGPROGRAM",
                        "HLSLPROGRAM",
                        "#include ",
                        "using UnityEngine",
                        "<?xml",
                        "<!DOCTYPE",
                        "#!/",
                    ]
                    .as_slice(),
                )
            })
        {
            return;
        }
        if let Some(kind) = plain_artifact(text) {
            self.skip_artifact(kind, text);
            return;
        }
        let first = text.trim_start();
        if extension.as_deref() == Some("json") || first.starts_with(['{', '[']) {
            match text_asset_json(text) {
                Ok(value) => {
                    if skeleton(&value) {
                        self.skip_artifact(PlainArtifact::Animation, text);
                    } else {
                        self.json(&value, "", 0, Source::TextAssetJson);
                    }
                    return;
                }
                Err(_) if extension.as_deref() == Some("json") || first.starts_with('{') => {
                    self.issue(IssueKind::InvalidData);
                    return;
                }
                Err(_) => {}
            }
        }
        if numbered_tsv(text) {
            self.csv(text, b'\t', true);
            return;
        }
        if let Some(delimiter) =
            csv_delimiter(text, extension.as_deref(), self.scan.options.locale_key)
        {
            self.csv(text, delimiter, false);
            return;
        }
        if super::bracketed::collect(text, |line, text| {
            self.add(&format!("line {line}"), Source::TextAssetScript, text);
        }) {
            return;
        }
        for (line, text) in text.lines().enumerate() {
            self.add(&format!("line {}", line + 1), Source::TextAssetPlain, text);
        }
    }

    fn csv(&mut self, text: &str, delimiter: u8, numeric_keys: bool) {
        let mut reader = csv_builder(delimiter, true).from_reader(text.as_bytes());
        let mut header = csv::StringRecord::new();
        match reader.read_record(&mut header) {
            Ok(true) => {}
            Ok(false) | Err(_) => return,
        }
        let paired = if numeric_keys {
            BTreeMap::new()
        } else {
            self.localized_fields(header.iter())
        };
        let tags: Vec<_> = header
            .iter()
            .enumerate()
            // An initial id column names the record in generic data tables.
            // Later id columns can be an explicitly labeled locale.
            .map(|(index, label)| {
                if numeric_keys
                    || paired.contains_key(label)
                    || index == 0 && technical_field(label)
                {
                    None
                } else {
                    header_locale(label, self.scan.options.locale_key)
                }
            })
            .collect();
        let locale_count = tags.iter().flatten().count();
        // A code in an arbitrary header is weak evidence. Require two locale
        // columns, or a locale alongside a key/id header.
        let columns = || {
            header
                .iter()
                .zip(&tags)
                .filter(|(label, tag)| tag.is_none() && !paired.contains_key(*label))
        };
        let others = columns()
            .filter(|(label, _)| !label.trim().is_empty() && !technical_field(label))
            .count();
        let localized = language_table(locale_count, others)
            && (locale_count > 1 || columns().any(|(label, _)| technical_field(label)));
        let mut staged_csv_group = None;
        let selected = if localized {
            for tag in tags.iter().flatten() {
                self.record_locale(tag);
            }
            if self.scan.can_stage() {
                let table_tags = tags
                    .iter()
                    .map(|tag| tag.clone().unwrap_or_default())
                    .collect();
                staged_csv_group = self.scan.register_group(LocaleGroup::Table {
                    file: self.file.clone(),
                    tags: table_tags,
                });
                if staged_csv_group.is_none() {
                    return;
                }
                None
            } else {
                let selected = locale_index(
                    self.scan.options.source_locale,
                    tags.iter().map(|tag| tag.as_deref().unwrap_or("")),
                    self.scan.options.locale_key,
                );
                if selected.is_none() {
                    self.issue(IssueKind::SourceLocaleUnavailable);
                    return;
                }
                selected
            }
        } else {
            None
        };
        // A schema-like first row supplies names. Keep the first row as data
        // when no header can be recognized.
        let named = !numeric_keys
            && (localized || !paired.is_empty() || header.iter().any(technical_field));
        let mut record = csv::StringRecord::new();
        let mut row = 0usize;
        loop {
            let current: &csv::StringRecord = if row == 0 && !named {
                &header
            } else {
                match reader.read_record(&mut record) {
                    Ok(true) => &record,
                    Ok(false) => break,
                    Err(_) => {
                        self.issue(IssueKind::InvalidData);
                        return;
                    }
                }
            };
            for (column, value) in current.iter().enumerate() {
                let label = header.get(column);
                let choice = label.and_then(|label| paired.get(label).copied());
                let (guard, source) = match choice {
                    Some(FieldChoice::Keep) => (None, Source::TextAssetLocale),
                    Some(FieldChoice::Skip) => continue,
                    Some(FieldChoice::Guard(guard)) => (Some(guard), Source::TextAssetLocale),
                    None => {
                        if let Some(group) = staged_csv_group {
                            if tags.get(column).and_then(Option::as_ref).is_some() {
                                (
                                    Some(LocaleGuard {
                                        group,
                                        index: column,
                                    }),
                                    Source::TextAssetLocale,
                                )
                            } else {
                                continue;
                            }
                        } else {
                            let skip = (numeric_keys && column == 0 && decimal_key(value))
                                || selected.is_some_and(|selected| selected != column)
                                || (selected.is_none()
                                    && named
                                    && label.is_some_and(technical_field));
                            if skip {
                                continue;
                            }
                            (
                                None,
                                if localized {
                                    Source::TextAssetLocale
                                } else {
                                    Source::TextAssetCsv
                                },
                            )
                        }
                    }
                };
                if let Some(guard) = guard {
                    self.scan.push_guard(guard);
                }
                self.add(
                    &format!(
                        "row {}, column {}",
                        row + 1 + usize::from(named),
                        column + 1
                    ),
                    source,
                    value,
                );
                if guard.is_some() {
                    self.scan.pop_guard();
                }
            }
            row += 1;
        }
    }

    fn json(&mut self, value: &Value, path: &str, depth: usize, mut source: Source) {
        if depth == 48 || path.len() > super::MAX_FIELD_BYTES {
            self.issue(IssueKind::Limit);
            return;
        }
        match value {
            Value::String(text) => self.add(path, source, text),
            Value::Array(values) => {
                for (index, value) in values.iter().enumerate() {
                    self.json(value, &format!("{path}/{index}"), depth + 1, source);
                }
            }
            Value::Object(fields) => {
                let mut pushed_object_guard = false;
                if let Some(tag) = fields
                    .get("locale")
                    .or_else(|| fields.get("language"))
                    .and_then(Value::as_str)
                    .and_then(|label| header_locale(label, self.scan.options.locale_key))
                {
                    self.record_locale(&tag);
                    if self.scan.can_stage() {
                        if let Some(group) = self.scan.register_group(LocaleGroup::Single {
                            file: self.file.clone(),
                            tag,
                        }) {
                            self.scan.push_guard(LocaleGuard { group, index: 0 });
                            pushed_object_guard = true;
                            source = Source::TextAssetLocale;
                        } else {
                            return;
                        }
                    } else {
                        if self.scan.options.source_locale.is_none() {
                            self.issue(IssueKind::SourceLocaleUnavailable);
                        }
                        if locale_index(
                            self.scan.options.source_locale,
                            [tag.as_str()],
                            self.scan.options.locale_key,
                        )
                        .is_none()
                        {
                            return;
                        }
                        source = Source::TextAssetLocale;
                    }
                }
                let paired = self.localized_fields(fields.iter().filter_map(|(key, value)| {
                    matches!(value, Value::String(_) | Value::Array(_) | Value::Object(_))
                        .then_some(key.as_str())
                }));
                let tags: Vec<_> = fields
                    .keys()
                    .filter(|key| !technical_field(key) && !paired.contains_key(key.as_str()))
                    .filter_map(|key| {
                        header_locale(key, self.scan.options.locale_key).map(|tag| (key, tag))
                    })
                    .collect();
                let others = fields
                    .keys()
                    .filter(|key| !technical_field(key) && !paired.contains_key(key.as_str()))
                    .count()
                    - tags.len();
                let localized = tags.len() > 1 && language_table(tags.len(), others);
                let mut staged_obj_group = None;
                let selected = if localized {
                    for (_, tag) in &tags {
                        self.record_locale(tag);
                    }
                    if self.scan.can_stage() {
                        let table_tags = tags.iter().map(|(_, tag)| tag.clone()).collect();
                        staged_obj_group = self.scan.register_group(LocaleGroup::Table {
                            file: self.file.clone(),
                            tags: table_tags,
                        });
                        None
                    } else {
                        let index = locale_index(
                            self.scan.options.source_locale,
                            tags.iter().map(|(_, tag)| tag.as_str()),
                            self.scan.options.locale_key,
                        );
                        if index.is_none() {
                            self.issue(IssueKind::SourceLocaleUnavailable);
                        }
                        index.map(|index| tags[index].0)
                    }
                } else {
                    None
                };
                for (key, value) in fields {
                    let choice = paired.get(key.as_str()).copied();
                    let (guard, child_source) = match choice {
                        Some(FieldChoice::Keep) => (None, Source::TextAssetLocale),
                        Some(FieldChoice::Skip) => continue,
                        Some(FieldChoice::Guard(guard)) => (Some(guard), Source::TextAssetLocale),
                        None if localized => {
                            if let Some(group) = staged_obj_group {
                                if let Some(index) = tags.iter().position(|(k, _)| *k == key) {
                                    (Some(LocaleGuard { group, index }), Source::TextAssetLocale)
                                } else {
                                    continue;
                                }
                            } else if selected == Some(key) {
                                (None, Source::TextAssetLocale)
                            } else {
                                continue;
                            }
                        }
                        None => {
                            if technical_field(key) {
                                continue;
                            }
                            (None, source)
                        }
                    };
                    if let Some(guard) = guard {
                        self.scan.push_guard(guard);
                    }
                    self.json(value, &pointer(path, key), depth + 1, child_source);
                    if guard.is_some() {
                        self.scan.pop_guard();
                    }
                }
                if pushed_object_guard {
                    self.scan.pop_guard();
                }
            }
            _ => {}
        }
    }

    pub fn script(&mut self, value: &TypeValue, identity: Option<(&str, &str)>) {
        if matches!(
            identity,
            Some((
                "UnityEngine.Localization.Tables",
                "AssetTable" | "SharedTableData"
            ))
        ) {
            return;
        }
        let table = member(value, "m_TableData");
        if matches!(
            identity,
            Some(("UnityEngine.Localization.Tables", "StringTable"))
        ) || table.is_some() && member(value, "m_LocaleId").is_some()
        {
            self.unity_localization(value);
            return;
        }
        let i2_source = member(value, "mSource").unwrap_or(value);
        if matches!(
            identity,
            Some(("I2.Loc", "LanguageSource" | "LanguageSourceAsset"))
        ) || member(i2_source, "mLanguages").is_some() && member(i2_source, "mTerms").is_some()
        {
            self.i2(i2_source);
            return;
        }
        let source = match identity {
            Some(("UnityEngine.UI", "Text")) => Source::Ugui,
            Some(("TMPro", "TextMeshPro" | "TextMeshProUGUI" | "TMP_Text")) => Source::TextMeshPro,
            None if member(value, "m_Text").is_some() && member(value, "m_FontData").is_some() => {
                Source::Ugui
            }
            None if member(value, "m_text").is_some()
                && member(value, "m_fontAsset").is_some()
                && member(value, "m_fontSize").is_some() =>
            {
                Source::TextMeshPro
            }
            _ => Source::ScriptField,
        };
        let field = match source {
            Source::Ugui => "m_Text",
            Source::TextMeshPro => "m_text",
            _ => "",
        };
        if field.is_empty() {
            self.script_fields(value, &mut String::new(), 0);
        } else if let Some(TypeValue::String(text)) = member(value, field) {
            self.add(field, source, text);
        }
    }

    fn unity_localization(&mut self, value: &TypeValue) {
        let tag = member(value, "m_LocaleId").and_then(|locale| match locale {
            TypeValue::String(code) => Some(code.as_str()),
            _ => str_member(locale, "m_Code"),
        });
        // StringTable is one file/object per locale, so missing source
        // information must not turn it into a generic script-field scan.
        let Some(tag) = tag else {
            self.issue(IssueKind::SourceLocaleUnavailable);
            return;
        };
        self.record_locale(tag);
        if self.scan.can_stage() {
            let Some(group) = self.scan.register_group(LocaleGroup::UnityStringTable {
                file: self.file.clone(),
                tag: tag.to_owned(),
            }) else {
                return;
            };
            self.scan.push_guard(LocaleGuard { group, index: 0 });
            for (index, entry) in array_member(value, "m_TableData").iter().enumerate() {
                if let Some(text) = str_member(entry, "m_Localized") {
                    self.add(
                        &format!("m_TableData[{index}].m_Localized"),
                        Source::UnityLocalization,
                        text,
                    );
                }
            }
            self.scan.pop_guard();
            return;
        }
        if self.scan.options.source_locale.is_none() {
            self.issue(IssueKind::SourceLocaleUnavailable);
            return;
        }
        if !unity_string_table_matches(
            self.scan.options.source_locale,
            tag,
            self.scan.options.locale_key,
        ) {
            return;
        }
        for (index, entry) in array_member(value, "m_TableData").iter().enumerate() {
            if let Some(text) = str_member(entry, "m_Localized") {
                self.add(
                    &format!("m_TableData[{index}].m_Localized"),
                    Source::UnityLocalization,
                    text,
                );
            }
        }
    }

    fn i2(&mut self, value: &TypeValue) {
        let languages = array_member(value, "mLanguages");
        for tag in languages.iter().filter_map(|lang| str_member(lang, "Code")) {
            self.record_locale(tag);
        }
        if self.scan.can_stage() {
            let tags: Vec<String> = languages
                .iter()
                .map(|lang| str_member(lang, "Code").unwrap_or("").to_owned())
                .collect();
            let Some(group) = self.scan.register_group(LocaleGroup::Table {
                file: self.file.clone(),
                tags: tags.clone(),
            }) else {
                return;
            };
            for (index, term) in array_member(value, "mTerms").iter().enumerate() {
                if !matches!(
                    member(term, "TermType"),
                    None | Some(TypeValue::Signed(0) | TypeValue::Unsigned(0))
                ) {
                    continue;
                }
                for (column, code) in tags.iter().enumerate() {
                    if code.is_empty() {
                        continue;
                    }
                    self.scan.push_guard(LocaleGuard {
                        group,
                        index: column,
                    });
                    for field in ["Languages", "Languages_Touch"] {
                        if let Some(TypeValue::String(text)) = array_member(term, field).get(column)
                        {
                            self.add(
                                &format!("mTerms[{index}].{field}[{column}]"),
                                Source::I2Localization,
                                text,
                            );
                        }
                    }
                    self.scan.pop_guard();
                }
            }
            return;
        }
        let Some(column) = locale_index(
            self.scan.options.source_locale,
            languages
                .iter()
                .map(|lang| str_member(lang, "Code").unwrap_or("")),
            self.scan.options.locale_key,
        ) else {
            self.issue(IssueKind::SourceLocaleUnavailable);
            return;
        };
        for (index, term) in array_member(value, "mTerms").iter().enumerate() {
            if !matches!(
                member(term, "TermType"),
                None | Some(TypeValue::Signed(0) | TypeValue::Unsigned(0))
            ) {
                continue;
            }
            for field in ["Languages", "Languages_Touch"] {
                if let Some(TypeValue::String(text)) = array_member(term, field).get(column) {
                    self.add(
                        &format!("mTerms[{index}].{field}[{column}]"),
                        Source::I2Localization,
                        text,
                    );
                }
            }
        }
    }

    fn script_fields(&mut self, value: &TypeValue, path: &mut String, depth: usize) {
        if depth == 48 || path.len() > super::MAX_FIELD_BYTES {
            self.issue(IssueKind::Limit);
            return;
        }
        let parent = path.len();
        match value {
            TypeValue::String(text) => self.add(path, Source::ScriptField, text),
            TypeValue::Object(fields) => {
                let paired = self.localized_fields(fields.iter().filter_map(|field| {
                    can_hold_text(&field.value).then_some(field.name.as_str())
                }));
                for field in fields {
                    if !can_hold_text(&field.value) {
                        continue;
                    }
                    let guard = match paired.get(field.name.as_str()).copied() {
                        Some(FieldChoice::Keep) => None,
                        Some(FieldChoice::Skip) => continue,
                        Some(FieldChoice::Guard(guard)) => Some(guard),
                        None if technical_field(&field.name) => continue,
                        None => None,
                    };
                    if let Some(guard) = guard {
                        self.scan.push_guard(guard);
                    }
                    push_pointer(path, &field.name);
                    self.script_fields(&field.value, path, depth + 1);
                    path.truncate(parent);
                    if guard.is_some() {
                        self.scan.pop_guard();
                    }
                }
            }
            TypeValue::Array(values) => {
                for (index, value) in values.iter().enumerate() {
                    if can_hold_text(value) {
                        let _ = write!(path, "/{index}");
                        self.script_fields(value, path, depth + 1);
                        path.truncate(parent);
                    }
                }
            }
            TypeValue::Map(entries) => {
                for (index, entry) in entries.iter().enumerate() {
                    if can_hold_text(&entry.value) {
                        let _ = write!(path, "/{index}/value");
                        self.script_fields(&entry.value, path, depth + 1);
                        path.truncate(parent);
                    }
                }
            }
            _ => {}
        }
    }
}

fn can_hold_text(value: &TypeValue) -> bool {
    matches!(
        value,
        TypeValue::String(_) | TypeValue::Object(_) | TypeValue::Array(_) | TypeValue::Map(_)
    )
}

fn pointer(prefix: &str, field: &str) -> String {
    let mut path = prefix.to_owned();
    push_pointer(&mut path, field);
    path
}

fn push_pointer(path: &mut String, field: &str) {
    path.push('/');
    if field.contains(['~', '/']) {
        for c in field.chars() {
            match c {
                '~' => path.push_str("~0"),
                '/' => path.push_str("~1"),
                _ => path.push(c),
            }
        }
    } else {
        path.push_str(field);
    }
}

// A Spine skeleton. Its strings name bones, skins and images.
fn skeleton(value: &Value) -> bool {
    value.get("bones").is_some_and(Value::is_array)
        && (value.get("skeleton").is_some_and(Value::is_object)
            || value.get("slots").is_some_and(Value::is_array))
}

// A Spine or libGDX texture atlas: an image's name, then its size.
fn texture_atlas(text: &str) -> bool {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    lines.next().is_some_and(|image| image.contains('.'))
        && lines
            .next()
            .and_then(|line| line.strip_prefix("size:")?.split_once(','))
            .is_some_and(|(width, height)| {
                [width, height]
                    .iter()
                    .all(|side| side.trim().parse::<u32>().is_ok())
            })
}

// A long ordered list of single tokens or a file dominated by timestamps
// is machine-facing data. Unstructured prose, including lists of choices
// and dialogue with occasional timestamps, goes through the usual filter.
fn plain_artifact(text: &str) -> Option<PlainArtifact> {
    if texture_atlas(text) {
        return Some(PlainArtifact::Animation);
    }
    let mut rows = 0;
    let mut tokens = 0;
    let mut sorted = 0;
    let mut logs = 0;
    let mut source_declarations = 0;
    let mut previous = None::<String>;
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(1024)
    {
        if rows < 12
            && line
                .trim_start_matches(['#', '/', '*', ' '])
                .starts_with("SPDX-License-Identifier:")
        {
            return Some(PlainArtifact::LicenseMetadata);
        }
        rows += 1;
        let time = line.trim_start_matches('[').as_bytes();
        logs += usize::from(
            matches!(time, [y1, y2, y3, y4, b'-' | b'/', m1, m2, b'-' | b'/', d1, d2, b' ' | b'T', h1, h2, b':', ..]
            if [y1,y2,y3,y4,m1,m2,d1,d2,h1,h2].iter().all(|b| b.is_ascii_digit())),
        );
        let declaration = line
            .strip_prefix("using ")
            .or_else(|| line.strip_prefix("import "))
            .or_else(|| line.strip_prefix("package "));
        source_declarations += usize::from(
            declaration.is_some_and(|value| {
                value.ends_with(';') && value.contains('.') && !value.contains(char::is_whitespace)
            }) || line.starts_with("def ") && line.contains('(') && line.ends_with("):"),
        );
        if line.len() <= 96 && line.chars().all(|c| c.is_alphabetic() || c == '-') {
            tokens += 1;
            let token = line.to_lowercase();
            sorted += usize::from(previous.as_ref().is_none_or(|last| last <= &token));
            previous = Some(token);
        }
    }
    if rows >= 24 && logs * 5 >= rows * 4 {
        return Some(PlainArtifact::Log);
    }
    if source_declarations >= 3 {
        return Some(PlainArtifact::SourceCode);
    }
    if rows >= 128 && tokens * 100 >= rows * 98 && sorted * 100 >= tokens * 98
        || grouped_word_list(text)
    {
        return Some(PlainArtifact::WordList);
    }
    None
}

// Some lexical lists include combining marks or use collation that does
// not match UTF-8 order. Require many short entries distributed across
// stable runs of initials over the whole file. Unspaced dialogue in scene
// order does not have those runs.
fn grouped_word_list(text: &str) -> bool {
    const MIN_ROWS: usize = 4096;
    if text.len() < MIN_ROWS * 2 {
        return false;
    }
    let mut initials = BTreeMap::<char, (usize, usize)>::new();
    let (mut rows, mut short, mut compact, mut letter_starts, mut runs) = (0, 0, 0, 0, 0);
    let mut previous = None;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Some(initial) = line.chars().next() else {
            continue;
        };
        let initial = initial.to_lowercase().next().unwrap_or(initial);
        rows += 1;
        short += usize::from(line.chars().take(17).count() <= 16);
        compact += usize::from(!line.contains(|ch: char| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    ',' | ';' | ':' | '=' | '|' | '[' | ']' | '{' | '}' | '<' | '>'
                )
        }));
        letter_starts += usize::from(initial.is_alphabetic());
        let (count, groups) = initials.entry(initial).or_default();
        *count += 1;
        if previous != Some(initial) {
            *groups += 1;
            runs += 1;
            previous = Some(initial);
        }
        // Hundreds of unrelated initials or frequent alternation are
        // already enough to rule out a grouped list.
        if initials.len() > 256 || runs > 2048 {
            return false;
        }
    }
    let one_group: usize = initials
        .values()
        .filter(|(_, groups)| *groups == 1)
        .map(|(count, _)| count)
        .sum();
    rows >= MIN_ROWS
        && initials.len() >= 16
        && short * 100 >= rows * 95
        && compact * 100 >= rows * 98
        && letter_starts * 100 >= rows * 99
        && runs <= 5 * initials.len()
        && one_group * 4 >= rows * 3
}

fn csv_builder(delimiter: u8, flexible: bool) -> &'static csv::ReaderBuilder {
    use std::sync::OnceLock;
    static COMMA_FLEX: OnceLock<csv::ReaderBuilder> = OnceLock::new();
    static TAB_FLEX: OnceLock<csv::ReaderBuilder> = OnceLock::new();
    static SEMI_FLEX: OnceLock<csv::ReaderBuilder> = OnceLock::new();
    static COMMA_STRICT: OnceLock<csv::ReaderBuilder> = OnceLock::new();
    static TAB_STRICT: OnceLock<csv::ReaderBuilder> = OnceLock::new();
    static SEMI_STRICT: OnceLock<csv::ReaderBuilder> = OnceLock::new();

    let make = |delim: u8, flex: bool| {
        let mut builder = csv::ReaderBuilder::new();
        builder.delimiter(delim).flexible(flex).has_headers(false);
        builder
    };
    match (delimiter, flexible) {
        (b',', true) => COMMA_FLEX.get_or_init(|| make(b',', true)),
        (b'\t', true) => TAB_FLEX.get_or_init(|| make(b'\t', true)),
        (b';', true) => SEMI_FLEX.get_or_init(|| make(b';', true)),
        (b',', false) => COMMA_STRICT.get_or_init(|| make(b',', false)),
        (b'\t', false) => TAB_STRICT.get_or_init(|| make(b'\t', false)),
        (b';', false) => SEMI_STRICT.get_or_init(|| make(b';', false)),
        _ => COMMA_FLEX.get_or_init(|| make(b',', true)),
    }
}

fn csv_delimiter(
    text: &str,
    extension: Option<&str>,
    locale_key: Option<LocaleKey<'_>>,
) -> Option<u8> {
    match extension {
        Some("tsv") => return Some(b'\t'),
        Some("csv") => return Some(b','),
        _ => {}
    }
    let bytes = text.as_bytes();
    memchr::memchr2(b'\n', b'\r', bytes)?;
    // Unity usually strips the extension. Only infer a table if the first
    // records have a consistent shape and a recognizable header.
    let mut record = csv::StringRecord::new();
    b",\t;".iter().copied().find(|&delimiter| {
        if memchr::memchr(delimiter, bytes).is_none() {
            return false;
        }
        let mut reader = csv_builder(delimiter, false).from_reader(bytes);
        if !matches!(reader.read_record(&mut record), Ok(true)) {
            return false;
        }
        let valid_header = record.len() > 1
            && (record.iter().any(technical_field)
                || record
                    .iter()
                    .filter(|s| header_locale(s, locale_key).is_some())
                    .count()
                    > 1);
        valid_header && matches!(reader.read_record(&mut record), Ok(true))
    })
}

// Some stripped TextAssets store a numeric key followed by text cells
// without a header. Require a run of distinct keys and consistent columns
// before treating a tab as a separator rather than display whitespace.
fn numbered_tsv(text: &str) -> bool {
    let mut rows = text.lines().filter(|line| !line.trim().is_empty()).take(12);
    let Some(first) = rows.next() else {
        return false;
    };
    if !first.contains('\t') {
        return false;
    }
    let mut keys = BTreeSet::new();
    let columns = first.bytes().filter(|b| *b == b'\t').count();
    let matched = std::iter::once(first).chain(rows).all(|line| {
        let (key, _) = line.split_once('\t').unwrap_or_default();
        decimal_key(key)
            && line.bytes().filter(|b| *b == b'\t').count() == columns
            && keys.insert(key)
    });
    matched && keys.len() >= 8
}

fn decimal_key(key: &str) -> bool {
    (1..=16).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_digit())
}

// Short field names can look like language codes: `No`, `id`, `up`. In a
// table of languages, the languages are most of what there is.
fn language_table(locales: usize, others: usize) -> bool {
    locales > 0 && others <= locales + 1
}

fn header_locale(header: &str, locale_key: Option<LocaleKey<'_>>) -> Option<String> {
    let header = header.trim();
    if header.len() > 64 {
        return None;
    }
    // `mag-hp` has the form of a language tag, so ask for a known language.
    let tag = |label: &str| {
        locale_tag(label).filter(|tag| {
            locale_key.is_none_or(|key| {
                key(tag).is_some() || tag.split('-').next().and_then(key).is_some()
            })
        })
    };
    tag(header)
        .or_else(|| {
            let (_, code) = header.rsplit_once('[')?;
            tag(code.strip_suffix(']')?)
        })
        .or_else(|| locale_key.and_then(|key| key(header).map(|_| header.to_owned())))
}

pub(super) fn member<'a>(value: &'a TypeValue, name: &str) -> Option<&'a TypeValue> {
    let TypeValue::Object(fields) = value else {
        return None;
    };
    fields
        .iter()
        .find(|field| field.name == name)
        .map(|field| &field.value)
}

fn str_member<'a>(value: &'a TypeValue, name: &str) -> Option<&'a str> {
    match member(value, name)? {
        TypeValue::String(text) => Some(text),
        _ => None,
    }
}

fn array_member<'a>(value: &'a TypeValue, name: &str) -> &'a [TypeValue] {
    match member(value, name) {
        Some(TypeValue::Array(values)) => values,
        _ => &[],
    }
}
