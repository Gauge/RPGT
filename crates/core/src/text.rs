//! Leaf text identity and Unicode letter classification helpers.

use sha2::{Digest, Sha256};

/// SHA-256 hex of the UTF-8 source string — the cache key.
pub fn text_key(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub(crate) fn has_letter(s: &str) -> bool {
    s.chars().any(|c| c.is_alphabetic())
}
