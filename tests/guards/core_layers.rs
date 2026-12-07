//! Keep low-level `rpgt-core` modules acyclic by forbidding reverse edges into
//! higher-level modules in production code.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Each guarded low-layer module and the only other top-level `rpgt-core`
/// modules its production code may reference.
const GUARDED_MODULES: &[(&str, &[&str])] = &[
    ("http", &[]),
    ("jslex", &[]),
    ("keychain", &[]),
    ("lang", &[]),
    ("text", &[]),
];

fn blank_span(slice: &str, out: &mut String) {
    for ch in slice.chars() {
        out.push(if ch == '\n' { '\n' } else { ' ' });
    }
}

fn strip_comments_and_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;
    while i < n {
        if bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            let start = i;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            blank_span(&src[start..i], &mut out);
        } else if bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            let start = i;
            let mut depth = 1usize;
            i += 2;
            while i < n && depth > 0 {
                if bytes[i] == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < n && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            blank_span(&src[start..i], &mut out);
        } else if bytes[i] == b'r' && i + 1 < n && (bytes[i + 1] == b'#' || bytes[i + 1] == b'"') {
            let mut j = i + 1;
            while j < n && bytes[j] == b'#' {
                j += 1;
            }
            if j < n && bytes[j] == b'"' {
                let hashes = j - i - 1;
                let end_tok = format!("\"{}", "#".repeat(hashes));
                let stop = src[j + 1..]
                    .find(&end_tok)
                    .map_or(n, |off| j + 1 + off + end_tok.len());
                blank_span(&src[i..stop], &mut out);
                i = stop;
            } else {
                out.push('r');
                i += 1;
            }
        } else if bytes[i] == b'"' {
            let start = i;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            blank_span(&src[start..i.min(n)], &mut out);
        } else if bytes[i] == b'\'' {
            if let Some(len) = char_literal_len(&src[i..]) {
                blank_span(&src[i..i + len], &mut out);
                i += len;
            } else {
                out.push('\'');
                i += 1;
            }
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn char_literal_len(s: &str) -> Option<usize> {
    let mut chars = s.chars();
    if chars.next()? != '\'' {
        return None;
    }
    match chars.next()? {
        '\\' => {
            let esc = chars.next()?;
            if esc == 'u' && chars.next() == Some('{') {
                for ch in chars.by_ref() {
                    if ch == '}' {
                        break;
                    }
                }
                if chars.next() == Some('\'') {
                    return Some(s.len() - chars.as_str().len());
                }
                return None;
            }
            if esc == 'x' {
                chars.next()?;
                chars.next()?;
            }
            (chars.next() == Some('\'')).then(|| s.len() - chars.as_str().len())
        }
        '\'' | '\n' => None,
        _ => (chars.next() == Some('\'')).then(|| s.len() - chars.as_str().len()),
    }
}

fn strip_cfg_test(src: &str) -> String {
    let cfg_re = regex::Regex::new(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]").unwrap();
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut chars: Vec<char> = src.chars().collect();
    // Map byte offsets to char indices for safe blanking (src is ASCII for syntax tokens,
    // but may contain non-ASCII identifiers).
    let mut byte_to_char = vec![0usize; n + 1];
    for (ci, (bi, ch)) in src.char_indices().enumerate() {
        for slot in &mut byte_to_char[bi..bi + ch.len_utf8()] {
            *slot = ci;
        }
    }
    byte_to_char[n] = chars.len();

    let mut pos = 0;
    while let Some(m) = cfg_re.find_at(src, pos) {
        let mut i = m.end();
        while i < n {
            if bytes[i].is_ascii_whitespace() {
                i += 1;
            } else if i + 1 < n && bytes[i] == b'#' && bytes[i + 1] == b'[' {
                let mut depth = 0usize;
                while i < n {
                    if bytes[i] == b'[' {
                        depth += 1;
                    } else if bytes[i] == b']' {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    i += 1;
                }
            } else {
                break;
            }
        }
        while i < n && bytes[i] != b'{' && bytes[i] != b';' {
            i += 1;
        }
        if i < n && bytes[i] == b';' {
            i += 1;
        } else if i < n && bytes[i] == b'{' {
            let mut depth = 0usize;
            while i < n {
                if bytes[i] == b'{' {
                    depth += 1;
                } else if bytes[i] == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                i += 1;
            }
        }
        for ch in &mut chars[byte_to_char[m.start()]..byte_to_char[i]] {
            if *ch != '\n' {
                *ch = ' ';
            }
        }
        pos = i;
    }
    chars.into_iter().collect()
}

fn is_test_path(rel: &Path) -> bool {
    let name = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name == "tests.rs"
        || name.ends_with("_tests.rs")
        || rel.components().any(|c| c.as_os_str() == "tests")
}

fn collect_module_files(src_dir: &Path, module: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let root_file = src_dir.join(format!("{module}.rs"));
    if root_file.is_file() {
        files.push(root_file);
    }
    let dir = src_dir.join(module);
    if dir.is_dir() {
        let mut stack = vec![dir];
        while let Some(cur) = stack.pop() {
            for entry in std::fs::read_dir(&cur).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let rel = path.strip_prefix(src_dir).unwrap();
                if is_test_path(rel) {
                    continue;
                }
                if entry.file_type().unwrap().is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    files.push(path);
                }
            }
        }
    }
    files.sort();
    files
}

