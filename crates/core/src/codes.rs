//! Control-code validation and numbered placeholders for model requests.

mod answer_structure;
mod chrf;
mod text_codes;

pub use answer_structure::structural_garbage;
pub(crate) use answer_structure::{has_structural_garbage, AnswerStructure};
pub use chrf::score as pair_chrf;
pub(crate) use text_codes::{text_codes, TextCodes, TEXT_CODES};

use std::{borrow::Cow, collections::BTreeMap, sync::Arc};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, Default)]
pub struct EscapeBoundaries {
    pub fixed: Arc<[String]>,
    pub alignment: bool,
}

fn bare_letters(code: &str) -> bool {
    code.strip_prefix('\\')
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphabetic()))
}

impl EscapeBoundaries {
    fn matches<'a>(&self, text: &'a str) -> impl Iterator<Item = regex::Match<'a>> {
        static WITH_ALIGNMENT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(&format!(
                "(?i:</(?:LEFT|CENTER|RIGHT)>)|{}",
                text_codes().token_pattern()
            ))
            .expect("alignment escape pattern")
        });
        let pattern = if self.alignment {
            &*WITH_ALIGNMENT
        } else {
            text_codes().token_pattern()
        };
        token_matches(pattern, text)
    }

    fn can_join(&self, code: &str, suffix: &str) -> bool {
        self.fixed
            .iter()
            .any(|prefix| prefix.eq_ignore_ascii_case(code))
            && !self.fixed.iter().any(|other| {
                other.len() > code.len()
                    && other.is_char_boundary(code.len())
                    && other[..code.len()].eq_ignore_ascii_case(code)
                    && suffix
                        .get(..other.len() - code.len())
                        .is_some_and(|head| head.eq_ignore_ascii_case(&other[code.len()..]))
            })
    }

    pub(crate) fn fixed_tokens<'a>(&self, source: &'a str) -> Vec<&'a str> {
        if self.fixed.is_empty() {
            return Vec::new();
        }
        self.matches(source)
            .map(|code| code.as_str())
            .filter(|code| {
                bare_letters(code)
                    && self
                        .fixed
                        .iter()
                        .any(|prefix| prefix.eq_ignore_ascii_case(code))
            })
            .collect()
    }

    fn joined_boundaries(&self, expected: &[&str], answer: &str) -> Vec<usize> {
        if expected.is_empty() || !answer.contains('\\') {
            return Vec::new();
        }
        let mut points = Vec::new();
        for found in self.matches(answer) {
            let token = found.as_str();
            if expected.contains(&token) {
                continue;
            }
            if let Some(prefix) = expected
                .iter()
                .copied()
                .filter(|prefix| {
                    token.strip_prefix(prefix).is_some_and(|suffix| {
                        suffix
                            .as_bytes()
                            .first()
                            .is_some_and(u8::is_ascii_alphabetic)
                            && self.can_join(prefix, suffix)
                    })
                })
                .max_by_key(|prefix| prefix.len())
            {
                points.push(found.start() + prefix.len());
            }
        }
        points
    }

    pub fn spans(&self, source: &str, answer: &str) -> Vec<std::ops::Range<usize>> {
        let mut splits = self
            .joined_boundaries(&self.fixed_tokens(source), answer)
            .into_iter()
            .peekable();
        self.matches(answer)
            .map(|token| {
                let end = if splits.peek().is_some_and(|split| *split < token.end()) {
                    splits.next().expect("verified boundary")
                } else {
                    token.end()
                };
                token.start()..end
            })
            .collect()
    }

    /// Show the verified token boundary to the existing validator without
    /// inserting anything into the stored answer.
    pub fn separated<'a>(&self, source: &str, answer: &'a str) -> Cow<'a, str> {
        self.separated_tokens(&self.fixed_tokens(source), answer)
    }

    pub(crate) fn separated_tokens<'a>(&self, expected: &[&str], answer: &'a str) -> Cow<'a, str> {
        let points = self.joined_boundaries(expected, answer);
        if points.is_empty() {
            return Cow::Borrowed(answer);
        }
        let mut separated = answer.to_owned();
        for point in points.into_iter().rev() {
            separated.insert(point, ' ');
        }
        Cow::Owned(separated)
    }

    fn alignment_end(&self, token: &str) -> bool {
        self.alignment && token.starts_with("</")
    }

    pub(crate) fn restore_raw(&self, mut text: String) -> Restored {
        // These tags have an explicit delimiter even in a raw reply. Bare
        // backslash codes in raw replies still require the intact token.
        let points = if self.alignment {
            self.matches(&text)
                .filter(|m| {
                    self.alignment_end(m.as_str())
                        && text
                            .as_bytes()
                            .get(m.end())
                            .is_some_and(u8::is_ascii_alphabetic)
                })
                .map(|m| m.end())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let spaces = points.len();
        for point in points.into_iter().rev() {
            text.insert(point, ' ');
        }
        Restored { text, spaces }
    }

    pub fn raw_ok(&self, source: &str, answer: &str) -> bool {
        let separated = self.separated(source, answer);
        raw_codes_ok_with(self, source, &separated)
    }

    pub(crate) fn safe(&self, source: &str, answer: &str) -> bool {
        !answer.trim().is_empty()
            && self.raw_ok(source, answer)
            && !looks_like_meta(source, answer)
            && !has_structural_garbage(source, &self.separated(source, answer))
    }
}

#[derive(Clone)]
pub(crate) struct Restored {
    pub text: String,
    pub spaces: usize,
}

impl std::ops::Deref for Restored {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

/// Control codes matched in display order.
pub fn matches(s: &str) -> impl Iterator<Item = regex::Match<'_>> {
    token_matches(text_codes().token_pattern(), s)
}

fn token_matches<'a>(
    pattern: &'static regex::Regex,
    s: &'a str,
) -> impl Iterator<Item = regex::Match<'a>> {
    pattern.find_iter(s).filter(|m| {
        !text_codes().is_choice_prefix(m.as_str())
            || !m
                .start()
                .checked_sub(1)
                .is_some_and(|i| s.as_bytes()[i].is_ascii_alphanumeric() || s.as_bytes()[i] == b'_')
    })
}

pub fn code_scan_issue(s: &str) -> Option<&'static str> {
    (s.len() > 128 * 1024 && text_codes().could_contain_code(s))
        .then_some("control-code input exceeds 128 KiB")
}

pub(crate) fn choice_prefixes_at_start(text: &str) -> bool {
    let mut start = 0;
    for m in matches(text).filter(|m| text_codes().is_choice_prefix(m.as_str())) {
        if !text[start..m.start()].trim().is_empty() {
            return false;
        }
        start = m.end();
    }
    true
}

/// Every control-code token in source order.
pub fn code_tokens(s: &str) -> Vec<String> {
    matches(s).map(|m| m.as_str().to_string()).collect()
}

/// One marker for each occurrence, even when the source code repeats.
pub fn mask_codes(s: &str) -> (String, Vec<String>) {
    mask_with(&EscapeBoundaries::default(), s)
}

