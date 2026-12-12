# The translation file

Code entry points: `crates/core/src/engine/mvmz/translation_file.rs`, `crates/core/src/engine/mvmz/loadtime.rs`, `assets/RPGMrtLoadTime.js`

Translation files may be up to 256 MiB. RPGT refuses larger files with an error and keeps the existing file and backup. If a reload fails while a game is running, the game keeps the last valid version.

For RPG Maker MV and MZ games, Translate and Inject keep the translation in one file (**load-time translation**, the default for new games). The `RPGMrtLoadTime` plugin in the working copy applies it as the game loads `data/*.json`, plugin parameters, and plugin text files. `index.html` and `package.json` are still written into the copy.

Each game chooses one of three modes:
- **Load-time (`load_time`, default):** thin working copy plus the translation file.
- **Change text on draw (`draw_time`):** thin working copy plus the translation file, applied only when text reaches the screen ([below](#change-text-on-draw)).
- **Full copy (`copy`):** full working copy with translations written into its files.

On the game page, **Change text on draw** and **Full copy** live in the **⋯** menu; **Full copy for new games** (Settings → Games) sets the default for new games. On the command line, `--mode` sets and switches the mode:

```sh
rpgt translate --mode load_time /path/to/game
rpgt inject --mode copy /path/to/game
rpgt launch --mode draw_time /path/to/game
```

Switching modes keeps saves (see [Saves](saves.md)).
- Switching to `copy` builds a full copy from the cache while keeping the translation file.
- Switching back restores original data files (cloned when supported), re-shares read-only assets, and writes the translation file.
- Any data file modified outside RPGT (checked against `.rpgmrt-written.json`) is backed up to `<copy>/.rpgmrt-backup/data-<timestamp>/` first; the game page asks once before doing so.

## Where it is

Named `rpgmrt-translation.<source>-<target>.json` (where `<source>` and `<target>` are canonical language keys, e.g. `rpgmrt-translation.japanese-english.json`), it sits in the original game folder beside the launch executable (`Game.exe`, or `nw`/`Game` on Linux).

This is the only file RPGT writes into the original folder. Writes are atomic (temp file, sync, rename) with one previous backup at `<name>.bak`; identical content is not rewritten. If the game folder is read-only, the file goes in the working copy root instead, and Inject and the game page report a one-line notice.

## Format, version 1

UTF-8 JSON. Readers must refuse any `v` other than `1`.

```json
{
  "v": 1,
  "game": { "engine": "MZ", "fingerprint": "…" },
  "pair": { "source": "Japanese", "target": "English" },
  "files": {
    "data/Map012.json": [
      { "op": "set", "at": "/events/3/pages/0/list/7/parameters/0", "was": "<hash>", "to": "…" },
      { "op": "splice", "at": "/events/3/pages/0/list", "index": 9, "remove": 3, "was": "<hash>", "insert": [ … ] }
    ],
    "js/plugins.js": [
      { "op": "param", "plugin": "…", "at": "/Commands/0/Help", "was": "<hash>", "to": "…" }
    ],
    "data/text/scenes.csv": [
      { "op": "cell", "row": 12, "col": 3, "start": 812, "end": 845, "bstart": 1530, "bend": 1597, "was": "<hash>", "to": "…" }
    ]
  },
  "labels": { "<original>": { "to": "…", "where": ["System.json:/terms/commands/0"] } },
  "drawn": [],
  "seen": [
    { "where": "data/Map012.json:/events/3", "state": "queued", "tries": 1 },
    { "text": "…", "runtime_only": false, "seen": true, "tries": 0, "state": "queued", "mapping": "extracted" }
  ],
  "stretch": { "done": 12, "total": 40 },
  "live": {
    "files": { "data/Map012.json": [ … ] },
    "labels": { "<original>": { "to": "…", "where": [ … ] } },
    "drawn": [ { "v": 1, "exact": ["…", "…"] } ]
  }
}
```

| Field | Meaning |
|---|---|
| `game.engine` | `MV` or `MZ`. |
| `game.fingerprint` | First 16 hex digits of SHA-256 of the original `System.json`. |
| `pair` | Cache source and target languages. |
| `files` | Operations per file: `data/<file name>` for data and plugin text files, `js/plugins.js` for plugin parameters. |
| `labels` | Short UI labels keyed by original text, with `to` and `where` (`<file>:<JSON pointer>`). |
| `drawn` | Reserved for runtime-assembled text; empty. |
| `seen` | Queued work: `where` entries (mismatched operations for next Translate) and `text` entries (Auto fix seen list). |
| `stretch` | Auto fix progress (`done` of `total`) for the paused card; omitted when `seen` is empty. |
| `live` | Answers produced while the game runs; omitted when empty. |

### Operations

`at` is an RFC 6901 JSON pointer (`~0` for `~`, `~1` for `/`) in original-file coordinates. Operations in one file never overlap, so they can be applied in any order.

- **`set`**: replaces the value at `at` with `to`.
- **`splice`**: replaces `remove` items of the array at `at`, starting at `index`, with `insert` (e.g. `401` message blocks that changed line count).
- **`param`**: sets a value in `PluginManager`'s parameters for the first enabled entry named `plugin`, descending into JSON-encoded struct/list strings and re-serialising them with `JSON.stringify`.
- **`cell`**: replaces one raw CSV cell (ExternMessage CSV files) with `to`. `row`/`col` locate it; `start`/`end` are UTF-16 offsets (without BOM); `bstart`/`bend` are byte offsets. Non-UTF-8 files also include `raw` (hex) and `charset`.

Refused values (IDs, keys, symbols, file names, code) never become operations. Inject runs the injector in memory, diffs against the original, and replays operations to verify exact reproduction (labels aside); any mismatch aborts.

### The `was` hash

`was` guards each operation against game updates. Before applying an operation, the plugin hashes the existing value (for `splice`, the full array at `at`); on mismatch it skips and logs it, and the next Translate queues it in `seen`.

Canonical form: `null`, `true`, `false`; JS numbers (`1.0` → `1`, `-0` → `0`); double-quoted strings with `"` and `\` escaped; `[a,b]`; `{"key":value,…}` with keys sorted by UTF-16 code units. Over UTF-16 code units, compute two wrapping 32-bit hashes:
- FNV-1a: start `0x811c9dc5`, `h = (h ^ unit) * 0x01000193`
- djb2-xor: start `5381`, `h = (h * 33) ^ unit`

Format as 8 lowercase hex digits each, FNV-1a first (e.g. `06414eeb824b58c7` for `Hello`).

### Labels

Labels stay original in memory and are swapped only when drawn, so game logic comparing names never breaks:
- `System.json`: `gameTitle`, `currencyUnit`, `elements`, `skillTypes`, `weaponTypes`, `armorTypes`, `equipTypes`, `terms.basic`, `terms.commands`, `terms.params` (`terms.messages` are templates and use operations).
- Database names in `Actors`, `Classes`, `Skills`, `Items`, `Weapons`, `Armors`, `Enemies`, `States`, plus actor nicknames.
- Map `displayName` (`Map###.json`).
- Short plugin parameters (`js/plugins.js:<plugin><pointer>`) and CSV cells (`data/<file>:/<row>/<col>`): single-line (no line break or `\n`), no sentence punctuation (`。`, `！`, `？`, `!`, `?`, `、`, `,`, `…`, `「」`, `『』`, or `.` before space/end), and ≤ 32 columns wide (full-width = 2, others = 1, escape codes like `\C[2]` = 0). Longer strings become operations.
- Script-compared backstop names (never written in either mode).

When one original has different answers at two locations, the first is drawn everywhere and Inject reports the count.

## Live answers and the seen list

While the game runs, answers from Translate or Auto fix write atomically (with backup, under a state-folder lock) into `live`:
- `live.files`: full replacement operation lists for touched data files.
- `live.labels`: updated labels layered over `labels`.
- `live.drawn`: text-fit drawn rows (`exact`, `rich`, `pattern`, `numeric`) so on-screen text updates immediately.

The next Inject folds `live` into `files` and `labels`. Copy mode uses `rpgmrt-live.jsonl` in the working copy.

In load-time mode, Auto fix persists its seen list in `seen` (`text`, `source`, `runtime_only`, `seen`, `tries`, `state` as `queued`/`failed`, `mapping` as `extracted`/`pattern`/`runtime-only`) plus `stretch`. During play, seen-list updates write only to `seen.json` in RPGT's data folder so the plugin does not reload when no translation changed.

RPGT flushes `seen` into the translation file on live-answer writes, session end, or rebuild; on crash recovery it reads the newer of `seen.json` and the translation file. Copy mode keeps the list in `seen.json` and migrates it on mode switch.

## Sharing

The file is written in all modes. To share a translation, copy it beside the other copy's launch executable—no export or import step is needed.

RPGT stores a hash of what it last wrote in its state folder. When scanning or opening a game (`rpgt scan`, Translate, or the game page), an unrecognized file beside the executable is taken in and validated (version, language pair; fingerprint mismatch reported).

Its labels and whole-line `set` operations import into the cache without overwriting edited or reviewed entries. Activity logs the count; unmatched operations remain until the next rebuild.

## The plugin

Installed twice in `js/plugins.js`:
1. `RPGMrtLoadTimeEarly` (first after boot guard): reads the file, patches `PluginManager` parameters (stored by `PluginManager.setup` before scripts run), and hooks file loaders.
2. `RPGMrtLoadTime` (after `TranslatorTextFit`): installs data and draw hooks so text fit measures translated labels.

Parameters: `file` (absolute path; also checked on `Z:` under Proton), `name` (filename fallback in working copy root), and `ranges` (source-script code-point ranges absent from the target).

**Loading hooks:** `DataManager.loadDataFile` (MV/MZ) and `DataManager.onXhrLoad` (MZ) apply operations before `DataManager.onLoad`. Reads outside `DataManager` matching `data/<key>` (case- and slash-insensitive) are patched in:
- `XMLHttpRequest` (`responseText`, `response`, and `arraybuffer` bytes);
- `fetch` (patched `Response`);
- NW.js `fs.readFile`, `fs.readFileSync`, and `fs.promises.readFile` (keeping any BOM on text files).

**Display context and draw hooks:** Labels swap only inside the display context so game logic outside display paths always sees original values. Display wrappers cover:
- `Window_Base` (`drawTextEx`, `createTextState`, `processAllText`, `textSizeEx`, `textWidthEx`, `drawText`, `refresh`, `draw...`) and `Window_Base.convertEscapeCharacters`;
- `Window_Message`, `Window_ChoiceList`, `Window_NameBox`, `Window_ScrollText`, `Window_Help` (`Window_Help.setText`/`setItem`/`refresh`, preserving `_text`), and `Window_BattleLog` (`Window_BattleLog.addText`/`drawLineText`/`refresh`, preserving `_lines`);
- `Bitmap.drawText`, `PIXI.Text` rendering, exact labels in `CanvasRenderingContext2D.fillText`/`strokeText`, and `document.title`.

Labels match whole source-script spans (longest first; word boundaries when scripts overlap) and never substitute inside an untranslated sentence.

**Live reload:** Every 0.5 s the plugin checks file size, mtime, and inode. On change it reloads, reverts removed operations in reverse application order, applies new ones to loaded `$dataItems`, `$dataMap`, and other `$data*` objects (replacing spliced event lists so running events keep their original lists), updates labels and drawn rows, and redraws active windows. Each edit checks its path and target before writing. The plugin skips accessors, read-only targets, frozen splice arrays, and stale originals, then continues with the other edits. A skipped edit is eligible again on a fresh data load, before the game's load hooks run. A matching drawn row can still translate the visible text during the current session.

**Local log:** `rpgmrt-loadtime.jsonl` in the working copy holds no game text. Each row has `"v": 1` and a `kind`:
- `loaded`: read/parse time, file and label counts (and `"mode": "draw_time"` in draw-time mode);
- `timing`: per data file, plugin text file, and parameters (ms, applied/skipped counts);
- `mismatch` records a skipped operation with `file`, `at`, `op`, and `why` (for example `accessor`, `readonly`, `hash`, or `blocked_undo`). Live operations also carry `live: true`. A parameter uses `/<plugin><at>` and a CSV cell uses `/<row>/<col>`. An unchanged skipped operation produces one mismatch row for the loaded object.
- `live`: live reload counts (changed, skipped, labels changed);
- `error` records read, parse, or runtime failures. Runtime rows identify the hook and use an `error_id` to deduplicate exceptions without logging their text.

Mismatches also log once (cursor in `rpgmrt-loadtime.reported`) as `load-time-mismatch` in `diagnostics/play/<game>/issues.jsonl` and queue into `seen` on the next Translate.

## Change text on draw

In `draw_time` mode (`translation_mode = "draw_time"` or `--mode draw_time`), the game's memory keeps every original value and translations apply only when drawn.

On the game page, **Change text on draw** and **Full copy** are mutually exclusive. The toggle is disabled when Full copy is on, a job or game is running, the engine is not MV/MZ, or `translation_mode` is set in config. Switching between `load_time` and `draw_time` updates only the plugin's `mode` in `js/plugins.js`.

The plugin adds no file hooks and modifies no memory. Instead it pairs operations with originals as files load (`DataManager.onLoad`), plugin params/text files at startup, and remaining data files one per frame. The lookup table covers:
- message blocks (`101`/`401`), scrolling text (`405`), and choices (`102`);
- descriptions, templates, plugin parameters/cells, `<tag:value>` note tags, line-matched multi-line strings, Script literals (`355`/`655`, `111`, `122`) with unchanged literal counts, and labels.

Ambiguous originals use interpreter location (`Game_Interpreter.command101`, `command105`, `setupChoices`) or the most common answer, logging `ambiguous` and a `draw-time-ambiguous` issue.

Translations apply before layout inside the display context (`Game_Message.allText`/`choices`/`speakerName`, `convertEscapeCharacters` input then labels in output, `Window_Base.drawText`, `Bitmap.drawText`, `PIXI.Text`, and exact matches in `CanvasRenderingContext2D.fillText`), including `%1`–`%9` templates and MV `message1`–`message4`.

Text fit measures the drawn answer as usual, and live answers re-pair and redraw windows without touching memory. The local log adds three draw-time row kinds: `timing` (with `rows`, pairs found), `unpaired` (changed command lists left to Auto fix), and `ambiguous` (`file`, `at`, `answers`, `locations`).