fn extract_crate_targets(cleaned: &str, modules: &HashSet<String>) -> Vec<(String, usize)> {
    let path_re = regex::Regex::new(r"\bcrate::([A-Za-z_]\w*)").unwrap();
    let group_re = regex::Regex::new(r"\bcrate::\{").unwrap();
    let ident_re = regex::Regex::new(r"^([A-Za-z_]\w*)").unwrap();
    let mut hits = Vec::new();

    for cap in path_re.captures_iter(cleaned) {
        let m = cap.get(1).unwrap();
        let target = m.as_str();
        if modules.contains(target) {
            let line = cleaned[..m.start()].bytes().filter(|&b| b == b'\n').count() + 1;
            hits.push((target.to_owned(), line));
        }
    }

    for m in group_re.find_iter(cleaned) {
        let start = m.end();
        let bytes = cleaned.as_bytes();
        let mut depth = 1usize;
        let mut i = start;
        while i < bytes.len() && depth > 0 {
            if bytes[i] == b'{' {
                depth += 1;
            } else if bytes[i] == b'}' {
                depth -= 1;
            }
            i += 1;
        }
        let body = &cleaned[start..i.saturating_sub(1)];
        let mut item_start = 0usize;
        let mut d = 0usize;
        for (idx, ch) in body
            .char_indices()
            .chain(std::iter::once((body.len(), ',')))
        {
            match ch {
                '{' => d += 1,
                '}' => d = d.saturating_sub(1),
                ',' if d == 0 => {
                    let raw = &body[item_start..idx];
                    let trimmed = raw.trim();
                    if let Some(cap) = ident_re.captures(trimmed) {
                        let target = cap.get(1).unwrap().as_str();
                        if modules.contains(target) {
                            let off = start + item_start + raw.find(target).unwrap_or(0);
                            let line = cleaned[..off].bytes().filter(|&b| b == b'\n').count() + 1;
                            hits.push((target.to_owned(), line));
                        }
                    }
                    item_start = idx + 1;
                }
                _ => {}
            }
        }
    }
    hits
}

#[test]
fn low_layer_core_modules_have_no_reverse_edges() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let core_src = manifest_dir.join("crates/core/src");
    let lib_src =
        strip_comments_and_strings(&std::fs::read_to_string(core_src.join("lib.rs")).unwrap());
    let mod_re =
        regex::Regex::new(r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_]\w*)\s*;").unwrap();
    let modules: HashSet<String> = mod_re
        .captures_iter(&lib_src)
        .map(|cap| cap[1].to_owned())
        .collect();
    assert!(
        modules.len() >= 30,
        "expected >= 30 top-level core modules, found {}",
        modules.len()
    );

    let mut violations = Vec::new();
    for &(owner, allowed) in GUARDED_MODULES {
        assert!(
            modules.contains(owner),
            "guarded module `{owner}` is missing from crates/core/src/lib.rs"
        );
        let files = collect_module_files(&core_src, owner);
        assert!(
            !files.is_empty(),
            "guarded module `{owner}` matched no production files"
        );
        for path in files {
            let text = std::fs::read_to_string(&path).unwrap();
            let cleaned = strip_cfg_test(&strip_comments_and_strings(&text));
            let rel = path.strip_prefix(&core_src).unwrap_or(&path);
            for (target, line) in extract_crate_targets(&cleaned, &modules) {
                if target != owner && !allowed.contains(&target.as_str()) {
                    violations.push(format!("{owner} -> {target}  {}:{line}", rel.display()));
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "reverse edges found in guarded low-layer core modules:\n{}",
        violations.join("\n")
    );
}
