//! Canonical language identity.
//!
//! Language names arrive as free text (config, CLI --lang, LLM detection) and
//! become cache-file identity. The canonical key is always ASCII, equal names
//! (any case / punctuation / native-script form) map to one key, different
//! languages never share a key. Deterministic, so cache-file identity
//! survives across runs, machines and tools that read the same files.

pub(crate) mod selection;

use sha1::{Digest, Sha1};
use unicode_normalization::UnicodeNormalization;

/// NFKD-normalize, keep [A-Za-z0-9_-], collapse the rest to `_` (legacy
/// cache-file naming, kept for one-time merges of pre-canonical files).
pub fn slugify(name: &str) -> String {
    let s: String = name.nfkd().collect();
    let mut out = String::new();
    for ch in s.chars() {
        let c = if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            ch
        } else {
            '_'
        };
        if out.ends_with('_') && c == '_' {
            continue;
        }
        out.push(c);
    }
    let out = out.trim_matches('_').to_string();
    let out: String = out.chars().take(40).collect();
    if out.is_empty() {
        "lang".to_string()
    } else {
        out
    }
}

/// Normalize a free-form language name to its alias-table lookup form:
/// casefold, NFKC, drop parentheses/brackets, drop punctuation (underscores
/// too), collapse whitespace.
pub fn lang_normalize(name: &str) -> String {
    let lowered = name.to_lowercase();
    let nfkc: String = lowered.nfkc().collect();
    let mut out = String::new();
    for ch in nfkc.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn sha1_10(s: &str) -> String {
    let mut h = Sha1::new();
    h.update(s.as_bytes());
    let d = h.finalize();
    d.iter().take(5).map(|b| format!("{b:02x}")).collect()
}

/// The alias table of the reference implementation: ISO codes, 3-letter
/// codes and native-script names resolve to one canonical key.
fn alias(name: &str) -> Option<&'static str> {
    ALIASES
        .iter()
        .find(|(_, aliases)| aliases.contains(&name))
        .map(|(key, _)| *key)
}

const ALIASES: &[(&str, &[&str])] = &[
    ("english", &["english", "en", "eng"]),
    ("japanese", &["japanese", "ja", "jpn", "日本語"]),
    ("chinese", &["chinese", "zh", "zho", "chi", "中文"]),
    (
        "chinese-simplified",
        &[
            "chinese simplified",
            "simplified chinese",
            "zh cn",
            "zh hans",
            "简体中文",
        ],
    ),
    (
        "chinese-traditional",
        &[
            "chinese traditional",
            "traditional chinese",
            "zh tw",
            "zh hant",
            "繁體中文",
        ],
    ),
    ("korean", &["korean", "ko", "kor", "한국어"]),
    ("russian", &["russian", "ru", "rus", "русский"]),
    ("spanish", &["spanish", "es", "spa", "español"]),
    ("french", &["french", "fr", "fra", "fre", "français"]),
    ("german", &["german", "de", "deu", "ger", "deutsch"]),
    ("italian", &["italian", "it", "ita"]),
    ("portuguese", &["portuguese", "pt", "por"]),
    ("polish", &["polish", "pl", "pol", "polski"]),
    ("turkish", &["turkish", "tr", "tur", "türkçe"]),
    ("arabic", &["arabic", "ar", "ara", "العربية"]),
    ("hindi", &["hindi", "hi", "hin", "हिन्दी"]),
    ("thai", &["thai", "th", "tha", "ไทย"]),
    ("vietnamese", &["vietnamese", "vi", "vie", "tiếng việt"]),
    ("greek", &["greek", "el", "ell", "ελληνικά"]),
    ("ukrainian", &["ukrainian", "uk", "ukr", "українська"]),
    ("czech", &["czech", "cs", "ces", "čeština"]),
    ("swedish", &["swedish", "sv", "swe"]),
    ("dutch", &["dutch", "nl", "nld", "dut"]),
    ("indonesian", &["indonesian", "id", "ind"]),
];

// New spellings have persisted fallback keys from the previous resolver.
const NEW_ALIASES: &[(&str, &[&str])] = &[
    ("chinese-simplified", &["简体", "中文简体"]),
    (
        "chinese-traditional",
        &["繁體", "中文繁體", "正體中文", "繁体中文"],
    ),
    ("portuguese", &["português", "português brasil", "pt br"]),
    ("thai", &["ภาษาไทย"]),
    ("indonesian", &["bahasa indonesia", "bahasaindonesia"]),
];