pub(crate) fn mask_with(rules: &EscapeBoundaries, s: &str) -> (String, Vec<String>) {
    let mut tokens = Vec::new();
    let mut out = String::with_capacity(s.len());
    let mut pos = 0;
    for m in rules.matches(s) {
        out.push_str(&s[pos..m.start()]);
        tokens.push(m.as_str().to_string());
        out.push_str(&format!("§{}§", tokens.len()));
        pos = m.end();
    }
    out.push_str(&s[pos..]);
    (out, tokens)
}

/// A batch row with optional protection for codes anchored to its edges.
/// Inline state changes and movable arguments still use numbered markers.
pub struct PreparedLine<'a> {
    source: &'a str,
    head: &'a str,
    core: &'a str,
    tail: &'a str,
    pub masked: String,
    pub tokens: Vec<String>,
    pub(crate) boundaries: EscapeBoundaries,
}

impl<'a> PreparedLine<'a> {
    pub fn new(source: &'a str, preserve_edges: bool) -> Self {
        Self::with_boundaries(source, preserve_edges, EscapeBoundaries::default())
    }

    pub(crate) fn with_boundaries(
        source: &'a str,
        preserve_edges: bool,
        boundaries: EscapeBoundaries,
    ) -> Self {
        let mut start = 0;
        let mut end = source.len();
        if preserve_edges {
            let engine = text_codes();
            let codes: Vec<_> = matches(source).collect();
            let mut leading = 0;
            for code in &codes {
                let raw = code.as_str();
                if !(engine.is_timing(raw)
                    || engine.is_position(raw)
                    || engine.is_choice_prefix(raw))
                    || !source[start..code.start()].trim().is_empty()
                {
                    break;
                }
                start = code.end();
                leading += 1;
            }
            for code in codes[leading..].iter().rev() {
                if !engine.is_timing(code.as_str()) || !source[code.end()..end].trim().is_empty() {
                    break;
                }
                end = code.start();
            }
        }
        let core = &source[start..end];
        let (masked, tokens) = mask_with(&boundaries, core);
        Self {
            source,
            head: &source[..start],
            core,
            tail: &source[end..],
            masked,
            tokens,
            boundaries,
        }
    }

    pub fn source(&self) -> &'a str {
        self.source
    }

    /// Recovery only: the same line with every non-movable code at either
    /// edge of the whole string (font, face, alignment, plugin state…) kept
    /// out of the request and re-attached verbatim. Movable arguments such
    /// as `%1` or `\N[1]` stay with the model. `None` when nothing more
    /// would be kept at the edges.
    pub(crate) fn with_extended_edges(&self) -> Option<Self> {
        let engine = text_codes();
        let source = self.source;
        let codes: Vec<_> = matches(source).collect();
        let (mut start, mut end, mut leading) = (0, source.len(), 0);
        for code in &codes {
            if engine.is_movable(code.as_str()) || !source[start..code.start()].trim().is_empty() {
                break;
            }
            start = code.end();
            leading += 1;
        }
        for code in codes[leading..].iter().rev() {
            if engine.is_movable(code.as_str()) || !source[code.end()..end].trim().is_empty() {
                break;
            }
            end = code.start();
        }
        if start <= self.head.len() && end >= source.len() - self.tail.len() {
            return None;
        }
        let core = &source[start..end];
        let (masked, tokens) = mask_with(&self.boundaries, core);
        Some(Self {
            source,
            head: &source[..start],
            core,
            tail: &source[end..],
            masked,
            tokens,
            boundaries: self.boundaries.clone(),
        })
    }

    pub fn core(&self) -> &'a str {
        self.core
    }

    pub fn restore(&self, reply: &str) -> Option<String> {
        self.restore_recorded(reply).map(|answer| answer.text)
    }

    pub(crate) fn restore_recorded(&self, reply: &str) -> Option<Restored> {
        self.restore_result(unmask_with(&self.boundaries, reply, &self.tokens)?)
    }

    pub fn restore_edges(&self, core: &str) -> Option<String> {
        self.restore_result(Restored {
            text: core.to_owned(),
            spaces: 0,
        })
        .map(|answer| answer.text)
    }

    pub(crate) fn restore_result(&self, core: Restored) -> Option<Restored> {
        if !display_text(self.core).trim().is_empty()
            && display_text(&self.boundaries.separated(self.core, &core))
                .trim()
                .is_empty()
        {
            return None;
        }
        let restored = format!("{}{}{}", self.head, core.text, self.tail);
        self.boundaries
            .raw_ok(self.source, &restored)
            .then_some(Restored {
                text: restored,
                spaces: core.spaces,
            })
    }
}

/// Replace control codes with separators before analyzing visible words.
pub fn display_text(s: &str) -> String {
    let mut visible = String::with_capacity(s.len());
    let mut pos = 0;
    for m in matches(s) {
        visible.push_str(&s[pos..m.start()]);
        visible.push(' ');
        pos = m.end();
    }
    visible.push_str(&s[pos..]);
    visible
}

/// A lookup escape surrounded only by formatting or whitespace.
pub(crate) fn text_key_only(text: &str) -> bool {
    if !text.contains('{') || !text.contains(['\\', '\u{1b}']) {
        return false;
    }
    static TAG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"</?[A-Za-z][A-Za-z0-9:_-]*(?:\s+[^<>\r\n]*)?/?>")
            .expect("markup tag pattern")
    });
    let text = if text.contains('\u{1b}') {
        Cow::Owned(text.replace('\u{1b}', "\\"))
    } else {
        Cow::Borrowed(text)
    };
    let mut key = false;
    let mut end = 0;
    let no_prose = |gap: &str| TAG.replace_all(gap, "").trim().is_empty();
    for token in matches(&text) {
        if !no_prose(&text[end..token.start()]) {
            return false;
        }
        key |= token
            .as_str()
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\tr{"));
        end = token.end();
    }
    key && no_prose(&text[end..])
}

fn ordered_state<'a, T, I: IntoIterator<Item = (T, &'a str)>>(
    codes: I,
) -> impl Iterator<Item = T> + use<'a, T, I> {
    codes.into_iter().filter_map(|(id, code)| {
        (!code.starts_with('§') && !text_codes().is_movable(code)).then_some(id)
    })
}

fn counts(tokens: &[String]) -> BTreeMap<&str, usize> {
    let mut counts = BTreeMap::new();
    for token in tokens {
        *counts.entry(token.as_str()).or_default() += 1;
    }
    counts
}

fn comparison_tokens(rules: &EscapeBoundaries, text: &str) -> Vec<String> {
    rules
        .matches(text)
        .map(|code| text_codes().comparison_token(code.as_str()).into_owned())
        .collect()
}

/// Validate a decoded translation (also used for legacy caches).
pub fn raw_codes_ok(original: &str, translated: &str) -> bool {
    raw_codes_ok_with(&EscapeBoundaries::default(), original, translated)
}

fn raw_codes_ok_with(rules: &EscapeBoundaries, original: &str, translated: &str) -> bool {
    if code_scan_issue(original).is_some()
        || code_scan_issue(translated).is_some()
        || !choice_prefixes_at_start(translated)
    {
        return false;
    }
    let source = comparison_tokens(rules, original);
    let result = comparison_tokens(rules, translated);
    counts(&source) == counts(&result)
        && ordered_state(source.iter().map(|t| (t, t.as_str())))
            .eq(ordered_state(result.iter().map(|t| (t, t.as_str()))))
}

