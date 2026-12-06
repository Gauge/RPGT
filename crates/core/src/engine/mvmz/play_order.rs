//! A rough play order for RPG Maker data files, so translation reaches what a
//! player sees first before what they see later.
//!
//! Deliberately simple: database and menus, then common events, then maps in
//! breadth-first order from the start map along Transfer Player commands with
//! a direct map ID, then every other map by ID. Variable transfers, plugin
//! commands and scripts are not followed. Anything missing or unreadable
//! returns `None`, and the caller keeps its existing order.

use super::data::{load_data_value_shared, SharedValue};
use crate::detect::Game;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::Path;

/// Event command code for Transfer Player.
const TRANSFER_PLAYER: u64 = 201;

/// A sortable play-order rank: smaller is earlier.
pub(crate) type Rank = (u8, usize);

/// The ranks of the game's data files, or `None` to keep today's order.
pub(crate) struct PlayOrder {
    reached: HashMap<usize, usize>,
}

impl PlayOrder {
    pub(crate) fn load(game: &Game) -> Option<Self> {
        let ace = game.engine == crate::engine::EngineKind::VxAce;
        if !game.engine.is_mv_mz() && !ace {
            return None;
        }
        let data = game.path.join(&game.data_base);
        let ace_files = ace.then(|| crate::engine::vxace::data_names_shared(&game.path));
        let exists = |stem: &str| match ace_files.as_ref() {
            Some(files) => files
                .iter()
                .any(|file| file.eq_ignore_ascii_case(&format!("{stem}.rvdata2"))),
            None => exists(&data, stem),
        };
        let read = |stem: &str| {
            if ace {
                crate::engine::vxace::json_at_shared(&data.join(format!("{stem}.rvdata2")))
                    .ok()
                    .map(SharedValue::Foreign)
            } else {
                read(&data, stem)
            }
        };
        let system = read("System")?;
        let start_key = if ace { "start_map_id" } else { "startMapId" };
        let start = usize::try_from(system.get(start_key)?.as_u64()?).ok()?;
        let mut reached = HashMap::new();
        let mut queue = VecDeque::from([start]);
        while let Some(id) = queue.pop_front() {
            if reached.contains_key(&id) {
                continue;
            }
            let name = format!("Map{id:03}");
            let map = match read(&name) {
                Some(map) => map,
                // The start map must exist; a dangling transfer target is skipped.
                None if id == start => return None,
                None if exists(&name) => return None,
                None => continue,
            };
            reached.insert(id, reached.len());
            let mut targets = Vec::new();
            transfers(&map, &mut targets);
            queue.extend(targets.into_iter().filter(|t| !reached.contains_key(t)));
        }
        Some(Self { reached })
    }

    /// The rank of a data file name as the scanner records it (`Map003.json`).
    pub(crate) fn rank(&self, file: &str) -> Rank {
        let stem = Path::new(file)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(file);
        if stem == "CommonEvents" {
            return (1, 0);
        }
        match stem
            .strip_prefix("Map")
            .and_then(|id| id.parse::<usize>().ok())
        {
            Some(id) => match self.reached.get(&id) {
                Some(step) => (2, *step),
                None => (3, id),
            },
            // Database, system terms, menus and plugin text are on screen first.
            None => (0, 0),
        }
    }
}

/// A map's direct-ID Transfer Player targets, first appearance first. An
/// unreadable or missing map has none.
pub(crate) fn neighbours(game: &Game, id: usize) -> Vec<usize> {
    let data = game.path.join(&game.data_base);
    let stem = format!("Map{id:03}");
    let map = if game.engine == crate::engine::EngineKind::VxAce {
        crate::engine::vxace::json_at_shared(&data.join(format!("{stem}.rvdata2")))
            .ok()
            .map(SharedValue::Foreign)
    } else {
        read(&data, &stem)
    };
    let Some(map) = map else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    transfers(&map, &mut targets);
    let mut seen = std::collections::HashSet::new();
    targets.retain(|target| seen.insert(*target));
    targets
}

/// A map's display name, with the editor name as a fallback.
pub(crate) fn map_place(game: &Game, id: usize) -> Option<String> {
    let data = game.path.join(&game.data_base);
    let ace = game.engine == crate::engine::EngineKind::VxAce;
    let read = |stem: &str| {
        if ace {
            crate::engine::vxace::json_at_shared(&data.join(format!("{stem}.rvdata2")))
                .ok()
                .map(SharedValue::Foreign)
        } else {
            read(&data, stem)
        }
    };
    let display = if ace { "display_name" } else { "displayName" };
    read(&format!("Map{id:03}"))
        .and_then(|map| place_name(map.get(display)?))
        .or_else(|| {
            let infos = read("MapInfos")?;
            let info = if ace {
                infos.get(id.to_string())?
            } else {
                infos.get(id)?
            };
            place_name(info.get("name")?)
        })
}

fn place_name(value: &Value) -> Option<String> {
    let name = value.as_str()?;
    (!name.trim().is_empty()).then(|| name.to_owned())
}

fn exists(data: &Path, stem: &str) -> bool {
    data.join(format!("{stem}.json")).exists() || data.join(format!("{stem}.js")).exists()
}

