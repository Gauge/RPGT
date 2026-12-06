//! Configuration and data paths.
//!
//! Reads/writes `~/.rpg-translator/config.json` — the shared user config,
//! with merge-on-save semantics so keys this tool does not know about are
//! preserved, never clobbered.

use crate::{connections::Connection, keychain};
use anyhow::{Context, Result};
pub use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

mod settings;
use crate::game_mode::GameMode;
pub use settings::{GameSettings, Settings, TranslatorSelection};

// Version 4 readers already preserve unknown keys. Keep their stamp for the
// shared settings envelope; the presence of the legacy maps identifies the
// per-game records that still need upgrading within that envelope.
const CONFIG_VERSION: u64 = 4;
pub const DEFAULT_TEXT_FIT_MIN_FONT_SIZE: i64 = 8;
const CONNECTIONS: &str = "connections";
const ACTIVE_CONNECTION: &str = "active_connection";
const KEY_WARNING: &str = "connection_key_warning";
const DEFERRED_KEY_WARNING: &str = "No system keychain is available, so the API key stays in config.json as before. It moves to the keychain once one is available";
const LEGACY_CONNECTION: [&str; 4] = ["api_url", "api_key", "model", "api_key_endpoint"];

pub const NO_ENDPOINT: &str = "no endpoint configured (select a connection in Translator)";

/// One selection applies to every game. Endpoint mode uses the active connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Translator<'a> {
    Endpoint,
    Managed(&'a str),
}

pub const TRANSLATOR_KEY: &str = "translator";

pub fn translator(cfg: &Settings) -> Result<Translator<'_>> {
    match &cfg.connection.translator {
        Some(TranslatorSelection::Endpoint(_)) => Ok(Translator::Endpoint),
        Some(TranslatorSelection::Managed { managed }) if !managed.is_empty() => {
            Ok(Translator::Managed(managed))
        }
        None if !cfg.contains_key(TRANSLATOR_KEY) => {
            let legacy = cfg.connection.managed_model.as_deref().unwrap_or("").trim();
            Ok(if legacy.is_empty() {
                Translator::Endpoint
            } else {
                Translator::Managed(legacy)
            })
        }
        _ => anyhow::bail!("invalid translator selection"),
    }
}

impl Translator<'_> {
    pub fn setting(self) -> Value {
        match self {
            Self::Endpoint => "endpoint".into(),
            Self::Managed(id) => serde_json::json!({ "managed": id }),
        }
    }
}

/// The key of the separate Improve model that 1.0.0 kept.
/// One model now does everything (owner, 2026-11-27): a leftover key is
/// ignored, never read and never migrated into the translator.
const LEGACY_IMPROVE_MODEL_KEY: &str = "improve_model";

/// What identifies the selected translator in effective settings: a change in
/// any of these is a model switch. Endpoint mode resolves the active
/// connection into the address and model, so both are compared.
pub fn translator_identity(cfg: &Settings) -> (Value, String, String, String) {
    (
        translator(cfg)
            .map(Translator::setting)
            .unwrap_or(Value::Null),
        cfg.connection
            .active_connection
            .as_deref()
            .unwrap_or("")
            .to_owned(),
        crate::provider::normalize_base(cfg.connection.api_url.as_deref().unwrap_or("")),
        cfg.connection.model.as_deref().unwrap_or("").to_owned(),
    )
}

/// The settings that select the translator, copied from `from` into `into`
/// for a run that switches model part way. Everything else in `into` (the
/// language pair the run settled, per-game options) stays as it was.
pub fn apply_translator_selection(into: &mut Settings, from: &Settings) {
    const KEYS: [&str; 9] = [
        TRANSLATOR_KEY,
        "managed_model",
        ACTIVE_CONNECTION,
        CONNECTIONS,
        "api_url",
        "api_key",
        "model",
        "api_key_endpoint",
        KEY_WARNING,
    ];
    for key in KEYS {
        match from.value(key) {
            Some(value) => {
                into.insert(key.into(), value);
            }
            None => {
                into.remove(key);
            }
        }
    }
}

/// Where config, cache and telemetry live.
///
/// `RPGMRT_HOME` overrides it, which keeps a run fully isolated from the
/// shared translation cache — used by the end-to-end tests, and handy for
/// trying a second endpoint without touching real work.
pub fn app_dir() -> PathBuf {
    crate::platform::app_dir()
}

pub fn config_path() -> PathBuf {
    app_dir().join("config.json")
}

pub fn cache_dir() -> PathBuf {
    app_dir().join("cache")
}

/// The model this tool asks an endpoint for unless the user names another one.
///
/// A default model is a *speed* decision, and it was measured, not guessed: on
/// one OpenAI-compatible gateway serving five aliases, a 10-string batch cost
/// 42.8 s and 1 333 completion tokens on a reasoning alias (`qwen-quality`), of
/// which 4 334 characters were the model's private reasoning text, against 1.1 s
/// and 91 tokens with zero reasoning on `gemma-4-26b-translate` — the same
/// strings, the same prompt, the same server. Every reasoning token is paid for
/// at ~24 tok/s on the user's clock, so the default is the alias that answers
/// instead of deliberating.
///
/// It is a preference, never an assumption: `provider::profile_for` only asks
/// for it when the endpoint's own model list contains it, and falls back to the
/// probed pick when it does not, so a default name can never be the reason a
/// run cannot start on somebody else's server.
pub const DEFAULT_MODEL: &str = "gemma-4-26b-translate";
pub const DEFAULT_THINKING_EFFORT: &str = "xhigh";

pub fn thinking_level(cfg: &Settings) -> &'static str {
    let level = cfg
        .translation
        .thinking_effort
        .as_deref()
        .unwrap_or(DEFAULT_THINKING_EFFORT);
    ["off", "minimal", "low", "medium", "high", "xhigh", "max"]
        .into_iter()
        .find(|choice| level.eq_ignore_ascii_case(choice))
        .unwrap_or("off")
}

pub fn state_dir() -> PathBuf {
    app_dir().join("state")
}

pub fn defaults() -> Settings {
    default_values().into()
}