/// The language's usual short code, such as `ja`.
pub(crate) fn code(name: &str) -> Option<&'static str> {
    match canonical_lang_key(name).as_str() {
        "chinese-simplified" => Some("zh-CN"),
        "chinese-traditional" => Some("zh-TW"),
        key => ALIASES
            .iter()
            .find(|(name, _)| *name == key)?
            .1
            .iter()
            .copied()
            .find(|alias| alias.len() == 2 && alias.is_ascii()),
    }
}

/// Complete ISO 639-1 two-letter code table (all 183 assigned codes) paired with
/// their normalized English names, for short labels across every language.
const ISO_639_1: &[(&str, &str)] = &[
    ("aa", "afar"),
    ("ab", "abkhazian"),
    ("ae", "avestan"),
    ("af", "afrikaans"),
    ("ak", "akan"),
    ("am", "amharic"),
    ("an", "aragonese"),
    ("ar", "arabic"),
    ("as", "assamese"),
    ("av", "avaric"),
    ("ay", "aymara"),
    ("az", "azerbaijani"),
    ("ba", "bashkir"),
    ("be", "belarusian"),
    ("bg", "bulgarian"),
    ("bi", "bislama"),
    ("bm", "bambara"),
    ("bn", "bengali"),
    ("bo", "tibetan"),
    ("br", "breton"),
    ("bs", "bosnian"),
    ("ca", "catalan"),
    ("ce", "chechen"),
    ("ch", "chamorro"),
    ("co", "corsican"),
    ("cr", "cree"),
    ("cs", "czech"),
    ("cu", "church slavic"),
    ("cv", "chuvash"),
    ("cy", "welsh"),
    ("da", "danish"),
    ("de", "german"),
    ("dv", "divehi"),
    ("dz", "dzongkha"),
    ("ee", "ewe"),
    ("el", "greek"),
    ("en", "english"),
    ("eo", "esperanto"),
    ("es", "spanish"),
    ("et", "estonian"),
    ("eu", "basque"),
    ("fa", "persian"),
    ("ff", "fulah"),
    ("fi", "finnish"),
    ("fj", "fijian"),
    ("fo", "faroese"),
    ("fr", "french"),
    ("fy", "western frisian"),
    ("ga", "irish"),
    ("gd", "scottish gaelic"),
    ("gl", "galician"),
    ("gn", "guarani"),
    ("gu", "gujarati"),
    ("gv", "manx"),
    ("ha", "hausa"),
    ("he", "hebrew"),
    ("hi", "hindi"),
    ("ho", "hiri motu"),
    ("hr", "croatian"),
    ("ht", "haitian"),
    ("hu", "hungarian"),
    ("hy", "armenian"),
    ("hz", "herero"),
    ("ia", "interlingua"),
    ("id", "indonesian"),
    ("ie", "interlingue"),
    ("ig", "igbo"),
    ("ii", "sichuan yi"),
    ("ik", "inupiaq"),
    ("io", "ido"),
    ("is", "icelandic"),
    ("it", "italian"),
    ("iu", "inuktitut"),
    ("ja", "japanese"),
    ("jv", "javanese"),
    ("ka", "georgian"),
    ("kg", "kongo"),
    ("ki", "kikuyu"),
    ("kj", "kuanyama"),
    ("kk", "kazakh"),
    ("kl", "kalaallisut"),
    ("km", "khmer"),
    ("kn", "kannada"),
    ("ko", "korean"),
    ("kr", "kanuri"),
    ("ks", "kashmiri"),
    ("ku", "kurdish"),
    ("kv", "komi"),
    ("kw", "cornish"),
    ("ky", "kyrgyz"),
    ("la", "latin"),
    ("lb", "luxembourgish"),
    ("lg", "ganda"),
    ("li", "limburgan"),
    ("ln", "lingala"),
    ("lo", "lao"),
    ("lt", "lithuanian"),
    ("lu", "luba katanga"),
    ("lv", "latvian"),
    ("mg", "malagasy"),
    ("mh", "marshallese"),
    ("mi", "maori"),
    ("mk", "macedonian"),
    ("ml", "malayalam"),
    ("mn", "mongolian"),
    ("mr", "marathi"),
    ("ms", "malay"),
    ("mt", "maltese"),
    ("my", "burmese"),
    ("na", "nauru"),
    ("nb", "norwegian bokmal"),
    ("nd", "north ndebele"),
    ("ne", "nepali"),
    ("ng", "ndonga"),
    ("nl", "dutch"),
    ("nn", "norwegian nynorsk"),
    ("no", "norwegian"),
    ("nr", "south ndebele"),
    ("nv", "navajo"),
    ("ny", "chichewa"),
    ("oc", "occitan"),
    ("oj", "ojibwa"),
    ("om", "oromo"),
    ("or", "oriya"),
    ("os", "ossetian"),
    ("pa", "punjabi"),
    ("pi", "pali"),
    ("pl", "polish"),
    ("ps", "pashto"),
    ("pt", "portuguese"),
    ("qu", "quechua"),
    ("rm", "romansh"),
    ("rn", "rundi"),
    ("ro", "romanian"),
    ("ru", "russian"),
    ("rw", "kinyarwanda"),
    ("sa", "sanskrit"),
    ("sc", "sardinian"),
    ("sd", "sindhi"),
    ("se", "northern sami"),
    ("sg", "sango"),
    ("si", "sinhala"),
    ("sk", "slovak"),
    ("sl", "slovenian"),
    ("sm", "samoan"),
    ("sn", "shona"),
    ("so", "somali"),
    ("sq", "albanian"),
    ("sr", "serbian"),
    ("ss", "swati"),
    ("st", "southern sotho"),
    ("su", "sundanese"),
    ("sv", "swedish"),
    ("sw", "swahili"),
    ("ta", "tamil"),
    ("te", "telugu"),
    ("tg", "tajik"),
    ("th", "thai"),
    ("ti", "tigrinya"),
    ("tk", "turkmen"),
    ("tl", "tagalog"),
    ("tn", "tswana"),
    ("to", "tonga"),
    ("tr", "turkish"),
    ("ts", "tsonga"),
    ("tt", "tatar"),
    ("tw", "twi"),
    ("ty", "tahitian"),
    ("ug", "uighur"),
    ("uk", "ukrainian"),
    ("ur", "urdu"),
    ("uz", "uzbek"),
    ("ve", "venda"),
    ("vi", "vietnamese"),
    ("vo", "volapuk"),
    ("wa", "walloon"),
    ("wo", "wolof"),
    ("xh", "xhosa"),
    ("yi", "yiddish"),
    ("yo", "yoruba"),
    ("za", "zhuang"),
    ("zh", "chinese"),
    ("zu", "zulu"),
];

