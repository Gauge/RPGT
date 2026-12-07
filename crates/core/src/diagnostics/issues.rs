//! The local issue log: every problem a run saw, with where it was seen,
//! where its text comes from, a text-free mechanism fingerprint, the part of
//! RPGT that would fix it and a repro handle.
//!
//! `issues.jsonl` and `issues.md` contain game text and stay in the local app
//! home. The mechanism (and its fingerprint) never contains game text or a
//! game-specific name, so the same mechanism matches across games and can be
//! counted in the batch table.

use super::report::{self, Collected};
#[cfg(test)]
use crate::config::Settings;
use crate::observe;
use crate::runner::explore::Sighting;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

pub(crate) const VERSION: u64 = 1;

/// Where a drawn line was seen, accumulated over the monitor feed.
#[derive(Default, Clone, Debug)]
pub(crate) struct Seen {
    pub count: u64,
    pub first_ts: Option<i64>,
    pub first_scene: Option<String>,
    pub first_map: Option<u64>,
    pub first_position: Option<(i64, i64)>,
    pub origins: Vec<Value>,
    pub literal_code: Option<String>,
    pub raw: Option<String>,
    /// The explorer contexts it was drawn in: play, jump or sweep.
    pub contexts: BTreeSet<String>,
}

static LITERAL_CODE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?:[\\＼¥￥]\s?(?:[A-Za-z]{1,3}\[\d*\]|[{}])|(?:^|[^\\\x1b＼¥￥A-Za-z])[CNVIP]\[\d+\])",
    )
    .expect("fixed literal code pattern")
});
static CODE_NAME: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"([A-Za-z]{1,3})\[\d*\]|([{}])").expect("fixed code name pattern")
});

/// A control code drawn as characters (`\C[2]` on screen) instead of applied.
pub(crate) fn literal_code(line: &str) -> bool {
    LITERAL_CODE.is_match(line)
}