/// A compact comparison key for a scan summary that retains no source text.
#[cfg(test)]
pub(crate) fn code_signature(text: &str) -> Option<String> {
    scoped_code_signature(&EscapeBoundaries::default(), text)
}

pub(crate) fn scoped_code_signature(rules: &EscapeBoundaries, text: &str) -> Option<String> {
    if code_scan_issue(text).is_some() {
        return None;
    }
    let tokens = comparison_tokens(rules, text);
    if tokens.is_empty() {
        return Some(String::new());
    }
    let signature = serde_json::json!([
        counts(&tokens),
        ordered_state(
            tokens
                .iter()
                .map(|token| token.as_str())
                .map(|token| (token, token))
        )
        .collect::<Vec<_>>(),
    ]);
    Some(crate::text::text_key(&signature.to_string()))
}

/// Decode only if each occurrence appears exactly once, with its original
/// formatting partners. Reject raw codes in a reply to a masked request.
pub fn unmask(masked: &str, tokens: &[String]) -> Option<String> {
    unmask_with(&EscapeBoundaries::default(), masked, tokens).map(|answer| answer.text)
}

pub(crate) fn unmask_with(
    rules: &EscapeBoundaries,
    masked: &str,
    tokens: &[String],
) -> Option<Restored> {
    if code_scan_issue(masked).is_some() {
        return None;
    }
    let mut seen = vec![false; tokens.len()];
    let mut order = Vec::with_capacity(tokens.len());
    let mut out = String::with_capacity(masked.len());
    let mut pos = 0;
    let mut spaces = 0;
    for m in rules.matches(masked) {
        let number = m.as_str().strip_prefix('§')?.strip_suffix('§')?;
        let index = number.parse::<usize>().ok()?.checked_sub(1)?;
        if number != (index + 1).to_string() || std::mem::replace(seen.get_mut(index)?, true) {
            return None;
        }
        out.push_str(&masked[pos..m.start()]);
        let token = tokens[index].as_str();
        out.push_str(token);
        let suffix = &masked[m.end()..];
        if (bare_letters(token) || rules.alignment_end(token))
            && suffix
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
            && !rules.can_join(token, suffix)
        {
            out.push(' ');
            spaces += 1;
        }
        order.push((index, token));
        pos = m.end();
    }
    out.push_str(&masked[pos..]);
    let original = tokens.iter().map(String::as_str).enumerate();
    (order.len() == tokens.len()
        && ordered_state(original).eq(ordered_state(order))
        && choice_prefixes_at_start(&out))
    .then_some(Restored { text: out, spaces })
}

/// Whether `text` carries a numbered marker such as `§1§`.
pub(crate) fn has_numbered_marker(text: &str) -> bool {
    static MARKER: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"§[0-9]+§").expect("marker regex"));
    MARKER.is_match(text)
}

/// Recovery only: repair one malformed numbered marker, such as `§1!` or
/// `§六§`, when it can stand only for the one marker the reply is missing.
/// Every other marker must be intact and unique, and no other section sign
/// may remain. The caller still validates the repaired reply in full.
pub(crate) fn repair_one_marker(masked: &str, markers: usize) -> Option<String> {
    static VALID: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"§([0-9]+)§").expect("marker regex"));
    static MALFORMED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"§([0-9０-９〇一二三四五六七八九十]+)(§)?")
            .expect("malformed marker regex")
    });
    let mut seen = vec![false; markers];
    let mut valid = Vec::new();
    for m in VALID.captures_iter(masked) {
        let index = m[1].parse::<usize>().ok()?.checked_sub(1)?;
        if m[1] != (index + 1).to_string() || std::mem::replace(seen.get_mut(index)?, true) {
            return None;
        }
        valid.push(m.get(0)?.range());
    }
    let mut missing = (1..=markers).filter(|number| !seen[number - 1]);
    let (Some(missing), None) = (missing.next(), missing.next()) else {
        return None;
    };
    // Look for the malformed marker only outside the intact ones.
    let mut rest = String::with_capacity(masked.len());
    let mut pos = 0;
    for range in &valid {
        rest.push_str(&masked[pos..range.start]);
        rest.extend(std::iter::repeat_n(' ', range.len()));
        pos = range.end;
    }
    rest.push_str(&masked[pos..]);
    let mut found = MALFORMED.captures_iter(&rest);
    let (Some(bad), None) = (found.next(), found.next()) else {
        return None;
    };
    let whole = bad.get(0)?;
    // An unclosed `§N` counts only before a space, punctuation or the end:
    // in `§3%` the `%` may be the model's closing sign, so it is ambiguous.
    let unclosed_ok = bad.get(2).is_some()
        || rest[whole.end()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace() || ".,!?;:…。、！？）)]」』\"'”’".contains(c));
    // Intact markers were blanked byte for byte, so offsets match `masked`.
    if !unclosed_ok
        || rest[..whole.start()].contains('§')
        || rest[whole.end()..].contains('§')
        || marker_number(&bad[1])? != missing
    {
        return None;
    }
    Some(format!(
        "{}§{missing}§{}",
        &masked[..whole.start()],
        &masked[whole.end()..]
    ))
}

fn marker_number(text: &str) -> Option<usize> {
    let digits: String = text
        .chars()
        .map(|c| match c {
            '０'..='９' => char::from_u32(c as u32 - '０' as u32 + '0' as u32),
            '0'..='9' => Some(c),
            _ => None,
        })
        .collect::<Option<_>>()
        .unwrap_or_default();
    if !digits.is_empty() {
        return digits
            .parse()
            .ok()
            .filter(|_| digits.chars().count() == text.chars().count());
    }
    let value = |c| "〇一二三四五六七八九".chars().position(|d| d == c);
    let chars: Vec<char> = text.chars().collect();
    match chars.as_slice() {
        [c] if *c != '十' => value(*c),
        ['十'] => Some(10),
        ['十', unit] => Some(10 + value(*unit).filter(|v| *v > 0)?),
        [tens, '十'] => Some(10 * value(*tens).filter(|v| *v > 1)?),
        [tens, '十', unit] => {
            Some(10 * value(*tens).filter(|v| *v > 1)? + value(*unit).filter(|v| *v > 0)?)
        }
        _ => None,
    }
}

/// Recovery only: merge each run of adjacent timing codes (`\.\.\.`) into
/// one marker. The merged tokens restore the run exactly. `None` when the
/// line has no such run.
pub(crate) fn group_timing_runs(masked: &str, tokens: &[String]) -> Option<(String, Vec<String>)> {
    let engine = text_codes();
    let mut grouped_text = String::with_capacity(masked.len());
    let mut grouped: Vec<String> = Vec::new();
    let mut pos = 0;
    let mut last_timing_end: Option<usize> = None;
    let mut merged = false;
    for (index, token) in tokens.iter().enumerate() {
        let marker = format!("§{}§", index + 1);
        let start = pos + masked[pos..].find(&marker)?;
        let end = start + marker.len();
        let timing = engine.is_timing(token);
        if timing && last_timing_end == Some(start) {
            grouped.last_mut()?.push_str(token);
            merged = true;
        } else {
            grouped_text.push_str(&masked[pos..start]);
            grouped.push(token.clone());
            grouped_text.push_str(&format!("§{}§", grouped.len()));
        }
        last_timing_end = timing.then_some(end);
        pos = end;
    }
    grouped_text.push_str(&masked[pos..]);
    merged.then_some((grouped_text, grouped))
}