/// Short uppercase ISO 639-1 code for compact UI labels (e.g. `KO`, `EN`,
/// `ZH-CN`), falling back to the language name when no ISO 639-1 code exists.
pub fn short_label(name: &str) -> String {
    if let Some(code) = code(name) {
        return code.to_ascii_uppercase();
    }
    let norm = lang_normalize(name);
    if let Some((code, _)) = ISO_639_1
        .iter()
        .find(|(code, english)| *code == norm || *english == norm)
    {
        return code.to_ascii_uppercase();
    }
    name.trim().to_owned()
}

/// Stable ASCII cache-identity for a free-form language name.
pub fn canonical_lang_key(name: &str) -> String {
    let s = lang_normalize(name);
    if let Some((key, _)) = NEW_ALIASES
        .iter()
        .find(|(_, spellings)| spellings.contains(&s.as_str()))
    {
        return (*key).to_string();
    }
    historical_key(&s)
}

fn historical_key(s: &str) -> String {
    if s.is_empty() {
        return "unknown".to_string();
    }
    if let Some(hit) = alias(s) {
        return hit.to_string();
    }
    let ascii_skel: String = s
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect();
    let digest = sha1_10(s);
    // Redundant region qualifiers ("russian russia", "en us") name the same
    // language as their base word; strip them unless a script/variant word
    // keeps Simplified apart from Traditional Chinese.
    let parts: Vec<&str> = s.split(' ').collect();
    if parts.len() > 1 {
        if let Some(base) = alias(parts[0]) {
            const VARIANT: [&str; 15] = [
                "simplified",
                "traditional",
                "cantonese",
                "hans",
                "hant",
                "mainland",
                "taiwan",
                "hong",
                "kong",
                "macau",
                "latin",
                "european",
                "brazilian",
                "modern",
                "classical",
            ];
            if !parts[1..].iter().any(|p| VARIANT.contains(p)) {
                return base.to_string();
            }
        }
    }
    if !ascii_skel.is_empty() {
        if let Some(hit) = alias(&ascii_skel) {
            return hit.to_string();
        }
        let compact: String = s.chars().filter(|c| *c != ' ').collect();
        // Pure-ASCII unknown names are already unique; mixed-script unknowns
        // get the digest appended to stay ASCII + unique.
        if ascii_skel == compact {
            return ascii_skel;
        }
        return format!("{ascii_skel}-{digest}");
    }
    format!("lang-{digest}")
}

/// The cache filename for one language pair (both tools must agree).
pub fn cache_file_name(source_lang: &str, target_lang: &str) -> String {
    format!(
        "{}_{}.json",
        canonical_lang_key(source_lang),
        canonical_lang_key(target_lang)
    )
}