fn default_values() -> Map<String, Value> {
    let request = crate::runtime::request_defaults();
    serde_json::json!({
        "cpu_only": false,
        "library_paths": crate::library::default_library().into_iter().collect::<Vec<_>>(),
        "measure_coverage": true,
        "auto_fix_default": true,
        "check_for_updates": true,
        "keep_activity_log": true,
        "activity_keep_days": 30,
        "activity_keep_mb": 200,
        "api_url": "",
        "api_key": "",
        "endpoint_translation_only": false,
        "model": DEFAULT_MODEL,
        "source_language": "auto",
        "target_language": "English",
        "batch_strings": request.endpoint_batch_strings,
        "batch_chars": request.endpoint_batch_chars,
        "temperature": request.endpoint_temperature,
        "max_tokens": null,
        "timeout": 600,
        // Every request line and every response line, plus the raw body of each
        // call, into the log the window shows and the terminal prints. Off by
        // default because a response body carries the game's own text; switch it
        // on when a run is doing something that needs reading, not guessing.
        "trace_api": false,
        "no_thinking": false,
        // Reasoning is on at the hardest level by default: this tool is meant to
        // be started and left alone, and a better line is worth the extra
        // minutes. `llm.rs` sends the level only through a parameter the
        // provider probe verified, so an endpoint that cannot take one keeps its
        // own default instead of failing every batch.
        "thinking_effort": DEFAULT_THINKING_EFFORT,
        // Launch is one choice for every game, so it has to survive a restart.
        // Before these keys existed the GUI passed 1280x720 at 60 Hz as literals
        // and whatever Proton build had been picked was forgotten at the next
        // start; an empty `proton` means "the newest stable one that was found".
        "proton": "",
        "gamescope": false,
        "gamescope_fullscreen": false,
        "launch_width": 1280,
        "launch_height": 720,
        // An absent launch_refresh uses the display timing at launch.
        "translate_plugin_params": true,
        "translate_plugin_sources": false,
        // Script commands (codes 355/655): off | allowlist | review. The
        // allowlist rewrites only the literals a display sink was proven to
        // take; sinks the stock engine table cannot know go in display_sinks /
        // never_sinks or in <game>/rpgmrt-text-policy.json (sinks.rs).
        "translate_script_literals": "allowlist",
        "display_sinks": [],
        "never_sinks": [],
        // Each game is translated as it loads (the translation file beside
        // its executable, a thin working copy) or written into a full game
        // copy; this is the choice new games start with (game_mode.rs).
        // `translation_mode` ("copy" | "load_time" | "draw_time") and `working_copy`
        // ("full" | "thin") are not defaults: set by hand, they override
        // every game's own choice.
        "copy_mode_default": false,
        "text_fit_enabled": true,
        "text_backstop_enabled": true,
        "text_fit_min_font_size": DEFAULT_TEXT_FIT_MIN_FONT_SIZE,
        "text_fit_messages": false,
        "text_fit_single_line": true,
        "text_fit_multi_line": true,
        // Overrides, not settings: the plugin measures each row's cell from
        // the companion value the game right-aligns in it (textfit.rs),
        // and excludes nothing by name any more. These two
        // keys are absent from the Settings tab on purpose — they exist for
        // hand-editing the one row the learner cannot see, and a class listed
        // here wins outright over what was learned.
        "text_fit_excluded_windows": [],
        "text_fit_cell_widths": []
    })
    .as_object()
    .unwrap()
    .clone()
}

pub fn ensure_dirs() -> Result<()> {
    for d in [app_dir(), cache_dir(), state_dir()] {
        std::fs::create_dir_all(&d)?;
    }
    Ok(())
}

/// Missing stamps are version 1. Invalid stamps fail before the body is interpreted.
pub(crate) fn check_version(stamp: Option<&Value>, name: &str, current: u64) -> Result<u64> {
    let version = match stamp {
        None => 1,
        Some(value) => value
            .as_u64()
            .with_context(|| format!("invalid {name} version (expected a positive integer)"))?,
    };
    anyhow::ensure!(
        (1..=current).contains(&version),
        "unsupported {name} version {version} (supports 1 through {current})",
    );
    Ok(version)
}

pub(crate) fn parse_versioned<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
    name: &str,
    current: u64,
) -> Result<T> {
    let mut object: Map<String, Value> =
        serde_json::from_slice(bytes).with_context(|| format!("could not parse {name}"))?;
    let version = check_version(object.get("version"), name, current)?;
    object.insert("version".into(), version.into());
    serde_json::from_value(Value::Object(object)).with_context(|| format!("invalid {name}"))
}

pub(crate) fn parse_json_record(
    bytes: &[u8],
    name: &str,
    current: u64,
) -> Result<(Map<String, Value>, u64)> {
    let record: Map<String, Value> = serde_json::from_slice(bytes)
        .with_context(|| format!("could not parse {name} JSON record"))?;
    let version = check_version(record.get("v"), name, current)?;
    Ok((record, version))
}

pub fn read_object(path: &Path) -> Result<Option<Map<String, Value>>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
    };
    // Windows PowerShell 5 (`-Encoding utf8`) and older Notepad start the
    // file with a byte order mark, which JSON doesn't allow.
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    serde_json::from_str(text)
        .with_context(|| format!("could not parse {}", path.display()))
        .map(Some)
}

fn read_config(path: &Path) -> Result<Map<String, Value>> {
    let mut saved = read_object(path)?.unwrap_or_default();
    let version = check_version(
        saved.get("config_version"),
        &path.display().to_string(),
        CONFIG_VERSION,
    )?;
    migrate_settings(&mut saved, version);
    // Callers only receive settings, so the stamp cannot become a GUI setting.
    saved.remove("config_version");
    Ok(saved)
}

/// Upgrade settings written by an older version. The next save stamps the
/// current version.
///
/// - 3 → 4: Improve chose its judge automatically (Gemma 4 12B on Self Host).
///   Version 4 added `improve_model`; no version before 4 wrote the key, so one
///   found there is dropped. After 1.0.0 the key is ignored at every version
///   (one model does everything); a version 4 file keeps it untouched on disk.
/// - The legacy per-game maps in versions 1 through 4 become a single
///   per-game record. Version 4 readers skip the new key.
fn migrate_settings(saved: &mut Map<String, Value>, version: u64) {
    if version < 4 {
        saved.remove(LEGACY_IMPROVE_MODEL_KEY);
    }
    migrate_games(saved);
}

const OLD_GAME_KEYS: [&str; 3] = ["copy_mode_games", "draw_time_games", "auto_fix_games"];

fn old_flags(map: Option<&Value>) -> impl Iterator<Item = (&String, bool)> {
    map.and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| value.as_bool().map(|flag| (key, flag)))
}

fn migrate_games(saved: &mut Map<String, Value>) {
    // Preserve an unrecognized value for this key along with the old maps.
    if saved.get("games").is_some_and(|value| !value.is_object()) {
        return;
    }
    let [copy, draw, auto_fix] = OLD_GAME_KEYS.map(|key| saved.remove(key));
    let mut legacy = std::collections::BTreeMap::<String, GameSettings>::new();
    for (key, copy) in old_flags(copy.as_ref()) {
        legacy.entry(key.clone()).or_default().mode = Some(crate::game_mode::copy_choice(copy));
    }
    for (key, draw) in old_flags(draw.as_ref()) {
        if draw {
            let game = legacy.entry(key.clone()).or_default();
            if game.mode != Some(GameMode::GameCopy) {
                game.mode = Some(GameMode::ScreenOnly);
            }
        }
    }
    for (key, auto_fix) in old_flags(auto_fix.as_ref()) {
        legacy.entry(key.clone()).or_default().auto_fix = Some(auto_fix);
    }
    if legacy.is_empty() {
        return;
    }
    let games = saved
        .entry("games")
        .or_insert_with(|| Value::Object(Map::new()));
    if let Some(games) = games.as_object_mut() {
        for (key, game) in legacy {
            let record = games
                .entry(key)
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(record) = record.as_object_mut() {
                if let Some(mode) = game.mode {
                    record.entry("mode").or_insert_with(|| mode.name().into());
                }
                if let Some(auto_fix) = game.auto_fix {
                    record.entry("auto_fix").or_insert_with(|| auto_fix.into());
                }
            }
        }
    }
}

