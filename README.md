<p align="center"><img src="assets/icons/rpgt-128.png" width="128" height="128" alt="RPGT icon: a blue tome with a gold ring holding あ and A"></p>

# RPGT (Role Playing Game Translator)

RPGT translates RPG Maker and Unity games **from any language to any language**
with a large language model, and gives you a playable translated copy. The original
game is never modified.

**[Download RPGT](https://gauge.github.io/RPGT/)** for Windows or Linux, with short setup steps.

> **What to expect**
> - **Best results:** Japanese → English. Other pairs work, with their own
>   recommended models.
> - **Windows:** tested in a Windows 11 virtual machine. **Known limit:** there
>   is no testing on real Windows hardware with a GPU. Self Host on CUDA or
>   Vulkan, RPG Maker MZ games (which need WebGL) and Unity games have not been
>   run on Windows.
>
> Features below are marked **today** or **planned**.
>
> **New here?** Start with [Getting started](docs/getting-started.md).

## What RPGT is

RPGT is a translation tool for RPG Maker and Unity games. Its core is written in Rust
and it ships as one program for Linux and Windows. It translates every piece of
text a player can read, from any language to any language, and produces a
playable translated copy for each target language. It never modifies the
original game files. The only file it adds to a game's folder is the
[translation file](docs/translation-file.md) of an MV or MZ game, beside
`Game.exe`.

It works out of the box:
- it finds AI model servers running on this machine;
- it connects to any OpenAI-compatible endpoint you give it;
- or it downloads and runs a hand-picked local model for you on llama.cpp,
  using your GPU when you have one.

**Translate** fills in missing and failed lines in a single batched pass.
**Play** is its own button, because playing while translating is the normal
way to use RPGT. While you play, **Auto fix** translates the untranslated
text you see, and the rest of that map or menu, and swaps the answers in live
within a few seconds. Lines that failed before are retried with the selected
model. The game page's progress bar tracks its work (with a **Screen** section for
text found on screen, and counts of queued and failed lines), and **Activity**
lists anything it couldn't translate. See
[Auto fix](docs/live-translation.md#auto-fix). The
advanced editor can also ask for a suggestion for one line. See
[Improve](docs/improve.md).

Text the scanner missed, which the screen monitor detects while you play, is
queued for the next run automatically. A finished translation exports as one
file that anyone can import and apply to their own copy of the game.

## Priorities

**Hard constraints.** These are never traded for anything:

1. **Never break the game.** A translation that could change how the game
   behaves is not written.
2. **Never lose the user's work.** Translations, saves and settings survive
   every operation.

**Primary goals.** These are of equal weight, and pursued inside the
constraints:

3. **Language-agnostic.** No source or target language is special. Nothing in
   the tool assumes a language or a writing system, and every supported pair
   is tested.
4. **All player-facing text is translated**, except text drawn into images.
   Coverage is measured, and a gap is a bug.

**The quality bar that follows from them:**

5. **It reads well on screen.** Text fits, wraps by each language's rules, and
   uses a font that has the target language's characters.

How these are enforced is in [`CONTRIBUTING.md`](CONTRIBUTING.md).

## Features

### Games
- RPG Maker **MV and MZ**, in root, `www/` and unpacked `package.nw/`
  layouts, including games inside up to three single-folder wrappers:
  **today**.
- RPG Maker **VX Ace**, packed (`Game.rgss3a`) or with a loose `Data/`
  folder, always translated in a game copy, with message text wrapped as
  it is written: **today**. Script sections are not translated.
- **Unity**, Windows builds: **today**. Not native Linux builds, games with
  anti-cheat, or games that already have a mod loader.
  See [how Unity games are translated](docs/getting-started.md#unity-games).
  - Games built with IL2CPP are translated only while you play. First turn on
    **Unity IL2CPP games** in **Settings → Games**.
  - **Not yet:** text in pictures.
- Folders RPGT cannot translate are listed under **Not supported** with the
  reason or their engine, when the file names show it (Unreal, Godot, Ren'Py,
  TyranoBuilder, Kirikiri, Wolf RPG, GameMaker, RPG Maker XP/VX and
  2000/2003, HTML5), or as **Not a game** when there is nothing to start.
- Each engine is its own module, so XP, VX and 2000/2003 can be evaluated
  after VX Ace: **planned**.

### Platforms
- **Linux**, including Steam Deck. Supports native Linux NW.js builds and
  Windows builds through Proton.
- **Windows** runs the game executable directly.
- See [platform behavior and verification](docs/platforms.md).
- macOS is not supported.

### Models
- Any **OpenAI-compatible endpoint** (Ollama, LM Studio, llama.cpp, vLLM,
  hosted gateways): **today**. The endpoint is probed and its capabilities are
  measured, not guessed: [`docs/model-selection.md`](docs/model-selection.md).
- **Detects local AI services** on this machine automatically: **today**.
  In **External**, add a server by address or use **Scan network** to find
  servers on your private network.
- **Managed local models** on Linux x64 and Windows x64: **today**.
  - A hand-picked catalogue of CPU-capable models and options for dedicated GPUs.
  - The app downloads them, checks them, runs them on llama.cpp and stops them
    again.
  - RPGT chooses a GPU automatically. Choose a specific GPU or **CPU only** under **Translator → Self Host** (**Translation device**).
  - Each model has its own tuned prompting.
  - Compare model ratings by language pair, and test Local or External models
    with synthetic lines before choosing one for a game.
  - Which model suits which hardware: [Getting started](docs/getting-started.md#3-pick-a-model-for-your-hardware).
  - Bring your own GGUF: **Your models** in Self Host checks that it loads and
    labels it **RPGT-tested** (the same file as a catalogue model),
    **based on &lt;model&gt;** (another file of a catalogue model) or
    **not tested by RPGT**.
  - Details: [`docs/local-hosting.md`](docs/local-hosting.md).
- **Saved connection profiles**, OS keychain storage, and token estimates and
  rate-limit handling for hosted APIs: **today**. See [Connections](docs/connections.md).

### Translation
- **Translate** batches strings, keeps the game's names consistent, and
  protects and verifies control codes. It caches completed work so a run
  can resume at any time. For RPG Maker MV and MZ it works in rough play
  order: names, menus and the database first, then common events, then the
  maps reachable from the start map, then the rest. While you play during
  Translate, the map you are on and lines shown untranslated go first.
- **Plugin text prepared in advance:** after the game data, Translate reads
  the text the game's plugins and scripts draw ("Preparing plugin text") and
  translates it too. It never edits that code; the answers are swapped in
  when the text is drawn. See [the lookahead pass](docs/text-fit.md#plugin-text-found-before-play-the-lookahead-pass).
- **One model for everything:** the model you select in **Translator** does
  Translate, Auto fix and the editor's Improve. You can switch models at any
  time, even while Translate runs: the lines being asked finish, then the
  rest go to the new model. Lines Translate couldn't do are asked again on
  the next Translate; the run ends saying how many are left. See
  [Switching models](docs/live-translation.md#switching-models).
- **Improve** in the advanced editor uses the scene and a judge to suggest a
  better translation for one line. See [Improve](docs/improve.md).
- **One shared cache per language pair**, so a string translated once is
  never paid for twice, in any game: **today**. Per-location overrides, so
  the same line can read differently where context demands it: **today**.
- **Supported languages**: Japanese, Chinese (Simplified and Traditional),
  Korean, English, Spanish, Portuguese (Brazil), French, German, Russian,
  Vietnamese, Indonesian and Thai, in any pair. Other languages can be chosen
  but are unsupported for now, and the app says so. Japanese → English gets
  the best results.
- **Interface languages:** choose the app's language from the globe in the top
  bar (English, Japanese, Korean, Simplified Chinese, Traditional Chinese,
  Spanish, Portuguese (Brazil), French, German and Russian); it follows your
  system language until you choose one. The CLI, logs and Activity event lines
  stay English.

### Coverage in RPG Maker games
- **Translated today:**
  - data files, dialogue, choices, names, menus and system terms;
  - plugin settings that hold text;
  - dialogue in supported plugin data files ([format and evidence rules](docs/plugin-data-files.md));
  - names, nicknames and profiles that events change during the game;
  - text inside Script commands, only where the game's code is proven to
    display it ([`docs/script-text.md`](docs/script-text.md));
  - opt-in and off by default: display text inside plugin source files,
    rewritten in the working copy only after whole-file verification
    (`translate_plugin_sources`, see [plugin source files](docs/script-text.md#plugin-source-files)).
- **Planned:**
  - plugin settings learned from the game rather than configured;
- **Runtime backstop today:** cached answers for observed text that the scanner
  cannot safely place, and for plugin text prepared in advance, are used when
  the text is drawn. The engine's own name-entry commands are drawn in the
  target language's core words (for example **Page** and **OK** in English).
  See [runtime text display](docs/text-fit.md).
- **Active Translation Monitoring** (**Settings → Advanced**): while you
  play, the monitor measures the share of on-screen text that was translated,
  and **Auto fix** uses it to find untranslated text. Gaps the tool can fix are
  queued for the next **Translate**, and gaps it can't fix go into a
  diagnostics report. See [`docs/observe.md`](docs/observe.md).
- **Never translated:** text inside images and editor-only names and notes.
  Event comment tags documented or observed as display text contribute only
  their display values.

### On screen
- Text that would overflow is shrunk to fit, including cells inside status
  screens: **today**. See [`docs/text-fit.md`](docs/text-fit.md).
- Message windows and bounded rich-text blocks wrap using Unicode line-break
  properties. The working copy uses target-script fallback fonts. The drawing
  plugin supports RTL runs; RTL game pairs remain outside the tested set.

- **Game popups and errors** appear in Activity and the game page's Details.
  See [game diagnostics](docs/boot-check.md).

### Saves
- When the translated copy is created, the original's existing saves are
  copied into it. From then on they are separate, except for
  [Unity games on Windows](docs/saves.md#unity-games).
- A rebuild offers to replace the copy's saves with the original's again, and
  backs up the copy's saves first.
- Saves never move from the copy to the original.
- **Today**: in-folder saves and identifiable NW.js browser saves are copied
  at creation, and **Rebuild working copy…** keeps or replaces them as above.
  See [`docs/saves.md`](docs/saves.md).

### Sharing
- **Share the translation file** (MV and MZ): **today**. The translation file beside
  `Game.exe` is the whole translation, in both modes: copy it next to the
  other copy's `Game.exe`, and RPGT takes it in when it scans that game,
  keeping any line edited there. See
  [The translation file](docs/translation-file.md).
- An **advanced editor** for reviewing translations.
  See [Edit translations](docs/editor.md) for search, editing, review,
  Improve, and the CLI commands.

## Out of scope, permanently

- Playing the game for you. There is no cheating, botting or auto-play of
  your game.
- Engines other than RPG Maker and Unity.
- Screen overlays and OCR. RPGT changes the text inside the game's own
  working copy (in its files, and at draw time for text no file holds); it
  never reads the screen or draws over it.
- Modifying original game files.
- Moving saves from a translated copy back to the original.
- Distributing whole translated games.

## How it works

```
detect → scan → translate (LLM, cached, resumable) → inject → launch
```

- **detect**: recognize the game's engine and layout. Anything unsupported is
  refused cleanly.
- **scan**: collect every player-facing string with its exact location. Data
  files are read by an engine-derived spec. Event commands are read by their
  roles. Script text is read by what it is handed to.
- **translate**: replace each control code with a numbered marker such as `§1§`,
  batch the strings with their context, call the model, then verify every
  code survived and the answer is really in the target language. The result
  goes into the cache.
- **inject**: build the working copy `<app dir>/games/<game>.<target>/` (one
  per target language). For MV and MZ, write the [translation file](docs/translation-file.md)
  that the copy applies as the game loads. With **Full copy**, the translations
  are written into the copy's files instead, at
  their exact locations. Both start from the untouched original every time.
- **launch**: run the translated copy using the local [platform integration](docs/platforms.md).

## Install

Download the latest release from
[GitHub Releases](https://github.com/Gauge/RPGT/releases): the Linux
tarball (`rpgt-<version>-linux-x86_64.tar.gz`) or the Windows zip
(`rpgt-<version>-windows-x86_64.zip`), and `rpgt-<version>-SHA256SUMS`.
Check the download before you extract it:

```sh
sha256sum -c --ignore-missing rpgt-<version>-SHA256SUMS
```

On Windows, compare the output of
`Get-FileHash rpgt-<version>-windows-x86_64.zip` in PowerShell with the
line in `SHA256SUMS`.

**Linux x86-64.** Extract the release tarball and run `./rpgt` from the
extracted folder. To add an application menu entry, install the binary on
your `PATH` and copy the included desktop entry and icons into your user data
directories.

```sh
data="${XDG_DATA_HOME:-$HOME/.local/share}"
install -Dm755 rpgt "$HOME/.local/bin/rpgt"
install -Dm755 rpgt-ct2 "$HOME/.local/bin/rpgt-ct2"
install -Dm644 RPGTTranslate.dll "$HOME/.local/bin/RPGTTranslate.dll"
install -Dm644 rpgt.desktop "$data/applications/rpgt.desktop"
cp -r icons "$data/"
```

**Windows x86-64.** Extract the release zip to a folder and open
`rpgt.exe`. For command-line use, run `.\rpgt` in PowerShell or
`rpgt` in a Command Prompt in that folder: that runs `rpgt.com`, the
console launcher, which waits for the command and returns its exit code.

To build from source instead, see [`CONTRIBUTING.md`](CONTRIBUTING.md#building).

RPGT checks for the software it uses when it starts (Proton and gamescope on
Linux; the Visual C++ runtime and GPU drivers on Windows; free disk space on
both) and links each missing item to the [install guide](docs/install-guide.md),
which also ships in both archives.

## Usage (today)

**GUI.** Run `rpgt` with no subcommand. First launch offers setup for
your target language, translator and game folders. In **Settings**, add an
individual game folder or a parent folder with several games, and change how
games launch. **Translator** selects one translator for the app. In **Self
Host**, choose a language pair to compare ratings and pick
the best measured model that fits your PC. Download it and click **Use**.
RPGT starts its server when you translate and stops it when you quit or
change translator. **Local** finds AI services on this PC. In **External**,
enter a name, the endpoint address and any required key, then click **Test
and save**. Use the saved profiles to switch translators. In either tab,
**Test** runs the selected pair on synthetic text and shows the result in
the table.

Search the **Library** and select a game to see translation progress for its
language pair. A game moves to **Translated**, at the top, as soon as you
press Translate on it, with its progress shown until it is complete, and
leaves only when you clear its translations. The game's title is the first
thing Translate asks for, and the translated title replaces the original in
the list (hover for the original). The source language is detected and
remembered per game, showing **Choose…** when it can't be detected so you can
pick it yourself. Games already in the target language can go straight to
**Play**. **Translate** fills in missing and failed lines. For MV and MZ it then
writes the game's translation file, which a thin working copy applies as the game loads
(or, with **Full copy** in the **⋯** menu, writes the
translations into a full working copy's files). **Play** launches that copy and creates it if
needed, including for games you have yet to translate. You can play during
translation and see new answers as the game redraws its text. See
[Play while translating](docs/live-translation.md). With **Active
Translation Monitoring** on (**Settings → Advanced**), **Auto fix** fixes
untranslated text as you see it, and the game page's progress bar counts its
work in the **Screen** section along with queued and failed lines. The coverage
measurement itself is in `rpgt coverage`.
Open **Activity** in the top bar to see translations, AI requests, gameplay
sightings, problems and app events. Choose **This session** or an earlier
session, filter by type or game, and search messages. Copy the filtered view
or all events, or use **Save to file** to export the selected session.
Control local Activity history under [Settings → Activity and storage](docs/configuration.md#saved-activity).

**CLI.** The same operations, for scripts and for terminals without a display.

```
rpgt                        # open the window
rpgt hardware               # list GPUs and their IDs, and the selected backend
rpgt models                 # list managed models, fit, and download state
rpgt models --pair ja:en    # compare ratings for Japanese → English
rpgt models test <id|connection> --pair ja:en [--gpu <id|auto|cpu>]
                              # test a downloaded or added model, or a saved endpoint
rpgt models download <id>   # download or resume, then verify the model
       [--accept-licence]     # accept its licence conditions without asking
rpgt models use <id>        # select a downloaded or added model for the app
rpgt models inspect <file.gguf>  # show what RPGT reads from a GGUF, without loading it
rpgt models add <file.gguf> # check a GGUF of your own and add it to Self Host
rpgt models remove <id>     # forget an added GGUF (the file stays on disk)
rpgt scan <game>            # list translatable strings
rpgt literals <game>        # text typed inside Script commands, by sink
       [--grep <text>]        # every display-sink literal containing <text>
rpgt translate <game>       # use the selected translator and inject into the working copy
       [--lang <language>]    # pin the source language (default: local-first auto-detect)
       [--gpu <id|auto|cpu>]  # managed translation device for this run
       [--limit 24]           # translate at most N pending strings (trial run)
       [--again]              # translate everything again and keep reviewed lines
       [--mode load_time|draw_time|copy]  # how this game gets its translation (also inject, launch)
rpgt improve <game> --line <location-or-hash> …
       [--apply]              # apply judge-preferred changes unattended
rpgt edit <game> --list | --set <location-or-hash> <text>
                              # list or edit translations (see docs/editor.md)
rpgt characters <game> --list | --set <name> <pronouns>
rpgt inject <game>          # apply the cache to the working copy (no API)
       [--lang <source>]      # source language of the cache
       [--target <language>]  # target language (default is target_language in config)
       [--fresh]              # rebuild the selected copy from the original first
       [--replace-saves]      # with --fresh: back up the copy's saves, use the original's
rpgt launch <game>          # run the selected translated copy
       [--target <language>]  # override the configured target when passing the original path
       [--proton "Proton 10.0"|/path/to/Proton-GE] [--gamescope]
       [--gpu <id|auto>]      # game display GPU for this launch (Linux)
       [--check [--seconds N]]  # check start-up and the main menu, fail on a game error
rpgt copy-info <game>       # how the working copy was built, and its size on disk
rpgt protons                # list installed Proton versions
rpgt system-check           # what's missing on this PC, and the install-guide section
rpgt activity --list        # list saved Activity sessions and their IDs
rpgt activity --show <session|last> [--type <type>] [--game <title-or-path>] [--search <text>]
rpgt library [--path <dir>] # list the game library and each folder's state
rpgt observe <game> [--learn]  # run the game with Active Translation Monitoring; --learn also learns display literals
rpgt coverage <game> [--save <file>]  # view or save the latest coverage report
rpgt autofix-explain <game> # what Auto fix did with a session's untranslated text (counts only)
```

For `launch`, `observe` and `coverage`, `--lang` is an alias for `--target`.
An explicit versioned copy path selects the target recorded in its marker.

## Where RPGT keeps things

The data directory is `~/.rpg-translator` on Linux and
`%LOCALAPPDATA%\RPGMrt` on Windows. Set `RPGMRT_HOME` to use
another location.

- `config.json`: one user-facing config. Saving merges, so unknown keys are
  kept. Every key is listed in
  [`docs/configuration.md`](docs/configuration.md).
- `cache/`: shared translations, per-game overrides, and the list of games
  each pair has produced text for. See [Translation cache](docs/cache-format.md).
- `games/<game>.<target>/`: one working copy per game and target language.
  The folder uses the canonical language key, so `en` and `English` select
  the same copy. Each copy holds its injected data, Proton prefix, saves,
  and a versioned `.rpgmrt-source` marker with its original path and target.
  On first use with the configured target, RPGT moves an older
  `games/<game>/` or `<original>_EN/` copy to the target folder. If the target
  folder already exists, RPGT stops and keeps both copies.
- `models/`, `runtime/`: downloaded catalogue models and the pinned
  llama.cpp server. `user-models.json` remembers GGUF files you added; the
  files themselves stay where they are.
- `unity/`: the downloaded tools for Unity games.
- `activity/`: saved Activity history. See
  [Settings → Activity and storage](docs/configuration.md#saved-activity).
- `providers.json`, `state/`, `telemetry/`, `observe/`: written automatically.
  Telemetry stays on this machine.

## Privacy

RPGT never sends anything anywhere by itself. It makes network calls only
for these:

- the translator you chose: game text goes to that service, and the app
  shows when the service is off this computer;
- checking the standard AI ports on this computer (**Local**);
- **Scan network**, only when you press it;
- downloading a catalogue model and the llama.cpp server from their pinned
  addresses, when you download or first use a managed model;
- downloading BepInEx and XUnity.AutoTranslator from GitHub (about 1.4 MB), when
  you first play or translate a Unity game;
- a download that a [setting](docs/configuration.md) names, once you turn that
  setting on;
- on Windows, downloading Microsoft's Visual C++ runtime files from
  Microsoft's pinned address, when Self Host is first set up;
- opening a link in your web browser when you press it (for example
  **Download from Microsoft** in the System check);
- checking `api.github.com` once at GUI start-up for a newer published release of
  `Gauge/RPGT` (turn it off with **Check for updates at start-up** in Settings
  for zero update requests; the CLI never checks), and downloading the release
  archive and its `SHA256SUMS` from GitHub release hosts only when you press
  **Install**.

There are no telemetry uploads. The System check only
looks at files and settings on this PC. Activity history,
telemetry and logs are files on this computer. API keys are kept in the
system keychain and never written to logs.

### Updates

When you open the GUI, RPGT checks GitHub once in the background for a newer
stable release (prereleases are skipped). If one is available, a small notice
appears above the status bar with **Install**, **Later** and **What's new**.
Installing downloads the release archive, checks its SHA-256 against
`SHA256SUMS`, backs up the previous files, and applies the update when you
choose **Restart now** or **On next start** without touching your games,
settings, saves or translations. If RPGT's folder isn't writable, the notice
links to the download page instead. You can turn start-up checks off in
**Settings → Activity and storage** (**Check for updates at start-up**).

Coverage reports, Activity exports and request logs (`trace_api`) can contain
game text, so read them before you share them.

## Documentation

**Using RPGT**

| Document | What it covers |
|---|---|
| [`docs/getting-started.md`](docs/getting-started.md) | from install to a shared translation, and which model suits your hardware |
| [`docs/local-hosting.md`](docs/local-hosting.md) | managed local models and bringing your own GGUF |
| [`docs/connections.md`](docs/connections.md) | Local and External translator connections |
| [`docs/model-selection.md`](docs/model-selection.md) | how endpoint models are probed, and testing a language pair |
| [`docs/live-translation.md`](docs/live-translation.md) | the Play button, playing while a translation runs, and Auto fix |
| [`docs/install-guide.md`](docs/install-guide.md) | installing what the System check reports missing |
| [`docs/improve.md`](docs/improve.md) | Improve in the editor and the CLI, and lines Translate couldn't do |
| [`docs/editor.md`](docs/editor.md) | the advanced editor and `rpgt edit` |
| [`docs/characters.md`](docs/characters.md) | character names and pronouns |
| [`docs/translation-file.md`](docs/translation-file.md) | the translation file beside `Game.exe`, sharing it, and the three translation modes |
| [`docs/cache-format.md`](docs/cache-format.md) | cache, overrides and migration |
| [`docs/configuration.md`](docs/configuration.md) | every config key |
| [`docs/saves.md`](docs/saves.md) | save handling |
| [`docs/platforms.md`](docs/platforms.md) | platform behavior, GPU choice and verification |
| [`docs/boot-check.md`](docs/boot-check.md) | game popups, errors and the launch check |
| [`docs/observe.md`](docs/observe.md) | the screen monitor and coverage measurement |
| [`docs/text-fit.md`](docs/text-fit.md) | the overflow plugin and the runtime backstop |
| [`docs/translation-checks.md`](docs/translation-checks.md) | how answers are checked before they are saved |
| [`docs/script-text.md`](docs/script-text.md) | text inside Script commands |
| [`docs/plugin-data-files.md`](docs/plugin-data-files.md) | plugin data-file discovery and dialogue formats |

**Developing RPGT**

| Document | What it owns |
|---|---|
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | development rules, build and test |
| [`CHANGELOG.md`](CHANGELOG.md) | released builds and their changes |
| [`docs/releasing.md`](docs/releasing.md) | building and checking a release |
| [`docs/model-catalogue.md`](docs/model-catalogue.md) | the model catalogue, its policy, ratings and prompt profiles |
| [`docs/harness.md`](docs/harness.md) | how a model is asked to translate |
| [`docs/explorer.md`](docs/explorer.md) | the internal content explorer |

## Contributing

Bug reports, ideas and pull requests are welcome. Read
[`CONTRIBUTING.md`](CONTRIBUTING.md) for building, the test gate and the
project's rules, and follow the [Code of Conduct](CODE_OF_CONDUCT.md). Please
never paste game text or other copyrighted content into an issue or pull
request. Report security problems privately, as described in
[`SECURITY.md`](SECURITY.md).

## License

RPGT is free software under the [MIT License](LICENSE). It bundles fonts
under the SIL Open Font License and other third-party material; see
[`NOTICE`](NOTICE). Each release archive includes the full
`THIRD-PARTY-LICENSES`.
