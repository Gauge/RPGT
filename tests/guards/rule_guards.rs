//! Fast rule guards:
//! - Rule I6: `max_tokens` only appears in allowlisted production Rust files.
//! - Rule I4: production `.rs` files stay at or under 1,200 lines, or within
//!   150 lines of their checked-in baseline in `tests/file_size_baseline.txt`.
//! - Rule I2: every key declared in the `settings!` macro is documented in
//!   `docs/configuration.md`.
//! - HTTP client boundary: production `ureq::Agent` builders stay in
//!   `crates/core/src/http.rs`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Per-file baseline of production lines containing `max_tokens` (rule I6):
/// `(path, expected_line_count, reason)`.
///
/// Raising a count or adding a file requires explicit approval: translation
/// requests must not gain unapproved `max_tokens` caps. Lower counts pass with
/// a reminder to tighten the baseline here.
const MAX_TOKENS_BASELINE: &[(&str, usize, &str)] = &[
    // Default `config.json` template sets `"max_tokens": null` (legacy endpoint
    // override; no cap is sent by default).
    (
        "crates/core/src/config.rs",
        1,
        "default config template sets null legacy override",
    ),
    // Declares the optional legacy `max_tokens: i64` key in `settings!`.
    (
        "crates/core/src/config/settings.rs",
        1,
        "legacy max_tokens field in settings! macro",
    ),
    // Applies the approved Self Host single-line loop guard
    // (`4 * source_tokens + 64`, floor 96) when `loop_guard` is enabled.
    (
        "crates/core/src/harness/client.rs",
        1,
        "approved Self Host single-line loop guard",
    ),
    // Managed client keeps only transport overrides (strips legacy `max_tokens`).
    (
        "crates/core/src/llm/client.rs",
        1,
        "managed client strips legacy max_tokens override",
    ),
    // Applies approved Self Host batch/single-line loop guards, non-translation
    // stage caps (character sheet, language detection), and legacy endpoint override.
    (
        "crates/core/src/llm/requests.rs",
        19,
        "approved loop guards, non-translation stage caps, and legacy endpoint override",
    ),
    // Applies the 8,000-token external single-line retry limit (with rejection
    // fallback), batch cap rejection fallback, and empty-reply retry ladder.
    (
        "crates/core/src/llm/transport.rs",
        16,
        "8k external single-line retry, cap rejection fallback, and empty-reply ladder",
    ),
    // Logs active `max_tokens` knob in wire summaries.
    (
        "crates/core/src/llm/wire.rs",
        3,
        "wire summary logging of max_tokens knob",
    ),
    // Defines `EXTERNAL_SINGLE_CAP_VERDICT` and the `call_body` helper used by
    // endpoint capability/response-format probes.
    (
        "crates/core/src/provider.rs",
        3,
        "external single-line cap verdict key and capability probe helper",
    ),
    // Uses catalogue preflight ping/translation/response-format probe caps
    // (not translation requests).
    (
        "crates/core/src/provider/endpoint.rs",
        4,
        "catalogue preflight ping, translation, and response-format probes",
    ),
    // Stores catalogue defaults for non-translation and preflight caps
    // (`character_max_tokens`, `preflight_ping_max_tokens`,
    // `preflight_translation_max_tokens`, `detect_max_tokens`).
    (
        "crates/core/src/runtime/catalogue.rs",
        12,
        "catalogue defaults for non-translation and preflight caps",
    ),
];

const MAX_PRODUCTION_LINES: usize = 1200;
const MAX_BASELINE_GROWTH: usize = 150;

fn source_roots(manifest_dir: &Path) -> Vec<PathBuf> {
    let mut roots = vec![manifest_dir.join("src")];
    let crates_dir = manifest_dir.join("crates");
    let mut crate_entries: Vec<_> = std::fs::read_dir(&crates_dir)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", crates_dir.display()))
        .map(|entry| entry.unwrap().path())
        .collect();
    crate_entries.sort();
    for crate_dir in crate_entries {
        if is_developer_tool(&crate_dir) {
            continue;
        }
        let src = crate_dir.join("src");
        if src.is_dir() {
            roots.push(src);
        }
    }
    roots
}