/// Defaults merged with the saved settings, with an error for unreadable files.
pub fn try_load_config() -> Result<Settings> {
    load_config_at(&config_path())
}

/// Compatibility helper for callers that can run with default settings.
pub fn load_config() -> Settings {
    match try_load_config() {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("{e:#}");
            defaults()
        }
    }
}

fn load_config_at(path: &Path) -> Result<Settings> {
    load_config_with(path, keychain::set, keychain::get, keychain::session_only)
}

fn load_config_with(
    path: &Path,
    store: impl Fn(&Path, &str, &str) -> bool,
    get: impl Fn(&Path, &str) -> Result<Option<String>>,
    session_only: impl Fn(&Path, &str) -> bool,
) -> Result<Settings> {
    let mut saved = read_config(path)?;
    if has_legacy_connection(&saved) {
        let _lock = lock_file(&path.with_extension("json.lock"))?;
        saved = read_config(path)?;
        migrate_connection(path, &mut saved, store)?;
    }
    effective_config(path, saved, get, session_only)
}

fn effective_config(
    path: &Path,
    mut saved: Map<String, Value>,
    get: impl Fn(&Path, &str) -> Result<Option<String>>,
    session_only: impl Fn(&Path, &str) -> bool,
) -> Result<Settings> {
    // A stale True must not resurrect translating editor-only echoes.
    saved.remove("translate_editor_meta");
    let deferred = has_legacy_connection(&saved);
    let legacy_library = !saved.contains_key("library_paths");
    let mut values = default_values();
    values.extend(saved);
    let mut cfg = Settings::from(values);
    // Project the legacy key in memory. Other settings saves leave it alone.
    if legacy_library {
        if let Some(path) = &cfg.paths.library_path {
            cfg.paths.library_paths = Some(vec![Value::from(path.clone())]);
        }
    }
    let selection = translator(&cfg)?.setting();
    if deferred {
        let address =
            crate::provider::normalize_base(cfg.connection.api_url.as_deref().unwrap_or(""));
        let key_address = crate::provider::normalize_base(
            cfg.connection
                .api_key_endpoint
                .as_deref()
                .unwrap_or(&address),
        );
        if selection != "endpoint" || address.is_empty() || key_address != address {
            cfg.connection.api_key = Some(String::new());
        }
    }
    cfg.insert(TRANSLATOR_KEY.into(), selection);
    apply_connection(path, &mut cfg, get, session_only)?;
    if deferred {
        eprintln!("{DEFERRED_KEY_WARNING}");
        let warning = connection_key_warning(&cfg).map_or_else(
            || DEFERRED_KEY_WARNING.to_owned(),
            |other| format!("{DEFERRED_KEY_WARNING}. {other}"),
        );
        cfg.connection.connection_key_warning = Some(warning);
    }
    Ok(cfg)
}

fn has_legacy_connection(disk: &Map<String, Value>) -> bool {
    LEGACY_CONNECTION.iter().any(|key| disk.contains_key(*key))
}

fn write_config(path: &Path, disk: &Map<String, Value>) -> Result<()> {
    if let Some(mut previous) = read_object(path)? {
        if OLD_GAME_KEYS.iter().any(|key| previous.contains_key(*key)) {
            let version = check_version(
                previous.get("config_version"),
                &path.display().to_string(),
                CONFIG_VERSION,
            )?;
            // Connection migration already uses a credential-free backup.
            previous.remove("api_key");
            backup_config(path, version, &previous)?;
        }
    }
    let mut stamped = disk.clone();
    stamped.insert("config_version".into(), CONFIG_VERSION.into());
    atomic_write(path, &serde_json::to_vec_pretty(&stamped)?)
}

fn backup_config(path: &Path, version: u64, previous: &Map<String, Value>) -> Result<()> {
    let backup = path.with_extension(format!("json.v{version}.bak"));
    if !backup.try_exists()? {
        atomic_write(&backup, &serde_json::to_vec_pretty(previous)?)?;
    }
    anyhow::ensure!(
        read_object(&backup)?.as_ref() == Some(previous),
        "could not verify the config backup at {}",
        backup.display(),
    );
    Ok(())
}

fn migrate_connection(
    path: &Path,
    disk: &mut Map<String, Value>,
    store: impl Fn(&Path, &str, &str) -> bool,
) -> Result<()> {
    if !has_legacy_connection(disk) {
        return Ok(());
    }
    let settings = Settings::from(disk.clone());
    let connection = &settings.connection;
    let address = crate::provider::normalize_base(connection.api_url.as_deref().unwrap_or(""));
    let model = connection.model.as_deref().unwrap_or("").trim().to_owned();
    let key = connection.api_key.as_deref().unwrap_or("");
    let key_address =
        crate::provider::normalize_base(connection.api_key_endpoint.as_deref().unwrap_or(&address));
    let mut profiles = connections(&settings)?;
    let mut current = None;
    let mut credential = None;
    if !address.is_empty() {
        let id = connection_id("Imported connection", &address, &model);
        current = Some(id.clone());
        let has_key = key_address == address && !key.is_empty();
        if has_key {
            credential = Some(id.clone());
        }
        profiles.retain(|profile| profile.id != id);
        profiles.insert(
            0,
            Connection {
                id,
                name: "Imported connection".into(),
                address: address.clone(),
                model,
                price_per_million: None,
                has_key,
                thinking: None,
            },
        );
    }
    // Older URL edits could leave a key belonging to the former endpoint.
    // Preserve that credential without ever sending it to the current address.
    if !key.is_empty() && (key_address != address || current.is_none()) {
        let name = "Imported credential";
        let id = connection_id(name, &key_address, "");
        credential = Some(id.clone());
        profiles.retain(|profile| profile.id != id);
        profiles.push(Connection {
            id,
            name: name.into(),
            address: key_address.clone(),
            model: String::new(),
            price_per_million: None,
            has_key: true,
            thinking: None,
        });
    }
    // Keep the only durable copy of the key in place until the keychain accepts
    // it. A later load can retry without having to recover from a backup.
    if let Some(account) = credential {
        if !store(path, &account, key) {
            return Ok(());
        }
    }
    let mut previous =
        read_object(path)?.context("legacy settings disappeared during migration")?;
    // The keychain already holds the credential, so the backup only needs
    // the other legacy settings.
    previous.remove("api_key");
    backup_config(path, 1, &previous)?;
    for key in LEGACY_CONNECTION {
        disk.remove(key);
    }
    disk.insert(CONNECTIONS.into(), serde_json::to_value(profiles)?);
    if let Some(id) = current {
        // A new connection may have been selected while migration was deferred.
        disk.entry(ACTIVE_CONNECTION).or_insert_with(|| id.into());
    }
    write_config(path, disk)
}

