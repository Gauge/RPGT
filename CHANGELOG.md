# Changelog

Every build handed to anyone, including the developers' own machines, has its own
version number and an entry here (CONTRIBUTING I8). Versions follow semantic
versioning. Before 1.0, the minor number goes up when a build adds features
and the patch number goes up for a fixes-only build. The app shows the
version and the commit it was built from (`rpgmrt --version`, and the status
bar).

## Unreleased

## 5.2.0 — 2026-12-13

RPGT 5.2 gets "he" and "she" right more often when PLaMo translates Japanese RPG Maker MV and MZ games. It works out from the game's own text who is a he or a she, and tells the model when a line leaves out who it is about.

Replaces the test build 5.2.0-rc.1.

### Added
- RPGT guesses whether a character is "he" or "she" from Japanese game text: the words they use for themselves, how their sentences end, how others address them, and role words in their name. Without clear, agreeing clues it makes no guess. A choice made with `rpgt characters --set` always wins, and `unknown` turns the guess off for that character.

### Changed
- PLaMo 3 Translate picks the right "he" or "she" more often when a Japanese line leaves out who it is about: if the character named in that line or the lines just before it is known or guessed to be he or she, RPGT tells the model. Translate and Auto fix both do this without extra requests. Lines that are already translated keep their wording until you translate them again.
- A name typed at the start of a message counts as the speaker, not as the person being talked about.

## 5.1.1 — 2026-12-12

RPGT 5.1.1 makes Auto fix much faster on RPG Maker games, keeps it running while the game covers the RPGT window, and fixes a crash in games whose plugins make some text read-only.

Replaces the test build 5.1.1-rc.1.

### Fixed
- Auto fix is much faster on large RPG Maker games: answers are saved and shown in the background instead of rewriting the whole translation cache for every line, and a round no longer rereads the saved screen history (in a laptop benchmark with a simulated model, a 96-line round went from about 7 s to 1.4 s).
- Auto fix keeps translating while the game covers the RPGT window. Before, finished rounds could wait until the window was visible again, and new lines on screen could keep cancelling rounds before any request was sent.
- Files in the translated copy are closed before a rebuild or Inject can start after play, and Auto fix resumes by itself when a missing copy is rebuilt.
- A game no longer stops with "Cannot set property … which has only a getter" when a translation arrives during play for text that one of the game's own plugins has made read-only. That text keeps its original wording until the next start.
- After a play session with Auto fix, the game page no longer counts lines Auto fix already finished or skipped as queued.

## 5.1.0 — 2026-12-07

RPGT 5.1 makes full use of the CPU while it translates. Translating, scanning, Inject, Play start and Auto fix now spread their work across all CPU cores and keep it off the path that sends requests to the model, so the model stays busy on long stories instead of waiting for files to be rebuilt. It also starts faster, downloads more safely, and has a corrected security policy.

Replaces the test builds 5.1.0-rc.1 and 5.1.0-rc.2.