/// Validate either a masked response or the original control codes.
pub fn codes_ok(original: &str, translated: &str) -> bool {
    raw_codes_ok(original, translated)
        || unmask(translated, &code_tokens(original))
            .is_some_and(|decoded| raw_codes_ok(original, &decoded))
}

// These cues are specific to model responses. Ordinary requests and refusals
// in dialogue are accepted. Even the stronger expressions need either extra
// content or a separate heading/fence before they count as chatter.
const META_HEADINGS: &[&str] = &[
    "here is the translation",
    "here's the translation",
    "here is your translation",
    "here's your translation",
    "below is the translation",
    "translation:",
];
const META_CUES: &[&str] = &[
    "translation",
    "translate",
    "placeholder",
    "source text",
    "target language",
    "language model",
    "original string",
];

/// Recognize the batch request's item envelope, including when a model quotes
/// it as a string or embeds it in otherwise plain output.
pub(crate) fn is_request_wrapper(text: &str) -> bool {
    static ADJACENCY: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?im)(?:^\s*[\[({]*\s*|[|;]\s*)(?:before|after)\s*[:：]\s*\S|\bbefore\s*[:：][^|\r\n]+\|\s*after\s*[:：]|\badjacent game text\s*\(style reference only\)\s*:",
        )
        .expect("adjacent context envelope")
    });
    if ADJACENCY.is_match(text) || crate::llm::contains_prompt_instruction(text) {
        return true;
    }

    use serde_json::Value;

    fn quality_speaker(value: &Value) -> bool {
        value.is_null()
            || value.as_object().is_some_and(|speaker| {
                speaker.contains_key("name")
                    && speaker.contains_key("actor_id")
                    && speaker.contains_key("face")
            })
    }

    fn quality_fragment(text: &str) -> bool {
        // An echoed row can start halfway through a key and omit the
        // enclosing braces. Match the adjacent typed fields from the prompt.
        if !text.contains("\"editable\"") {
            return false;
        }
        text.match_indices("speaker\"").any(|(start, key)| {
            if start > 0 && text.as_bytes()[start - 1] != b'"' {
                return false;
            }
            let tail = &text[start + key.len()..];
            let Some(tail) = tail.trim_start().strip_prefix(':') else {
                return false;
            };
            let mut fields = serde_json::Deserializer::from_str(tail).into_iter::<Value>();
            if !fields
                .next()
                .is_some_and(|speaker| speaker.is_ok_and(|v| quality_speaker(&v)))
            {
                return false;
            }
            let editable = tail[fields.byte_offset()..]
                .trim_start()
                .strip_prefix(',')
                .and_then(|tail| tail.trim_start().strip_prefix("\"editable\""))
                .and_then(|tail| tail.trim_start().strip_prefix(':'));
            editable.is_some_and(|tail| {
                serde_json::Deserializer::from_str(tail)
                    .into_iter::<bool>()
                    .next()
                    .is_some_and(|value| value.is_ok())
            })
        })
    }

    fn item(value: &Value, depth: usize) -> bool {
        if depth == 0 {
            return false;
        }
        match value {
            Value::Object(fields) => {
                let string_key = |key| fields.get(key).is_some_and(Value::is_string);
                (string_key("t") && (string_key("c") || fields.len() == 1))
                    || (string_key("c") && fields.len() == 1)
                    || (string_key("context") && (string_key("text") || string_key("source")))
                    || (fields.get("speaker").is_some_and(quality_speaker)
                        && fields.get("editable").is_some_and(Value::is_boolean))
                    || (fields.contains_key("scene")
                        && fields
                            .get("lines")
                            .is_some_and(|lines| item(lines, depth - 1)))
            }
            Value::Array(values) => values.iter().any(|value| item(value, depth - 1)),
            Value::String(text) => from_text(text, depth - 1),
            _ => false,
        }
    }

    fn from_text(text: &str, depth: usize) -> bool {
        if depth == 0 {
            return false;
        }
        let text = text.trim();
        if quality_fragment(text) {
            return true;
        }
        if text.starts_with(['{', '[', '"'])
            && serde_json::from_str::<Value>(text).is_ok_and(|value| item(&value, depth))
        {
            return true;
        }
        text.match_indices(['{', '"']).any(|(offset, opener)| {
            let fragment = &text[offset..];
            let head = fragment[1..].trim_start();
            let possible_item = match opener {
                "{" => head.starts_with('"'),
                _ => head.starts_with(['{', '[']),
            };
            possible_item
                && serde_json::Deserializer::from_str(fragment)
                    .into_iter::<Value>()
                    .next()
                    .is_some_and(|value| value.is_ok_and(|value| item(&value, depth)))
        })
    }

    from_text(text, 8)
}

pub(crate) fn is_generated_loop(reply: &str, source_chars: usize) -> bool {
    // A repeated run substantially longer than the whole input is a loop.
    // The threshold detects actual repetition rather than capping output length.
    let minimum = source_chars.saturating_add(512).max(1024);
    if reply.len() < minimum {
        return false;
    }
    let chars: Vec<_> = reply.chars().collect();
    (1..=4).any(|period| {
        let mut repeated = period;
        chars.iter().zip(chars.iter().skip(period)).any(|(a, b)| {
            repeated = if a == b { repeated + 1 } else { period };
            repeated >= minimum
        })
    })
}

/// Exact, distinctive literals from sources in a single translation batch.
pub struct BatchLiterals<'a> {
    sources: &'a [String],
    fragments: Vec<(usize, &'a str)>,
    answers: Vec<Option<&'a str>>,
    /// The first row of a suspected shift: from here on, answers may belong
    /// to a neighbouring row.
    shift_start: Option<usize>,
}

impl<'a> BatchLiterals<'a> {
    pub fn new(sources: &'a [String]) -> Self {
        let mut literals = Vec::new();
        for (index, source) in sources.iter().enumerate() {
            let marked = source.char_indices().filter_map(|(offset, opener)| {
                let closer = match opener {
                    '"' => '"',
                    '“' => '”',
                    '‘' => '’',
                    '「' => '」',
                    '『' => '』',
                    '«' => '»',
                    '(' => ')',
                    '（' => '）',
                    '[' => ']',
                    '【' => '】',
                    _ => return None,
                };
                source[offset + opener.len_utf8()..]
                    .split_once(closer)
                    .map(|(inside, _)| inside)
            });
            let clauses = source.split(['\n', '.', '!', '?', ';', '。', '！', '？', '；']);
            let words = source.split_whitespace();
            for (literal, minimum) in marked
                .map(|text| (text, 12))
                .chain(clauses.map(|text| (text, 20)))
                .chain(words.map(|text| (text, 20)))
            {
                let literal = literal.trim();
                if literal.len() <= 512
                    && literal
                        .chars()
                        .filter(|c| c.is_alphanumeric())
                        .take(minimum)
                        .count()
                        == minimum
                {
                    literals.push((index, literal));
                }
            }
        }
        Self {
            sources,
            fragments: literals,
            answers: Vec::new(),
            shift_start: None,
        }
    }

