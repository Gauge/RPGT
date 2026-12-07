//! Keep OS commands and Linux process internals in the platform layer (rule F1).

use std::path::{Path, PathBuf};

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

fn is_platform_module(src_root: &Path, path: &Path) -> bool {
    path == src_root.join("platform") || path == src_root.join("platform.rs")
}

#[test]
fn operating_system_commands_and_proc_reads_stay_in_platform() {
    let forbidden = regex::Regex::new(
        r#"(?s)Command::new\s*\(\s*"cp"|"(?:xdg-open|explorer\.exe)"|"/proc(?:/|")"#,
    )
    .unwrap();
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let roots = source_roots(manifest_dir);
    assert!(
        roots.len() > 1,
        "expected src/ plus crates/*/src/, found only {roots:?}"
    );

    let mut scanned = 0usize;
    let mut violations = Vec::new();
    for root in roots {
        let mut directories = vec![root.clone()];
        while let Some(dir) = directories.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if is_platform_module(&root, &path) {
                    continue;
                }
                if entry.file_type().unwrap().is_dir() {
                    directories.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    scanned += 1;
                    let text = std::fs::read_to_string(&path).unwrap();
                    if let Some(hit) = forbidden.find(&text) {
                        let line = text[..hit.start()].bytes().filter(|&b| b == b'\n').count() + 1;
                        let rel = path.strip_prefix(manifest_dir).unwrap_or(&path);
                        violations.push(format!("{}:{line}: {}", rel.display(), hit.as_str()));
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
        violations.is_empty(),
        "OS access outside platform (rule F1):\n{}",
        violations.join("\n")
    );
}