impl Seen {
    pub(crate) fn record(&mut self, snapshot: &Value, origin: &Value, line: &str, _window: bool) {
        self.count = self.count.saturating_add(1);
        if let Some(context) = snapshot["ctx"].as_str() {
            if !self.contexts.contains(context) && self.contexts.len() < 4 {
                self.contexts.insert(context.to_owned());
            }
        }
        if let Some(ts) = snapshot["ts"].as_i64() {
            self.first_ts = Some(self.first_ts.map_or(ts, |first| first.min(ts)));
        }
        if self.first_scene.is_none() {
            self.first_scene = snapshot["scene"].as_str().map(str::to_owned);
        }
        if self.first_map.is_none() {
            self.first_map = snapshot["mapId"].as_u64().filter(|map| *map > 0);
            self.first_position = snapshot["player"]
                .as_array()
                .and_then(|xy| Some((xy.first()?.as_i64()?, xy.get(1)?.as_i64()?)));
        }
        if origin.is_object() && self.origins.len() < 4 && !self.origins.contains(origin) {
            self.origins.push(origin.clone());
        }
        if self.literal_code.is_none() && literal_code(line) {
            self.literal_code = Some(line.chars().take(300).collect());
        }
        if self.raw.is_none() {
            self.raw = Some(line.chars().take(300).collect());
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub(crate) struct SeenAt {
    pub map: Option<u64>,
    pub x: Option<i64>,
    pub y: Option<i64>,
    pub event: Option<u64>,
    pub page: Option<u64>,
    pub command: Option<u64>,
    pub common: Option<u64>,
    pub troop: Option<u64>,
    pub scene: Option<String>,
    pub window: Option<String>,
    pub draw: Option<String>,
    /// `in-context` (seen in play) or `out-of-context` (after a jump, or in
    /// the sweep); unknown for runs recorded before play mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
}

/// The issue-log label for the explorer contexts something was seen in.
pub(crate) fn context_label<'a>(mut contexts: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut any = false;
    let in_play = contexts.any(|context| {
        any = true;
        context == "play"
    });
    if in_play {
        Some("in-context".into())
    } else {
        any.then(|| "out-of-context".into())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub(crate) struct Source {
    /// data, plugin-parameter, plugin-file, script-built, csv, comment-tag,
    /// variable, runtime-only or window-title.
    pub route: String,
    pub extracted: bool,
    pub data_file: Option<String>,
    pub json_path: Option<String>,
    pub plugin_parameter: Option<String>,
    pub plugin_file: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub(crate) struct Text {
    pub source: Option<String>,
    pub shown: Option<String>,
    pub cache: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct FixRoute {
    pub component: String,
    pub test: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub(crate) struct Repro {
    pub run: String,
    pub map: Option<u64>,
    pub event: Option<u64>,
    pub page: Option<u64>,
    pub seed: u32,
    pub command: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct Issue {
    pub id: String,
    pub kind: String,
    pub severity: String,
    pub seen: SeenAt,
    pub source: Source,
    pub text: Text,
    pub fingerprint: String,
    /// The text-free fields the fingerprint hashes.
    pub mechanism: Value,
    /// A stable place in this game, for matching across runs.
    pub location: String,
    pub fix_route: FixRoute,
    pub repro: Repro,
    pub count: u64,
    pub first_seen: Option<String>,
}

pub(crate) const KINDS: &[&str] = &[
    "crash",
    "freeze",
    "engine-error",
    "broken-code",
    "translated-not-used",
    "untranslated",
    "partly-translated",
    "runtime-only",
    "not-redrawn",
    "load-time-mismatch",
    "draw-time-ambiguous",
    "written-through-link",
    "wrong-language",
    "overflow",
    "asset-failed",
    "stuck",
    "untranslated-title",
    "explorer-error",
];

pub(crate) fn severity(kind: &str, mechanism: &Value) -> &'static str {
    match kind {
        "crash" | "freeze" | "broken-code" | "translated-not-used" | "written-through-link" => {
            "high"
        }
        "engine-error" if mechanism["event"] == "console_error" => "low",
        "engine-error" => "high",
        "overflow"
            if matches!(
                mechanism["category"].as_str(),
                Some("width_at_floor" | "overflow_at_limits")
            ) =>
        {
            "high"
        }
        "untranslated-title" | "explorer-error" | "draw-time-ambiguous" => "low",
        _ => "medium",
    }
}

/// Which part of RPGT fixes a mechanism, and the regression test to add.
pub(crate) fn fix_route(kind: &str, route: &str, stage: &str, window: &str) -> FixRoute {
    let (component, test) = match (kind, route, stage) {
        ("untranslated", _, "not-extracted") => (
            "extractor rule",
            "extract: a synthetic fixture with this data location yields the line",
        ),
        ("untranslated" | "partly-translated", _, "no-translation") => (
            "validator or pipeline",
            "pipeline (fake server): the extracted line gets a validated cached answer",
        ),
        ("translated-not-used", "runtime-draw-only", _) => (
            "draw hook",
            "observe_routes.js: the runtime substitution swaps this draw",
        ),
        ("translated-not-used", _, _) => (
            "injector",
            "inject_e2e: the copy holds the cached answer at this location",
        ),
        // A word the core itself draws is in no file the extractor reads, so
        // sending it there sends the reader to the wrong part of the code.
        ("runtime-only", _, _) if report::engine_term_window(window) => (
            "draw hook or engine term",
            "observe_routes.js: the word the core draws here is replaced for the target",
        ),
        ("runtime-only", "plugin-file" | "script-built", _) => (
            "extractor rule",
            "script_literals: the literal reaching this display sink is extracted",
        ),
        ("runtime-only" | "partly-translated", _, _) => (
            "draw hook",
            "observe_routes.js: the runtime backstop translates this draw",
        ),
        ("load-time-mismatch", _, _) => (
            "Translate",
            "loadtime: the next Translate regenerates the operation for the changed original",
        ),
        ("draw-time-ambiguous", _, _) => (
            "Translate",
            "loadtime: one original with different answers by location is drawn by location, \
             or with its most common answer where the engine gives no location",
        ),
        ("written-through-link", _, _) => (
            "workdir thin copy",
            "workdir::thin: the file the game writes is a real file in the next build",
        ),
        ("not-redrawn", _, _) => (
            "draw hook",
            "text_fit_runtime.js: the live redraw repaints this draw when its answer arrives",
        ),
        ("wrong-language", _, _) => (
            "validator or pipeline",
            "scriptcheck: leftover source script beyond names fails validation",
        ),
        ("broken-code", _, "drawn-raw") => (
            "draw hook",
            "text_fit_runtime.js: a plain drawText of coded text shows no literal code",
        ),
        ("broken-code", _, _) => (
            "validator or pipeline",
            "codes: the translation keeps every control code intact (B3)",
        ),
        ("overflow", _, _) => (
            "TextFit",
            "text_fit_runtime.js: this window class and category fit at the measured limits",
        ),
        ("untranslated-title", _, _) => (
            "injector",
            "inject_e2e: the copy's window title is translated",
        ),
        ("crash" | "engine-error", _, _) => (
            "injector",
            "boot check: the untreated and the translated copy both run this scene",
        ),
        ("asset-failed", _, _) => (
            "launcher or workdir",
            "workdir: the copy serves the asset under the name the game requests",
        ),
        ("stuck" | "freeze" | "explorer-error", _, _) => (
            "diagnostics explorer",
            "explorer.js: the driver gets past this state without forcing it",
        ),
        _ => (
            "validator or pipeline",
            "add a synthetic fixture that reproduces this issue",
        ),
    };
    FixRoute {
        component: component.into(),
        test: test.into(),
    }
}

/// A stable hash of the mechanism only.
pub(crate) fn fingerprint(mechanism: &Value) -> String {
    let digest = Sha256::digest(mechanism.to_string().as_bytes());
    digest
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Public plugin families, named in the mechanism by their own plugin name.
const PLUGIN_FAMILIES: &[&str] = &[
    "YEP_",
    "VisuMZ_",
    "MOG_",
    "SRD_",
    "GALV_",
    "Galv_",
    "HIME_",
    "TDDP_",
    "Olivia_",
    "OcRam_",
    "CGMV_",
    "CGMZ_",
    "NUUN_",
    "TorigoyaMZ_",
    "Torigoya_",
    "MPP_",
    "DarkPlasma_",
    "TMPlugin_",
    "Irina_",
    "ARP_",
    "MBS_",
    "KMS_",
    "NRP_",
    "PKD_",
    "SumRndmDde_",
    "Yanfly",
    "FOSSIL",
];
const PLUGINS: &[&str] = &[
    "PluginCommonBase",
    "TextScriptBase",
    "DTextPicture",
    "ButtonPicture",
    "AltMenuScreen",
    "AltSaveScreen",
    "AltMenuScreen2MZ",
    "TextDecoration",
    "Community_Basic",
    "MadeWithMv",
    "TitleCommandPosition",
    "EnemyBook",
    "ItemBook",
    "SimpleMsgSideView",
    "BattlebackScroll",
    "UniqueDataLoader",
    "NobleFont",
    "PictureCallCommon",
    "TemplateEvent",
    "TitleImageChange",
];

/// A registry name for a known public plugin, else `None`.
pub(crate) fn registry_name(file: &str) -> Option<String> {
    let stem = file.rsplit(['/', '\\']).next()?.trim_end_matches(".js");
    let plain = !stem.is_empty()
        && stem.len() <= 48
        && stem.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    (plain
        && (PLUGINS.contains(&stem)
            || PLUGIN_FAMILIES
                .iter()
                .any(|family| stem.starts_with(family))))
    .then(|| stem.to_owned())
}

/// Plugin identity: a registry name, or "custom plugin" and the engine
/// methods it overrides.
pub(crate) struct PluginIds {
    root: std::path::PathBuf,
    known: BTreeMap<String, Value>,
}

impl PluginIds {
    pub(crate) fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            known: BTreeMap::new(),
        }
    }

    pub(crate) fn identity(&mut self, file: &str) -> Value {
        let name = file.rsplit(['/', '\\']).next().unwrap_or(file).to_owned();
        if let Some(found) = self.known.get(&name) {
            return found.clone();
        }
        let identity = match registry_name(&name) {
            Some(registry) => json!({"plugin": registry}),
            None => {
                let name = if name.ends_with(".js") {
                    name.clone()
                } else {
                    format!("{name}.js")
                };
                let path = self.root.join(&name);
                let content = std::fs::symlink_metadata(&path)
                    .ok()
                    .filter(|meta| meta.is_file() && meta.len() <= 8 * 1024 * 1024)
                    .and_then(|_| std::fs::read_to_string(&path).ok())
                    .unwrap_or_default();
                json!({"plugin": "custom plugin", "overrides": overrides(&content)})
            }
        };
        self.known.insert(name, identity.clone());
        identity
    }
}

/// `Class.prototype.method =` for stock windows and the tracked methods.
pub(crate) fn overrides(content: &str) -> Vec<String> {
    let mut found = BTreeSet::new();
    for class in report::WINDOWS {
        for method in report::METHODS {
            if content.contains(&format!("{class}.prototype.{method} =")) {
                found.insert(format!("{class}.{method}"));
            }
        }
    }
    found.into_iter().collect()
}

/// A data location with indices removed and only engine schema keys kept.
/// A JSON path naming an asset file: sound names (`bgm/name`,
/// `sounds/3/name`) and image names (`faceName`, `battleback1Name`, …).
pub(crate) fn asset_name(path: &str) -> bool {
    let parts: Vec<&str> = path
        .split(['/', '.', '[', ']'])
        .filter(|part| !part.is_empty())
        .collect();
    let last = parts.last().copied().unwrap_or("");
    (last.ends_with("Name") && last != "Name")
        || (last == "name"
            && parts.iter().any(|part| {
                matches!(
                    *part,
                    "sounds"
                        | "bgm"
                        | "bgs"
                        | "me"
                        | "se"
                        | "titleBgm"
                        | "battleBgm"
                        | "victoryMe"
                        | "defeatMe"
                        | "gameoverMe"
                        | "boat"
                        | "ship"
                        | "airship"
                        | "audio"
                        | "parameters"
                        | "animation1Name"
                ) || part.ends_with("Bgm")
                    || part.ends_with("Me")
                    || part.ends_with("Se")
            }))
}

/// Whether a draw's scene is the map itself (or unknown, for old feeds).
fn on_map_scene(scene: Option<&str>) -> bool {
    scene.is_none_or(|scene| scene == "Scene_Map")
}

pub(crate) fn location_pattern(file: &str, path: &str) -> String {
    let base = file.rsplit('/').next().unwrap_or(file);
    let (name, schema) = if base == "plugins.js" {
        ("plugins.js".to_owned(), false)
    } else if base.ends_with(".csv") {
        ("csv file".to_owned(), false)
    } else if base.ends_with(".js") {
        ("plugin file".to_owned(), false)
    } else {
        match report::data_location(base) {
            "database" => ("other data file".to_owned(), false),
            _ if base.starts_with("Map") && base != "MapInfos.json" => {
                ("Map#.json".to_owned(), true)
            }
            known => (known.split(' ').next().unwrap_or(known).to_owned(), true),
        }
    };
    let segments: Vec<String> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(|segment| {
            if segment
                .bytes()
                .all(|b| b.is_ascii_digit() || b == b'.' || b == b'=')
            {
                "#".into()
            } else if schema
                && segment.len() <= 24
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                segment.into()
            } else {
                "*".into()
            }
        })
        .collect();
    format!("{name} /{}", segments.join("/"))
}

static HINT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"data/(?:Map(\d+)\.json → events\[(\d+)\]\.pages\[(\d+)\]|CommonEvents\.json → \[(\d+)\]|Troops\.json → \[(\d+)\]\.pages\[(\d+)\])(?:\.list\[(\d+))?",
    )
    .expect("fixed hint pattern")
});

/// The first event origin of a sighting, from the monitor or its hints.
fn origin(sighting: &Sighting) -> SeenAt {
    let mut at = SeenAt::default();
    if let Some(w) = sighting.seen.origins.first() {
        at.map = w["map"].as_u64();
        at.event = w["event"].as_u64();
        at.page = w["page"].as_u64();
        at.command = w["cmd"].as_u64();
        at.common = w["common"].as_u64();
        at.troop = w["troop"].as_u64();
        return at;
    }
    for hint in &sighting.commands {
        if let Some(found) = HINT.captures(hint) {
            let number = |i: usize| found.get(i).and_then(|n| n.as_str().parse::<u64>().ok());
            at.map = number(1);
            at.event = number(2);
            at.page = number(3).or(number(6)).map(|page| page + 1);
            at.common = number(4);
            at.troop = number(5);
            at.command = number(7);
            return at;
        }
    }
    at
}

fn stock_window(windows: &BTreeSet<String>) -> (Option<String>, &'static str) {
    let local = windows.iter().next().cloned();
    let class = windows
        .iter()
        .find_map(|window| report::known(window, report::WINDOWS))
        .unwrap_or(if windows.is_empty() {
            "none"
        } else {
            "custom-window"
        });
    (local, class)
}

/// The draw function and the plugin frames of a sighting's stacks.
fn draw_frames(sighting: &Sighting, plugins: &mut PluginIds) -> (Option<String>, Value) {
    let mut method = None;
    let mut plugin = Value::Null;
    for stack in &sighting.stacks {
        for frame in report::frames(stack, None) {
            if method.is_none() {
                method = frame["method"].as_str().map(str::to_owned);
            }
        }
        if plugin.is_null() {
            if let Some(file) = report::STACK
                .captures_iter(stack)
                .map(|frame| frame[2].to_owned())
                .find(|file| !report::frame_file(file) && !file.starts_with("RPGMrt"))
            {
                plugin = plugins.identity(&file);
            }
        }
    }
    if plugin.is_null() {
        if let Some(name) = sighting
            .plugins
            .iter()
            .find(|name| !name.starts_with("RPGMrt"))
        {
            plugin = plugins.identity(name);
        }
    }
    (method, plugin)
}

struct Builder<'a> {
    run: &'a str,
    seed: u32,
    issues: BTreeMap<(String, String, String), Issue>,
    /// Each runtime-only draw's text and sighting count (the lookahead measurement).
    runtime_only: Vec<(String, u64)>,
}

impl Builder<'_> {
    #[allow(clippy::too_many_arguments)]
    fn add(
        &mut self,
        kind: &str,
        mechanism: Value,
        seen: SeenAt,
        source: Source,
        text: Text,
        count: u64,
        first_seen: Option<String>,
    ) {
        let fingerprint = fingerprint(&mechanism);
        let location = location(&seen, &source);
        let key = (
            fingerprint.clone(),
            location.clone(),
            text.shown.clone().unwrap_or_default(),
        );
        if let Some(found) = self.issues.get_mut(&key) {
            found.count = found.count.saturating_add(count.max(1));
            return;
        }
        let route = mechanism["route"].as_str().unwrap_or("");
        let stage = mechanism["stage"].as_str().unwrap_or("");
        let window = mechanism["site"]["window"].as_str().unwrap_or("");
        let issue = Issue {
            id: String::new(),
            kind: kind.into(),
            severity: severity(kind, &mechanism).into(),
            repro: Repro {
                run: self.run.into(),
                map: seen.map,
                event: seen.event,
                page: seen.page,
                seed: self.seed,
                command: String::new(),
            },
            fix_route: fix_route(kind, route, stage, window),
            seen,
            source,
            text,
            fingerprint,
            mechanism,
            location,
            count: count.max(1),
            first_seen,
        };
        self.issues.insert(key, issue);
    }
}