### Changed
- Translate keeps the translator busy on story text: game-file updates and cache saves run in the background, grouped every few seconds, instead of after every line (about 2× faster on a laptop, up to 12× on large games).
- Translate keeps every model slot busy on long stories: one slow batch no longer holds up the others, and answer checks run without occupying a model slot. Setup before the first request is about 40% faster on large games.
- Unity games translated while playing no longer rewrite the whole translation cache for every line; the cache is saved every 2 seconds and on exit, and uses about half the memory.
- Faster library and game scans: games and data files are checked in parallel across all CPU cores (a 66-game library's first check went from 101 s to 19 s on a laptop), and finishing a job refreshes only that game.
- Faster Unity scans: asset bundles and data files are read in parallel across CPU cores (2–2.6× faster on test games, same results).
- Faster Inject and Play start on large games: files are processed in parallel and a slow comparison was removed (a large test game's first Play start went from 23 s to 12 s on a laptop; copy mode from 34 s to 8 s).
- Auto fix starts faster: the game is scanned in the background as soon as Play starts, so the first fix no longer waits about 2 s for setup. The library list and game page also do less work per frame and no disk checks on the interface thread.
- **Faster start:** the window appears sooner, because RPGT runs its background checks after the first frame and measures the data folder only when you open **Settings → Storage**.
- **Safer downloads:** model and runtime downloads now follow redirects only to their providers' listed file hosts (see the security policy), and the start-up update check follows no redirects. A translator running on this PC (`localhost`, `127.0.0.1` or `[::1]`) is reached without the system proxy, and connections that can't be opened now fail after a few seconds instead of waiting for the full request time.

### Fixed
- **Security policy:** it now lists every address RPGT can contact, including the start-up update check, the release download when you press Install, and the Unity runtime download. Earlier text said there were no update checks.

## 5.0.0 — 2026-12-06

Faster translation while you play: Auto fix keeps up, more lines per minute, and less waiting from Play to the first translation. RPGT now also tells you when a new release is out. Translation packs are removed, so this is a new major version.

### Added
- **Update notice.** At start-up RPGT checks for a newer release. If one exists, a small notice appears in the bottom-right corner. Install downloads it, checks it against the release's checksums, and finishes on restart; your games, settings and translations are not touched. If the new version fails to start, the old one comes back. Turn it off with **Check for updates at start-up** in Settings; when it is off, RPGT makes no update requests.

### Changed
- **PLaMo 3 Translate 0.8B is faster on NVIDIA GPUs:** Self Host now runs it with up to 24 lines at once instead of 8, with the same video memory and the same translation quality in our tests. The slots share one memory pool, so a very long line can still be translated, including some longer than before. Measured on an 8 GB laptop GPU: about 1,860 lines per minute instead of 1,200 on the test set.

### Fixed
- **Unity games answer sooner with an API translator:** RPGT no longer scans the PC's hardware before each live answer when the translator is an API endpoint, which never uses it. That scan took about 1 s, and up to 5 s on a busy PC.
- **Old screen-monitor history shrinks:** history recorded before this version kept many identical copies of the same screen, and could reach gigabytes. RPGT now compacts finished sessions in the background at low priority, pausing while a game, Translate or Auto fix is running. It replaces a session only after checking that everything that reads it gets identical results, so no line seen on screen is lost. On the test laptop, 2.1 GB became 1.1 GB.
- **Less disk writing during Translate:** Translate rewrote the whole translation cache about once a second, so a large game wrote its cache many times over. It now saves every 10 seconds, and still saves at once when you stop, switch models, a game line needs an answer, or the run ends. On a 3,449-line test game, disk writes fell from 55 MB to 5.8 MB.
- **Self Host starts sooner:** each start re-read and checked the whole model file, which takes up to several seconds for larger models. A model that passed the check keeps a small record beside it, and is checked again in full only if the file or the catalogue entry changes. Starting Index-Translate 2B took 2.3 s and now takes 1.4 s.
- **More lines per minute:** Self Host now uses all of its slots from the start instead of starting at one and dropping back when lines got longer. Lines that do not depend on an earlier line no longer wait behind it, retries use free slots, and connections to the local server are reused. Auto fix keeps the translator busy and sends longer queues in larger rounds, while a line you see on screen still goes first. Measured with a small local model: Translate about 20% faster, Auto fix about twice as many lines per minute.
- **Auto fix keeps up during play:** in RPG Maker games, every Auto fix round re-read the game's whole screen-monitor history, which grows with each play session. On a game with a long history that took about 36 seconds per round, so only a few lines were translated per minute. The history is now read once per play session, and later rounds read only what was added since.
- **First translation sooner after Play:** the Self Host model now starts loading as soon as Play is pressed, alongside launching and reading the game, instead of after. The first Auto fix round reuses the play-start scan instead of reading the game again, and the saved screen-monitor history is read in the background while the game starts. A line you have seen on screen is sent after 0.3 s instead of 2 s, and the game checks for new answers every 0.5 s instead of every 2.5 s. On a test game the time from Play to the first answer went from 6.8 s to 3.1 s.
- **Smoother play with translation beside the game:** while you played, the list of lines waiting for Auto fix was saved into the translation file 10–40 times a minute, and the game reloaded the whole file each time even though no translation had changed. The list is now kept in RPGT's own data during play and written into the translation file only with new translations, when play ends, or at Inject. Nothing is lost if the game or RPGT closes unexpectedly.
- **Faster Translate for RPG Maker MV, MZ and VX Ace:** Translate read and parsed each game data file and plugin 10–11 times per run. Each is now read once (within a fixed memory limit, and released before translating starts), map tile data is skipped when looking for text, the translated copy is written in a single pass, and name matching for the glossary is much faster. On a typical game the work before and after translating takes about a third of the time.
- **Less waiting per line in Unity games:** each batch re-read the list of lines the game had shown, noted the game twice, checked GPU memory, and polled every 50 ms for its turn with the translator. The list now stays in memory, the repeated setup is gone, and a waiting line starts as soon as the translator is free.
- **Unity Translate reads the game once:** when a Unity game ships translation tables, Translate read all of the game's assets twice, and then saved the text list to disk and read it back twice more. It now reads the assets once and keeps the list in memory for translating and writing the copy.
- **Self Host starts faster:** on an NVIDIA GPU, a catalogue model was loaded twice at every start (once with one slot to measure memory, then again with all its slots). RPGT now works out the slot count from the model's recorded size before loading and loads it once. If memory turns out tight, it still falls back to one slot. On the test laptop, starting the 0.8B model went from about 4.5 s to 1.8 s.
- **Shorter Auto fix rounds:** in RPG Maker games, Auto fix checked the model before every round, published each answer to the game twice, and rebuilt scenes, character names, the glossary and its progress table each round (and the table on every screen refresh). The model is now checked once per play session (again after a model change or a failed line), each answer is published once, and the rest is kept for the session. On a test game a round after the first went from 0.6 s to 0.16 s.
- **Screen monitor writes far less:** it recorded the whole screen four times a second even when nothing changed, adding hundreds of megabytes of history per hour of play. It now records only changes, plus a check-in every 10 seconds (about 98% less on a still screen). The game's own play-time logs (`rpgmrt-loadtime.jsonl`, `rpgmrt-observe-diag.txt` and the per-game play issues list) now have size limits. Existing history is left as it is.
- **Faster saving during play:** each translated line used to re-read the whole shared translation cache before saving it (about 0.3–0.45 s per line with a large cache). RPGT now keeps the cache in memory and reads the file again only when another program has changed it. Every line is still saved as soon as it is checked.
- **Internal logs no longer grow without limit:** each file under `telemetry/` now starts over at 8 MiB and keeps one older copy (`<name>.1`). Cache lookups are no longer logged one by one; on one install that log had reached 688 MB.

### Removed
- **Translation packs:** `rpgt pack export` and `rpgt pack import` are gone, as announced. To share a translation, copy the game's translation file next to the other copy's `Game.exe`. Existing `.rpgmrt` files are left untouched, and each game's glossary and character names keep working.

Test builds 4.1.0-rc.1 and 5.0.0-rc.1 led up to this release; their changes are all listed above.

## 4.0.0 — 2026-12-05

A review of the whole interface: less on screen, shorter text, and the app in ten languages.

### Added
- **Interface languages:** choose the app's language from the globe in the top bar. RPGT now comes in Japanese, Korean, Simplified Chinese, Traditional Chinese, Spanish, Portuguese (Brazil), French, German and Russian, as well as English. Until you choose one, RPGT follows your system language when it is one of these. Numbers use that language's separators (for example 2,3 GB in German). The command line, logs and Activity event lines stay in English.
- **Choose folders and files with the system picker** when adding game folders and GGUF models, on Windows and on Linux desktops with the XDG portal.

### Changed
- **Less on screen:** the game page no longer lists folders and how **Play** works, or shows the screen monitor. The coverage report window, the second list of translation devices in **Settings**, the processor label and model note on the **Translator** page, the game count in the bottom bar and **Skip for now** in the first-time setup are gone too. **Open original folder** is new in the game's **⋯** menu, and `rpgt coverage` still prints the coverage report.
- **Library and game page:** games show their translated title, with the engine, source language and original title below; titles are translated first when any game starts translating. Each game's source language is detected from its own text and remembered (no more **Auto**); a game whose language can't be detected shows **Choose…**, and a language you pick still wins. The target follows the **Language** setting. Auto fix is on for new games. Shorter wording throughout, and **Configure** replaces **Translate** until a model is ready.
- **One progress bar** for Translate, Auto fix and the Activity badge, replacing the number tiles. A new **Screen** section counts text found on screen; queued lines show in yellow and failed lines in red at the right of their section. The header shows the time left for the whole game and the speed.
- **Clear translations** now clears only the selected game, with backups kept. Other games keep their translations.
- **Translator:** each Local AI service and External connection has its own model and **Thinking** choice (Off by default). The Quality column only appears for language pairs we have measured. Shorter licence and download text.
- **Settings** are grouped: Translation, Games, Playing, Activity and storage, System check, and Advanced.
- **Translation editor:** simpler, with search, the All, Failed and Partly filters, and one **Save**. **Improve** fills in a suggestion you can edit before saving.

### Fixed
- **Crash during long translations:** with a local model on an NVIDIA GPU, RPGT checked free GPU memory by loading the driver library again each time, and every load left a file handle open. After about half an hour the window closed with "Too many open files". The driver library is now loaded once, the memory check runs at most every 2 seconds, and RPGT allows more open files on Linux. Finished lines were always kept.

Test builds 3.1.0-rc.1 to rc.4 led up to this release; their changes are all listed above.

## 3.0.0 — 2026-12-04

### Added
- **Unity games:** play Windows builds of Unity games from RPGT and have their text translated as it appears. **Translate** also translates the text in the game's files before you play, starting with dialogue and the text you are likeliest to see. Native Linux builds, games with anti-cheat and games that already have a mod loader are not supported.
- **Unity games built with IL2CPP:** turn on **Unity IL2CPP games** in **Settings → Playing games** to play them and translate their text while you play. This setting is off by default.
- **Unity text display:** translated text stays inside its button or box and on the screen, missing characters are drawn, and Arabic and Hebrew text is drawn joined and in the right order.
- **Unity tools, saves and updates:** RPGT downloads BepInEx and XUnity.AutoTranslator itself, and for a few games with cut-down core files it downloads 11 MB of Unity's own files once. Existing saves carry over on Linux and are backed up before the first **Play** on Windows; Steam games use your Steam Cloud saves when Steam is running, backed up first. After a game update, **Play** renews the working copy and keeps your saves. The game page says when a game crashes or stops while loading or when translation stops working; if the translation tools fail to start, the next **Play** opens the game without them (**Rebuild** tries translation again).
- **Unity live translation:** while **Translate** runs, new text on the screen is translated first. Lines that differ only in their numbers, such as a clock or a counter, are translated once and shown at once.
- **Progress bar in sections:** for every game, the progress bar shows what is being translated. Its sections start with the text you are likeliest to see: **Menus**, **Story**, then **Other**. Each says when it's ready, so you can choose when to start playing. Auto fix uses the same bar and adds what is **On screen**.

### Changed
- **RPGMrt is now RPGT (Role Playing Game Translator).** The program is `rpgt` (`rpgt.exe` on Windows). Your games, saves, translations and settings carry over, and you can switch between 2.0.x and 3.0.0.
- The window stays responsive while Auto fix loads or saves its lines, and while coverage reports are read or saved.

### Removed
- **Run Diagnostics.** If a game doesn't work, report which game it is.

### Fixed
- Adding the folder of a single RPG Maker MV game works. **Play** used to say it found no Windows program there.
- Two games whose folders have the same name no longer share their translated status.
- Windows: starting a game while its working copy is being rebuilt says so, instead of mixing the two.
- Translation files and packs over 256 MiB are refused, and nothing is overwritten.
- A full disk at the start of a rebuild no longer leaves a game that can't be played or rebuilt.
- The progress bar no longer looks full while the translator gets ready.

## 2.0.1 — 2026-12-03

### Changed
- **Hy-MT3 1.8B is the recommended small model for 13 language pairs:** Japanese
  or English to Simplified Chinese, Korean, Spanish, Russian, French and
  German, and English to Portuguese. It replaces Index-Translate 2B there on
  graphics cards with 3 to 6 GB and on integrated graphics. A model you already selected stays in use.

### Fixed
**Games and saves**
- Games whose program has been renamed or sits in a subfolder now start, on Windows and Linux. RPGMrt recognises the program by what it is, not by its name.
- The boot check no longer stops at an error the game handles itself.
- VX Ace games with saves can be rebuilt again. Existing saves are kept, or backed up before the original's saves replace them.
- Unchanged VX Ace records stay exactly as they were in the game's data.
- Switching translation modes keeps your edited data files, and stops if they can't be read. A failed switch keeps the mode you had.
- A working copy is no longer rebuilt while its game is running.
- Translations shown on screen no longer reach the game's own code through its messages, choices and speaker names.
- Play no longer uses a Proton prefix linked from outside the working copy.

**Translation**
- Stopping a translation keeps the answers already received, and the unfinished lines stay pending.
- Answers that slipped onto the wrong line are refused when placeholders are repaired.
- A translator that crashes restarts with the next job, and one that is still loading can be stopped.
- Old failures no longer come back after a line is translated.
- Cached translations survive when older cache files are merged.

**Window**
- The window no longer freezes while a game closes, while its error log is read, while the translation mode changes, or when a game with an older working copy opens.
- Auto fix keeps each game's own translation mode when you select another game.
- Editing a line after accepting a suggestion changes the translation the game uses. Undo takes back unsaved typing without undoing the last saved change.
- A failed connection test keeps the API key you typed.
- **Retry** downloads the model that failed.
- A game stays under Translated while it is being translated.
- **Clear translations** also removes the old report on untranslated lines.
- Settings no longer changes the target language of a game that is busy or running.

**Privacy and diagnostics**
- API keys repeated in a server's reply are hidden.
- Diagnostic batches you share no longer name game-specific plugins.
- Stopping an old screen monitor no longer stops a new one.
- On Windows, the translation server and its helper programs always close with RPGMrt.

## 2.0.0 — 2026-12-03

### Added
- **Thinking** in the Translator's In use strip lets you choose a level or
  turn thinking on and off after RPGMrt measures your connection's control.
- **quickmt ja-en v2** joins Self Host as the fastest CPU option for Japanese
  → English. Its 211 MB model download uses a CC BY 4.0 licence. The bundled
  CTranslate2 engine runs int8 on Linux and Windows and preserves RPG Maker
  control codes.
- **RPG Maker VX Ace games** are detected (`Game.rgss3a` or loose `Data/`,
  or `Game.ini` naming RGSS3), listed and translated in a game copy, like
  the other engines without load-time translation. The text comes from
  Show Text, Show Choices and Show Scrolling Text, actor name changes,
  database names and descriptions, system terms and map display names.
  Script sections are counted (`rpgmrt scan`) but not translated.
- **A packed VX Ace game's copy is unpacked:** the copy gets the archive's
  files loose and leaves the archive out, so the game loads the translated
  files. The original game folder is not changed.
- **VX Ace text fit:** message and help text is wrapped at word boundaries
  to the stock window width as it is written, measured with the game's own
  font when it ships the one its scripts name. Nothing is shortened and no
  window is resized; the inject log counts lines still too wide.
- **PLaMo 3 Translate 0.8B and 2B (Japanese → English)** join the Self
  Host catalogue. The 0.8B is a small, fast model for low-end PCs: a 573 MB
  download that runs in under 1 GB of graphics memory or on the CPU. The 2B
  (1.8 GB, about 2 GB of graphics memory) comes close to Index-Translate 9B
  on Japanese → English at several times its speed. Both are offered only
  for Japanese → English. Their GGUF files are also recognised when added as
  your own model.
- **Model recommendations follow the language pair and hardware.** For
  Japanese → English, Self Host recommends PLaMo 3 Translate 0.8B on CPU-only
  PCs and smaller GPUs, PLaMo 3 Translate 2B on 4–8 GB GPUs, and Index-Translate
  9B above 8 GB when it fits. First-run downloads ask for licence acceptance
  when required. Other pairs retain the Index-Translate recommendations.
  Upgrading preserves your selected model.
- **Model licences are shown at download:** the Download button, the
  download card and `rpgmrt models download` show the model's licence, its
  conditions and a link. A licence with conditions, such as PLaMo's (which
  asks commercial users to register with Preferred Networks first), is
  accepted once before the first download: the app asks in a confirmation,
  and `rpgmrt models download` asks on the terminal or takes
  `--accept-licence`. RPGMrt remembers the answer and asks again only if the
  conditions change.
- **Dedicated translation models get their own request shape:** a model's
  profile can describe the request its chat template was trained on (only
  the line, plus options such as the languages and neighbouring lines), so
  RPGMrt no longer sends its instructions to a model that would translate
  them as text.
- **Hunyuan Hy-MT3 1.8B replaces Hy-MT2 1.8B** in the Self Host model list
  (1.35 GB, Apache-2.0), for the same language pairs. It sends the
  request its model card recommends (the card's instruction around each
  line); a line whose control codes were lost is asked again with the card's
  delimiter instruction. It is an option, not a recommendation. If you
  already downloaded Hy-MT2 it stays in your list and keeps working; it is
  no longer offered for download, and a fetch of it names Hy-MT3 instead.
  A Hy-MT3 GGUF added as your own model is recognised.

### Fixed
- **Local and External connections** use the configured thinking level on
  servers that support levels. Connections with a verified thinking switch
  send it in the server's expected format. Saved connections are checked again
  automatically on their next use.
- **Model lists** in Self Host and `rpgmrt models` show a quality score only
  when the current benchmark produced one for the selected language pair.
- Translation removes a stray JSON separator when the rest of the answer
  passes validation. If the punctuation might belong to the line, the app re-asks.
- Translation re-asks full lines that come back as a lone character, stray
  punctuation or just the speaker's name.
- Translation re-asks copied all-caps English labels when translating into
  another Latin-script language.
- **Translate and Auto fix** skip lines that only contain lookup escapes. A
  lookup escape within a sentence stays intact while the surrounding text is
  translated.
- **Single-line translation retries** discard truncated answers and retry a
  timed-out request once.
- **Single-line retries to external servers** allow up to 8,000 output tokens
  when no smaller guard applies. If the server rejects the limit, RPGMrt
  retries without it and remembers that for the connection.
- **Model bundle downloads** check licence acceptance before creating the
  download lock.
- **Batch translation** re-asks a line on its own when a number that belongs
  to the end of the preceding multiline entry appears in its answer.
- **Endpoint model discovery** refreshes when a connection is opened, selected
  or tested. It uses saved API keys, reports rejected credentials and servers
  without a model listing, and shows display names and context windows when
  the server supplies them. Recognized catalogue models use their own prompts
  and supported language pairs on compatible endpoints.
- **VX Ace release folders** are detected when the game is in a subfolder
  alongside extras such as documentation or utilities.
- **Language checks before accepting model answers** catch more source text
  copied into other languages, Japanese characters left in Chinese, and
  untranslated Han characters in Korean. The checks distinguish Simplified
  and Traditional Chinese and recognize German capitalized nouns and
  Vietnamese diacritics. Identical UI terms, shared Chinese and Japanese
  labels, retained names, and Korean Hanja glosses can pass when there is
  no evidence of untranslated prose. Copied English commands such as
  “Wait here” are still re-asked, including when they use title case. Common
  RPG menu and battle labels are checked against the target language's
  shared spellings.
- **The model check before Translate uses the model's own direction:** a
  model that translates only Japanese → English is now checked with Japanese
  sample lines instead of English ones, which it could fail. Translate also
  refuses a language pair such a model does not translate, with a message
  saying which pairs it does, and so do Improve and `rpgmrt models test`.
  For other pairs the model stays in the lists, greyed out with the pair it
  translates, and the Translator page and game page warn when the model in
  use does not translate the current pair. The check now has sample lines
  for every tested language.
- **Index-Translate 2B no longer gives a line its neighbour's
  translation:** when Self Host sends several lines in one request, the
  model was made to answer with exactly as many lines as it was sent.
  Index-Translate 2B sometimes slipped by a line and then padded or merged
  answers to fit, so a line could show the next line's translation (or two
  lines could swap) and every check passed. Its answer still has to be a
  list of lines, but no longer of a forced length: a slip now shows as a
  wrong count, and the request is asked again with a number on every line
  (or in halves), never by trusting the answers' order. On real Japanese → English
  lines this removed the wrong-line answers in the benchmark, missed fewer
  lines and scored better, most of all on multi-line dialogue. The other
  models keep the exact count, which measured as good or better for them.
