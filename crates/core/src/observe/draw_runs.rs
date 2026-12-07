//! Draw-run folding for typewriter glyph streams and multi-line/fragment
//! joining in observer snapshots.

use super::sightings::window_strings;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Fold draw-only typewriter sightings. Version 2's `b` was a position in
/// the flush queue. New draws carry a stable bitmap id in `bitmap`; old
/// snapshots can use an unambiguous window class and position on that map.
type DrawSlot = (u64, String, Option<u64>, i64, i64);

#[derive(Debug, Default)]
pub(crate) struct DrawRuns {
    pub(super) frame: u64,
    last_tick: Option<u64>,
    scene: String,
    scene_epoch: u64,
    slots: HashMap<DrawSlot, (u64, String)>,
    // None marks a text that has separate evidence somewhere else in the session.
    origins: HashMap<String, Option<DrawSlot>>,
    message_text: bool,
    /// One typing run per message page and baseline. The contents bitmap is
    /// the page: a window that moves to the next page draws into a new bitmap.
    message_rows: BTreeMap<(Option<u64>, i64), GlyphRow>,
}

#[derive(Debug)]
struct GlyphRow {
    frame: u64,
    first_x: i64,
    last_x: i64,
    text: String,
}

impl DrawRuns {
    /// Advance the logical flush clock. When the plugin's monotonic `tick` is
    /// present, advance by the elapsed flush count so slots age identically
    /// whether quiet flushes were skipped or recorded. Fall back to counting
    /// snapshots when `tick` is absent or goes backwards (legacy feeds, restarts).
    fn advance_frame(&mut self, tick: Option<u64>) -> u64 {
        let step = match (self.last_tick, tick) {
            (Some(prev), Some(curr)) if curr > prev => curr - prev,
            _ => 1,
        };
        self.last_tick = tick;
        self.frame = self.frame.saturating_add(step);
        self.frame
    }

