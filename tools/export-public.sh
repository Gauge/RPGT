#!/usr/bin/env bash
# Export a tagged commit of the development repository as the public source
# tree, then scan it for anything that must not be published.
#
#   tools/export-public.sh <tag> <dest-dir>
#
# The tree comes from `git archive <tag>`. Everything matched by the tag's
# tools/public-exclude.txt is removed, along with the export's own private
# inputs (the exclude list, tools/public-guard.txt) and .git-blame-ignore-revs,
# whose commits exist only in the private history.
#
# The guard scan (tools/check-public-guard.sh) then fails the export (exit 1)
# on any of:
#   - a task id (\bW[0-9]{2,3}\b), minus WID_ALLOW;
#   - "the owner";
#   - each private term in the tag's tools/public-guard.txt (home path, LAN
#     endpoints, machine names, sample-game titles, unwanted content terms);
#   - a relative link in a Markdown or HTML file that does not resolve,
#     reported separately when it points at an excluded file;
#   - a plain mention of an excluded file;
#   - a file over 20 MB.
# The tree is left in place for inspection either way; the full hit list is
# written next to it as <dest-dir>.guard.txt. See docs/releasing.md,
# "Publishing to the public repo".
set -euo pipefail

die() {
    printf 'export-public: %s\n' "$*" >&2
    exit 2
}

[[ $# == 2 ]] || die "usage: tools/export-public.sh <tag> <dest-dir>"
tag=$1
dest=$2
cd -P "$(dirname "$0")/.."
repo=$PWD

commit=$(git rev-parse --verify --quiet "$tag^{commit}") || die "no such tag or commit: $tag"
git cat-file -e "$commit:tools/public-exclude.txt" 2>/dev/null ||
    die "$tag has no tools/public-exclude.txt"
git cat-file -e "$commit:tools/public-guard.txt" 2>/dev/null ||
    die "$tag has no tools/public-guard.txt"

resolved=$(realpath -m -- "$dest")
case "$resolved/" in
    "$repo/"*) die "the destination must be outside the repository" ;;
esac
if [[ -e "$dest" ]]; then
    [[ -d "$dest" && -z "$(ls -A -- "$dest")" ]] || die "$dest exists and is not an empty directory"
fi
mkdir -p -- "$dest"
dest=$(cd -P -- "$dest" && pwd)
report="$dest.guard.txt"

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

git show "$commit:tools/public-exclude.txt" >"$work/exclude"
git show "$commit:tools/public-guard.txt" >"$work/guard"
git archive --format=tar "$commit" | tar -x -C "$dest"

# --- Remove the private paths ----------------------------------------------

patterns=()
while IFS= read -r line || [[ -n "$line" ]]; do
    line=${line%%#*}
    line=${line#"${line%%[![:space:]]*}"}
    line=${line%"${line##*[![:space:]]}"}
    [[ -n "$line" ]] && patterns+=("$line")
done <"$work/exclude"

removed=()
stale=()
shopt -s nullglob dotglob globstar
always=(tools/public-exclude.txt tools/public-guard.txt .git-blame-ignore-revs)
for pattern in "${patterns[@]}" "${always[@]}"; do
    pattern=${pattern%/}
    # The pattern is deliberately unquoted so its glob characters expand.
    matches=()
    # A pattern without glob characters stays literal under nullglob, so
    # check that each match exists.
    for match in "$dest"/$pattern; do
        if [[ -e "$match" || -L "$match" ]]; then matches+=("$match"); fi
    done
    if [[ ${#matches[@]} == 0 ]]; then
        # The always-removed inputs may be listed in the exclude file too, or
        # be absent from the tag; only the exclude file's own entries go stale.
        if ! printf '%s\n' "${always[@]}" | grep -qxF -- "$pattern"; then
            stale+=("$pattern")
        fi
        continue
    fi
    for match in "${matches[@]}"; do
        path=${match#"$dest"/}
        [[ -d "$match" ]] && path="$path/"
        removed+=("$path")
        rm -rf -- "$match"
    done
done
shopt -u nullglob dotglob globstar
find "$dest" -mindepth 1 -type d -empty -delete
printf '%s\n' "${removed[@]}" | sort -u >"$work/removed"

# --- Guard scan -------------------------------------------------------------

failed=0
bash "$repo/tools/check-public-guard.sh" \
    --tree "$dest" \
    --guard-file "$work/guard" \
    --removed-file "$work/removed" \
    --report "$report" \
    --summary-file "$work/summary" \
    --quiet-clean || failed=$?
if ((failed > 1)); then
    exit "$failed"
fi

# --- Source check -------------------------------------------------------------
# rustfmt resolves every `mod` declaration, so this catches a module whose file
# was excluded above (public CI would fail on the same check).
if ! (cd "$dest" && cargo fmt --all --check >/dev/null 2>"$work/fmt"); then
    printf '\nNOT publishable: the exported tree fails cargo fmt --check:\n' >&2
    sed 's/^/    /' "$work/fmt" >&2
    exit 1
fi

# --- Summary ---------------------------------------------------------------

files=$(find "$dest" -type f | wc -l)
bytes=$(du -sb "$dest" | cut -f1)
printf '\nPublic export of %s (%s)\n' "$tag" "$(git rev-parse --short=12 "$commit")"
printf '  tree:  %s\n' "$dest"
printf '  files: %s\n' "$files"
printf '  size:  %s bytes (%s)\n' "$bytes" "$(numfmt --to=iec-i --suffix=B "$bytes")"
printf '  excluded (%s):\n' "$(grep -c '' "$work/removed")"
sed 's/^/    /' "$work/removed"
if ((${#stale[@]})); then
    printf '  exclude patterns that matched nothing (stale?):\n'
    printf '    %s\n' "${stale[@]}"
fi
printf '  guard scan:\n'
sed 's/^/    /' "$work/summary"
printf '  build from this tree with RPGMRT_BUILD_COMMIT=%s\n' "$(git rev-parse --short "$commit")"

if ((failed)); then
    printf '\nNOT publishable: the guard scan flagged the hits above (all of them in %s).\n' "$report"
    exit 1
fi
rm -f -- "$report"
printf '\nGuard scan clean.\n'