/// A stable place in one game: the data location when known, else the event,
/// else the scene and window.
pub(crate) fn location(seen: &SeenAt, source: &Source) -> String {
    if let (Some(file), Some(path)) = (&source.data_file, &source.json_path) {
        return format!("{file} {path}");
    }
    if let Some(plugin) = &source.plugin_file {
        return format!("plugin {plugin}");
    }
    let mut parts = Vec::new();
    for (name, value) in [
        ("map", seen.map),
        ("event", seen.event),
        ("page", seen.page),
        ("common", seen.common),
        ("troop", seen.troop),
        ("command", seen.command),
    ] {
        if let Some(value) = value {
            parts.push(format!("{name} {value}"));
        }
    }
    if parts.is_empty() {
        if let Some(scene) = &seen.scene {
            parts.push(format!("scene {scene}"));
        }
        if let Some(window) = &seen.window {
            parts.push(format!("window {window}"));
        }
    }
    parts.join(" · ")
}

fn time(ms: Option<i64>) -> Option<String> {
    chrono::DateTime::from_timestamp_millis(ms?).map(|at| at.to_rfc3339())
}

fn code_names(text: &str) -> Vec<String> {
    let names: BTreeSet<String> = CODE_NAME
        .captures_iter(text)
        .map(|found| {
            found
                .get(1)
                .or(found.get(2))
                .map_or("", |m| m.as_str())
                .to_ascii_uppercase()
        })
        .filter(|name| {
            ["C", "N", "V", "I", "P", "G", "FS", "PX", "PY", "{", "}"].contains(&name.as_str())
        })
        .collect();
    names.into_iter().collect()
}

fn explorer_reason(message: &str) -> String {
    let plain = message.len() <= 80
        && message
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || " -,.'()".contains(ch));
    if plain {
        message.to_owned()
    } else {
        "other".into()
    }
}

/// Explorer reasons that mean it could not move on from a state.
const STUCK_REASONS: &[&str] = &[
    "First map did not start",
    "Interpreter stalled",
    "Operation time cap",
    "Interpreter step cap",
    "Map budget expired",
    "Map budget expired during transfer",
    "Map transfer timed out",
    "Map recovery transfer timed out",
    "Authored map work did not settle",
    "Intro time cap",
    "Battle scene timed out",
    "Transfer target is unset or invalid in the sampled event state",
];

fn event_kind(kind: &str, message: &str) -> Option<&'static str> {
    Some(match kind {
        "explore-error" if message == "Event loop never waits" => "freeze",
        "explore-error" if STUCK_REASONS.contains(&message) => "stuck",
        "crash" => "crash",
        "engine_error" | "error" | "node_exception" | "wine_error" | "wine_exception"
        | "console_error" | "alert" | "confirm" | "prompt" | "beforeunload" => "engine-error",
        "resource" => "asset-failed",
        "explore-error" => "explorer-error",
        kind if kind.starts_with("explore-") && kind.contains("stuck") => "stuck",
        kind if kind.starts_with("explore-")
            && (kind.contains("freeze") || kind.contains("froze") || kind.contains("watchdog")) =>
        {
            "freeze"
        }
        _ => return None,
    })
}

const ASSET_FOLDERS: &[&str] = &[
    "img/animations",
    "img/battlebacks1",
    "img/battlebacks2",
    "img/characters",
    "img/effects",
    "img/enemies",
    "img/faces",
    "img/parallaxes",
    "img/pictures",
    "img/sv_actors",
    "img/sv_enemies",
    "img/system",
    "img/tilesets",
    "img/titles1",
    "img/titles2",
    "audio/bgm",
    "audio/bgs",
    "audio/me",
    "audio/se",
    "movies",
    "fonts",
    "data",
    "js",
    "effects",
];

fn asset_mechanism(path: &str) -> Value {
    let path = path.replace('\\', "/");
    let decoded = path.split(['?', '#']).next().unwrap_or(&path);
    let folder = ASSET_FOLDERS
        .iter()
        .find(|folder| {
            decoded.contains(&format!("/{folder}/")) || decoded.starts_with(&format!("{folder}/"))
        })
        .copied()
        .unwrap_or("other");
    let extension = decoded
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| ext.len() <= 5 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "none".into());
    let name = decoded.rsplit('/').next().unwrap_or("");
    let encoded = name.contains('%');
    json!({"folder": folder, "extension": extension, "percent_encoded": encoded,
        "non_ascii": !name.is_ascii()})
}