- **A batch answer that slipped onto the next line is asked again:** when
  two nearby lines of a request get nearly the same translation although
  their sources differ, either straight from the model or once a failed
  line has been asked again alone, the request's answers from there on are
  asked again one line at a time, and again further back if a fresh answer
  shows the slip began earlier. Activity shows these as "the batch answer
  may belong to a neighbouring line".
- **Older Linux releases of MV/MZ games start again:** the NW.js these
  releases bundle could not read the font settings of current Linux
  distributions and closed at start-up ("Could not find the default font").
  When a build carries its own copy of fontconfig that cannot read the
  system's configuration, RPGMrt starts it with a plain font configuration in
  its working copy. That configuration lists the font folders that exist on
  the system. Other builds keep the system configuration, the game's own
  fonts are unaffected, and a `FONTCONFIG_FILE` you set yourself is kept.
  RPGMrt also names the game's package (the folder with `package.json`, or
  `package.nw`) when it starts such a build. Started without it, the bundled
  NW.js showed nothing when the folder's path contained a space.
- **The boot check no longer fails games for things a player never meets:**
  - a game that turns its main menu off is not made to open it; the check
    reports that the menu is turned off;
  - a font the engine does not wait for (MV draws such text with a system
    font) is noted, not counted as an error;
  - a script a plugin adds by itself, outside the engine's plugin loader,
    is noted when it is missing; anything that needed it still fails;
- **Folders RPGMrt cannot translate name their engine** in `rpgmrt scan`
  and the other commands, as the library list already did: for example
  "Unsupported engine: Godot (RPG Maker MV, MZ and VX Ace are supported)".
  An NW.js application whose files are packed is named HTML5.
- **A macOS release says so when played:** Play on a folder with only a
  `.app` bundle explains that it is a macOS release and that the Windows or
  Linux release is needed to play. Translating it works as before.

## 1.2.8 — 2026-12-01

### Changed
- Translate refills available request slots as dependency-ready batches become
  available, checkpoints the translation cache periodically, and waits for a
  sustained throughput drop before reducing concurrency.
