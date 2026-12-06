# Getting started

This page takes you from install to a shared translation. Each step links
to the page with the details.

RPGT works best for **Japanese → English**. Other language pairs work, with
their own recommended models.

## 1. Install

Extract the release archive for your system and run `rpgt` (Linux) or
`rpgt.exe` (Windows). See [Install](../README.md#install) for the menu
entry on Linux and the checksums. On Windows, extract the zip first (see
[Extracting the zip](install-guide.md#extracting-the-zip) and
[SmartScreen](install-guide.md#smartscreen)); for command-line use, type
`rpgt` in a terminal in that folder, which runs the `rpgt.com` console
launcher. RPGT keeps its data in `~/.rpg-translator` on Linux and
`%LOCALAPPDATA%\RPGMrt` on Windows.

On first start the **System check** looks for the software RPGT uses:
Proton and gamescope on Linux; the Visual C++ runtime and GPU drivers on
Windows; free disk space on both. If something is missing, a popup
lists it with a link to the built-in [install guide](install-guide.md),
which works offline. The same check is in **Settings → System check**.

## 2. First launch

The first launch has three steps:

1. **Choose your target language.** This is the language you want to play in.
2. **Choose your translator.** **Download a model for this PC** picks a
   catalogue model that fits your hardware. If the model requires licence
   acceptance, the app asks before downloading. If an AI service is already
   running on this PC, it is listed under **Running on this PC**. You can
   change the translator later on the **Translator** page.
3. **Add game folders.** Add the folders that hold your RPG Maker (MV, MZ
   and VX Ace) and Unity games. They appear in the **Library**.

You can leave every step as it is. Change any of it later in
**Settings** and **Translator**.

## 3. Pick a model for your hardware

Open **Translator → Self Host** and choose your language pair. The table
shows each catalogue model's rating for that pair, whether it fits this PC,
and its speed on this PC. The model marked *best for this pair* is the
recommendation for that pair and your hardware. Download it and click **Use**.

As a rough guide for Japanese → English on a typical game of about 5,000
lines:

| Your hardware | Model to start with | Rough time to translate |
|---|---|---|
| CPU only, built-in graphics, or a GPU under 3.5 GiB | PLaMo 3 Translate 0.8B | About an hour on CPU, or a few minutes on GPU |
| 4–8 GB GPU | PLaMo 3 Translate 2B | About 10 minutes |
| GPU above 8 GB | Index-Translate 9B | About 30 minutes on the reference GPU |

These are the project's targets, not promises. Your time depends on your
hardware, the game and the model. Self Host shows an estimated speed for
this PC and updates it after each finished translation. Translation works in rough play
order, so you can usually start playing within minutes (step 5).

Other ways to translate:
- **Local** uses an AI service already running on this PC, such as Ollama or
  LM Studio. **External** saves any OpenAI-compatible service. See
  [Translator connections](connections.md).
- **Your models** in Self Host runs a GGUF file you already have. RPGT
  hasn't measured most such files, so test one before you rely on it. See
  [Bring your own model](local-hosting.md#bring-your-own-model).

To test a model on your pair before you translate a game, run
`rpgt models test <id> --pair ja:en`. Services under **Local** and
**External** have a **Test** button, and **Your models** have it in their
**⋯** menu.

## 4. Translate

Select a game in the **Library**. The game page shows its source language and
translation progress. The source language is detected and remembered per game.
If it can't be detected, the picker shows **Choose…** so you can pick it
yourself.

Press **Translate**. RPGT translates every missing line, checks each answer
and saves it in its cache. For MV and MZ games it then writes the
**translation file** (`rpgmrt-translation.<source>-<target>.json`) beside the
game's `Game.exe`. RPGT writes nothing else in a game's folder. You can stop
at any time: **Translate** carries on from where it stopped.

The game runs from a **working copy** that RPGT keeps in its own data
folder. For MV and MZ games the copy is *thin*: it shares the original's files
instead of duplicating them, and a small plugin applies the translation file
as the game loads its text. This is **load-time translation**, the default.

### Unity games

**Translate** starts with on-screen labels and localization tables, then works
through story scripts and the other text it finds. You can stop and keep the
finished lines. RPGT tells you if reading the files hits a safety limit.
With **Auto fix** on, more text is translated as you see it. If RPGT finds no
text to prepare in the game's files, press **▶ Play** with **Auto fix** on to
translate text as you see it. The first time, RPGT
[downloads two small tools](../README.md#privacy) that go into the working copy.
You can play while **Translate** runs.

If the game or its translation stops working, the game page says so. **Details**
shows the error.

### Full copy

Some games load their text in ways load-time translation misses, and
sometimes you want a copy that runs on its own, without RPGT's plugin.
For those, tick **Full copy** in the game page's
**⋯** menu. The game then gets a full working copy with the translations
written into its files. Untick it to go back. Switching keeps your
translations and your saves; the **Play** button shows **Copying… N%** while
it works. If you changed data files in the copy yourself, RPGT asks once
before going back to load-time translation and keeps your files in the copy's
`.rpgmrt-backup/` folder.

### Change text on draw

A few games check their own text in code, and misbehave when it changes as
they load. For those, tick **Change text on draw** in the same **⋯**
menu, just above the game copy choice. The game then keeps all of its
original text in memory, and RPGT translates text only as it appears on
screen. It uses the same translation file and thin working copy, and Auto fix
works as usual. Switching to or from it is instant: nothing is copied or
rebuilt, and your saves stay as they are. It can't be on together with
**Full copy** (ticking one unticks the other, and
it's greyed out with "Not used in a game copy" while the game copy is on).
With neither ticked, the game is translated as it loads.

To start every new game in a game copy, turn on **Full copy for new games**
under **Settings → Games**. Each game remembers its own choice.
Games translated before RPGT 1.1 keep their full copy until you change them.
Engines other than MV and MZ always use a game copy.

## 5. Play

Press **▶ Play** to run the working copy. You can open the working copy or
the original folder from the **⋯** menu (**Open working copy**, **Open original
folder**). You don't have to wait for the
translation to finish: **Play** stays available while **Translate** runs
(Translate becomes **Stop**), and while the game runs Play becomes **Close
game**. The button keeps you told while it works: **Copying… N%**
while the working copy is built or refreshed, **Starting…** while the game
comes up. MV and MZ games are translated in rough play
order (menus and the database first, then the maps near the start), and new
lines appear as the game redraws its text. See
[Play while translating](live-translation.md).

The working copy starts with your existing saves. See [Saves](saves.md).

### Lines Translate couldn't do

A small model sometimes can't translate a line: it breaks a control code, or
leaves words in the source language. Translate already asks such a line
again in the same run. Whatever is still left, the game page reports, for
example, *"Translated, 46 lines are still untranslated"* (with **Translator
settings** and **Open editor** buttons). Every Translate asks only the
lines without a usable translation, so choosing a larger model under
**Translator** and pressing **Translate** again retries just those. Check the
speed shown for your PC before choosing a large model.

One model does everything: Translate, Auto fix and the editor's Improve all
use the model you select. You can switch at any time, even while Translate
runs; see [Switching models](live-translation.md#switching-models).

## 6. Fix a line

- **While playing:** leave **Auto fix** on (beside **Translate** on the game
  page; it uses **Active Translation Monitoring**, Settings → Advanced). Untranslated text you see is translated (in MV and MZ games, together with
  the rest of that map or menu) and switches on screen within a few seconds. Lines that
  failed before are retried with the selected model. The progress bar counts
  its work in the **Screen** section (with queued and failed counts at the
  right), and **Activity** lists anything it couldn't translate. See
  [Auto fix](live-translation.md#auto-fix).
- **In the editor:** choose **Edit translations…** from the game page's **⋯**
  menu. Search for the line, type your fix, and press **Save**. Press
  **Translate** again to apply your edits to the
  working copy. See [Edit translations](editor.md).

A reviewed or hand-edited line is never replaced by a later Translate.

## 7. Share your translation

To share the translation of an MV or MZ game, copy the translation file
(`rpgmrt-translation.<source>-<target>.json`) from beside your `Game.exe`
into the other copy of the game, next to its `Game.exe`. That file is the
whole translation, in both modes; it holds no game files. When RPGT next
scans or opens that game, it takes the file in: its lines go into the cache
(Activity says *"Translation file found beside the game: N lines taken in"*),
and any line you edited or reviewed yourself is kept.

See [The translation file](translation-file.md).

## If something goes wrong

- **Activity** in the top bar lists translations, AI requests, game popups,
  errors and app events.
- [Game boot diagnostics](boot-check.md) covers game errors at start-up.
- [Platforms](platforms.md) covers Proton, gamescope and GPU choice.
- [System check](platforms.md#system-check) and the
  [install guide](install-guide.md) cover missing software.