/// Export only fixed classifications from local issue records. Keep the
/// original fingerprint for comparisons with existing runs.
pub(super) fn batch_mechanism(local: &Value) -> Value {
    const ROUTES: &[&str] = &[
        "data",
        "plugin-parameter",
        "plugin-file",
        "script-built",
        "runtime-draw-only",
        "comment-tag",
        "csv",
        "variable",
        "window-title",
        "window",
        "bitmap",
        "canvas",
        "pixi-text",
        "bitmap-font",
        "dom",
        "offscreen",
        "translation-file",
        "working-copy",
        "textfit",
        "asset",
        "engine",
        "explorer",
    ];
    const STAGES: &[&str] = &[
        "not-in-data",
        "not-extracted",
        "no-translation",
        "title",
        "translated",
        "drawn-raw",
        "drawn-partly",
        "short-match",
        "answer-shown",
        "not-injected",
        "answer-arrived",
        "live-answer",
        "load",
        "after-session",
        "draw",
    ];
    const DATA_KEYS: &[&str] = &[
        "#",
        "*",
        "events",
        "pages",
        "list",
        "parameters",
        "args",
        "name",
        "nickname",
        "profile",
        "description",
        "message1",
        "message2",
        "message3",
        "message4",
        "note",
        "displayName",
        "gameTitle",
        "terms",
        "basic",
        "commands",
        "params",
        "messages",
        "elements",
        "skillTypes",
        "weaponTypes",
        "armorTypes",
        "equipTypes",
        "variables",
        "switches",
    ];
    let known = |key: &str, allowed: &[&str]| {
        local[key]
            .as_str()
            .filter(|value| allowed.contains(value))
            .map(str::to_owned)
    };
    let location = local["location"].as_str().and_then(|location| {
        let (file, path) = location.split_once(" /")?;
        let known_file = matches!(
            file,
            "Map#.json" | "plugins.js" | "csv file" | "plugin file" | "other data file"
        ) || report::data_location(file).split_whitespace().next() == Some(file)
            && report::data_location(file) != "database";
        known_file.then(|| {
            let path = path
                .split('/')
                .map(|part| if DATA_KEYS.contains(&part) { part } else { "*" })
                .collect::<Vec<_>>()
                .join("/");
            format!("{file} /{path}")
        })
    });
    let window = |value: &Value| {
        let name = value.as_str()?;
        report::known(name, report::WINDOWS)
            .or_else(|| report::known(name, &["custom-window", "none"]))
    };
    let method = |value: &Value| report::known(value.as_str()?, report::METHODS);
    let plugin = local["plugin"]["plugin"].as_str().map(|name| {
        let name = report::known(name, PLUGINS)
            .or_else(|| {
                PLUGIN_FAMILIES
                    .iter()
                    .copied()
                    .find(|prefix| name.starts_with(prefix))
            })
            .unwrap_or("custom plugin");
        let overrides: Vec<_> = local["plugin"]["overrides"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let (class, method) = entry.as_str()?.split_once('.')?;
                Some(format!(
                    "{}.{}",
                    report::known(class, report::WINDOWS)?,
                    report::known(method, report::METHODS)?
                ))
            })
            .collect();
        json!({"plugin": name, "overrides": overrides})
    });
    let frames: Vec<_> = local["frames"].as_array().into_iter().flatten().filter_map(|frame| {
        let file = frame["file"].as_str().filter(|file| report::frame_file(file))?;
        Some(json!({"file": file, "window": window(&frame["window"]), "method": method(&frame["method"])}))
    }).collect();
    let codes: Vec<_> = local["codes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|code| ["C", "N", "V", "I", "P", "G", "FS", "PX", "PY", "{", "}"].contains(code))
        .collect();
    let reason = local["reason"].as_str().filter(|reason| {
        STUCK_REASONS.contains(reason)
            || [
                "Event loop never waits",
                "Game froze",
                "Unexpected scene during content sweep",
                "Engine resource stopped the map",
                "Engine scene update failed",
            ]
            .contains(reason)
    });
    json!({
        "kind": known("kind", KINDS), "route": known("route", ROUTES), "stage": known("stage", STAGES),
        "location": location,
        "command": local["command"].as_u64().filter(|command| report::SUPPORTED_COMMANDS.contains(command)),
        "category": known("category", &["width_at_floor", "overflow_at_limits", "width",
            "line_capacity", "left_edge", "right_edge", "vertical_edge", "cell_overlap", "other"]),
        "site": {
            "window": window(&local["site"]["window"]),
            "draw": method(&local["site"]["draw"]).or_else(|| report::known(local["site"]["draw"].as_str()?, ROUTES)),
            "op": report::known(local["site"]["op"].as_str().unwrap_or(""), &["set", "splice", "param", "cell"]),
            "answers": local["site"]["answers"].as_u64(),
            "locations": local["site"]["locations"].as_u64(),
        },
        "plugin": plugin, "frames": frames, "codes": codes, "reason": reason,
        "operation": known("operation", &["event", "common", "battle", "menu", "transfer", "authored", "play", "sweep"]),
        "error_type": known("error_type", &["Error", "TypeError", "SyntaxError", "RangeError",
            "ReferenceError", "URIError", "EvalError"]),
        "event": known("event", &["crash", "engine_error", "error", "node_exception", "wine_error",
            "wine_exception", "console_error", "alert", "confirm", "prompt", "beforeunload", "resource"]),
        "folder": known("folder", ASSET_FOLDERS),
        "extension": known("extension", &["png", "jpg", "jpeg", "webp", "rpgmvp", "ogg",
            "m4a", "wav", "rpgmvo", "rpgmvm", "webm", "mp4", "json", "js", "ttf", "otf", "woff", "woff2", "none"]),
        "percent_encoded": local["percent_encoded"].as_bool(),
        "non_ascii": local["non_ascii"].as_bool(),
        "at_floor": local["at_floor"].as_bool(),
        "ended_run": local["ended_run"].as_bool(),
    })
}

fn engine_mechanism(event: &Value, plugins: &mut PluginIds) -> Value {
    let message = event["message"].as_str().unwrap_or_default();
    let error_type = message.split([':', '\n']).next().and_then(|name| {
        report::known(
            name,
            &[
                "Error",
                "TypeError",
                "SyntaxError",
                "RangeError",
                "ReferenceError",
                "URIError",
                "EvalError",
            ],
        )
    });
    let stack = event["context"]["stack"].as_str().unwrap_or(message);
    let frames = report::frames(stack, None);
    let plugin = report::STACK
        .captures_iter(stack)
        .map(|frame| frame[2].to_owned())
        .chain(
            event["path"]
                .as_str()
                .and_then(|path| path.rsplit(['/', '\\']).next())
                .and_then(|name| name.split(':').next())
                .map(str::to_owned),
        )
        .find(|file| {
            file.ends_with(".js") && !report::frame_file(file) && !file.starts_with("RPGMrt")
        })
        .map(|file| plugins.identity(&file));
    json!({"error_type": error_type, "frames": frames, "plugin": plugin})
}

/// A runtime-only line Auto fix caught during play. The same schema
/// and mechanism as a diagnostics run's `runtime-only` issue, so the two
/// count together in the work list.
pub(crate) fn runtime_only(
    plugins: &mut PluginIds,
    sighting: &crate::observe::FixSighting,
    run: &str,
    index: usize,
) -> Issue {
    let plugin = sighting
        .plugin
        .as_deref()
        .map_or(Value::Null, |file| plugins.identity(file));
    let route = "runtime-draw-only";
    let mechanism = json!({
        "kind": "runtime-only", "route": route, "stage": "not-in-data", "location": null,
        "command": null, "site": {"window": null, "draw": null}, "plugin": plugin,
    });
    let seen = SeenAt {
        map: sighting.map.map(|map| map as u64),
        scene: sighting.scene.clone(),
        draw: Some(sighting.whence.clone()),
        ..SeenAt::default()
    };
    let source = Source {
        route: "runtime-only".into(),
        extracted: false,
        plugin_file: sighting.plugin.clone(),
        ..Source::default()
    };
    let id = format!("{run}-{:04}", index + 1);
    Issue {
        kind: "runtime-only".into(),
        severity: severity("runtime-only", &mechanism).into(),
        fix_route: fix_route("runtime-only", route, "not-in-data", ""),
        location: location(&seen, &source),
        repro: Repro {
            run: run.into(),
            map: seen.map,
            event: None,
            page: None,
            seed: 0,
            command: String::new(),
        },
        fingerprint: fingerprint(&mechanism),
        mechanism,
        seen,
        source,
        text: Text {
            shown: Some(sighting.text.clone()),
            ..Text::default()
        },
        count: 1,
        first_seen: Some(chrono::Utc::now().to_rfc3339()),
        id,
    }
}