/// A crate that is not part of the shipped app marks itself in its manifest with
/// `[package.metadata.rpgt]` `developer-tool = true`, like the binaries under `src/bin/`.
fn is_developer_tool(crate_dir: &Path) -> bool {
    std::fs::read_to_string(crate_dir.join("Cargo.toml")).is_ok_and(|manifest| {
        manifest
            .split("[package.metadata.rpgt]")
            .nth(1)
            .and_then(|table| table.split("\n[").next())
            .is_some_and(|table| {
                table
                    .lines()
                    .any(|line| line.replace(' ', "") == "developer-tool=true")
            })
    })
}

fn is_excluded_non_production(rel: &Path) -> bool {
    let file_name = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if file_name == "tests.rs" || file_name.ends_with("_tests.rs") || file_name.starts_with("test_")
    {
        return true;
    }
    if rel.components().any(|c| c.as_os_str() == "tests") {
        return true;
    }
    let norm = rel.to_string_lossy().replace('\\', "/");
    // `#[cfg(any(debug_assertions, test))]` dev-only GUI screenshot fixtures,
    // dev-only test-support crate, and optional developer binaries under `src/bin/`.
    norm == "crates/gui/src/gui/screenshots.rs"
        || norm.starts_with("crates/test-support/")
        || norm.starts_with("src/bin/")
}