/// Old cache filenames to migrate, including pairs with new aliases on both sides.
pub(crate) fn historical_cache_file_names(source: &str, target: &str) -> Vec<String> {
    fn keys(name: &str) -> Vec<String> {
        let key = canonical_lang_key(name);
        let mut keys = vec![key.clone()];
        for (_, spellings) in NEW_ALIASES.iter().filter(|(new, _)| *new == key) {
            for spelling in *spellings {
                let old = historical_key(spelling);
                if !keys.contains(&old) {
                    keys.push(old);
                }
            }
        }
        keys
    }
    let src = keys(source);
    let tgt = keys(target);
    src.iter()
        .flat_map(|s| tgt.iter().map(move |t| format!("{s}_{t}.json")))
        .skip(1)
        .collect()
}

pub fn legacy_cache_file_name(source_lang: &str, target_lang: &str) -> String {
    format!("{}_{}.json", slugify(source_lang), slugify(target_lang))
}

const LANG_NAMES: &[(&str, &str)] = &[
    ("english", "English"),
    ("japanese", "Japanese"),
    ("chinese", "Chinese"),
    ("chinese-simplified", "Chinese Simplified"),
    ("chinese-traditional", "Chinese Traditional"),
    ("korean", "Korean"),
    ("russian", "Russian"),
    ("spanish", "Spanish"),
    ("french", "French"),
    ("german", "German"),
    ("italian", "Italian"),
    ("portuguese", "Portuguese"),
    ("polish", "Polish"),
    ("turkish", "Turkish"),
    ("arabic", "Arabic"),
    ("hindi", "Hindi"),
    ("thai", "Thai"),
    ("vietnamese", "Vietnamese"),
    ("greek", "Greek"),
    ("ukrainian", "Ukrainian"),
    ("czech", "Czech"),
    ("swedish", "Swedish"),
    ("dutch", "Dutch"),
    ("indonesian", "Indonesian"),
];

fn title(w: &str) -> String {
    w.chars()
        .enumerate()
        .map(|(i, c)| {
            if i == 0 {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }
        })
        .collect()
}

