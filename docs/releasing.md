# Build and check a release

Run `tools/release.sh` from a checkout on Linux x86-64. The script uses
the locked Cargo dependencies. Cargo runs offline, but the first run fetches the
pinned CTranslate2 and SentencePiece sources with git. Install the Rust targets
`x86_64-unknown-linux-gnu` and `x86_64-pc-windows-gnu`, and populate the
Cargo cache for both targets first. The packaging tools are
Bash, awk, jq, diff, flock, tar, gzip, zip, unzip, curl and the standard GNU core utilities. Install
git, CMake, Ninja, a native C and C++ toolchain, the MinGW-w64 x86-64 C and
C++ compilers and binutils for the GNU Windows target, and the pinned .NET SDK
10.0.404 (`dotnet` on `PATH`; see [`tools/release/Containerfile`](../tools/release/Containerfile)).
Run `unity/RPGTTranslate/build.sh fetch` once with network access to populate
`target/unity/deps` before running `tools/release.sh`; `tools/release.sh` then
runs `unity/RPGTTranslate/build.sh` offline to test and build `RPGTTranslate.dll`
and stops if a plugin test fails. The Windows build uses MinGW's `windres` to embed the
icon. Set `RPGMRT_WINDRES` to override the executable name.

Use a Linux build host or target linker and sysroot with the oldest glibc
version you plan to support. Inspect the archive's binary with
`objdump -T rpgt` to determine its required glibc symbol versions.

The script writes these files under `target/release-artifacts/`:

| File | Contents |
| --- | --- |
| `rpgt-<version>-linux-x86_64.tar.gz` | Release-profile binary, the `rpgt-ct2` CPU engine, the `RPGTTranslate.dll` Unity plugin, README, install guide, MIT license, third-party notices, desktop entry and icons |
| `rpgt-<version>-windows-x86_64.zip` | Release-profile Windows executable `rpgt.exe` with embedded icon, the `rpgt.com` console launcher, the `rpgt-ct2.exe` CPU engine, the `RPGTTranslate.dll` Unity plugin, README, install guide, MIT license and third-party notices |
| `rpgt-<version>-SHA256SUMS` | SHA-256 digest of each archive |

The archives use the version from `Cargo.toml`. The command `rpgt --version`
and the GUI status bar add the short Git commit hash when building in a Git
checkout. Build from the commit you intend to ship.

Each archive's `THIRD-PARTY-LICENSES` lists the target's normal dependencies
from offline Cargo metadata, including local license texts where available.
It also covers the embedded fonts and other assets. Review the generated
notices for copyleft obligations before publishing.

## Release checks

Run the full gate, `tools/gate.sh full` (fmt, clippy and every test tier).
Replace `<version>` with the package version in the following
commands. Run from the checkout with Wine available.

```sh
version='<version>'
repo="$PWD"
artifacts="$repo/target/release-artifacts"
(cd "$artifacts" && sha256sum -c "rpgt-$version-SHA256SUMS")

scratch=$(mktemp -d "$repo/target/release-smoke.XXXXXXXX")
mkdir "$scratch/home"
tar -xzf "$artifacts/rpgt-$version-linux-x86_64.tar.gz" -C "$scratch"
linux="$scratch/rpgt-$version-linux-x86_64/rpgt"
RPGMRT_HOME="$scratch/home" "$linux" --version
RPGMRT_HOME="$scratch/home" "$linux" hardware
RPGMRT_HOME="$scratch/home" "$linux" models

unzip -q "$artifacts/rpgt-$version-windows-x86_64.zip" -d "$scratch"
WINEPREFIX="$repo/target/wine-prefix" WINEDLLOVERRIDES='mscoree,mshtml,winemenubuilder.exe=' \
    WINEDEBUG=-all wine "$scratch/rpgt-$version-windows-x86_64/rpgt.com" --version
rm -rf -- "$scratch"
```

`rpgt.com` is the console launcher; it runs `rpgt.exe` beside it, so the
Windows command checks both. Check that both version commands name the intended commit and that the Linux
commands can enumerate hardware and the embedded model catalogue. Use
[`tools/windows-gate.sh`](../tools/windows-gate.sh) for the broader Windows test
suite and Wine prefix setup.

## Publishing to the public repo

The public repository, `https://github.com/Gauge/RPGT`, is published from
release tags of this repository. It has its own history: each release is one
commit of the exported tree, never a push of this repository's history.

1. **Export the tag.** From a checkout of this repository:

   ```sh
   tools/export-public.sh vX.Y.Z ../rpgt-public-vX.Y.Z
   ```

   The script runs `git archive` on the tag, removes every path listed in the
   tag's `tools/public-exclude.txt`, and removes the export's own private
   inputs (`tools/public-exclude.txt`, `tools/public-guard.txt`) and
   `.git-blame-ignore-revs`. It then scans the tree and exits with status 1
   if it finds a task id, owner phrasing, a private term from
   `tools/public-guard.txt`, a relative link that does not resolve (reported
   separately when it points at an excluded file), a mention of an excluded
   file, or a file over 20 MB. It prints the file count, the size, the
   excluded paths and each check's hit count; all hits are written next to
   the tree as `<dest-dir>.guard.txt`. Fix every hit in this repository,
   tag again, and re-export. Never edit the exported tree by hand.

2. **Commit the tree in a separate clone of the public repository.** Replace
   the clone's contents with the exported tree, keeping only its `.git`:

   ```sh
   git clone https://github.com/Gauge/RPGT.git ../rpgt-public
   cd ../rpgt-public
   git rm -rq --ignore-unmatch .
   cp -a ../rpgt-public-vX.Y.Z/. .
   git add -A
   git status --short   # review: only the expected changes
   git commit -m "RPGT X.Y.Z"
   git tag vX.Y.Z
   ```

   Keep the clone's existing public history and tags. Check that the
   clone builds and passes the gate before pushing. The exported tree has no
   Git metadata, so set `RPGMRT_BUILD_COMMIT` to the short commit the export
   printed when building from it outside the clone.

3. **Push** the branch and the tag: `git push origin main vX.Y.Z`.

4. **Create the release** with both packages and the checksums built by
   `tools/release.sh` from the same tag:

   ```sh
   artifacts=<private checkout>/target/release-artifacts
   gh release create vX.Y.Z --repo Gauge/RPGT --title "RPGT X.Y.Z" \
       --notes-file <release notes from CHANGELOG.md> \
       "$artifacts/rpgt-X.Y.Z-linux-x86_64.tar.gz" \
       "$artifacts/rpgt-X.Y.Z-windows-x86_64.zip" \
       "$artifacts/rpgt-X.Y.Z-SHA256SUMS"
   ```

   Verify the uploaded files against `SHA256SUMS` after the release is up.

5. **Check the download page**, <https://gauge.github.io/RPGT/>. The
   `Download page` workflow publishes `site/` again for each release and links
   the new packages. It requires both current-version `rpgt-` archives
   (`tools/site_release.py`). Check that the release is marked Latest, then
   verify that both links download the expected archives.

   The GUI's start-up update checker also reads GitHub's `releases/latest`
   endpoint for `Gauge/RPGT`, matches the platform archive
   (`rpgt-<version>-linux-x86_64.tar.gz` or `rpgt-<version>-windows-x86_64.zip`)
   and verifies it against `rpgt-<version>-SHA256SUMS`. Keep those asset names
   and the `SHA256SUMS` format stable. Draft and prerelease releases are always
   skipped and never offered by the GUI updater.