    pub(crate) fn normalize(&mut self, body: &mut Value) -> BTreeSet<String> {
        let scene = format!("{}:{}", body["scene"], body["mapId"]);
        if self.scene != scene {
            self.slots.clear();
            self.message_text = false;
            self.message_rows.clear();
            self.scene = scene;
            self.scene_epoch += 1;
        }
        let frame = self.advance_frame(body.get("tick").and_then(Value::as_u64));
        self.slots
            .retain(|_, (last, _)| frame.saturating_sub(*last) <= 8);
        let has_message = body["windows"].as_array().is_some_and(|windows| {
            windows.iter().any(|window| {
                window["w"] == "Window_Message"
                    && if body["rendered_windows"] == true {
                        window["message_state"] == true
                    } else {
                        window["text"].as_str().is_some_and(|text| !text.is_empty())
                    }
            })
        });
        // Stock MV/MZ exposes the full, already converted message while
        // rasterizing it. Its glyphs (including the flush that closes the
        // window) provide no additional string.
        let message_text = self.message_text || has_message;
        self.message_text = has_message;

        let mut superseded = BTreeSet::new();
        for seen in window_strings(body) {
            self.origins.insert(seen.text, None);
        }
        let mut frame_slots = HashMap::<_, HashSet<_>>::new();
        if let Some(raw) = body["drawn"].as_array() {
            for draw in raw {
                if let Some(owner) = draw["w"].as_str() {
                    frame_slots
                        .entry(owner.to_owned())
                        .or_default()
                        .insert(draw["b"].as_u64());
                }
            }
        }

        if message_text {
            self.message_rows.clear();
        } else if frame_slots
            .get("Window_Message")
            .is_some_and(|ids| ids.len() == 1)
        {
            self.join_message_glyphs(body, frame, &mut superseded);
        }

        // Use assembled lines for coverage. Keep whole raw arguments for the
        // backstop, since its matcher receives the argument to one drawText.
        let key = if body["lines"].is_array() {
            "lines"
        } else {
            "drawn"
        };
        // Only the assembled lines are re-read as lines. The backstop matcher
        // receives the argument of one drawText, so raw draws must stay raw.
        let mut whole: Vec<String> = Vec::new();
        if key == "lines" {
            if let Some(rows) = body[key].as_array_mut() {
                *rows = join_lines(std::mem::take(rows));
            }
            // The monitor's per-window rows hold the same pieces as the lines it
            // assembled. Once a piece sits inside a line the page really drew, it
            // is not a line of its own. Taken here, because the pass below
            // drops these rows whenever the core's own line is on screen.
            whole = body[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["w"].as_str().is_some_and(message_window))
                .filter_map(|row| row["t"].as_str())
                .filter(|text| text.chars().count() > 1)
                .map(str::to_owned)
                .collect();
        }
        if let Some(rows) = body[key].as_array_mut() {
            rows.retain(|row| {
                let Some(text) = row["t"].as_str() else {
                    return false;
                };
                let owner = row["w"].as_str().unwrap_or("Bitmap");
                if owner == "Window_Message" && message_text {
                    return false;
                }
                if let (Some(x), Some(y)) = (row["x"].as_i64(), row["y"].as_i64()) {
                    let bitmap = row["bitmap"].as_u64();
                    if bitmap.is_some()
                        || (owner != "Bitmap"
                            && frame_slots.get(owner).is_none_or(|ids| ids.len() <= 1))
                    {
                        let slot = (self.scene_epoch, owner.to_owned(), bitmap, x, y);
                        let origin = self
                            .origins
                            .entry(text.to_owned())
                            .or_insert_with(|| Some(slot.clone()));
                        if origin.as_ref().is_some_and(|previous| previous != &slot) {
                            *origin = None;
                        }
                        if let Some((last, previous)) = self.slots.get_mut(&slot) {
                            let same_frame = *last == frame;
                            *last = frame;
                            if text == previous {
                                return true;
                            }
                            if text.starts_with(previous.as_str()) && !previous.trim().is_empty() {
                                superseded.insert(std::mem::replace(previous, text.to_owned()));
                            } else if same_frame
                                && previous.starts_with(text)
                                && !text.trim().is_empty()
                            {
                                superseded.insert(text.to_owned());
                                return false;
                            } else {
                                *previous = text.to_owned();
                            }
                        } else {
                            self.slots.insert(slot, (frame, text.to_owned()));
                        }
                    }
                }
                true
            });
            superseded.retain(|text| self.origins.get(text).is_none_or(Option::is_some));
            rows.retain(|row| {
                row["t"]
                    .as_str()
                    .is_some_and(|text| !superseded.contains(text))
            });
        }
        if key == "lines" {
            let kept: HashSet<_> = body["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|row| row["t"].as_str().map(str::to_owned))
                .collect();
            if let Some(raw) = body["drawn"].as_array_mut() {
                raw.retain(|row| {
                    let Some(text) = row["t"].as_str() else {
                        return false;
                    };
                    (!message_text || row["w"] != "Window_Message")
                        && !superseded.contains(text)
                        && (text.chars().count() != 1 || kept.contains(text))
                });
            }
        }
        // The per-window rows carry no geometry, so the marker itself is what
        // tells one piece from the next here. Joined first, because a
        // head whose id is still to come is a piece of the line after it.
        if let Some(visible) = body["visible"].as_array_mut() {
            *visible = join_fragments(std::mem::take(visible));
        }
        if !whole.is_empty() {
            if let Some(visible) = body["visible"].as_array_mut() {
                visible.retain(|row| {
                    let class = row["cls"].as_str().unwrap_or_default();
                    let Some(text) = row["t"].as_str() else {
                        return true;
                    };
                    if !message_window(class) {
                        return true;
                    }
                    // A line's spacing carries no text of its own, and a piece of
                    // a line the page already reported is not a second line.
                    let piece = text.trim();
                    !piece.is_empty()
                        && whole
                            .iter()
                            .all(|line| line.trim() != piece && !line.contains(piece))
                });
            }
        }
        // The generic window fallback may repeat a partial bitmap row.
        if let Some(visible) = body["visible"].as_array_mut() {
            visible.retain(|row| {
                row.get("w").is_some()
                    || row["window"] != "menu"
                    || row["t"]
                        .as_str()
                        .is_none_or(|text| !superseded.contains(text))
            });
        }
        superseded
    }

    /// A message the core draws one character at a time is one line, not
    /// thirty sightings. The core's own logical line is preferred (the caller
    /// drops these rows whenever it is on screen); this is the fallback for a
    /// core that has cleared `_textState` by the time the frame is sampled,
    /// when the only record of the page is its glyphs.
    fn join_message_glyphs(
        &mut self,
        body: &mut Value,
        frame: u64,
        superseded: &mut BTreeSet<String>,
    ) {
        // A page's glyphs keep their contents bitmap id on some MV builds and
        // lose it on others; both are the same line, and the id is what tells
        // one message page from the next drawn at the same height. A renderer
        // that reveals text a word at a time leaves 2–6 character pieces here
        // rather than single glyphs, and they belong to the line the same way.
        let is_message_glyph = |row: &Value| {
            row["w"] == "Window_Message"
                && row["t"]
                    .as_str()
                    .is_some_and(|text| !text.is_empty() && text.chars().count() <= 64)
                && row["x"].is_number()
                && row["y"].is_number()
        };
        self.message_rows
            .retain(|_, row| frame.saturating_sub(row.frame) <= 8);
        let mut glyphs: Vec<_> = body["drawn"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| is_message_glyph(row))
            .filter_map(|row| {
                Some((
                    row["y"].as_i64()?,
                    row["x"].as_i64()?,
                    row["s"].as_i64()?,
                    row["bitmap"].as_u64(),
                    row["t"].as_str()?,
                ))
            })
            .collect();
        if glyphs.is_empty() {
            return;
        }
        glyphs.sort_by_key(|&(y, x, _, bitmap, _)| (bitmap, y, x));
        let mut combined = BTreeMap::new();
        for (y, x, size, bitmap, text) in glyphs {
            let row = self
                .message_rows
                .entry((bitmap, y))
                .or_insert_with(|| GlyphRow {
                    frame,
                    first_x: x,
                    last_x: x,
                    text: String::new(),
                });
            let step = x.saturating_sub(row.last_x);
            // A marker whose id has not closed yet is the same line however far
            // the next glyph sits: a proportional font advances the marker's
            // wide glyphs further than the size times this step, and cutting a
            // marker in half reports a marked line as a missed one.
            if !row.text.is_empty()
                && (step <= 0
                    || (step > size.clamp(8, 128) * 3 / 2 && !marker_open(&row.text))
                    || row.text.chars().count() >= 400)
            {
                row.text.clear();
                row.first_x = x;
            }
            if !row.text.is_empty() {
                superseded.insert(row.text.clone());
            }
            row.text.push_str(text);
            row.frame = frame;
            row.last_x = x;
            let mut line = json!({"w": "Window_Message", "t": row.text, "x": row.first_x,
                                  "y": y, "s": size});
            if let Some(bitmap) = bitmap {
                line["bitmap"] = bitmap.into();
            }
            combined.insert((bitmap, y), line);
        }
        let joined: Vec<String> = combined
            .values()
            .map(|line| line["t"].as_str().unwrap_or("").to_owned())
            .collect();
        let lines = body["lines"].as_array_mut();
        if let Some(lines) = lines {
            // The assembled rows of the same page are pieces of these lines:
            // a per-glyph renderer reaches here with 2–6 character chunks, not
            // single glyphs, and both halves of a cut marker read as misses.
            lines.retain(|row| {
                row["w"] != "Window_Message"
                    || !joined
                        .iter()
                        .any(|line| row["t"].as_str().is_some_and(|text| line.contains(text)))
            });
            lines.extend(combined.into_values());
        } else if let Some(draws) = body["drawn"].as_array_mut() {
            draws.retain(|row| !is_message_glyph(row));
            draws.extend(combined.into_values());
        }
    }
}

/// The head of the marker-mode answer, repeated here because the observer must
/// not reach into the diagnostics module for every frame it reads.
const MARKER_HEAD: &str = "\u{27e6}EN\u{27e7}";
/// Marker ids are 12 letters, truncated to one more character than a label of
/// three or fewer, so an id shorter than this may still be open.
const MARKER_ID: usize = 12;

/// True when `text` ends inside a marker: an unclosed head, or an id of `A`–`P`
/// that the next glyph can still lengthen.
pub(super) fn marker_open(text: &str) -> bool {
    let Some(index) = text.rfind('\u{27e6}') else {
        return false;
    };
    let tail = &text[index..];
    if MARKER_HEAD.starts_with(tail) {
        return true;
    }
    let Some(id) = tail.strip_prefix(MARKER_HEAD) else {
        return false;
    };
    !id.is_empty() && id.len() < MARKER_ID && id.bytes().all(|byte| (b'A'..=b'P').contains(&byte))
}

/// True for a window whose draws are a wrapped page of text, where one
/// baseline of one contents bitmap is one line the core wrapped: a message, a
/// scroll, a battle log, a choice list, or a plugin's relative of one.
pub(super) fn message_window(window: &str) -> bool {
    ["Message", "ScrollText", "BattleLog", "ChoiceList"]
        .iter()
        .any(|part| window.contains(part))
}

/// One drawn line of a message page, collected across the frame's draws.
struct Line {
    slot: usize,
    left: i64,
    pieces: Vec<(i64, String)>,
}

/// Re-read a page of text from the draws that made it, one line per baseline.
///
/// The monitor joins a glyph run only while each glyph advances about one font
/// size, and a proportional font puts a marker's wide glyphs further apart than
/// that: the run stops in the middle of the marker, half of it reads as a line
/// the extractor never produced, and the rest of the page reads as words no
/// data file holds. Estimating the step again here fails the same way, because
/// the recorded font size is not the advance. What a draw really does carry is
/// the page (its contents bitmap) and the baseline, and in a window that wraps
/// text those two are the line.
pub(super) fn join_lines(rows: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(rows.len());
    let mut lines: BTreeMap<(String, Option<u64>, i64), Line> = BTreeMap::new();
    for row in rows {
        let keyed = row["w"]
            .as_str()
            .filter(|window| message_window(window))
            .and_then(|_| {
                let text = row["t"].as_str().filter(|text| !text.is_empty())?;
                let x = row["x"].as_i64()?;
                let y = row["y"].as_i64()?;
                Some((
                    (
                        row["w"].as_str().unwrap_or_default().to_owned(),
                        row["bitmap"].as_u64(),
                        y,
                    ),
                    (x, text.to_owned()),
                ))
            });
        let Some((key, (x, text))) = keyed else {
            out.push(row);
            continue;
        };
        let slot = out.len();
        let line = lines.entry(key).or_insert_with(|| {
            out.push(row.clone());
            Line {
                slot,
                left: x,
                pieces: Vec::new(),
            }
        });
        if x < line.left {
            line.left = x;
            out[line.slot] = row.clone();
        }
        line.pieces.push((x, text));
    }
    for mut line in lines.into_values().filter(|line| line.pieces.len() > 1) {
        line.pieces.sort_by_key(|(x, _)| *x);
        let mut text = String::new();
        for (_, piece) in line.pieces {
            if text.chars().count() + piece.chars().count() > 400 {
                break;
            }
            text.push_str(&piece);
        }
        out[line.slot]["t"] = text.into();
    }
    out
}

/// True when every character of `text` is a marker character: the brackets of
/// the head, or one of the id letters `A`–`P`.
fn marker_piece(text: &str) -> bool {
    let text = text.trim_end();
    !text.is_empty()
        && text
            .chars()
            .all(|ch| ch == '\u{27e6}' || ch == '\u{27e7}' || ('A'..='P').contains(&ch))
}

/// Fold a piece into the line before it while that line is still inside a
/// marker.
///
/// The per-window rows of a frame carry no geometry, so the marker itself is the
/// only thing that says whether the next row continues this one. A piece of a
/// marker id is not a word no data file holds: it is the answer the injector
/// wrote, cut in half by an observer that stopped the run mid-marker.
pub(super) fn join_fragments(rows: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(rows.len());
    for row in rows {
        let joined = out.last_mut().is_some_and(|line| join_fragment(line, &row));
        if joined {
            continue;
        }
        out.push(row);
    }
    out
}

fn join_fragment(line: &mut Value, next: &Value) -> bool {
    let (Some(text), Some(tail)) = (line["t"].as_str(), next["t"].as_str()) else {
        return false;
    };
    if line["cls"] != next["cls"]
        || !message_window(line["cls"].as_str().unwrap_or_default())
        || !marker_open(text)
        || !marker_piece(tail)
        || text.chars().count() + tail.chars().count() > 400
    {
        return false;
    }
    let joined = format!("{text}{tail}");
    line["t"] = joined.into();
    true
}
