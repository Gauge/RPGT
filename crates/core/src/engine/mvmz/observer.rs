//! Installation and status of the MV/MZ observer plugin.

use crate::observe::{check_copy, remove_if_present};
use crate::workdir;
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub const PLUGIN_NAME: &str = "RPGMrtObserve";
pub const PLUGIN_JS: &str = include_str!("../../../../../assets/RPGMrtObserve.js");
const DESCRIPTION: &str = "RPGT Active Translation Monitoring";

fn checked_js(root: &Path, js_base: &str) -> Result<PathBuf> {
    let dir = root.join(js_base);
    if dir.canonicalize()? != dir {
        anyhow::bail!("observer will not write through {}", dir.display());
    }
    Ok(dir)
}

/// Install (or repair) the observer in a prepared working copy. Idempotent.
pub(super) fn install_plugin(root: &Path, runtime_dir: &str) -> Result<()> {
    let js = checked_js(root, runtime_dir)?;
    let plugins_dir = js.join("plugins");
    std::fs::create_dir_all(&plugins_dir)?;
    if plugins_dir.canonicalize()? != plugins_dir {
        anyhow::bail!("observer will not write through {}", plugins_dir.display());
    }
    let js_path = plugins_dir.join(format!("{PLUGIN_NAME}.js"));
    if std::fs::read_to_string(&js_path).ok().as_deref() != Some(PLUGIN_JS) {
        crate::config::atomic_write(&js_path, PLUGIN_JS.as_bytes())?;
    }
    set_plugin_status(&js, true)
}

/// Plain launches also disable observer entries left by older versions or by
/// a process that exited before its capture could clean up.
pub(super) fn disable_stale_plugin(wd: &Path, capture_file: &str, log: &mut dyn FnMut(&str)) {
    for root in super::layout::WEB_ROOTS {
        let js_base = &Path::new(root).join("js").to_string_lossy().into_owned();
        if let Err(e) = try_disable_stale_plugin(wd, js_base, capture_file, log) {
            log(&format!(
                "monitor cleanup failed in {}: {e:#}",
                wd.join(js_base).display()
            ));
        }
    }
}

fn try_disable_stale_plugin(
    wd: &Path,
    js_base: &str,
    capture_file: &str,
    log: &mut dyn FnMut(&str),
) -> Result<()> {
    let path = wd.join(js_base).join("plugins.js");
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) if raw.contains(PLUGIN_NAME) => raw,
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let (_, entries, _) = parse_plugin_list(&raw)?;
    if !entries.iter().any(|entry| {
        is_observer(entry)
            && (entry["status"] == true
                || !entry["description"].is_string()
                || !entry["parameters"].is_object())
    }) {
        return Ok(());
    }

    let checked = (|| {
        let source = workdir::source_of(wd).context("missing working-copy source marker")?;
        check_copy(wd, &Path::new(&source).canonicalize()?)?;
        wd.canonicalize().map_err(anyhow::Error::from)
    })();
    let root = match checked {
        Ok(root) => root,
        Err(e) => {
            log(&format!(
                "monitor cleanup skipped in {}: {e:#}",
                wd.display()
            ));
            return Ok(());
        }
    };
    let js = checked_js(&root, js_base)?;
    remove_if_present(&root.join(capture_file))?;
    set_plugin_status(&js, false)
}

fn parse_plugin_list(raw: &str) -> Result<(String, Vec<Value>, String)> {
    let (prefix, body, suffix) =
        super::plugins::split(raw).context("unrecognized plugins.js format")?;
    Ok((prefix, serde_json::from_str(&body)?, suffix))
}

fn is_observer(entry: &Value) -> bool {
    entry.get("name").and_then(Value::as_str) == Some(PLUGIN_NAME)
}

fn set_plugin_status(js: &Path, enabled: bool) -> Result<()> {
    let list_path = js.join("plugins.js");
    let raw = std::fs::read_to_string(&list_path)
        .with_context(|| format!("reading {}", list_path.display()))?;
    let (prefix, mut list, suffix) = parse_plugin_list(&raw)?;
    let mut found = false;
    let mut changed = false;
    for entry in list.iter_mut().filter(|entry| is_observer(entry)) {
        found = true;
        if entry["status"] != enabled {
            entry["status"] = json!(enabled);
            changed = true;
        }
        if !entry["description"].is_string() {
            entry["description"] = json!(DESCRIPTION);
            changed = true;
        }
        if !entry["parameters"].is_object() {
            entry["parameters"] = json!({});
            changed = true;
        }
    }
    if enabled && !found {
        // Inside the load-time plugin's draw hooks, so the observer records
        // labels as they are drawn, translated.
        let position = list
            .iter()
            .position(|entry| entry["name"] == super::loadtime::PLUGIN_NAME)
            .unwrap_or(list.len());
        list.insert(
            position,
            json!({
                "name": PLUGIN_NAME, "status": true, "description": DESCRIPTION, "parameters": {}
            }),
        );
        changed = true;
    }
    if changed {
        let text = format!(
            "{prefix}{}{suffix}",
            super::data::dump_json(&Value::Array(list), " ")
        );
        crate::config::atomic_write(&list_path, text.as_bytes())?;
    }
    Ok(())
}

pub(super) fn disable_plugin(root: &Path, runtime_dir: &str) -> Result<()> {
    set_plugin_status(&checked_js(root, runtime_dir)?, false)
}
