//! Pure language comparison helpers.

pub fn same_language(source: &str, target: &str) -> bool {
    let source = crate::lang::canonical_lang_key(source);
    source != "unknown" && source == crate::lang::canonical_lang_key(target)
}

pub fn already_in_language(target: &str) -> String {
    format!(
        "This game is already in {}.",
        crate::lang::detect_display_name(target)
    )
}

#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use crate::flow::{pin_game_source, save_detected_source};