fn collect_production_rust_files(manifest_dir: &Path) -> Vec<(String, PathBuf)> {
    let roots = source_roots(manifest_dir);
    assert!(
        roots.len() > 1,
        "expected src/ plus crates/*/src/, found only {roots:?}"
    );
    let mut out = Vec::new();
    for root in roots {
        let mut dirs = vec![root];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let rel = path.strip_prefix(manifest_dir).unwrap_or(&path);
                    if is_excluded_non_production(rel) {
                        continue;
                    }
                    let norm = rel.to_string_lossy().replace('\\', "/");
                    out.push((norm, path));
                }
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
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

/// Return a copy of `src` with `#[cfg(test)]` items replaced by spaces
/// (preserving line numbers) so production-only scans skip inline test modules.
fn strip_cfg_test_items(src: &str) -> String {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(len);
    let mut pending_cfg_test = false;
    let mut skip_brace_depth = 0usize;

    let push_slice = |out: &mut String, slice: &str, skipping: bool| {
        if skipping {
            for ch in slice.chars() {
                out.push(if ch == '\n' { '\n' } else { ' ' });
            }
        } else {
            out.push_str(slice);
        }
    };

    while i < len {
        let b = bytes[i];
        let skipping = skip_brace_depth > 0;

        // Line comment.
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            push_slice(&mut out, &src[start..i], skipping);
            continue;
        }
        // Nested block comment.
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if bytes[i] == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && i + 1 < len && bytes[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            push_slice(&mut out, &src[start..i], skipping);
            continue;
        }
        // Outer attribute `#[...]`.
        if !skipping && b == b'#' && i + 1 < len && bytes[i + 1] == b'[' {
            let start = i;
            i += 2;
            let attr_start = i;
            let mut bracket_depth = 1usize;
            while i < len && bracket_depth > 0 {
                match bytes[i] {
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
            let attr = &src[attr_start..i.saturating_sub(1)];
            if is_cfg_test_attr(attr) {
                pending_cfg_test = true;
            }
            out.push_str(&src[start..i]);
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
                let start = i;
                j += 1;
                while j < len {
                    if bytes[j] == b'"'
                        && j + 1 + hashes <= len
                        && bytes[j + 1..j + 1 + hashes].iter().all(|&c| c == b'#')
                    {
                        j += 1 + hashes;
                        break;
                    }
                    j += 1;
                }
                push_slice(&mut out, &src[start..j], skipping || pending_cfg_test);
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
            let start = i;
            while j < len {
                match bytes[j] {
                    b'\\' if j + 1 < len => j += 2,
                    b'"' => {
                        j += 1;
                        break;
                    }
                    _ => {
                        let ch = src[j..].chars().next().unwrap();
                        j += ch.len_utf8();
                    }
                }
            }
            push_slice(&mut out, &src[start..j], skipping || pending_cfg_test);
            i = j;
            continue;
        }
        // Char literal (avoid confusing lifetimes like `'a`).
        if b == b'\'' {
            if i + 1 < len && bytes[i + 1] == b'\\' {
                let start = i;
                i = (i + 3).min(len);
                while i < len && bytes[i] != b'\'' && bytes[i] != b'\n' {
                    i += 1;
                }
                if i < len && bytes[i] == b'\'' {
                    i += 1;
                }
                push_slice(&mut out, &src[start..i], skipping);
                continue;
            } else if i + 1 < len {
                let ch = src[i + 1..].chars().next().unwrap();
                let after = i + 1 + ch.len_utf8();
                if after < len && bytes[after] == b'\'' {
                    push_slice(&mut out, &src[i..after + 1], skipping);
                    i = after + 1;
                    continue;
                }
            }
        }

        if b == b'{' {
            if skip_brace_depth > 0 {
                skip_brace_depth += 1;
            } else if pending_cfg_test {
                pending_cfg_test = false;
                skip_brace_depth = 1;
            }
            out.push(if skip_brace_depth > 0 { ' ' } else { '{' });
            i += 1;
            continue;
        }
        if b == b'}' {
            let was_skipping = skip_brace_depth > 0;
            skip_brace_depth = skip_brace_depth.saturating_sub(1);
            out.push(if was_skipping { ' ' } else { '}' });
            i += 1;
            continue;
        }
        if b == b';' && skip_brace_depth == 0 && pending_cfg_test {
            pending_cfg_test = false;
            out.push(';');
            i += 1;
            continue;
        }

        let ch = src[i..].chars().next().unwrap();
        if skip_brace_depth > 0 || pending_cfg_test {
            out.push(if ch == '\n' { '\n' } else { ' ' });
        } else {
            out.push(ch);
        }
        i += ch.len_utf8();
    }

    out
}

#[test]
fn max_tokens_only_appears_in_allowlisted_production_files() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = collect_production_rust_files(manifest_dir);
    assert!(
        files.len() > 100,
        "expected to scan workspace crates, only found {} files",
        files.len()
    );

    let baseline: BTreeMap<&str, (usize, &str)> = MAX_TOKENS_BASELINE
        .iter()
        .map(|&(path, count, reason)| (path, (count, reason)))
        .collect();
    assert_eq!(
        baseline.len(),
        MAX_TOKENS_BASELINE.len(),
        "duplicate path in MAX_TOKENS_BASELINE"
    );

    let mut violations = Vec::new();
    for (rel, path) in &files {
        let text = std::fs::read_to_string(path).unwrap();
        let prod = strip_cfg_test_items(&text);
        let hits: Vec<(usize, String)> = prod
            .lines()
            .enumerate()
            .filter(|(_, line)| line.contains("max_tokens"))
            .map(|(idx, line)| (idx + 1, line.trim().to_owned()))
            .collect();

        match baseline.get(rel.as_str()) {
            Some(&(expected, reason)) => {
                if hits.len() > expected {
                    let listing = hits
                        .iter()
                        .map(|(ln, txt)| format!("  {rel}:{ln}: {txt}"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    violations.push(format!(
                        "{rel}: found {} production lines containing `max_tokens` (baseline {expected}; {reason}):\n{listing}",
                        hits.len()
                    ));
                } else if hits.len() < expected {
                    eprintln!(
                        "note: {rel} now has {} production lines containing `max_tokens` (baseline {expected}); please lower MAX_TOKENS_BASELINE in tests/rule_guards.rs",
                        hits.len()
                    );
                }
            }
            None if !hits.is_empty() => {
                for (ln, txt) in hits {
                    violations.push(format!("{rel}:{ln}: {txt}"));
                }
            }
            None => {}
        }
    }

    assert!(
        violations.is_empty(),
        "`max_tokens` exceeded baseline or appeared in non-allowlisted production Rust code (rule I6):\n{}",
        violations.join("\n")
    );
}

fn load_file_size_baseline(path: &Path) -> BTreeMap<String, usize> {
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
    let mut map = BTreeMap::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let count_str = parts
            .next()
            .unwrap_or_else(|| panic!("{}:{}: missing line count", path.display(), idx + 1));
        let rel = parts
            .next()
            .unwrap_or_else(|| panic!("{}:{}: missing file path", path.display(), idx + 1));
        assert!(
            parts.next().is_none(),
            "{}:{}: unexpected extra fields",
            path.display(),
            idx + 1
        );
        let count: usize = count_str.parse().unwrap_or_else(|e| {
            panic!(
                "{}:{}: invalid line count '{count_str}': {e}",
                path.display(),
                idx + 1
            )
        });
        let prev = map.insert(rel.to_owned(), count);
        assert!(
            prev.is_none(),
            "{}:{}: duplicate baseline entry for {rel}",
            path.display(),
            idx + 1
        );
    }
    map
}

#[test]
fn production_rust_files_respect_size_baseline() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let baseline_path = manifest_dir.join("tests/file_size_baseline.txt");
    let baseline = load_file_size_baseline(&baseline_path);
    let files = collect_production_rust_files(manifest_dir);
    assert!(
        files.len() > 100,
        "expected to scan workspace crates, only found {} files",
        files.len()
    );

    let mut violations = Vec::new();
    for (rel, path) in &files {
        let text = std::fs::read_to_string(path).unwrap();
        let lines = text.lines().count();
        if let Some(&base) = baseline.get(rel) {
            let cap = base + MAX_BASELINE_GROWTH;
            if lines > cap {
                violations.push(format!(
                    "{rel}: {lines} lines (baseline {base}, cap {cap}, grew by {})",
                    lines - base
                ));
            }
        } else if lines > MAX_PRODUCTION_LINES {
            violations.push(format!(
                "{rel}: {lines} lines (exceeds {MAX_PRODUCTION_LINES}-line limit; split the file or justify a baseline)"
            ));
        }
    }

    assert!(
        violations.is_empty(),
        "Production Rust file size limit exceeded (rule I4):\n{}",
        violations.join("\n")
    );
}

fn parse_settings_macro_keys(src: &str) -> Vec<String> {
    let marker = "\nsettings! {";
    let start = src
        .find(marker)
        .expect("expected `settings! {` invocation in crates/core/src/config/settings.rs")
        + marker.len();
    let rest = &src[start..];

    let mut keys = Vec::new();
    let mut brace_depth = 1usize;
    for raw in rest.lines() {
        let line = raw.split("//").next().unwrap_or("").trim();
        let opens = line.bytes().filter(|&b| b == b'{').count();
        let closes = line.bytes().filter(|&b| b == b'}').count();
        if brace_depth == 2 && !line.is_empty() && !line.starts_with('}') {
            if let Some((name, _)) = line.split_once(':') {
                let name = name.trim();
                if !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                {
                    keys.push(name.to_owned());
                }
            }
        }
        brace_depth = brace_depth + opens - closes;
        if brace_depth == 0 {
            break;
        }
    }
    keys
}

#[test]
fn config_docs_cover_every_settings_key() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let settings_src =
        std::fs::read_to_string(manifest_dir.join("crates/core/src/config/settings.rs")).unwrap();
    let config_doc = std::fs::read_to_string(manifest_dir.join("docs/configuration.md")).unwrap();

    let keys = parse_settings_macro_keys(&settings_src);
    assert!(
        keys.len() >= 40,
        "expected to parse at least 40 settings! keys, found {}",
        keys.len()
    );

    let missing: Vec<_> = keys
        .iter()
        .filter(|key| !config_doc.contains(&format!("`{key}`")))
        .cloned()
        .collect();

    assert!(
        missing.is_empty(),
        "Keys declared in crates/core/src/config/settings.rs missing from docs/configuration.md (rule I2):\n{}",
        missing.join("\n")
    );
}

