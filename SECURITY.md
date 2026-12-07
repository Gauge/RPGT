# Security policy

## Reporting a vulnerability

Please report security problems **privately**, not in a public issue.

Use GitHub's private vulnerability reporting: open the repository's
**Security** tab and choose **Report a vulnerability**
(<https://github.com/Gauge/RPGT/security/advisories/new>). Only the
maintainers can see the report. Include:

- the RPGT version (`rpgt --version`) and your operating system;
- what an attacker can do, and what they need first (a crafted game folder,
  a malicious model server, a crafted translation file, local access, …);
- steps or a minimal synthetic reproduction. **Do not attach commercial game
  files or game text**; a small synthetic game folder is enough.

We aim to acknowledge a report within a week, and to agree a disclosure date
with you once a fix is ready. Please give us a reasonable time to ship a fix
before disclosing publicly.

## Supported versions

Only the latest release receives security fixes.

## What RPGT touches

These are the parts of the system RPGT can reach, and the best places to
look for problems:

- **API keys.** Keys for translation services are stored in the operating
  system's keychain (Secret Service on Linux, Credential Manager on Windows)
  and are never written to `config.json` or to logs.
- **Network.** RPGT only connects to:
  - the translator you chose;
  - standard local AI ports on this computer;
  - a private-network scan when you press **Scan network**;
  - pinned download addresses for catalogue models (`huggingface.co`), the
    `llama.cpp` server (`github.com`) and, on Windows, Microsoft's Visual C++
    runtime files (`download.visualstudio.microsoft.com`). Pinned downloads
    follow HTTPS redirects only to the starting host or its listed file hosts:
    `huggingface.co` to `*.cdn.hf.co`, `*.xethub.hf.co`, `cdn-lfs.hf.co`,
    `cdn-lfs-us-1.hf.co`, and `cdn-lfs-eu-1.hf.co`; `github.com` to
    `objects.githubusercontent.com` and `release-assets.githubusercontent.com`;
  - for Unity games, pinned and hash-checked tools from `github.com` and
    `builds.bepinex.dev`, Unity's IL2CPP base libraries from `unity.bepinex.dev`
    when **Unity IL2CPP games** is enabled, and a pinned byte range of the Unity
    Windows Editor installer from `download.unity3d.com` for Mono runtime
    libraries on stripped releases;
  - one start-up release check from the GUI to `api.github.com` for `Gauge/RPGT`
    (`releases/latest`), which follows no redirects and can be turned off with
    **Check for updates at start-up** (`check_for_updates` in `config.json`) for
    zero update requests (the CLI never checks);
  - GitHub release hosts (`github.com/Gauge/RPGT/releases/download/`,
    `objects.githubusercontent.com`, `release-assets.githubusercontent.com`) to
    download the release archive and its `SHA256SUMS` only when you press
    **Install**.
  There are no telemetry uploads. The managed `llama.cpp` server binds to
  `127.0.0.1` on a random port, and Unity's in-game translation server binds to
  `127.0.0.1` with a fresh token per session.
- **Model output is untrusted.** Answers from any model are validated as plain
  display strings before they are written into a game's working copy. A
  model answer that could change game code or data structure is a bug.
- **Translation files** from other people are untrusted input, parsed and
  validated before use.
- **Running games.** RPGT runs game executables you chose (natively, or
  through Proton on Linux), from a working copy in its data folder. Games run
  with your user's permissions; RPGT does not sandbox normal play. In the
  original game's folder it writes only its
  [translation file](docs/translation-file.md).
- **Diagnostics.** The internal `rpgt diagnose` command plays a disposable copy
  of the game. On Linux it runs inside Bubblewrap with private network, mount,
  PID and IPC namespaces and a read-only view of the host. A way for a game to
  escape that sandbox, or to reach the network from it, is a security bug. On
  Windows the disposable copy runs in a normal window without that isolation.

Out of scope: problems in the games themselves, in Proton, Wine, NW.js or
llama.cpp (please report those upstream), and behaviour that needs an
attacker to already control your user account.
