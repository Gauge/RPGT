//! Shared text identity, Unicode letter classification, and prose filtering.

use regex::Regex;
use std::sync::LazyLock;

pub(crate) use crate::text::has_letter;
pub use crate::text::text_key;

static PATH_EXT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)\.(png|jpe?g|gif|webp|bmp|ogg|wav|mp3|m4a|aac|flac|json|js|ttf|otf|woff2?|xml|csv|lua|py|dat|exe|dll|bak|bdic|mp4)\s*$",
    )
    .unwrap()
});

/// True if `s` looks like player-facing natural-language text, in ANY
/// writing system (script-agnostic: no hard-coded CJK range). Rejects
/// empties, paths, lone tags, pure numbers and machine syntax.
pub fn is_translatable(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || !has_letter(t) {
        return false;
    }
    if crate::codes::code_scan_issue(t).is_some() || crate::codes::text_key_only(t) {
        return false;
    }
    // Rooted paths and URLs are recognizable without treating slash-separated
    // choices (Yes/No/Maybe) as file names.
    if t.starts_with('/')
        || t.ends_with('/')
        || t.starts_with("./")
        || t.starts_with("../")
        || t.contains("://")
    {
        return false;
    }
    if t.as_bytes().contains(&b'.') && PATH_EXT_RE.is_match(t) {
        return false;
    }
    // A value with a single "/" is only text if every part contains a letter
    // (rejects fractions like "1/2").
    if t.contains('/') {
        for p in t.split('/') {
            if !p.trim().is_empty() && !has_letter(p) {
                return false;
            }
        }
    }
    // A lone XML/HTML tag (`^<[^<>]*>$`).
    if t.len() >= 2
        && t.starts_with('<')
        && t.ends_with('>')
        && !t[1..t.len() - 1].bytes().any(|b| b == b'<' || b == b'>')
    {
        return false;
    }
    // Machine syntax (script line, expression, identifier, JSON) is not text.
    !looks_like_code(t)
}

/// Recognizable ECMAScript structure, using Unicode identifiers throughout.
/// Avoid keyword and operator fragments that also occur in ordinary dialogue.
///
/// Only ever queried with `is_match`, so `=(?:[^=]|$)` is equivalent to
/// `=(?!=)` at the end of the declaration branch.
static SCRIPT_RE: LazyLock<Regex> = LazyLock::new(|| {
    let ident = r"[\p{L}_$][\p{L}\p{M}\p{N}_$]*";
    let member = format!(r"{ident}(?:\.{ident}|\[\s*[0-9]+\s*\])+");
    let dot = format!(r"{ident}(?:\.{ident})+");
    Regex::new(&format!(
        r"(?x)
          ^(?:let|var|const)\s+{ident}\s*(?:=(?:[^=]|$)|;|,)
        | ^(?:async\s+)?function\s*(?:{ident}\s*)?\([^)]*\)\s*\{{
        | ^(?:if|while|for|switch|catch)\s*\([^)]*\)\s*(?:\{{|{ident}\([^)]*\)\s*;)
        | ^(?:return|throw|delete|await|yield)\s+[^\n]+;\s*$
        | ^(?:return|throw|delete|await|yield|typeof|void)\s+(?:{member}$|{ident}\([^)]*\)$)
        | ^(?:return|break|continue)\s*;\s*$
        | ^(?:{ident}|{member})\s*(?:===|!==|==|!=|[+*/-]=)\s*\S
        | ^(?:{member}\s*=|{ident}=)\s*\S
        | ^(?:{ident}|{member})(?:\s*\+\+\s*;?|\s*--\s*;)\s*$
        | ^(?:{ident}|{member}|\([^)]*\))\s*=>
        | ^!?\$(?:game|data)[A-Za-z][A-Za-z0-9_]*\b
        | ^!?{dot}\([^)]*\)(?:$|[.;\[]|\s*(?:[-+*/<>!=]|&&|\|\|))
        | ^{ident}\([^)]*\)\s*;
        | ^{ident}\(\s*\)$
        | ^{ident}\s*;\s*$
        | ^[a-z][a-z0-9_]?\[[0-9]+\]$
        | ^[\p{{L}}&&\P{{Lu}}][\p{{L}}\p{{M}}\p{{N}}_$]*(?:\.{ident})+(?:\s*[-+*/;]|\s*(?:&&|\|\||<<|>>)|$)
        | ^[\p{{Lu}}\p{{Ll}}][\p{{Lu}}\p{{Ll}}0-9]*(?:_+[\p{{Lu}}\p{{Ll}}0-9]+)+$
        | ^\${ident}$"
    ))
    .expect("script structure regex")
});

