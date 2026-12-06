//! Which locations of the engine's static data files the player can see.
//!
//! Rows established by reading the JavaScript that ships with the games: an
//! event's
//! name is the label above it in the editor's map view; switch/variable names
//! are read only by the debug menu a player cannot open. MapInfos.json IS
//! translated — shipped plugins (minimaps, area labels) draw
//! `$dataMapInfos[id].name` on screen.

use crate::extract::Seg;

const EDITOR_PATHS: &[(&str, &[&[&str]])] = &[
    (
        "Map*.json",
        &[
            &["events", "#", "name"],
            &["events", "#", "pages", "#", "name"],
            &["#", "events", "#", "name"],
            &["#", "events", "#", "pages", "#", "name"],
        ],
    ),
    ("CommonEvents.json", &[&["#", "name"]]),
    ("Troops.json", &[&["#", "name"]]),
    ("System.json", &[&["switches", "#"], &["variables", "#"]]),
    ("Animations.json", &[&["#", "name"]]),
    ("Tilesets.json", &[&["#", "name"]]),
];

fn stemify(s: &str) -> &str {
    s.strip_suffix(".json")
        .or(s.strip_suffix(".js"))
        .unwrap_or(s)
}

fn glob_match(glob: &str, name: &str) -> bool {
    // Match stems against stems: the same refusal applies to MZ
    // (Map001.json) and MV (Map001.js). Globbing on "Map*.json" only would
    // leak MV maps, so both stems are matched deliberately.
    let name = stemify(name);
    match stemify(glob).split_once('*') {
        Some((pre, post)) => name.starts_with(pre) && name.ends_with(post),
        None => stemify(glob) == name,
    }
}

fn seg_matches(pattern: &str, seg: &Seg) -> bool {
    match (pattern, seg) {
        ("#", Seg::Idx(_)) => true,
        ("#", Seg::Key(k)) => !k.is_empty() && k.chars().all(|c| c.is_ascii_digit()),
        ("*", _) => true,
        (name, Seg::Key(k)) => name == k,
        _ => false,
    }
}

/// True when this location is author-facing: the engine never reads it.
pub fn is_editor(relfile: &str, path: &[Seg]) -> bool {
    EDITOR_PATHS.iter().any(|(glob, pats)| {
        glob_match(glob, relfile)
            && pats.iter().any(|pat| {
                pat.len() == path.len() && pat.iter().zip(path).all(|(p, s)| seg_matches(p, s))
            })
    })
}

/// Display fields read by TextManager and by Scene_Boot's document title
/// setup (MV 1.6 and MZ). Other System values are runtime or editor settings.
pub(super) fn system_display(file: &str, path: &[Seg]) -> Option<bool> {
    if stemify(file) != "System" {
        return None;
    }
    Some(match path {
        [Seg::Key(key)] => matches!(key.as_str(), "gameTitle" | "currencyUnit"),
        [Seg::Key(key), Seg::Idx(_)] => matches!(
            key.as_str(),
            "elements" | "skillTypes" | "weaponTypes" | "armorTypes" | "equipTypes"
        ),
        [Seg::Key(terms), Seg::Key(group), entry] if terms == "terms" => match entry {
            Seg::Idx(_) => matches!(group.as_str(), "basic" | "params" | "commands"),
            Seg::Key(_) => group == "messages",
            _ => false,
        },
        _ => false,
    })
}

/// The stock DataManager only names maps with a decimal ID (MV 1.6.1
/// and MZ, loadMapData). Other JSON files can hold plugin dispatch data.
pub(super) fn map_display(file: &str, path: &[Seg]) -> Option<bool> {
    let id = stemify(file).strip_prefix("Map")?;
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(matches!(path, [Seg::Key(key)] if key == "displayName"))
}

/// Subtrees that are proven by the shipped MV/MZ data schemas never to hold
/// display text, event command lists, or damage formulas. Skipping them in
/// `walk_any` avoids traversing millions of numeric tile IDs in `Map*.json`
/// `"data"` arrays and large animation/tileset tables.
pub(super) fn skip_subtree(file: &str, path: &[Seg]) -> bool {
    if map_display(file, &[]).is_some() {
        return matches!(
            path,
            [Seg::Key(key)] if matches!(key.as_str(), "data" | "encounterList")
        );
    }
    match stemify(file) {
        "Tilesets" => matches!(path, [Seg::Idx(_), Seg::Key(key)] if key == "flags"),
        "Animations" => {
            matches!(path, [Seg::Idx(_), Seg::Key(key)] if matches!(key.as_str(), "frames" | "timings"))
        }
        "System" => {
            matches!(path, [Seg::Key(key)] if matches!(key.as_str(), "switches" | "variables"))
        }
        _ => false,
    }
}

/// Shipped database fields read as display text by Game_Actor, Window_Base
/// and Window_BattleLog in MV/MZ. A recognized database never treats a
/// filename, ID or metadata value as prose just because it contains letters.
pub(super) fn database_display(file: &str, path: &[Seg]) -> Option<bool> {
    let fields: &[&str] = match stemify(file) {
        "Actors" => &["name", "nickname", "profile"],
        "Classes" | "Enemies" | "MapInfos" => &["name"],
        "Armors" | "Items" | "Weapons" => &["name", "description"],
        "Skills" => &["name", "description", "message1", "message2"],
        "States" => &["name", "message1", "message2", "message3", "message4"],
        "Animations" | "CommonEvents" | "Tilesets" | "Troops" => &[],
        _ => return None,
    };
    Some(matches!(path, [Seg::Idx(_), Seg::Key(key)] if fields.contains(&key.as_str())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Seg::{Idx, Key};

    #[test]
    fn shipped_database_has_explicit_display_fields() {
        let path = |name: &str| [Idx(1), Key(name.into())];
        for field in ["id", "characterName", "faceName", "battlerName", "note"] {
            assert_eq!(
                database_display("Actors.json", &path(field)),
                Some(false),
                "{field}"
            );
        }
        for field in ["name", "nickname", "profile"] {
            assert_eq!(
                database_display("Actors.json", &path(field)),
                Some(true),
                "{field}"
            );
        }
        assert_eq!(
            database_display("Animations.json", &path("effectName")),
            Some(false)
        );
        assert_eq!(
            database_display("Tilesets.json", &path("name")),
            Some(false)
        );
        assert_eq!(
            database_display("Skills.json", &path("message1")),
            Some(true)
        );
    }

    #[test]
    fn editor_paths_refused_map_names_translated() {
        let ev_name = vec![Key("events".into()), Idx(3), Key("name".into())];
        assert!(is_editor("Map004.json", &ev_name));
        let map_name = vec![Key("displayName".into())];
        assert!(!is_editor("Map004.json", &map_name));
        // MapInfos names ARE player-facing (minimap plugins draw them)
        assert!(!is_editor("MapInfos.json", &[Idx(1), Key("name".into())]));
        let sw = vec![Key("switches".into()), Key("7".into())];
        assert!(is_editor("System.json", &sw));
        let ce = vec![Idx(2), Key("name".into())];
        assert!(is_editor("CommonEvents.json", &ce));
        // an actor name is text
        assert!(!is_editor("Actors.json", &ce));
    }
}