pub fn connections(cfg: &Settings) -> Result<Vec<Connection>> {
    anyhow::ensure!(
        cfg.extra(CONNECTIONS).is_none(),
        "invalid saved connections"
    );
    Ok(cfg.connection.connections.clone().unwrap_or_default())
}

pub fn active_connection(cfg: &Settings) -> Result<Option<Connection>> {
    anyhow::ensure!(
        cfg.extra(ACTIVE_CONNECTION).is_none(),
        "invalid active connection"
    );
    let Some(id) = &cfg.connection.active_connection else {
        return Ok(None);
    };
    connections(cfg)?
        .into_iter()
        .find(|profile| profile.id == *id)
        .context("active connection is missing")
        .map(Some)
}

pub fn connection_id(name: &str, address: &str, model: &str) -> String {
    let mut digest = Sha256::new();
    for field in [name, address, model] {
        digest.update((field.len() as u64).to_le_bytes());
        digest.update(field.as_bytes());
    }
    format!("{:x}", digest.finalize())
}

/// Structured keychain warning so the GUI can localize it while the CLI keeps
/// the English text via [`connection_key_warning`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeychainWarning {
    SessionOnly,
    ReadFailed,
    DeferredMigration,
}

impl std::fmt::Display for KeychainWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SessionOnly => f.write_str(keychain::SESSION_ONLY),
            Self::ReadFailed => f.write_str(
                "The API key could not be read from the OS keychain. Re-enter it in Translator.",
            ),
            Self::DeferredMigration => f.write_str(DEFERRED_KEY_WARNING),
        }
    }
}

pub fn connection_key_warning(cfg: &Settings) -> Option<&str> {
    cfg.connection.connection_key_warning.as_deref()
}

pub fn connection_key_warning_kind(cfg: &Settings) -> Option<KeychainWarning> {
    match connection_key_warning(cfg)? {
        w if w == keychain::SESSION_ONLY => Some(KeychainWarning::SessionOnly),
        w if w == DEFERRED_KEY_WARNING => Some(KeychainWarning::DeferredMigration),
        "The API key could not be read from the OS keychain. Re-enter it in Translator." => {
            Some(KeychainWarning::ReadFailed)
        }
        _ => None,
    }
}

fn apply_connection(
    path: &Path,
    cfg: &mut Settings,
    get: impl Fn(&Path, &str) -> Result<Option<String>>,
    session_only: impl Fn(&Path, &str) -> bool,
) -> Result<()> {
    let Some(profile) = active_connection(cfg)? else {
        return Ok(());
    };
    cfg.connection.api_url = Some(profile.address);
    cfg.connection.model = Some(profile.model);
    if let Some(level) = profile.thinking.as_deref() {
        apply_thinking_level(cfg, level);
    }
    cfg.remove("api_key");
    cfg.remove(KEY_WARNING);
    if profile.has_key && translator(cfg)? == Translator::Endpoint {
        match get(path, &profile.id) {
            Ok(Some(key)) => {
                cfg.connection.api_key = Some(key);
                if session_only(path, &profile.id) {
                    cfg.connection.connection_key_warning = Some(keychain::SESSION_ONLY.into());
                }
            }
            Ok(None) | Err(_) => {
                let warning = "The API key could not be read from the OS keychain. Re-enter it in Translator.";
                eprintln!("{warning}");
                cfg.connection.connection_key_warning = Some(warning.into());
            }
        }
    }
    Ok(())
}

pub fn save_connection(profile: Connection, key: &str) -> Result<Map<String, Value>> {
    ensure_dirs()?;
    let path = config_path();
    update_connections_at(
        &path,
        keychain::set,
        keychain::get,
        keychain::session_only,
        |disk| save_connection_on_disk(disk, profile, key, |id, key| keychain::set(&path, id, key)),
    )
}

fn save_connection_on_disk(
    disk: &mut Map<String, Value>,
    profile: Connection,
    key: &str,
    store: impl FnOnce(&str, &str) -> bool,
) -> Result<()> {
    let mut profiles = connections(&Settings::from(disk.clone()))?;
    let id = profile.id.clone();
    if let Some(index) = profiles.iter().position(|saved| saved.id == id) {
        // An empty field keeps an existing key on a retest of this profile.
        let mut profile = profile;
        profile.has_key |= profiles[index].has_key;
        profile.thinking = profile
            .thinking
            .or_else(|| profiles[index].thinking.clone());
        profiles[index] = profile;
    } else {
        profiles.push(profile);
    }
    if !key.is_empty() && !store(&id, key) {
        eprintln!("{}", keychain::SESSION_ONLY);
    }
    disk.insert(CONNECTIONS.into(), serde_json::to_value(profiles)?);
    select_connection_on_disk(disk, &id)
}

pub fn select_connection(id: &str) -> Result<Map<String, Value>> {
    ensure_dirs()?;
    update_connections_at(
        &config_path(),
        keychain::set,
        keychain::get,
        keychain::session_only,
        |disk| select_connection_on_disk(disk, id),
    )
}

pub(crate) fn saved_connection_key(id: &str) -> Result<Option<String>> {
    keychain::get(&config_path(), id)
}

/// Use the effective config's credential for its endpoint, or recover the key for
/// a saved connection when the caller has only its settings.
pub fn endpoint_key(cfg: &Settings) -> Result<String> {
    let base = crate::provider::normalize_base(cfg.connection.api_url.as_deref().unwrap_or(""));
    if let Some(key) = cfg
        .connection
        .api_key
        .as_deref()
        .filter(|key| !key.trim().is_empty())
    {
        return Ok(key.to_owned());
    }
    if let Some(connection) = active_connection(cfg)?.filter(|connection| {
        connection.has_key && crate::provider::normalize_base(&connection.address) == base
    }) {
        return connection_key(&connection);
    }
    Ok(String::new())
}

pub fn save_connection_thinking(profile: Connection, choice: &str) -> Result<Map<String, Value>> {
    ensure_dirs()?;
    let path = config_path();
    update_connections_at(
        &path,
        keychain::set,
        keychain::get,
        keychain::session_only,
        |disk| save_connection_thinking_on_disk(disk, profile, choice),
    )
}

fn save_connection_thinking_on_disk(
    disk: &mut Map<String, Value>,
    mut profile: Connection,
    choice: &str,
) -> Result<()> {
    let mut profiles = connections(&Settings::from(disk.clone()))?;
    let id = profile.id.clone();
    if let Some(saved) = profiles.iter_mut().find(|saved| saved.id == id) {
        saved.thinking = Some(choice.to_owned());
    } else {
        profile.thinking = Some(choice.to_owned());
        profiles.push(profile);
    }
    disk.insert(CONNECTIONS.into(), serde_json::to_value(profiles)?);
    if disk.get(ACTIVE_CONNECTION).and_then(Value::as_str) == Some(id.as_str()) {
        write_thinking_to_disk(disk, choice);
    }
    Ok(())
}