/// An answer that reached the live table while its text was on screen, in a
/// draw the plugin could not repaint: a window without `refresh` or a bitmap
/// a plugin painted directly. `draw` is the plugin's label for it.
pub(crate) fn not_redrawn(
    text: &str,
    draw: &str,
    map: Option<usize>,
    run: &str,
    index: usize,
) -> Issue {
    let (window, route) = match draw.strip_prefix("window ") {
        Some(class) => (Some(class.to_owned()), "window"),
        None => (None, draw),
    };
    let stock = window
        .as_deref()
        .and_then(|class| report::known(class, report::WINDOWS))
        .unwrap_or("custom-window");
    let mechanism = json!({
        "kind": "not-redrawn", "route": route, "stage": "answer-arrived", "location": null,
        "command": null, "site": {"window": window.as_ref().map(|_| stock), "draw": route},
        "plugin": null,
    });
    let seen = SeenAt {
        map: map.map(|map| map as u64),
        window: window.clone(),
        draw: Some(draw.to_owned()),
        ..SeenAt::default()
    };
    let source = Source {
        route: "live-table".into(),
        ..Source::default()
    };
    Issue {
        kind: "not-redrawn".into(),
        severity: severity("not-redrawn", &mechanism).into(),
        fix_route: fix_route(
            "not-redrawn",
            route,
            "answer-arrived",
            window.as_deref().unwrap_or(""),
        ),
        location: location(&seen, &source),
        repro: Repro {
            run: run.into(),
            map: seen.map,
            event: None,
            page: None,
            seed: 0,
            command: String::new(),
        },
        fingerprint: fingerprint(&mechanism),
        mechanism,
        seen,
        source,
        text: Text {
            shown: Some(text.to_owned()),
            ..Text::default()
        },
        count: 1,
        first_seen: Some(chrono::Utc::now().to_rfc3339()),
        id: format!("{run}-{:04}", index + 1),
    }
}

/// A translation-file operation the plugin skipped: the game's original at
/// `at` no longer matched the hash it was made for (the game was updated).
/// `live` marks one that arrived while the game ran.
pub(crate) fn load_time_mismatch(
    file: &str,
    at: &str,
    op: &str,
    live: bool,
    run: &str,
    index: usize,
) -> Issue {
    let stage = if live { "live-answer" } else { "load" };
    let mechanism = json!({
        "kind": "load-time-mismatch", "route": "translation-file", "stage": stage,
        "location": location_pattern(file, at), "command": null,
        "site": {"op": op}, "plugin": null,
    });
    let source = Source {
        route: "data".into(),
        extracted: true,
        data_file: Some(file.to_owned()),
        json_path: Some(at.to_owned()),
        ..Source::default()
    };
    let seen = SeenAt::default();
    Issue {
        kind: "load-time-mismatch".into(),
        severity: severity("load-time-mismatch", &mechanism).into(),
        fix_route: fix_route("load-time-mismatch", "translation-file", stage, ""),
        location: location(&seen, &source),
        repro: Repro {
            run: run.into(),
            map: None,
            event: None,
            page: None,
            seed: 0,
            command: String::new(),
        },
        fingerprint: fingerprint(&mechanism),
        mechanism,
        seen,
        source,
        text: Text::default(),
        count: 1,
        first_seen: Some(chrono::Utc::now().to_rfc3339()),
        id: format!("{run}-{:04}", index + 1),
    }
}

/// The game wrote into a file the thin working copy shared with the original
/// by hard link, so the original changed. `file` is relative to the copy.
pub(crate) fn written_through_link(file: &str, run: &str, index: usize) -> Issue {
    let mechanism = json!({
        "kind": "written-through-link", "route": "working-copy", "stage": "after-session",
        "location": file, "command": null, "site": null, "plugin": null,
    });
    let source = Source {
        route: "working-copy".into(),
        data_file: Some(file.to_owned()),
        ..Source::default()
    };
    let seen = SeenAt::default();
    Issue {
        kind: "written-through-link".into(),
        severity: severity("written-through-link", &mechanism).into(),
        fix_route: fix_route("written-through-link", "working-copy", "after-session", ""),
        location: location(&seen, &source),
        repro: Repro {
            run: run.into(),
            map: None,
            event: None,
            page: None,
            seed: 0,
            command: String::new(),
        },
        fingerprint: fingerprint(&mechanism),
        mechanism,
        seen,
        source,
        text: Text::default(),
        count: 1,
        first_seen: Some(chrono::Utc::now().to_rfc3339()),
        id: format!("{run}-{:04}", index + 1),
    }
}

/// Draw-time mode: one original has different answers at different
/// locations. Where the engine gives no location when it is drawn, the most
/// common answer is drawn. `file` and `at` are its first location;
/// `answers` and `locations` are counts.
pub(crate) fn draw_time_ambiguous(
    file: &str,
    at: &str,
    answers: u64,
    locations: u64,
    run: &str,
    index: usize,
) -> Issue {
    let mechanism = json!({
        "kind": "draw-time-ambiguous", "route": "translation-file", "stage": "draw",
        "location": location_pattern(file, at), "command": null,
        "site": {"answers": answers, "locations": locations}, "plugin": null,
    });
    let source = Source {
        route: "data".into(),
        extracted: true,
        data_file: Some(file.to_owned()),
        json_path: Some(at.to_owned()),
        ..Source::default()
    };
    let seen = SeenAt::default();
    Issue {
        kind: "draw-time-ambiguous".into(),
        severity: severity("draw-time-ambiguous", &mechanism).into(),
        fix_route: fix_route("draw-time-ambiguous", "translation-file", "draw", ""),
        location: location(&seen, &source),
        repro: Repro {
            run: run.into(),
            map: None,
            event: None,
            page: None,
            seed: 0,
            command: String::new(),
        },
        fingerprint: fingerprint(&mechanism),
        mechanism,
        seen,
        source,
        text: Text::default(),
        count: 1,
        first_seen: Some(chrono::Utc::now().to_rfc3339()),
        id: format!("{run}-{:04}", index + 1),
    }
}

/// Every issue of one run, from the same collected data as the report.
pub(crate) fn issues(collected: &Collected, run: &str, seed: u32) -> Vec<Issue> {
    issues_and_runtime_only(collected, run, seed).0
}

