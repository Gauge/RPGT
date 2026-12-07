//! Answer decoding, JSON-array recovery, and reply validation helpers.
//!
//! Parses model replies (JSON arrays, wrapped objects, plain answers, and bare
//! single-line responses) and detects output loops, echoed speakers, and errors.

use super::wire::{stopped, ServiceRefusal, TranslationStopped};
use crate::codes::is_request_wrapper;
use anyhow::{anyhow, bail, ensure, Result};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Response parsing
// ---------------------------------------------------------------------------

/// Extract a JSON array of strings from a model response.
pub fn parse_json_array(text: &str) -> Result<Vec<String>> {
    let mut t = text.trim().to_string();
    if t.is_empty() {
        bail!("empty response");
    }
    if t.starts_with("```") {
        if let Some(nl) = t.find('\n') {
            let first = &t[..nl];
            if first.chars().all(|c| c == '`' || c.is_ascii_alphanumeric()) {
                t = t[nl + 1..].to_string();
            } else {
                t = t.trim_start_matches('`').to_string();
            }
        }
        let tt = t.trim_end();
        t = tt.trim_end_matches('`').to_string();
    }
    let mut t = t.trim().to_string();

    // A reasoning-model leak: the array is somewhere inside the noise.
    if t.contains("reasoning_content") {
        if let (Some(i), Some(j)) = (t.find('['), t.rfind(']')) {
            if j > i {
                t = t[i..=j].to_string();
            }
        }
    }

    let array_start = t.find('[');
    if t.find('{')
        .is_some_and(|object| array_start.is_none_or(|array| object < array))
        && is_request_wrapper(&t)
    {
        bail!("model echoed the translation request wrapper");
    }
    let Some(i) = array_start else {
        bail!("no JSON array in response");
    };
    if let Some(j) = t.rfind(']').filter(|&j| j > i) {
        if let Ok(v) = serde_json::from_str::<Value>(&t[i..=j]) {
            return string_array(&v);
        }
    }
    recover_array_prefix(&t[i + 1..]).ok_or_else(|| anyhow!("invalid or truncated JSON array"))
}

pub(super) fn string_array(v: &Value) -> Result<Vec<String>> {
    match v.as_array() {
        Some(a) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(String::from)
                    .ok_or_else(|| anyhow!("response is not a JSON array of strings"))
            })
            .collect(),
        None => bail!("response is not a JSON array of strings"),
    }
}

pub(super) fn has_generated_loop(reply: &str, sources: &[String]) -> bool {
    let source_chars = sources.iter().map(|source| source.chars().count()).sum();
    crate::codes::is_generated_loop(reply, source_chars)
}

/// Salvage only the consecutive, complete string values of a damaged array.
/// Skipping even an empty value, or resuming after malformed input, would
/// align translations to the wrong sources when the tail is retried.
pub(super) fn recover_array_prefix(mut rest: &str) -> Option<Vec<String>> {
    let mut strings = Vec::new();
    loop {
        let mut next = serde_json::Deserializer::from_str(rest).into_iter::<String>();
        let Some(Ok(value)) = next.next() else { break };
        let suffix = rest[next.byte_offset()..].trim_start();
        if let Some(tail) = suffix.strip_prefix(',') {
            strings.push(value);
            rest = tail;
        } else {
            if suffix.is_empty() || suffix.starts_with(']') {
                strings.push(value);
            }
            break;
        }
    }
    (!strings.is_empty()).then_some(strings)
}

pub(super) fn expected_envelope(raw: &str, wrapped: bool) -> bool {
    if wrapped {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wrapper {
            #[serde(rename = "translations")]
            _translations: Vec<String>,
        }
        serde_json::from_str::<Wrapper>(raw).is_ok()
    } else {
        serde_json::from_str::<Vec<String>>(raw).is_ok()
    }
}

pub(crate) fn failed_rows(
    rows: usize,
    error: anyhow::Error,
) -> impl Iterator<Item = Result<Option<String>>> {
    (0..rows).map(move |_| {
        if stopped(&error) {
            Err(TranslationStopped.into())
        } else if error.is::<ServiceRefusal>() {
            Err(ServiceRefusal.into())
        } else {
            Err(anyhow!("{error}"))
        }
    })
}

pub(crate) fn echoes_speaker(
    source: &str,
    answer: &str,
    speaker: Option<&str>,
    characters: &[String],
) -> bool {
    let answer = answer.trim_start();
    let normalized = answer.to_lowercase();
    if [
        "[speaker ",
        "speaker by input index",
        "characters:",
        "shown in:",
        "shown in, by input",
    ]
    .iter()
    .any(|label| normalized.contains(label) && !source.to_lowercase().contains(label))
    {
        return true;
    }
    if characters
        .iter()
        .any(|label| answer.contains(label) && !source.contains(label))
    {
        return true;
    }
    let Some(name) = speaker.filter(|name| !name.is_empty()) else {
        return false;
    };
    let has_label = |text: &str| {
        text.strip_prefix(name)
            .is_some_and(|rest| rest.trim_start().starts_with([':', '：']))
    };
    has_label(answer) && !has_label(source.trim_start())
}

/// A native one-line reply: the translation itself, as plain text.
pub(super) fn plain_answer(raw: &str) -> Result<Vec<String>> {
    let answer = raw.trim();
    ensure!(!answer.is_empty(), "empty answer");
    Ok(vec![answer.to_string()])
}

/// Normalize a single-string response to the bare translated text.
pub(super) fn bare(raw: &str) -> Option<String> {
    let mut t = raw.trim().to_string();
    if t.is_empty() {
        return None;
    }
    if t.starts_with('[') {
        if let Ok(arr) = parse_json_array(&t) {
            if let Some(first) = arr.first() {
                t = first.clone();
            }
        }
    }
    let chars: Vec<char> = t.chars().collect();
    if chars.len() >= 2 && chars.first() == chars.last() && matches!(chars[0], '"' | '\'') {
        t = chars[1..chars.len() - 1].iter().collect();
    }
    let t = t.trim().to_string();
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}
