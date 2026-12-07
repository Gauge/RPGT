#!/usr/bin/env bash
# Scan public source files for anything that must not be published:
#   - a task id (\bW[0-9]{2,3}\b), minus WID_ALLOW below;
#   - "the owner", minus GUARD_ALLOW below;
#   - each private term in tools/public-guard.txt (skipped when absent, e.g. in
#     a public clone);
#   - a relative link in a Markdown or HTML file that does not resolve,
#     reported separately when it points at an excluded file;
#   - a plain mention of an excluded file;
#   - a file over 20 MB.
#
# Usage:
#   tools/check-public-guard.sh
#       Scan tracked files in the working tree that would be exported
#       (respecting tools/public-exclude.txt and tools/public-guard.txt when
#       present). Makes no writes outside a temp directory.
#
#   tools/check-public-guard.sh --tree <dir> [--guard-file <path>] \
#       [--removed-file <path>] [--report <path>] [--summary-file <path>] \
#       [--quiet-clean]
#       Scan an already-exported tree (used by tools/export-public.sh).
set -euo pipefail

die() {
    printf 'check-public-guard: %s\n' "$*" >&2
    exit 2
}

tree=""
guard_file=""
removed_file=""
report=""
summary_file=""
quiet_clean=0

while (($# > 0)); do
    case "$1" in
        --tree)
            (($# >= 2)) || die "--tree requires a directory"
            tree=$2
            shift 2
            ;;
        --guard-file)
            (($# >= 2)) || die "--guard-file requires a path"
            guard_file=$2
            shift 2
            ;;
        --removed-file)
            (($# >= 2)) || die "--removed-file requires a path"
            removed_file=$2
            shift 2
            ;;
        --report)
            (($# >= 2)) || die "--report requires a path"
            report=$2
            shift 2
            ;;
        --summary-file)
            (($# >= 2)) || die "--summary-file requires a path"
            summary_file=$2
            shift 2
            ;;
        --quiet-clean)
            quiet_clean=1
            shift
            ;;
        -h|--help)
            sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            die "unknown argument: $1"
            ;;
    esac
done

# False positives of the task-id pattern: Perl regexes matched against a
# "path:line:text" hit. Add one here, with the reason, when a real one appears.
WID_ALLOW=()

# Files allowed to match one guard check, as "<label>|<path>".
# Keep it empty for the content-term check: that one covers every file.
# These scripts name their own "the owner" check.
GUARD_ALLOW=(
    "the owner|tools/check-public-guard.sh"
    "the owner|tools/export-public.sh"
)

MAX_BYTES=$((20 * 1024 * 1024))

# Locate a runnable Python 3 interpreter (avoids the Windows Store python3 stub).
PYTHON=""
for cand in python3 python; do
    if command -v "$cand" >/dev/null 2>&1 && "$cand" -c 'import sys; raise SystemExit(0 if sys.version_info[0] >= 3 else 1)' >/dev/null 2>&1; then
        PYTHON=$cand
        break
    fi
done
[[ -n "$PYTHON" ]] || die "python3 (or python >= 3) is required on PATH"

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

if [[ -n "$tree" ]]; then
    [[ -d "$tree" ]] || die "tree directory does not exist: $tree"
    root=$(cd -P -- "$tree" && pwd)
    if [[ -n "$removed_file" ]]; then
        [[ -f "$removed_file" ]] || die "removed file does not exist: $removed_file"
        cp -- "$removed_file" "$work/removed"
    else
        : >"$work/removed"
    fi
    "$PYTHON" -I - "$root" "$work/files.z" <<'PY'
import os, sys

root, out_path = sys.argv[1], sys.argv[2]
rels = []
for dirpath, _, files in os.walk(root):
    for name in files:
        path = os.path.join(dirpath, name)
        rel = os.path.relpath(path, root).replace(os.sep, "/")
        rels.append(rel)
rels.sort()
with open(out_path, "wb") as f:
    for rel in rels:
        f.write(rel.encode("utf-8") + b"\0")
PY
else
    root=$(cd -P "$(dirname "$0")/.." && pwd)
    if [[ -z "$guard_file" && -f "$root/tools/public-guard.txt" ]]; then
        guard_file="$root/tools/public-guard.txt"
    fi

    # Build the excluded-path list from tools/public-exclude.txt (when present)
    # plus the always-excluded export inputs, matching export-public.sh.
    patterns=()
    if [[ -f "$root/tools/public-exclude.txt" ]]; then
        while IFS= read -r line || [[ -n "$line" ]]; do
            line=${line%%#*}
            line=${line#"${line%%[![:space:]]*}"}
            line=${line%"${line##*[![:space:]]}"}
            [[ -n "$line" ]] && patterns+=("$line")
        done <"$root/tools/public-exclude.txt"
    fi

    removed=()
    shopt -s nullglob dotglob globstar
    always=(tools/public-exclude.txt tools/public-guard.txt .git-blame-ignore-revs)
    for pattern in "${patterns[@]}" "${always[@]}"; do
        pattern=${pattern%/}
        for match in "$root"/$pattern; do
            if [[ -e "$match" || -L "$match" ]]; then
                path=${match#"$root"/}
                [[ -d "$match" ]] && path="$path/"
                removed+=("$path")
            fi
        done
    done
    shopt -u nullglob dotglob globstar
    if ((${#removed[@]})); then
        printf '%s\n' "${removed[@]}" | sort -u >"$work/removed"
    else
        : >"$work/removed"
    fi

    if git -C "$root" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        git -C "$root" ls-files -z >"$work/tracked.z"
    else
        "$PYTHON" -I - "$root" "$work/tracked.z" <<'PY'
import os, sys

root, out_path = sys.argv[1], sys.argv[2]
rels = []
for dirpath, dirnames, files in os.walk(root):
    dirnames[:] = [d for d in dirnames if d not in (".git", "target")]
    for name in files:
        path = os.path.join(dirpath, name)
        rel = os.path.relpath(path, root).replace(os.sep, "/")
        rels.append(rel)
rels.sort()
with open(out_path, "wb") as f:
    for rel in rels:
        f.write(rel.encode("utf-8") + b"\0")
PY
    fi

    "$PYTHON" -I - "$root" "$work/tracked.z" "$work/removed" "$work/files.z" <<'PY'
import os, sys

root, tracked_path, removed_path, out_path = sys.argv[1:5]
removed = [l.strip() for l in open(removed_path, encoding="utf-8") if l.strip()]

def is_excluded(rel):
    return any(rel == r.rstrip("/") or (r.endswith("/") and rel.startswith(r)) for r in removed)

raw = open(tracked_path, "rb").read()
kept = []
for entry in raw.split(b"\0"):
    if not entry:
        continue
    rel = entry.decode("utf-8", errors="surrogateescape").replace("\\", "/")
    if is_excluded(rel):
        continue
    full = os.path.join(root, rel)
    if os.path.isfile(full) or os.path.islink(full):
        kept.append(rel)
kept.sort()
with open(out_path, "wb") as f:
    for rel in kept:
        f.write(rel.encode("utf-8", errors="surrogateescape") + b"\0")
PY
fi

if [[ -n "$report" ]]; then
    : >"$report"
fi
failed=0
summary=()

# record <label> <hits-file>: count, print and log the hits of one check.
record() {
    local label=$1 hits=$2 count
    count=$(grep -c '' "$hits" || true)
    summary+=("$(printf '%-28s %s' "$label" "$count")")
    ((count == 0)) && return 0
    failed=1
    if [[ -n "$report" ]]; then
        {
            printf '\n== %s: %s\n' "$label" "$count"
            cat "$hits"
        } >>"$report"
    fi
    printf '\n== %s: %s\n' "$label" "$count"
    head -n 25 "$hits"
    if ((count > 25)); then
        if [[ -n "$report" ]]; then
            printf '   ... %s more in %s\n' "$((count - 25))" "$report"
        else
            printf '   ... %s more\n' "$((count - 25))"
        fi
    fi
    return 0
}

# scan <label> <grep -P flags> <regex>: text files only, paths relative.
scan() {
    local label=$1 flags=$2 regex=$3 out="$work/hits" entry allowed
    if [[ -s "$work/files.z" ]]; then
        (cd "$root" && xargs -0 -r grep -InPH $flags -- "$regex" <"$work/files.z" || true) >"$out"
    else
        : >"$out"
    fi
    for entry in "${GUARD_ALLOW[@]}"; do
        [[ "${entry%%|*}" == "$label" ]] || continue
        allowed=${entry#*|}
        grep -v -F -- "$allowed:" "$out" >"$out.tmp" || true
        mv "$out.tmp" "$out"
    done
    if [[ "$label" == "task id" ]]; then
        for allowed in "${WID_ALLOW[@]}"; do
            grep -v -P -- "$allowed" "$out" >"$out.tmp" || true
            mv "$out.tmp" "$out"
        done
    fi
    record "$label" "$out"
}

scan "task id" "" '\bW[0-9]{2,3}\b'
scan "the owner" "-i" '\bthe owner\b'
if [[ -n "$guard_file" && -f "$guard_file" ]]; then
    while IFS= read -r line || [[ -n "$line" ]]; do
        [[ -z "$line" || "$line" == \#* ]] && continue
        scan "${line%%|*}" "-i" "${line#*|}"
    done <"$guard_file"
fi

# Links in Markdown and HTML files + 20 MB file size check in one Python pass.
"$PYTHON" -I - "$root" "$work/files.z" "$work/removed" "$MAX_BYTES" "$work/links" "$work/large" <<'PY'
import os, re, sys
from urllib.parse import unquote

root, files_path, removed_path, max_bytes_s, links_path, large_path = sys.argv[1:7]
max_bytes = int(max_bytes_s)
removed = [l.strip() for l in open(removed_path, encoding="utf-8") if l.strip()]

def excluded(rel):
    return any(rel == r.rstrip("/") or (r.endswith("/") and rel.startswith(r)) for r in removed)

md_link = re.compile(r"!?\[[^\]]*\]\(\s*<?([^)\s>]+)>?(?:\s+\"[^\"]*\")?\s*\)")
md_ref = re.compile(r"^\s*\[[^\]]+\]:\s*<?(\S+?)>?(?:\s|$)", re.M)
html_link = re.compile(r"""(?:href|src)\s*=\s*["']([^"']+)["']""", re.I)
fence = re.compile(r"^(```|~~~).*?^\1", re.M | re.S)

raw = open(files_path, "rb").read()
files = [e.decode("utf-8", errors="surrogateescape") for e in raw.split(b"\0") if e]

link_hits = []
large_hits = []

for rel_file in files:
    path = os.path.join(root, rel_file)
    try:
        st = os.stat(path)
    except OSError:
        continue
    if st.st_size > max_bytes:
        large_hits.append(f"{rel_file}: {st.st_size} bytes")

    lower = rel_file.lower()
    if not lower.endswith((".md", ".html", ".htm")):
        continue
    text = open(path, encoding="utf-8", errors="replace").read()
    if lower.endswith(".md"):
        # Code blocks are examples, not links; keep line numbers.
        text = fence.sub(lambda m: "\n" * m.group(0).count("\n"), text)
        targets = [(m.start(), m.group(1)) for r in (md_link, md_ref) for m in r.finditer(text)]
        targets += [(m.start(), m.group(1)) for m in html_link.finditer(text)]
    else:
        targets = [(m.start(), m.group(1)) for m in html_link.finditer(text)]
    for pos, target in sorted(targets):
        if re.match(r"^[a-z][a-z0-9+.-]*:", target, re.I) or target.startswith(("#", "//")):
            continue
        target = unquote(target.split("#", 1)[0].split("?", 1)[0])
        if not target:
            continue
        base = root if target.startswith("/") else os.path.dirname(path)
        resolved = os.path.normpath(os.path.join(base, target.lstrip("/")))
        rel = os.path.relpath(resolved, root).replace(os.sep, "/")
        if excluded(rel):
            line = text.count("\n", 0, pos) + 1
            link_hits.append(f"excluded\t{rel_file}:{line}: {target}")
            continue
        if os.path.exists(resolved) and not rel.startswith(".."):
            continue
        line = text.count("\n", 0, pos) + 1
        link_hits.append(f"broken\t{rel_file}:{line}: {target}")

with open(links_path, "w", encoding="utf-8") as f:
    for hit in link_hits:
        f.write(hit + "\n")
with open(large_path, "w", encoding="utf-8") as f:
    for hit in large_hits:
        f.write(hit + "\n")
PY

grep -P '^excluded\t' "$work/links" | cut -f2- >"$work/hits" || true
record "link to excluded file" "$work/hits"
grep -P '^broken\t' "$work/links" | cut -f2- >"$work/hits" || true
record "broken link" "$work/hits"

# Plain mentions of the excluded paths from tools/public-exclude.txt (the
# always-removed export inputs are described in docs/releasing.md).
grep -v -x -F -e tools/public-exclude.txt -e tools/public-guard.txt -e .git-blame-ignore-revs \
    "$work/removed" >"$work/mention-terms" || true
if [[ -s "$work/mention-terms" && -s "$work/files.z" ]]; then
    (cd "$root" && xargs -0 -r grep -InFH -f "$work/mention-terms" <"$work/files.z" || true) >"$work/hits"
else
    : >"$work/hits"
fi
record "mention of excluded file" "$work/hits"

record "file over 20 MB" "$work/large"

if [[ -n "$summary_file" ]]; then
    printf '%s\n' "${summary[@]}" >"$summary_file"
fi

if ((failed)); then
    exit 1
fi
if ((! quiet_clean)); then
    printf 'Public guard scan clean.\n'
fi
