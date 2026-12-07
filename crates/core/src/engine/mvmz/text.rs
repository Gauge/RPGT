//! Text and JavaScript classification for MV/MZ data and plugin parameters.

pub use crate::rpgmaker::{is_translatable, looks_like_code};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_accepts_any_script() {
        assert!(is_translatable("この村は危険です")); // Japanese
        assert!(is_translatable("Деревня в опасности")); // Russian
        assert!(is_translatable("The village is in danger"));
        assert!(is_translatable("危险"));
    }

    #[test]
    fn non_text_rejected() {
        assert!(!is_translatable(""));
        assert!(!is_translatable("   "));
        assert!(!is_translatable("img/system/Avatar.png")); // path
        assert!(!is_translatable("KMS_wave")); // identifier
        assert!(!is_translatable("$gameActors.actor(1).ep * 0.05")); // script
        assert!(!is_translatable("1/2")); // fraction
        assert!(!is_translatable("42"));
        assert!(!is_translatable("<br>")); // lone tag
        assert!(!is_translatable("{\"Layer1\":\"false\"}")); // JSON
        assert!(!is_translatable("s[12]")); // switch idiom
        assert!(!is_translatable("Item_Consumable"));
    }

    #[test]
    fn code_keywords_and_punctuation_are_valid_in_dialogue() {
        for line in [
            "ナズナ(東)",
            "Potion(L)",
            "Sword(+1)",
            "Potion(x3)",
            "Wait--",
            "No--",
            "待って--",
            "잠깐--",
            "Lv.MAX",
            "Mr.Smith",
            "St.Louis",
            "Mt.Fuji",
            "Infinity",
            "Love = pain",
            "E = mc2",
            "Stage[1]",
            "Floor[3]",
            "Dr.Smith - the doctor",
            "灰色_の森",
            "Let's go!",
            "Continue",
            "Return to town",
            "Wait--what?",
            "Yes/No/Maybe",
            "Lower the bridge >> to the right.",
            "No; please wait.",
            "朝だ。 Continue",
            "Постой--куда?",
        ] {
            assert!(is_translatable(line), "{line}");
        }
        for code in [
            "$gameParty.gold() >= 100",
            "$gameVariables.value(1) >= 10",
            "$gameSwitches.value(1) && !$gameParty.inBattle()",
            "!$gameSwitches.value(3)",
            "Math.random() < 0.5",
            "if (a) b();",
            "noop;",
            "img/pictures/",
            "audio/se/",
            "let lamp = 1",
            "return actor.hp;",
            "switch (x) { break; }",
            "delete actor.name",
            "counter--;",
            "v[12]",
            "扉.状態",
            "$gameActors",
            "扉を開く(1);",
            "Math.max(a, b) + 2",
            r#"{"enabled":true}"#,
        ] {
            assert!(!is_translatable(code), "{code}");
        }
    }

    #[test]
    fn prose_with_punctuation_survives() {
        assert!(is_translatable("A.B.C. Inc. presents"));
        assert!(is_translatable("Runes of the North (Prologue)"));
    }
}
