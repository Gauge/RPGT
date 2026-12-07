# Internal MV/MZ content explorer

The hidden `rpgt diagnose` CLI command uses the same driver on disposable
working copies of any MV or MZ game and writes a tier-one report. This page
covers the developer harness.

The explorer samples player-facing text from disposable copies of the local
sample library. It starts a new game, advances messages and choices, visits
menus, and runs event pages and common events through the engine. The regular
screen monitor provides the coverage evidence. The regular boot guard records
game diagnostics alongside the driver's timeouts and recovered exceptions.

## Run a sample or batch

```sh
cargo build --bin rpgt
export RPGMRT_SAMPLES=/path/to/sample-library
tools/explore.sh --seed 7 --minutes 10 "$RPGMRT_SAMPLES/<sample-folder>"
tools/explore.sh --all --jobs 2
tools/explore.sh --expansion --seed 1 --minutes 10 "$RPGMRT_SAMPLES/<sample-folder>"
tools/explore.sh --untreated --seed 1 --minutes 10 "$RPGMRT_SAMPLES/<sample-folder>"
```

`RPGMRT_SAMPLES` names the local sample library, the folder that holds one
folder per sample game; it has no default. The Linux harness accepts only
folders inside it. It
creates one home per sample under `target/trial-home/` and removes the home
when the sample finishes. Translation and reinjection use the localhost
fake service from the [boot check](boot-check.md). The explorer replaces
source prose with stable marker IDs and preserves control codes, line
boundaries and source digits. A source of up to three characters (an HP-style
stat label) gets an ID at most one character longer than itself, so the probe
does not report an overflow that a real abbreviation would not cause. The expansion mode pads each marked prose
span to at least 140% of the larger of its source length and regular marker
length in characters. A source echo with a marker prefix triggered
the normal validator's rejection or partial path in the earlier sweep.
Pass `--source` to
override automatic source detection and `--target` to choose the target.
`--mode load_time` translates with the
[translation file](translation-file.md) instead of the copy's data files.
When the source matches the target, the harness tries a different target
so the marker can be applied. `--bin` selects the binary and `--proton`
selects a local installation. The harness allows one to three jobs and
defaults to one. For a release folder that holds multiple games, pass the
individual game folders.

The launch uses the boot check's headless gamescope and private network,
mount and PID namespaces. It prefers Python 3.13 for Proton when available
and shares the boot check's Vulkan and WineD3D selection. Translation takes
place outside the game namespace so it can contact the localhost fake
endpoint. The hidden `rpgt explore` command requires a trial home and a
loopback-only network namespace. Use the wrapper to set up the full
isolation. `--untreated` creates a fresh copy and launches the same driver
with the boot guard. It skips translation, TextFit and screen capture so
a failure after the boot menu can be replayed against the original game
data.

The driver defaults to ten minutes per game, 45 seconds per map, 20 seconds
or 5,000 interpreter command attempts per operation, and eight seconds
without seeing a new command position. Override these with `--minutes`,
`--map-seconds`, `--event-seconds`, `--steps` and `--stall-seconds`.
A sweep that exhausts its planned work can finish before its time limit.
Use another `--seed` to sample a different sequence of choices.

## Drivers: sweep, and play then sweep

**Sweep**, described below, forces every map and event in turn. It is the only
driver of `tools/explore.sh`. **Play** starts from New Game and plays like a
player. `rpgt diagnose` defaults to play for half the run and then sweeps the
maps play never reached.

## How the sweep runs

The driver is installed immediately after the boot guard for the explore
invocation and removed when it ends. The screen monitor runs through its
normal capture path. Regular Play installs no explorer. The driver waits
until the engine starts the title or map. It invokes an enabled New Game
handler with a recognizable command symbol, or calls
`Scene_Title.commandNewGame`. It lets messages reach their input pause and
flushes the screen monitor before dismissing them through
`Window_Message.isTriggered`. It selects choices deterministically and
accepts the defaults for number and name input.