- **Auto fix tells the model where a line was shown:** a line Auto fix
  queues from the screen is sent with one short line saying where it was
  drawn, such as `Shown in: battle log (Scene_Battle)`: the kind of window
  (a message, a menu item, a battle log or log, help text, a name box or a
  label) and the scene. A message's speaker comes from the name box when
  it shows one. The seen list keeps this with the line, so a line asked in
  a later session gets it too. Lines from the game's files are sent as
  before. Each model's prompt profile can turn it off.
- **Lines drawn without a visible row name their window:** text the screen
  monitor joins from glyphs, or a step of a growing line, is attributed to
  the window that drew it instead of `drawn`, in Activity, the issue log,
  `rpgmrt autofix-explain` and the line's prompt.
- **`rpgmrt autofix-explain`** also lists untranslated screen text that was
  not queued, by window class and reason.

### Fixed
- **A coloured line shows its whole translation:** when a name coloured
  inside a log or message line had a translation of its own, only the name
  was swapped and the rest of the line stayed in the source language, even
  with an answer for the whole line. The whole line's answer now comes
  first; a line with no answer of its own still swaps its pieces.
- **Short counted labels are queued:** a label of one source-language
  letter beside a number (a floor, a turn, a count) was never queued,
  because the language check abstains on text that short. It is queued when
  it has no target-language writing, and its numeric row covers the other
  numbers.

## 1.2.7 — 2026-12-01

### Fixed
- **Auto fix no longer queues every step of text that types itself out:**
  a window that types its text out, or redraws a growing string inside a
  fixed frame (brackets, a name tag, a trailing marker), showed Auto fix
  every step, and each step was queued and translated as a line of its
  own. A drawn line is now held until it stops growing (0.7 s; the screen
  monitor reports about every quarter second) and only its last step is
  queued. A step queued during a longer pause is taken back while it still
  waits.
- **Lines that differ only in their numbers queue once:** a counter or a
  log line drawn with a new number each time is asked once, and its answer's
  numeric row shows the others. The rest are counted as `number_variant` in
  Activity.
- **The seen list is tidied when it opens:** steps of a longer line and
  number variants already in it leave (the translation file's `seen`
  section and `seen.json` alike). Activity reports the counts before and
  after, once.
- **A batch that fails outright counts a try:** its lines show as failed in
  the seen list and get one more try, instead of staying queued forever.

## 1.2.6 — 2026-12-01

### Changed
- **Auto fix works through a backlog much faster:** with many lines waiting,
  a batch now carries one full request for every slot the translation
  server has (within the model's lines and characters per request) instead
  of a fixed 8 lines, sends those requests at once instead of one at a
  time, and starts the next batch without waiting. Lines the player saw
  still go first. A trickle of new lines still waits 2 seconds for more to
  join it.
- **Lines go live as each request is checked:** a quick answer is on screen
  without waiting for a slower request in the same batch (Auto fix and
  Translate while playing).
- **Self Host uses more of a GPU the game doesn't render on:** when the game
  renders on another GPU (an integrated GPU, or a second card), the
  translation server keeps only a small reserve free instead of the 2 GB
  kept for a game on the same GPU, so a laptop's 8 GB card runs the 9B
  model with 4 parallel slots instead of 1. A game on the same GPU, or one
  whose GPU can't be told, keeps the reserve.
- **Activity:** each Auto fix batch shows its requests and the slots it
  used.

## 1.2.5 — 2026-11-30

### Fixed
- **Game actions that look an item up by its name work again in Translate
  on screen only and Translate when loading:** a game plugin that resolves
  escape codes in an item's name while the item list is drawn, and keeps
  the result in the game's database, got RPGMrt's translation back and
  stored it. Every event that later finds the item by its original name
  (an action menu, an item reward) then failed, and refused with the
  game's own "can't use" message. Only the engine's text paths (text
  states, measuring and the message windows) now get translated text from
  the converter; any other drawing code gets what the engine returns, and
  the name is still translated where it is drawn.

## 1.2.4 — 2026-11-30

### Fixed
- **RPGMrt no longer stops responding while a game plays with Auto fix
  on:** the window could freeze for as long as Auto fix read the whole game
  again. RPGMrt's own writes during play (the translation file, its backup
  and the other files it keeps beside the game) made Auto fix think the
  game had changed, so it read the game again after every batch, and the
  window waited for that read to finish. Auto fix now ignores the files
  RPGMrt writes, reads the game once per session, and the window never
  waits for it. Saving the list of lines Auto fix still has and checking
  the load-time log also moved off the window.
- **Re-reading the screen monitor's records is faster:** a long play
  session's records are read once; a later read only goes through what was
  added since.

### Added
- With `RPGMRT_DEBUG` set, the debug log records how long the window's
  frames take (p50, p99 and the slowest) and any frame slower than a
  quarter of a second.

## 1.2.3 — 2026-11-30

### Fixed
- **Games that check their own text drawing no longer react to RPGMrt:**
  a game that keeps the engine's text-drawing function when it starts and
  checks later that it is unchanged could decide it had been tampered with
  and change its own screens (for example, adding a notice to every line).
  RPGMrt now sets up its text drawing once, before the game's plugins load,
  so the game finds the function it kept. This applies in every mode and
  with the screen monitor on.

## 1.2.2 — 2026-11-30

### Fixed
- **No more warning popup from a dialogue plugin in Translate on screen
  only:** a plugin that takes over the game's message command and checks
  at startup and on load that it still owns it no longer finds it replaced.
  RPGMrt now reads where the running event is when a message, scrolling
  text or a choice list is shown, instead of replacing the event commands
  that show them. Messages and choices that need a different translation in
  different places still get the right one.

## 1.2.1 — 2026-11-30

### Fixed
- **Translate on screen only now really leaves the game's own text
  untouched:** RPGMrt changes text only as it is drawn, never when the
  game's code reads it. A plugin that resolved a name or a line at startup
  and compared it with its original could see English and take the wrong
  branch. The same fix applies when a game is translated as it loads: names
  inserted into text are swapped only on screen.

## 1.2.0 — 2026-11-30

### Added
- **Translate on screen only.** A new choice in the game page's **⋯** menu,
  above **Write translations into a game copy**, for games that check their
  own text in code. The game keeps every one of its original texts in
  memory, and RPGMrt translates text only as it appears on screen:
  messages, choices, names, scrolling text, help and descriptions, and
  battle messages, laid out in English. It uses the same translation file,
  thin working copy and Auto fix. The two choices can't both be on; with
  neither, the game is translated as it loads, as before. Switching between
  translating as it loads and on screen only is instant: nothing is copied
  or rebuilt, and saves stay as they are. On the command line it's
  `--mode draw_time` on `translate`, `inject` and `launch`.

## 1.1.1 — 2026-11-30

### Removed
- **Local patches are removed:** RPGMrt no longer installs user-supplied
  JavaScript into games. Patches installed earlier are taken out of working
  copies the next time the game is played or injected.

## 1.1.0 — 2026-11-30

### Changed
- **Games are translated as they load.** For MV and MZ games, Translate now
  keeps the whole translation in one file,
  `rpgmrt-translation.<source>-<target>.json`, beside the game's `Game.exe`,
  and a small plugin applies it as the game loads its text. The game's own
  files stay as they are: the translation file is the only thing RPGMrt
  writes in the game's folder. If that folder can't be written, the file is
  kept in the working copy and the game page says so.
- **Thin working copies.** A new game's working copy shares the original's
  files instead of duplicating them (cloned where the file system can, else
  hard-linked), so it takes little extra space. Saves, and anything RPGMrt
  or the game writes, stay the copy's own.
