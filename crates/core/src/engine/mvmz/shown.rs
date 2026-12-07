//! Where an on-screen line was drawn, for the translator: the kind of
//! window, the scene and, for a message, the speaker its name box shows.
//!
//! The screen monitor knows these at draw time. They are recorded with the
//! seen entry and sent with the line as one short prompt line ("Shown in:
//! battle log (Scene_Battle)"), so a short label stays a label and a log
//! line reads as one. Only on-screen lines carry it.

/// A window class or scene name is code, never game text.
fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '$')
}

pub use crate::game_store::Shown;

/// The longest speaker name sent; a longer name box holds something else.
const SPEAKER_CHARS: usize = 24;

impl Shown {
    /// From the window or draw owner (`whence`), the scene and the name box.
    /// `None` when nothing is known.
    pub(crate) fn of(whence: &str, scene: Option<&str>, speaker: Option<&str>) -> Option<Self> {
        let scene = scene.filter(|scene| identifier(scene));
        let class = whence.split(" at ").next().unwrap_or_default().trim();
        let kind = window_kind(class, scene);
        let speaker = speaker
            .filter(|_| kind == Some("message"))
            .map(clean_speaker)
            .filter(|name| !name.is_empty() && name.chars().count() <= SPEAKER_CHARS);
        let shown = Self {
            kind: kind.map(str::to_owned),
            scene: scene.map(str::to_owned),
            speaker,
        };
        (shown != Self::default()).then_some(shown)
    }

    /// The prompt line's text: `battle log (Scene_Battle)`.
    pub(crate) fn line(&self) -> Option<String> {
        let scene = self.scene.as_deref().filter(|scene| identifier(scene));
        match (self.kind.as_deref(), scene) {
            (Some(kind), Some(scene)) => Some(format!("{kind} ({scene})")),
            (Some(kind), None) => Some(kind.to_owned()),
            (None, Some(scene)) => Some(scene.to_owned()),
            (None, None) => None,
        }
    }
}

/// A name box's visible text: codes and line breaks out, spaces collapsed.
fn clean_speaker(name: &str) -> String {
    crate::codes::display_text(&name.replace('\u{1b}', "\\"))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// The kind of window a class draws, from its name. Engine classes and the
/// usual plugin naming (…Log, …Help, …List, …Command) are recognised; an
/// unknown class gives `None` and the scene alone is sent.
pub(crate) fn window_kind(class: &str, scene: Option<&str>) -> Option<&'static str> {
    if !identifier(class) {
        return None;
    }
    let name = class.to_ascii_lowercase();
    let has = |parts: &[&str]| parts.iter().any(|part| name.contains(part));
    if has(&["namebox", "namewindow", "nameplate"]) {
        Some("name box")
    } else if has(&["message", "scrolltext"]) {
        Some("message")
    } else if has(&["battlelog"]) || (name.ends_with("log") && scene == Some("Scene_Battle")) {
        Some("battle log")
    } else if name.ends_with("log") || has(&["log_", "logwindow", "backlog"]) {
        Some("log")
    } else if has(&["help", "desc", "explain", "tooltip"]) {
        Some("help text")
    } else if has(&[
        "command", "choice", "list", "menu", "item", "skill", "shop", "select", "equip", "option",
        "save", "file",
    ]) {
        Some("menu item")
    } else if has(&[
        "gauge", "status", "gold", "label", "hud", "mapname", "title", "param", "counter",
    ]) {
        Some("label")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_kinds_come_from_the_class_name() {
        let kind = |class, scene| window_kind(class, scene);
        assert_eq!(kind("Window_Message", None), Some("message"));
        assert_eq!(kind("Window_ScrollText", None), Some("message"));
        assert_eq!(kind("Window_NameBox", None), Some("name box"));
        assert_eq!(kind("Window_BattleLog", None), Some("battle log"));
        assert_eq!(
            kind("Window_PartyLOG", Some("Scene_Battle")),
            Some("battle log")
        );
        assert_eq!(kind("Window_PartyLOG", Some("Scene_Map")), Some("log"));
        assert_eq!(kind("Window_Help", None), Some("help text"));
        assert_eq!(kind("Window_ItemDescription", None), Some("help text"));
        assert_eq!(kind("Window_MenuCommand", None), Some("menu item"));
        assert_eq!(kind("Window_CustomMenuDataList", None), Some("menu item"));
        assert_eq!(kind("Window_ChoiceList", None), Some("menu item"));
        assert_eq!(kind("Window_Gold", None), Some("label"));
        assert_eq!(kind("Sprite_Gauge", None), Some("label"));
        assert_eq!(kind("Bitmap", None), None);
        assert_eq!(kind("not a class", None), None);
    }

    #[test]
    fn the_line_names_the_kind_and_the_scene() {
        let shown = Shown::of("Window_BattleLog at 0,0 · 20px", Some("Scene_Battle"), None);
        assert_eq!(
            shown.and_then(|shown| shown.line()).as_deref(),
            Some("battle log (Scene_Battle)")
        );
        let unknown = Shown::of("Bitmap at 4,8 · 18px", Some("Scene_Map"), None);
        assert_eq!(unknown.and_then(|s| s.line()).as_deref(), Some("Scene_Map"));
        assert_eq!(Shown::of("drawn", None, None), None);
        // A scene that is not a class name is left out.
        let odd = Shown::of("Window_Help", Some("two words"), None).unwrap();
        assert_eq!(odd.line().as_deref(), Some("help text"));
    }

    #[test]
    fn only_a_message_keeps_its_speaker() {
        let message = Shown::of(
            "Window_Message",
            Some("Scene_Map"),
            Some(" \u{1b}C[2]Ann\u{1b}C[0] "),
        );
        assert_eq!(message.unwrap().speaker.as_deref(), Some("Ann"));
        let menu = Shown::of("Window_ItemList", Some("Scene_Item"), Some("Ann"));
        assert_eq!(menu.unwrap().speaker, None);
        let long = "x".repeat(SPEAKER_CHARS + 1);
        let message = Shown::of("Window_Message", None, Some(&long));
        assert_eq!(message.unwrap().speaker, None);
    }
}