    pub fn with_answers(mut self, answers: impl IntoIterator<Item = Option<&'a str>>) -> Self {
        self.answers.extend(
            answers
                .into_iter()
                .map(|answer| answer.filter(|answer| !is_request_wrapper(answer))),
        );
        self.shift_start = shift_start(self.sources, &self.answers);
        self
    }

    /// Check the batch's final answers, `(text, accepted from the batch)`
    /// per row, after rows that failed were re-asked alone. A near-duplicate
    /// pair with at least one batch answer marks a shift. Returns whether an
    /// earlier row than before is now marked.
    pub fn mark_shift(&mut self, finals: &[(Option<String>, bool)]) -> bool {
        let answers: Vec<_> = finals.iter().map(|(text, _)| text.as_deref()).collect();
        let start = shift_pairs(self.sources, &answers)
            .into_iter()
            .find(|&(first, second)| finals[first].1 || finals[second].1)
            .map(|(first, _)| first);
        let marked = start.is_some_and(|start| self.shift_start.is_none_or(|old| start < old));
        if marked {
            self.shift_start = start;
        }
        marked
    }

    /// Whether this row's answer may belong to a neighbouring row. A batch
    /// answer array can drift by a row and still have the right length (a
    /// model can pad or merge answers to fit), so every row from the first
    /// suspicious pair to the end of the batch is re-asked alone.
    pub fn shifted(&self, index: usize) -> bool {
        self.shift_start.is_some_and(|start| index >= start)
    }

    pub(crate) fn shift_start(&self) -> Option<usize> {
        self.shift_start
    }

    pub(crate) fn with_shift_start(mut self, shift_start: Option<usize>) -> Self {
        self.shift_start = shift_start;
        self
    }

    pub fn leaks(&self, index: usize, source: &str, answer: &str) -> bool {
        self.leaks_source(index, source, answer)
            || self.answers.iter().enumerate().any(|(owner, other)| {
                self.is_other(index, owner)
                    && other.is_some_and(|other| copied_value(source, answer, other))
            })
    }

    /// A model can translate the last line of a multiline source in the next
    /// array slot, leaving no similar answers for the shift check to compare.
    /// A visible number unique to that last line can identify the spill.
    pub fn spilled_into(&self, index: usize, answer: &str) -> bool {
        let Some(previous) = index.checked_sub(1) else {
            return false;
        };
        let (Some(previous_source), Some(previous_answer)) = (
            self.sources.get(previous),
            self.answers.get(previous).and_then(|answer| *answer),
        ) else {
            return false;
        };
        let answer = normalized_visible(answer);
        let mut answer_numbers = visible_digit_runs(&answer);
        let Some(number) = answer_numbers.next() else {
            return false;
        };
        if number.len() < 2
            || answer_numbers.next().is_some()
            || !answer.chars().any(char::is_alphabetic)
        {
            return false;
        }

        let previous_source = normalized_visible(previous_source);
        let Some((earlier, last)) = previous_source.trim_end().rsplit_once('\n') else {
            return false;
        };
        let previous_answer = normalized_visible(previous_answer);
        earlier.chars().any(char::is_alphabetic)
            && last.chars().any(char::is_alphabetic)
            && previous_answer.chars().any(char::is_alphabetic)
            && visible_digit_runs(last).any(|run| run == number)
            && !visible_digit_runs(earlier).any(|run| run == number)
            && !visible_digit_runs(&previous_answer).any(|run| run == number)
            && self.sources.iter().enumerate().all(|(owner, source)| {
                owner == previous
                    || !visible_digit_runs(&normalized_visible(source)).any(|run| run == number)
            })
    }

    pub(crate) fn leaks_source(&self, index: usize, source: &str, answer: &str) -> bool {
        self.sources.iter().enumerate().any(|(owner, other)| {
            self.is_other(index, owner) && copied_value(source, answer, other)
        }) || self.fragments.iter().any(|&(owner, literal)| {
            self.is_other(index, owner) && answer.contains(literal) && !source.contains(literal)
        })
    }

    fn is_other(&self, index: usize, owner: usize) -> bool {
        owner != index && self.sources.get(index) != self.sources.get(owner)
    }
}

fn normalized_visible(text: &str) -> String {
    display_text(text).nfkc().collect()
}

fn visible_digit_runs(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !ch.is_ascii_digit())
        .filter(|part| !part.is_empty())
}

/// Two answers at least this similar (chrF2, both ways) ...
const SHIFT_ANSWER_SIMILARITY: f64 = 60.0;
/// ... for sources less similar than this suggest a row moved.
const SHIFT_SOURCE_SIMILARITY: f64 = 40.0;
/// Shorter answers (names, interjections) repeat legitimately.
const SHIFT_MIN_CHARS: usize = 8;
/// Shifts are local: compare each row with the next two.
const SHIFT_REACH: usize = 2;

/// The first row of a pair of nearby rows whose answers are near-duplicates
/// although their sources differ: the sign of a model that translated one
/// row twice and moved the following answers up or down a row.
fn shift_start(sources: &[String], answers: &[Option<&str>]) -> Option<usize> {
    shift_pairs(sources, answers)
        .first()
        .map(|&(first, _)| first)
}

/// Pairs of nearby rows, in order, whose answers nearly repeat each other
/// although their sources differ.
fn shift_pairs(sources: &[String], answers: &[Option<&str>]) -> Vec<(usize, usize)> {
    static MARKER: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"§[0-9]+§").expect("marker regex"));
    let text = |value: &str| {
        let plain = display_text(&MARKER.replace_all(value, " "));
        (plain.chars().filter(|c| !c.is_whitespace()).count() >= SHIFT_MIN_CHARS).then_some(plain)
    };
    let similar = |a: &str, b: &str| pair_chrf(a, b).min(pair_chrf(b, a));
    let texts: Vec<_> = answers.iter().map(|answer| answer.and_then(text)).collect();
    let mut pairs = Vec::new();
    for first in 0..texts.len() {
        for second in first + 1..texts.len().min(first + 1 + SHIFT_REACH) {
            let (Some(a), Some(b)) = (&texts[first], &texts[second]) else {
                continue;
            };
            let (Some(left), Some(right)) = (sources.get(first), sources.get(second)) else {
                continue;
            };
            if similar(a, b) >= SHIFT_ANSWER_SIMILARITY
                && similar(&display_text(left), &display_text(right)) < SHIFT_SOURCE_SIMILARITY
            {
                pairs.push((first, second));
            }
        }
    }
    pairs
}

