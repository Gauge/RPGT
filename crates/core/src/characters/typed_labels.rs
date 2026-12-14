use super::NameMatcher;
use crate::pipeline::scene::Line;
use regex::Regex;
use std::{borrow::Cow, sync::LazyLock};

static OPEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^[\p{Ps}\p{Pi}"]"#).expect("opening punctuation"));
static OPEN_BRACKET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\p{Ps}").expect("opening bracket"));
static CLOSE_BRACKET: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\p{Pe}").expect("closing bracket"));
static NAME_WRAPPING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^[\s\p{Ps}\p{Pe}\p{Pi}\p{Pf}"']+"#).expect("name wrapping"));

pub(super) fn same_message(left: &Line, right: &Line) -> bool {
    match (left.message_row, right.message_row) {
        (Some(left_row), Some(right_row)) => {
            left_row.start == right_row.start
                && left.file == right.file
                && left.path[..left.path.len() - 3] == right.path[..right.path.len() - 3]
        }
        _ => false,
    }
}

pub(super) fn for_row<'a>(matcher: &'a NameMatcher, line: &Line) -> Option<(&'a str, usize)> {
    if line.message_row.is_some_and(|row| !row.first) {
        return read_label(matcher, &line.source, false, None, true);
    }
    // The scene scan can already resolve a leading actor code on this row.
    // In that case accept only a code for the same actor as the message label.
    let attributed_actor = match &line.speaker {
        Some(speaker) => Some(speaker.actor_id?),
        None => None,
    };
    read(
        matcher,
        &line.source,
        line.message_row.is_some_and(|row| row.more_text),
        attributed_actor,
    )
}

/// Resolve a label and its end in the original, unmodified text.
pub(super) fn read<'a>(
    matcher: &'a NameMatcher,
    source: &str,
    more_rows: bool,
    attributed_actor: Option<usize>,
) -> Option<(&'a str, usize)> {
    read_label(matcher, source, more_rows, attributed_actor, false)
}

fn read_label<'a>(
    matcher: &'a NameMatcher,
    source: &str,
    more_rows: bool,
    attributed_actor: Option<usize>,
    inline_only: bool,
) -> Option<(&'a str, usize)> {
    let raw = source.trim_start();
    let raw_first = raw.chars().next()?;
    if raw_first.is_alphanumeric()
        && (attributed_actor.is_some() || !matcher.aliases_by_first.contains_key(&raw_first))
        && !crate::engine::text_codes().is_choice_prefix(raw)
    {
        return None;
    }
    let first = source.lines().next()?;
    let after_first = source[first.len()..].trim();
    let more_text = !inline_only
        && (more_rows || (!after_first.is_empty() && !visible_text(after_first).trim().is_empty()));
    let visible = visible_text(first);
    let start = visible.trim_start();
    let first_char = start.chars().next()?;
    let bracket = (!first_char.is_alphanumeric())
        .then(|| OPEN_BRACKET.find(start))
        .flatten();
    let (name, tail) = prefix(
        matcher,
        start,
        false,
        more_text,
        attributed_actor,
        inline_only,
    )
    .or_else(|| {
        prefix(
            matcher,
            start[bracket?.end()..].trim_start(),
            true,
            more_text,
            attributed_actor,
            inline_only,
        )
    })?;
    let offset = if tail.trim().is_empty() {
        first.len()
    } else {
        let offset = visible.len() - tail.len();
        match visible {
            Cow::Borrowed(_) => offset,
            Cow::Owned(_) => original_offset(first, offset),
        }
    };
    Some((name, offset))
}

fn actor_code(text: &str) -> Option<(&str, &str)> {
    let (id, tail) = text
        .strip_prefix("\\N[")
        .or_else(|| text.strip_prefix("\\n["))?
        .split_once(']')?;
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())).then_some((id, tail))
}

