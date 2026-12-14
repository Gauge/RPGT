#!/usr/bin/env bash
set -euo pipefail
cd -P "$(dirname "$0")/.."

linux=x86_64-unknown-linux-gnu
windows=x86_64-pc-windows-gnu
export LC_ALL=C
export CARGO_NET_OFFLINE=true
artifacts="$PWD/target/release-artifacts"
mkdir -p "$artifacts"
exec 9>"$PWD/target/release.lock"
flock 9
stage=$(mktemp -d "$PWD/target/.release.XXXXXXXX")
trap 'rm -rf -- "$stage"' EXIT

# Metadata includes packages for inactive optional features. Use the normal
# tree to select the packages the release actually resolves, then read their
# licenses and local source paths from metadata.
for target in "$linux" "$windows"; do
    cargo metadata --offline --locked --format-version 1 --filter-platform "$target" >"$stage/$target.json"
    cargo tree -p rpgt --offline --locked --target "$target" --edges normal --prefix none --format '{p}' |
        awk 'NR > 1 { print $1, $2 }' | sort -u >"$stage/$target.normal"
done

version=$(jq -er '.resolve.root as $root | .packages[] | select(.id == $root) | .version' "$stage/$linux.json")
target_dir=$(jq -er '.target_directory' "$stage/$linux.json")
prefix="rpgt-$version"