fn copied_value(source: &str, answer: &str, other: &str) -> bool {
    let other = other.trim();
    let answer = answer.trim();
    if !other.chars().any(char::is_alphabetic) || source.contains(other) {
        return false;
    }
    if answer == other {
        return true;
    }
    // An ordinary short word can appear in many independent translations.
    // Match short embedded values at token boundaries and leave single
    // characters to the equality check.
    let word = |ch: char| ch.is_alphanumeric() || ch == '_' || ch == '$';
    other.chars().count() >= 2
        && answer.match_indices(other).any(|(offset, _)| {
            let before = answer[..offset].chars().next_back();
            let after = answer[offset + other.len()..].chars().next();
            !before.is_some_and(word) && !after.is_some_and(word)
        })
}

pub fn looks_like_meta(original: &str, translated: &str) -> bool {
    looks_like_meta_for_len(original.trim().chars().count(), translated)
}

pub(crate) fn looks_like_meta_for_len(source_len: usize, translated: &str) -> bool {
    if is_request_wrapper(translated) || is_generated_loop(translated, source_len) {
        return true;
    }
    let text = translated.trim().to_lowercase();
    let excess = text.chars().count().saturating_sub(source_len);
    let heading = META_HEADINGS.iter().any(|p| {
        text.find(p).is_some_and(|start| {
            start < 24
                && text[start..]
                    .split_once([':', '\n'])
                    .is_some_and(|(_, tail)| !tail.trim().is_empty())
        })
    });
    let cues = META_CUES.iter().filter(|cue| text.contains(*cue)).count();
    (heading && excess >= 20)
        || (text.starts_with("```") && text.ends_with("```") && excess >= 6)
        || (excess > source_len.max(12) + 30 && cues >= 2)
}

/// Engine-code roles used by the tagged representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TagKind {
    Choice,
    Color,
    ColorReset,
    Movable,
    SizeUp,
    SizeDown,
    Timing,
    Ordered,
}

pub(crate) struct TagToken {
    pub(crate) span: std::ops::Range<usize>,
    pub(crate) name: String,
    pub(crate) kind: TagKind,
}

pub(crate) fn tag_tokens(source: &str) -> Vec<TagToken> {
    let engine = text_codes();
    let mut tokens = Vec::new();
    let mut pos = 0;
    for code in matches(source) {
        literal_angles(source, pos..code.start(), &mut tokens);
        let raw = code.as_str();
        let lower = raw.to_ascii_lowercase();
        let (name, kind) = match lower.as_str() {
            _ if engine.is_timing(raw) => ("wait".into(), TagKind::Timing),
            r"\{" => ("size".into(), TagKind::SizeUp),
            r"\}" => ("size-end".into(), TagKind::SizeDown),
            _ if engine.is_choice_prefix(raw) => ("choice".into(), TagKind::Choice),
            _ => {
                let name = if let Some(index) = raw.strip_prefix('%') {
                    format!("p{index}")
                } else {
                    // Use an engine name only for simple alphanumeric codes.
                    // Plugin operands can contain arbitrary text.
                    let escape = lower.strip_prefix('\\').unwrap_or_default();
                    let name = escape.replace(['[', ']'], "");
                    if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric()) {
                        name
                    } else {
                        "code".into()
                    }
                };
                let color = lower
                    .strip_prefix(r"\c[")
                    .and_then(|value| value.strip_suffix(']'))
                    .and_then(|value| value.parse::<u32>().ok());
                let kind = match color {
                    Some(0) => TagKind::ColorReset,
                    Some(_) => TagKind::Color,
                    None if engine.is_movable(raw) => TagKind::Movable,
                    None => TagKind::Ordered,
                };
                (name, kind)
            }
        };
        tokens.push(TagToken {
            span: code.range(),
            name,
            kind,
        });
        pos = code.end();
    }
    literal_angles(source, pos..source.len(), &mut tokens);
    tokens
}

