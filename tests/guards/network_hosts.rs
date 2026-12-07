//! Enforce rule H1: every hardcoded HTTP/HTTPS host in production Rust code
//! must belong to the closed network allowlist (or loopback).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Approved network hosts for production Rust code, per rule H1 and
/// `SECURITY.md`.
///
/// Adding a host here requires an explicit update to rule H1 first.
const ALLOWED_HOSTS: &[&str] = &[
    // Manual fallback link for the Microsoft Visual C++ redistributable
    // shown in System check (not fetched automatically).
    "aka.ms",
    // Start-up release check (`Gauge/RPGT` `releases/latest`, zero redirects).
    "api.github.com",
    // Pinned Unity IL2CPP BepInEx builds (`crates/unity/src/packages.rs`).
    "builds.bepinex.dev",
    // Hugging Face regional/cloud CDN suffix (`*.cdn.hf.co`) allowed as a
    // redirect target for pinned catalogue model downloads.
    "cdn.hf.co",
    // Hugging Face LFS storage hosts allowed as redirect targets for pinned
    // catalogue model downloads.
    "cdn-lfs.hf.co",
    "cdn-lfs-eu-1.hf.co",
    "cdn-lfs-us-1.hf.co",
    // Owner-approved Unity corlibs download (`crates/unity/src/corlibs.rs`).
    "download.unity3d.com",
    // Pinned Microsoft Visual C++ runtime redistributable for Windows
    // `llama-server` (`crates/core/src/runtime/release.rs`).
    "download.visualstudio.microsoft.com",
    // Manual download page link opened in the user's browser on update.
    "gauge.github.io",
    // Pinned `llama.cpp` runtime releases, Unity BepInEx/XUnity packages,
    // and RPGT release archives/pages.
    "github.com",
    // Pinned catalogue model origin (`catalogue/models.json`, redirect allowlist
    // in `crates/core/src/runtime/download.rs`).
    "huggingface.co",
    // GitHub release asset storage hosts allowed as redirect targets for
    // pinned downloads and self-updates.
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    // Hugging Face Xet CAS storage suffix (`*.xethub.hf.co`) allowed as a
    // redirect target for pinned catalogue model downloads.
    "xethub.hf.co",
];

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn source_roots(manifest_dir: &Path) -> Vec<PathBuf> {
    let mut roots = vec![manifest_dir.join("src")];
    let crates_dir = manifest_dir.join("crates");
    let mut crate_entries: Vec<_> = std::fs::read_dir(&crates_dir)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", crates_dir.display()))
        .map(|entry| entry.unwrap().path())
        .collect();
    crate_entries.sort();
    for crate_dir in crate_entries {
        let src = crate_dir.join("src");
        if src.is_dir() {
            roots.push(src);
        }
    }
    roots
}

fn is_excluded_test_file(rel: &Path) -> bool {
    let file_name = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if file_name == "tests.rs" || file_name.ends_with("_tests.rs") || file_name.starts_with("test_")
    {
        return true;
    }
    if rel.components().any(|c| c.as_os_str() == "tests") {
        return true;
    }
    // `#[cfg(any(debug_assertions, test))]` dev-only GUI screenshot fixtures
    // and the dev-only test-support crate.
    let norm = rel.to_string_lossy().replace('\\', "/");
    norm == "crates/gui/src/gui/screenshots.rs" || norm.starts_with("crates/test-support/")
}

