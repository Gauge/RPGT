# Contributing to RPGT

Thank you for helping. RPGT translates RPG Maker and Unity games with a language model
and produces a playable translated copy, without ever modifying the original.
Read the [README](README.md) first: its priorities are what every rule below
serves.

By taking part you agree to the [Code of Conduct](CODE_OF_CONDUCT.md).
Contributions are accepted under the project's [MIT license](LICENSE).

## Reporting issues

- **Bugs:** open an issue with the **Bug report** template. Give the RPGT
  version (`rpgt --version`), your OS, GPU, the game's engine (MV, MZ, VX Ace or Unity),
  the steps, and the relevant part of the **Activity** log.
- **Ideas:** use the **Feature request** template. Check the README's
  *Out of scope, permanently* list first.
- **Security problems:** report them privately, as described in
  [SECURITY.md](SECURITY.md). Never in a public issue.
- **Never paste game text, game files or other copyrighted content** into an
  issue, a pull request or a test. Describe the problem in your own words, or
  reproduce it with a small synthetic game. Activity exports, coverage reports
  and request logs can contain game text: read them and remove it before you
  share them.

## Building

Install a stable Rust toolchain with `rustup` and the gate components once:

```sh
rustup component add clippy rustfmt
```

On Linux you also need a C compiler, `pkg-config`, and the X11/Wayland/EGL
development headers that eframe uses (on Debian and Ubuntu:
`build-essential pkg-config libegl-dev libgl-dev libwayland-dev libx11-dev
libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev`).
On Windows, use the MSVC toolchain with the Visual Studio Build Tools.

```sh
cargo build --release
cargo run                  # opens the window; uses target/dev-home
cargo run -- --help        # the CLI
```

`cargo run` and `cargo test` keep their data in `target/dev-home`, never in
your real RPGT data folder. Set `RPGMRT_HOME` to use another location.

## The test gate

The tests come in two tiers, and `tools/gate.sh` runs either one with the
format and lint checks:

```sh
tools/gate.sh fast    # while you work
tools/gate.sh full    # before a pull request; CI runs this
```

| Mode | Runs |
|------|------|
| `fast` | `cargo fmt --check`, `cargo clippy --all-targets --features full-tests -- -D warnings`, and `cargo test`: the unit tests and the quick integration suites |
| `full` | the same checks, and `cargo test --features full-tests`: every test, including the long end-to-end suites and the Node.js fixtures |

Every pull request must pass the **full** gate on Linux and Windows (CI runs
both). The fast tier only leaves tests out; it never changes what a test
checks. The full-tier suites are listed in `Cargo.toml` under `[[test]]` with
`required-features = ["full-tests"]`, so the fast tier does not build them
either. A suite belongs there when it takes about 2 seconds or more on its own,
or runs long end-to-end flows (game launches, large timing checks). Arguments
after the mode go to `cargo test`, for example
`tools/gate.sh fast -- --skip text_fit_runtime_fixtures`.

Test prerequisites:

- **Node.js 22 LTS** runs the headless text-fit fixtures inside `cargo test`.
- **Python 3** on Linux: `cargo test` also runs the Python unit tests of the
  developer tools (`tests/python_tools.rs`).
- End-to-end tests drive the compiled binary, so rebuild before trusting them.

