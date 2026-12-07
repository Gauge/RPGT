# Configuration

Code entry points: `crates/core/src/config/settings.rs` (`settings!` macro), `crates/core/src/config.rs` (`Settings::extra` for untyped keys)

Owner of every `config.json` key, its default and effect, and the per-call log format.

Settings use shipped defaults until changed. The GUI validates and saves each edit (Enter or blur) to `config.json` while preserving unknown keys and setting `config_version` to `4` (omitted = v1; newer versions error and keep the file). On first migration from legacy per-game maps, RPGT saves `config.json.v4.bak`.

| Keys | Default | Effect |
|---|---|---|
| `connections` | absent | Saved endpoint profiles (`id`, `name`, `address`, `model`, optional `has_key`, optional `price_per_million` USD). Keys live in the OS keychain. |
| `active_connection` | absent | Saved profile ID used when `translator` is `"endpoint"`. |
| `connection_key_warning` | absent (runtime only) | In-memory warning when a connection key is session-only, unreadable from keychain, or awaiting migration; never saved. |
| `source_language`, `target_language` | `auto`, `English` | `auto` uses local language ID, falling back to a general chat model or prompt. Translate skips when source equals target. |
| `ui_language` | absent (OS default) | GUI BCP-47 tag (e.g. `en`, `ja`, `zh-Hans`, `pt-BR`); falls back to `en`. Changed via top-bar globe; never alters game languages. |
| `endpoint_translation_only` | false | Mark an endpoint alias as translation-only so it never receives source-ID prompts (known names are recognized automatically). |
| `proton` | `""` (newest installed) | Proton build name (looked up in Steam) or explicit path. |
| `gamescope` | false | Launch inside gamescope (needed by some NW.js builds). |
| `gamescope_fullscreen` | false | Open the outer gamescope window full screen (**Start games full screen**). |
| `launch_width`, `launch_height` | 1280, 720 | Gamescope output pixels (menu offers presets up to native display size). |
| `launch_refresh` | native preset or 60 Hz | Gamescope refresh rate (30, 60, 90, 120, 144, 165 Hz). |
| `translate_plugin_params` | true | Extract plugin `@param` text. |
| `translate_script_literals` | `allowlist` | Script command literals: `off`, `allowlist` (proven sinks only), or `review` ([script-text.md](script-text.md)). |
| `translate_plugin_sources` | false | Rewrite proven display literals in working-copy plugin JS with whole-file parse checks ([script-text.md](script-text.md)). |
| `display_sinks`, `never_sinks` | `[]`, `[]` | Custom callees treated as display sinks / never sinks. |
| `plugin_commands` | `[]` | Extra plugin commands with text args: `{"command": "…", "display_args": [i]}`. |
| `display_variables` | `[]` | Variable IDs whose single-literal Control Variables Script operands are drawn via `\v[id]`. |
| `library_paths` | Linux: `["~/.steam/steam/steamapps/common/RPGM_games"]`; Windows: Steam `steamapps\common` (`SteamPath` under `HKCU\Software\Valve\Steam`) or `[]` | Folders scanned by GUI and `library` (`[]` disables). Reads legacy `library_path` if absent; saving replaces it. |
| `measure_coverage` | true | **Active Translation Monitoring** (Settings → Advanced): run the [screen monitor](observe.md) during GUI Play ([Auto fix](live-translation.md#auto-fix) always enables it for its own sessions). |
| `auto_fix_default` | true | **Auto fix for new games** (Settings → Games): enable Auto fix once a game has any translation (Unity from start). |
| `translator` | `"endpoint"` | Active connection, `{"managed":"catalogue-id"}`, or `{"managed":"user-…"}` ([Bring your own model](local-hosting.md#bring-your-own-model)). Reads legacy `managed_model` if absent. |
| `improve_model` | ignored | Legacy key kept as-is and ignored; `translator` handles Improve too. |
| `translation_gpu` | `auto` | Managed translation device: `auto`, `cpu`, or GPU ID from `rpgt hardware`. |
| `game_gpu` | `auto` | Linux game display GPU: `auto` or GPU ID from `rpgt hardware`. |
| `cpu_only` | false | Legacy CPU-only flag; read only when `translation_gpu` is absent. |
| `system_check_popup` | true | **Notify when missing** (Settings → System check); **Don't show again** sets false. |
| `system_check_seen` | absent | Item keys last dismissed in the System check popup (e.g. `["proton", …]`); cleared when all pass ([Platforms](platforms.md#system-check)). |
| `setup_completed` | absent | Marks a completed/skipped first-run wizard (shown when `config.json` is absent). |
| `accepted_licences` | absent | Accepted model licences (terms, link, date). |
| `text_fit_enabled`, `text_fit_single_line`, `text_fit_multi_line`, `text_fit_messages`, `text_fit_min_font_size` | true, true, true, false, 8 px | Text fitting controls (`text_fit_min_font_size`: integer 8–96; see [Runtime text display](text-fit.md)). |
| `copy_mode_default` | false | **Full copy for new games** (Settings → Games): off = load-time translation + thin copy; on = full copy. Never switches existing games. |
| `games` | absent | Per-game records: optional `mode` (`"load_time"`, `"draw_time"`, `"copy"`) and `auto_fix` boolean. Combines legacy `copy_mode_games`, `draw_time_games`, and `auto_fix_games` on save (`copy` wins on conflict). |
| `translation_mode` | absent | Hand-edit global override (`"copy"`, `"load_time"`, or `"draw_time"`; see [The translation file](translation-file.md)). |
| `unity_il2cpp` | false | **Unity IL2CPP games** (Settings → Games): enable IL2CPP support (downloads 34 MB BepInEx from `builds.bepinex.dev`; first launch fetches Unity base libs from `unity.bepinex.dev`). |
| `working_copy` | absent | Hand-edit copy layout override: `"thin"` or `"full"`. |
| `text_backstop_enabled` | true | Apply cached runtime substitutions when drawing (re-inject to apply changes). |
| `keep_activity_log` | true | Save Activity events locally under `<app dir>/activity/` (Settings → Activity and storage). |
| `check_for_updates` | true | **Check for updates at start-up**: single GUI check to GitHub `releases/latest` (false = zero requests; CLI never checks). |
| `activity_keep_days`, `activity_keep_mb` | 30, 200 | Retention cap for saved Activity logs (days; 1 MB = 1,000,000 bytes; oldest pruned first). |
| `trace_api` | false | Log full raw API request/response bodies (**Settings → Advanced → Request logging**). |
| `warn_visible_diagnostics` | absent (legacy, ignored) | Ignored legacy boolean, preserved on save. |

## Expert translation overrides

RPGT chooses translation settings automatically (Self Host uses [model profiles](local-hosting.md)). Local and External endpoints use these defaults unless overridden in `config.json` (preserved on GUI save):

| Keys | Default | Effect |
|---|---|---|
| `batch_strings`, `batch_chars` | 40, 4500 | Max strings and source characters per batch. |
| `parallel_requests` | 16 | Max in-flight batches (1–64); starts at 1 and scales dynamically. |
| `temperature`, `timeout` | 0.3, 600 | Sampling temperature and request timeout in seconds (min 30). |
| `no_thinking`, `thinking_effort` | false, `"xhigh"` | Synced from the **Thinking** column on Local/External (default **Off** when measured). Accepts `"off"`/`"none"`, `"minimal"`, `"low"`–`"xhigh"`, `"max"`. Source detection always requests thinking off. |
| `max_tokens` | null | Legacy cap for non-translation requests without a stage cap (retry ladder raises on empty length-capped replies). |

**Legacy v1 migration:** On first read, `api_url`, `api_key`, `api_key_endpoint`, and `model` migrate into a saved profile (storing the key in the OS keychain under its matching endpoint profile and backing up to `config.json.v1.bak` without the key; see [Connections](connections.md)). Legacy `translate_comments` is retired (comment tags are extracted via plugin docs or `observe --learn`).

## What a call is doing

Every API call logs twice—before sending and on reply:

```
→ api #7 qwen2.5 · 4.1 KB request · max_tokens 2048 · grammar json_object · reasoning_effort=xhigh · temp 0.3 · up to 600 s · batch of 10 · stage translate
← api 200 in 41.7s · 1.9 KB · tokens 1180→390 (210 thinking) · finished stop
```

The second line reports status, elapsed time, token counts (with thinking tokens when reported), and finish reason (`stop`, `length`, `content_filter`). Retries log as `retry 2`; failures print the response body and next step (`retrying`, `giving up`). `trace_api` also logs successful bodies (off by default because bodies hold game text).

Detected source languages are stored per game in `state/source-<hash>.json` (`"version": 1`).

## Playing games, Activity, telemetry, and scan summaries

- **Playing games:** Gamescope settings live in **Settings → Playing** (disabled when gamescope is absent; `rpgt launch` accepts `--width`, `--height`, `--refresh`).
- **Saved Activity:** Stored locally under `<app dir>/activity/` when `keep_activity_log` is on, pruned by `activity_keep_days`/`activity_keep_mb` (**Delete saved activity** clears it).
- **Local telemetry & cache:** Local-only telemetry writes to `<app dir>/telemetry/` (rotates at 8 MiB to `.1`; close RPGT and delete folder to clear). Cache details: [Translation cache](cache-format.md).
- **Library scan summaries:** Disposable per-game summaries under `<app dir>/scan-summaries/`; deleting while closed rebuilds them on next refresh.

## Environment variables

- `RPGMRT_HOME`: Overrides the data directory (`~/.rpg-translator` on Linux, `%LOCALAPPDATA%\RPGMrt` on Windows).
- `RPGMRT_DEBUG`: Any value enables `telemetry/rpgmrt_debug.log`.
- `RPGMRT_RENDERER`: `glow` or `wgpu` (and Windows `WGPU_BACKEND`: `dx12`, `vulkan`, `gl`; see [The window](platforms.md#the-window)).
- `RPGT_UI_LANGUAGE`: Overrides `ui_language` and OS language (e.g. `RPGT_UI_LANGUAGE=en-XA` in debug builds).
