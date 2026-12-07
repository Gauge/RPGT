//! Only fixed classifications cross from the private observer feed into JSON.

use super::{Finished, GameRun};
use crate::cache::TranslationCache;
use crate::config::Settings;
use crate::detect::Game;
use crate::runner::explore::{read_draws_with, OverflowReport, ScreenFeed, Sighting};
use anyhow::{ensure, Result};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use unicode_script::{Script, UnicodeScript};

const KEYS: &[&str] = &[
    "v",
    "partial",
    "status",
    "context",
    "engine",
    "engine_version",
    "nw_version",
    "rpgmrt",
    "source",
    "target",
    "os",
    "maps",
    "events",
    "database_entries",
    "coverage_percent",
    "plugin_count",
    "misses",
    "plugins",
    "errors",
    "overflow",
    "route",
    "data_location",
    "command",
    "draw_site",
    "capture",
    "window",
    "frames",
    "method",
    "file",
    "plugin",
    "shape",
    "length",
    "script",
    "lines",
    "codes",
    "composed",
    "skeleton",
    "outcome",
    "count",
    "id",
    "size",
    "overrides",
    "features",
    "kind",
    "error_type",
    "template",
    "category",
    "monitor_available",
    "launch_mode",
    "isolation",
];

const TERMS: &[&str] = &[
    "MV",
    "MZ",
    "Linux",
    "Windows",
    "headless",
    "visible",
    "private-namespaces",
    "normal-play",
    "unknown",
    "untranslated",
    "partly translated",
    "translated but not substituted",
    "data",
    "plugin-parameter",
    "plugin-file",
    "script-built",
    "runtime-draw-only",
    "comment-tag",
    "csv",
    "variable",
    "bitmap",
    "canvas",
    "pixi-text",
    "bitmap-font",
    "dom",
    "offscreen",
    "window-title",
    "custom-window",
    "Map#.json events[].pages[].list[]",
    "Map#.json",
    "CommonEvents.json [].list[]",
    "Troops.json [].pages[].list[]",
    "System.json",
    "Actors.json",
    "Classes.json",
    "Items.json",
    "Weapons.json",
    "Armors.json",
    "Enemies.json",
    "Skills.json",
    "States.json",
    "MapInfos.json",
    "Animations.json",
    "Tilesets.json",
    "Map#.json events[].pages[].list[] params[].args.*",
    "database",
    "1",
    "2–4",
    "5–16",
    "17–64",
    "65+",
    "0",
    "1–10",
    "11–40",
    "41–120",
    "121+",
    "1–64 KiB",
    "65–256 KiB",
    "257 KiB–1 MiB",
    "1 MiB+",
    "CJK",
    "Latin",
    "Cyrillic",
    "Arabic",
    "Thai",
    "Devanagari",
    "Other",
    "Mixed",
    "text + number",
    "C",
    "N",
    "V",
    "I",
    "P",
    "G",
    "{",
    "}",
    "FS",
    "PX",
    "PY",
    "rpg_windows.js",
    "rpg_scenes.js",
    "rpg_objects.js",
    "rpg_core.js",
    "rpg_managers.js",
    "rmmz_windows.js",
    "rmmz_scenes.js",
    "rmmz_objects.js",
    "rmmz_core.js",
    "rmmz_managers.js",
    "completed",
    "game-budget",
    "stopped",
    "crashed",
    "engine-failed",
    "game-exited",
    "driver-timeout",
    "boot-timeout",
    "failed-to-start",
    "title-failed",
    "authored-map-blocked",
    "play-blocked",
    "froze",
    "incomplete",
    "crash",
    "engine-error",
    "popup",
    "resource",
    "console-error",
    "driver-error",
    "Error",
    "TypeError",
    "SyntaxError",
    "RangeError",
    "ReferenceError",
    "URIError",
    "EvalError",
    "alert",
    "confirm",
    "prompt",
    "beforeunload",
    "‹S›",
    "‹P›",
    "‹N›",
    "‹S› ‹N›",
    "‹S› ‹P›",
    "‹S› ‹N› ‹P›",
    "draws-text",
    "reads-csv",
    "reads-json",
    "plugin-commands",
    "comment-tags",
    "width_at_floor",
    "overflow_at_limits",
    "width",
    "line_capacity",
    "left_edge",
    "right_edge",
    "vertical_edge",
    "cell_overlap",
    "japanese",
    "chinese",
    "chinese-simplified",
    "chinese-traditional",
    "korean",
    "english",
    "spanish",
    "portuguese",
    "french",
    "german",
    "russian",
    "vietnamese",
    "indonesian",
    "thai",
];

pub(super) const WINDOWS: &[&str] = &[
    "Bitmap",
    "Window_Base",
    "Window_Selectable",
    "Window_Message",
    "Window_ChoiceList",
    "Window_Command",
    "Window_MenuCommand",
    "Window_MenuStatus",
    "Window_TitleCommand",
    "Window_Help",
    "Window_ItemList",
    "Window_ItemCategory",
    "Window_SkillList",
    "Window_SkillStatus",
    "Window_SkillType",
    "Window_EquipStatus",
    "Window_EquipCommand",
    "Window_EquipSlot",
    "Window_EquipItem",
    "Window_Status",
    "Window_StatusParams",
    "Window_StatusEquip",
    "Window_Options",
    "Window_SavefileList",
    "Window_ShopCommand",
    "Window_ShopBuy",
    "Window_ShopSell",
    "Window_ShopStatus",
    "Window_NameEdit",
    "Window_NameInput",
    "Window_BattleLog",
    "Window_BattleStatus",
    "Window_ActorCommand",
    "Window_PartyCommand",
    "Window_BattleEnemy",
    "Window_Gold",
    "Window_MapName",
    "Window_NumberInput",
    "Window_GameEnd",
    "Window_ScrollText",
];
pub(super) const METHODS: &[&str] = &[
    "drawText",
    "drawTextEx",
    "drawItem",
    "drawItemName",
    "drawActorName",
    "drawGauge",
    "processCharacter",
    "processNormalCharacter",
    "startMessage",
    "updateMessage",
    "refresh",
    "initialize",
    "update",
    "create",
    "start",
    "executeCommand",
    "pluginCommand",
    "command101",
    "command102",
    "command108",
    "command122",
    "command355",
    "command356",
    "command357",
    "catchException",
    "onError",
    "showNormalAnimation",
    "displayAction",
    "fillText",
    "strokeText",
];
const CAPTURES: &[&str] = &[
    "bitmap",
    "canvas",
    "pixi-text",
    "bitmap-font",
    "dom",
    "offscreen",
    "window-title",
];
const LANGUAGES: &[&str] = &[
    "japanese",
    "chinese",
    "chinese-simplified",
    "chinese-traditional",
    "korean",
    "english",
    "spanish",
    "portuguese",
    "french",
    "german",
    "russian",
    "vietnamese",
    "indonesian",
    "thai",
];