/// The issues, and each runtime-only draw behind them as (text, sightings).
pub(crate) fn issues_and_runtime_only(
    collected: &Collected,
    run: &str,
    seed: u32,
) -> (Vec<Issue>, Vec<(String, u64)>) {
    let game = collected.game;
    let mut plugins = PluginIds::new(&game.path.join(&game.js_base).join("plugins"));
    let mut builder = Builder {
        run,
        seed,
        issues: BTreeMap::new(),
        runtime_only: Vec::new(),
    };
    let source_lang = collected.source.as_deref().unwrap_or("unknown");
    // Text that was drawn but not extracted: is it in the original data?
    let mut in_data: BTreeMap<String, BTreeSet<String>> = collected
        .draws
        .iter()
        .filter(|draw| draw.miss.is_some() && !collected.extracted.contains_key(&draw.text))
        .map(|draw| (draw.text.clone(), BTreeSet::new()))
        .collect();
    if !in_data.is_empty() {
        for file in game.data_files() {
            let name = file.rsplit('/').next().unwrap_or(&file).to_owned();
            if let Ok(data) =
                crate::engine::mvmz::explorer::extracted_document(game, &game.path, &name)
            {
                crate::runner::explore::index_data(&data, &name, &mut Vec::new(), &mut in_data);
            }
        }
    }
    // Real mode: drawn translations, to tell a wrong-language answer apart.
    let mut answers = BTreeMap::new();
    if let Some(cache) = &collected.cache {
        for (index, (_, _, text)) in collected.extraction.iter().enumerate() {
            if let Some(answer) = cache.get(text).filter(|answer| *answer != text) {
                for line in answer.lines() {
                    answers.entry(observe::sighting_key(line)).or_insert(index);
                }
            }
        }
    }
    let names: Vec<String> = actor_names(game);
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    // Every string the run showed, so a claim about one of them can be checked
    // against the answer turning up somewhere else in the same run.
    let shown: BTreeSet<String> = collected
        .draws
        .iter()
        .map(|draw| draw.text.clone())
        .collect();
    // Real mode without a translation: every drawn line is source text, so
    // text issues would mean nothing.
    let text_issues = !report::untranslated_real(collected);
    for draw in collected.draws.iter().filter(|_| text_issues) {
        let sighting = &draw.sighting;
        let mut seen = origin(sighting);
        let (window, class) = stock_window(&sighting.windows);
        let (draw_fn, plugin) = draw_frames(sighting, &mut plugins);
        seen.window = window;
        seen.draw = draw_fn.clone();
        seen.scene = sighting.seen.first_scene.clone();
        seen.context = context_label(sighting.seen.contexts.iter().map(String::as_str));
        // A menu or other scene drawn over the map is not at the player's
        // place: only map-scene draws take the map and position.
        let on_map = on_map_scene(sighting.seen.first_scene.as_deref());
        if seen.map.is_none() && on_map {
            seen.map = sighting.seen.first_map;
        }
        if let Some((x, y)) = sighting.seen.first_position.filter(|_| on_map) {
            seen.x = Some(x);
            seen.y = Some(y);
        }
        let extracted = collected
            .extracted
            .get(&draw.text)
            .or_else(|| {
                answers.get(&draw.text).and_then(|index| {
                    let (_, _, text) = &collected.extraction[*index];
                    text.lines().find_map(|line| {
                        let found = collected.extracted.get(&observe::sighting_key(line))?;
                        Some(found)
                    })
                })
            })
            .filter(|found| report::credible_data_match(&found.file, sighting));
        let answer = extracted.and_then(|extracted| {
            collected
                .cache
                .as_ref()
                .and_then(|cache| cache.get(&extracted.original))
                .filter(|answer| *answer != extracted.original)
                .map(str::to_owned)
        });
        // A cached answer is proof enough to call a draw a lost translation —
        // the most serious thing the log says. Two findings from the sightings
        // that survive the data-match check say when it is not: a label short
        // enough to equal unrelated data by chance, and an answer this run also drew,
        // which means the field reached the screen and this draw is a different
        // string that reads the same. Either way the row keeps its sightings
        // under the draw's own mechanism instead of going quiet.
        let refusal = match answer.as_deref() {
            Some(_) if report::short_line(&draw.text) => Some("short-match"),
            Some(answer) if shown.contains(answer) => Some("answer-shown"),
            _ => None,
        };
        let extracted = if refusal.is_some() { None } else { extracted };
        let cached = if refusal.is_some() { None } else { answer };
        let record = draw.miss.clone().unwrap_or_else(|| {
            report::data_origin(
                sighting.commands.iter().next().map_or("", String::as_str),
                extracted.map(|extracted| extracted.route),
            )
        });
        let route = if draw.window_title {
            "window-title".to_owned()
        } else {
            record["route"]
                .as_str()
                .unwrap_or("runtime-draw-only")
                .to_owned()
        };
        // A data match the draw contradicts is not one, and a
        // whole-line match to an asset name (a sound or image file) is never
        // what the game displayed.
        let data = in_data.get(&draw.text).and_then(|found| {
            found.iter().find(|found| match found.split_once(" · ") {
                Some((file, path)) => {
                    report::credible_data_match(file, sighting) && !asset_name(path)
                }
                None => true,
            })
        });
        let mut source = Source {
            route: route.clone(),
            extracted: extracted.is_some(),
            ..Source::default()
        };
        if let Some(extracted) = extracted {
            source.data_file = Some(extracted.file.clone());
            source.json_path = Some(extracted.path.clone());
            if extracted.file.ends_with("plugins.js") {
                source.plugin_parameter = Some(extracted.path.clone());
            } else if extracted.file.ends_with(".js") {
                source.plugin_file = Some(extracted.file.clone());
            }
        } else if let Some((file, path)) = data.and_then(|found| found.split_once(" · ")) {
            source.data_file = Some(file.to_owned());
            source.json_path = Some(path.to_owned());
        } else if let Some(plugin) = sighting.plugins.iter().next() {
            source.plugin_file = Some(plugin.clone());
        }
        let pattern = source
            .data_file
            .as_ref()
            .zip(source.json_path.as_ref())
            .map(|(file, path)| location_pattern(file, path));
        let text = Text {
            source: extracted.map(|extracted| extracted.original.clone()),
            shown: Some(
                sighting
                    .seen
                    .raw
                    .clone()
                    .unwrap_or_else(|| draw.text.clone()),
            ),
            cache: cached.clone(),
        };
        let first = time(sighting.seen.first_ts);
        let site = json!({"window": class, "draw": draw_fn.as_deref().and_then(|m| report::known(m, report::METHODS))});
        if let Some(literal) = &sighting.seen.literal_code {
            let stage = if draw_fn.as_deref() == Some("drawText") {
                "drawn-raw"
            } else {
                "translated"
            };
            let mechanism = json!({"kind": "broken-code", "route": route, "stage": stage,
                "codes": code_names(literal), "location": pattern, "site": site, "plugin": plugin});
            builder.add(
                "broken-code",
                mechanism,
                seen.clone(),
                source.clone(),
                Text {
                    shown: Some(literal.clone()),
                    ..text.clone()
                },
                sighting.seen.count,
                first.clone(),
            );
        }
        let Some(miss) = &draw.miss else { continue };
        let outcome = miss["outcome"].as_str().unwrap_or("untranslated");
        let drawn_answer = answers.contains_key(&draw.text);
        let (kind, stage) = if draw.window_title {
            ("untranslated-title", "title")
        } else if !collected.marker && drawn_answer && {
            let leftover = crate::scriptcheck::without_kept_names(&draw.text, &draw.text, &names);
            !crate::scriptcheck::leftover_source(&leftover, source_lang, &collected.target)
                .is_empty()
        } {
            ("wrong-language", "translated")
        } else if outcome == "partly translated" {
            (
                "partly-translated",
                if extracted.is_some() && cached.is_none() {
                    "no-translation"
                } else {
                    "drawn-partly"
                },
            )
        } else if let Some(stage) = refusal {
            // The data match this row would have claimed is refused; what is
            // left is the draw itself, which no data route reaches.
            ("runtime-only", stage)
        } else if outcome == "translated but not substituted" {
            ("translated-not-used", "not-injected")
        } else if extracted.is_some() {
            ("untranslated", "no-translation")
        } else if data.is_some() && report::short_line(&draw.text) {
            // A short line can equal unrelated data by coincidence; kept
            // apart from the confident not-extracted mechanism.
            ("untranslated", "short-match")
        } else if data.is_some() {
            ("untranslated", "not-extracted")
        } else {
            ("runtime-only", "not-in-data")
        };
        if kind == "runtime-only" {
            builder
                .runtime_only
                .push((draw.text.clone(), sighting.seen.count));
        }
        let mechanism = json!({
            "kind": kind, "route": route, "stage": stage, "location": pattern,
            "command": miss["command"], "site": site, "plugin": plugin,
        });
        builder.add(
            kind,
            mechanism,
            seen,
            source,
            text,
            sighting.seen.count,
            first,
        );
    }
    if text_issues {
        overflow_issues(collected, &mut builder);
    }
    event_issues(collected, &mut builder, &mut plugins);
    let runtime_only = std::mem::take(&mut builder.runtime_only);
    let mut issues: Vec<Issue> = builder.issues.into_values().collect();
    let rank = |kind: &str| KINDS.iter().position(|k| *k == kind).unwrap_or(KINDS.len());
    issues.sort_by(|a, b| {
        rank(&a.kind)
            .cmp(&rank(&b.kind))
            .then(b.count.cmp(&a.count))
            .then(a.location.cmp(&b.location))
            .then(a.fingerprint.cmp(&b.fingerprint))
    });
    for (index, issue) in issues.iter_mut().enumerate() {
        issue.id = format!("{run}-{:04}", index + 1);
        issue.repro.command = format!("rpgt diagnose --repro {}", issue.id);
    }
    (issues, runtime_only)
}