pub fn connection_key(connection: &Connection) -> Result<String> {
    if !connection.has_key {
        return Ok(String::new());
    }
    let message = "The API key could not be read from the OS keychain. Re-enter it in Translator.";
    saved_connection_key(&connection.id)
        .map_err(|_| anyhow::anyhow!(message))?
        .context(message)
}

fn apply_thinking_level(cfg: &mut Settings, choice: &str) {
    match choice {
        "off" => cfg.translation.no_thinking = Some(true),
        "on" => {
            cfg.translation.no_thinking = Some(false);
            if thinking_level(cfg) == "off" {
                cfg.translation.thinking_effort = Some(DEFAULT_THINKING_EFFORT.into());
            }
        }
        level => {
            cfg.translation.no_thinking = Some(false);
            cfg.translation.thinking_effort = Some(level.into());
        }
    }
}

fn write_thinking_to_disk(disk: &mut Map<String, Value>, choice: &str) {
    disk.insert("no_thinking".into(), (choice == "off").into());
    match choice {
        "off" => (),
        "on" => {
            let current = thinking_level(&Settings::from(disk.clone()));
            if current == "off" {
                disk.insert("thinking_effort".into(), DEFAULT_THINKING_EFFORT.into());
            }
        }
        level => {
            disk.insert("thinking_effort".into(), level.into());
        }
    }
}

fn select_connection_on_disk(disk: &mut Map<String, Value>, id: &str) -> Result<()> {
    let current_settings = Settings::from(disk.clone());
    // Preserve an existing global thinking choice on the outgoing connection
    // if it did not yet have a per-connection thinking field.
    if let Some(prev_id) = current_settings
        .connection
        .active_connection
        .as_deref()
        .filter(|prev| *prev != id)
    {
        if current_settings.translation.no_thinking == Some(false) {
            let mut profiles = connections(&current_settings)?;
            if let Some(prev) = profiles
                .iter_mut()
                .find(|p| p.id == prev_id && p.thinking.is_none())
            {
                prev.thinking = Some(thinking_level(&current_settings).to_owned());
                disk.insert(CONNECTIONS.into(), serde_json::to_value(profiles)?);
            }
        }
    }
    disk.insert(ACTIVE_CONNECTION.into(), id.into());
    let selected = active_connection(&Settings::from(disk.clone()))?;
    disk.insert(TRANSLATOR_KEY.into(), Translator::Endpoint.setting());
    if let Some(profile) = selected {
        let level = profile.thinking.as_deref().unwrap_or("off");
        write_thinking_to_disk(disk, level);
    }
    Ok(())
}

fn update_connections_at(
    path: &Path,
    store: impl Fn(&Path, &str, &str) -> bool,
    get: impl Fn(&Path, &str) -> Result<Option<String>>,
    session_only: impl Fn(&Path, &str) -> bool,
    update: impl FnOnce(&mut Map<String, Value>) -> Result<()>,
) -> Result<Map<String, Value>> {
    let disk = {
        let _lock = lock_file(&path.with_extension("json.lock"))?;
        let mut disk = read_config(path)?;
        migrate_connection(path, &mut disk, store)?;
        update(&mut disk)?;
        write_config(path, &disk)?;
        disk
    };
    let mut cfg = Map::from(effective_config(path, disk, get, session_only)?);
    cfg.retain(|key, _| {
        [
            CONNECTIONS,
            ACTIVE_CONNECTION,
            TRANSLATOR_KEY,
            KEY_WARNING,
            "api_url",
            "model",
            "api_key",
            "no_thinking",
            "thinking_effort",
        ]
        .contains(&key.as_str())
    });
    Ok(cfg)
}

/// The settings key that lists accepted model licences.
pub const ACCEPTED_LICENCES_KEY: &str = "accepted_licences";

/// Whether the user accepted `licence` (with its current terms and link),
/// or it needs no acceptance.
pub fn licence_accepted(cfg: &Settings, licence: &crate::runtime::Licence) -> bool {
    licence.accepted_in(
        cfg.connection
            .accepted_licences
            .as_deref()
            .unwrap_or_default(),
    )
}

/// The accepted-licence list with `licence` accepted today, ready to save
/// under [`ACCEPTED_LICENCES_KEY`].
pub fn with_accepted_licence(cfg: &Settings, licence: &crate::runtime::Licence) -> Value {
    let mut accepted = cfg.connection.accepted_licences.clone().unwrap_or_default();
    accepted.retain(|record| record.licence != licence.id);
    accepted.push(licence.acceptance(&chrono::Local::now().format("%Y-%m-%d").to_string()));
    serde_json::to_value(accepted).expect("licence records serialize")
}

/// Save the caller's explicit settings, preserving every other key on disk.
pub fn save_config(changes: &Map<String, Value>) -> Result<()> {
    ensure_dirs()?;
    save_config_at(&config_path(), changes)
}

pub fn remove_config_key(key: &str) -> Result<()> {
    ensure_dirs()?;
    remove_config_key_at(&config_path(), key)
}

fn remove_config_key_at(path: &Path, key: &str) -> Result<()> {
    let _lock = lock_file(&path.with_extension("json.lock"))?;
    let mut disk = read_config(path)?;
    if disk.remove(key).is_none() {
        return Ok(());
    }
    migrate_connection(path, &mut disk, keychain::set)?;
    write_config(path, &disk)
}

fn save_config_at(path: &Path, changes: &Map<String, Value>) -> Result<()> {
    if changes.is_empty() {
        return Ok(());
    }
    anyhow::ensure!(
        !has_legacy_connection(changes),
        "save endpoint settings as a connection"
    );
    let _lock = lock_file(&path.with_extension("json.lock"))?;
    let mut disk = read_config(path)?;
    migrate_connection(path, &mut disk, keychain::set)?;
    if changes.contains_key("library_paths") {
        disk.remove("library_path");
    }
    disk.extend(changes.clone());
    write_config(path, &disk)
}

pub fn update_game(key: &str, edit: impl FnOnce(&mut GameSettings)) -> Result<GameSettings> {
    ensure_dirs()?;
    update_game_at(&config_path(), key, edit)
}

fn update_game_at(
    path: &Path,
    key: &str,
    edit: impl FnOnce(&mut GameSettings),
) -> Result<GameSettings> {
    let _lock = lock_file(&path.with_extension("json.lock"))?;
    let mut disk = read_config(path)?;
    migrate_connection(path, &mut disk, keychain::set)?;
    let games = disk
        .entry("games")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .context("invalid saved games")?;
    let mut game = games
        .get(key)
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()
        .context("invalid saved game settings")?
        .unwrap_or_default();
    edit(&mut game);
    games.insert(key.into(), serde_json::to_value(&game)?);
    write_config(path, &disk)?;
    Ok(game)
}

pub(crate) fn lock_file(path: &Path) -> Result<fs::File> {
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .with_context(|| format!("could not open {}", path.display()))?;
    lock.lock()
        .with_context(|| format!("could not lock {}", path.display()))?;
    Ok(lock)
}

