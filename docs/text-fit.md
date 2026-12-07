# Runtime text display

Code entry points: `assets/TranslatorTextFit.js`, `crates/core/src/engine/mvmz/textfit.rs`, `unity/RPGTTranslate/Fit.cs`, `unity/RPGTTranslate/Fonts.cs`

`inject` installs `js/plugins/TranslatorTextFit.js` into the working copy after the game's plugins in `plugins.js`. It fits bounded bitmap text, rich text blocks, and message windows using the settings in [Configuration](configuration.md).

## Cell widths

For bars or columns drawn inside a wider window where MV's `drawTextEx` omits a width, TextFit learns cell boundaries from right-aligned companion values drawn into `[x, x + maxWidth]` on the same row. It reserves room for the companion, including when a displaced companion gets a negative `maxWidth` (as in `drawCurrentAndMax`).

For rows with no companion value, set the hand-edit override `text_fit_cell_widths` (defaults to empty, along with `text_fit_excluded_windows`):

```json
"text_fit_cell_widths": ["Window_Status:260:40"]
```

Each entry is `Window_Class:width[:margin]` (e.g. `Class:width:margin` or `Window_Status:260` without `margin`). `width` caps widthless `drawTextEx` runs on MV/MZ for that exact class name globally across games, and `margin` keeps the right edge clear.

Learned edges apply to the window instance and row (falling back to matching class and contents dimensions until observed) and take effect on the next redraw if a label draws before its companion.

## Wrapping and shrinking

Where a caller gives a width and multiple lines fit (plus stock MV help), TextFit wraps first. Single-row battle log, choice, and name windows stay on one row; message windows wrap beside the face and use engine pagination.

If text still exceeds the box, TextFit shrinks down to **Smallest font size** (**Settings → Translation → Text fitting**, default **8 px**, hard limit; smaller authored fonts keep their size). With message height fitting enabled, pages that overflow vertically also shrink.

Plain labels may wrap to two lines if both fit the original line-height box (first at Unicode breaks, then after shrinking inside long alphabetic runs), never abbreviating and keeping the label as one logical string for the observer.

After wrapping and shrinking, TextFit may horizontally squeeze text using the measured legibility limits per font size and script:
- 100% width for all scripts through 10 px, using the next smaller measured size between sampled sizes;
- strictest limit in mixed-script text, and 100% for unmeasured scripts or rich blocks with explicit cursor coordinates, icons, or custom controls.

At the 8 px default, letters stay at 100% width; text that still does not fit clips to the cell edge and is reported as **overflow at limits** when the [screen monitor](observe.md) is active.

TextFit widens stock MZ `Window_NameBox` and MV YEP_MessageCore `Window_NameBox` (up to the message window width, preserving anchor) when their sizing/placement methods match verified stock implementations; otherwise the box keeps its size. This is the only layout element RPGT resizes.

Plain window draws and MZ `Sprite_Gauge` bitmaps measure with canvas font metrics (leaving room for right-edge glyph overhang). ExternMessage CSV dialogue pages keep their source line count and shrink instead of adding lines; plain wrapped messages request the next visual page when crossing the bottom edge.

Line breaking uses Unicode 17 data: Han/kana break between characters with kinsoku rules; Hangul keeps space-delimited words; complex scripts like Thai break at base-character boundaries (combining marks attached). Colour, icon, and stock font-size codes stay intact; custom escapes or explicit cursor moves keep authored breaks.

## Fonts and right-to-left text

Injection installs one fallback font for the target's primary script under `js/plugins/rpgmrt-fonts/` (with the SIL Open Font License): Noto Sans (Latin, Vietnamese, Cyrillic), Noto Sans CJK JP (Han, kana, Hangul), or Noto Sans Thai, Arabic, or Hebrew.

Canvas tries the game's font first, then the fallback. The bundled static faces omit TrueType `OVERLAP_SIMPLE` for compatibility with legacy MV NW.js.

For RTL text (outside the tested language set), MV/MZ send logical runs to NW.js canvas for bidi ordering and Arabic shaping, starting messages at the right margin with the face on the right and revealing shaped spans together (hooking MV 1.6.1 `processNormalCharacter`, MZ 1.3.3 `createTextState`/`flushTextState`, and `Window_BattleLog.drawLineText`).

