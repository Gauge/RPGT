//! Text fit for VX Ace, applied when the data is written: messages and help
//! texts are wrapped at word boundaries to the width the stock windows draw
//! them in. Nothing is shortened and no window is resized; what still does
//! not fit is counted as overflow.
//!
//! Widths come from the game's own font when its `Fonts/` folder holds the
//! face the scripts name, else from the bundled Latin fallback.

use std::path::Path;

/// VX Ace's stock screen and window geometry (`Window_Base#standard_padding`
/// is 12 on each side of a 544-wide window).
const SCREEN_WIDTH: f32 = 544.0;
const CONTENTS_WIDTH: f32 = SCREEN_WIDTH - 24.0;
/// `Window_Message#new_line_x` with a face graphic.
const FACE_WIDTH: f32 = 112.0;
/// `Window_Help` and `Window_ScrollText` draw from x = 4.
const TEXT_X: f32 = 4.0;
const ICON_WIDTH: f32 = 24.0;
const DEFAULT_SIZE: f32 = 24.0;
const DEFAULT_FONT: &str = "VL Gothic";
/// Rendering differs a little from the font's advances; keep a margin.
const MARGIN: f32 = 4.0;

/// Where a text is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    /// A Show Text line; `face` when the message shows a face graphic.
    Message { face: bool },
    /// A Show Scrolling Text line.
    Scroll,
    /// A database description in the two-line help window.
    Help,
    /// A Show Choices label: the window grows to the widest label.
    Choice,
}

impl Slot {
    fn width(self) -> f32 {
        match self {
            Slot::Message { face: false } => CONTENTS_WIDTH,
            Slot::Message { face: true } => CONTENTS_WIDTH - FACE_WIDTH,
            Slot::Scroll | Slot::Help => CONTENTS_WIDTH - TEXT_X,
            // Window_ChoiceList: label plus item padding (8) inside the window.
            Slot::Choice => CONTENTS_WIDTH - 8.0,
        }
    }

    fn max_lines(self) -> Option<usize> {
        match self {
            Slot::Help => Some(2),
            Slot::Choice => Some(1),
            _ => None,
        }
    }

    fn wraps(self) -> bool {
        !matches!(self, Slot::Choice)
    }
}

pub(crate) struct Metrics {
    face: Option<FaceData>,
    pub size: f32,
    /// Where the widths come from, for the log.
    pub source: String,
}

struct FaceData {
    bytes: Vec<u8>,
    advances: std::sync::Mutex<std::collections::HashMap<char, Option<f32>>>,
}

impl FaceData {
    fn new(bytes: Vec<u8>) -> FaceData {
        FaceData {
            bytes,
            advances: Default::default(),
        }
    }

    /// The advance in em, or None when the face has no glyph for `ch`.
    fn advance(&self, ch: char) -> Option<f32> {
        let mut advances = self.advances.lock().unwrap_or_else(|e| e.into_inner());
        *advances.entry(ch).or_insert_with(|| {
            let face = ttf_parser::Face::parse(&self.bytes, 0).ok()?;
            let glyph = face.glyph_index(ch)?;
            let advance = face.glyph_hor_advance(glyph)?;
            Some(f32::from(advance) / f32::from(face.units_per_em()))
        })
    }
}

/// Characters drawn a full em wide when the face has no glyph for them.
fn is_wide(ch: char) -> bool {
    matches!(ch as u32,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF | 0xA960..=0xA97F | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6 | 0x20000..=0x3FFFD)
}

/// The font settings the game's scripts make, read from the script sources.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct FontSettings {
    pub names: Vec<String>,
    pub size: Option<f32>,
}