fn is_cfg_test_attr(attr: &str) -> bool {
    let compact: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
    let Some(inner) = compact
        .strip_prefix("cfg(")
        .and_then(|s| s.strip_suffix(')'))
    else {
        return false;
    };
    if inner.contains("not(test)") {
        return false;
    }
    // Match standalone `test` token inside `cfg(...)`.
    let bytes = inner.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if &bytes[i..i + 4] == b"test" {
            let before_ok =
                i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let after_ok = i + 4 == bytes.len()
                || !(bytes[i + 4].is_ascii_alphanumeric() || bytes[i + 4] == b'_');
            if before_ok && after_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Extract `(line_number, string_content)` for every string literal in
/// production (non-`#[cfg(test)]`, non-comment) Rust code.
fn production_string_literals(src: &str) -> Vec<(usize, String)> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut out = Vec::new();

    let mut pending_cfg_test = false;
    let mut skip_brace_depth = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        // Line comment.
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Nested block comment.
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if bytes[i] == b'\n' {
                    line += 1;
                    i += 1;
                } else if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Outer attribute `#[...]`.
        if skip_brace_depth == 0 && b == b'#' && i + 1 < len && bytes[i + 1] == b'[' {
            i += 2;
            let start = i;
            let mut bracket_depth = 1usize;
            while i < len && bracket_depth > 0 {
                match bytes[i] {
                    b'\n' => {
                        line += 1;
                        i += 1;
                    }
                    b'[' => {
                        bracket_depth += 1;
                        i += 1;
                    }
                    b']' => {
                        bracket_depth -= 1;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            let attr = &src[start..i.saturating_sub(1)];
            if is_cfg_test_attr(attr) {
                pending_cfg_test = true;
            }
            continue;
        }
        // Raw string literal: `r"..."`, `r#"..."#`, `br"..."`, `br#"..."#`.
        let raw_prefix = if b == b'r' {
            Some(1usize)
        } else if b == b'b' && i + 1 < len && bytes[i + 1] == b'r' {
            Some(2usize)
        } else {
            None
        };
        if let Some(prefix_len) = raw_prefix {
            let mut j = i + prefix_len;
            let mut hashes = 0usize;
            while j < len && bytes[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < len && bytes[j] == b'"' {
                let start_line = line;
                j += 1;
                let content_start = j;
                while j < len {
                    if bytes[j] == b'\n' {
                        line += 1;
                        j += 1;
                    } else if bytes[j] == b'"'
                        && j + 1 + hashes <= len
                        && bytes[j + 1..j + 1 + hashes].iter().all(|&c| c == b'#')
                    {
                        let content = &src[content_start..j];
                        if skip_brace_depth == 0 && !pending_cfg_test {
                            out.push((start_line, content.to_owned()));
                        }
                        j += 1 + hashes;
                        break;
                    } else {
                        j += 1;
                    }
                }
                i = j;
                continue;
            }
        }
        // Normal or byte string literal: `"..."` or `b"..."`.
        let str_start = if b == b'"' {
            Some(i + 1)
        } else if b == b'b' && i + 1 < len && bytes[i + 1] == b'"' {
            Some(i + 2)
        } else {
            None
        };
        if let Some(mut j) = str_start {
            let start_line = line;
            let mut content = String::new();
            while j < len {
                match bytes[j] {
                    b'\\' if j + 1 < len => {
                        if bytes[j + 1] == b'\n' {
                            line += 1;
                        }
                        content.push(bytes[j] as char);
                        content.push(bytes[j + 1] as char);
                        j += 2;
                    }
                    b'"' => {
                        j += 1;
                        break;
                    }
                    b'\n' => {
                        line += 1;
                        content.push('\n');
                        j += 1;
                    }
                    _ => {
                        let ch = src[j..].chars().next().unwrap();
                        content.push(ch);
                        j += ch.len_utf8();
                    }
                }
            }
            if skip_brace_depth == 0 && !pending_cfg_test {
                out.push((start_line, content));
            }
            i = j;
            continue;
        }
        // Char literal (avoid confusing lifetimes like `'a` with char literals).
        if b == b'\'' {
            if i + 1 < len && bytes[i + 1] == b'\\' {
                // Skip `'\` plus the escaped character (e.g. `\\`, `\'`, `n`, `x`, `u`).
                i = (i + 3).min(len);
                while i < len && bytes[i] != b'\'' && bytes[i] != b'\n' {
                    i += 1;
                }
                if i < len && bytes[i] == b'\'' {
                    i += 1;
                }
                continue;
            } else if i + 1 < len {
                let ch = src[i + 1..].chars().next().unwrap();
                let after = i + 1 + ch.len_utf8();
                if after < len && bytes[after] == b'\'' {
                    i = after + 1;
                    continue;
                }
            }
        }
        // Track braces/semicolons for `#[cfg(test)]` items.
        if b == b'{' {
            if skip_brace_depth > 0 {
                skip_brace_depth += 1;
            } else if pending_cfg_test {
                pending_cfg_test = false;
                skip_brace_depth = 1;
            }
        } else if b == b'}' {
            skip_brace_depth = skip_brace_depth.saturating_sub(1);
        } else if b == b';' && skip_brace_depth == 0 && pending_cfg_test {
            pending_cfg_test = false;
        }

        i += 1;
    }

    out
}

fn extract_host(url_after_scheme: &str) -> Option<String> {
    if url_after_scheme.is_empty() || url_after_scheme.starts_with('{') {
        return None;
    }
    let host = if let Some(rest) = url_after_scheme.strip_prefix('[') {
        let end = rest.find(']')?;
        format!("[{}]", &rest[..end])
    } else {
        let end = url_after_scheme
            .find(|c: char| {
                matches!(
                    c,
                    '/' | ':' | '?' | '#' | '"' | '\'' | '\\' | ')' | '>' | '`' | '{'
                ) || c.is_whitespace()
            })
            .unwrap_or(url_after_scheme.len());
        url_after_scheme[..end].trim_end_matches('.').to_owned()
    };
    if host.is_empty() || host.starts_with('{') {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

fn hosts_in_literal(literal: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    let mut rest = literal;
    while let Some(pos) = rest
        .find("http://")
        .into_iter()
        .chain(rest.find("https://"))
        .min()
    {
        let after = if rest[pos..].starts_with("https://") {
            &rest[pos + 8..]
        } else {
            &rest[pos + 7..]
        };
        if let Some(host) = extract_host(after) {
            hosts.push(host);
        }
        rest = after;
    }
    hosts
}

#[test]
fn production_url_literals_use_only_h1_allowlisted_hosts() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let roots = source_roots(manifest_dir);
    assert!(
        roots.len() > 1,
        "expected src/ plus crates/*/src/, found only {roots:?}"
    );

    let mut scanned = 0usize;
    let mut seen_hosts = BTreeSet::new();
    let mut violations = Vec::new();

    for root in roots {
        let mut directories = vec![root];
        while let Some(dir) = directories.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    directories.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let rel = path.strip_prefix(manifest_dir).unwrap_or(&path);
                    if is_excluded_test_file(rel) {
                        continue;
                    }
                    scanned += 1;
                    let text = std::fs::read_to_string(&path).unwrap();
                    for (line, lit) in production_string_literals(&text) {
                        for host in hosts_in_literal(&lit) {
                            seen_hosts.insert(host.clone());
                            if !is_loopback(&host) && !ALLOWED_HOSTS.contains(&host.as_str()) {
                                violations.push(format!("{}:{line}: {host}", rel.display()));
                            }
                        }
                    }
                }
            }
        }
    }

    assert!(
        scanned > 100,
        "expected to scan workspace crates, only scanned {scanned} files"
    );
    assert!(
        seen_hosts.contains("download.unity3d.com"),
        "expected scanner to find approved host download.unity3d.com; saw {seen_hosts:?}"
    );
    assert!(
        violations.is_empty(),
        "Unlisted HTTP/HTTPS host in production Rust code (rule H1):\n{}",
        violations.join("\n")
    );
}
