//! Name the engine of a folder RPGT cannot translate.
//!
//! Only file and folder *names* are read, never contents, and the walk is
//! bounded in depth and in entries, so a large non-game folder (a music
//! collection, a tool) costs a few directory reads at most. The label is for
//! the person reading the list; nothing else depends on it.

use crate::engine::EngineKind;
use std::path::Path;

/// How deep below the folder names are read. Unreal keeps its `.utoc`
/// archives in `<Project>/Content/Paks/`, four levels down.
const MAX_DEPTH: usize = 4;
/// Entries read in total before the walk gives up on finding more.
const MAX_ENTRIES: usize = 4000;

/// One name seen in the walk, lower-cased, with its depth (1 = directly in
/// the folder).
struct Seen {
    name: String,
    depth: usize,
    dir: bool,
}

fn walk(root: &Path) -> Vec<Seen> {
    let mut seen = Vec::new();
    let mut queue = std::collections::VecDeque::from([(root.to_path_buf(), 0)]);
    while let Some((dir, depth)) = queue.pop_front() {
        if depth == MAX_DEPTH {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if seen.len() >= MAX_ENTRIES {
                return seen;
            }
            // `file_type` does not follow links, so a link cannot lead the
            // walk out of the folder.
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if kind.is_dir() {
                queue.push_back((entry.path(), depth + 1));
            }
            seen.push(Seen {
                name,
                depth: depth + 1,
                dir: kind.is_dir(),
            });
        }
    }
    seen
}

/// The engine a folder's names point to, as the list shows it.
pub(crate) fn engine_of(root: &Path) -> Option<EngineKind> {
    engine_of_seen(&walk(root))
}

fn engine_of_seen(seen: &[Seen]) -> Option<EngineKind> {
    let file = |test: &dyn Fn(&str) -> bool| seen.iter().any(|s| !s.dir && test(&s.name));
    let dir = |test: &dyn Fn(&str) -> bool| seen.iter().any(|s| s.dir && test(&s.name));
    let ext = |e: &str| {
        let suffix = format!(".{e}");
        file(&|name| name.ends_with(&suffix))
    };
    let top_dir =
        |test: &dyn Fn(&str) -> bool| seen.iter().any(|s| s.dir && s.depth == 1 && test(&s.name));
    if file(&|name| name == "unityplayer.dll" || name == "unityplayer.so")
        || top_dir(&|name| name.ends_with("_data"))
    {
        Some(EngineKind::Unity)
    } else if ext("ucas") || ext("utoc") {
        Some(EngineKind::Unreal)
    } else if ext("pck") {
        Some(EngineKind::Godot)
    } else if dir(&|name| name == "renpy") || ext("rpa") {
        Some(EngineKind::RenPy)
    } else if dir(&|name| name == "tyrano") || file(&|name| name.starts_with("tyrano")) {
        Some(EngineKind::TyranoBuilder)
    } else if ext("xp3") {
        Some(EngineKind::Kirikiri)
    } else if ext("wolf") {
        Some(EngineKind::WolfRpg)
    } else if file(&|name| name == "data.win") {
        Some(EngineKind::GameMaker)
    } else if file(&|name| name == "nw.dll" || name == "libnw.so" || name == "package.nw")
        || seen
            .iter()
            .any(|s| !s.dir && s.depth == 1 && s.name == "index.html")
    {
        // Reached only when no RPG Maker layout was found: an NW.js
        // application whose game files are packed or not RPG Maker's.
        Some(EngineKind::Html5)
    } else {
        None
    }
}

/// Whether the folder holds something a player would start.
fn has_executable_seen(seen: &[Seen]) -> bool {
    seen.iter().any(|s| {
        s.depth <= 2
            && if s.dir {
                s.name.ends_with(".app")
            } else {
                [".exe", ".x86_64", ".x86"]
                    .iter()
                    .any(|ext| s.name.ends_with(ext))
            }
    })
}