- **Sharing a translation is copying one file.** The translation file is
  written beside `Game.exe` in both modes. Copy it next to another copy's
  `Game.exe`: RPGMrt takes it in when it scans that game ("Translation file
  found beside the game: N lines taken in" in Activity), and never replaces
  a line edited there.
- **Translation packs are gone from the game page and the editor.** The
  ⋯ menu's Export and Import translation pack items are removed;
  `rpgmrt pack export` and `pack import` stay on the command line,
  deprecated, for one more release.
- **Existing games are unchanged by the upgrade.** A game already
  translated into a full working copy keeps it, so nothing changes under a
  player mid-game. Switch it from the ⋯ menu when you like.

### Added
- **Write translations into a game copy**, per game, in the game page's **⋯**
  menu: a full working copy with the translations written into its files,
  for games whose loaders load-time translation misses, or for a copy that
  runs on its own. Switching either way keeps translations and saves; the
  Play button shows **Copying… N%** while it works. If data files in the copy
  were changed outside RPGMrt, it asks once and backs them up first.
- **Write new games into a game copy** under Settings → Playing games, off by
  default. Each game remembers its own choice.
- The game page shows what **Play runs**, marks a thin **Working copy**, and
  shows where the **Translation file** is.
- **Auto fix shows its progress like Translate:** a progress card while it
  works, during play and after the game closes, with **Stop** at any point
  and **Continue** later. The lines it has seen are kept in a seen list, so
  nothing is lost if the game or RPGMrt closes, and Continue picks up where it
  left off.
- **Plugin parameters and plugin text files** (CSV, TXT and JSON files that
  plugins read) are translated as they load too, and menu labels drawn by
  plugins (PIXI text and canvas text) are swapped as they are drawn.

### Fixed
- Diagnostics: the content explorer no longer leaves a map before the map
  has finished loading, which made some games throw an error in their own
  code.

## 1.0.1 — 2026-11-29

### Fixed
- **Auto fix asks the model again.** In 1.0.0 it queued what it saw but
  could skip every line without a request: message lines the copy already
  shows in English were queued and then counted as couldn't, and lines the
  cache answered were counted as fixed while the screen still showed the
  original. Now every queued line with no usable answer is sent to the
  model, judged by the same checks Translate uses.
- **"Fixed" means it changed on screen.** A line answered from the cache,
  or by the batch, gets its live row written, so the screen switches within
  one poll. Only lines with a row count as fixed.
- **Text built while the game runs.** A message drawn with a name or number
  filled in is asked as its line from the game's data. Text a plugin
  assembles (a custom menu list, a battle log) is asked as an on-screen
  line, and a line built from a template with a number becomes a row that
  also fits the next number.
- **Lines coloured inside swap.** A line with a colour code in the middle
  (a highlighted name) now switches to its translation in messages and in
  plugin windows; before, its row never matched the draw.
- **Faster batches.** The game is read once per play session instead of
  once per batch (about 30 s each on a large game). A batch now takes the
  model's time plus a fraction of a second.
- Text Auto fix can't ask (not in the original language) is no longer
  counted as couldn't. Activity names it in each batch's entry, with the
  reason, and shows how many lines were sent to the model.
- `rpgmrt scan` on Windows shows the game folder without the `\\?\` prefix.

### Added
- `rpgmrt autofix-explain <game> [--session latest]` replays a play
  session's screen monitor feed through Auto fix and prints counts and
  reason codes per stage, never game text, so the result can be shared.

## 1.0.0 — 2026-11-27

RPGMrt 1.0 is the first release. It is tuned for **Japanese → English**. Other language pairs work;
their models and prompts are tuned in later versions.

### Added
- **A new app icon,** the "tome of tongues", shown in the app window, the taskbar, Windows Explorer and Linux app menus.
- **Auto fix.** A toggle beside Translate on the game page. While you play,
  it notices text still shown in the original language and translates it,
  together with the rest of that map or menu. The answers appear on screen
  a few seconds later, including on a message you have stopped on. Lines
  that failed before are retried with your model. With a local
  model, the model starts loading when the game launches, so the first fix
  comes quickly. Two tiles on the game page count what it did: **Auto
  fixed** (every line it fixed for this game, kept across restarts; hover
  it for this session, including what it couldn't fix) and **Queued** (what
  it is working on right now). Activity lists the lines it couldn't
  translate.
- **Play has its own button,** next to Translate, so you can play while a
  translation runs. The button shows what it is doing (**Copying… 42%**,
  **Starting…**) and becomes **Close game** while the game runs.
- **Translate during play.** The map you walk into is translated next,
  followed by the maps it leads to, and any line you see untranslated moves
  its scene to the front.
- **One model for everything, switchable at any time.** The model you
  select under **Translator** does Translate, Auto fix and the editor's
  Improve. RPGMrt shows how fast each model runs on your PC and never picks
  or swaps one for you. You can switch models even while translating: the
  requests in flight finish, the new model starts (**Switching to
  <model>…**), and Translate carries on without redoing finished lines.
  Lines Translate couldn't do are asked again on the next Translate; switch
  to a larger model first if you like.
- **Faster translation on Self Host.** Small scenes and single lines share
  requests with their neighbours, in order, and Index-Translate 2B runs up to
  four requests at once when graphics memory allows (one when it runs low,
  for example while a game shares the GPU). Activity shows how many requests
  are in flight.
- **Plugin text prepared in advance.** After the game data, Translate
  prepares the text drawn by the game's plugins and scripts ("Preparing
  plugin text"). It never edits that code; the finished text is swapped in
  when it is drawn.
- **System check and install guide.** On first start, RPGMrt checks for the
  software it needs (Proton, gamescope and Bubblewrap on Linux; the Visual
  C++ runtime, GPU drivers and disk space on Windows) and links each missing
  item to a built-in install guide that works offline. The same check is in
  **Settings → System check**.
- **Run Diagnostics** keeps a local issue log for each run that says what
  went wrong and where. Runs default to 20 minutes. The command line can
  also replay one issue, compare two runs and check a whole folder. By
  default a run plays from New Game like a player for the first half, then
  sweeps the maps it didn't reach.
- **Windows:** typing `rpgmrt` in a terminal now runs `rpgmrt.com`, a
  console launcher that waits for the command and returns its exit code.
  Double-clicking `rpgmrt.exe` opens only the window.
- The Library recognises RPG Maker MV and MZ games packed in a `package.nw`
  folder, and names the engine of folders it can't translate (for example
  "Unity — not supported").

### Changed
- **Active Translation Monitoring** and **Auto fix by default** are in
  **Settings → Playing games**.
- **Windows:** RPGMrt's data lives in `%LOCALAPPDATA%\RPGMrt`. The Visual
  C++ runtime the local model server needs is set up with it; without
  internet, RPGMrt explains how to install it from another PC.
- A game moves to **Translated** as soon as you press Translate, with its
  progress shown, and its translated title replaces the original in the
  list. Library rows are text only.
- The name-entry screen's commands are shown in English (**Page** and
  **OK**) in Japanese games played in English.
- **Translation packs** include plugin and script text, so importing a pack
  gives the same result as the original translation.
- Every file RPGMrt saves carries a format version, and older files still
  load.

### Removed
- **"Improve text on screen"** and its F8 key. Auto fix covers what it was
  for. The editor's Improve stays.

### Fixed
- **Translated text fits message windows that plugins enlarge.** Some games make the
  message window's drawing area wider than the part the frame shows (for
  example with the NRP_MessageWindow plugin). Long answers then wrapped to
  the wider area and their last letters ran past the right edge, also on
  centred lines. Messages now wrap and shrink to the area you can see, the
  same way for a page redrawn when its answer arrives and for a page shown
  later.
- The Translate log said "Improve: re-asking …" when you translate
  everything again; it now says "Translating again: …".
- Translation no longer changes how a game behaves: item names that a
  game's script compares stay as they are in the game files (menus still
  show them translated), and plugin settings that name a font, a file or an
  identifier are left alone.
- **Windows:** RPGMrt's window no longer reopens tiny after it was closed
  while minimised, and a Visual C++ runtime file that went missing is put
  back automatically.
- Text fits its window everywhere: windows that never shrank text now do,
  and message pages with their own font size and position fit too, down to
  8 px and never shortened.
- Games that crashed at startup with a "Decryption error", because a file
  name wrote a Japanese character differently, now start.
- **Windows:** the window opens on PCs without a graphics driver (it uses
  Windows' built-in renderer), and no empty console window appears. A game
  that hands off to a launcher is tracked until everything it started has
  closed, and **Close game** closes them all. RPGMrt picks the right
  program in games with several, and says so when it can't tell. The Steam
  library is found from the registry, a `config.json` saved by Notepad or
  PowerShell is read, and paths no longer show a `\\?\` prefix.
- **Linux:** Windows builds played through Proton in gamescope fill the
  window without a Windows title bar. Without gamescope or Proton, Play
  starts a normal window or says what is missing instead of failing.
- The game window's title is translated wherever it comes from.
- A Turkish game is no longer detected as Spanish.
- **Run Diagnostics** works with Valve's Proton, starts a new game on custom
  title screens, restarts and carries on after a freeze, says in plain words
  why a run ended early, no longer stops early on games whose maps start
  their own events, and no longer reports text that was shown translated as
  missed.

- An RPG Maker MV game page no longer shows "Game popups and warnings"
  with warnings from RPGMrt's own plugins after every play.
- `rpgmrt system-check` points to the install guide that ships beside the
  program.
- **Windows:** `rpgmrt.exe` carries its name, version and copyright
  (Properties → Details), and the taskbar names the app "RPGMrt".

### Known limits
- Run Diagnostics: on some games, the sweep that follows the play phase
  can fail and leave the rest of the run unswept. The run still produces a
  report.
- Windows is verified in a Windows 11 virtual machine without a GPU. Local
  models on CUDA or Vulkan and RPG Maker MZ games have not been tested on
  real Windows hardware.

## 1.0.0-rc.1 — 2026-11-27

Release candidate for 1.0.0. Its changes are listed under 1.0.0 above.

## 0.18.0 — 2026-11-27

### Changed
- **Game page:** the tiles now show **Auto fixed** (lines Auto fix has
  translated for this game, kept across sessions) and **Queued** (lines
  waiting for Auto fix right now). They replace "On-screen coverage" and
  "Needs attention".
- **Play button:** while a game starts, the button itself shows the
  progress ("Copying… 42%", then "Starting…"), instead of a separate
  Launching panel.
- **Library:** rows are text only, without the coloured icons.

### Fixed
- Some games compare item or other database names inside their event
  scripts. Translating those names stopped the game's own checks from
  matching. Those names now stay as they are in the game files and are still
  shown in English on screen.
- Font names in plugin settings are no longer translated, so the game's
  fonts keep working.
- A message page using font-size codes now shrinks to fit its window.
- **Translation packs** now include plugin and script text, so importing a
  pack gives the same result as the original.
- Every file RPGMrt saves now carries a format version, and older files
  still load.
- A Turkish game is no longer detected as Spanish.
- **Run diagnostics** no longer stops early on games whose maps start their
  own events.
- **Windows:**
  - RPGMrt now opens on PCs without OpenGL, such as virtual machines and
    PCs without a vendor graphics driver. If it still can't open, a message
    explains why, instead of nothing happening.
  - There's no stray console window.
  - The default games folder comes from Steam.
  - Settings files saved by Notepad load.
  - If the Visual C++ runtime can't be set up automatically, for example
    without internet, RPGMrt asks you to install Microsoft's Visual C++
    Redistributable and links to it.

## 0.17.1 — 2026-11-27

### Fixed
- **Auto fix** now switches text that is already on screen. Before, a
  message you had stopped on stayed in the original language until the game
  drew it again, and only later lines appeared in English. The message page
  is redrawn in place: no sound replays, choices stay open, and plugins'
  message logs and voices aren't triggered again. A page containing a
  plugin's own effect code is left as drawn and noted in the local issue log
  instead.
- Auto fix no longer refreshes the Library after every batch.
- **Run diagnostics** reads message pages drawn in proportional fonts as
  whole lines, and no longer reports translations that were shown on screen
  as lost.

## 0.17.0 — 2026-11-27

### Added
- **Auto fix.** A toggle on the game page that replaces "Improve text on
  screen". While you play, it notices text still shown in the original
  language and translates it, along with the rest of that map or menu. The
  answers switch in on screen a few seconds later. Lines that failed before
  are retried with your Improve model. Text drawn by plugins or scripts,
  which can't be written into the game files, is swapped in on screen
  through a lookup table. The model starts loading when the game launches,
  so the first fix comes quickly.
- **Play has its own button,** next to Translate, so you can play while a
  translation runs. While the game runs, the button becomes **Close game**.
- **Plugin text prepared in advance.** After the game data, Translate
  prepares the text in the game's plugins and scripts ("Preparing plugin
  text"). It never edits that code; it only swaps the finished text in at
  the moment it's drawn.
- **System check.** On first start, RPGMrt checks for the software it needs.
  On Linux that's Proton, gamescope and Bubblewrap; on Windows, free disk
  space and GPU drivers. If something is missing, a popup links to a built-in
  install guide that works offline. The same check is in **Settings → System
  check**.
- **Run diagnostics** keeps a local issue log for each run (`issues.md` and
  `issues.jsonl`, kept only on this PC): what went wrong, where, and which
  part of RPGMrt would fix it. Runs default to 20 minutes. Untranslated games
  are checked with placeholder text, so no model is needed. The command line
  adds `--repro`, `--compare`, `--batch` and an opt-in `--driver play` that
  walks through the game like a player.

### Changed
- "Measure coverage" is now **Active Translation Monitoring**, in
  **Settings → Playing games**, next to **Auto fix by default**.
- **Windows:** RPGMrt's data and working copies now live in
  `%LOCALAPPDATA%\RPGMrt`. They're moved there from the old roaming folder on
  first start, and checked before the old copy is removed. The Microsoft
  Visual C++ runtime the model server needs now comes with it, so there's
  nothing extra to install.

### Removed
- **"Improve text on screen"** and its F8 key. Auto fix covers what it was
  for. The Improve model setting stays: finishing and Auto fix use it.

### Fixed
- The game window's title is now translated wherever it comes from
  (`System.json`, `package.json` and the launch page).
- **Windows:** a game that hands off to a launcher or a second program is
  now tracked until everything it started has closed. **Stop game** closes
  them all.
- RPGMrt picks the right program to start in games with several. If it
  can't tell, it says so instead of guessing.
- Without gamescope, the gamescope setting is unavailable, and games start
  without it instead of failing. Without Proton, Play explains what's missing
  for Windows-build games.

## 0.16.1 — 2026-11-25

### Fixed
- Some games crashed at startup with a "Decryption error" because they
  couldn't find one of their own picture or sound files. The file's name
  wrote a Japanese character differently from how the game asked for it (it
  looks identical, but the computer treats it as a different name). This
  can happen when a game is unpacked with certain tools. RPGMrt's copy of the
  game now holds both forms of such names. The original game folder is not
  changed.
- **Run diagnostics:**
  - On games with their own title or splash screen, it now starts a new game
    directly instead of giving up at the title.
  - When a game freezes, it now restarts the game, skips the map where the
    freeze happened and carries on. Before, it waited 10 minutes and stopped.
  - When a run ends early, it now says why in plain words and how far it got
    (menus done, maps explored).

## 0.16.0 — 2026-11-25

### Added
- **Translate during play** (RPG Maker MV and MZ). With **Play while
  translating**, the map you walk into comes next in the queue, followed by
  the maps it connects to. Any line that shows up untranslated on screen
  moves its scene to the front too. Only the order changes; the translations
  themselves are the same.
- **Improve model.** In **Translator**, choose the model that Improve uses;
  RPGMrt shows how fast each one runs on this PC and never picks one for you.
  At the end of Translate, lines that were left untranslated or incomplete
  are retried with that model, using the same checks, and filled in when
  they pass. A change to a line that already has a translation always stays
  a suggestion. **Improve text on screen** and the editor's Improve use the
  same model to judge. If no Improve model is chosen, or it's the same model
  that translated the game, Translate asks you to choose a different one.
- **Library list.**
  - A game moves to **Translated** as soon as you press Translate, even
    before it's finished. It shows its progress there (for example "62% ·
    3,100 of 5,000 lines"), most recent first. It goes back to **Not
    translated** only when you use **Clear translations**.
  - The game's title is translated first, and the translated title replaces
    the original in the list and on the game page right away. Hover over it
    to see the original.
  - RPG Maker MV and MZ games whose files sit in a `package.nw` folder are
    now recognised and translated like any other game.
  - Folders RPGMrt can't translate now say which engine they use, for example
    "Unity — not supported", or "Not a game".

### Fixed
- Windows builds played through Proton inside gamescope showed a Windows
  title bar at the top, and the bottom of the game was cut off. The game now
  fills the gamescope window. Play without gamescope is unchanged.
- **Run diagnostics** did nothing useful with Valve's Proton (for example
  Proton 10.0). The game never started, and the report looked clean. It now
  runs with Valve's Proton. If a game can't start, the report says so and
  shows the error.
- **Run diagnostics** reported text running off the bottom of message
  windows in games that use YEP Message Core's word wrap. That text was never
  cut off; the report no longer counts it.

## 0.15.1 — 2026-11-25

### Fixed
- In some RPG Maker MZ games, RPGMrt translated plugin-command settings that
  are really names, such as a font name or the first part of a picture file
  name. That could break the feature that used them. These values are now
  left alone: single-word identifiers, values the plugin's own settings refer
  to, and names that match picture files.
- Some windows never shrank translated text to fit, so long lines could run
  past the window edge. They now fit like every other window: shrinking to
  8 px at the smallest, then squeezing only as far as stays readable, never
  shortening the text.

## 0.15.0 — 2026-11-25

### Added
- **Bring your own model.** In **Translator → Self Host → Your models**, add a
  GGUF model file of your own (or use `rpgmrt models add`). RPGMrt checks
  that it loads, reads what kind of model it is, and labels it:
  **RPGMrt-tested** (it's exactly one of the catalogue models, so it uses
  those tested settings), **based on <model>** (another file of a catalogue
  model, using that model's settings), or **not tested by RPGMrt** (a safe
  general setup). Try it on your language pair with **Test** before relying
  on it. Nothing is downloaded or sent anywhere to recognise it.
- **Translation follows the game's flow** (RPG Maker MV and MZ): menus and the
  database come first, then common events, then maps starting from where the
  game begins. With **Play while translating**, the opening of a game is
  ready sooner. Games that move the player in unusual ways simply finish in
  the usual order.
- A **Getting started** guide, and a **Privacy** section in the README.

### Changed
- **The first-run model choice now fits your PC.** PCs without a dedicated
  graphics card, with built-in graphics, or with 6 GB of graphics memory or
  less get Index-Translate 2B; Index-Translate 9B is suggested from 8 GB of
  dedicated graphics memory. Before, a PC without a suitable graphics card
  could be offered the 9B, which takes hours on the processor.
- RPGMrt 1.0 is tuned for Japanese → English. Other language pairs keep
  working and are tuned in later versions.

### Fixed
- Lines with control codes (colours, pauses, icons) that a small model
  garbled were left untranslated more often than necessary. RPGMrt now
  repairs an obviously garbled code marker when the fix is certain, and
  retries the line in two safer ways before giving up. With the small models
  this roughly halves the lines left untranslated; lines that already
  translated are unchanged. About 1–2% of such lines can still stay
  untranslated with the small models (never with a broken code).
- `rpgmrt translate --lang` help now describes how the language is detected.

## 0.14.3 — 2026-11-24

### Fixed
- A line the model handed back untranslated could be saved as "kept
  unchanged" (as if it were a name or sound effect), counted as done and
  never retried, so whole untranslated sentences could stay in the game.
  RPGMrt now only keeps a line unchanged when nothing translatable remains:
  names or terms on the keep list, codes, numbers, short repeated sounds,
  or text already in the target language. Other unchanged lines are
  retried, and show as untranslated in the editor until they succeed.
  Lines kept this way by mistake are retried on the next Translate; lines
  you kept or reviewed yourself are left alone.

## 0.14.2 — 2026-11-24

### Fixed
- Some translations ended in leftover pieces of the request format, such
  as a stray `]`, `]]} else: {`, or invisible zero-width characters, and
  were accepted. They are now rejected and translated again. About 1 in 100
  saved translations in our sample games had one; yours are redone
  automatically on the next Translate (lines you reviewed are left alone).

## 0.14.1 — 2026-11-24

### Fixed
- More text is found and translated:
  - text that a plugin reads from multi-line event comments and draws on
    screen (only where the plugin is shown to display it);
  - capitalised labels and passages (common in German, and in title-case
    menus) that the language check used to skip; names stay protected;
  - the engine's own load-error messages (heading, Retry), keeping the file
    path exactly as it is.
- Plugin text codes made only of letters (such as YEP's `\fb`) followed
  directly by a translated word: translations are no longer rejected for
  plugins known to read these codes safely. For plugins that would misread
  them, RPGMrt adds one space after the code, and the editor shows where.

## 0.14.0 — 2026-11-24

### Changed
- **Text fitting.** Translated text wraps where the game allows, then
  shrinks to an 8 px minimum by default (was 12 px). Change it under
  **Settings → Playing games → Smallest font size**. RPGMrt always shrinks
  before squeezing letters narrower, and only squeezes as far as stays
  readable for that size and script (measured; managed automatically). Text
  that still doesn't fit is cut at the box edge, never shortened, and Run
  Diagnostics reports it as "overflow at limits".
- **Name box.** A longer translated speaker name can widen the standard name
  box above the message window (RPG Maker MZ, or YEP Message Core) up to the
  message window's width, keeping its position. Games whose plugins control
  that box are left alone. No other part of a game's layout is resized.
- **Speakers.** A speaker is now only taken from clear evidence (a name box,
  an explicit name, or a face that belongs to one character). Where a game
  reuses faces or moves portraits by script, the speaker is left unknown
  rather than guessed wrongly, which gives the translator better context.

### Fixed
- Speaker names inside YEP Message Core name boxes (`\n<Name>`) were never
  translated; they now are, consistently with the character list.
- More on-screen text is found and translated: text that plugins draw
  directly on a canvas, with Pixi text or bitmap fonts, or in HTML overlays
  is now seen by the screen monitor and, where safe, replaced as it's drawn.
  The window title is tracked separately.
- A rejected API key on a Local or External connection now says so clearly.

## 0.13.0 — 2026-11-24

### Added
- **Run Diagnostics** (game page ▾ menu, RPG Maker MV and MZ). RPGMrt plays
  a throwaway copy of the game by itself, hidden, silent and offline on
  Linux, and writes a report of crashes, missed text and text that doesn't
  fit. The report contains no text from the game, no title and no file
  paths, so it is safe to share; RPGMrt never sends it anywhere. When it's
  done, a link opens the folder with the report selected. Where a hidden run
  isn't possible (Windows), the game runs in a normal window after a spoiler
  warning, which can be turned off ("Don't show this again", and a switch in
  Settings → Playing games).
- The ▾ menu lists Play, Translate, Translate everything again and Run
  Diagnostics, in that order.

### Fixed
- **Playing while translating:** dialogue with colour, name or other control
  codes now switches to the translation as soon as it's ready. Before, only
  lines without codes changed live; the rest waited until the game was
  closed.
- Qwen3.8 27B could stall a translation for up to 10 minutes when an answer
  ran away; its answers are now capped, and it translates about 2.5× faster
  (four requests at once on NVIDIA GPUs with enough memory).

## 0.12.0 — 2026-11-23

### Added
- **Choose the GPU.** RPGMrt lists every graphics card by name, memory and
  type (built-in or separate). Settings → Translation hardware picks the one
  that translates (Automatic, a specific GPU, or CPU only); the fit marks,
  parallel requests and speed estimates follow that choice, and measured
  speeds are kept per GPU. Settings → Playing games picks the GPU that draws
  the game; on Automatic, a light game can be drawn on the built-in graphics
  while a translation uses the separate card. The choice is remembered across
  restarts even if the cards are listed in a different order; if the chosen
  GPU is missing, RPGMrt uses Automatic and says so in Activity.
- The status bar and Activity say which GPU is translating.
  `rpgmrt hardware` lists the GPUs; `--gpu` chooses one from the command line.

## 0.11.3 — 2026-11-23

### Fixed
- When a game quits, its gamescope window now closes within a few seconds.
  Before, a leftover Wine helper could keep the window (and the game's
  processes) open indefinitely after the game had exited. Games that restart
  themselves or start through a launcher keep running.

### Internal
- The benchmark has a graded fan-translation reference set (each file rated
  usable or poor before use) and a second, independent grading model.

## 0.11.2 — 2026-11-23

### Fixed
- Parallel translation no longer switches off when other programs use a lot
  of memory. RPGMrt kept a quarter of the PC's memory free (23 GB on a 91 GB
  PC) before running more than one request; it now keeps 4 GB plus what each
  extra request really needs (about 110 MB for Index-Translate 9B). When
  memory does limit it, Activity and the run summary say so ("Using 2 of 4
  parallel requests: low free memory").

## 0.11.1 — 2026-11-23

### Fixed
- More translated labels fit their window. Text is fitted against the part of
  the window you can see; a label that is too long can go onto two lines, and
  as a last step the font can get up to two pixels smaller than the minimum.
  Labels are never shortened.
- Text measured with a plugin's own width figures is fitted using the font
  the game actually draws with.

### Internal
- Automated game launches (the start-the-game check, the explorer and tests)
  are silent and never connect to the desktop's sound or display. Play is
  unchanged.
- The explorer keeps the game's own timing, recovers from maps that restart
  their events or refuse transfers, and reports stalls separately from game
  errors.

## 0.11.0 — 2026-11-23

### Changed
- The Self Host model list is sorted by quality for the selected language
  pair, best first; models that can't run on this PC go to the bottom.
- Each model shows one speed for this PC. A value with `~` is an estimate
  (from measurements on a reference GPU, scaled to your hardware); after you
  translate with a model it shows the measured speed, and that measurement also
  corrects the estimates for the other models.
- The language-pair ratings are calibrated against human reference
  translations, and Qwen3.8 27B (about 11 GB of GPU memory) joins the
  catalogue in place of Hy-MT2 7B; 140 of 156 tested language directions now
  have a model rated Good.

### Fixed
- Text that still did not fit its window is now measured, and more of it is
  wrapped or fitted (help windows, status cells, gauges, positioned text).
- Quoted Show Choices labels are translated.

## 0.10.0 — 2026-11-23

### Changed
- **Runaway answers are cut off.** When the model starts repeating itself in a
  batch, RPGMrt stops the answer at a length no real translation reaches,
  re-asks the batch in smaller pieces, and never keeps the cut-off answer.
  Measured on an RTX 5080 with the reference game:
  - Index-Translate 9B (default): about **41 % faster**, fewer failed lines;
    the accuracy score is about 0.9 points lower on average.
  - Hy-MT2 1.8B: about 62 % faster and more accurate.
  - Index-Translate 2B: unchanged (it rarely loops).

## 0.9.0 — 2026-11-22

### Changed
- **Translation tuning is managed by RPGMrt.** Batch size, characters per
  batch, reasoning, temperature, time-out and parallel requests are no longer
  in Settings (request logging stays under Advanced). Values already in
  `config.json` still apply to Local and External connections as expert
  overrides.
- **Parallel translation.** RPGMrt's own server translates up to four batches
  at once when the GPU has room (measured on an RTX 5080: about 16 % faster
  overall, with accuracy unchanged). GPUs with 8 GB keep one at a time.
  Local and External connections start at one request at a time and add more
  while the service keeps up, backing off on rate limits.
- Progress and the run summary show how many requests ran at once and the
  measured lines per minute.

## 0.8.2 — 2026-11-22

### Fixed
- Games using the ExternMessage plugin showed a popup at every new game or
  load ("command101 is overridden by another plugin…"), caused by RPGMrt's
  text-fit plugin. RPGMrt now hooks in without tripping that check.

## 0.8.1 — 2026-11-22

### Fixed
- Dialogue lines written entirely in quotation marks were skipped by the scan.
- A pause code (`\!`) in front of bracketed text hid that text from
  translation.
- RPG Maker MV name-box codes could be altered by a translation; the whole
  speaker code is now protected.
- Text a plugin draws with colour or other formatting codes is now picked up
  and replaced at draw time.

### Internal
- `tools/explore.sh` (internal): an automatic explorer that pushes through a
  game's maps, events, menus and battles headless to sample translation
  coverage. On 8 sample games, coverage of visible text rose from 51 % to
  99.7 % (most of the earlier gap was the test translator itself).

## 0.8.0 — 2026-11-22

### Added
- Games always fill the gamescope window (scaled to fit, no small window in a
  corner).
- **Settings → Playing games:** "Start games full screen" (opens the gamescope
  window full screen), a **resolution** menu with common sizes up to your
  screen's native resolution (default 1280×720), and a **frame rate** menu
  (30, 60, 90, 120, 144, 165; default: your screen's native rate).

### Changed
- Once you have translated a game, **Play** is the main button even when it is
  not 100 % translated; Translate stays in the ▾ menu, and the help line shows
  how much is left.
- The ▾ menu is plain buttons; their explanations are tooltips.

### Fixed
- Closing the gamescope window now ends the whole game quickly and cleanly
  (gamescope, its helpers and Wine/Proton, under a second in tests), and
  leftovers from earlier launches are cleaned up on the next Play.

## 0.7.0 — 2026-11-22

### Added
- Text a game stores in a game variable and later shows on screen is
  translated when every use of that variable is provably display-only.
- Speakers are recognised from more evidence: CSV face tags, a portrait
  picture shown just before a message, and plugin commands that set a
  speaker's face or name. Unknown speakers stay unknown.
- The Characters list says which characters to set pronouns for.

### Fixed
- A name you chose to keep in its original form no longer makes a line count
  as partly translated.

### Measured
- Pronouns: Index-Translate 9B makes fewer pronoun mistakes than the general
  models tried (Qwen3.5 9B and 4B, Gemma 4 12B), so it stays the default.
  Set pronouns in the Characters list and use Improve for the rest.

## 0.6.0 — 2026-11-22

### Added
- **Speakers and pronouns.** Translate sends each scene in order with its
  speakers, plus a short list of the characters in it and their pronouns.
  The advanced editor has a **Characters** list where you set pronouns
  (he / she / they / custom); your choice always wins, and that character's
  lines are queued for another pass. `rpgmrt characters <game> --list | --set`.
  Improve uses the same list.
- Text a game's scripts build in a local variable and then show (for example
  `str = "…"` passed to a message) is now translated.
- Comment tags whose value a plugin visibly draws are translated (only the
  value; the tag stays as it was).
- Log and status lines that plugins compose while you play (with live names
  or numbers inserted) are translated after the next Translate and replaced
  as they are drawn.

### Fixed
- The screen monitor recorded every half-typed version of a line (and some
  messages one letter at a time); it now records each finished line once.
- A translation that left source-language text inside quotation brackets
  (for example 『…』) was accepted as complete; it is now marked partly
  translated.

## 0.5.0 — 2026-11-22

### Changed
- **One translation method.** Translate does every line in one pass; the Fast /
  Heavy choice is gone. Translations made by the old Heavy pass stay valid and
  show as Improved. `translate --again` replaces the old "improve" flag (the
  old flag still works).

### Added
- **Improve text on screen** (while playing with Measure coverage on, or F8 in
  the game): RPGMrt re-checks the lines currently on screen with their scene,
  speaker and the game's names, and lists suggested changes with a reason.
  Nothing changes until you press **Use** or **Use all**; then the game shows
  the new text the next time each line is drawn. The best results come with
  Gemma 4 12B as the reviewing model (download it on the Translator page).
- **Improve in the advanced editor:** a suggestion with its reason, and Use
  suggestion / Keep current.
- `rpgmrt improve <game> --line …` prints suggestions; `--apply` applies only
  what the reviewing model prefers.
- **Language-pair ratings** on the Translator page: pick a from → to pair to
  see each model's rating (Good / OK / Poor), speed and quality for it, with a
  "best for this pair" badge; recommendations follow the pair. Local and
  External models can be tested on a pair. `rpgmrt models --pair ja:en` and
  `rpgmrt models test … --pair …` do the same from the command line.

## 0.4.1 — 2026-11-22

### Fixed
- A copy translated by an older version keeps its broken plugin settings
  until it is rewritten: Inject and Play now restore the original value for
  everything that is no longer offered for translation.
- The start-the-game check (`rpgmrt launch --check`, `tools/boot-check.sh`)
  now also opens the main menu and its screens, so a broken menu is caught
  before a release.

## 0.4.0 — 2026-11-22

### Added
- **Activity is kept between sessions.** A session picker in the Activity
  drawer shows earlier sessions (sessions that ended in a crash are marked).
  Old sessions are removed after 30 days or 200 MB; Settings can turn saving
  off or delete saved activity. `rpgmrt activity --list` and
  `rpgmrt activity --show last` read them from the command line.
- **Game popups and error messages are logged:** alerts, confirmations and
  prompts (with your answer), console errors from the game's plugins, the
  engine's error screens, and Wine/Proton error dialogs. They appear in
  Activity and in the game's error log. The game behaves exactly as before.
- **Text drawn by plugins is translated at draw time.** Menu, title and HUD
  text that a plugin draws from its own code is replaced at the moment it is
  drawn when a translation exists, including labels with live numbers.
- **Text the screen monitor saw but nobody found** is translated on the next
  Translate (or live while playing) and shown at draw time.

## 0.3.1 — 2026-11-22

### Fixed
- Opening a menu crashed some games ("Window [...] is not found"). Plugin
  settings that are window or template IDs, cross-referenced names, key
  bindings, or JavaScript code and expressions were translated. They are no
  longer offered; the next Inject writes the originals back.
- Answers that contained RPGMrt's own instructions, its "before: … | after: …"
  context, or text copied from another line were accepted. They are now
  rejected, and saved ones are redone on the next Translate.

## 0.3.0 — 2026-11-22

### Added
- **Local patches** (opt-in, for your own copy): per-game JavaScript patches kept in
  your RPGMrt data folder, managed only from the command line
  (`rpgmrt patches <game> --add | --enable | --disable | --list | --remove`).
  Enabled patches are installed after all other plugins on every Inject and
  Play, survive Translate, are listed on the game page and in Activity, and
  their errors are logged under the patch's file name. Off by default;
  RPGMrt ships no patches.

### Fixed
- Heavy accepted answers that contained bits of its own request; they are
  rejected, and saved ones are redone.
- A Heavy run could stop on a truncated reply while building its glossary.

## 0.2.0 — 2026-11-22

The first versioned build after the MVP. The laptop received several
unversioned interim builds of this work earlier on 2026-11-22, all reporting
"0.1.0".

### Added
- **Advanced editor:** search, filter, edit with protected engine codes,
  mark reviewed, re-translate one line, "change everywhere or only here".
- **Heavy (Quality) pass:** scene-aware editing over Fast drafts, a glossary
  and character sheet you can review, and a consistency check.
- **Play while translating:** new lines reach the running game as they are
  translated, through a live table read at draw time. The game's data files
  are built in when the game exits.
- **Dialogue in plugin CSV files** (ExternMessage and evidence-gated CSV/TXT).
- **Text in comment tags and plugin source files,** each only with proof that
  the game displays it.
- **Coverage:** on-screen coverage %, a queue of lines seen while playing, and
  a coverage report.
- **Runtime display:** draw-time backstop, Unicode line wrapping, fallback fonts
  for the target script, right-to-left drawing.
- **Connections:** Local service discovery, explicit network scan, saved
  connections with keys in the OS keychain, rate-limit and refusal handling,
  and a visible "text leaves this PC" indicator.
- **Translation packs:** export and import a `.rpgmrt` file (cache format v2
  with provenance).
- **Windows:** platform layer, Windows GPU detection, and native Linux game
  builds launched natively.
- **Game error log and boot check:** every working copy records load errors and
  crashes, shown on the game page. `rpgmrt launch --check` and
  `tools/boot-check.sh` boot games headless.
- Every disabled control says why it is disabled.

### Fixed
- Encrypted games failed to load images: the encryption key and other runtime
  settings were offered for translation. A broken copy is repaired on the next
  Inject or Play.
- Translated values used as code, sprite-type keys or window-size expressions
  stopped some games from starting.
- Model answers that echoed the request format, looped, or copied text from
  another line were accepted. Saved bad answers are redone automatically.
- The library check at startup blocked Translate for minutes. It now runs in
  the background and is cached (a full library check takes about 16 s, later
  starts 0.2 s).
- The NW.js manifest name `KADOKAWA/RPGMV` blocked preparing a game.
- The fallback font failed to load on RPG Maker MV 1.5.

### Changed
- Managed Fast profiles tuned on the RTX 5080: Index-Translate 9B translates
  the reference game in 14 min 45 s with 1 failed line.

## 0.1.0 — 2026-11-22

MVP for Japanese → English on a single test laptop: managed local models
(Index-Translate 9B recommended, 2B fast), the redesigned GUI, Translate and
Play under Proton, and command-line equivalents.
