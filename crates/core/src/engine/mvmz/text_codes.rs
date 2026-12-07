//! MV/MZ token grammar and plugin choice conditions.

use std::ops::Range;

pub(in crate::engine) use crate::codes::TEXT_CODES;

pub(super) fn has_name_boxes(game: &crate::detect::Game) -> bool {
    super::plugins::read(game).is_some_and(|entries| {
        entries.iter().any(|entry| {
            super::plugins_meta::enabled(entry)
                && entry["name"]
                    .as_str()
                    .is_some_and(|name| name.rsplit(['/', '\\']).next() == Some("YEP_MessageCore"))
        })
    })
}

pub(crate) struct NameBox<'a> {
    token: &'a str,
    body: &'a str,
    range: Range<usize>,
}

impl<'a> NameBox<'a> {
    fn parse(token: &'a str, range: Range<usize>) -> Option<Self> {
        let (head, body) = token.split_once('<')?;
        let code = head.strip_prefix('\\')?.as_bytes();
        match code {
            [b'n' | b'N'] | [b'n' | b'N', b'1'..=b'5' | b'c' | b'C' | b'r' | b'R'] => (),
            _ => return None,
        }
        let body = body.strip_suffix('>')?;
        (!body.contains('<') && !body.chars().any(|ch| ch.is_control() && ch != '\t'))
            .then_some(Self { token, body, range })
    }

    fn literal_ranges(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        let mut from = 0;
        crate::codes::matches(self.body)
            .map(|code| (code.start(), code.end()))
            .chain(std::iter::once((self.body.len(), self.body.len())))
            .filter_map(move |(start, end)| {
                let literal = from..start;
                from = end;
                (!literal.is_empty()).then_some(literal)
            })
    }

    pub(crate) fn literal(&self) -> String {
        self.literal_ranges()
            .map(|range| &self.body[range])
            .collect::<String>()
            .trim()
            .to_owned()
    }

    pub(super) fn subject(&self) -> Option<&str> {
        let mut reference = None;
        for code in crate::codes::matches(self.body) {
            let name = code.as_str().split_once('[').map(|(name, _)| name)?;
            if matches!(
                name.to_ascii_uppercase().as_str(),
                r"\C" | r"\OC" | r"\OW" | r"\FS"
            ) {
                continue;
            }
            if !name.eq_ignore_ascii_case(r"\N") || reference.replace(code.as_str()).is_some() {
                return None;
            }
        }
        reference.filter(|_| self.literal().is_empty())
    }

    pub(super) fn has_dynamic_text(&self) -> bool {
        crate::codes::matches(self.body).any(|code| {
            let name = code.as_str().split('[').next().unwrap_or_default();
            [r"\N", r"\P", r"\V", r"\G"]
                .iter()
                .any(|code| name.eq_ignore_ascii_case(code))
        })
    }

    pub(super) fn precedence(&self) -> u8 {
        // YEP_MessageCore applies these replacements in this order, with
        // each match refreshing the same window.
        match self.token.as_bytes()[2].to_ascii_lowercase() {
            b'1' => 1,
            b'2' => 2,
            b'3' => 3,
            b'c' => 4,
            b'4' => 5,
            b'5' => 6,
            b'r' => 7,
            _ => 0,
        }
    }

    fn frame(&self) -> String {
        let mut frame = self.token[..self.token.len() - self.body.len() - 1].to_owned();
        for code in crate::codes::matches(self.body) {
            frame.push_str(code.as_str());
            frame.push('\0');
        }
        if self
            .literal_ranges()
            .any(|range| !self.body[range].trim().is_empty())
        {
            frame.push('\u{1}');
        }
        frame.push('>');
        frame
    }

    fn render(&self, target: &str) -> Option<String> {
        let target = target.trim();
        if !is_name_box_label(target) {
            return None;
        }
        let plain: String = self
            .literal_ranges()
            .map(|range| &self.body[range])
            .collect();
        let literal = plain.trim();
        if literal.is_empty() {
            return None;
        }
        if target == literal {
            return Some(self.token.to_owned());
        }
        let start = plain.len() - plain.trim_start().len();
        let end = start + literal.len();
        let source_len = literal.chars().count();
        let offsets: Vec<_> = target
            .char_indices()
            .map(|(offset, _)| offset)
            .chain([target.len()])
            .collect();
        let mut rendered = self.token[..self.token.len() - self.body.len() - 1].to_owned();
        let mut letters = 0;
        let mut from = 0;
        let mut target_start = 0;
        let mut position = 0;
        // A name can switch colour in the middle. Preserve those code
        // boundaries in order, scaling their offsets to the new name length.
        for span in self.literal_ranges() {
            let keep = start.saturating_sub(position).min(span.len());
            let stop = end.saturating_sub(position).min(span.len());
            position += span.len();
            if keep >= stop {
                continue;
            }
            let replace = span.start + keep..span.start + stop;
            rendered.push_str(&self.body[from..replace.start]);
            letters += self.body[replace.clone()].chars().count();
            let target_end = offsets[letters * (offsets.len() - 1) / source_len];
            rendered.push_str(&target[target_start..target_end]);
            target_start = target_end;
            from = replace.end;
        }
        rendered.push_str(&self.body[from..]);
        rendered.push('>');
        Some(rendered)
    }
}