## Runtime backstop

At inject time, RPGT builds a version-1 JSON backstop table in `TranslatorTextFit`'s `backstop` parameter (`version`, `exact`, `patterns`, optional `numeric` and `windows`) from the pair's cache and screen-monitor history:
- **Exact & rich matches:** Cached answers replace observed source-language draws (including plugin draws reusing extracted text). Rich-text lines with inline formatting codes (e.g. `\C[2]名前\C[0]は…`) match by plain text, keeping edge icon and size codes.
- **Templates & numeric patterns:** Support `%N`, `\V[n]`, `\N[n]`, `\P[n]`, translated actor-name slots, and live-number slots (e.g. `Found 0 / 25`, or 1–2 numbers preserved in an Auto fix answer). Patterns alternate literal anchors and slot indices; ambiguous matches keep the original. See [the coverage queue](observe.md#queued-lines-and-coverage-reports).
- **Engine terms (`windows`):** Exact pairs scoped to a window class or subclass such as `Window_NameInput` (e.g. `{"Window_NameInput": [["決定", "OK"]]}`), covering name-entry commands (`カナ`, `英数`, `かな`, `決定` ↔ `Page`, `OK`) without changing character tables or locale.

Supported display APIs:
- Bitmap and rich-text draws (`drawTextEx`, message renderer, `Window_BattleLog.drawLineText`).
- Direct Canvas 2D `fillText`/`strokeText` (including offscreen canvases).
- Pixi `Text` and `BitmapText` (bitmap fonts substitute only when all glyphs exist in the atlas).
- DOM text nodes outside form controls/editable regions (inputs, placeholders, and window title are capture-only).

Draw fitting and backstop substitution work without screen monitoring and are independently configurable (re-inject after changing either). The same hooks consume live answers during [Play while translating](live-translation.md).

### Plugin text found before play (the lookahead pass)

After game data, Translate queues lower-priority source-language candidates from enabled plugins, Script commands (`355`/`655`), unextracted plugin parameters, and plugin-referenced CSV/JSON/TXT files in `data/` via `rpgt literals`. Extracted text, asset names, ASCII identifiers, and `console`/`Error`/comparison literals are excluded.

Simple `+` concatenations and template literals become `%N` patterns (e.g. `"鍵を" + n + "個見つけた"` → `鍵を%1個見つけた`; ≥ 2 anchor letters, ≤ 8 non-adjacent slots). Script commands follow play order; `Scene_*` code joins that scene's Auto fix area. Progress shows *"Preparing plugin text N / M"*, and answers become live/backstop rows without editing code.

- `rpgt lookahead-measure <batch>` (hidden) measures candidate hit rate against a diagnostics batch.
- Run runtime regression fixtures (Node.js) with `cargo test --test fast text_fit_runtime::` and `cargo test --features full-tests --test full observe::`.

## Local debug bridge

An optional `debug_bridge.json` marker can set `inspectPort` on supported NW.js versions, always binding `127.0.0.1`. `debug_bridge.status` begins with `[v1]`.

## Unity games

`RPGTTranslate.dll` fits translated text in running Unity games (`Fit.cs`, `Fonts.cs`):
- **Fit:** Shrinks text that exceeds its rectangle/button (grouped menu siblings share one size; 3D scene text shrinks to half), never cutting text. The **Settings** minimum (default 8 px, scaled from 624 px screen height) applies from the next Play; anything still overflowing is drawn whole and logged in Activity.
- **Fonts:** The game's font always comes first; Play installs RPGT's fallback font for TextMesh Pro (Latin, Cyrillic, Han/kana/Hangul, Thai, Arabic, Hebrew; TMP builds that cannot create runtime fonts keep only the game's font). Older Unity text uses system fonts (Proton provides its own).
- **Arabic and Hebrew:** `Rtl.cs` performs Arabic letter joining and RTL reordering at draw time while keeping saved/sent text in logical order (wrapping UI Toolkit text has reversed line order).
