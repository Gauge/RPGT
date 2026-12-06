# Managed local models

The managed path runs on Linux x64 and Windows x64 with the embedded model
catalogue and a pinned llama.cpp build. Windows is not yet verified on real
hardware.

The model catalogue, its policy, the ratings and the prompt profiles are in
[The model catalogue](model-catalogue.md).

## Use a managed model

In first-run setup, **Download a model for this PC** selects the recommended
model and starts the download after any required licence confirmation. In
**Translator → Self Host**, choose the source and target languages,
download the model marked **best for this pair** and click **Use**. Until a
model is ready and downloaded, the game page shows **Configure** in place of
**Translate** to open the **Translator** tab. You can cancel a download and
resume it from its row.
Verified models live in `models/` under the RPGT data directory.
For which model suits which hardware, see
[Getting started](getting-started.md#3-pick-a-model-for-your-hardware).

The filter starts from the library's most common known source and the
configured target. If the library has no known sources, it uses the explicitly
configured source or waits for a selection. The table shows each model's rating for the
pair, size, speed on this PC and, for measured pairs, its quality score. Hover over the rating for chrF2,
acceptance, completeness and code integrity. A CPU fit is marked when the model needs to fall back
to system memory. A model that fits neither is blocked in the picker and
the download manager.

Select a game, press **Translate**, and use **Play** when injection
finishes. The first managed run prepares the pinned runtime and starts it
on a loopback port. The source language is detected and remembered per game. If
it cannot be detected, the picker shows **Choose…** so you can pick the source
yourself when using a translation-only model such as Hy-MT3 or Index-Translate. The GUI keeps
the server for the next run and stops it when the
translator or GPU setting changes, or when the app exits. **In use** and the
status bar show the active translator and the last run’s speed.

On a terminal:

```sh
rpgt models --pair ja:en
rpgt models test index-translate-9b --pair ja:en
rpgt models download index-translate-9b
rpgt models use index-translate-9b
rpgt translate "/path/to/game"
```

The CLI stops its managed server at the end of the run. It shares the
[translator setting](configuration.md) with the GUI. Existing endpoint
settings stay active until you select a managed model. **Local** checks six
standard loopback ports.
**External** tests and saves a single OpenAI-compatible connection using the
existing API key storage. The [connection guide](model-selection.md) explains
pair-specific tests on Local and External connections.

## One model for everything

The model under **In use** does everything: **Translate**, its retries of
lines that failed, [Auto fix](live-translation.md#auto-fix), and the
editor's Improve and its judge (decided 2026-11-27). There is no separate
Improve model. 1.0.0 had one, and swapping between the two on an 8 GB laptop
cost about 20 seconds per swap; a leftover `improve_model` key in
`config.json` is ignored.

- **Lines Translate couldn't do** are asked again in the same run, and again
  on every later **Translate**, with the selected model. When some are still
  left, the game page reports *"Translated, N lines are still untranslated"*
  with **Translator settings** and **Open editor** buttons.
- **Switching** is allowed at any time, even while Translate runs: the batch
  in flight finishes, the old Self Host server stops, and the new model
  carries on with the remaining lines. See
  [Switching models](live-translation.md#switching-models).
- **Judging:** the editor's **Improve** (and `rpgt improve`) lets the selected
  model judge its own candidates when it can return a checked verdict. A
  translation-only model, or a connection without JSON schema support, fills
  in the first validated candidate without a judge check; it isn't saved until
  you press **Save**.

A slow choice is slow: on a PC without a GPU, a 9B model translates only a
few lines a minute, so check the speed shown before choosing a large model.

On a terminal, `rpgt models use <ID>` selects the model; `rpgt models
improve` only explains that there is no separate Improve model any more.

## Bring your own model

RPGT never downloads anything outside its catalogue, but **Self Host** also
runs a GGUF file you already have. Under the catalogue table, **Your models**
opens the system file picker so you can choose a `.gguf` file directly (when no
file picker is available, a path field is shown next to **Add GGUF file**).
On a terminal:

```sh
rpgt models inspect ~/Models/my-model.Q4_K_M.gguf   # read it, don't load it
rpgt models add ~/Models/my-model.Q4_K_M.gguf
rpgt models test user-0123456789abcdef --pair ja:en
rpgt models use user-0123456789abcdef
rpgt models remove user-0123456789abcdef            # the file stays on disk
```

### What happens when you add a file

1. RPGT reads the GGUF header: architecture, name, parameter count, tokenizer,
   chat template, and the template's thinking switch (`enable_thinking` or
   reasoning tags), if it has one. Files that aren't GGUF, or whose context is
   under 4,096 tokens, are refused.
2. It computes the file's SHA-256 and recognises it against the catalogue
   embedded in this release. Nothing is looked up online.
3. It checks the file fits this PC (the same memory rules as catalogue models),
   then starts the managed llama.cpp server with it on the selected device.
   The server must answer its health check within 90 seconds, and is then
   stopped. If the GPU can't load it, RPGT tries the CPU once and says so.
4. It remembers the file's path, size, hash and what it read in
   `<app dir>/user-models.json` (version 1). The file is never copied, moved
   or changed. If it later changes or disappears, RPGT refuses to run it and
   asks you to add it again.

### What the labels mean

| Label | When | Settings used |
|---|---|---|
| **RPGT-tested** | The file is byte-identical (same SHA-256) to a catalogue model. | That model's exact tested settings, prompt profile, ratings and speed reference. |
| **based on &lt;model&gt;, this file not tested** | The GGUF metadata matches a catalogue model: same architecture, same tokenizer (type, size and a hash of every token), parameter count within 5%, and its name. Usually another quantization or upload of that model. | That model's prompt profile and settings. Memory needs are sized from this file's own size. No ratings or speed estimate: they were measured on a different file. |
| **not tested by RPGT** | Anything else, including fine-tunes and base models of catalogue models. | The generic profile below. |

A "based on" or "not tested" model has not been measured by RPGT. It may
translate well, or it may miss lines, break control codes or answer in the
wrong language. RPGT's checks still apply to every line it saves, so a bad
model costs time and leaves lines untranslated rather than breaking a game,
but you should test it before relying on it.

The **generic profile** uses cautious settings for a model RPGT has not
measured: answers as a JSON array of strings, which keeps line breaks; no neighbouring
lines inside the request (the glossary and character names go in their own
block); the same short English instructions the small catalogue models use;
numbered `§N§` markers for control codes; thinking switched off through
whichever switch the chat template has; 8 lines per request with the usual
output caps and retries; and one request at a time. It is only used to
translate: source-language detection stays with RPGT's own language
identifier.

### Choosing and testing a model

- **Prefer a catalogue model** when one is rated Good for your pair: those are
  measured on real game lines.
- **Pick a model trained for translation or a strong instruction-tuned
  model** with an official GGUF. Very small general models (around 2B) often
  answer in the wrong language or drop lines.
- **Mind the size.** The file needs about its own size plus 2 GB of free GPU
  memory to run on the GPU; otherwise it runs on the CPU, much more slowly.
  Q4_K_M is usually the best balance; smaller quantizations lose accuracy.
- **Test it on your language pair** before translating a game: in the row's
  **⋯** menu, **Test on &lt;pair&gt;**, or `rpgt models test <id> --pair
  SOURCE:TARGET`. It translates RPGT's built-in test lines and reports the
  same rating, completeness, code integrity and speed the catalogue table
  shows. Treat **Poor** as a reason to choose another model.
- llama.cpp in this release is pinned (see below); a model architecture newer
  than that build fails the load check with llama.cpp's own message.

**Local** (Ollama, LM Studio and other servers on this PC) and **External**
connections are unchanged; see the [connection guide](model-selection.md).

## Speed on this PC

The table and CLI show one lines-per-minute value per model, such as
`380/min` measured or `~380/min` estimated. In the table, hover over the
speed meter to see how the value was obtained. Actual speed varies with line
length, retries and other programs competing for resources.

A completed managed run with accepted lines updates
`<app dir>/model-speeds.json` (version 1). The rate uses the Activity
summary's processed-line count and excludes scan, connection, preflight,
and injection. Cancelled and explicitly limited runs are skipped. Each
update gives a new run 25% weight and limits its input to half to twice
the previous rate. The rolling rate replaces the estimate for that
model, backend and physical GPU or CPU model.

How the estimate is made is in
[The model catalogue](model-catalogue.md#speed-estimates).

## Translation hardware

**Translation device** on the **Self Host** tab shows each supported GPU by name, dedicated memory, and
shared system memory for integrated graphics. PCI addresses distinguish
identical models. The app matches CUDA and Vulkan entries for the same board
and filters software rasterizers from the hardware list.

**Automatic (recommended)** is the default. A manual choice saves the GPU's
PCI and driver identity. The app looks it up again after a restart, so changes
to device numbering do not change the chosen GPU. If the GPU or its compute
backend is unavailable, RPGT uses Automatic for that run and records the
fallback in Activity. Older CPU-only settings continue to work.

The selected device drives model fit, slot sizing, and speed estimates. Small
GPUs stay selectable. If no model fits, the selector warns and models that fit
in system memory run on the CPU. During a managed translation the status bar,
Self Host, and Activity show the device and backend actually used.

Use `rpgt hardware` to find the ID. For a single managed run, pass
`--gpu <id|auto|cpu>` to `rpgt translate` or `rpgt models test`.
These overrides leave the saved choice in place. See [Platforms](platforms.md#game-display-gpu)
for the separate game GPU setting.

Splitting one model across multiple GPUs is a follow-up.

## Hardware detection

Run `cargo run -- hardware` to see RAM, the CPU model and features, each GPU
and its detected VRAM, available GPU backends, and the selected device. Linux
reads `/proc` and `/sys` and queries the installed CUDA and Vulkan drivers
directly. The report marks unavailable values as unknown and excludes
software Vulkan devices from GPU selection.

CUDA takes precedence when the driver supports the pinned build. Otherwise
the app tries Vulkan, which requires a Vulkan 1.2 device with a compute queue.
Within a backend, the app prefers discrete GPUs and then more VRAM. With no
usable GPU, the report explains the CPU fallback. Set `"cpu_only": true` in
`config.json` to select the CPU explicitly. GPU jobs can request a specific layer count
when the model will only partly fit in VRAM.

## Downloads

- Each download uses a pinned HTTPS URL, byte count and SHA-256. The manager
  checks disk space for the remaining bytes before opening the connection
  and reports progress for each asset. Cancelled and interrupted transfers
  retain a `.part` file. Resume requests the missing bytes with HTTP Range
  and checks the returned range. If the server sends the full file, the
  manager starts that transfer from byte zero.
- The manager checks size and SHA-256 before publishing a download by atomic
  rename. When a catalogue model passes full verification, it atomically writes
  a versioned verification receipt (`<file>.verified.json`, version 1) beside
  the file under `<app dir>/models/` recording the catalogue ID, pinned
  SHA-256, size, timestamps, and file identity. Later starts skip re-hashing
  only when that receipt is valid and still matches both the file and the
  catalogue's pinned SHA-256; any mismatch or unreadable receipt falls back to
  full verification. It deletes a file that fails verification and returns an
  error.
- Models live under `<app dir>/models/` and release archives and installed
  builds under `<app dir>/runtime/`. Managed model removal is limited to the
  named model, its partial file, and its verification receipt inside the
  managed models directory.
- Downloads follow the pinned URLs. The release catalogue ships with the app.

HTTPS downloads and HTTPS endpoints work on x64 CPUs without AVX2. Rustls uses
ring, which detects CPU features at runtime and selects the available
implementation. To check compilation against baseline x86-64 on a Linux x64
build host, run `RUSTFLAGS="-C target-cpu=x86-64" cargo build --locked`.

### Pinned llama.cpp release

The managed runtime uses [llama.cpp b12627](https://github.com/ggml-org/llama.cpp/releases/tag/b12627).
[`crates/core/src/runtime/release.rs`](../crates/core/src/runtime/release.rs) records the exact asset
names, compressed byte counts and SHA-256 digests for Linux and Windows x64.

| Platform | CPU | Vulkan | CUDA |
|---|---|---|---|
| Linux x64 | Ubuntu x64 | Ubuntu Vulkan x64 | Ubuntu CUDA 12.8 x64 plus its CUDA runtime archive |
| Windows x64 | Windows CPU x64 | Windows Vulkan x64 | Windows CUDA 12.4 x64 plus its CUDA runtime archive |

Linux extraction happens in a private staging directory. The installer
accepts the pinned archives' flat layout and verifies that shared-library
symlinks resolve to files within the build before it publishes the directory.

### Visual C++ runtime

Every pinned b12627 Windows ZIP (CPU, CUDA 12.4, Vulkan) imports
`VCRUNTIME140.dll`, `VCRUNTIME140_1.dll` and `MSVCP140.dll` without bundling
them (`objdump -p` on the CPU and Vulkan ZIPs, 2026-11-26; all three were
checked). The Windows managed install therefore puts these three DLLs beside
`llama-server.exe` (app-local deployment), so Self Host does not depend on
the user having installed the Visual C++ Redistributable.

- **Source.** Microsoft's own redistributable payload,
  `Microsoft.VC.14.44.17.14.CRT.Redist.X64.base.vsix` (Visual C++ 14.44,
  Visual Studio 17.14), from the release channel manifest that the Visual
  Studio installer uses. The URL on `download.visualstudio.microsoft.com` is
  content-addressed by its SHA-256. `release.rs` pins the URL, byte count
  (3 224 191) and SHA-256 like the llama.cpp ZIPs, and also pins each DLL's
  own SHA-256. Only `VC/Redist/MSVC/14.44.35112/x64/Microsoft.VC143.CRT/` is
  read; `debug_nonredist` is never touched.
- **When.** The payload is downloaded and checked with the llama.cpp archives
  at managed-install time, which already downloads, and is cached under
  `<app dir>/runtime/` like them. There is no other network use (H1: a
  pinned download). An install made before this version, whose
  `install.json` lacks `vc_runtime_sha256`, is rebuilt from the cached
  archives on next use.
- **Fallback.** If Windows still can't load the runtime (the server exits
  with `STATUS_DLL_NOT_FOUND`), Self Host says so and points to the install
  guide's [Visual C++ runtime](install-guide.md#visual-c-runtime) section,
  and the system check's Visual C++ item reports it missing when an install
  lacks its copy and System32 lacks the DLLs.

Microsoft's terms allow placing the unmodified DLLs beside the server. Windows
Update can't patch them there, so RPGT updates them by moving its pin
([licence check, 2026-11-26](records-2026-11.md#visual-c-runtime-licence)).

## Server lifecycle

- The job owns a server handle. The supervisor starts `llama-server` on
  **127.0.0.1 at a randomly assigned port**, checks that the child owns the
  listener, and waits for a successful `/health` before returning the
  endpoint. It passes the model, context size, GPU layer count and server
  slot count explicitly. CUDA selection names the exposed device so a
  missing CUDA backend fails startup with a diagnostic. A run whose hardware
  placement selects the CPU reports it as such.
- The managed launcher caps the prompt cache at 256 MiB (`--cache-ram 256`).
  Translation uses independent scene batches. See [the harness](harness.md)
  for speaker metadata and [Characters and pronouns](characters.md) for the
  optional first-run model pass. With the pinned server's default
  8,192 MiB prompt cache, a November 2026 trial with a 0.8B model reached
  8,929 MiB peak RSS. Catalogue RAM thresholds use the 256 MiB setting.
- The supervisor restarts a crashed server up to twice per job by default.
  After the first successful start the endpoint stays at the same port.
  A replacement process has to pass the health check before the manager
  reports it ready.
- **Stop** during startup closes the server if it is still loading. A ready
  server remains available to the session for the next job.
- Dropping the handle stops and reaps the process. On Linux the child also
  receives a termination signal if its supervisor dies. Starting another
  job checks the versioned PID record against its Linux boot ID and process
  start time before signalling a leftover process via its PID file descriptor.
  A lock prevents concurrent jobs from taking ownership of the same runtime.
- The log is `<app dir>/runtime/llama-server.log`. A model profile can record
  the CUDA slot counts that improved speed with accuracy within the
  one-slot run-to-run range. When the catalogue also records the model's
  one-slot GPU footprint (`one_slot_vram_mib`), RPGT reads free GPU and system
  memory before starting, subtracts the one-slot footprint and a 256 MiB
  safety margin, picks the largest validated slot count that fits both, and
  starts once at that width. If that start fails or free VRAM after loading is
  below the reserve, it falls back to one slot. Models without a recorded
  one-slot footprint (such as user-added files) keep the two-step start: load
  one slot, measure free GPU and system memory, and restart at the largest
  validated slot count that fits. In both paths RPGT keeps 2 GiB of VRAM free
  (512 MiB when the game is known to render on another GPU) and budgets the
  measured KV cost of each extra slot.
  The host RAM budget is a fixed 4 GiB for the OS and the game plus the
  profile's `concurrency.host_ram_mib_per_slot` for each slot beyond the first.
  Profiles without a measurement budget 256 MiB per extra slot. With unknown
  headroom, CPU or partial offload, or no validated parallel setting, the server
  uses one slot. Each slot receives the full context budget in the model profile.
- Dispatch starts one batch at a time and increases towards the allocated
  slot count while completed lines per minute improve. It pulls back on
  failures or falling throughput. Two consecutive between-batch samples
  below the current width's RAM reserve cause the supervisor to restart at
  one slot on the same port. A recovered or unavailable RAM sample clears
  the signal. Low free VRAM or a multi-slot server failure still triggers
  the one-slot fallback. A new server sizes its slots again. When RAM reduces
  the usable slot count, Activity and the run summary show the limit and the
  free memory reading. See
  [`CONTRIBUTING.md`](../CONTRIBUTING.md) for the governing rule.
- The server log records startup arguments and time to health. The run summary
  in the terminal and Activity reports lines processed, time including
  injection, peak concurrency, lines per minute, connection time, preflight, token counts, and recovery
  requests. The local API ledger includes prompt cache hits and evaluation
  times when the endpoint supplies those counters.