pub(super) static STACK: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?m)\bat\s+([\w.$]+).*?[/\\]([^/\\():\r\n]+\.js):\d+").unwrap()
});
static COMMAND: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\bcode (\d{3})\)").unwrap());
static CONTROL: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)\\(FS|PX|PY|[CNVIPG{}])(?:\[\d+\])?").unwrap());
pub(super) static SUPPORTED_COMMANDS: &[u64] = &[
    101, 102, 105, 108, 111, 117, 122, 320, 324, 325, 355, 356, 357, 401, 402, 405, 408, 655, 657,
];

pub(super) fn known<'a>(value: &str, choices: &'a [&'a str]) -> Option<&'a str> {
    choices.iter().copied().find(|choice| *choice == value)
}

fn bucket(value: u64) -> &'static str {
    match value {
        0 => "0",
        1 => "1",
        2..=4 => "2–4",
        5..=16 => "5–16",
        17..=64 => "17–64",
        _ => "65+",
    }
}

fn length(value: usize) -> &'static str {
    match value {
        0..=10 => "1–10",
        11..=40 => "11–40",
        41..=120 => "41–120",
        _ => "121+",
    }
}

fn language(raw: Option<&str>) -> Value {
    let Some(raw) = raw else { return Value::Null };
    let language = crate::lang::canonical_lang_key(raw);
    json!(known(&language, LANGUAGES).unwrap_or("unknown"))
}

fn version(raw: &Value) -> Option<Vec<u64>> {
    let version = raw
        .as_str()?
        .split('.')
        .map(|part| part.parse::<u64>())
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    ((2..=4).contains(&version.len()) && version.iter().all(|part| *part <= 999)).then_some(version)
}

pub(super) fn data_location(file: &str) -> &'static str {
    const FILES: &[&str] = &[
        "System.json",
        "Actors.json",
        "Classes.json",
        "Items.json",
        "Weapons.json",
        "Armors.json",
        "Enemies.json",
        "Skills.json",
        "States.json",
        "MapInfos.json",
        "Animations.json",
        "Tilesets.json",
    ];
    if file == "CommonEvents.json" {
        "CommonEvents.json [].list[]"
    } else if file == "Troops.json" {
        "Troops.json [].pages[].list[]"
    } else if file
        .strip_prefix("Map")
        .and_then(|s| s.strip_suffix(".json"))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|ch| ch.is_ascii_digit()))
    {
        "Map#.json"
    } else {
        known(file, FILES).unwrap_or("database")
    }
}

fn script(text: &str) -> &'static str {
    let mut scripts = text
        .chars()
        .filter(|ch| ch.is_alphabetic())
        .map(|ch| match ch.script() {
            Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul => "CJK",
            Script::Latin => "Latin",
            Script::Cyrillic => "Cyrillic",
            Script::Arabic => "Arabic",
            Script::Thai => "Thai",
            Script::Devanagari => "Devanagari",
            _ => "Other",
        });
    let first = scripts.next().unwrap_or("Other");
    if scripts.any(|script| script != first) {
        "Mixed"
    } else {
        first
    }
}

fn skeleton(text: &str) -> Option<String> {
    fn tokens(text: &str) -> impl Iterator<Item = &str> {
        text.split(' ').filter(|token| !token.is_empty())
    }
    let plain = CONTROL.replace_all(text, "");
    let mut parts = Vec::new();
    for ch in plain.chars().take(4096) {
        let part = match ch {
            ch if ch.is_alphabetic() => "‹T›",
            ch if ch.is_numeric() => "‹N›",
            '/' => "/",
            '%' => "%",
            '+' => "+",
            '-' => "-",
            ':' => ":",
            _ => "",
        };
        if !part.is_empty() && parts.last() != Some(&part) {
            parts.push(part);
        }
    }
    let shape = parts.into_iter().take(24).collect::<Vec<_>>().join(" ");
    (tokens(&shape).any(|t| t == "‹T›") && tokens(&shape).any(|t| t == "‹N›")).then_some(shape)
}

fn shape(text: &str) -> Value {
    let skeleton = skeleton(text);
    let codes: BTreeSet<_> = CONTROL
        .captures_iter(text)
        .map(|code| code[1].to_ascii_uppercase())
        .collect();
    json!({
        "length": length(text.chars().count()), "script": script(text),
        "lines": bucket(text.lines().count() as u64), "codes": codes,
        "composed": skeleton.as_ref().map(|_| "text + number"), "skeleton": skeleton,
    })
}

#[derive(Default)]
pub(super) struct Plugins {
    names: BTreeMap<String, usize>,
}

impl Plugins {
    fn id(&mut self, name: &str) -> Option<String> {
        if name.is_empty()
            || name.len() > 255
            || name.contains(['/', '\\', '\0'])
            || !name.ends_with(".js")
            || name.starts_with("RPGMrt")
        {
            return None;
        }
        let next = self.names.len() + 1;
        let n = self.names.entry(name.to_owned()).or_insert(next);
        Some(format!("custom-plugin-{n}"))
    }
}

pub(super) fn frame_file(file: &str) -> bool {
    matches!(
        file,
        "rpg_windows.js"
            | "rpg_scenes.js"
            | "rpg_objects.js"
            | "rpg_core.js"
            | "rpg_managers.js"
            | "rmmz_windows.js"
            | "rmmz_scenes.js"
            | "rmmz_objects.js"
            | "rmmz_core.js"
            | "rmmz_managers.js"
    )
}

