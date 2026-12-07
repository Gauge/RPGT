# Managed local models

Code entry points: `crates/core/src/runtime/server.rs`, `crates/core/src/runtime/download.rs`, `crates/core/src/runtime/user_model.rs`, `crates/core/src/runtime/release.rs`

Self Host runs on Linux x64 and Windows x64 using the embedded model catalogue and a pinned `llama.cpp` build. For catalogue policy, ratings, and prompt profiles, see [The model catalogue](model-catalogue.md).

## Use a managed model

In first-run setup, **Download a model for this PC** selects and downloads the recommended model (after any required licence confirmation). In **Translator → Self Host**, pick the source and target languages, download a model marked **best for this pair**, and click **Use**.

Until a model is ready, the game page shows **Configure** instead of **Translate**. Downloads can be cancelled and resumed; verified models live under `<app dir>/models/`. For hardware recommendations, see [Getting started](getting-started.md#3-pick-a-model-for-your-hardware).

The language filter defaults to the library's most common known source and your configured target. The table shows each model's pair rating (hover for chrF2, acceptance, completeness, and code integrity), size, local speed, and quality score. Models needing CPU fallback are marked; models that fit neither GPU nor RAM are blocked in both the picker and download manager.

Select a game, press **Translate**, then **Play**. The first run prepares the pinned runtime and starts it on a loopback port. Source language is detected and remembered per game (or pickable via **Choose…** when using a translation-only model).

The GUI keeps the server warm until the translator or GPU setting changes or the app exits; **In use** and the status bar show the active model and last speed.

On the command line:

```sh
rpgt models --pair ja:en
rpgt models test index-translate-9b --pair ja:en
rpgt models download index-translate-9b
rpgt models use index-translate-9b
rpgt translate "/path/to/game"
```

The CLI stops its server when finished and shares the [translator setting](configuration.md) with the GUI. **Local** probes six standard loopback ports; **External** saves an OpenAI-compatible endpoint with keychain API key storage (see [connection guide](model-selection.md)).

## One model for everything

The active model under **In use** handles **Translate**, retries of failed lines, [Auto fix](live-translation.md#auto-fix), and the editor's **Improve** and judge (any legacy `improve_model` key in `config.json` is ignored).
- Untranslated lines are retried on each **Translate**; remaining misses show *"Translated, N lines are still untranslated"* with **Translator settings** and **Open editor** buttons.
- You can switch models mid-run ([Switching models](live-translation.md#switching-models)).
- In **Improve** (and `rpgt improve`), the active model judges its own candidates if it supports schema-constrained output; translation-only models or endpoints without JSON schema fill the first validated candidate without judging (never saved until you press **Save**).
- On the CLI, `rpgt models use <ID>` selects the model (`rpgt models improve` explains there is no separate Improve model).

## Bring your own model

Self Host can also run a local `.gguf` file without downloading anything outside the catalogue. Under the catalogue table, **Your models** opens the file picker (or a path input beside **Add GGUF file**). On the CLI:

```sh
rpgt models inspect ~/Models/my-model.Q4_K_M.gguf   # read header only
rpgt models add ~/Models/my-model.Q4_K_M.gguf
rpgt models test user-0123456789abcdef --pair ja:en
rpgt models use user-0123456789abcdef
rpgt models remove user-0123456789abcdef            # keeps file on disk
```

**When you add a file:**
1. RPGT reads the GGUF header (architecture, name, parameter count, tokenizer, chat template, and thinking switch such as `enable_thinking` or reasoning tags) and rejects non-GGUF files or context < 4,096 tokens.
2. It hashes (SHA-256) and checks the file against the embedded catalogue locally.
3. It checks hardware fit, starts `llama-server` on the selected device (90 s health timeout, with one CPU fallback if GPU load fails), and stops it.
4. It records the path, size, hash, and metadata in `<app dir>/user-models.json` (`v: 1`) without copying or modifying the file. If the file changes or disappears later, RPGT refuses to run it until re-added.

| Label | When | Settings used |
|---|---|---|
| **RPGT-tested** | Exact SHA-256 match to a catalogue model. | That model's tested profile, ratings, and speed reference. |
| **based on &lt;model&gt;, this file not tested** | Same architecture, tokenizer, parameter count (±5%), and name as a catalogue model (e.g. another quantization). | That model's prompt profile; memory sized from this file; no ratings or speed estimate. |
| **not tested by RPGT** | Anything else. | Generic cautious profile: JSON array output, short English prompt, `§N§` markers, thinking off, 8 lines/batch, 1 concurrent request, glossary/names block only, translation-only (language ID stays local). |

**Tips:** Prefer a **Good** catalogue model when available; otherwise pick a translation or strong instruction model (Q4_K_M is a good balance; allow file size + ~2 GB free VRAM for GPU offload) and run **Test on &lt;pair&gt;** (`rpgt models test <id> --pair SOURCE:TARGET`) first. Models newer than the pinned `llama.cpp` fail the load check with `llama.cpp`'s error.

## Speed on this PC

The table and CLI show `380/min` (measured) or `~380/min` (estimated); hover the speed meter for details. Completed managed runs update `<app dir>/model-speeds.json` (`v: 1`) using a 25%-weighted rolling rate (clamped to 0.5×–2× the previous rate, excluding scan/preflight/injection/cancelled/limited runs). See [Speed estimates](model-catalogue.md#speed-estimates).

## Translation hardware and detection

**Translation device** (Self Host tab) lists supported GPUs with dedicated/shared memory and PCI addresses (filtering software rasterizers and matching CUDA/Vulkan on the same board). Linux reads `/proc` and `/sys` and queries installed CUDA and Vulkan drivers directly.

**Automatic (recommended)** prefers CUDA over Vulkan (1.2+ with compute queue), discrete over integrated, and more VRAM, falling back to CPU when no GPU fits. A manual choice pins the GPU by PCI/driver identity (falling back to Automatic if unavailable). Set `"cpu_only": true` in `config.json` to force CPU.

Run `rpgt hardware` (or `cargo run -- hardware`) to inspect RAM, CPU, GPUs, and IDs. Override per run with `--gpu <id|auto|cpu>` on `rpgt translate` or `rpgt models test`. For the separate game display GPU setting, see [Platforms](platforms.md#game-display-gpu).

## Downloads and pinned runtimes

- Downloads use pinned HTTPS URLs, byte counts, and SHA-256, checking free disk space first, resuming `.part` files via HTTP Range, and publishing atomically after verification.
- Verified catalogue models write `<file>.verified.json` (`v: 1`) under `<app dir>/models/` to skip re-hashing while file identity and catalogue pin match; failed verifications are deleted. Runtime archives live in `<app dir>/runtime/`.
- HTTPS works on non-AVX2 x64 CPUs via `rustls` + `ring` runtime dispatch (`RUSTFLAGS="-C target-cpu=x86-64" cargo build --locked` tests baseline x86-64 builds).

**Pinned `llama.cpp` release:** [b12627](https://github.com/ggml-org/llama.cpp/releases/tag/b12627) (exact asset names, sizes, and SHA-256 in [`crates/core/src/runtime/release.rs`](../crates/core/src/runtime/release.rs)):

| Platform | CPU | Vulkan | CUDA |
|---|---|---|---|
| Linux x64 | Ubuntu x64 | Ubuntu Vulkan x64 | Ubuntu CUDA 12.8 x64 + CUDA runtime |
| Windows x64 | Windows CPU x64 | Windows Vulkan x64 | Windows CUDA 12.4 x64 + CUDA runtime |

Linux extraction stages privately and verifies shared-library symlinks stay inside the build directory.

**Visual C++ runtime (Windows):** The b12627 Windows builds import `VCRUNTIME140.dll`, `VCRUNTIME140_1.dll`, and `MSVCP140.dll`. RPGT deploys these three DLLs app-locally beside `llama-server.exe` from Microsoft's pinned VSIX (`Microsoft.VC.14.44.17.14.CRT.Redist.X64.base.vsix` on `download.visualstudio.microsoft.com`, pinned in `release.rs`).

Only `VC/Redist/MSVC/14.44.35112/x64/Microsoft.VC143.CRT/` is read (`debug_nonredist` is never touched), downloaded alongside `llama.cpp` and cached in `<app dir>/runtime/`. Older installs lacking `vc_runtime_sha256` in `install.json` rebuild from cache.

If Windows still fails with `STATUS_DLL_NOT_FOUND`, Self Host and System check point to [Visual C++ runtime](install-guide.md#visual-c-runtime). Microsoft's licence permits unmodified app-local deployment; RPGT updates them by advancing its pin.

## Server lifecycle

- Starts `llama-server` on `127.0.0.1` with a random port, verifies child ownership and `/health`, passes model/context/GPU layers/slots explicitly, and caps prompt cache at `--cache-ram 256` (256 MiB).
- Restarts a crashed server up to twice per job on the same port. **Stop** during startup cancels loading; a ready server stays warm for the GUI session. Dropping the handle terminates and reaps the child; Linux tracks PIDs with boot ID and start time to reap orphans under a runtime lock. Log: `<app dir>/runtime/llama-server.log`.
- **Slot sizing:** For profiles with validated CUDA slot counts and `one_slot_vram_mib`, RPGT checks free VRAM/RAM, subtracts one-slot VRAM + 256 MiB margin, and starts at the largest fitting validated slot count.
  It keeps 2 GiB VRAM free (512 MiB if the game uses another GPU) plus 4 GiB host RAM and `concurrency.host_ram_mib_per_slot` per extra slot (default 256 MiB). Models without `one_slot_vram_mib` (e.g. user GGUFs) probe at 1 slot then restart wider if headroom allows; CPU, partial offload, unknown headroom, or low post-load VRAM fall back to 1 slot.
- **Dynamic dispatch:** Starts at 1 batch and ramps toward allocated slots while lines/min improve, backing off on failures or slowdowns. Two consecutive low-RAM samples, low VRAM, or multi-slot failure restart the server at 1 slot on the same port and report the limit in Activity and the run summary.
