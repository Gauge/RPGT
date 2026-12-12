# Play while translating

Code entry points: `crates/core/src/autofix.rs`, `crates/core/src/pipeline.rs`, `crates/core/src/engine/mvmz/areas.rs`, `assets/TranslatorTextFit.js`

The game page has two buttons: **▶ Play** and **Translate ▾** (the filled button is the next step). While **Translate** runs it becomes **Stop**, and **Play** stays available; while the game runs, **Play** becomes **Close game**.

You can start **Translate** while the working copy is running. The **▾** menu holds **Translate everything again** and, when Auto fix has queued lines, **Clear queued lines**.

**Stop** keeps every answer that arrived and passed checks, skips remaining requests, and leaves unfinished lines for the next Translate. An in-flight HTTP request may take a moment to finish; the game keeps running.

## Switching models

One model under **Translator** handles Translate, [Auto fix](#auto-fix), and the editor's Improve. You can switch models at any time, even during a run:
- **Translate** lets the in-flight batch finish on the old model, stops the old Self Host server if needed, starts the new one, and continues with remaining lines (Local/External connections switch on the next batch). Already-translated lines are not re-asked; the cache records the answering model.
- **Auto fix** uses the new model on its next batch.
- The game page and progress bar show **Switching to &lt;model&gt;…** until connected. Self Host runs only one server at a time.
- If the new model fails to start, Translate pauses with the reason; choosing another model resumes the run, and **Stop** ends it while keeping completed answers.

## The Play button

**Play** reports launch progress inline without opening a panel: **Copying…** (with **N%** once countable), **Starting…**, and **Close game** once running. Launch errors appear under the action row.

## Translation order

The game page shows all states (Translate, Auto fix, switching, starting, idle) in one four-section progress bar: **Screen**, **Menus**, **Story**, and **Other**. **Screen** is always shown (`0 / 0` when Auto fix has found nothing); Auto fix queues lines into their section (or **Screen** if unsectioned).

Each section fills teal from the left for done lines, red from the right for failed lines, and yellow beside red for queued lines, with `done / total` counts underneath. The header shows time remaining and speed while running, or overall percentage when idle.

**RPG Maker (MV, MZ, VX Ace) play order:**
1. Names, menus, system terms, plugin parameters, and database.
2. Common events.
3. Maps reachable from the start map via fixed-map Transfer Player commands, nearest first.
4. Remaining maps by map number (variable/plugin/script transfers land here; falls back to file order if system/map data is unreadable).

**Unity order:** Starts with labels and localization tables, then story scripts and dialogue-shaped files/fields/columns, then remaining shipped text. Lines seen during play promote their source group earlier; groups unused after substantial play move later.

**Following RPG Maker play:** Between batches, Translate moves forward: (1) scenes on the most recently entered map, (2) maps it transfers to by fixed ID, (3) whole scenes of untranslated extracted lines shown on screen (most recent first), then (4) the play order above.

Names, labels, and queued lines still go first, dependency order is preserved, and the log records moves such as `Playing: entered map 3; 12 batches moved forward`.

**Live redraw (0.5 s poll):** New answers apply immediately to subsequent draws and redraw already-visible text without player input:
- **Message window:** Redraws the open page through the engine's character renderer with TextFit, without re-triggering message-start hooks, sounds, waits, or skipping pages (typing pages redraw on pause/end; open choices/number inputs stay open).
  Only pages using stock display escape codes (`\C \I \V \N \P \G \{ \} \\ \. \| \! \> \< \^`, `\PX \PY \FS`) redraw in place; other codes wait until drawn again.
- **Other windows** (menus, help, status, choices, name boxes, plugin windows): Visible windows with changed recorded draws call `refresh` (choice lists resize first).
- **Plugin labels (`PIXI.Text`):** Re-assigned directly.
- **Cannot redraw:** Windows without `refresh` or direct plugin bitmaps keep old text until redrawn; with Auto fix on, these log `not-redrawn` in the local issue log.

After Translate finishes, the game page waits for the game to close before updating the copy (rewriting the [translation file](translation-file.md) in load-time/draw-time mode, or injecting into data files in Full copy mode and removing the live table). If updating fails, **Retry** applies the cached answers again.

## Auto fix

**Auto fix** (beside **Translate**) translates untranslated text you see during play plus the rest of its area, swapping answers in live.

- **Signals:** Enables the screen monitor for the session, reading plugin `line`/`map` rows and runtime-only source-language draws (including window text with colour/icon codes stripped). Non-source draws are ignored. Drawn lines that resolve an extracted line's codes (`\N[1]`, `\V[3]`, colours) map back to that extracted line; unmatched lines are runtime-only.
- **Queueing (once per session):** Queues the seen line, then untranslated lines in its area (on a map: map events and called common events; on a menu/scene: that scene's database entries), and on map entry queues that map's untranslated lines ahead of time.
- **Preloading:** With Self Host on a capable PC, the model starts loading as soon as you press Play.
- **Translation & preemption:** Runs one background job sized to the model's slots (up to 4 waves with continuous slot refill). A seen line on a one-line model dispatches immediately; batched seen trickles coalesce ~0.3 s and background trickles 2 s.
  A sighting that arrives during a round containing background lines can preempt that round once and leads the next round. The dispatcher sends the first wave before yielding, so continued sightings still leave room for progress. Seen lines include location context (e.g. `Shown in: battle log (Scene_Battle)`) and speaker name, and failed/partial cached lines are retried.

  The game scan is reused for the session. The Auto fix worker reads sightings, starts batches, saves results, and writes Activity entries while the workbench is covered or minimised. While **Translate** runs, the worker pushes seen lines and their area to the front of Translate's queue, holds runtime-only lines, and takes back unanswered lines when Translate ends.
- **Unity:** Games request every displayed line; Translate serves completed lines immediately and prioritizes newly shown lines after in-flight batches. Number-only variants are asked once. Unknown source languages are detected from game files at start or from early UI text.
- **Delivery:** Extracted lines write to the live table (and in load-time/draw-time modes, directly into the translation file's `live` section). Runtime-only lines create live [backstop](text-fit.md#runtime-backstop) rows (`exact`, `pattern`, and `numeric` when numbers are preserved). In load-time mode, a game plugin can make a field read-only during play. The data edit then waits for a fresh load, and a matching drawn row can still translate the text on screen. A line counts as **fixed** only once a live row is written (otherwise Activity logs `no_live_row`).
- **UI & logs:** Uses the four-section progress bar; queued lines persist across sessions (**Continue** or Play resumes them first). Activity logs each batch and an **Auto fix session ended** summary listing failed lines. Runtime-only sightings and un-redrawable draws append `runtime-only` and `not-redrawn` issues to `<app dir>/diagnostics/play/<game key>/issues.jsonl` (local only).
- **Skipped reasons (in Activity):** `not_source_language`, `not_display_text`, `backstop_off` (`runtime_backstop` disabled), `no_live_row`, `kept_original`, and `not_sent`.
- **Explaining a session:** `rpgt autofix-explain <game> [--session latest]` replays a session's screen-monitor feed against the current cache and copy, printing text-free stage counts and reason codes (see `crates/core/src/autofix/tests/batch.rs` for synthetic examples).
- **Default state:** Remembered per game; new translated games follow **Settings → Games → Auto fix for new games**. On low-tier hardware (no dedicated GPU or ≤ 4 GB VRAM) with Self Host, it defaults to off with an explanation and only queues seen text for the next Translate.

## Live table format

`rpgmrt-live.jsonl` sits beside `.rpgmrt-source` (including under `www/`). A background publisher sends Auto fix answers as soon as it is idle and gathers answers that arrive during a write for the next update. During **Translate**, live updates coalesce on a 2 s interval. The publisher checks the shared-cache precedence before showing answers, processes affected files in parallel, and checkpoints the shared cache every 10 s. Stop, model switch, guest handoff, the title flush, and run end wait for pending writes. Accepted [Improve](improve.md) edits (`rpgt improve --apply` or editor Save) publish live unless another line in the same scene shares the wording.

Each UTF-8 line is a `"v": 1` JSON object holding one `exact`, `rich`, `pattern`, or `numeric` pair (shapes in [runtime backstop](text-fit.md#runtime-backstop)):

```jsonl
{"v":1,"exact":["Take the lantern.","Prenez la lanterne."]}
{"v":1,"rich":["\\C[2]\\N[1] is here.","\\C[2]\\N[1] est ici."]}
{"v":1,"pattern":[["Found ",0," keys."],["Clés trouvées : ",0,"."]]}
{"v":1,"numeric":[["Paintings found ",0," / ",1,""],["Tableaux trouvés ",0," sur ",1,""]]}
```

Show Text matches raw `401` lines joined before escape conversion; Show Choices matches raw choice labels. Later rows override earlier ones.

The plugin reads appended bytes only, holds incomplete lines until the next poll, and on a malformed row or unknown version logs one boot diagnostic and stops reloading while keeping loaded rows. GUI injection removes `rpgmrt-live.jsonl` after updating the copy.

## Game events

`rpgmrt-events.jsonl` sits beside `rpgmrt-live.jsonl`. RPGT creates it empty during live Translate or throughout an Auto fix session and deletes it when done. `TranslatorTextFit` checks for it every 2.5 s, appending `"v": 1` rows (throttled to 2.5 s except `map`, capped at 1 MiB):

```jsonl
{"v":1,"map":3}
{"v":1,"line":"扉を開けた。"}
{"v":1,"stale":"古い地図","draw":"window Window_TreasureHud"}
```

`map` fires on session start and map load; `line` fires once per session for each untranslated Show Text line or choice; `stale` fires once per text when an arrived answer cannot be redrawn (`draw` is `window <class>`, `bitmap`, or PIXI route). Translate tails new bytes between batches and ignores malformed or unknown-version rows. CLI Translate has no game session and does not use this file.