/// Read a regular file, or `None` when it is absent. Links and other
/// non-regular files are refused.
pub(crate) fn read_regular(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => anyhow::ensure!(
            meta.is_file() && !crate::platform::is_link(&meta),
            "expected a regular file at {}",
            path.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("checking {}", path.display())),
    }
    fs::read(path)
        .map(Some)
        .with_context(|| format!("reading {}", path.display()))
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let (tmp, mut file) = loop {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("json.tmp-{}-{id}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("could not create {}", tmp.display())),
        }
    };
    let staged = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = staged
        .with_context(|| format!("could not stage {}", tmp.display()))
        .and_then(|()| {
            let mut attempt = fs::rename(&tmp, path);
            for millis in [10, 20] {
                if !attempt
                    .as_ref()
                    .is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
                {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(millis));
                attempt = fs::rename(&tmp, path);
            }
            attempt.with_context(|| {
                format!(
                    "could not replace {} with {}",
                    path.display(),
                    tmp.display()
                )
            })
        });
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_game_maps_migrate_every_combination_and_round_trip() {
        let dir = crate::platform::tests::TestDir::new();
        let path = dir.0.join("config.json");
        let mut old = serde_json::json!({
            "config_version": 4,
            "copy_mode_games": {},
            "draw_time_games": {},
            "auto_fix_games": {},
            "translation_mode": "draw_time",
            "working_copy": "full",
            "copy_mode_default": true,
            "target_language": "English",
            "future": {"nested": ["preserve", 123456789012345678901234567890u128]}
        });
        let mut expected = std::collections::BTreeMap::new();
        for copy in [None, Some(false), Some(true)] {
            for draw in [None, Some(false), Some(true)] {
                for auto_fix in [None, Some(false), Some(true)] {
                    let key = format!("{:064x}", expected.len());
                    for (field, value) in OLD_GAME_KEYS.into_iter().zip([copy, draw, auto_fix]) {
                        if let Some(value) = value {
                            old[field][&key] = Value::Bool(value);
                        }
                    }
                    let mode = match (copy, draw) {
                        (Some(true), _) => Some(GameMode::GameCopy),
                        (_, Some(true)) => Some(GameMode::ScreenOnly),
                        (Some(false), _) => Some(GameMode::LoadTime),
                        _ => None,
                    };
                    expected.insert(key, (mode, auto_fix));
                }
            }
        }
        fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let cfg = load_config_at(&path).unwrap();
        for (key, &(mode, auto_fix)) in &expected {
            assert_eq!(
                cfg.game(key).map(|g| (g.mode, g.auto_fix)),
                (mode.is_some() || auto_fix.is_some()).then_some((mode, auto_fix)),
                "{key}",
            );
        }
        assert_eq!(
            GameMode::explicit(&cfg).unwrap(),
            Some(GameMode::ScreenOnly)
        );
        assert_eq!(cfg.playing.working_copy.as_deref(), Some("full"));
        assert_eq!(cfg.extra("future"), Some(&old["future"]));
        assert_eq!(read_object(&path).unwrap().as_ref(), old.as_object());

        let changes = Map::from_iter([("gamescope".into(), false.into())]);
        save_config_at(&path, &changes).unwrap();
        let saved = read_object(&path).unwrap().unwrap();
        assert!(OLD_GAME_KEYS.iter().all(|key| !saved.contains_key(*key)));
        assert_eq!(saved["config_version"], 4);
        assert_eq!(saved["translation_mode"], old["translation_mode"]);
        assert_eq!(saved["working_copy"], old["working_copy"]);
        assert_eq!(saved["future"], old["future"]);
        assert!(!saved.contains_key("launch_width"));
        assert_eq!(
            read_object(&path.with_extension("json.v4.bak"))
                .unwrap()
                .as_ref(),
            old.as_object(),
        );
        let round_trip: Settings =
            serde_json::from_slice(&serde_json::to_vec(&cfg).unwrap()).unwrap();
        assert_eq!(round_trip, cfg);
        let mut cfg = cfg;
        cfg.playing.gamescope = Some(false);
        assert_eq!(load_config_at(&path).unwrap(), cfg);
    }

    #[test]
    fn a_game_edit_merges_with_the_latest_disk_record() {
        let dir = crate::platform::tests::TestDir::new();
        let path = dir.0.join("config.json");
        let old = serde_json::json!({
            "config_version": 4,
            "games": {"a": {"future_game_key": []}},
            "auto_fix_games": {"a": true},
            "copy_mode_games": {"b": true},
            "future": {"intact": true}
        });
        fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        update_game_at(&path, "a", |game| game.mode = Some(GameMode::ScreenOnly)).unwrap();
        update_game_at(&path, "b", |game| game.auto_fix = Some(false)).unwrap();
        let cfg = load_config_at(&path).unwrap();
        let a = cfg.game("a").unwrap();
        let b = cfg.game("b").unwrap();
        assert_eq!(
            (a.mode, a.auto_fix),
            (Some(GameMode::ScreenOnly), Some(true))
        );
        assert_eq!(
            (b.mode, b.auto_fix),
            (Some(GameMode::GameCopy), Some(false))
        );
        assert_eq!(
            cfg.extra("future"),
            Some(&serde_json::json!({"intact":true}))
        );
        let disk = read_object(&path).unwrap().unwrap();
        assert_eq!(disk["games"]["a"]["future_game_key"], serde_json::json!([]));
    }

    #[test]
    fn an_older_game_map_keeps_a_backup_with_its_source_version() {
        for version in 1..CONFIG_VERSION {
            let dir = crate::platform::tests::TestDir::new();
            let path = dir.0.join("config.json");
            let old = serde_json::json!({
                "config_version": version,
                "auto_fix_games": {"fixture": false},
            });
            fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
            let cfg = load_config_at(&path).unwrap();
            assert_eq!(cfg.game("fixture").unwrap().mode, None);
            assert_eq!(cfg.game("fixture").unwrap().auto_fix, Some(false));
            save_config_at(&path, &Map::from_iter([("gamescope".into(), true.into())])).unwrap();
            let backup = path.with_extension(format!("json.v{version}.bak"));
            assert_eq!(read_object(&backup).unwrap().as_ref(), old.as_object());
        }
    }

    #[test]
    fn a_settings_file_with_a_byte_order_mark_is_read() {
        let dir = std::env::temp_dir().join(format!("rpgt-config-bom-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(&path, "\u{FEFF}{\"target_language\": \"English\"}").unwrap();
        let read = read_object(&path).unwrap().unwrap();
        assert_eq!(read["target_language"], "English");
        // A mark inside the text is still an error, not silently dropped.
        fs::write(&path, "{\"a\": 1}\u{FEFF}").unwrap();
        assert!(read_object(&path).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn migration_backs_up_settings_and_moves_the_key_to_the_mock_keychain() {
        let dir =
            std::env::temp_dir().join(format!("rpgt-config-translator-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("config.json");
        let legacy = serde_json::json!({
            "api_url": "http://127.0.0.1:11434/v1",
            "api_key": "synthetic-key",
            "model": "synthetic-model",
            "future_key": true,
        });
        fs::write(&path, legacy.to_string()).unwrap();
        let mock = std::cell::RefCell::new(std::collections::HashMap::new());
        let load = || {
            load_config_with(
                &path,
                |path, id, key| {
                    assert!(!path.with_extension("json.v1.bak").exists());
                    assert_eq!(
                        read_object(path).unwrap().unwrap()["api_key"],
                        "synthetic-key"
                    );
                    mock.borrow_mut().insert(id.to_owned(), key.to_owned());
                    true
                },
                |_, id| Ok(mock.borrow().get(id).cloned()),
                |_, _| false,
            )
            .unwrap()
        };
        let effective = load();
        assert_eq!(translator(&effective).unwrap(), Translator::Endpoint);
        assert_eq!(
            effective.value("api_url").unwrap(),
            "http://127.0.0.1:11434"
        );
        assert_eq!(effective.value("api_key").unwrap(), "synthetic-key");
        assert_eq!(effective.value("model").unwrap(), "synthetic-model");
        assert_eq!(effective.value("future_key").unwrap(), true);
        let disk = read_object(&path).unwrap().unwrap();
        assert_eq!(disk["config_version"], CONFIG_VERSION);
        for key in LEGACY_CONNECTION {
            assert!(!disk.contains_key(key));
        }
        let mut expected_backup = legacy.as_object().unwrap().clone();
        expected_backup.remove("api_key");
        assert_eq!(
            read_object(&path.with_extension("json.v1.bak"))
                .unwrap()
                .unwrap(),
            expected_backup
        );

        let patch = |selection: Translator<'_>| {
            Map::from_iter([(TRANSLATOR_KEY.into(), selection.setting())])
        };
        let managed = Translator::Managed("catalogue-model");
        save_config_at(&path, &patch(managed)).unwrap();
        let effective = load();
        assert_eq!(translator(&effective).unwrap(), managed);
        assert!(!effective.contains_key("api_key"));
        save_config_at(&path, &patch(Translator::Endpoint)).unwrap();
        assert_eq!(load().value("api_key").unwrap(), "synthetic-key");

        fs::write(&path, r#"{"managed_model":"old-model"}"#).unwrap();
        assert_eq!(
            translator(&load()).unwrap(),
            Translator::Managed("old-model")
        );
        save_config_at(&path, &patch(Translator::Endpoint)).unwrap();
        assert_eq!(translator(&load()).unwrap(), Translator::Endpoint);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unavailable_keychain_defers_legacy_migration_until_a_later_load() {
        let dir = std::env::temp_dir().join(format!("rpgt-config-deferred-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let legacy = br#"{
  "api_url": "http://127.0.0.1:1234/v1",
  "api_key": "legacy-fixture-key",
  "model": "fixture-model"
}
"#;
        fs::write(&path, legacy).unwrap();
        let backup = path.with_extension("json.v1.bak");
        let cfg = load_config_with(
            &path,
            |_, _, key| {
                assert_eq!(key, "legacy-fixture-key");
                false
            },
            |_, _| Ok(Some("legacy-fixture-key".into())),
            |_, _| true,
        )
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), legacy);
        assert!(!backup.exists());
        assert_eq!(cfg.value("api_key").unwrap(), "legacy-fixture-key");
        assert_eq!(cfg.value("model").unwrap(), "fixture-model");
        assert_eq!(connection_key_warning(&cfg), Some("No system keychain is available, so the API key stays in config.json as before. It moves to the keychain once one is available"));

        let stored = std::cell::RefCell::new(None);
        let cfg = load_config_with(
            &path,
            |_, id, key| {
                *stored.borrow_mut() = Some((id.to_owned(), key.to_owned()));
                true
            },
            |_, id| {
                Ok(stored
                    .borrow()
                    .as_ref()
                    .filter(|(account, _)| account == id)
                    .map(|(_, key)| key.clone()))
            },
            |_, _| false,
        )
        .unwrap();
        assert_eq!(cfg.value("api_key").unwrap(), "legacy-fixture-key");
        assert!(connection_key_warning(&cfg).is_none());
        assert_eq!(
            read_object(&path).unwrap().unwrap()["config_version"],
            CONFIG_VERSION
        );
        for file in [&path, &backup] {
            assert!(!fs::read_to_string(file)
                .unwrap()
                .contains("legacy-fixture-key"));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn new_connection_without_a_keychain_warns_that_its_key_is_session_only() {
        let dir = std::env::temp_dir().join(format!("rpgt-config-new-key-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let profile = Connection {
            id: "fixture-profile".into(),
            name: "Fixture connection".into(),
            address: "https://fixture.example".into(),
            model: "fixture-model".into(),
            price_per_million: None,
            has_key: true,
            thinking: None,
        };
        let session = std::cell::RefCell::new(None);
        let cfg = update_connections_at(
            &path,
            |_, _, _| panic!("no legacy key to migrate"),
            |_, id| {
                assert_eq!(id, "fixture-profile");
                Ok(session.borrow().clone())
            },
            |_, id| id == "fixture-profile",
            |disk| {
                save_connection_on_disk(disk, profile, "new-fixture-key", |id, key| {
                    assert_eq!(id, "fixture-profile");
                    *session.borrow_mut() = Some(key.to_owned());
                    false
                })
            },
        )
        .unwrap();
        assert_eq!(cfg["api_key"], "new-fixture-key");
        assert_eq!(
            connection_key_warning(&cfg.clone().into()),
            Some(keychain::SESSION_ONLY)
        );
        assert!(!fs::read_to_string(&path)
            .unwrap()
            .contains("new-fixture-key"));
        assert!(!path.with_extension("json.v1.bak").exists());

        let restarted =
            load_config_with(&path, |_, _, _| false, |_, _| Ok(None), |_, _| false).unwrap();
        assert!(!restarted.contains_key("api_key"));
        assert!(active_connection(&restarted).unwrap().unwrap().has_key);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn defaults_have_the_shared_keys() {
        let d = default_values();
        assert_eq!(d["batch_strings"], 40);
        assert_eq!(d["source_language"], "auto");
        assert!(d["max_tokens"].is_null());
        // The shipped model default is the measured fast alias, and it is only a
        // preference: an endpoint that does not serve it is fallen back from.
        assert_eq!(d["model"], Value::String(DEFAULT_MODEL.into()));
        // The GUI exposes no thinking control, so the default *is* the setting.
        assert_eq!(d["thinking_effort"], "xhigh");
        assert!(d.contains_key("text_fit_excluded_windows"));
        assert_eq!(d["api_url"], "");
    }

    #[test]
    fn load_returns_all_default_keys() {
        let path = std::env::temp_dir().join(format!("rpgt-no-config-{}.json", std::process::id()));
        let cfg = load_config_at(&path).unwrap();
        for k in default_values().keys() {
            assert!(cfg.contains_key(k), "missing key after load: {k}");
        }
    }
    #[test]
    fn saving_a_patch_keeps_unknown_and_explicit_keys_without_freezing_defaults() {
        let dir = std::env::temp_dir().join(format!("rpgt-config-patch-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(&path, r#"{"future_key":{"keep":true},"launch_width":1280}"#).unwrap();
        let changes = serde_json::json!({"proton": "Test build", "gamescope": false});
        save_config_at(&path, changes.as_object().unwrap()).unwrap();
        let disk = read_object(&path).unwrap().unwrap();
        assert_eq!(
            Value::Object(disk),
            serde_json::json!({"future_key":{"keep":true},"launch_width":1280,
                               "proton":"Test build","gamescope":false,"config_version":CONFIG_VERSION}),
        );
        let current = load_config_at(&path).unwrap();
        assert_eq!(current.value("source_language").unwrap(), "auto");
        assert_eq!(current.value("launch_width").unwrap(), 1280);
        assert_eq!(current.value("proton").unwrap(), "Test build");
        assert!(!current.contains_key("config_version"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_leftover_improve_model_is_ignored_and_never_becomes_the_translator() {
        let dir = std::env::temp_dir().join(format!("rpgt-config-improve-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        // A version 4 file from 1.0.0 with both models set.
        let old = serde_json::json!({"config_version": 4,
            "translator": {"managed": "index-translate-2b"},
            "improve_model": {"managed": "index-translate-9b"}, "launch_width": 1280});
        fs::write(&path, old.to_string()).unwrap();
        let loaded = load_config_at(&path).unwrap();
        assert_eq!(
            translator(&loaded).unwrap(),
            Translator::Managed("index-translate-2b")
        );
        assert_eq!(loaded.value("launch_width").unwrap(), 1280);
        // Saving other settings neither migrates the key nor fails on it.
        let changes = serde_json::json!({"gamescope": false});
        save_config_at(&path, changes.as_object().unwrap()).unwrap();
        let loaded = load_config_at(&path).unwrap();
        assert_eq!(
            translator(&loaded).unwrap(),
            Translator::Managed("index-translate-2b")
        );
        // A malformed leftover is ignored too.
        let odd = serde_json::json!({"config_version": 4, "improve_model": {"managed": ""}});
        fs::write(&path, odd.to_string()).unwrap();
        assert_eq!(
            translator(&load_config_at(&path).unwrap()).unwrap(),
            Translator::Endpoint
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_switch_copies_only_the_translator_selection() {
        let mut running = Settings::from_iter([
            (TRANSLATOR_KEY.into(), Translator::Managed("a").setting()),
            ("source_language".into(), "Japanese".into()),
            ("api_url".into(), "http://old/v1".into()),
        ]);
        let chosen = Settings::from_iter([
            (TRANSLATOR_KEY.into(), Translator::Endpoint.setting()),
            (ACTIVE_CONNECTION.into(), "b".into()),
            ("model".into(), "large".into()),
            ("source_language".into(), "auto".into()),
        ]);
        assert_ne!(translator_identity(&running), translator_identity(&chosen));
        apply_translator_selection(&mut running, &chosen);
        assert_eq!(translator(&running).unwrap(), Translator::Endpoint);
        assert_eq!(running.value("model").unwrap(), "large");
        assert!(!running.contains_key("api_url"));
        assert_eq!(running.value("source_language").unwrap(), "Japanese");
        assert_eq!(translator_identity(&running), translator_identity(&chosen));
    }

    #[test]
    fn previous_config_uses_the_new_font_default_and_keeps_explicit_sizes() {
        let dir = std::env::temp_dir().join(format!("rpgt-config-fit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        for version in [1, 2] {
            fs::write(&path, format!(r#"{{"config_version":{version}}}"#)).unwrap();
            assert_eq!(
                load_config_at(&path)
                    .unwrap()
                    .value("text_fit_min_font_size")
                    .unwrap(),
                8
            );
            let selected =
                serde_json::json!({"text_fit_min_font_size": 12, "config_version": version});
            fs::write(&path, selected.to_string()).unwrap();
            assert_eq!(
                load_config_at(&path)
                    .unwrap()
                    .value("text_fit_min_font_size")
                    .unwrap(),
                12
            );
            let changes = serde_json::json!({"gamescope": false});
            save_config_at(&path, changes.as_object().unwrap()).unwrap();
            let saved = read_object(&path).unwrap().unwrap();
            assert_eq!(saved["text_fit_min_font_size"], 12);
            assert_eq!(saved["config_version"], CONFIG_VERSION);
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn saving_cannot_overwrite_a_broken_config() {
        let dir = std::env::temp_dir().join(format!("rpgt-config-broken-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        fs::write(&path, "{invalid").unwrap();
        let changes = serde_json::json!({"proton": "Test build"});
        assert!(save_config_at(&path, changes.as_object().unwrap()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{invalid");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_future_config_is_refused_and_preserved() {
        let dir = std::env::temp_dir().join(format!("rpgt-config-future-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        let body = r#"{"config_version":25,"launch_width":1280}"#;
        fs::write(&path, body).unwrap();
        let expected = "version 25 (supports 1 through 4)";
        assert!(load_config_at(&path)
            .unwrap_err()
            .to_string()
            .contains(expected));
        let changes = serde_json::json!({"launch_width": 1920});
        assert!(save_config_at(&path, changes.as_object().unwrap())
            .unwrap_err()
            .to_string()
            .contains(expected));
        assert_eq!(fs::read_to_string(&path).unwrap(), body);
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn migration_never_sends_a_detached_legacy_key_to_the_new_service() {
        let dir =
            std::env::temp_dir().join(format!("rpgt-config-credential-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("config.json");
        let old = "http://127.0.0.1:8001";
        let new = "http://127.0.0.1:8002";
        fs::write(
            &path,
            serde_json::json!({
                "api_url": new, "api_key_endpoint": old, "api_key": "fixture-key"
            })
            .to_string(),
        )
        .unwrap();
        let deferred = load_config_with(
            &path,
            |_, _, _| false,
            |_, _| panic!("the active, different address must never read the old key"),
            |_, _| true,
        )
        .unwrap();
        assert_eq!(deferred.value("api_url").unwrap(), new);
        assert_ne!(
            deferred.connection.api_key.as_deref().unwrap_or(""),
            "fixture-key"
        );
        assert_eq!(
            read_object(&path).unwrap().unwrap()["api_key"],
            "fixture-key"
        );
        assert!(!path.with_extension("json.v1.bak").exists());

        let account = std::cell::RefCell::new(String::new());
        let effective = load_config_with(
            &path,
            |_, id, key| {
                assert_eq!(key, "fixture-key");
                *account.borrow_mut() = id.to_owned();
                true
            },
            |_, _| panic!("the active, different address must never read the old key"),
            |_, _| true,
        )
        .unwrap();
        assert_eq!(effective.value("api_url").unwrap(), new);
        assert!(!effective.contains_key("api_key"));
        let profiles = connections(&effective).unwrap();
        assert_eq!(profiles.len(), 2);
        assert!(profiles
            .iter()
            .any(|p| p.id == *account.borrow() && p.address == old && p.has_key));
        for data in [path.clone(), path.with_extension("json.v1.bak")] {
            assert!(!fs::read_to_string(data).unwrap().contains("fixture-key"));
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
