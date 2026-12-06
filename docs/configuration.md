# Configuration

Owner of: every `config.json` key, its default and its effect, and the per-call log format. The design reasons behind individual keys live in the docs linked from the table.

Settings use shipped defaults until you change a value. The GUI validates and
saves each edit to `config.json` and keeps other keys, including keys from other
versions of RPGT. Confirm a typed value with Enter or leave the field to save it. You can also edit the file directly. RPGT sets
`config_version` to `4` on save. An omitted version means v1. A newer
config version reports an error and the file is kept. Older v4 readers can
still read the shared settings keys. When RPGT first saves settings with
legacy per-game maps, it keeps the previous file as `config.json.v4.bak`
(or the corresponding backup for its version).

| Keys | Default | Effect |
|---|---|---|
| `connections` | absent | Saved endpoint profiles. Each records `id`, `name`, `address`, `model`, optional `has_key` (a boolean), and optional `price_per_million` (USD, applied to input and output equally). The key itself is in the OS keychain. |
| `active_connection` | absent | ID of the saved profile used when `translator` is `"endpoint"`. |
| `source_language`, `target_language` | `auto`, `English` | Auto samples the game and tries the local language identifier first. If it abstains, RPGT can ask a general chat model or prompt you to choose the source. If the source and target match, Translate skips the run. |
| `ui_language` | absent (follow system) | GUI interface language as a BCP-47 tag (for example `en`, `ja`, `zh-Hans`, `pt-BR`). Absent follows the OS language with BCP-47 fallback to `en`. Changed from the top-bar globe menu; never changes `source_language`, `target_language`, or any game's pair. |
| `endpoint_translation_only` | false | Set to true if an endpoint alias hides a translation-only model. Such models never get a source-identification prompt. Known translation-only model names are recognized automatically. |
| `proton` | `""` (newest installed) | the one Proton every game launches under; a bare name is looked up among Steam's installs, a path is used as given |
| `gamescope` | false | run inside gamescope, which a few NW.js builds need to map a window at all |
| `gamescope_fullscreen` | false | **Start games full screen** opens the outer gamescope window in full screen. Requires Gamescope. |
| `launch_width`, `launch_height` | 1280, 720 | Gamescope output size in pixels. The menu offers common resolutions within the native display size and includes that exact size. It offers all presets when detection fails. |
| `launch_refresh` | native refresh rounded to the nearest preset, or 60 Hz | Gamescope refresh rate. The menu offers 30, 60, 90, 120, 144 and 165 Hz. |
| `translate_plugin_params` | true | plugin `@param` text |
| `translate_script_literals` | `allowlist` | text typed inside Script commands: `off`, `allowlist` (only a proven display sink) or `review` — see [script-text.md](script-text.md) |
| `translate_plugin_sources` | false | Set to true to rewrite display literals in the working copy's plugin JavaScript. The rewrite requires a proven sink and whole-file verification. Variants and overrides of engine methods can change what a call does. See [script-text.md](script-text.md). |
| `display_sinks`, `never_sinks` | `[]`, `[]` | callees this tool should treat as showing text / never, for sinks the engine cannot know |
| `plugin_commands` | `[]` | plugin commands whose arguments hold text: `{"command": "…", "display_args": [i]}`; common commands ship in a stock table read out of plugin bodies |
| `display_variables` | `[]` | variable ids whose Control-Variables Script operands store text the game draws through `\v[id]` (only whole-single-literal operands are ever rewritten) |
| `library_paths` | Linux: `["~/.steam/steam/steamapps/common/RPGM_games"]`. Windows: Steam's `steamapps\common` folder when Steam is installed (`SteamPath` under `HKCU\Software\Valve\Steam`), otherwise `[]` | Folders scanned by the GUI and `library`. An empty list disables discovery. When this key is absent, the old `library_path` is read as a one-item list. Editing the folders in Settings replaces that legacy key. |
| `measure_coverage` | true | **Active Translation Monitoring** (Settings → Advanced; the key keeps its original name): start the [screen-text monitor](observe.md) when launching a game from the GUI. [Auto fix](live-translation.md#auto-fix) starts it for its own sessions even when this is off. |
| `auto_fix_default` | true | **Auto fix for new games** (Settings → Games): a game with no choice of its own starts with [Auto fix](live-translation.md#auto-fix) on once it has any translation, and a Unity game from the start. |
| `translator` | `"endpoint"` | Select the active connection, or use `{"managed":"catalogue-id"}` for a managed model, or `{"managed":"user-…"}` for a GGUF added under [Bring your own model](local-hosting.md#bring-your-own-model). When absent, the old `managed_model` key still selects its catalogue model. |
| `improve_model` | ignored | Removed after 1.0.0: one model does everything, so the selected `translator` also does Auto fix's retries and the editor's Improve and judge. A key left by 1.0.0 is ignored and kept as it is; it is never read or turned into the translator. |
| `translation_gpu` | auto | Managed translation device. Accepts `auto`, `cpu`, or a GPU ID from `rpgt hardware`. |
| `game_gpu` | auto | Linux game display device. Accepts `auto` or a GPU ID from `rpgt hardware`. |
| `cpu_only` | false | Legacy CPU-only setting for managed models. Read if `translation_gpu` is absent. |
| `system_check_popup` | true | **Notify when missing** (Settings → System check). The popup's **Don't show again** sets it to false. |
| `system_check_seen` | absent | The missing items the user last dismissed in the system-check popup, as item keys (`["proton", …]`). The popup does not repeat for the same set; it is cleared once nothing is missing. See [Platforms](platforms.md#system-check). |
| `setup_completed` | absent | Marks a completed or skipped first-run wizard. The wizard appears when `config.json` is absent. |
| `accepted_licences` | absent | Model licences you accepted, with their terms, link and date. |
| `text_fit_enabled`, `text_fit_single_line`, `text_fit_multi_line`, `text_fit_messages`, `text_fit_min_font_size` | true, true, true, false, 8 px | Text fitting. Set **Smallest font size** under **Settings → Translation** (**Text fitting**) or set `text_fit_min_font_size` to a whole number from 8 through 96. Earlier configs use 8 px when the key is absent and retain explicitly chosen sizes within this range. See [Text fitting](text-fit.md). |
| `copy_mode_default` | false | **Full copy for new games** (Settings → Games). Off: new MV and MZ games use load-time translation, with the [translation file](translation-file.md) beside the game's executable and a thin working copy. On: new games get a full working copy with the translations written into its files. Each game remembers its own choice; changing this never switches a game that already has one. |
| `games` | absent | One record per game key. The optional `mode` is `"load_time"`, `"draw_time"` or `"copy"`. Set it from the game page's **⋯** menu or with `--mode` on `translate`, `inject` and `launch`. The optional `auto_fix` boolean is set by the game page toggle. Omitted choices inherit the existing working copy's mode or the applicable default. Engines without load-time translation always use a game copy. |
| `translation_mode` | absent | Overrides every game's choice when set by hand: `"copy"` writes translations into the working copy's files; `"load_time"` keeps them in the translation file and leaves the copy's data files original; `"draw_time"` uses the same file and copy, but changes nothing in the game's memory and applies every translation where text is drawn ([The translation file](translation-file.md#change-text-on-draw)). |
| `unity_il2cpp` | false | **Unity IL2CPP games** (Settings → Games): play and translate Unity games built with IL2CPP. RPGT then downloads another BepInEx (34 MB, from builds.bepinex.dev), and the game's first start takes longer and downloads Unity's base libraries (from unity.bepinex.dev). |
| `working_copy` | absent | Overrides how working copies are built when set by hand: `"thin"` clones or hard-links what the game only reads, `"full"` copies every file (clones still apply). Without it, load-time translation and Unity games get a thin copy, and other games a full one. |
| `text_backstop_enabled` | `true` | Apply cached runtime text substitutions when drawing. Re-inject to apply a setting change. |
| `keep_activity_log` | true | Save typed Activity events locally, including any game text they contain. Set under **Settings → Activity and storage**. |
| `check_for_updates` | true | **Check for updates at start-up** (Settings → Activity and storage). When true, the GUI checks GitHub's `releases/latest` once at start-up. When false, RPGT makes zero network requests for updates. The CLI never checks. |
| `activity_keep_days`, `activity_keep_mb` | 30, 200 | Maximum age in days since a session started and total size of saved Activity logs in MB (1 MB = 1,000,000 bytes). RPGT prunes the oldest saved sessions first and keeps files still being written. |
| `trace_api` | false | also dump the raw body of every API call to the log — see *What a call is doing* below |

RPGT reads the old `copy_mode_games`, `draw_time_games` and
`auto_fix_games` maps and combines them under `games` on save. When both
old mode flags are true, the game copy choice wins.

## Expert translation overrides

**Settings → Advanced** offers **Request logging** for troubleshooting. RPGT
chooses translation settings automatically. Self Host uses its [model
profiles](local-hosting.md). Local and External use the defaults below unless
you supply an override in `config.json`. Existing overrides are preserved
when the GUI saves other settings.

| Keys | Endpoint default | Effect |
|---|---|---|
| `batch_strings`, `batch_chars` | 40, 4500 | Limits on strings and source characters per batch. |
| `parallel_requests` | 16 | Maximum in-flight batches (1–64). Each run starts at one. RPGT increases concurrency as successful throughput rises and backs off on rate limits, latency increases or errors. |
| `temperature`, `timeout` | 0.3, 600 | Request sampling temperature and time-out in seconds (minimum 30). |
| `no_thinking`, `thinking_effort` | false, `"xhigh"` | The **Thinking** column on **Translator → Local** and **External** saves a per-connection choice (default **Off**) whenever a model's control has been measured, and syncs these settings for the active connection. Existing configs keep their current choice for the connection in use. The file also accepts `"off"` (or `"none"`), `"minimal"`, and `"max"`. A verified budget control uses `"low"` through `"xhigh"`. Tuned models manage thinking themselves. Source-language detection always requests thinking off. |
| `max_tokens` | null | Legacy endpoint cap for non-translation requests that have no stage cap. The retry ladder raises a cap for empty replies at a token limit. |

On first read, a config with the v1 endpoint fields `api_url`, `api_key` or
`model` migrates them to a profile. RPGT verifies a `config.json.v1.bak`
copy of the old settings with the API key omitted before replacing the
config. If the OS cannot store the legacy key, RPGT uses it from the
existing config and retries migration on a later load. A key previously
scoped to an old address stays associated with that address. See
[Connections](connections.md) for discovery, privacy and hosted API behavior.

The legacy `translate_comments` setting is retired. The scanner includes
event comment tag values when plugin documentation or `observe --learn`
establishes their display role. Existing configuration files keep unknown
keys when saved. See [Text inside the game's own code](script-text.md).

**What a call is doing.** A translation call can sit inside one HTTP request for
minutes, and "Translating · 04:12" is not an explanation. Every call therefore
reports itself to the log — in the window and in the terminal — twice:

```
→ api #7 qwen2.5 · 4.1 KB request · max_tokens 2048 · grammar json_object · reasoning_effort=xhigh · temp 0.3 · up to 600 s · batch of 10 · stage translate
← api 200 in 41.7s · 1.9 KB · tokens 1180→390 (210 thinking) · finished stop
```

The first line is written **before** the request, because it is the only thing
that can explain a wait that has not finished: the prompt size, the thinking
level and the token ceiling are what the seconds are being spent on, and `up to
600 s` is how long it may take. The second is the ledger — status, seconds, the
server's own token report, the thinking pass split out where it reports one, and
why the model stopped (`stop`, `length`, `content_filter`). A retry reads as
`retry 2`; a failure says what happens next (`retrying`, `giving up`) and prints
the body the server or the model sent, because "bad JSON from API" is only
actionable once you can see what arrived. `trace_api` adds the whole response
body of every successful call; it is off by default because a body carries the
game's own text.

A body is a block of wrapped lines under its own timestamp, not one clipped row —
so the log pane takes its height from you: drag its top edge, and it opens at that
height from then on.

With automatic source detection, `state/source-<hash>.json` records each
game's detected language, using a hash of its canonical path. The record
uses `"version": 1`. An unstamped record is v1. A newer version reports an
error when the operation needs the saved source language.


## Playing games

Gamescope settings are under **Settings → Playing**. When gamescope
isn't installed, the controls are unavailable and a launch with `gamescope`
on starts a normal window instead, with a one-time notice. Existing width,
height and refresh values use the nearest offered mode when they fall outside
the lists. RPGT leaves saved values in place until you select a different
option. After reconnecting a display, reopen RPGT to detect its mode again.
The `launch` command accepts explicit `--width`, `--height` and `--refresh` overrides.

## Saved Activity

When saving is on, RPGT writes Activity events under
`<app dir>/activity/`. Each `<session-start>-<pid>.jsonl` file uses UTC
Unix milliseconds for its start and `"v": 1` on each record. The local
`index.json` (`"v": 1`) records session start and end times, clean
shutdown, games and event counts. After an interrupted session, RPGT
recovers completed records and marks the session as ended unexpectedly.
Activity stays on this machine and follows its own setting independently
of `trace_api`.

**Keep activity between sessions** controls saving on the current
and future runs. Turning it off preserves previously saved sessions and
keeps the live log available. Turning it back on saves subsequent events.
**Delete saved activity** asks for confirmation and removes existing saved
sessions, including the saved part of the current session. If saving is
still on, new events start a new file. The CLI’s `activity` commands read
the history without starting a new session.

## Local telemetry and cache files

Telemetry under `telemetry/` uses JSON Lines with a per-event `"v": 1`. A
reader should treat unstamped lines as v1 and report unsupported versions.
The optional human-readable `rpgmrt_debug.log` prefixes new messages with
`[v1]`. Each file under `telemetry/` rotates to `<name>.1` (replacing an
older `.1`) when an append would pass 8 MiB.

See [Translation cache](cache-format.md) for the shared cache,
per-game overrides, and migration.

## Environment variables

`RPGMRT_HOME` overrides the data directory (`~/.rpg-translator` on Linux,
`%LOCALAPPDATA%\RPGMrt` on Windows), which holds config, cache, Activity and telemetry. Useful
for an isolated trial run against a different endpoint; the end-to-end tests
use it so they can never touch the real cache.

`RPGMRT_DEBUG`, when set to any value, writes the human-readable
`telemetry/rpgmrt_debug.log`.

`RPGMRT_RENDERER` (`glow` or `wgpu`) chooses which renderer the window tries
first, and on Windows `WGPU_BACKEND` (`dx12`, `vulkan`, `gl`) picks the wgpu
backend. See [The window](platforms.md#the-window).

`RPGT_UI_LANGUAGE` overrides `ui_language` and the OS language for the GUI (for
example `RPGT_UI_LANGUAGE=en-XA` in debug builds for pseudo-locale testing and
screenshot capture).

### Library scan summaries

RPGT keeps disposable, versioned scan summaries under
`<app dir>/scan-summaries/`. The library reads existing summaries before
scanning changed games in the background, starting with the most recently
selected games. It checks data and plugin file sizes and modification times,
extraction options, and the scan-rule version. Translation progress uses the
current cache for the selected language pair. Summaries store source hashes and
counts for that calculation. Removing the folder makes RPGT rebuild the
summaries on the next refresh. `scan-summaries/started/` holds one
`{"version":1}` file per game, whose modification time is when Translate was
last started on it; it only orders the **Translated** section. Whether a game
counts as started is read from the pair's game list
([cache format](cache-format.md)), so Clear translations removes it.