/// Unconditional `#[doc(hidden)] pub` / `pub(super)` test hooks in `rpgt-core`
/// and the only non-test source files allowed to mention each one (their
/// defining/wiring modules).
const TEST_HOOKS: &[(&str, &[&str])] = &[
    ("with_test_session", &["crates/core/src/activity.rs"]),
    ("record_fixture", &["crates/core/src/game_mode.rs"]),
    ("test_flush", &["crates/core/src/autofix/seen.rs"]),
    (
        "test_walks_on_this_thread",
        &["crates/core/src/pipeline/scan_memo.rs"],
    ),
    (
        "with_fixture_server",
        &["crates/core/src/runtime/translator.rs"],
    ),
    (
        "start_fixture",
        &[
            "crates/core/src/runtime/translator.rs",
            "crates/core/src/runtime/catalogue.rs",
            "crates/core/src/runtime/server.rs",
        ],
    ),
];

#[test]
fn test_hooks_are_not_called_from_production_code() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = collect_production_rust_files(manifest_dir);
    assert!(
        files.len() > 80,
        "expected to scan workspace crates, only scanned {} files",
        files.len()
    );

    let mut violations = Vec::new();
    for (rel, path) in &files {
        let src = std::fs::read_to_string(path).unwrap();
        let prod = strip_cfg_test_items(&src);
        for &(hook, owners) in TEST_HOOKS {
            if owners.contains(&rel.as_str()) {
                continue;
            }
            for (index, line) in prod.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                if code.contains(hook) {
                    violations.push(format!("{rel}:{}: references `{hook}`", index + 1));
                }
            }
        }
    }

    assert!(
        violations.is_empty(),
        "Production code outside a hook's own module must not reference test hooks (rule A6):\n{}",
        violations.join("\n")
    );
}