fn read(data: &Path, stem: &str) -> Option<SharedValue> {
    let json = data.join(format!("{stem}.json"));
    let path = if json.exists() {
        json
    } else {
        data.join(format!("{stem}.js"))
    };
    load_data_value_shared(&path).ok()
}

/// Direct-ID Transfer Player targets in event, page and command order.
fn transfers(map: &Value, out: &mut Vec<usize>) {
    let events = map.get("events");
    // Ace stores its map events in a Ruby hash, MV and MZ in an array.
    let ordered = events
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .chain(
            events
                .and_then(Value::as_object)
                .into_iter()
                .flat_map(serde_json::Map::values),
        );
    for page in ordered
        .filter_map(|event| event.get("pages")?.as_array())
        .flatten()
    {
        for command in page
            .get("list")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if command.get("code").and_then(Value::as_u64) != Some(TRANSFER_PLAYER) {
                continue;
            }
            let params = command.get("parameters").and_then(Value::as_array);
            let direct = params.and_then(|p| p.first()).and_then(Value::as_u64) == Some(0);
            if let Some(id) = params
                .filter(|_| direct)
                .and_then(|p| p.get(1))
                .and_then(Value::as_u64)
                .and_then(|id| usize::try_from(id).ok())
            {
                out.push(id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn transfer(id: u64) -> Value {
        json!({"code": TRANSFER_PLAYER, "parameters": [0, id, 1, 1, 2, 0]})
    }

    fn map(commands: Vec<Value>) -> Value {
        json!({"events": [null, {"pages": [{"list": commands}]}]})
    }

    fn game(name: &str, files: &[(&str, Value)]) -> Game {
        let root =
            std::env::temp_dir().join(format!("rpgt-play-order-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("data")).unwrap();
        for (file, value) in files {
            fs::write(root.join("data").join(file), value.to_string()).unwrap();
        }
        Game {
            path: root,
            engine: crate::engine::EngineKind::Mz,
            exe: None,
            title: name.into(),
            js_base: "js".into(),
            data_base: "data".into(),
        }
    }

    /// Start on map 3; 3 -> 5 and 2; 5 -> 3 (a cycle) and a variable
    /// transfer to 4; 2 -> 9 (missing). Map 4 and map 1 are unreached.
    fn fixture(name: &str, with_system: bool) -> Game {
        let mut files = vec![
            ("Map001.json", map(vec![])),
            ("Map002.json", map(vec![transfer(9)])),
            ("Map003.json", map(vec![transfer(5), transfer(2)])),
            ("Map004.json", map(vec![])),
            (
                "Map005.json",
                map(vec![
                    transfer(3),
                    json!({"code": TRANSFER_PLAYER, "parameters": [1, 4, 1, 1, 2, 0]}),
                ]),
            ),
            ("CommonEvents.json", json!([null])),
        ];
        if with_system {
            files.push(("System.json", json!({"startMapId": 3})));
        }
        game(name, &files)
    }

    fn sorted(order: &PlayOrder) -> Vec<&'static str> {
        let mut files = vec![
            "Map005.json",
            "Map001.json",
            "CommonEvents.json",
            "Map004.json",
            "Map003.json",
            "Actors.json",
            "Map002.json",
            "System.json",
        ];
        files.sort_by_key(|f| order.rank(f));
        files
    }

    #[test]
    fn follows_direct_transfers_breadth_first_then_unreached_maps_by_id() {
        let g = fixture("order", true);
        let order = PlayOrder::load(&g).expect("play order");
        assert_eq!(
            sorted(&order),
            [
                "Actors.json",
                "System.json",
                "CommonEvents.json",
                "Map003.json",
                "Map005.json",
                "Map002.json",
                "Map001.json",
                "Map004.json",
            ]
        );
        assert_eq!(neighbours(&g, 3), [5, 2]);
        assert_eq!(
            neighbours(&g, 5),
            [3],
            "variable transfers are not followed"
        );
        assert!(neighbours(&g, 8).is_empty(), "missing map");
        // Deterministic: a second load ranks every file the same way.
        let again = PlayOrder::load(&g).unwrap();
        assert_eq!(sorted(&order), sorted(&again));
        fs::remove_dir_all(&g.path).unwrap();
    }

    #[test]
    fn missing_or_unreadable_inputs_keep_todays_order() {
        let g = fixture("no-system", false);
        assert!(PlayOrder::load(&g).is_none());
        fs::write(g.path.join("data/System.json"), "{not json").unwrap();
        assert!(PlayOrder::load(&g).is_none());
        fs::write(g.path.join("data/System.json"), r#"{"title": "x"}"#).unwrap();
        assert!(PlayOrder::load(&g).is_none());
        fs::write(g.path.join("data/System.json"), r#"{"startMapId": 8}"#).unwrap();
        assert!(PlayOrder::load(&g).is_none(), "missing start map");
        fs::write(g.path.join("data/System.json"), r#"{"startMapId": 3}"#).unwrap();
        fs::write(g.path.join("data/Map005.json"), "[broken").unwrap();
        assert!(PlayOrder::load(&g).is_none(), "unreadable reached map");
        fs::remove_dir_all(&g.path).unwrap();

        let mut other = fixture("other-engine", true);
        other.engine = crate::engine::EngineKind::Unknown;
        assert!(PlayOrder::load(&other).is_none());
        fs::remove_dir_all(&other.path).unwrap();
    }
}