fn actor_names(game: &crate::detect::Game) -> Vec<String> {
    let path = game.path.join(&game.data_base).join("Actors.json");
    let Ok(data) = std::fs::read(&path)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| Ok(serde_json::from_slice::<Value>(&bytes)?))
    else {
        return Vec::new();
    };
    data.as_array()
        .into_iter()
        .flatten()
        .flat_map(|actor| [actor["name"].as_str(), actor["nickname"].as_str()])
        .flatten()
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

fn overflow_category(row: &Value) -> &'static str {
    let geometry = &row["overflow"];
    let positive = |field: &str| geometry[field].as_f64().is_some_and(|n| n > 0.5);
    let at_floor = row["size"]
        .as_f64()
        .zip(row["floor"].as_f64())
        .is_some_and(|(size, floor)| size <= floor);
    if positive("limits") {
        "overflow_at_limits"
    } else if positive("width") && at_floor {
        "width_at_floor"
    } else if positive("width") {
        "width"
    } else if positive("lines") || positive("height") {
        "line_capacity"
    } else if positive("left") {
        "left_edge"
    } else if positive("right") {
        "right_edge"
    } else if positive("top") || positive("bottom") {
        "vertical_edge"
    } else if positive("cell") {
        "cell_overlap"
    } else {
        "other"
    }
}

fn overflow_issues(collected: &Collected, builder: &mut Builder) {
    let by_text: BTreeMap<&str, &report::Draw> = collected
        .draws
        .iter()
        .map(|draw| (draw.text.as_str(), draw))
        .collect();
    for row in collected.overflow.rows() {
        let Some(text) = row["t"].as_str() else {
            continue;
        };
        let window = row["window"].as_str().unwrap_or_default();
        let class = report::known(window, report::WINDOWS).unwrap_or("custom-window");
        let category = overflow_category(row);
        let key = observe::sighting_key(text.lines().next().unwrap_or(text));
        let draw = by_text.get(key.as_str());
        let mut seen = draw.map(|draw| origin(&draw.sighting)).unwrap_or_default();
        seen.window = Some(window.to_owned());
        if let Some(draw) = draw {
            seen.scene = draw.sighting.seen.first_scene.clone();
            if on_map_scene(draw.sighting.seen.first_scene.as_deref()) {
                seen.map = seen.map.or(draw.sighting.seen.first_map);
            }
            seen.context = context_label(draw.sighting.seen.contexts.iter().map(String::as_str));
        }
        let extracted = collected.extracted.get(&key);
        let source = Source {
            route: extracted.map_or("runtime-draw-only", |e| e.route.0).into(),
            extracted: extracted.is_some(),
            data_file: extracted.map(|e| e.file.clone()),
            json_path: extracted.map(|e| e.path.clone()),
            ..Source::default()
        };
        let mechanism = json!({"kind": "overflow", "route": "textfit", "category": category,
            "site": {"window": class}, "at_floor": category == "width_at_floor"});
        builder.add(
            "overflow",
            mechanism,
            seen,
            source,
            Text {
                shown: Some(text.chars().take(300).collect()),
                source: extracted.map(|e| e.original.clone()),
                cache: None,
            },
            row["count"].as_u64().unwrap_or(1),
            draw.and_then(|draw| time(draw.sighting.seen.first_ts)),
        );
    }
}

/// The error that ended a run the engine stopped, as a crash issue.
fn ending_issue(collected: &Collected, builder: &mut Builder, plugins: &mut PluginIds) {
    let events = &collected.run.events;
    if !report::ended_by_failure(report::status(collected))
        || events.iter().any(|event| event["kind"] == "crash")
    {
        return;
    }
    let last = events.iter().rev().find(|event| {
        matches!(
            event["kind"].as_str(),
            Some(
                "engine_error"
                    | "error"
                    | "node_exception"
                    | "wine_error"
                    | "wine_exception"
                    | "resource"
            )
        )
    });
    let mut mechanism = match last {
        Some(event) if event["kind"] == "resource" => {
            asset_mechanism(event["path"].as_str().unwrap_or_default())
        }
        Some(event) => engine_mechanism(event, plugins),
        None => json!({}),
    };
    mechanism["kind"] = "crash".into();
    mechanism["route"] = "engine".into();
    mechanism["ended_run"] = true.into();
    mechanism["event"] = last.map_or(Value::Null, |event| event["kind"].clone());
    let context = last.map_or(&Value::Null, |event| &event["context"]);
    let shown = last.map(|event| {
        event["path"]
            .as_str()
            .filter(|_| event["kind"] == "resource")
            .or(event["message"].as_str())
            .unwrap_or_default()
            .chars()
            .take(300)
            .collect()
    });
    builder.add(
        "crash",
        mechanism,
        SeenAt {
            map: context["map"].as_u64(),
            event: context["event"].as_u64(),
            ..SeenAt::default()
        },
        Source {
            route: "engine".into(),
            ..Source::default()
        },
        Text {
            shown,
            ..Text::default()
        },
        1,
        last.and_then(|event| event["at"].as_str().map(str::to_owned)),
    );
}

fn event_issues(collected: &Collected, builder: &mut Builder, plugins: &mut PluginIds) {
    ending_issue(collected, builder, plugins);
    let events = &collected.run.events;
    // Play runs announce their context; a sweep-only run is out of context
    // throughout.
    let mut current = if events
        .iter()
        .any(|event| event["kind"] == "explore-context")
    {
        "play"
    } else {
        "sweep"
    };
    for (index, event) in events.iter().enumerate() {
        let raw = event["kind"].as_str().unwrap_or_default();
        let message = event["message"].as_str().unwrap_or_default();
        if raw == "explore-context" {
            current = match message {
                "play" => "play",
                "jump" => "jump",
                _ => "sweep",
            };
        }
        // A render stall is a freeze only when updates never resumed and the
        // driver did not record the freeze itself.
        let kind = if raw == "explore-render-stalled" {
            let later = &events[index + 1..];
            let settled = later.iter().any(|event| {
                matches!(
                    event["kind"].as_str(),
                    Some("explore-render-resumed" | "explore-froze" | "explore-start")
                )
            });
            (!settled).then_some("freeze")
        } else {
            event_kind(raw, message)
        };
        let Some(kind) = kind else {
            continue;
        };
        let context = &event["context"];
        let seen = SeenAt {
            map: context["map"].as_u64(),
            x: context["x"].as_i64(),
            y: context["y"].as_i64(),
            event: context["event"].as_u64(),
            page: context["page"].as_u64(),
            common: context["common"].as_u64(),
            scene: context["scene"].as_str().map(str::to_owned),
            context: context_label(std::iter::once(context["ctx"].as_str().unwrap_or(current))),
            ..SeenAt::default()
        };
        let mechanism = match kind {
            "asset-failed" => {
                let mut found = asset_mechanism(event["path"].as_str().unwrap_or(message));
                found["kind"] = kind.into();
                found["route"] = "asset".into();
                found
            }
            "crash" | "engine-error" => {
                let mut found = engine_mechanism(event, plugins);
                found["kind"] = kind.into();
                found["route"] = "engine".into();
                found["event"] = raw.into();
                found
            }
            _ => json!({
                "kind": kind, "route": "explorer", "reason": explorer_reason(message),
                "operation": context["operation"].as_str().map(explorer_reason),
            }),
        };
        let source = Source {
            route: mechanism["route"].as_str().unwrap_or_default().into(),
            plugin_file: mechanism["plugin"]["plugin"].as_str().and_then(|_| {
                event["path"]
                    .as_str()
                    .filter(|path| path.ends_with(".js"))
                    .map(str::to_owned)
            }),
            ..Source::default()
        };
        let detail = if kind == "asset-failed" {
            event["path"].as_str().unwrap_or(message)
        } else {
            message
        };
        builder.add(
            kind,
            mechanism,
            seen,
            source,
            Text {
                shown: Some(detail.chars().take(300).collect()),
                ..Text::default()
            },
            1,
            event["at"].as_str().map(str::to_owned),
        );
    }
}