After the opening event, it opens the main menu and follows enabled custom
commands whose handlers directly push a scene. It also opens the engine's
item, skill, equipment, status, options, save, load, shop and name scenes
as the game state allows. The shop gets one ordinary item from the game
database. The driver then visits `MapInfos` maps using
`Game_Player.reserveTransfer`, and starts each event's current page with
`Game_Event.start`. It uses `Game_Temp.reserveCommonEvent` to interleave
common events with maps. It counts an event when its command list actually
starts. It selects available battle commands and clears remaining enemy HP
after a short interval so the battle can finish through the normal log and
victory path. These entry points are from the shipped MV 1.6.2 and MZ 1.3.3
engine interfaces. If MZ raises a map resource load exception, the driver
records it and tries the next map after clearing the image cache. The MZ
common event queue is drained on recovery using
`Game_Temp.retrieveCommonEvent`. MV clears its single reservation with
`Game_Temp.clearCommonEventReservation`. MV 1.6
`ResourceHandler.createLoader` can stop the render loop asynchronously
after its image retries. After the engine reports the failure, the driver
can clear that single image retry and resume on the next map.
If an image error stops a menu before it is ready, the explorer leaves
the menu sweep and continues from the current map.
For a failed or timed-out transfer whose MZ 1.7 map scene is still loading,
the explorer requests the next map on that scene. This also covers a transfer
started by an event or common event. Calling
`SceneManager.goto` at that point runs `Scene_Map.stop` before its map-name
window exists.
If a sampled event reaches Transfer Player before a map ID is set, the
explorer records the missing event state and ends that event in the current
scene. It continues the sweep without asking the engine to load map zero.
The title dispatcher and coverage monitor support MV 1.5 bundles whose
Chromium runtime lacks newer JavaScript array and object methods.
An event transfer already in progress can finish within its own event
deadline when a map sweep expires. If a scene update fails and the active
events no longer resolve against the loaded map data, the explorer reloads
that map once through the engine, preserving the player's position.

The driver preserves authored interpreter waits while their frame counters
advance. The operation time limit still applies. It gives an active map
interpreter, message or transfer the same time limit before starting new
work and schedules its own scene changes after the current render. A
map is skipped if authored work runs past that limit again after recovery
or if the game repeatedly asks for an invalid transfer or reopens a scene
outside the sampled route.
Without a later map to visit, the driver reports `authored-map-blocked`.
A watchdog records when scene updates stop while the renderer's JavaScript
can still run timers. If updates resume, the report records that as well.

## Read the results

`target/explore/summary.md` summarizes the latest batch. Each run directory
also contains its own anonymized summary, private per-sample JSON and
launch logs. Its private `inputs.json` maps the anonymous sample labels
to the local release paths. JSON schema version 3 records the seed, run status, elapsed
time, entered maps, swept maps, events, common events, menu scenes and battles.
The boot guard entries and explorer errors are in `errors_and_notices`,
outside the coverage counts.

- **Drawn** counts distinct normalized strings containing letters from
  visible window rows or assembled bitmap draws. Open menu bitmaps carry the
  concrete window class. Bare event commands and undrawn window state provide
  context only.
- **Marked** counts strings containing `⟦EN⟧`, which shows that at least
  part of the drawn string passed through marker translation.
- **Source** counts unmarked strings the monitor's language check judges
  untranslated or partial. Ambiguous text can stay unclassified.
- **Coverage** divides marked by marked plus source. A run with no counted
  strings has no percentage.
- **Window title misses** list untranslated desktop titles separately from
  the drawn, source and coverage counts. A marker-translated title is omitted.
- **Overflow** counts distinct marked draws per bitmap and visible snapshot
  with residual post-fit geometry violations. Private JSON lists the text,
  class, font size, position, box, excess pixels and lines, and occurrence
  counts. The summary groups them by window and geometry category. A draw
  that hits two limits contributes to both category counts. Older feeds and
  runs with no usable feed have no overflow count. Earlier v3 feeds can
  include repeated paints within one snapshot. These cases are not counted, as none
  is a translation overflow: a draw that starts at or past the
  contents' right edge (plain draws) or bottom edge (`drawTextEx` draws, such
  as YEP-style `textWidthEx` measuring at `y = contents.height`), which is
  invisible in the source too, and the height,
  line-capacity and vertical-edge excess of `Window_ScrollText`, which
  scrolls its contents by design.
- **Intake candidates** estimates candidates for runtime intake using the monitor's
  display and source-language checks and excluding matches in extraction.
  This is a diagnostic count. The harness leaves the actual intake queue alone.
  The private `capitalisation_intake` list identifies candidates admitted by
  the lowercase language check. Review their source language independently
  when measuring false positives.

Each gap lists the drawing windows, observed command origins and matching
extraction or original data locations where available. Extraction matches
include the kind of text match, whether an answer exists and, for readable
data fields, whether the copy contains it. A matching marker in the copy
shows that a static rewrite landed at that location. A gap may still come
from a different location or a runtime redraw. Possible engine and enabled
plugin literal matches give additional leads. Original data matches are
bounded to 20 locations per string. Duplicate text can have several possible
origins. The aggregate groups gaps by provenance and generic window class.
Keep the run directories private. They can contain original game text and
paths.

The driver samples only the active event page under the state that exists
when it reaches the event. Locations, switches, actors and quest state can
make many branches inaccessible. Custom command handlers, custom input,
cross-scene scripts, image-baked text and text outside the monitor's hooks
can evade this sweep. A native modal dialog, a script that blocks the JS
thread or an engine crash can stop the run; the parent process bounds that
case. A completed sweep measures the surfaces it exercised. Counts are
comparable across runs only with the same game revision and run settings.
