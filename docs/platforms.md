# Platforms

Code entry points: `crates/core/src/platform.rs`, `crates/core/src/platform/linux.rs`, `crates/core/src/platform/windows.rs`, `crates/core/src/runner.rs`

RPGT launches a verified working copy. On Linux it prefers a native NW.js build and otherwise runs the Windows binary through Proton (optionally inside gamescope). On Windows it runs the Windows binary directly. NW.js uses an isolated browser profile ([Saves](saves.md)).

Because ext4, btrfs, and NTFS treat NFC and NFD Unicode names as distinct (e.g. `し` + `゛` vs `じ`), preparing a working copy adds hard-linked (or copied) aliases so assets under the web root are reachable in both forms (`data/`, `js/`, `save/`, and already-dual names excluded; originals untouched; count logged in Activity).

For windowed gamescope launches of MV/MZ games under Proton, RPGT sets `RPGMRT_GAMESCOPE_FILL=1` so the boot guard puts NW.js in full screen and removes the Wine title bar.

## Game display GPU

On Linux, configure **Settings → Playing → Game display GPU** or pass `rpgt launch --gpu <id|auto>` (find IDs with `rpgt hardware`; independent of the translation GPU).
- **Automatic** uses default desktop routing (preferring the display GPU for nested gamescope when all active displays share one adapter, or a Vulkan-capable iGPU for MV/MZ launched during a discrete-GPU translation if the discrete GPU has < 4 GiB and < 25% VRAM free).
- **Manual** sets PCI-based Mesa PRIME or NVIDIA PRIME, passes vendor/device IDs to gamescope, and sets DXVK's Vulkan UUID. On systems with identical NVIDIA cards, native GLX offload may still use the first NVIDIA screen.
  If a manually selected GPU fails startup with an unsupported WebGL error during Play, RPGT retries once on the default desktop GPU and notes it in Activity (boot checks report the error directly).

  References: [Mesa envvars](https://docs.mesa3d.org/envvars.html), [NVIDIA PRIME](https://download.nvidia.com/XFree86/Linux-x86_64/530.41.03/README/primerenderoffload.html), [gamescope](https://github.com/ValveSoftware/gamescope/blob/master/src/main.cpp), [DXVK](https://github.com/doitsujin/dxvk/blob/master/README.md#device-filter).
- **Windows:** Use Windows **Settings → System → Display → Graphics**; RPGT disables its game GPU control and shows that path.

## Choosing the game's executable

Play and Library share an executable finder that inspects ELF/PE headers in the game root and immediate subfolders without running files.
- **Engine match:** MV/MZ match bundled NW.js; VX Ace matches the Windows RGSS3 player (INI or imported DLL); Unity matches the `_Data` folder name.
- **Ranking:** Helpers and installers are skipped; an unambiguous root Windows launcher wins; otherwise candidates rank by engine evidence, title/folder match, and location (native NW.js ties use filename order; other ties error listing candidates). Non-executable native ELF binaries are marked executable in the working copy on Play.

## Linux launch and session

Linux discovers Proton in standard and Flatpak Steam installs (`~/.var/app/com.valvesoftware.Steam/…/Proton 10.0`), `steamapps/libraryfolders.vdf`, and `compatibilitytools.d` (newest stable first, then betas/Experimental; CLI accepts an explicit Proton path), passing the absolute executable path.

Gamescope matches nested and output dimensions using the largest connected display's preferred EDID timing (Windows uses the largest active display mode). See [Game boot diagnostics](boot-check.md) and [Configuration](configuration.md).

Linux Play reserves the working copy until cleanup completes. After the watched game executable exits (or on **Close game** / gamescope close), RPGT waits 2 s with only session helpers left (keeping the session open across launcher handoffs), shuts down exclusive Wine servers, sends TERM then force-stops survivors, and checks launch records for orphans on the next Play.

For native NW.js builds whose bundled `libnode.so` requests an executable `PT_GNU_STACK`, RPGT sets `glibc.rtld.execstack=2` on glibc ≥ 2.42; on glibc 2.41 it explains the incompatibility and falls back to `Game.exe` under Proton if present.

## Windows game session

Windows Play starts the game suspended in a new Job Object (no breakaway) so child processes and launcher handoffs stay tracked until the last process exits; **Close game** terminates the job. Headless/diagnostic runs end with RPGT. If Job Object attachment fails, RPGT watches the first process and logs a notice; games relaunched by an external storefront (`steam://`) sit outside the job.

## Steam games

For Unity games in a Steam library (without Steam DRM), RPGT passes `SteamAppId` and `SteamGameId` from `appmanifest` so Steam does not relaunch the untranslated original. This preserves playtime, achievements, Proton settings, and Steam Cloud saves.

RPGT backs up shared Steam Cloud saves before the first Play with the ID, omitting the ID if backup fails or the copy is stale (see [Unity saves](saves.md#unity-games)).

## The window and CLI launcher

RPGT renders with OpenGL (`glow`) or `wgpu`, falling back to the other on failure. Windows tries `wgpu` Direct3D 12 first (works on software WARP without a vendor GPU driver, where Microsoft Basic Display Adapter only exposes OpenGL 1.1); Linux tries OpenGL then Vulkan.

Override with `RPGMRT_RENDERER=glow` (or `wgpu`) and Windows `WGPU_BACKEND` (`dx12`, `vulkan`, `gl`). Startup failures show a Windows message box and print to stderr.

Window geometry is saved by `eframe` in `data/app.ron` inside the data folder (unversioned; delete to reset).

On Windows, `rpgt.exe` is a GUI binary (so PowerShell calls like `$out = & rpgt.exe library` would return immediately without output). The release ZIP therefore ships `rpgt.com` (preferred by `PATHEXT`, which lists `.COM` before `.EXE`) so typing `rpgt` in cmd or PowerShell waits and returns exit codes.

## Data folder, copies, and hardware

Data folder: `~/.rpg-translator` (Linux) or `%LOCALAPPDATA%\RPGMrt` (Windows), overridable via `RPGMRT_HOME`.

Working copies use reflinks (Linux) or block clones (Windows); thin copies (default for MV, MZ, Unity) hard-link read-only assets on the same volume and plain-copy the rest. Windows uses extended paths, rejects case/trailing-dot/space collisions, and checks for open file handles before editing or rebuilding.

Windows detects GPUs via DXGI, CUDA via `nvcuda.dll`, and Vulkan via `vulkan-1.dll` (`rpgt hardware`; see [Hardware detection](local-hosting.md#translation-hardware-and-detection)). Managed `llama-server.exe` installs deploy Microsoft's Visual C++ DLLs app-locally ([details](local-hosting.md#downloads-and-pinned-runtimes)) and rebuild from cached archives if antivirus removes the executable.

## System check

Runs at startup, on **Check again** (**Settings → System check**), and via `rpgt system-check` (local lookups only; offline [install guide](install-guide.md) embedded in binary):

| Item | Platform | Missing impact | Popup |
|---|---|---|---|
| Proton | Linux | Cannot play Windows builds (Translate still works). | Yes |
| `gamescope` on `PATH` | Linux | Optional; Gamescope toggle disabled, falls back to normal window. | No |
| Visual C++ runtime (`vcruntime140.dll`, `vcruntime140_1.dll`, `msvcp140.dll`) | Windows | OK if System32 or all managed installs have them, or before first install; missing blocks Self Host (`STATUS_DLL_NOT_FOUND`). | Yes |
| GPU driver (CUDA/Vulkan) | Windows | Report only; Self Host uses CPU. | No |
| Free space < 5 GB in data folder | Both | Model downloads and working copies may fail. | Yes |

The popup shows once per distinct missing set (tracked in `system_check_seen`, cleared when all pass, shown after the first-run wizard).

## Verification

- **Native gate:** `tools/gate.sh full` (CI runs both Linux and Windows).
- **Windows cross-gate on Linux** (requires Wine + MinGW-w64):
  ```sh
  rustup target add x86_64-pc-windows-gnu
  tools/windows-gate.sh
  ```
  Runs Clippy and the Windows test suite in `target/wine-prefix` (4 threads), verifying Wine's `nsiproxy` driver is running for Windows TCP listener tests and stopping the prefix server on exit. If the Wine prefix lacks `node.exe`, run `tools/windows-gate.sh -- --skip text_fit_runtime_fixtures`.
- **Clean-system check (Linux, podman):** `tools/clean-system-check.sh` verifies missing-dependency reporting and Flatpak Steam Proton discovery in `fedora-minimal:latest`.
- **Windows 11 VM smoke checks** ([`tools/windows-vm/README.md`](../tools/windows-vm/README.md)): verify D3D12 WARP window, first-run wizard/System check, Job Object session tracking (launcher stubs, **Close game**), executable selection, live table/Auto fix, long paths/Unicode aliases, and `rpgt.com`.
  Also verify Visual C++ app-local DLL deployment on a clean system without `vcruntime140*.dll` in System32 (optionally run `RPGMRT_VC_PAYLOAD=<vsix> cargo test -- --ignored real_vc_runtime`).