/// True when `s` is script, expression, identifier or structured JSON.
pub fn looks_like_code(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    if t.starts_with(['{', '[', '"']) && serde_json::from_str::<serde_json::Value>(t).is_ok() {
        return true;
    }
    if matches!(t, "undefined" | "null" | "true" | "false" | "NaN") {
        return true;
    }
    // Every remaining branch of `SCRIPT_RE` starts with a letter, `_`, `$`, `!`
    // or `(` and contains at least one ASCII syntax byte from the set below.
    let first = t.chars().next().unwrap();
    if !(first.is_alphabetic() || matches!(first, '_' | '$' | '!' | '(')) {
        return false;
    }
    if !t.bytes().any(|b| {
        matches!(
            b,
            b'=' | b';' | b',' | b'(' | b'.' | b'[' | b'+' | b'-' | b'$' | b'_'
        )
    }) {
        return false;
    }
    SCRIPT_RE.is_match(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_key_is_the_hex_digest_of_the_source() {
        assert_eq!(
            text_key("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    fn old_path_ext_re() -> &'static fancy_regex::Regex {
        static RE: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
            fancy_regex::Regex::new(
                r"(?i)\.(png|jpe?g|gif|webp|bmp|ogg|wav|mp3|m4a|aac|flac|json|js|ttf|otf|woff2?|xml|csv|lua|py|dat|exe|dll|bak|bdic|mp4)\s*$",
            )
            .unwrap()
        });
        &RE
    }

    fn old_numeric_re() -> &'static fancy_regex::Regex {
        static RE: LazyLock<fancy_regex::Regex> =
            LazyLock::new(|| fancy_regex::Regex::new(r"^[\d\s.,%:+=\-]+$").unwrap());
        &RE
    }

    fn old_tag_re() -> &'static fancy_regex::Regex {
        static RE: LazyLock<fancy_regex::Regex> =
            LazyLock::new(|| fancy_regex::Regex::new(r"^<[^<>]*>$").unwrap());
        &RE
    }

    fn old_script_re() -> &'static fancy_regex::Regex {
        static RE: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
            let ident = r"[\p{L}_$][\p{L}\p{M}\p{N}_$]*";
            let member = format!(r"{ident}(?:\.{ident}|\[\s*[0-9]+\s*\])+");
            let dot = format!(r"{ident}(?:\.{ident})+");
            fancy_regex::Regex::new(&format!(
                r"(?x)
                  ^(?:let|var|const)\s+{ident}\s*(?:=(?!=)|;|,)
                | ^(?:async\s+)?function\s*(?:{ident}\s*)?\([^)]*\)\s*\{{
                | ^(?:if|while|for|switch|catch)\s*\([^)]*\)\s*(?:\{{|{ident}\([^)]*\)\s*;)
                | ^(?:return|throw|delete|await|yield)\s+[^\n]+;\s*$
                | ^(?:return|throw|delete|await|yield|typeof|void)\s+(?:{member}$|{ident}\([^)]*\)$)
                | ^(?:return|break|continue)\s*;\s*$
                | ^(?:{ident}|{member})\s*(?:===|!==|==|!=|[+*/-]=)\s*\S
                | ^(?:{member}\s*=|{ident}=)\s*\S
                | ^(?:{ident}|{member})(?:\s*\+\+\s*;?|\s*--\s*;)\s*$
                | ^(?:{ident}|{member}|\([^)]*\))\s*=>
                | ^!?\$(?:game|data)[A-Za-z][A-Za-z0-9_]*\b
                | ^!?{dot}\([^)]*\)(?:$|[.;\[]|\s*(?:[-+*/<>!=]|&&|\|\|))
                | ^{ident}\([^)]*\)\s*;
                | ^{ident}\(\s*\)$
                | ^{ident}\s*;\s*$
                | ^[a-z][a-z0-9_]?\[[0-9]+\]$
                | ^[\p{{L}}&&\P{{Lu}}][\p{{L}}\p{{M}}\p{{N}}_$]*(?:\.{ident})+(?:\s*[-+*/;]|\s*(?:&&|\|\||<<|>>)|$)
                | ^[\p{{Lu}}\p{{Ll}}][\p{{Lu}}\p{{Ll}}0-9]*(?:_+[\p{{Lu}}\p{{Ll}}0-9]+)+$
                | ^\${ident}$
                | ^(?:undefined|null|true|false|NaN)$"
            ))
            .unwrap()
        });
        &RE
    }

    fn old_looks_like_code(s: &str) -> bool {
        let t = s.trim();
        if t.starts_with(['{', '[', '"']) && serde_json::from_str::<serde_json::Value>(t).is_ok() {
            return true;
        }
        old_script_re().find(t).ok().flatten().is_some()
    }

    fn old_is_translatable(s: &str) -> bool {
        let t = s.trim();
        if t.is_empty()
            || crate::codes::code_scan_issue(t).is_some()
            || crate::codes::text_key_only(t)
        {
            return false;
        }
        if t.starts_with('/')
            || t.ends_with('/')
            || t.starts_with("./")
            || t.starts_with("../")
            || t.contains("://")
        {
            return false;
        }
        if old_path_ext_re().find(t).ok().flatten().is_some() {
            return false;
        }
        if t.contains('/') {
            for p in t.split('/') {
                if !p.trim().is_empty() && !has_letter(p) {
                    return false;
                }
            }
        }
        if old_tag_re().find(t).ok().flatten().is_some() {
            return false;
        }
        if old_numeric_re().find(t).ok().flatten().is_some() {
            return false;
        }
        if !has_letter(t) {
            return false;
        }
        !old_looks_like_code(t)
    }

    #[test]
    fn regex_matches_fancy_regex_reference_over_matrix_and_edge_cases() {
        // B5 language matrix prose + dialogue + punctuation + mixed scripts.
        let matrix = [
            "おはようございます！今日もいい天気ですね。",
            "「勇者よ、旅立ちの時だ。」",
            "你好，欢迎来到冒险者的城镇！",
            "歡迎光臨道具店，今天需要什麼？",
            "안녕하세요! 모험을 시작할 준비가 되었나요?",
            "Hello, adventurer! Ready to begin your quest?",
            "Bonjour ! Voulez-vous sauvegarder votre partie ?",
            "Hallo! Möchtest du das Abenteuer fortsetzen?",
            "¡Hola! ¿Estás listo para explorar la mazmorra?",
            "Olá! Deseja descansar na pousada por 10 moedas?",
            "Привет! Готов отправиться в новое путешествие?",
            "Halo! Apakah kamu siap untuk bertualang hari ini?",
            "สวัสดี! คุณพร้อมที่จะออกเดินทางหรือยัง?",
            "Xin chào! Bạn đã sẵn sàng cho cuộc phiêu lưu chưa?",
            "Yes/No/Maybe",
            "1/2",
            "Attack / Defend",
            "HP +50%",
            "123,456.78",
            "---",
            "",
            "   ",
            "<br>",
            "<color=#fff>",
            "<a<b>>",
            "<img> hello",
            "/root/path",
            "./relative",
            "../parent",
            "https://example.com",
            "hero.png",
            "bgm.ogg ",
            "data.json",
            "file.txt",
        ];

        // Script edge cases including `=(?!=)` lookahead, operators, Unicode identifiers.
        let script_edges = [
            "a = 1",
            "a == 1",
            "x=2",
            "a=",
            "==",
            "===",
            "let a = 1",
            "let a == 1",
            "let a ===",
            "let a =",
            "let a =\n1",
            "let a = = 1",
            "let a;",
            "let a,",
            "var x=2",
            "var x==2",
            "var x=",
            "const y = 3;",
            "const y == 3;",
            "const y=",
            "let 日本語 = 1",
            "let 日本語 == 1",
            "let 日本語 =",
            "var α_1 = 2",
            "const привет = 1",
            "const привет == 1",
            "変数.値 = 1",
            "変数=1",
            "関数()",
            "関数(1);",
            "オブジェクト.メソッド(1)",
            "!obj.method(1)",
            "snake_case",
            "Camel_Case_1",
            "日本語_テスト",
            "$gameVariables",
            "!$gameSwitches",
            "$dataActors",
            "$customVar",
            "$日本語",
            "() => 1",
            "(a, b) => a + b",
            "x => x + 1",
            "a.b => c",
            "return a.b",
            "return foo()",
            "return 1;",
            "return;",
            "break;",
            "continue;",
            "throw err;",
            "if (x) {",
            "if (x) foo();",
            "while (a < b) {",
            "async function test(a) {",
            "function() {",
            "a++",
            "a++;",
            "a--;",
            "a--",
            "a[0]",
            "a1[12]",
            "a.b",
            "A.b",
            "a.b + 1",
            "a.b && c",
            "foo;",
            "undefined",
            "null",
            "true",
            "false",
            "NaN",
            "undefined!",
            "true story",
            r#"{"key": "value"}"#,
            "[1, 2, 3]",
            r#""quoted""#,
            "{not json",
        ];

        // Generated combinations covering declarations, assignments, comparisons, members, calls.
        let mut generated = Vec::new();
        let kw = ["let", "var", "const", "return", "if", ""];
        let idents = ["a", "x1", "_v", "$v", "日本語", "привет", "α", "A_b"];
        let ops = [
            "=", "==", "===", "!=", "!==", "+=", "-=", "=>", ";", ",", ".", "()", "(1);", "[0]",
            "++", "--;",
        ];
        let tails = ["", " 1", " x", "\n1", " =", ";"];
        for k in kw {
            for id in idents {
                for op in ops {
                    for tail in tails {
                        if k.is_empty() {
                            generated.push(format!("{id}{op}{tail}"));
                            generated.push(format!("{id} {op}{tail}"));
                        } else {
                            generated.push(format!("{k} {id}{op}{tail}"));
                            generated.push(format!("{k} {id} {op}{tail}"));
                        }
                    }
                }
            }
        }

        for s in matrix
            .iter()
            .copied()
            .chain(script_edges.iter().copied())
            .chain(generated.iter().map(String::as_str))
        {
            assert_eq!(
                looks_like_code(s),
                old_looks_like_code(s),
                "looks_like_code mismatch on {s:?}"
            );
            assert_eq!(
                is_translatable(s),
                old_is_translatable(s),
                "is_translatable mismatch on {s:?}"
            );
        }
    }
}