/// Distinct extracted dialogue lines: how many were drawn at all, how many
/// were drawn in play (in context), and the total.
pub(crate) struct DialogueCoverage {
    pub seen: usize,
    pub in_context: usize,
    pub total: usize,
}

pub(crate) fn dialogue_coverage(collected: &Collected) -> DialogueCoverage {
    let drawn: BTreeSet<&str> = collected
        .draws
        .iter()
        .map(|draw| draw.text.as_str())
        .collect();
    let in_play: BTreeSet<&str> = collected
        .draws
        .iter()
        .filter(|draw| draw.sighting.seen.contexts.contains("play"))
        .map(|draw| draw.text.as_str())
        .collect();
    let mut lines: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (file, _, text) in &collected.extraction {
        let base = file.rsplit('/').next().unwrap_or(file);
        if !matches!(
            report::data_location(base),
            "Map#.json" | "CommonEvents.json [].list[]" | "Troops.json [].pages[].list[]"
        ) {
            continue;
        }
        let answer = collected.cache.as_ref().and_then(|cache| cache.get(text));
        let source: Vec<&str> = text.lines().collect();
        let translated: Vec<&str> = answer
            .map(|answer| answer.lines().collect())
            .unwrap_or_default();
        for (index, line) in source.iter().enumerate() {
            let key = observe::sighting_key(line);
            if !key.chars().any(char::is_alphabetic) {
                continue;
            }
            let entry = lines.entry(key).or_default();
            if translated.len() == source.len() {
                entry.insert(observe::sighting_key(translated[index]));
            } else {
                entry.extend(translated.iter().map(|line| observe::sighting_key(line)));
            }
        }
    }
    let dialogue = dialogue_keys(collected.game);
    lines.retain(|key, _| dialogue.contains(key));
    let count = |drawn: &BTreeSet<&str>| {
        lines
            .iter()
            .filter(|(key, translated)| {
                drawn.contains(key.as_str())
                    || translated.iter().any(|line| drawn.contains(line.as_str()))
            })
            .count()
    };
    DialogueCoverage {
        seen: count(&drawn),
        in_context: count(&in_play),
        total: lines.len(),
    }
}

/// Show Text (401) and Show Scrolling Text (405) lines in event data.
fn dialogue_keys(game: &crate::detect::Game) -> BTreeSet<String> {
    fn walk(value: &Value, out: &mut BTreeSet<String>) {
        match value {
            Value::Array(items) => items.iter().for_each(|item| walk(item, out)),
            Value::Object(fields) => {
                if matches!(fields.get("code").and_then(Value::as_u64), Some(401 | 405)) {
                    if let Some(text) = fields
                        .get("parameters")
                        .and_then(|p| p.get(0))
                        .and_then(Value::as_str)
                    {
                        out.insert(observe::sighting_key(text));
                    }
                    return;
                }
                fields.values().for_each(|item| walk(item, out));
            }
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    for file in game.data_files() {
        let name = file.rsplit('/').next().unwrap_or(&file);
        if !matches!(
            report::data_location(name),
            "Map#.json" | "CommonEvents.json [].list[]" | "Troops.json [].pages[].list[]"
        ) {
            continue;
        }
        if let Ok(data) = crate::engine::mvmz::explorer::extracted_document(game, &game.path, name)
        {
            walk(&data, &mut out);
        }
    }
    out
}

/// The human-readable log. Contains game text; local only.
pub(crate) fn markdown(meta: &Value, issues: &[Issue]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# Diagnostics issues: {}\n\n",
        meta["game"]["title"].as_str().unwrap_or("game")
    ));
    out.push_str(
        "Local file: it contains game text. Do not share it; share the report instead.\n\n",
    );
    for (label, value) in [
        ("Run", meta["run"].clone()),
        ("Mode", meta["mode"].clone()),
        ("Seed", meta["seed"].clone()),
        ("Minutes", meta["minutes"].clone()),
        ("RPGT", meta["rpgmrt"].clone()),
        ("End status", meta["status"].clone()),
        (
            "Pair",
            json!(format!(
                "{} → {}",
                meta["source"].as_str().unwrap_or("?"),
                meta["target"].as_str().unwrap_or("?")
            )),
        ),
        (
            "Progress",
            json!(format!(
                "maps entered {}, maps swept {}, events {}, menus {}, battles {}",
                meta["progress"]["maps_entered"],
                meta["progress"]["maps_swept"],
                meta["progress"]["events"],
                meta["progress"]["menus"],
                meta["progress"]["battles"]
            )),
        ),
        (
            "Play",
            json!(format!(
                "driver {}, maps reached in play {}, after a jump {}, events interacted with {}, stuck {}",
                meta["driver"].as_str().unwrap_or("sweep"),
                meta["progress"]["maps_in_play"].as_u64().unwrap_or(0),
                meta["progress"]["maps_jumped"].as_u64().unwrap_or(0),
                meta["progress"]["events_interacted"].as_u64().unwrap_or(0),
                meta["progress"]["stuck"].as_u64().unwrap_or(0)
            )),
        ),
        (
            "Dialogue coverage",
            json!(format!(
                "{} of {} lines seen, {} in context",
                meta["coverage"]["dialogue_seen"],
                meta["coverage"]["dialogue_total"],
                meta["coverage"]["dialogue_in_context"].as_u64().unwrap_or(0)
            )),
        ),
    ] {
        let value = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        out.push_str(&format!("- **{label}:** {value}\n"));
    }
    let mut counts: BTreeMap<&str, (usize, u64)> = BTreeMap::new();
    for issue in issues {
        let entry = counts.entry(issue.kind.as_str()).or_default();
        entry.0 += 1;
        entry.1 += issue.count;
    }
    out.push_str("\n## Issues by kind\n\n| Kind | Issues | Sightings |\n|---|---:|---:|\n");
    for kind in KINDS {
        if let Some((issues, sightings)) = counts.get(kind) {
            out.push_str(&format!("| {kind} | {issues} | {sightings} |\n"));
        }
    }
    out.push_str("\n## Issues\n");
    for issue in issues {
        let cell = |text: &Option<String>| {
            text.as_deref()
                .map(|t| {
                    t.replace(['\n', '\r'], " ⏎ ")
                        .chars()
                        .take(160)
                        .collect::<String>()
                })
                .unwrap_or_else(|| "—".into())
        };
        out.push_str(&format!(
            "\n### {} · {} · {}\n\n- **Where:** {}{}\n- **Scene / window / draw:** {} / {} / {}\n- **Source:** {}{}\n- **Shown:** `{}`\n- **Source text:** `{}`\n- **Cache:** `{}`\n- **Fix:** {} — {}\n- **Fingerprint:** `{}` · seen {} time(s){}\n- **Repro:** `{}`\n",
            issue.id,
            issue.kind,
            issue.severity,
            if issue.location.is_empty() { "—" } else { &issue.location },
            issue.seen.context.as_deref().map(|c| format!(" ({c})")).unwrap_or_default(),
            issue.seen.scene.as_deref().unwrap_or("—"),
            issue.seen.window.as_deref().unwrap_or("—"),
            issue.seen.draw.as_deref().unwrap_or("—"),
            issue.source.route,
            if issue.source.extracted { " (extracted)" } else { "" },
            cell(&issue.text.shown),
            cell(&issue.text.source),
            cell(&issue.text.cache),
            issue.fix_route.component,
            issue.fix_route.test,
            issue.fingerprint,
            issue.count,
            issue.first_seen.as_deref().map(|at| format!(" · first {at}")).unwrap_or_default(),
            issue.repro.command,
        ));
    }
    out
}

#[cfg(test)]
mod tests;