license_notice() {
    local target=$1 name ver license repository manifest explicit source dir path declared
    local -a texts
    printf 'RPGT third-party licenses for %s\n\n' "$target"
    printf 'Bundled fonts (SIL Open Font License 1.1)\n\n'
    cat assets/fonts/OFL.txt
    printf '\nRPGT app icon glyphs (SIL Open Font License 1.1, text above)\n\n'
    printf '  The あ and A in the RPGT icon (rpgt.svg, rpgt.ico, the hicolor PNGs\n'
    printf '  and the window icon) are outlines converted from Noto Sans CJK JP Black\n'
    printf '  (Noto Sans JP), (c) 2014-2021 Adobe, with Reserved Font Name Source.\n'
    printf '\nBundled RPGT assets covered by LICENSE\n\n'
    printf '  assets/RPGMrtBootGuard.js\n  assets/RPGMrtExplorer.js\n  assets/RPGMrtLoadTime.js\n  assets/RPGMrtObserve.js\n'
    printf '  assets/RPGMrtPlayer.js\n  assets/TranslatorTextFit.js\n'
    printf '  assets/rpgt.desktop\n  assets/rpgt.svg (icon artwork; glyphs as noted above)\n'
    printf '  assets/rpgt.ico and assets/icons/rpgt-*.png (from rpgt.svg)\n'
    printf '  catalogue/models.json, catalogue/prompt-profiles.json, catalogue/recognition.json and catalogue/recommendations.json (model metadata, prompt profiles, recognition and recommendations)\n'
    printf '  catalogue/gender-clues.json (character pronoun clues by source language)\n'

    printf '\nUnity serialized-file reader (adapted from unity-rs-core 0.6.3, MIT)\n\n'
    cat crates/unity/src/assets/format/LICENSE-MIT
    jq -cr --rawfile normal "$stage/$target.normal" '
      ($normal | split("\n") | map({key: ., value: true}) | from_entries) as $included
      | .packages | sort_by(.name, .version) | .[]
      | select($included[.name + " v" + .version])
      | [.name, .version, .license, .repository, .manifest_path, .license_file, .source]
      ' "$stage/$target.json" >"$stage/$target.crates"
    jq -r '.[0] + " v" + .[1]' "$stage/$target.crates" | sort -u |
        diff -u "$stage/$target.normal" - >&2
    while IFS= read -r row; do
        # US separates fields so Bash preserves empty values from Cargo.
        IFS=$'\x1f' read -r name ver license repository manifest explicit source < <(
            jq -r 'map(. // "-") | join("\u001f")' <<<"$row"
        )
        # Workspace crates are covered by the bundled RPGT license.
        [[ "$source" != "-" ]] || continue
        dir=${manifest%/*}
        if [[ "$name" == ferrous-opencc-compiler && "$repository" == "-" ]]; then
            # Its published .cargo_vcs_info.json identifies the compiler as a
            # subdirectory of the same Ferrous OpenCC repository and revision.
            repository=$(jq -er '.packages[] | select(.name == "ferrous-opencc") | .repository' \
                "$stage/$target.json")
        fi
        printf '\n%s %s\n  SPDX: %s\n  Repository: %s\n' "$name" "$ver" "$license" "$repository"
        texts=()
        for path in "$dir"/{LICENSE*,LICENCE*,COPYING*,NOTICE*,COPYRIGHT*,UNLICENSE*}; do
            if [[ -f "$path" ]]; then
                texts+=("$path")
            fi
        done
        if [[ "$explicit" != "-" ]]; then
            declared="$explicit"
            [[ "$declared" == /* ]] || declared="$dir/$declared"
            if [[ -f "$declared" && ! " ${texts[*]} " == *" $declared "* ]]; then
                texts+=("$declared")
            fi
        fi
        # egui compiles these fonts into the executable. Their license files
        # live alongside the fonts and have names unrelated to the crate's.
        if [[ "$name" == epaint_default_fonts ]]; then
            printf '  Bundled fonts: Hack, Noto Emoji, Ubuntu Light, emoji-icon-font\n'
            texts+=("$dir"/fonts/{Hack-Regular.txt,OFL.txt,UFL.txt,emoji-icon-font-mit-license.txt})
        fi
        for path in "${texts[@]}"; do
            printf '\n--- %s ---\n' "${path##*/}"
            cat -- "$path"
            printf '\n'
        done
        if (( ${#texts[@]} == 0 )); then
            printf '  License text unavailable in the local Cargo source.\n'
        fi
    done <"$stage/$target.crates"
}

linux_dir="$stage/$prefix-linux-x86_64"
windows_dir="$stage/$prefix-windows-x86_64"
mkdir "$linux_dir" "$windows_dir"
license_notice "$linux" >"$linux_dir/THIRD-PARTY-LICENSES"
license_notice "$windows" >"$windows_dir/THIRD-PARTY-LICENSES"

# The CPU translation engine ships beside the app. Model files are fetched
# separately by the model catalogue once the user accepts their licence.
tools/build-ct2.sh "$linux" "$linux_dir" "$linux_dir/THIRD-PARTY-LICENSES"
tools/build-ct2.sh "$windows" "$windows_dir" "$windows_dir/THIRD-PARTY-LICENSES"

# The Unity translator plugin ships beside the app on both platforms.
# Its tests run inside build.sh and stop the release if any check fails.
unity/RPGTTranslate/build.sh

cargo build --offline --locked --release --bin rpgt --target "$linux"
RPGMRT_WINDRES="${RPGMRT_WINDRES:-x86_64-w64-mingw32-windres}" \
    cargo build --offline --locked --release --bin rpgt --bin rpgt-console --target "$windows"

cp README.md LICENSE docs/install-guide.md "$linux_dir/"
cp README.md LICENSE docs/install-guide.md "$windows_dir/"
cp target/unity/RPGTTranslate.dll "$linux_dir/"
cp target/unity/RPGTTranslate.dll "$windows_dir/"
cp assets/rpgt.desktop assets/rpgt.svg "$linux_dir/"
# The icon theme layout, ready to copy into ~/.local/share/icons.
for size in 16 24 32 48 64 128 256; do
    install -Dm644 "assets/icons/rpgt-$size.png" \
        "$linux_dir/icons/hicolor/${size}x$size/apps/rpgt.png"
done
install -Dm644 assets/rpgt.svg "$linux_dir/icons/hicolor/scalable/apps/rpgt.svg"
install -m 755 "$target_dir/$linux/release/rpgt" "$linux_dir/"
cp "$target_dir/$windows/release/rpgt.exe" "$windows_dir/"
# The console launcher: typing `rpgt` in a terminal runs this one (see
# src/bin/rpgt-console.rs).
cp "$target_dir/$windows/release/rpgt-console.exe" "$windows_dir/rpgt.com"
tools/check-package.sh "$linux_dir" "$windows_dir"
(
    cd "$stage"
    linux_archive="${linux_dir##*/}.tar.gz"
    windows_archive="${windows_dir##*/}.zip"
    tar -czf "$linux_archive" "${linux_dir##*/}"
    zip -q -r "$windows_archive" "${windows_dir##*/}"
    sha256sum "$linux_archive" "$windows_archive" >"$prefix-SHA256SUMS"
    sha256sum -c "$prefix-SHA256SUMS"
    mv -- "$linux_archive" "$windows_archive" "$prefix-SHA256SUMS" "$artifacts/"
)