pub(super) fn frames(stack: &str, plugins: Option<&mut Plugins>) -> Vec<Value> {
    let mut plugins = plugins;
    let mut matched = Vec::new();
    for frame in STACK.captures_iter(stack).take(12) {
        let file = &frame[2];
        let (class, function) = frame[1].rsplit_once('.').unwrap_or(("", &frame[1]));
        let record = if frame_file(file) {
            let Some(method) = known(function, METHODS) else {
                continue;
            };
            json!({ "file": file, "window": known(class, WINDOWS), "method": method })
        } else if let Some(id) = plugins.as_mut().and_then(|plugins| plugins.id(file)) {
            json!({ "plugin": id })
        } else {
            continue;
        };
        if !matched.contains(&record) {
            matched.push(record);
        }
    }
    matched
}

/// A `MapNNN.json` string cannot explain a line the run saw somewhere else.
///
/// A whole-line match with extracted data is otherwise only string equality.
/// The title screen of one baseline sample drew its own credits command and
/// matched a show-text parameter in another map's events, whose cached marker
/// then made the draw read as an injection miss: 7,466 sightings of work that
/// was never lost. Only the run's own place tells which of two identical
/// strings is the source, so a match is refused only where the sighting
/// contradicts it, never for want of a location.
pub(super) fn credible_data_match(file: &str, sighting: &Sighting) -> bool {
    let name = file.rsplit('/').next().unwrap_or(file);
    let Some(stem) = name
        .strip_prefix("Map")
        .and_then(|name| name.strip_suffix(".json"))
    else {
        // A string in a global file (terms, actors, a plugin) can be drawn
        // anywhere, so nothing about this sighting rules the match out.
        return true;
    };
    let Ok(map) = stem.parse::<u64>() else {
        return true;
    };
    let names_map = || {
        sighting
            .commands
            .iter()
            .any(|origin| origin.contains(&format!("Map{map:03}.json")))
    };
    match sighting.seen.first_map {
        Some(seen) => seen == map || names_map(),
        None => sighting.commands.is_empty() || names_map(),
    }
}

/// A visible line short enough to equal unrelated data by chance: up to two
/// words and twelve characters (a label, a name, a status word).
pub(crate) fn short_line(text: &str) -> bool {
    let text = text.trim();
    text.chars().count() <= 12 && text.split_whitespace().count() <= 2
}
/// A cached answer turns a whole-line match into a claim that the injector's
/// work was thrown away, which is the most serious thing the issue log can
/// say. Two findings from the sightings that survive the data-match check say
/// when it is not one, and in both the draw keeps its own row rather than
/// going quiet.
///
/// - A label this short equals unrelated data by chance. The same rule
///   applies to the not-extracted route; a message-log console that draws its
///   own `SAVE` and `LOAD` hints is not a show-choices parameter whose marker the
///   copy never got.
/// - The answer was itself drawn in this run. The field demonstrably reached
///   the screen, so the source text on screen somewhere else is another string
///   that reads the same — a title shown raw in a plugin's save screen next to
///   a window title that carries the answer, not a lost injection.
pub(super) fn cached_answer_claimed(answer: &str, text: &str, shown: &BTreeSet<String>) -> bool {
    short_line(text) || shown.contains(answer)
}

/// Words the MV and MZ core draws from its own code, per window class, with
/// the language the core writes them in. `Window_Options.booleanStatusText`
/// returns `'ON'` and `'OFF'` in every release of both engines, so a plugin
/// that leaves them alone is not a miss: the screen already reads in English.
/// A plugin that replaces them with another language is a miss, and reaches
/// the issue log with its own wording.
/// `Window_NameInput` draws `Page` and `OK` from the core's Latin pages, and
/// the backstop's engine terms draw the Japanese pages' commands the same way
/// (`textfit::engine_terms`).
const ENGINE_TERMS: &[(&str, &[&str], &str)] = &[
    ("Window_Options", &["ON", "OFF"], "English"),
    ("Window_NameInput", &["Page", "OK"], "English"),
];

/// True when a draw is an engine term that the target language already uses.
fn engine_term_is_answer(windows: &BTreeSet<String>, text: &str, target: &str) -> bool {
    ENGINE_TERMS.iter().any(|(class, words, language)| {
        windows.iter().any(|window| window == class)
            && words.contains(&text)
            && crate::lang::canonical_lang_key(language) == crate::lang::canonical_lang_key(target)
    })
}

/// True for a window whose words the core draws from its own code, so the
/// fix is a draw hook or an engine term and no extractor rule can reach it.
pub(super) fn engine_term_window(window: &str) -> bool {
    ENGINE_TERMS.iter().any(|(class, _, _)| *class == window)
}

