//! Token grammar for RPG Maker control codes and plugin choice conditions.

use regex::Regex;
use std::borrow::Cow;
use std::sync::OnceLock;

/// Escape-code grammar used by the shared masking and validation layer.
pub(crate) trait TextCodes: Sync {
    fn token_pattern(&self) -> &'static Regex;
    fn comparison_token<'a>(&self, code: &'a str) -> Cow<'a, str>;
    fn could_contain_code(&self, text: &str) -> bool;
    fn is_choice_prefix(&self, code: &str) -> bool;
    fn is_movable(&self, code: &str) -> bool;
    fn is_timing(&self, code: &str) -> bool;
    fn is_position(&self, code: &str) -> bool;
}

pub(crate) struct MvMzTextCodes;
pub(crate) static TEXT_CODES: MvMzTextCodes = MvMzTextCodes;

pub(crate) fn text_codes() -> &'static dyn TextCodes {
    &TEXT_CODES
}

fn name_box_frame(token: &str) -> Option<String> {
    let (head, body) = token.split_once('<')?;
    let code = head.strip_prefix('\\')?.as_bytes();
    match code {
        [b'n' | b'N'] | [b'n' | b'N', b'1'..=b'5' | b'c' | b'C' | b'r' | b'R'] => (),
        _ => return None,
    }
    let body = body.strip_suffix('>')?;
    if body.contains('<') || body.chars().any(|ch| ch.is_control() && ch != '\t') {
        return None;
    }
    let mut frame = token[..token.len() - body.len() - 1].to_owned();
    let mut from = 0;
    let mut has_literal = false;
    for code in super::matches(body) {
        if !body[from..code.start()].trim().is_empty() {
            has_literal = true;
        }
        frame.push_str(code.as_str());
        frame.push('\0');
        from = code.end();
    }
    if !body[from..].trim().is_empty() {
        has_literal = true;
    }
    if has_literal {
        frame.push('\u{1}');
    }
    frame.push('>');
    Some(frame)
}

impl TextCodes for MvMzTextCodes {
    fn token_pattern(&self) -> &'static Regex {
        static RE: OnceLock<Regex> = OnceLock::new();
        RE.get_or_init(|| {
            // Reserve numbered markers and protect literal section signs too.
            // YEP_MessageCore's Window_Message.convertNameBox consumes the
            // angle-delimited speaker as one escape before drawing dialogue.
            // Mask the whole token in dialogue requests. Names are translated
            // separately, using the same rendering as the actor name.
            // MV/MZ Window_Message.processEscapeCharacter pauses on \! and
            // leaves following brackets for the ordinary character renderer.
            Regex::new(
                r"\\(?i:tr)\{[^{}\r\n]+\}|\\+(?i:n[1-5cr]?)<[^>\r\n]*>|\\\\+[A-Za-z]*(?:\[[^\[\]]*\])*|\\!|\\(?:[A-Za-z][A-Za-z0-9]*|[\\$.|\^><{}\\%])?(?:\[[^\[\]]*\])*|(?:if|en)\([^()]*\)|%[0-9]+|§(?:[0-9]+§)?",
            )
            .expect("code token regex")
        })
    }

    fn comparison_token<'a>(&self, code: &'a str) -> Cow<'a, str> {
        name_box_frame(code).map_or(Cow::Borrowed(code), Cow::Owned)
    }

    fn is_choice_prefix(&self, code: &str) -> bool {
        code.starts_with("if(") || code.starts_with("en(")
    }

    fn is_movable(&self, code: &str) -> bool {
        let Some(escape) = code.strip_prefix('\\') else {
            return code.starts_with('%');
        };
        let (name, argument) = escape.split_once('[').unwrap_or((escape, ""));
        if argument.is_empty() {
            return name.eq_ignore_ascii_case("G");
        }
        ["N", "V", "I", "P"]
            .iter()
            .any(|n| name.eq_ignore_ascii_case(n))
    }

    fn is_timing(&self, code: &str) -> bool {
        matches!(code, r"\." | r"\|" | r"\!" | r"\^" | r"\>" | r"\<")
    }

    fn is_position(&self, code: &str) -> bool {
        // MZ 1.3.3 Window_Base.processEscapeCharacter updates the drawing
        // position immediately. Keep an inline offset beside the original span.
        code.split_once('[').is_some_and(|(name, _)| {
            name.eq_ignore_ascii_case(r"\PX") || name.eq_ignore_ascii_case(r"\PY")
        })
    }

    fn could_contain_code(&self, text: &str) -> bool {
        text.contains('\\') || text.contains("if(") || text.contains("en(")
    }
}