pub(crate) fn is_name_box_label(target: &str) -> bool {
    let target = target.trim();
    !target.is_empty()
        && !target.contains(['<', '>'])
        && !target.chars().any(char::is_control)
        && crate::codes::matches(target).next().is_none()
}

pub(crate) fn name_boxes(text: &str) -> impl Iterator<Item = NameBox<'_>> {
    crate::codes::matches(text).filter_map(|code| NameBox::parse(code.as_str(), code.range()))
}

pub(crate) fn translate_name_boxes<'a>(
    source: &str,
    answer: &str,
    lookup: impl Fn(&str) -> Option<&'a str>,
) -> String {
    let mut translated = answer.to_owned();
    let boxes: Vec<_> = name_boxes(source).zip(name_boxes(answer)).collect();
    for (original, current) in boxes.into_iter().rev() {
        if original.frame() == current.frame() {
            let label = original.literal();
            if let Some(rendered) = lookup(&label).and_then(|name| original.render(name)) {
                translated.replace_range(current.range, &rendered);
            }
        }
    }
    translated
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{codes, scriptcheck};

    #[test]
    fn pause_has_no_bracket_argument() {
        let source = r"\![The lantern is still lit.]";
        let (masked, tokens) = codes::mask_codes(source);
        assert_eq!(tokens, [r"\!"]);
        assert_eq!(masked, "§1§[The lantern is still lit.]");
        assert!(scriptcheck::translation_ok(
            source,
            r"\![La linterna sigue encendida.]",
            "English",
            "Spanish"
        ));
        assert!(!scriptcheck::safe_to_inject(
            source,
            "[La linterna sigue encendida.]"
        ));
    }

    #[test]
    fn name_box_argument_is_a_single_protected_escape() {
        let source = r"\nr<\C[2]ミラ>明かりをつけてください。";
        let (masked, tokens) = codes::mask_codes(source);
        assert_eq!(tokens, [r"\nr<\C[2]ミラ>"]);
        assert_eq!(masked, "§1§明かりをつけてください。");
        let answer = r"\nr<\C[2]ミラ>Please turn on the light.";
        assert!(scriptcheck::translation_ok(
            source, answer, "Japanese", "English"
        ));
        assert!(!scriptcheck::safe_to_inject(
            source,
            r"\nrPlease turn on the light.\C[2]"
        ));
        assert!(!scriptcheck::safe_to_inject(
            source,
            r"\nr<Mira>Please turn on the light.\C[2]"
        ));
        assert_eq!(
            codes::display_text(r"\N2<Mira>Abre la puerta.").trim(),
            "Abre la puerta."
        );
        assert_eq!(codes::code_tokens(r"\N[1] opened the gate."), [r"\N[1]"]);
    }

    #[test]
    fn every_yep_variant_preserves_its_frame_and_embedded_codes() {
        for form in ["n", "n1", "n2", "n3", "nc", "n4", "n5", "nr"] {
            for command in [form.to_owned(), form.to_uppercase()] {
                let source = format!(r"\{command}< \OC[3]\C[0]エミ\C[2] >こんにちは。");
                let old = format!(r"\{command}< \OC[3]\C[0]エミ\C[2] >Hello.");
                let expected = format!(r"\{command}< \OC[3]\C[0]Emi\C[2] >Hello.");
                let target = translate_name_boxes(&source, &old, |name| {
                    assert_eq!(name, "エミ");
                    Some("Emi")
                });
                assert_eq!(target, expected);
                assert!(scriptcheck::safe_to_inject(&source, &target));
                assert_eq!(
                    codes::code_signature(&source),
                    codes::code_signature(&target)
                );
                assert!(!scriptcheck::safe_to_inject(
                    &source,
                    &target.replace("OC[3]", "OC[4]")
                ));
                assert!(!scriptcheck::safe_to_inject(
                    &source,
                    &target.replace("Emi", "")
                ));
                assert!(!scriptcheck::safe_to_inject(
                    &source,
                    &target.replace('>', "]")
                ));
                assert_eq!(translate_name_boxes(&source, &old, |_| Some("A>B")), old);
            }
        }
    }

    #[test]
    fn interleaved_formatting_keeps_the_whole_translated_name() {
        let source = r"\n<\C[0]メアリー \C[2]ジェーン\C[0]>\N1<\N[2]>";
        let target = translate_name_boxes(source, source, |name| {
            (name == "メアリー ジェーン").then_some("Mary Jane")
        });
        assert_eq!(target, r"\n<\C[0]Mary \C[2]Jane\C[0]>\N1<\N[2]>");
        assert!(scriptcheck::safe_to_inject(source, &target));
        assert!(name_boxes(r"\\n<Escaped>").next().is_none());
    }
}