#[test]
fn http_clients_are_built_only_in_core_http_module() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let files = collect_production_rust_files(manifest_dir);
    assert!(
        files.len() > 80,
        "expected to scan workspace crates, only scanned {} files",
        files.len()
    );

    const ALLOWED_FILE: &str = "crates/core/src/http.rs";
    const BUILDERS: &[&str] = &[
        "Agent::config_builder",
        "Agent::new_with_defaults",
        "ureq::agent(",
    ];

    let mut saw_allowed_file = false;
    let mut violations = Vec::new();
    for (rel, path) in &files {
        if rel == ALLOWED_FILE {
            saw_allowed_file = true;
            continue;
        }
        let src = std::fs::read_to_string(path).unwrap();
        let prod = strip_cfg_test_items(&src);
        for (index, line) in prod.lines().enumerate() {
            let code = line.split("//").next().unwrap_or("");
            for &builder in BUILDERS {
                if code.contains(builder) {
                    violations.push(format!("{rel}:{}: calls `{builder}`", index + 1));
                }
            }
        }
    }

    assert!(
        saw_allowed_file,
        "expected to find {ALLOWED_FILE} among production files"
    );
    assert!(
        violations.is_empty(),
        "Production HTTP clients must be constructed via `{ALLOWED_FILE}`:\n{}",
        violations.join("\n")
    );
}