/// Canonical display name for a free-form language-detection answer.
pub fn detect_display_name(raw: &str) -> String {
    let raw = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '`' | '.' | '!'))
        .trim();
    let key = canonical_lang_key(raw);
    if let Some((_, n)) = LANG_NAMES.iter().find(|(k, _)| *k == key) {
        return n.to_string();
    }
    if key == "unknown" {
        return raw
            .split_whitespace()
            .map(title)
            .collect::<Vec<_>>()
            .join(" ");
    }
    key.replace('-', " ")
        .split(' ')
        .map(title)
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_keys() {
        assert_eq!(canonical_lang_key("Japanese"), "japanese");
        assert_eq!(canonical_lang_key("japanese"), "japanese");
        assert_eq!(canonical_lang_key("日本語"), "japanese");
        assert_eq!(canonical_lang_key("ja"), "japanese");
        assert_eq!(canonical_lang_key("Русский"), "russian");
        assert_eq!(canonical_lang_key("russian russia"), "russian");
        assert_eq!(
            canonical_lang_key("Chinese (Simplified)"),
            "chinese-simplified"
        );
        assert_eq!(canonical_lang_key("한국어"), "korean");
        assert_eq!(canonical_lang_key("English"), "english");
    }

    #[test]
    fn unknown_names_stay_unique() {
        let a = canonical_lang_key("Klingon");
        let b = canonical_lang_key("Klingonese");
        assert_eq!(a, "klingon");
        assert_ne!(a, b);
        // non-ascii unknown: ascii skeleton + digest, never a shared fallback
        let c = canonical_lang_key("Древний");
        assert!(c.is_ascii());
        assert!(c.contains('-'));
    }

    #[test]
    fn cache_file_names() {
        assert_eq!(
            cache_file_name("Japanese", "English"),
            "japanese_english.json"
        );
        assert_eq!(cache_file_name("日本語", "en"), "japanese_english.json");
        assert_eq!(
            legacy_cache_file_name("Japanese", "English"),
            "Japanese_English.json" // slugify keeps case, unlike canonical keys
        );
    }
    #[test]
    fn historical_aliases_keep_their_cache_keys() {
        for (key, names) in [
            ("english", "english|en|eng"),
            ("japanese", "japanese|ja|jpn|日本語"),
            ("chinese", "chinese|zh|zho|chi|中文"),
            (
                "chinese-simplified",
                "chinese simplified|simplified chinese|zh cn|zh hans|简体中文",
            ),
            (
                "chinese-traditional",
                "chinese traditional|traditional chinese|zh tw|zh hant|繁體中文",
            ),
            ("korean", "korean|ko|kor|한국어"),
            ("russian", "russian|ru|rus|русский"),
            ("spanish", "spanish|es|spa|español"),
            ("french", "french|fr|fra|fre|français"),
            ("german", "german|de|deu|ger|deutsch"),
            ("italian", "italian|it|ita"),
            ("portuguese", "portuguese|pt|por"),
            ("polish", "polish|pl|pol|polski"),
            ("turkish", "turkish|tr|tur|türkçe"),
            ("arabic", "arabic|ar|ara|العربية"),
            ("hindi", "hindi|hi|hin"),
            ("thai", "thai|th|tha|ไทย"),
            ("vietnamese", "vietnamese|vi|vie|tiếng việt"),
            ("greek", "greek|el|ell|ελληνικά"),
            ("ukrainian", "ukrainian|uk|ukr|українська"),
            ("czech", "czech|cs|ces|čeština"),
            ("swedish", "swedish|sv|swe"),
            ("dutch", "dutch|nl|nld|dut"),
            ("indonesian", "indonesian|id|ind"),
        ] {
            for name in names.split('|') {
                assert_eq!(historical_key(&lang_normalize(name)), key, "{name}");
                assert_eq!(canonical_lang_key(name), key, "{name}");
            }
        }
        assert_eq!(canonical_lang_key("Portuguese (Brazil)"), "portuguese");
        assert_eq!(canonical_lang_key("हिन्दी"), "lang-dd52031f4b");
    }

    #[test]
    fn native_names_and_chinese_variants_resolve_to_distinct_keys() {
        for (name, key) in [
            ("English", "english"),
            ("日本語", "japanese"),
            ("한국어", "korean"),
            ("español", "spanish"),
            ("português", "portuguese"),
            ("français", "french"),
            ("deutsch", "german"),
            ("русский", "russian"),
            ("tiếng việt", "vietnamese"),
            ("bahasa indonesia", "indonesian"),
            ("ภาษาไทย", "thai"),
            ("简体中文", "chinese-simplified"),
            ("繁體中文", "chinese-traditional"),
            ("zh-Hans", "chinese-simplified"),
            ("zh-Hant", "chinese-traditional"),
        ] {
            assert_eq!(canonical_lang_key(name), key, "{name}");
        }
    }

    #[test]
    fn changed_aliases_keep_discoverable_historical_cache_keys() {
        for (name, old, new) in [
            ("简体", "lang-38695f692f", "chinese-simplified"),
            ("中文简体", "lang-b73e66dd96", "chinese-simplified"),
            ("繁體", "lang-4b8cd8b675", "chinese-traditional"),
            ("中文繁體", "lang-de1495d924", "chinese-traditional"),
            ("正體中文", "lang-0a191809f5", "chinese-traditional"),
            ("繁体中文", "lang-49adf253ad", "chinese-traditional"),
            ("português", "portugus-5cff921221", "portuguese"),
            (
                "Português (Brasil)",
                "portugusbrasil-77fed9a224",
                "portuguese",
            ),
            ("pt-BR", "portuguese", "portuguese"),
            ("ภาษาไทย", "lang-42e72492eb", "thai"),
            ("Bahasa Indonesia", "bahasaindonesia", "indonesian"),
            ("bahasaindonesia", "bahasaindonesia", "indonesian"),
        ] {
            assert_eq!(historical_key(&lang_normalize(name)), old, "{name}");
            assert_eq!(canonical_lang_key(name), new, "{name}");
            if old != new {
                assert!(historical_cache_file_names("English", new)
                    .contains(&format!("english_{old}.json")));
            }
        }
    }

    #[test]
    fn short_label_uses_uppercase_iso_639_1_or_language_name() {
        assert_eq!(short_label("Korean"), "KO");
        assert_eq!(short_label("English"), "EN");
        assert_eq!(short_label("Japanese"), "JA");
        assert_eq!(short_label("Chinese Simplified"), "ZH-CN");
        assert_eq!(short_label("Chinese Traditional"), "ZH-TW");
        // Languages outside the tested subset still resolve via ISO 639-1.
        assert_eq!(short_label("Finnish"), "FI");
        assert_eq!(short_label("Swahili"), "SW");
        assert_eq!(short_label("Welsh"), "CY");
        assert_eq!(short_label("fi"), "FI");
        // Languages without an ISO 639-1 code fall back to their name.
        assert_eq!(short_label("Toki Pona"), "Toki Pona");
    }
}