/// The last `Font.default_size` / `Font.default_name` assignment wins, as
/// scripts run in order. Commented lines are skipped.
pub(crate) fn font_settings<'a>(scripts: impl IntoIterator<Item = &'a str>) -> FontSettings {
    static SIZE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^\s*Font\.default_size\s*=\s*(\d+)\s*(?:#.*)?$").expect("size pattern")
    });
    static NAME: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^\s*Font\.default_name\s*=\s*(.+?)\s*(?:#.*)?$").expect("name pattern")
    });
    static QUOTED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#""([^"]+)"|'([^']+)'"#).expect("quoted pattern")
    });
    let mut settings = FontSettings::default();
    for script in scripts {
        let mut block = false;
        for line in script.lines() {
            if line.starts_with("=begin") {
                block = true;
            } else if line.starts_with("=end") {
                block = false;
                continue;
            }
            if block {
                continue;
            }
            if let Some(size) = SIZE.captures(line) {
                if let Some(size) = size[1]
                    .parse()
                    .ok()
                    .filter(|&size: &f32| (6.0..=96.0).contains(&size))
                {
                    settings.size = Some(size);
                }
            } else if let Some(name) = NAME.captures(line) {
                let names: Vec<String> = QUOTED
                    .captures_iter(&name[1])
                    .filter_map(|c| c.get(1).or_else(|| c.get(2)))
                    .map(|m| m.as_str().to_owned())
                    .collect();
                if !names.is_empty() {
                    settings.names = names;
                }
            }
        }
    }
    settings
}

fn family_names(bytes: &[u8]) -> Vec<String> {
    let Ok(face) = ttf_parser::Face::parse(bytes, 0) else {
        return Vec::new();
    };
    face.names()
        .into_iter()
        .filter(|name| {
            matches!(
                name.name_id,
                ttf_parser::name_id::FAMILY | ttf_parser::name_id::FULL_NAME
            )
        })
        .filter_map(|name| name.to_string())
        .collect()
}

impl Metrics {
    /// Metrics for a game: its scripts' font settings, measured with the
    /// matching face from the game's `Fonts/` folder when there is one.
    pub(crate) fn for_game(root: &Path, settings: &FontSettings) -> Metrics {
        let size = settings.size.unwrap_or(DEFAULT_SIZE);
        let wanted: Vec<String> = if settings.names.is_empty() {
            vec![DEFAULT_FONT.to_owned()]
        } else {
            settings.names.clone()
        };
        let folder = std::fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("fonts")
                    && entry.path().is_dir()
            })
            .map(|entry| entry.path());
        let fonts: Vec<(String, Vec<u8>)> = folder
            .and_then(|folder| std::fs::read_dir(folder).ok())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                name.ends_with(".ttf") || name.ends_with(".otf")
            })
            .filter(|entry| {
                entry
                    .metadata()
                    .is_ok_and(|m| m.is_file() && m.len() < 64 << 20)
            })
            .filter_map(|entry| {
                Some((
                    entry.file_name().to_string_lossy().into_owned(),
                    std::fs::read(entry.path()).ok()?,
                ))
            })
            .collect();
        for name in &wanted {
            for (file, bytes) in &fonts {
                if family_names(bytes)
                    .iter()
                    .any(|family| family.eq_ignore_ascii_case(name))
                {
                    return Metrics {
                        face: Some(FaceData::new(bytes.clone())),
                        size,
                        source: format!("the game's font {file}"),
                    };
                }
            }
        }
        Metrics::fallback(size)
    }

    pub(crate) fn fallback(size: f32) -> Metrics {
        Metrics {
            face: Some(FaceData::new(crate::fonts::LATIN.to_vec())),
            size,
            source: "the bundled fallback font".into(),
        }
    }

    fn char_width(&self, ch: char, size: f32) -> f32 {
        match self.face.as_ref().and_then(|face| face.advance(ch)) {
            Some(em) => em * size,
            None if is_wide(ch) => size,
            None => size * 0.6,
        }
    }
}

