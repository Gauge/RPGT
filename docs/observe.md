# Screen-text monitor (`observe`)

**Active Translation Monitoring** (Settings → Advanced) is on by
default for Play, and
[Auto fix](live-translation.md#auto-fix) turns it on for a play session when
it needs it. The monitor installs a capture
plugin in the working copy. Watching ends automatically when the game
closes. At the command line, `rpgt observe <game> [--target <language>]`
prints the measurement when the game exits or when Ctrl-C ends capture.
Ctrl-C leaves the game running. Both stop paths disable the plugin in the copy.
A plain Play disables an observer left enabled by an interrupted session.

The plugin checks the `RPGMRT_OBSERVE` launch variable against the copy's
active-session token before it starts. Capture through that handshake was
verified with an MZ working copy under GE-Proton11-3 and headless gamescope.
The monitored copy contains the capture plugin and a local snapshot feed.

The active plugin sends a snapshot of the visible message, menu and battle
log text with the screen feed. With Auto fix on, the GUI takes each
untranslated sighting from the snapshots as they arrive: an extracted line
shown without its translation, or source-language text drawn that matches no
extracted line, with the plugin that drew it.

## What the monitor measures

The monitor listens to rendered messages, battle logs, open windows and
plugin display APIs. It records the concrete window class for rendered menus and
the interpreter's Show Text and Scrolling Text command locations. Command
parameters provide provenance when their values match rendered text. A new
version 2 snapshot's `rendered_windows` field identifies feeds whose visible
rows come from paints or the converted message. Raw menu labels and queued
battle text remain available for older feeds. For MV 1.6 and MZ 1.3 the
monitor uses the converted logical message when the window has painted it,
before TextFit inserts wrapping breaks. Otherwise it joins nearby glyphs
along the bitmap baseline across flushes.
Growing redraws at one bitmap position supersede their shorter prefixes in
the ledger, coverage report and translation intake. The raw snapshot feed
retains its draw history. Older feeds use window class and draw position
when the window is unambiguous.

| Snapshot `route` | What the monitor reads |
| --- | --- |
| `bitmap` | Engine bitmap draws, including stock `drawTextEx` and the logical message window. |
| `canvas` | Direct Canvas 2D `fillText` and `strokeText` on window bitmaps, canvas-backed sprites, and visible HTML canvases. |
| `pixi-text` | The string used by `PIXI.Text` when Pixi updates its texture. |
| `bitmap-font` | The string used by MZ's `PIXI.BitmapText` or MV's `PIXI.extras.BitmapText`. |
| `dom` | Visible HTML text nodes and text control values or, when empty, their placeholders. Password and file inputs are excluded. |
| `offscreen` | Text copied to a visible canvas or bitmap through Canvas 2D `drawImage` or engine `Bitmap.blt`. |
| `window-title` | Desktop window chrome in the separate `window_title` field. Coverage and the runtime backstop use the game screen. An untranslated title can still appear as a separate report finding. |

The monitor checks scene ancestry, object visibility and opacity, and the
visible canvas or sprite frame where available. DOM rows require a visible
element and an on-screen rectangle. Raster text from detached canvases waits
until a visible canvas or sprite uses it. Clearing a canvas removes matching
rows, and a blit uses its source rectangle. Engine bitmap draws and Pixi
text suppress their internal canvas passes. Repeated direct fill and stroke
passes for the same text collapse into one visible sighting. Bitmap rows
carry the stronger source attribution when a lower-level route sees the
same text in the snapshot.

New rows may include a locally resolved plugin file basename. The monitor
samples at most 24 stacks per second and caches up to 2,048 route and text
lookups. These raw stacks are discarded after resolving the file. The
disposable diagnostic copy keeps bitmap stacks in its local monitor file.
DOM mutations delivered asynchronously have a file only when the monitor
also saw a synchronous text setter.

Capture covers these string and rendering APIs in the game document at the
time of a snapshot. Arbitrary pixels are outside its scope, including
image-baked text, text composed by custom WebGL code from glyph textures,
native OS tooltips, and raster text handed across worker or document
boundaries. The monitor cannot confirm occlusion by overlapping layers,
arbitrary clipping masks, or text painted and erased between snapshots.

Version 3 snapshots also contain an `overflow` array when the monitor is
running. TextFit supplies the measured text, bitmap position, font size
and box dimensions. A record has the concrete window class when known,
pixel excess by dimension or edge, and excess message lines. Each matching
draw is counted once per bitmap and snapshot. The observer drops records
for cleared or detached bitmaps and contents hidden by their ancestors.
It drains these records separately from text coverage. Feeds from v1 and
v2 remain readable.

**On-screen coverage** is the percentage of distinct judged text strings that
are translated in the live or most recent session for the selected game and
language pair. Repeated sightings of the same visible text count once. The
monitor compares visible text with cached answers and uses the [translation
language checks](translation-checks.md) for other text, including same-script
pairs. Partial translations count as gaps. Short labels, name-only strings,
and other ambiguous text are excluded from the denominator when the monitor
cannot judge them. The percentage is unavailable when there are no judged
strings. The coverage report, the CLI summary and the Activity feed use this
measurement.

## Queued lines and coverage reports

An observed gap with a matching extracted source and a missing or failed
answer is queued for the next **Translate**. A matching extracted source can
also queue when language evidence is inconclusive. With the backstop enabled,
the monitor also queues plain text of up to 512 characters from the display
routes above when the language check finds source prose, including
mixed lines with several source-script letters around a translated name.
A converted message can also supply plain spans between control codes when
the backstop can match those same spans at draw time.
A short label can enter the queue when its writing is specific to the source.
So can a counted label: one source-specific letter beside a number (a
floor or a turn), with no target-language writing.
For capitalised multiword labels that would otherwise be inconclusive, the
local detector checks a lowercase form and requires a confident match to the
source language. The original spelling stays in the queue and cache.
An event argument alone cannot enter this queue. Translate checks these answers through the usual
validators and saves them in the pair cache. The [draw-time backstop](text-fit.md#runtime-backstop)
applies them in the working copy, including through the live table during
Play while translating.

Translate processes queued sources before other pending lines. Usable and
reviewed answers keep their existing precedence. Failed attempts stay queued
for the next run. Auto fix removes sightings it settled when the game closes
and again after it finishes any remaining rounds. At close it also clears
older queued extracted lines that already have usable or reviewed answers.
The yellow game page banner includes pending runtime-only gaps recorded by
the monitor. Translate also checks earlier captured sessions.

The CLI command `rpgt coverage <game> [--target <language>]` shows gaps the scanner
couldn't match to extracted text, including those queued for the draw-time
backstop. The report includes the event, command and JSON location when
available, or the window or bitmap that drew the text. Use `--save <file>` in
the CLI to write a copy to a new file outside the original game. The app
assembles this report on demand from the local capture data.

Activity records the start and end of coverage and the first sightings that
go into the queue or the report.

## Game popups and errors

The working copy's boot guard runs on Play and `rpgt observe`, including
when **Active Translation Monitoring** is off. Its popups and warnings appear under **Gameplay** in
Activity. Game errors and crash reports appear under **Problems**. Open
**Details** on the game page to see the messages for the latest launch.
Errors turn the banner red. Activity keeps popup messages and answers locally
under [CONTRIBUTING H2](../CONTRIBUTING.md#h-privacy-and-network). See
[game diagnostics](boot-check.md) for the captured sources.

Translate also translates the stock loading-error heading, loading-message
template and Retry button into the working copy. The boot guard inserts the
original asset path as text when the error occurs. The shared `Error` heading
keeps its stock spelling.

## Plugin comment blocks

For enabled plugins, the scanner can extract code 408 continuation text when
it can follow a recognised code 108 header through the plugin's reader to a
display call. The header, unrelated comments and continuations without that
proof keep their original values. Monitor sightings can identify the renderer
plugin when it appears in the draw attribution.

## Learning display-only Script literals

`rpgt observe <game> --learn` compares Script commands executed during the
session with text rendered in the same snapshot. It uses the original
JavaScript and requires the working-copy command to match it. Learning needs
two distinct rendered literal values for a sink and no contrary sightings.
A learned rule applies to the observed argument's file, JSON path and byte
offset in that version of the script. Other calls and other arguments still
require evidence. An existing deny takes precedence. A contrary sighting
demotes the learned entries for that sink and reports the change.

Learning writes the versioned `rpgmrt-text-policy.json` under
`observe/coverage/<game-key>/` for the next scan. It records the sink, decision,
observations, location, and script digest. RPGT also reads the original
game's hand-written policy when present. See
[Text inside the game's own code](script-text.md).

## Local files

- `observe/coverage/<game-key>/<pair>/session-*.json` stores the version 1
  measurement and diagnostic text digests for each session (plus an optional
  `compacted: 1` marker once compacted; older builds ignore it). Its companion
  JSONL holds the captured snapshots used for provenance in the report.
  Finished sessions that have not been compacted are compacted in the
  background at app start and when a play session ends, dropping pure liveness
  beats and consecutive identical snapshots only after verifying identical
  reader results.
  The game key comes from the canonical path of the original. `queue.json`
  stores version 1 pending source digests for the same game and pair.
- The working-copy `rpgmrt-observe.jsonl`, per-session snapshot history, and
  `observe/<game>/latest.json` share the feed format. The plugin sends `v: 3`.
  Visible rows include the window class in `cls` alongside the semantic
  window label in `window`. The screen routes appear in `visible`. Bitmap
  rows also use `lines` and `drawn`. Older `dom` rows tagged `Title` are
  read as window chrome. Earlier snapshots can omit `cls` and
  `route`.
  The collector accepts v1, including unstamped snapshots, and reports newer
  versions. `GET /status` includes the distinct and judged counts and coverage.
- Older `feed-<date>.jsonl`, `strings.jsonl` and `untranslated.txt` files can
  remain alongside the new history. Previous source-script verdicts do not
  enter the new measurement. Working-copy boot, error and diagnostic logs
  use `[v1]` on new records.