/// "Unity — not supported", or "Not a game" for a folder with no engine
/// markers and nothing to start.
pub(crate) fn label(root: &Path) -> (EngineKind, String) {
    let seen = walk(root);
    match engine_of_seen(&seen) {
        Some(EngineKind::Unity) => (
            EngineKind::Unity,
            crate::engine::unity::refusal(root).unwrap_or_else(|| "Unity — not supported".into()),
        ),
        Some(engine) => (engine, format!("{engine} — not supported")),
        None if has_executable_seen(&seen) => {
            (EngineKind::Unknown, "Unknown engine — not supported".into())
        }
        None => (EngineKind::Unknown, "Not a game".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(tag: &str, files: &[&str]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("rpgt-engine-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for file in files {
            let path = root.join(file);
            if let Some(dir) = file.strip_suffix('/') {
                std::fs::create_dir_all(root.join(dir)).unwrap();
            } else {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, "").unwrap();
            }
        }
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn check(tag: &str, files: &[&str], expected: &str) {
        let root = folder(tag, files);
        assert_eq!(label(&root).1, expected, "{tag}");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn unity_by_player_library() {
        check(
            "unity-dll",
            &["Game.exe", "UnityPlayer.dll"],
            "Unity — not supported",
        );
    }

    #[test]
    fn unity_by_data_folder() {
        check(
            "unity-data",
            &["Game.exe", "Game_Data/"],
            "Unity — not supported",
        );
    }

    #[test]
    fn unreal_by_io_store_archives() {
        check(
            "unreal",
            &["Game.exe", "Game/Content/Paks/Game-Windows.utoc"],
            "Unreal — not supported",
        );
        check(
            "unreal-ucas",
            &["Game.exe", "Game/Content/Paks/Game-Windows.ucas"],
            "Unreal — not supported",
        );
    }

    #[test]
    fn nwjs_application_with_packed_files() {
        check(
            "nwjs-packed",
            &["Launcher.exe", "Binaries/nw.dll", "Packages/Data.pak"],
            "HTML5 — not supported",
        );
        check(
            "nwjs-linux",
            &["App/nw", "App/lib/libnw.so"],
            "HTML5 — not supported",
        );
    }

    #[test]
    fn godot_by_pack() {
        check("godot", &["Game.exe", "Game.pck"], "Godot — not supported");
    }

    #[test]
    fn renpy_by_folder_or_archive() {
        check(
            "renpy-dir",
            &["Game.exe", "renpy/"],
            "Ren'Py — not supported",
        );
        check(
            "renpy-rpa",
            &["Game.exe", "game/archive.rpa"],
            "Ren'Py — not supported",
        );
    }

    #[test]
    fn tyrano_by_folder() {
        check(
            "tyrano",
            &["Game.exe", "resources/app/tyrano/"],
            "TyranoBuilder — not supported",
        );
    }

    #[test]
    fn kirikiri_by_archive() {
        check(
            "kirikiri",
            &["Game.exe", "data.xp3"],
            "Kirikiri — not supported",
        );
    }

    #[test]
    fn wolf_by_archive() {
        check(
            "wolf",
            &["Game.exe", "Data/BasicData.wolf"],
            "Wolf RPG — not supported",
        );
    }

    #[test]
    fn gamemaker_by_data_file() {
        check(
            "gamemaker",
            &["Game.exe", "data.win"],
            "GameMaker — not supported",
        );
    }

    #[test]
    fn html5_by_index_page() {
        check("html5", &["index.html", "game.js"], "HTML5 — not supported");
    }

    #[test]
    fn a_folder_with_nothing_to_start_is_not_a_game() {
        check("not-a-game", &["Track 01.flac", "cover.jpg"], "Not a game");
        check("empty", &[], "Not a game");
    }

    #[test]
    fn an_unknown_executable_is_an_unknown_engine() {
        check(
            "unknown",
            &["Tool.exe", "readme.txt"],
            "Unknown engine — not supported",
        );
    }

    #[test]
    fn markers_below_the_depth_limit_are_not_read() {
        check("deep", &["a/b/c/d/data.xp3"], "Not a game");
    }
}