pub(super) fn data_origin(origin: &str, fallback: Option<(&str, &'static str)>) -> Value {
    let (mut route, mut location) = fallback.unwrap_or(("runtime-draw-only", "database"));
    let command = COMMAND
        .captures(origin)
        .and_then(|c| c[1].parse::<u64>().ok())
        .filter(|c| SUPPORTED_COMMANDS.contains(c));
    if let Some((_, hint)) = origin.split_once("data/") {
        if let Some(file) = hint.split_whitespace().next() {
            route = match command {
                Some(108 | 408) => "comment-tag",
                Some(122) => "variable",
                Some(355 | 655) => "script-built",
                Some(356 | 357 | 657) => "plugin-parameter",
                _ => "data",
            };
            if origin.starts_with("comment-tag") {
                route = "comment-tag";
            }
            location = match (data_location(file), command) {
                ("Map#.json", Some(357)) => "Map#.json events[].pages[].list[] params[].args.*",
                ("Map#.json", Some(_)) => "Map#.json events[].pages[].list[]",
                (location, _) => location,
            };
        }
    }
    json!({
        "route": route, "data_location": (location != "database" || route == "data").then_some(location),
        "command": command,
    })
}

fn draw_site(sighting: &Sighting, plugins: &mut Plugins) -> Value {
    let window = sighting
        .windows
        .iter()
        .find_map(|window| known(window, WINDOWS))
        .or_else(|| (!sighting.windows.is_empty()).then_some("custom-window"));
    let mut trace = Vec::new();
    for item in sighting
        .stacks
        .iter()
        .flat_map(|stack| frames(stack, Some(plugins)))
    {
        if !trace.contains(&item) && trace.len() < 8 {
            trace.push(item);
        }
    }
    let plugin = sighting.plugins.iter().find_map(|name| {
        let name = if name.ends_with(".js") {
            name.clone()
        } else {
            format!("{name}.js")
        };
        plugins.id(&name)
    });
    let capture: BTreeSet<_> = sighting
        .routes
        .iter()
        .filter_map(|route| known(route, CAPTURES))
        .collect();
    let capture = if capture.is_empty() {
        BTreeSet::from(["bitmap"])
    } else {
        capture
    };
    json!({ "capture": capture, "window": window, "frames": trace, "plugin": plugin })
}

fn plugin_metadata(copy: &Path, game: &Game, plugins: &Plugins) -> Vec<Value> {
    let root = copy.join(&game.js_base).join("plugins");
    let mut entries: Vec<_> = plugins.names.iter().collect();
    entries.sort_by_key(|(_, id)| **id);
    entries.into_iter().map(|(name, id)| {
        let path = root.join(name);
        let content = fs::symlink_metadata(&path).ok().filter(|meta| meta.is_file() && meta.len() <= 8 * 1024 * 1024)
            .and_then(|_| fs::read_to_string(path).ok()).unwrap_or_default();
        let features: Vec<_> = [
            ("draws-text", content.contains("drawText") || content.contains("fillText")),
            ("reads-csv", content.contains(".csv")),
            ("reads-json", content.contains(".json") || content.contains("JSON.parse")),
            ("plugin-commands", content.contains("pluginCommand") || content.contains("registerCommand")),
            ("comment-tags", content.contains("command108") || content.contains("command408")),
        ].into_iter().filter_map(|(name, used)| used.then_some(name)).collect();
        let overrides: Vec<_> = METHODS.iter().copied().filter(|method| {
            WINDOWS.iter().any(|class| content.contains(&format!("{class}.prototype.{method} =")))
        }).collect();
        let size = match content.len() {
            0 => None,
            1..=65_536 => Some("1–64 KiB"),
            65_537..=262_144 => Some("65–256 KiB"),
            262_145..=1_048_576 => Some("257 KiB–1 MiB"),
            _ => Some("1 MiB+"),
        };
        json!({"id": format!("custom-plugin-{id}"), "size": size, "overrides": overrides, "features": features})
    }).collect()
}

fn incidents(events: &[Value], plugins: &mut Plugins) -> (usize, Vec<Value>) {
    let mut crashes = 0;
    let mut errors = BTreeMap::<String, u64>::new();
    for event in events {
        let kind = match event["kind"].as_str() {
            Some("crash") => {
                crashes += 1;
                "crash"
            }
            Some("alert" | "confirm" | "prompt" | "beforeunload") => "popup",
            Some("engine_error" | "error" | "node_exception" | "wine_error" | "wine_exception") => {
                "engine-error"
            }
            Some("resource") => "resource",
            Some("console_error") => "console-error",
            Some("explore-error") => "driver-error",
            _ => continue,
        };
        let message = event["message"].as_str().unwrap_or_default();
        let error_type = known(
            event["kind"].as_str().unwrap_or_default(),
            &["alert", "confirm", "prompt", "beforeunload"],
        )
        .or_else(|| {
            known(
                message.split([':', '\n']).next().unwrap_or_default(),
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
        let mut trace = frames(stack, Some(plugins));
        if let Some(file) = event["path"]
            .as_str()
            .and_then(|path| path.rsplit(['/', '\\']).next())
            .and_then(|name| name.split(':').next())
        {
            let frame = if frame_file(file) {
                Some(json!({"file": file, "window": null, "method": null}))
            } else {
                plugins.id(file).map(|id| json!({"plugin": id}))
            };
            if let Some(record) = frame {
                if !trace.contains(&record) {
                    trace.push(record);
                }
            }
        }
        let template = match (
            message.chars().any(|ch| ch.is_ascii_digit()),
            message.contains(['/', '\\']),
        ) {
            (true, true) => "‹S› ‹N› ‹P›",
            (true, false) => "‹S› ‹N›",
            (false, true) => "‹S› ‹P›",
            (false, false) => "‹S›",
        };
        let record = json!({ "kind": kind, "error_type": error_type, "template": template, "frames": trace });
        *errors.entry(record.to_string()).or_default() += 1;
    }
    (crashes, grouped(errors))
}

fn grouped(entries: BTreeMap<String, u64>) -> Vec<Value> {
    entries
        .into_iter()
        .map(|(record, count)| {
            let mut record: Value =
                serde_json::from_str(&record).expect("diagnostic keys were created from JSON");
            record["count"] = bucket(count).into();
            record
        })
        .collect()
}

fn game_size(game: &Game) -> (u64, u64, u64) {
    let (mut maps, mut events, mut entries) = (0, 0, 0);
    for relative in game.data_files() {
        let path = game.path.join(relative);
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Ok(data) = File::open(&path)
            .map(BufReader::new)
            .ok()
            .map(serde_json::from_reader::<_, Value>)
            .transpose()
        else {
            continue;
        };
        let Some(data) = data else { continue };
        if data_location(name) == "Map#.json" {
            maps += 1;
            events += populated(&data["events"]);
        } else if name != "MapInfos.json" {
            entries += populated(&data);
        }
    }
    (maps, events, entries)
}

fn populated(data: &Value) -> u64 {
    data.as_array().map_or(0, |rows| {
        rows.iter().filter(|value| !value.is_null()).count() as u64
    })
}

fn plugin_count(game: &Game) -> u64 {
    let file = game.path.join(&game.js_base).join("plugins.js");
    let Ok(body) = fs::read_to_string(file) else {
        return 0;
    };
    body.split_once('=')
        .and_then(|(_, body)| serde_json::from_str::<Value>(body.trim().trim_end_matches(';')).ok())
        .map_or(0, |data| populated(&data))
}

pub(super) fn scan_feed(feed: &Path, marker: bool) -> Result<Option<ScreenFeed>> {
    let metadata = match fs::symlink_metadata(feed) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file(),
        "The diagnostic monitor feed is not a regular file."
    );
    if metadata.len() == 0 {
        return Ok(None);
    }
    // Marker mode counts only overflow of marked text; source text that
    // overflows is the game's own layout.
    let file = File::open(feed)?;
    if feed.extension().is_some_and(|ext| ext == "gz") {
        let mut lines = BufReader::new(flate2::read::GzDecoder::new(file));
        if std::io::BufRead::fill_buf(&mut lines)?.is_empty() {
            return Ok(None);
        }
        read_draws_with(lines, marker, true).map(Some)
    } else {
        read_draws_with(BufReader::new(file), marker, true).map(Some)
    }
}

/// Where an extracted line came from.
pub(super) struct Extracted {
    pub route: (&'static str, &'static str),
    pub original: String,
    pub file: String,
    pub path: String,
}

/// One distinct line drawn during the run, with its verdict.
pub(super) struct Draw {
    pub text: String,
    pub sighting: Sighting,
    pub window_title: bool,
    /// The fixed classification of a miss, as the shareable report groups it.
    pub miss: Option<Value>,
}

/// What a run recorded, collected once for the report and the issue log.
pub(super) struct Collected<'a> {
    pub game: &'a Game,
    pub run: &'a GameRun,
    pub source: Option<String>,
    pub target: String,
    pub translated: bool,
    pub marker: bool,
    pub visible: bool,
    pub monitor_available: bool,
    pub draws: Vec<Draw>,
    pub complete: usize,
    pub judged: usize,
    pub overflow: OverflowReport,
    pub extracted: BTreeMap<String, Extracted>,
    pub cache: Option<TranslationCache>,
    pub plugins: Plugins,
    pub plugin_details: Vec<Value>,
    pub extraction: Vec<(String, String, String)>,
}

/// The inputs of one run, independent of the disposable copy.
pub(super) struct Inputs<'a> {
    pub game: &'a Game,
    /// The copy whose plugins were loaded (for plugin metadata).
    pub plugin_root: &'a Path,
    pub feed: &'a Path,
    pub cfg: &'a Settings,
    pub source: Option<String>,
    pub target: &'a str,
    pub translated: bool,
    pub marker: bool,
    /// The marker cache inside the disposable home, in marker mode.
    pub cache: Option<&'a Path>,
    pub visible: bool,
    pub run: &'a GameRun,
}

pub(super) fn collect<'a>(inputs: &Inputs<'a>) -> Result<Collected<'a>> {
    use crate::{flow, observe, scriptcheck};

    let Inputs {
        game,
        translated,
        marker,
        ..
    } = *inputs;
    let feed = scan_feed(inputs.feed, marker)?;
    let monitor_available = feed.is_some();
    let ScreenFeed {
        draws,
        overflow,
        titles,
        ..
    } = feed.unwrap_or_default();
    let assets = game.assets();
    let scan = flow::scan_cfg(inputs.cfg, game)?;
    let extracted = crate::extract::extract(game, scan.as_ref(), assets.as_ref())?;
    let source = inputs
        .source
        .clone()
        .or_else(|| scriptcheck::identify_source(&scriptcheck::source_sample(&extracted.unique)));
    let target = inputs.target.to_owned();
    let cache = match (translated, inputs.cache, source.as_deref()) {
        (true, Some(path), Some(source)) => {
            Some(TranslationCache::at(path.to_path_buf(), source, &target)?)
        }
        (true, None, Some(source)) => {
            Some(TranslationCache::for_game(&game.path, source, &target)?)
        }
        _ => None,
    };
    let mut routes = BTreeMap::new();
    let mut extraction = Vec::new();
    for (file, path, text) in &extracted.locations {
        let basename = file.rsplit('/').next().unwrap_or(file);
        let route = if basename == "plugins.js" {
            ("plugin-parameter", "database")
        } else if basename.ends_with(".csv") {
            ("csv", "database")
        } else if basename.ends_with(".js") {
            ("plugin-file", "database")
        } else {
            ("data", data_location(basename))
        };
        let location = crate::extract::format_location(path, None);
        extraction.push((file.clone(), location.clone(), text.clone()));
        for line in text.lines() {
            routes
                .entry(observe::sighting_key(line))
                .or_insert_with(|| Extracted {
                    route,
                    original: text.clone(),
                    file: file.clone(),
                    path: location.clone(),
                });
        }
    }
    for literal in &extracted.script_lits {
        let location = crate::extract::format_location(&literal.path, literal.command);
        extraction.push((
            literal.relfile.clone(),
            location.clone(),
            literal.value.clone(),
        ));
        for line in literal.value.lines() {
            routes
                .entry(observe::sighting_key(line))
                .or_insert_with(|| Extracted {
                    route: ("script-built", "database"),
                    original: literal.value.clone(),
                    file: literal.relfile.clone(),
                    path: location.clone(),
                });
        }
    }
    let mut plugins = Plugins::default();
    let (mut complete, mut judged) = (0, 0);
    // Every string the run showed, so a claim about one of them can be checked
    // against the answer turning up somewhere else in the same run.
    let mut shown: BTreeSet<String> = draws.keys().cloned().collect();
    let titles: Vec<(String, Sighting)> = titles
        .into_iter()
        .map(|title| (observe::sighting_key(&title), Sighting::window_title()))
        .collect();
    shown.extend(titles.iter().map(|(text, _)| text.clone()));
    let mut collected = Vec::new();
    for (text, sighting) in draws.into_iter().chain(titles) {
        let window_title = sighting.routes.contains("window-title");
        // The name-entry grid draws single glyphs to type with, not text.
        if sighting.windows.contains("Window_NameInput")
            && text.chars().filter(|ch| ch.is_alphabetic()).count() <= 1
        {
            continue;
        }
        // The core draws its own option switches in English, so a run into
        // English has nothing to look for: marker mode would flag a word that
        // is already the answer, in every game that leaves them alone.
        if engine_term_is_answer(&sighting.windows, &text, &target) {
            continue;
        }
        let extracted = routes
            .get(&text)
            .filter(|found| credible_data_match(&found.file, &sighting));
        let verdict = if marker {
            if window_title {
                if text.contains(super::marker::MARKER)
                    || observe::sighting_key(&game.title) != text
                {
                    "unknown"
                } else {
                    "untranslated"
                }
            } else {
                super::marker::verdict(&text)
            }
        } else if window_title && translated {
            let answer = cache.as_ref().and_then(|cache| cache.get(&game.title));
            if source.as_deref().is_some_and(|source| {
                observe::window_title_missed(&text, source, &target, &game.title, answer)
            }) {
                "untranslated"
            } else {
                "unknown"
            }
        } else if translated {
            source.as_deref().map_or("unknown", |source| {
                let verdict = scriptcheck::observed_completeness(&text, source, &target);
                if verdict == "unknown" && observe::runtime_source_language(&text, source, &target)
                {
                    "untranslated"
                } else {
                    verdict
                }
            })
        } else if (window_title && observe::sighting_key(&game.title) == text)
            || extracted.is_some()
            || source.as_deref().is_some_and(|source| {
                scriptcheck::benchmark_language_id(&text).is_some_and(|detected| {
                    flow::same_language(detected, source)
                        || (detected.starts_with("chinese")
                            && crate::lang::canonical_lang_key(source).starts_with("chinese"))
                })
            })
        {
            "untranslated"
        } else {
            "unknown"
        };
        let miss = match verdict {
            "complete" => {
                if !window_title {
                    complete += 1;
                    judged += 1;
                }
                None
            }
            "untranslated" | "partial" => {
                judged += usize::from(!window_title);
                let answer = extracted.and_then(|found| {
                    cache
                        .as_ref()
                        .and_then(|cache| cache.get(&found.original))
                        .filter(|answer| *answer != found.original)
                });
                // The answer alone does not prove this draw lost it.
                let claim = answer.filter(|answer| !cached_answer_claimed(answer, &text, &shown));
                let outcome = if verdict == "partial" {
                    "partly translated"
                } else if claim.is_some() {
                    "translated but not substituted"
                } else {
                    "untranslated"
                };
                let site = draw_site(&sighting, &mut plugins);
                let fallback = extracted
                    .filter(|_| claim.is_none())
                    .map(|extracted| extracted.route)
                    .or_else(|| {
                        let plugin_frame = site["frames"].as_array().is_some_and(|frames| {
                            frames.iter().any(|frame| frame["plugin"].is_string())
                        });
                        (site["plugin"].is_string() || plugin_frame)
                            .then_some(("plugin-file", "database"))
                    });
                let mut record = data_origin(
                    sighting.commands.iter().next().map_or("", String::as_str),
                    fallback,
                );
                record["outcome"] = outcome.into();
                record["shape"] = shape(&text);
                record["draw_site"] = site;
                Some(record)
            }
            _ => None,
        };
        collected.push(Draw {
            text,
            sighting,
            window_title,
            miss,
        });
    }
    let plugin_details = plugin_metadata(inputs.plugin_root, game, &plugins);
    Ok(Collected {
        game,
        run: inputs.run,
        source,
        target,
        translated,
        marker,
        visible: inputs.visible,
        monitor_available,
        draws: collected,
        complete,
        judged,
        overflow,
        extracted: routes,
        cache,
        plugins,
        plugin_details,
        extraction,
    })
}