fn prefix<'a, 'text>(
    matcher: &'a NameMatcher,
    text: &'text str,
    bracketed: bool,
    more_text: bool,
    attributed_actor: Option<usize>,
    inline_only: bool,
) -> Option<(&'a str, &'text str)> {
    if let Some((id, tail)) = actor_code(text) {
        let id = id.parse().ok()?;
        if attributed_actor.is_some_and(|actor| actor != id) {
            return None;
        }
        return Some((
            matcher.actors_by_id.get(&id)?.as_str(),
            label_body(tail, bracketed, more_text, inline_only)?,
        ));
    }
    if attributed_actor.is_some() {
        return None;
    }
    let indices = matcher.aliases_by_first.get(&text.chars().next()?)?;
    for &index in indices {
        let alias = &matcher.aliases[index];
        let Some(tail) = text.strip_prefix(&alias.text) else {
            continue;
        };
        let Some(body) = label_body(tail, bracketed, more_text, inline_only) else {
            continue;
        };
        // Shared aliases are ambiguous. Do not fall back to a shorter name.
        return (alias.names.len() == 1).then(|| (alias.names.first().unwrap().as_str(), body));
    }
    None
}

fn label_body(mut tail: &str, bracketed: bool, more_text: bool, inline_only: bool) -> Option<&str> {
    if bracketed {
        tail = tail.trim_start();
        tail = &tail[CLOSE_BRACKET.find(tail)?.end()..];
    }
    let remainder = tail.trim_start();
    if let Some(body) = remainder.strip_prefix([':', '：']) {
        (!inline_only || !body.trim().is_empty()).then_some(body)
    } else if remainder.is_empty() {
        more_text.then_some(remainder)
    } else if bracketed {
        Some(tail)
    } else {
        let opening = OPEN.find(tail)?;
        (!inline_only || !tail[opening.end()..].trim().is_empty()).then_some(tail)
    }
}

/// A bare name is useful character evidence but does not identify a subject.
pub(super) fn is_bare_name(matcher: &NameMatcher, source: &str) -> bool {
    let raw = source.trim_start();
    let Some(first) = raw.chars().next() else {
        return false;
    };
    if first.is_alphanumeric()
        && !matcher.aliases_by_first.contains_key(&first)
        && !crate::engine::text_codes().is_choice_prefix(raw)
    {
        return false;
    }
    let visible = visible_text(source);
    let start = visible.trim_start();
    let unwrapped = after_wrapping(start);
    bare_prefix(matcher, start)
        || (unwrapped.len() != start.len() && bare_prefix(matcher, unwrapped))
}

fn bare_prefix(matcher: &NameMatcher, start: &str) -> bool {
    if let Some((id, tail)) = actor_code(start) {
        return id
            .parse()
            .is_ok_and(|id| matcher.actors_by_id.contains_key(&id))
            && after_wrapping(tail).is_empty();
    }
    start
        .chars()
        .next()
        .and_then(|first| matcher.aliases_by_first.get(&first))
        .is_some_and(|indices| {
            indices.iter().any(|&index| {
                start
                    .strip_prefix(&matcher.aliases[index].text)
                    .is_some_and(|tail| after_wrapping(tail).is_empty())
            })
        })
}

fn after_wrapping(text: &str) -> &str {
    let text = text.trim_start();
    if text
        .chars()
        .next()
        .is_some_and(|first| !first.is_alphanumeric())
    {
        return NAME_WRAPPING
            .find(text)
            .map_or(text, |wrap| &text[wrap.end()..]);
    }
    text
}

fn formatting_codes(text: &str) -> impl Iterator<Item = regex::Match<'_>> {
    crate::codes::matches(text).filter(|token| actor_code(token.as_str()).is_none())
}

fn visible_text(text: &str) -> Cow<'_, str> {
    if !crate::engine::text_codes().could_contain_code(text) && !text.contains(['%', '§']) {
        return Cow::Borrowed(text);
    }
    let mut visible = String::new();
    let mut tokens = formatting_codes(text);
    let Some(first) = tokens.next() else {
        return Cow::Borrowed(text);
    };
    let mut from = 0;
    for token in std::iter::once(first).chain(tokens) {
        visible.push_str(&text[from..token.start()]);
        from = token.end();
    }
    visible.push_str(&text[from..]);
    Cow::Owned(visible)
}

fn original_offset(text: &str, mut offset: usize) -> usize {
    let mut from = 0;
    for token in formatting_codes(text) {
        let visible_len = token.start() - from;
        if offset <= visible_len {
            break;
        }
        offset -= visible_len;
        from = token.end();
    }
    from + offset
}