/// The byte length of the escape code at the start of `text` (which starts
/// with `\`): `\\`, a one-character control such as `\{` or `\.`, or a
/// letter code with an optional `[argument]` or `<argument>`. An argument may
/// hold spaces, so the whole code is one unit for wrapping.
fn code_len(text: &str) -> usize {
    let rest = &text[1..];
    let Some(first) = rest.chars().next() else {
        return 1;
    };
    if !first.is_ascii_alphabetic() {
        return 1 + first.len_utf8();
    }
    let letters = rest
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(rest.len());
    let after = &rest[letters..];
    let argument = match after.chars().next() {
        Some('[') => after.find(']').map_or(0, |end| end + 1),
        Some('<') => after.find('>').map_or(0, |end| end + 1),
        _ => 0,
    };
    1 + letters + argument
}

/// The drawn width of a code, and its effect on the font size.
fn code_width(metrics: &Metrics, code: &str, size: &mut f32) -> f32 {
    let body = &code[1..];
    match body {
        "{" => {
            *size = (*size + 8.0).min(64.0);
            0.0
        }
        "}" => {
            *size = (*size - 8.0).max(16.0);
            0.0
        }
        "\\" => metrics.char_width('\\', *size),
        _ => {
            let name: String = body
                .chars()
                .take_while(char::is_ascii_alphabetic)
                .collect::<String>()
                .to_ascii_uppercase();
            let bracketed = body[name.len()..].starts_with('[');
            match name.as_str() {
                "I" => ICON_WIDTH,
                // An actor or party member's name, a variable, the currency
                // unit: their text is not known here. `\n<name>` is a name
                // box drawn outside the message.
                "N" | "P" if bracketed => 6.0 * metrics.char_width('n', *size),
                "V" => 4.0 * metrics.char_width('0', *size),
                "G" => 2.0 * metrics.char_width('G', *size),
                _ => 0.0,
            }
        }
    }
}

/// One measured piece of a line: drawn width, and the font size after it.
fn measure(metrics: &Metrics, text: &str, mut size: f32) -> (f32, f32) {
    let mut width = 0.0;
    let mut index = 0;
    while let Some(ch) = text[index..].chars().next() {
        if ch == '\\' {
            let length = code_len(&text[index..]);
            width += code_width(metrics, &text[index..index + length], &mut size);
            index += length;
        } else {
            width += metrics.char_width(ch, size);
            index += ch.len_utf8();
        }
    }
    (width, size)
}