/// The run's end status, as both outputs name it.
pub(super) fn status(collected: &Collected) -> &'static str {
    let run = collected.run;
    if run.status == "interrupted" || (collected.visible && run.status == "game-exited") {
        "stopped"
    } else if !collected.monitor_available && run.status == "completed" {
        "incomplete"
    } else {
        known(
            &run.status,
            &[
                "completed",
                "game-budget",
                "crashed",
                "engine-failed",
                "game-exited",
                "driver-timeout",
                "boot-timeout",
                super::FAILED_TO_START,
                "title-failed",
                "authored-map-blocked",
                "play-blocked",
                crate::runner::explore::FROZE,
            ],
        )
        .unwrap_or("incomplete")
    }
}

pub(super) const NOT_TRANSLATED: &str = "This game isn't translated yet, so drawn text is not counted as missed. Marker mode checks coverage without a translation (rpgt diagnose --mode marker).";

/// Real mode on a game with no translated copy: every line is source text.
pub(super) fn untranslated_real(collected: &Collected) -> bool {
    !collected.translated && !collected.marker
}

pub(super) fn ended_by_failure(status: &str) -> bool {
    matches!(status, "engine-failed" | "crashed")
}

pub(super) fn build(collected: &mut Collected, path: PathBuf) -> Result<(Value, Finished)> {
    let game = collected.game;
    let mut grouped_misses = BTreeMap::new();
    for draw in &collected.draws {
        if let Some(record) = &draw.miss {
            *grouped_misses.entry(record.to_string()).or_default() += 1;
        }
    }
    let (crashes, errors) = incidents(&collected.run.events, &mut collected.plugins);
    let runtime = collected
        .run
        .events
        .iter()
        .find(|event| event["kind"] == "explore-runtime")
        .map_or(&Value::Null, |event| &event["context"]);
    let status = status(collected);
    let partial = status != "completed";
    let (maps, events, entries) = game_size(game);
    let (complete, judged, translated) =
        (collected.complete, collected.judged, collected.translated);
    let overflow = &collected.overflow;
    let report = json!({
        "v": 1, "status": status, "partial": partial, "monitor_available": collected.monitor_available,
        "context": {
            "engine": game.engine.is_mv_mz().then_some(game.engine),
            "engine_version": version(&runtime["engine"]), "nw_version": version(&runtime["nw"]),
            "rpgmrt": crate::version(), "source": language(collected.source.as_deref()),
            "target": language(translated.then_some(collected.target.as_str())),
            "os": if cfg!(target_os = "linux") { "Linux" } else { "Windows" },
            "launch_mode": if collected.visible { "visible" } else { "headless" },
            "isolation": if cfg!(target_os = "linux") { "private-namespaces" } else { "normal-play" },
            "maps": bucket(maps), "events": bucket(events), "database_entries": bucket(entries),
            "coverage_percent": (translated && judged > 0).then(|| (100 * complete + judged / 2) / judged),
            "plugin_count": bucket(plugin_count(game)),
        },
        "misses": grouped(grouped_misses), "plugins": collected.plugin_details, "errors": errors,
        "overflow": overflow.by_category.iter().map(|(name, count)| json!({
            "category": name, "count": bucket(*count),
        })).collect::<Vec<_>>(),
    });
    // A run that the engine ended counts as a crash, so the counts agree
    // with the reason line.
    let crashes = if crashes == 0 && ended_by_failure(status) {
        1
    } else {
        crashes
    };
    let mut reasons = super::explain::reasons(status, &collected.run.events);
    let missed = if untranslated_real(collected) {
        reasons.insert(0, NOT_TRANSLATED.into());
        0
    } else {
        report["misses"].as_array().map_or(0, Vec::len)
    };
    Ok((
        report,
        Finished {
            path,
            crashes,
            missed,
            overflow: overflow.count,
            partial,
            status: status.to_owned(),
            detail: collected.run.detail.clone(),
            reasons,
            reached: super::explain::reached(&collected.run.events),
        },
    ))
}

