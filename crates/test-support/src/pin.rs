//! These tests check what copy mode writes into the working copy's files.
//! New games now default to load-time translation, so the test homes ask for
//! copy mode by name unless a test sets a mode of its own.

use std::path::Path;

pub fn copy_mode(home: &Path) {
    let path = home.join("config.json");
    let mut config = match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(serde_json::Value::Object(config)) => config,
            _ => return,
        },
        Err(_) => serde_json::Map::new(),
    };
    // A file from a newer version stays exactly as it is.
    if config.contains_key("translation_mode")
        || config
            .get("config_version")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|version| version > 4)
    {
        return;
    }
    config.insert("translation_mode".into(), "copy".into());
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(&path, serde_json::Value::Object(config).to_string()).unwrap();
}
