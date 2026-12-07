use rpgt::cache::TranslationCache;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn cache_writer_child() {
    if std::env::var_os("RPGMRT_CACHE_TEST_CHILD").is_none() {
        return;
    }
    let mut cache = TranslationCache::new("Japanese", "English").unwrap();
    assert!(cache.get_with_meta("old entry").is_some());
    writeln!(io::stderr(), "cache opened").unwrap();
    let mut signal = String::new();
    io::stdin().read_line(&mut signal).unwrap();
    assert_eq!(signal.trim_end(), "flush");
    cache.put("child entry", "from child");
    cache.flush().unwrap();
}

#[test]
fn separate_processes_merge_updates_without_resurrecting_dropped_entries() {
    let home = std::env::temp_dir().join(format!("rpgt-cache-e2e-{}", std::process::id()));
    let path = home.join("cache/japanese_english.json");
    let mut cache = TranslationCache::at(path.clone(), "Japanese", "English").unwrap();
    cache.put("old entry", "to be dropped");
    cache.flush().unwrap();

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "cache_e2e::cache_writer_child", "--nocapture"])
        .env("RPGMRT_HOME", &home)
        .env("RPGMRT_CACHE_TEST_CHILD", "1")
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let mut reader = BufReader::new(child.stderr.take().unwrap());
    let mut signal = String::new();
    reader.read_line(&mut signal).unwrap();
    assert_eq!(signal.trim_end(), "cache opened");

    cache.drop("old entry");
    cache.put("parent entry", "from parent");
    cache.flush().unwrap();
    writeln!(child.stdin.take().unwrap(), "flush").unwrap();
    assert!(child.wait().unwrap().success());

    let merged = TranslationCache::at(path, "Japanese", "English").unwrap();
    assert_eq!(
        merged.get_with_meta("parent entry").unwrap().0,
        "from parent"
    );
    assert_eq!(merged.get_with_meta("child entry").unwrap().0, "from child");
    assert!(merged.get_with_meta("old entry").is_none());
    fs::remove_dir_all(home).unwrap();
}