/// Gate both generated reports and the canary fixture against the same schema.
pub(super) fn validate(report: &Value) -> Result<()> {
    fn walk(value: &Value, field: &str) -> Result<()> {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    ensure!(
                        KEYS.contains(&key.as_str()),
                        "Unknown diagnostic report field"
                    );
                    walk(value, key)?;
                }
            }
            Value::Array(values) => {
                for value in values {
                    walk(value, field)?;
                }
            }
            Value::String(value) => {
                let allowed = match field {
                    "rpgmrt" => value == crate::version(),
                    "skeleton" => {
                        value.split(' ').count() <= 24
                            && value.split(' ').all(|token| {
                                ["‹T›", "‹N›", "/", "%", "+", "-", ":"].contains(&token)
                            })
                    }
                    "plugin" | "id" => value
                        .strip_prefix("custom-plugin-")
                        .and_then(|id| id.parse::<u32>().ok().map(|number| (id, number)))
                        .is_some_and(|(id, number)| number > 0 && id == number.to_string()),
                    "capture" => CAPTURES.contains(&value.as_str()),
                    "source" | "target" => {
                        value == "unknown" || LANGUAGES.contains(&value.as_str())
                    }
                    _ => {
                        TERMS.contains(&value.as_str())
                            || WINDOWS.contains(&value.as_str())
                            || METHODS.contains(&value.as_str())
                    }
                };
                ensure!(allowed, "A diagnostic string has no allowed classification");
            }
            Value::Number(value) => {
                let number = value.as_u64().unwrap_or(u64::MAX);
                let allowed = match field {
                    "v" => number == 1,
                    "coverage_percent" => number <= 100,
                    "command" => SUPPORTED_COMMANDS.contains(&number),
                    "engine_version" | "nw_version" => number <= 999,
                    _ => false,
                };
                ensure!(
                    allowed,
                    "The diagnostic report contains an unapproved numeric field"
                );
            }
            Value::Bool(_) => ensure!(
                matches!(field, "partial" | "monitor_available"),
                "Unexpected diagnostic boolean"
            ),
            Value::Null => {}
        }
        Ok(())
    }
    ensure!(
        report["v"] == 1
            && report["context"].is_object()
            && ["misses", "plugins", "errors", "overflow"]
                .iter()
                .all(|key| report[*key].is_array()),
        "Invalid diagnostic report envelope"
    );
    walk(report, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_only_proves_a_lost_injection_once_per_line() {
        let drawn = BTreeSet::from(["⟦EN⟧MCBALPNPCIMO".to_owned(), "Save".to_owned()]);
        // A message-log console draws its own hints, and a show-choices
        // parameter happens to read the same: a label this short is not proof
        // that the injector's work was thrown away.
        assert!(cached_answer_claimed("⟦EN⟧MCBALPNPCIMO", "SAVE", &drawn));
        // A save screen drew the title raw while the window title beside it
        // carried the answer: the field reached the screen, so this draw is a
        // different string that reads the same.
        assert!(cached_answer_claimed(
            "⟦EN⟧MCBALPNPCIMO",
            "The long road home",
            &drawn
        ));
        // A line of its own, whose answer the run never showed, is the claim
        // the mechanism exists for.
        assert!(!cached_answer_claimed(
            "⟦EN⟧QKQKDLPNDLGE",
            "The lantern is lit tonight",
            &BTreeSet::from(["The lantern is lit".to_owned()])
        ));
    }

    #[test]
    fn a_map_string_explains_only_a_draw_seen_on_that_map() {
        // One baseline sample drew its own credits command on the title
        // screen and matched a show-text parameter in map 15's events, whose
        // cached marker turned the coincidence into an injection miss.
        let mut title = Sighting::default();
        title.seen.first_map = Some(12);
        assert!(!credible_data_match("data/Map015.json", &title));
        // The same word seen where that map runs is the string itself.
        let mut on_map = Sighting::default();
        on_map.seen.first_map = Some(15);
        assert!(credible_data_match("data/Map015.json", &on_map));
        // An interpreter origin naming the map settles it against the scene.
        let mut named = Sighting::default();
        named.seen.first_map = Some(12);
        named
            .commands
            .insert("Map015.json · events[1].pages[0].list[2]".into());
        assert!(credible_data_match("data/Map015.json", &named));
        // A sighting with no place at all is not a contradiction, and a
        // string in a global file can be drawn anywhere.
        assert!(credible_data_match("Map015.json", &Sighting::default()));
        assert!(credible_data_match("data/System.json", &title));
    }

    #[test]
    fn the_core_option_switch_words_are_a_miss_only_for_another_target() {
        let options = BTreeSet::from(["Window_Options".to_owned()]);
        // MV and MZ draw these in English, so a run into English already has
        // the answer on screen; a run into Spanish does not.
        assert!(engine_term_is_answer(&options, "OFF", "English"));
        assert!(!engine_term_is_answer(&options, "OFF", "Spanish"));
        // A plugin's own wording is not a core term, and neither is this word
        // in a window that does not draw it.
        assert!(!engine_term_is_answer(&options, "KAPALI", "English"));
        let menu = BTreeSet::from(["Window_MenuCommand".to_owned()]);
        assert!(!engine_term_is_answer(&menu, "OFF", "English"));
    }

    #[test]
    fn the_name_entry_commands_are_the_answer_into_english() {
        let names = BTreeSet::from(["Window_NameInput".to_owned()]);
        assert!(engine_term_is_answer(&names, "Page", "English"));
        assert!(engine_term_is_answer(&names, "OK", "English"));
        // The Japanese pages' own words are still a miss until drawn.
        assert!(!engine_term_is_answer(&names, "決定", "English"));
        assert!(!engine_term_is_answer(&names, "OK", "Spanish"));
    }

    #[test]
    fn tier_one_fixture_contains_no_four_character_game_canary() {
        let canaries = [
            "Q8v4X3s2K9",
            "W7z5J1f9Y2",
            "H4k2V8x3Q7",
            "D6q8Z2w3X5",
            "N3x9P4v8Z6",
            "T7q4H5z8F2",
            "V5p3Q6y7K4",
            "J8q5B3z2X7",
            "P8g2W6v9F3",
            "G5r9X2k4Q6",
        ];
        let directory = crate::platform::tests::TestDir::new();
        let original = directory.0.join(canaries[0]);
        let copy = directory.0.join("trial");
        for folder in ["data", "js/plugins", "img", "dialogue"] {
            fs::create_dir_all(original.join(folder)).unwrap();
            fs::create_dir_all(copy.join(folder)).unwrap();
        }
        let write_json = |path: &str, body: Value| {
            fs::write(original.join(path), serde_json::to_vec(&body).unwrap()).unwrap();
        };
        write_json("data/System.json", json!({"gameTitle": canaries[1]}));
        write_json(
            "data/Items.json",
            json!([null, {"id": 1, "name": canaries[2], "description": canaries[3]}]),
        );
        write_json(
            "data/Map008.json",
            json!({"events": [null, {"pages": [{"list": [
                {"code": 108, "parameters": [canaries[4]]},
                {"code": 401, "parameters": [canaries[5]]},
            ]}]}]}),
        );
        let name = format!("{}.js", canaries[6]);
        fs::write(
            original.join("js/plugins.js"),
            format!(
                "var $plugins = {};",
                json!([
                    {"name": canaries[6], "status": true, "parameters": {"caption": canaries[7]}}
                ])
            ),
        )
        .unwrap();
        fs::write(
            copy.join("js/plugins").join(&name),
            format!(
                "/* {} */ Window_Base.prototype.drawText = function() {{}};",
                canaries[4]
            ),
        )
        .unwrap();
        fs::write(original.join("dialogue/table.csv"), canaries[8]).unwrap();
        fs::write(
            original.join("img").join(format!("{}.png", canaries[9])),
            [],
        )
        .unwrap();
        let visible: Vec<_> = canaries
            .iter()
            .map(|text| {
                json!({
                    "t": text, "cls": canaries[7], "plugin": canaries[6], "route": "canvas",
                    "w": {"map": 8, "event": 4, "page": 2, "cmd": 7, "code": 401},
                })
            })
            .collect();
        let stack = format!("at Window_Base.drawText (/js/rpg_windows.js:25:2)\n at {}.call (/js/plugins/{name}:26:4)", canaries[7]);
        let sites: Vec<_> = canaries
            .iter()
            .map(|text| json!({"t": text, "stack": stack}))
            .collect();
        fs::write(
            crate::game_store::copy_path(copy.as_ref(), crate::observe::FEED_FILE),
            json!({
                "v": 3, "visible": visible, "sites": sites,
                "window_title": {"t": canaries[1], "route": "window-title"},
                "overflow": [{
                    "t": canaries[2], "window": canaries[7], "count": 2, "overflow": {"width": 20},
                }]
            })
            .to_string()
                + "\n",
        )
        .unwrap();
        let path = directory.0.join("report.json");
        let game = Game {
            path: original.clone(),
            engine: crate::engine::EngineKind::Mv,
            exe: None,
            title: canaries[1].into(),
            js_base: "js".into(),
            data_base: "data".into(),
        };
        let run = GameRun {
            detail: Vec::new(),
            status: "crashed".into(),
            events: vec![
                json!({"kind": "error", "message": format!("TypeError: '{}'", canaries[9]),
                    "path": original.join(name), "context": {"stack": stack}}),
                json!({"kind": "alert", "message": canaries[8]}),
                json!({"kind": "crash", "message": canaries[9]}),
            ],
        };
        let feed = crate::game_store::copy_path(copy.as_ref(), crate::observe::FEED_FILE);
        let cfg = Settings::default();
        let mut collected = collect(&Inputs {
            game: &game,
            plugin_root: &copy,
            feed: &feed,
            cfg: &cfg,
            source: Some("English".into()),
            target: "French",
            translated: false,
            marker: false,
            cache: None,
            visible: false,
            run: &run,
        })
        .unwrap();
        let (report, result) = build(&mut collected, path.clone()).unwrap();
        validate(&report).unwrap();
        fs::write(&path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
        let output = fs::read(&path).unwrap();
        for canary in canaries {
            for piece in canary.as_bytes().windows(4) {
                assert!(!output.windows(4).any(|window| window == piece));
            }
        }
        assert_eq!(result.crashes, 1);
        assert_eq!(result.overflow, 2);
        // The shareable report still classifies what was drawn, but an
        // untranslated real-mode run does not present it as missed text.
        assert!(!report["misses"].as_array().unwrap().is_empty());
        assert_eq!(result.missed, 0);
        assert_eq!(result.reasons[0], NOT_TRANSLATED);
        assert!(result.partial);
        assert_eq!(report["overflow"][0]["category"], "width");
        assert_eq!(report["misses"][0]["draw_site"]["capture"][0], "canvas");
        assert!(report["misses"]
            .as_array()
            .unwrap()
            .iter()
            .any(|miss| { miss["draw_site"]["capture"] == json!(["window-title"]) }));
        assert_eq!(report["errors"].as_array().unwrap().len(), 3);
        let mut unsafe_report = report.clone();
        unsafe_report["misses"][0]["draw_site"]["plugin"] = canaries[6].into();
        assert!(validate(&unsafe_report).is_err());
        unsafe_report["misses"][0]["draw_site"]["plugin"] = "custom-plugin-01".into();
        assert!(validate(&unsafe_report).is_err());
        unsafe_report["misses"][0]["draw_site"]["plugin"] = "custom-plugin-1".into();
        unsafe_report["misses"][0]["shape"]["skeleton"] = format!("‹T› {}", canaries[2]).into();
        assert!(validate(&unsafe_report).is_err());
    }
}