/// The drawn width of a single-line text.
#[cfg(test)]
fn width(metrics: &Metrics, text: &str) -> f32 {
    measure(metrics, text, metrics.size).0
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Fitted {
    pub text: String,
    /// Line breaks added.
    pub breaks: usize,
    /// Still wider than its slot, or more lines than it has.
    pub overflow: bool,
}

/// Scripts written without spaces between words: a line may break between
/// any two of their characters.
fn breaks_anywhere(ch: char) -> bool {
    is_wide(ch) || matches!(ch as u32, 0x0E00..=0x0E7F | 0x3000..=0x30FF | 0xFF61..=0xFF9F)
}

/// Characters a line must not start with: closing brackets, sentence and
/// clause marks, small kana, Thai marks that combine with the letter before.
fn no_line_start(ch: char) -> bool {
    "、。，．・：；？！ー―…‥」』）］｝〕〉》】〙〗〟’”ゝゞヽヾぁぃぅぇぉっゃゅょゎゕゖァィゥェォッャュョヮヵヶ々〻,.!?:;)]}%"
        .contains(ch)
        || matches!(ch as u32, 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E)
}

/// Characters a line must not end with: opening brackets, Thai leading vowels.
fn no_line_end(ch: char) -> bool {
    "「『（［｛〔〈《【〘〖〝‘“([{".contains(ch) || matches!(ch as u32, 0x0E40..=0x0E44)
}

/// A paragraph cut into the pieces a line may break between, each with the
/// spaces before it. A line break replaces those spaces.
fn pieces(paragraph: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut gap_start = 0;
    let mut start = 0;
    let mut index = 0;
    // The last character of the current piece, and where the codes right
    // after it begin: a break goes before those codes, so a colour or an
    // icon stays with the text it precedes.
    let mut last: Option<char> = None;
    let mut codes_at: Option<usize> = None;
    while let Some(ch) = paragraph[index..].chars().next() {
        if ch == ' ' {
            if start < index {
                out.push((&paragraph[gap_start..start], &paragraph[start..index]));
                gap_start = index;
            }
            index += 1;
            start = index;
            last = None;
            codes_at = None;
            continue;
        }
        if ch == '\\' {
            codes_at.get_or_insert(index);
            index += code_len(&paragraph[index..]);
            continue;
        }
        if let Some(previous) = last {
            let at = codes_at.unwrap_or(index);
            if start < at
                && (breaks_anywhere(previous) || breaks_anywhere(ch))
                && !no_line_end(previous)
                && !no_line_start(ch)
            {
                out.push((&paragraph[gap_start..start], &paragraph[start..at]));
                gap_start = at;
                start = at;
            }
        }
        last = Some(ch);
        codes_at = None;
        index += ch.len_utf8();
    }
    // Trailing spaces stay with the last piece's line, never a line of their own.
    if start < index || gap_start < index {
        out.push((
            &paragraph[gap_start..start.min(index)],
            &paragraph[start.min(index)..],
        ));
    }
    out
}

/// Wrap `text` to its slot: at spaces, and between the characters of
/// scripts written without them. Existing line breaks stay, escape codes are
/// never split, and a piece too wide for a line of its own is kept whole and
/// counted as overflow.
pub(crate) fn fit(metrics: &Metrics, slot: Slot, text: &str) -> Fitted {
    let limit = slot.width() - MARGIN;
    let mut out = String::new();
    let mut breaks = 0;
    let mut overflow = false;
    let mut lines = 0;
    let mut size = metrics.size;
    for (index, paragraph) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        lines += 1;
        if !slot.wraps() {
            let (drawn, after) = measure(metrics, paragraph, size);
            size = after;
            overflow |= drawn > limit;
            out.push_str(paragraph);
            continue;
        }
        let mut line_width = 0.0;
        let mut line_empty = true;
        for (gap, piece) in pieces(paragraph) {
            let (gap_width, _) = measure(metrics, gap, size);
            let (drawn, after) = measure(metrics, piece, size);
            if !line_empty && !piece.is_empty() && line_width + gap_width + drawn > limit {
                out.push('\n');
                breaks += 1;
                lines += 1;
                line_width = 0.0;
            } else {
                out.push_str(gap);
                line_width += gap_width;
            }
            out.push_str(piece);
            line_width += drawn;
            line_empty &= piece.is_empty();
            overflow |= line_width > limit;
            size = after;
        }
    }
    if slot.max_lines().is_some_and(|max| lines > max) {
        overflow = true;
    }
    Fitted {
        text: out,
        breaks,
        overflow,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_messages_to_the_window_and_keeps_codes() {
        let metrics = Metrics::fallback(24.0);
        let long = "\\C[2]Harold\\C[0] walked all the way to the old lighthouse \
                    before the storm finally reached the harbour town.";
        let plain = fit(&metrics, Slot::Message { face: false }, long);
        assert!(plain.breaks >= 1 && !plain.overflow, "{plain:?}");
        assert_eq!(plain.text.replace('\n', " "), long);
        for line in plain.text.split('\n') {
            assert!(width(&metrics, line) <= CONTENTS_WIDTH - MARGIN, "{line}");
        }
        // A face graphic leaves less room: at least as many breaks.
        let face = fit(&metrics, Slot::Message { face: true }, long);
        assert!(face.breaks >= plain.breaks);
        // Short text is untouched.
        let short = fit(&metrics, Slot::Message { face: true }, "Hello there.");
        assert_eq!(
            short,
            Fitted {
                text: "Hello there.".into(),
                breaks: 0,
                overflow: false
            }
        );
    }

    #[test]
    fn counts_overflow_without_shortening() {
        let metrics = Metrics::fallback(24.0);
        let word = "W".repeat(60);
        let fitted = fit(&metrics, Slot::Message { face: false }, &word);
        assert!(fitted.overflow);
        assert_eq!(fitted.text, word);
        let help = "one two three four five six seven eight nine ten ".repeat(6);
        assert!(fit(&metrics, Slot::Help, help.trim()).overflow);
        assert!(fit(&metrics, Slot::Choice, &"Choice ".repeat(20)).overflow);
        assert!(!fit(&metrics, Slot::Choice, "Yes").overflow);
    }

    #[test]
    fn wraps_text_without_spaces_between_characters() {
        let metrics = Metrics::fallback(24.0);
        let text =
            "あいうえおかきくけこさしすせそたちつてとなにぬねのはひふへほまみむめも、やゆよ。";
        let fitted = fit(&metrics, Slot::Message { face: false }, text);
        assert!(fitted.breaks >= 1 && !fitted.overflow, "{fitted:?}");
        assert_eq!(fitted.text.replace('\n', ""), text);
        for line in fitted.text.split('\n') {
            assert!(width(&metrics, line) <= CONTENTS_WIDTH - MARGIN, "{line}");
            assert!(!line.starts_with(['、', '。']), "{line}");
        }
        // Codes between characters stay whole.
        let coded = "\\C[2]あいうえおかきくけこ\\C[0]さしすせそたちつてとなにぬねのはひふへほ\\I[3]まみむめも";
        let fitted = fit(&metrics, Slot::Message { face: true }, coded);
        assert_eq!(fitted.text.replace('\n', ""), coded);
        assert!(fitted.text.split('\n').all(|line| {
            let opened = line.matches('[').count();
            opened == line.matches(']').count()
        }));
    }

    #[test]
    fn codes_with_spaces_and_trailing_spaces_do_not_break() {
        let metrics = Metrics::fallback(24.0);
        let named = "\\n<Name With Several Spaces In It>Hello there, this line is long \
                     enough to need wrapping in the window.";
        let fitted = fit(&metrics, Slot::Message { face: false }, named);
        assert!(fitted
            .text
            .starts_with("\\n<Name With Several Spaces In It>Hello"));
        assert_eq!(fitted.text.replace('\n', " "), named);
        let trailing = fit(&metrics, Slot::Message { face: false }, "Short line.   ");
        assert_eq!(trailing.text, "Short line.   ");
        assert_eq!(trailing.breaks, 0);
        let long = format!("{} ", "word ".repeat(30).trim_end());
        let fitted = fit(&metrics, Slot::Message { face: false }, &long);
        assert!(!fitted.text.ends_with("\n "), "{:?}", fitted.text);
        assert!(!fitted.text.contains("\n\n"));
    }

    #[test]
    fn codes_take_their_drawn_width() {
        let metrics = Metrics::fallback(24.0);
        assert_eq!(width(&metrics, "\\C[3]\\.\\|"), 0.0);
        assert_eq!(width(&metrics, "\\I[12]"), ICON_WIDTH);
        assert!(width(&metrics, "\\{A") > width(&metrics, "A"));
    }

    #[test]
    fn reads_font_settings_from_scripts() {
        let scripts = [
            "Font.default_name = [\"VL Gothic\", \"Arial\"]\nFont.default_size = 22\n",
            "# Font.default_size = 30\n=begin\nFont.default_size = 40\n=end\n",
            "  Font.default_size = 20 # smaller\n",
            // Out of range: keeps the size before it.
            "Font.default_size = 400\n",
        ];
        assert_eq!(
            font_settings(scripts),
            FontSettings {
                names: vec!["VL Gothic".into(), "Arial".into()],
                size: Some(20.0),
            }
        );
        assert_eq!(font_settings(["x = 1"]), FontSettings::default());
    }
}
