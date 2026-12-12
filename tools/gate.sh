#!/usr/bin/env bash
# The test gate, in two tiers.
#
#   tools/gate.sh fast   fmt + clippy + the fast test tier (unit tests and the
#                        quick integration suites): the loop while you work.
#   tools/gate.sh full   fmt + clippy + every test, including the long
#                        end-to-end suites and the Node.js fixtures. CI runs
#                        this on Linux and Windows; run it before a pull request.
#
# Arguments after the mode go to `cargo test`, for example
#   tools/gate.sh fast -- --skip text_fit_runtime_fixtures
# Clippy always checks every target, including the full-tier suites.
set -euo pipefail

mode="${1:-}"
case "$mode" in
  fast) tier=() ;;
  full) tier=(--features full-tests) ;;
  *)
    echo "usage: tools/gate.sh fast|full [cargo test arguments]" >&2
    exit 2
    ;;
esac
shift

cd "$(dirname "$0")/.."

if [ "$mode" = full ]; then
  # The full tier runs the Node.js fixtures, and on Linux the Python tool tests:
  # fail early with a clear message instead of in the middle of the run.
  command -v node >/dev/null || { echo "gate: the full tier needs Node.js 22 (node) on PATH" >&2; exit 1; }
  if [ "$(uname -s)" = Linux ]; then
    command -v python3 >/dev/null || { echo "gate: the full tier needs python3 on Linux" >&2; exit 1; }
  fi
fi

step() {
  echo "gate($mode): $*" >&2
  "$@"
}

# Wall-clock measurements need the machine to themselves, so the parallel run
# ignores them. A filter that matches nothing also passes, so check the count.
# Below 8 cores (hosted CI runners have 4) the test build itself, not the
# dispatcher, limits the result.
step_alone() {
  local output cores
  cores=$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo "${NUMBER_OF_PROCESSORS:-1}")
  command -v nproc >/dev/null && cores=$(nproc)
  if [ "$cores" -lt 8 ]; then
    echo "gate($mode): SKIPPED $1: needs 8 CPU cores, this machine offers $cores" >&2
    return 0
  fi
  echo "gate($mode): $1 (alone)" >&2
  output=$(cargo test -p rpgt-core --lib "$1" -- --exact --ignored 2>&1) || { printf '%s\n' "$output" >&2; return 1; }
  grep -q '^test result: ok\. 1 passed;' <<<"$output" || { printf '%s\ngate: %s did not run\n' "$output" "$1" >&2; return 1; }
}

warn_large_files() {
  local hits count
  hits=$(find src crates/*/src -type f -name '*.rs' \
    ! -path '*/tests/*' \
    ! -path 'src/bin/*' \
    ! -name 'tests.rs' \
    ! -name '*_tests.rs' \
    ! -name 'test_*.rs' \
    ! -path 'crates/gui/src/gui/screenshots.rs' \
    -print0 \
    | xargs -0 -r wc -l \
    | awk '$2 != "total" && $1 > 1200 { printf "  %5d  %s\n", $1, $2 }' \
    | sort -rn)
  if [ -n "$hits" ]; then
    count=$(printf '%s\n' "$hits" | wc -l)
    printf 'gate(%s): warning: %s production .rs files exceed 1200 lines (baseline in tests/file_size_baseline.txt):\n%s\n' \
      "$mode" "$count" "$hits" >&2
  fi
}

step bash tools/check-public-guard.sh
warn_large_files
step cargo fmt --all --check
step cargo clippy --workspace --all-targets --features full-tests -- -D warnings
step cargo test --workspace --no-fail-fast "${tier[@]}" "$@"
step_alone pipeline::tests::twenty_four_slot_story_run_keeps_ninety_percent_utilisation