A compiler cache such as [sccache](https://github.com/mozilla/sccache) speeds
up clean builds: set `RUSTC_WRAPPER=sccache`. Give every checkout or worker
its own `CARGO_TARGET_DIR`; cargo locks the target directory, so sharing one
makes builds wait for each other. The cache can be shared.

### The Windows gate from Linux

`tools/windows-gate.sh` cross-checks the Windows build from Linux: it runs
clippy for `x86_64-pc-windows-gnu` with `-D warnings`, then runs every test tier
under Wine in a private prefix in `target/wine-prefix`. It needs the
`x86_64-pc-windows-gnu` Rust target, MinGW-w64 and Wine. Pass test arguments
after `--`, for example
`tools/windows-gate.sh -- --skip text_fit_runtime_fixtures`. See
[platform verification](docs/platforms.md) for details. CI's native Windows job
is the final word.

## Pull requests

- Keep a pull request to one change, with a clear description of what and why.
- Every bug fix comes with a test that fails without the fix.
- Update the document that owns a fact in the same change as the code (see
  [I2](#i-process-and-style)).
- GUI changes are agreed first: open an issue describing the change, with a
  sketch or screenshot, before changing `crates/gui/src/gui/`.
- Don't bump the version or edit `CHANGELOG.md` release headings; maintainers
  do that when cutting a release.

## Project conventions

These four matter most, and reviews check them first:

1. **Accuracy first.** A correct translation that keeps the game working
   comes before speed, size or convenience. A speed-up is accepted only when it
   is measured to keep accuracy (failures, control codes, language checks)
   within run-to-run noise.
2. **No telemetry and no phoning home.** RPGT's network calls are a closed
   list ([H1](#h-privacy-and-network)). No analytics, crash uploads or
   undocumented endpoints. The start-up release check can be turned off with
   `check_for_updates`.
3. **No game text in the repository.** No commercial game text, names, assets
   or data files, in code, tests, fixtures, docs or issues. Fixtures are
   synthetic, and measurements on real games are cited with the title replaced
   ("Sample Title A").
4. **Text-fit rules.** Translated text must fit on screen without being
   rewritten:
   - the smallest font size is the player's floor (8 px by default), and it is
     never crossed;
   - letters are only squeezed as far as the measured limit allows for that
     script and size;
   - translations are **never shortened** to fit;
   - only the speaker-name box may be resized; other windows keep the game's
     layout.

   See [`docs/text-fit.md`](docs/text-fit.md).

The full rules follow. Rule letters are stable and are cited in code comments
(for example "H1" or "E4").

## A. Safety: never break the game, never lose the user's work

**A1. Originals are read-only.** Nothing is ever written inside a game's
folder, and every write goes to a working copy under `<app dir>/games/` passing
`workdir::guard_copy`. Working copies never hardlink or symlink into an
original (only reflinks and plain copies are allowed), with two explicit
exceptions:
- **Load-time translation file** (`crates/core/src/game_store.rs`): load-time translation
  writes one translation file (`rpgmrt-translation.<source>-<target>.json`,
  with its `.bak` backup) atomically beside the launch executable in the
  original game folder, falling back to the working copy's root if the game
  folder is not writable. It is the only write allowed in the original folder.
- **Thin working copies** (`crates/core/src/workdir/thin.rs`): a thin copy shares files
  that neither RPGT nor the game writes (reflink where supported, else a hard
  link on the same volume, else a plain copy). Files RPGT or the game writes
  (saves, dot paths, RPGT-owned files, `plugins.js`, copy-mode data and
  plugin sources, and any file a previous session wrote) stay real files with
  their own inode. Every RPGT write goes through `platform::verify_write`,
  breaking a hard link first, and `after_session` checks each link's recorded
  size and modification time after play so any file the game wrote is reported,
  unlinked into its own inode, and kept as a real file on future builds.

**A2. Never destroy user data.** Saves, Proton prefixes, the translation
cache, `config.json`, per-game policy files, glossaries, character sheets and
exported packs are user data. Before anything deletes or replaces them, they
are preserved on the same filesystem and the move is checked; a failed
preservation aborts the operation. Ignoring an error on a user-data path is
forbidden. Downloaded models and the llama.cpp runtime are not user data.

**A3. Saves flow one way, from the original to the copy.** See
[`docs/saves.md`](docs/saves.md).

**A4. The translation cache is permanent user data.** Its format changes only
through a versioned, tested migration that keeps a backup. It is written
atomically with a lock. A cache that cannot be read is preserved and reported,
never overwritten.

**A5. Game data stays byte-faithful.** `serde_json` keeps `preserve_order` and
`arbitrary_precision`. Never re-serialize a game data file through a plain
`serde_json::Value` path. Re-injecting a translation changes zero bytes.

**A6. Translations never change what the game does.** A string is written only
where its role is proven (engine data read as content, or a literal handed to a
proven display sink). When two rules disagree, the one that refuses to write
wins. Rewritten scripts must still parse. Keys, identifiers, file names and
plugin-command names are never translated. RPGT never installs
user-supplied JavaScript into a game.

**A7. Model output is untrusted input.** An answer is validated as a string to
display, nothing more. It can never add fields, change code structure or escape
a JavaScript string literal.

**A8. The runtime backstop only changes what is drawn.** It never alters game
data, variables or any state the game's logic reads back.

## B. Language agnosticism

**B1. No assumption about any language or script.** Text detection uses
Unicode properties. No hard-coded character ranges for one language, no
"non-ASCII means source text" shortcut, no default source language.

**B2. Completeness is decided by language, not by script.** "Did it translate?"
uses language identification of the output, so it works when source and target
share a script.

**B3. Placeholders may move; they may not change.** Each `%N` and argument code
(`\N[n]`, `\V[n]`, `\I[n]`, …) appears as many times as in the source; paired
codes stay paired; nothing is invented or dropped.

**B4. Language behaviour lives in data**, not in `if lang == …` branches.

**B5. The tested set is the support boundary.** Japanese, Chinese (Simplified
and Traditional), Korean, English, Spanish, Portuguese (Brazil), French,
German, Russian, Vietnamese, Indonesian and Thai. Changes to extraction,
checking, prompting, wrapping or fonts pass the language-matrix tests.

## C. Coverage

**C1. A gap is a bug.** Player-facing text left untranslated is a defect, never
a limitation. The only exception is text inside images.

**C2. Coverage is measured, not asserted.**

**C3. Coverage is never bought with safety.** A literal whose role is unknown
stays unwritten; runtime-built text is the backstop's job (A8).

## D. Correctness

**D1. No silent failures.** Every string ends translated, partial (marked),
refused with a reason, or failed with a reason. An ignored `Result` needs a
comment saying why it is safe.

**D2. Every on-disk format carries a version**, and readers accept or migrate
every older version.

**D3. Engine facts are cited**: name the engine function and version a rule was
verified against.

**D4. Engine-specific code lives in its engine module.**

**D5. Saving the config only writes keys the user set**, and keeps keys it does
not know.

## E. Local models

**E1. Curated catalogue only.** Managed models are pinned (URL with revision,
size, SHA-256, licence) and verified before first use. A user's own GGUF is
never downloaded or changed, must pass a load check, and is labelled by how far
RPGT has tested it. See [`docs/local-hosting.md`](docs/local-hosting.md).

**E1b. Detection, translation and checking are separate jobs.** The source
language is detected by the local language identifier; answers are checked by
independent checks, never by the model that produced them.

**E2. Every catalogue model has a prompt profile and benchmark evidence.** A
model or profile change needs a benchmark over the tested language set.

**E3. The managed server is local-only**: `127.0.0.1`, a random free port,
stopped when the job or app ends.

**E4. The GPU is used by default; the CPU always works.** A model this PC cannot
run is never downloaded. Every catalogue model fits in 16 GB of VRAM.

**E5. RPGT manages speed itself.** Batch size, parallelism, sampling and
time-outs are chosen and measured by RPGT, not exposed as settings. A
parallel setting is used only if it keeps accuracy within noise, and the
computer must stay usable.

## F. Platforms

**F1. OS-specific code lives in the `platform` module.**

**F2. Linux and Windows are both first-class.** macOS is not supported.

## G. Testing

**G1. The gate** is described [above](#the-test-gate).

**G2. Tests are hermetic.** They never touch the real data folder, never open a
window, start a real game or need a real model.

**G3. LLM paths are tested against a fake server.**

**G4. Never loosen a test to make it pass.**

**G5. No real game content in the repository** (convention 3 above).

**G6. Long suites run in the background**, with output redirected to a file.

**G7. Boot check.** Changes to extraction, injection, copying or a bundled game
plugin are checked on real games you own with the
[boot check](docs/boot-check.md); report the result without game text.

## H. Privacy and network

**H1. Network calls are a closed list:** the endpoint the user chose; probing
standard local AI ports on this machine; a network scan when the user presses
the button; downloads from pinned catalogue addresses, plus the pinned
Microsoft Visual C++ runtime redistributable on Windows for the managed
`llama-server`; the GUI start-up release check to `api.github.com` for
`Gauge/RPGT` (off when `check_for_updates` is false); and downloading the
release archive and `SHA256SUMS` from GitHub release hosts only when the user
presses Install. Nothing else: no telemetry upload.

**H2. Telemetry is local.** It is written under `<app dir>/telemetry/` and never
uploaded. Game text and model answers are logged only when the user turns on
request logging. Activity history stays on this computer.

**H3. Secrets stay secret.** API keys are never logged and live in the OS
keychain.

**H4. Remote endpoints are visible.** The GUI shows when game text leaves this
machine.

## I. Process and style

**I1. GUI changes are agreed in an issue first**, with a sketch or screenshot
of the intended screen.

**I2. Every fact has one owning document**, updated in the same change:

| Fact | Owner |
|---|---|
| Purpose, priorities, scope, features, usage | `README.md` |
| From install to a shared translation | `docs/getting-started.md` |
| Contribution rules | `CONTRIBUTING.md` (this file) |
| Released versions | `CHANGELOG.md` |
| Config keys and defaults | `docs/configuration.md` |
| Translation file and translation modes | `docs/translation-file.md` |
| Cache format | `docs/cache-format.md` |
| Endpoint model choice and probing | `docs/model-selection.md` |
| Managed local models | `docs/local-hosting.md` |
| Model catalogue, ratings and prompt profiles | `docs/model-catalogue.md` |
| How a model is asked to translate | `docs/harness.md` |
| Saves | `docs/saves.md` |
| Script-command text | `docs/script-text.md` |
| Text overflow plugin | `docs/text-fit.md` |
| Screen monitor and coverage | `docs/observe.md` |
| Improve | `docs/improve.md` |
| Play while translating and Auto fix | `docs/live-translation.md` |

**I3. No hard-coded counts in documents** unless they are a dated measurement.

**I4. Code style.** `anyhow::Result` for errors; small, focused modules.
Comments explain *why*: the failure a line recovers from, or the measurement
that forced a decision.

**I5. Dependencies.** The app is Rust and must build with cargo alone on Linux
and Windows; nothing may require Python, Node or .NET to build or run it. The
app may start only the game, Proton/gamescope, Bubblewrap (the internal
`rpgt diagnose` tool on Linux), the managed `llama-server`, and the managed
`rpgt-ct2` sidecar. The `tools/` scripts are developer aids, not part of the
product.

**I6. Fixed product decisions.** Open an issue before proposing a change to
these:
- no `max_tokens` cap on translation requests, except the measured loop guards
  described in [`docs/harness.md`](docs/harness.md);
- external single-line retries use an 8,000-token limit when no smaller guard
  applies. If the server rejects it, retry without the limit and remember the
  rejection for that connection;
- no user-facing translation tuning (E5);
- every disabled control explains itself in a tooltip; a GUI test checks every
  `add_enabled(false, …)` site.

**I7. Scope.** The README's out-of-scope list is binding.