fn literal_angles(source: &str, span: std::ops::Range<usize>, tokens: &mut Vec<TagToken>) {
    // Keep literal angle brackets distinct from markup generated by the model.
    for (offset, angle) in source[span.clone()].match_indices(['<', '>']) {
        let start = span.start + offset;
        let name = if angle == "<" { "lt" } else { "gt" };
        tokens.push(TagToken {
            span: start..start + 1,
            name: name.into(),
            kind: TagKind::Ordered,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_edges_keep_leading_state_codes_but_leave_arguments_to_the_model() {
        let line = PreparedLine::new(r"\et[6]\FS[20]あ\.い\C[0]", true);
        assert_eq!(line.core(), r"\et[6]\FS[20]あ\.い\C[0]");
        let wide = line.with_extended_edges().unwrap();
        assert_eq!(wide.core(), r"あ\.い");
        assert_eq!(wide.tokens, [r"\."]);
        assert_eq!(
            wide.restore_edges(r"A\.B").as_deref(),
            Some(r"\et[6]\FS[20]A\.B\C[0]")
        );
        assert!(PreparedLine::new(r"%1の勝利！", true)
            .with_extended_edges()
            .is_none());
        assert!(PreparedLine::new(r"\PX[5]あ\.い", true)
            .with_extended_edges()
            .is_none());
    }

    #[test]
    fn repairs_one_malformed_marker_only_when_it_is_the_missing_one() {
        assert_eq!(
            repair_one_marker("Victory of §1!", 1).as_deref(),
            Some("Victory of §1§!")
        );
        assert_eq!(
            repair_one_marker("§1§ heals §2§ by §3 points!", 3).as_deref(),
            Some("§1§ heals §2§ by §3§ points!")
        );
        assert_eq!(
            repair_one_marker("§1§ heals §2§ by §3%!", 3),
            None,
            "ambiguous close"
        );
        assert_eq!(repair_one_marker("Hi §1x", 1), None);
        assert_eq!(
            repair_one_marker("a§1§b§六§c", 6),
            None,
            "five markers missing"
        );
        assert_eq!(
            repair_one_marker("§1§§2§§3§§4§§5§§六§, no", 6).as_deref(),
            Some("§1§§2§§3§§4§§5§§6§, no")
        );
        assert_eq!(repair_one_marker("x§十一§y", 11), None);
        assert_eq!(marker_number("十一"), Some(11));
        assert_eq!(marker_number("二十"), Some(20));
        assert_eq!(marker_number("２"), Some(2));
        // The wrong number, two candidates, a stray sign or a duplicate: no repair.
        assert_eq!(repair_one_marker("a §2! b", 1), None);
        assert_eq!(repair_one_marker("§1 and §1!", 1), None);
        assert_eq!(repair_one_marker("§1§ x §2 y §", 2), None);
        assert_eq!(repair_one_marker("§1§ §1§ §3", 3), None);
        assert_eq!(repair_one_marker("§1§ §2§", 2), None, "nothing missing");
    }

    #[test]
    fn groups_adjacent_timing_runs_and_restores_them_exactly() {
        let source = r"\C[2]あ\.\.\.い\.う\!\|え";
        let (masked, tokens) = mask_codes(source);
        let (grouped, merged) = group_timing_runs(&masked, &tokens).unwrap();
        assert_eq!(grouped, "§1§あ§2§い§3§う§4§え");
        assert_eq!(merged, [r"\C[2]", r"\.\.\.", r"\.", r"\!\|"]);
        assert_eq!(unmask(&grouped, &merged).as_deref(), Some(source));
        let (masked, tokens) = mask_codes(r"あ\.い\C[2]\.う");
        assert!(group_timing_runs(&masked, &tokens).is_none());
    }

    #[test]
    fn recognizes_request_items_inside_prose_and_quoted_json() {
        let item = r#"{"t":"source","c":"before: context"}"#;
        let quoted_item = serde_json::to_string(item).unwrap();
        for wrapped in [
            item.into(),
            format!("Note: [{item}]"),
            format!("Note: {quoted_item}"),
        ] {
            assert!(is_request_wrapper(&wrapped), "{wrapped}");
        }
        assert!(!is_request_wrapper(r#"Read {"name":"Gate"} next."#));
    }

    #[test]
    fn recognizes_quality_rows_and_metadata_fragments() {
        let row = r#"{"source":"Test","draft":"Draft","speaker":null,"editable":false}"#;
        let quoted = serde_json::to_string(row).unwrap();
        for echoed in [
            row.to_owned(),
            format!("Here: {quoted}"),
            format!(r#"{{"scene":{{}},"lines":[{row}]}}"#),
            r#"speaker":{"name":"Guide","actor_id":1,"face":["Face",0]}, "editable": true}, Keep out!"#.into(),
            r#"Above, "speaker": null, "editable":false}, Keep out!"#.into(),
        ] {
            assert!(is_request_wrapper(&echoed), "{echoed}");
        }
        assert!(!is_request_wrapper(
            r#"Set "editable": true in the editor."#
        ));
        assert!(!is_request_wrapper(
            r#"Set {"loudspeaker":null,"editable":true}."#
        ));
        assert!(!is_request_wrapper(
            r#"Read {"speaker":{"name":"Gate"},"editable":false}."#
        ));
    }

    #[test]
    fn batch_literals_allow_own_text_and_short_words() {
        let sources = [
            "Enter the room named «Troisième étage secret».".to_owned(),
            "Wait at the nearest exit.".to_owned(),
            "Move to «Troisième étage secret» after the signal.".to_owned(),
        ];
        let literals = BatchLiterals::new(&sources);
        assert!(literals.leaks(1, &sources[1], "Wait at Troisième étage secret."));
        assert!(!literals.leaks(2, &sources[2], "Move to Troisième étage secret."));
        assert!(!literals.leaks(1, &sources[1], "Wait near the room."));
    }

    #[test]
    fn a_repeated_answer_marks_the_rest_of_the_batch_as_shifted() {
        let sources = [
            "門を開けてくれ。".to_owned(),
            "鍵はどこにある？".to_owned(),
            "北の塔で待っている。".to_owned(),
            "夜明けまでに戻れ。".to_owned(),
        ];
        // The second row repeats the first row's translation: from there on,
        // each answer is the next row's.
        let answers = [
            "Open the gate for me.",
            "Please open the gate for me.",
            "Where is the key?",
            "I'll wait in the north tower. Be back by dawn.",
        ];
        let literals = BatchLiterals::new(&sources).with_answers(answers.map(Some));
        assert_eq!(
            (0..4).map(|row| literals.shifted(row)).collect::<Vec<_>>(),
            [true, true, true, true]
        );

        let fine = [
            "Open the gate for me.",
            "Where is the key?",
            "I'll wait in the north tower.",
            "Be back by dawn.",
        ];
        let literals = BatchLiterals::new(&sources).with_answers(fine.map(Some));
        assert!((0..4).all(|row| !literals.shifted(row)));
    }

    #[test]
    fn a_number_from_the_previous_rows_last_line_reveals_a_spill() {
        let mut sources = [
            "書類を確認する。",
            "これは自動乾燥機です。\r\n４８分で乾きます。",
            "延期する",
            "資料を送る。",
            "日程を決める。",
            "会議室を予約する。",
            "メールを受け取る。",
            "領収書を保存する。",
        ]
        .map(str::to_owned);
        let mut answers = [
            "Review the paperwork.",
            "This is an automatic dryer.",
            "It will be dry after 48 minutes.",
            "Postpone",
            "Send the documents.",
            "Choose a date.",
            "Reserve a meeting room.",
            "Receive the email.",
        ];
        let batch = BatchLiterals::new(&sources).with_answers(answers.map(Some));
        assert!(!batch.shifted(2));
        assert_eq!(
            (0..answers.len())
                .filter(|&index| batch.spilled_into(index, answers[index]))
                .collect::<Vec<_>>(),
            [2]
        );
        assert!(!batch.spilled_into(2, "Postpone"));
        assert!(!batch.spilled_into(2, "It will be dry after 148 minutes."));
        assert!(!batch.spilled_into(2, "It will be dry after §48§ minutes."));

        answers[1] = "The automatic dryer finishes in 48 minutes.";
        let batch = BatchLiterals::new(&sources).with_answers(answers.map(Some));
        assert!(!batch.spilled_into(2, answers[2]));

        answers[1] = "This is an automatic dryer.";
        sources[2] = "４８分延期する".to_owned();
        let batch = BatchLiterals::new(&sources).with_answers(answers.map(Some));
        assert!(!batch.spilled_into(2, "Postpone by 48 minutes."));
    }

    #[test]
    fn a_row_asked_again_alone_reveals_a_shifted_neighbour() {
        let sources = [
            "門を開けてくれ。".to_owned(),
            "鍵はどこにある？".to_owned(),
            "北の塔で待っている。".to_owned(),
            "夜明けまでに戻れ。".to_owned(),
        ];
        // The model left the second slot blank and moved each answer down a
        // row; the blank row was then asked again alone.
        let first = [
            Some("Open the gate for me."),
            Some(""),
            Some("Where's the key?"),
            Some("I'll wait in the north tower."),
        ];
        let mut literals = BatchLiterals::new(&sources).with_answers(first);
        assert!((0..4).all(|row| !literals.shifted(row)));
        let finals = [
            (Some("Open the gate for me.".to_owned()), true),
            (Some("Where is the key?".to_owned()), false),
            (Some("Where's the key?".to_owned()), true),
            (Some("I'll wait in the north tower.".to_owned()), true),
        ];
        assert!(literals.mark_shift(&finals));
        assert_eq!(
            (0..4).map(|row| literals.shifted(row)).collect::<Vec<_>>(),
            [false, true, true, true]
        );
        // Two rows that were both asked alone do not mark a shift.
        let mut literals = BatchLiterals::new(&sources).with_answers(first);
        let alone = [
            (None, false),
            (Some("Where is the key?".to_owned()), false),
            (Some("Where's the key?".to_owned()), false),
            (None, false),
        ];
        assert!(!literals.mark_shift(&alone));
    }

    #[test]
    fn markers_and_control_codes_neither_hide_nor_fake_a_shift() {
        let sources = [
            r"\C[2]勇者\C[0]は門を開けた。".to_owned(),
            r"\N[1]：鍵はどこだ？".to_owned(),
            r"\C[2]魔王\C[0]が北の塔で待つ。".to_owned(),
        ];
        // Same marker skeleton, different words: no shift.
        let distinct = [
            Some("§1§The hero§2§ opened the gate."),
            Some("§1§: Where is the key?"),
            Some("§1§The demon lord§2§ waits in the north tower."),
        ];
        assert!(shift_pairs(&sources, &distinct).is_empty());
        // The same words behind different markers: a shift.
        let repeated = [
            Some("§1§The hero§2§ opened the gate."),
            Some("§1§: The hero opened the gate."),
            Some("§1§The demon lord§2§ waits."),
        ];
        assert_eq!(shift_pairs(&sources, &repeated), [(0, 1)]);
        // Engine codes left in a restored answer count for nothing either.
        let restored = [
            Some(r"\C[2]The hero\C[0] opened the gate."),
            Some(r"\N[1]: Where is the key?"),
            Some(r"\C[2]The demon lord\C[0] waits."),
        ];
        assert!(shift_pairs(&sources, &restored).is_empty());
    }

    #[test]
    fn similar_sources_and_short_answers_may_repeat() {
        // The same request worded twice may get the same answer.
        let sources = [
            "最初から始めます。".to_owned(),
            "最初から始めますか？".to_owned(),
            "はい".to_owned(),
            "うん".to_owned(),
            "了解".to_owned(),
        ];
        let answers = [
            "Starting from the beginning.",
            "Start from the beginning?",
            "Yes.",
            "Yes.",
            "Got it.",
        ];
        let literals = BatchLiterals::new(&sources).with_answers(answers.map(Some));
        assert!((0..5).all(|row| !literals.shifted(row)));
        // A later row is checked only against the next two rows.
        let sources: Vec<String> = ["一つ目の話だ。", "二", "三", "全く別の話だ。"]
            .map(str::to_owned)
            .to_vec();
        let answers = [
            "This is the first story.",
            "Two.",
            "Three.",
            "This is the first story.",
        ];
        let literals = BatchLiterals::new(&sources).with_answers(answers.map(Some));
        assert!((0..4).all(|row| !literals.shifted(row)));
    }

    #[test]
    fn batch_restores_edge_codes_without_asking_the_model_to_copy_them() {
        let source = r"\PY[20]\PX[10]Say \N[1] did it\.\!";
        let line = PreparedLine::new(source, true);
        assert_eq!(line.masked, "Say §1§ did it");
        assert_eq!(
            line.restore("Dile que lo hizo §1§").as_deref(),
            Some(r"\PY[20]\PX[10]Dile que lo hizo \N[1]\.\!")
        );
        assert!(line.restore("Dile que lo hizo").is_none());
        assert!(line.restore("§1§ §1§").is_none());
        assert!(line.restore("§1§").is_none());
        assert!(line.restore_edges(r"\PX[11]No \N[1]").is_none());
        let inline = PreparedLine::new(r"Go\PX[10] now\.", true);
        assert_eq!(inline.masked, "Go§1§ now");
        let only_codes = PreparedLine::new(r"\PX[10] \!", true);
        assert_eq!(only_codes.restore("").as_deref(), Some(r"\PX[10] \!"));
    }

    #[test]
    fn numbered_codes_can_move_without_changing_or_collapsing() {
        let original = "%1 traded %2 with %1. § 5";
        let (masked, tokens) = mask_codes(original);
        assert_eq!(masked, "§1§ traded §2§ with §3§. §4§ 5");
        let answer = "§2§ recibió §3§ de §1§. §4§ 5";
        assert_eq!(unmask(answer, &tokens).unwrap(), "%2 recibió %1 de %1. § 5");
        assert!(codes_ok(original, answer));
        for invalid in [
            "§2§ §3§ §3§ §4§",
            "§2§ §3§ §4§",
            "§2§ §3§ §1§ §4§ §5§",
            "§2§ §3§ §01§ §4§",
            "§2§ §3§ §1§ §4§ %9",
        ] {
            assert!(unmask(invalid, &tokens).is_none(), "{invalid}");
            assert!(!codes_ok(original, invalid), "{invalid}");
        }
        assert!(!raw_codes_ok(original, "%10 recibió %2 %1. § 5"));
    }

    #[test]
    fn styling_pairs_keep_their_partners_and_direction() {
        let original = "\\C[1]red\\C[0] \\C[2]blue\\C[0] \\{large\\} %1";
        let (_, tokens) = mask_codes(original);
        assert!(unmask("§7§ §1§red§2§ §3§blue§4§ §5§large§6§", &tokens).is_some());
        assert!(unmask("§3§blue§2§ §1§red§4§ §5§large§6§ §7§", &tokens).is_none());
        assert!(unmask("§3§blue§4§ §1§red§2§ §6§large§5§ §7§", &tokens).is_none());
        assert!(raw_codes_ok(
            original,
            "%1 \\C[1]red\\C[0] \\C[2]blue\\C[0] \\{large\\}"
        ));
        assert!(!raw_codes_ok(
            original,
            "%1 \\C[2]blue\\C[1]red\\C[0]\\C[0] \\{large\\}"
        ));
    }

    #[test]
    fn nested_size_groups_cannot_be_flattened() {
        let source = "\\{large \\{larger\\} large\\}";
        let (_, tokens) = mask_codes(source);
        assert!(unmask("§1§large §2§larger§3§ large§4§", &tokens).is_some());
        assert!(unmask("§2§larger§3§ §1§large§4§", &tokens).is_none());
        assert!(!raw_codes_ok(source, "\\{larger\\} \\{large\\}"));
    }

    #[test]
    fn state_codes_keep_their_order_and_conditions_stay_at_the_start() {
        for source in [
            r"\FS[30]Big\FS[22] small",
            r"\PX[10]X\PY[20]Y",
            r"\>Fast\< normal",
        ] {
            let (_, tokens) = mask_codes(source);
            assert!(unmask("§1§Uno §2§Dos", &tokens).is_some());
            assert!(unmask("Dos §2§§1§ Uno", &tokens).is_none());
        }
        let source = "if(s[1])en(s[2]) Continue %1";
        let (_, tokens) = mask_codes(source);
        assert!(unmask("§1§§2§§3§ Continúa", &tokens).is_some());
        assert!(unmask("Continúa §1§§2§§3§", &tokens).is_none());
        assert!(!raw_codes_ok(source, "Continúa if(s[1])en(s[2]) %1"));
    }

    #[test]
    fn pathological_control_code_inputs_are_refused_without_panicking() {
        for input in ["if(".repeat(55_000), format!(r"\C[{}", "x".repeat(510_000))] {
            assert!(code_scan_issue(&input).is_some());
            assert!(!codes_ok(&input, &input));
            assert!(!crate::rpgmaker::is_translatable(&input));
            assert!(!display_text(&input).is_empty());
        }
    }

    #[test]
    fn dialogue_is_not_model_chatter() {
        for line in [
            "Would you like me to bring a torch?",
            "Please enter the vault.",
            "I am unable to see the moon.",
            "Unable to determine who lit the beacon.",
            "Here's the translation of the runes: the king is gone.",
        ] {
            assert!(!looks_like_meta(line, line), "{line}");
        }
        assert!(looks_like_meta(
            "Open!",
            "Certainly! Here's the translation: Open the door."
        ));
        assert!(looks_like_meta(
            "Open!",
            "I cannot translate the source text because the request contains only a placeholder."
        ));
    }
}
