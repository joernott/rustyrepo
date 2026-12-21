#!/bin/bash
# Generates metadata for a directory of packages with createrepo_c and with
# `rustyrepo createrepo`, compares them semantically (mdcompare.py) and
# reports time and peak memory of both.
#   tests/compat/compare-createrepo.sh <dir with Packages/> [copies]
# KEEP=1 keeps the generated repositories for inspection.
# With copies > 1 the packages are hardlinked that many times into separate
# subdirectories (a benchmark with N x the packages; the comparison is
# skipped, as duplicate pkgids make it ambiguous).
# Sample real packages with tests/compat/sample.py.
set -euo pipefail
export LC_ALL=C
SRC=$(realpath "$1")
COPIES=${2:-1}
HERE=$(cd "$(dirname "$0")" && pwd)
RR=${RR:-$HERE/../../target/release/rustyrepo}
WORK=$(mktemp -d "${TMPDIR:-/var/tmp}/rr-compare.XXXXXX")
if [ -n "${KEEP:-}" ]; then echo "keeping $WORK"; else trap 'rm -rf "$WORK"' EXIT; fi
command -v createrepo_c >/dev/null || { echo "createrepo_c is not installed" >&2; exit 2; }
WORKERS=$(nproc)

for side in c rr; do
    for i in $(seq "$COPIES"); do
        d="$WORK/$side/Packages"
        [ "$COPIES" -gt 1 ] && d="$WORK/$side/copy$i"
        mkdir -p "$d"
        cp -l "$SRC"/Packages/*.rpm "$d/"
    done
done
n=$(find "$WORK/c" -name '*.rpm' | wc -l)
echo "$n packages ($(du -sh --apparent-size "$SRC/Packages" | cut -f1) x $COPIES), $WORKERS workers"

measure() { # label, command...
    local label=$1
    shift
    /usr/bin/time -f "%e %M" -o "$WORK/time" "$@" >/dev/null 2>"$WORK/err" || { cat "$WORK/err" >&2; exit 1; }
    read -r secs kb <"$WORK/time"
    printf '%-14s %7.1f s %8.0f MiB peak\n' "$label" "$secs" "$((kb / 1024))"
}
measure createrepo_c createrepo_c --workers "$WORKERS" --no-database "$WORK/c"
measure rustyrepo "$RR" createrepo --workers "$WORKERS" "$WORK/rr"

if [ "$COPIES" -eq 1 ]; then
    python3 "$HERE/mdcompare.py" "$WORK/c" "$WORK/rr"
fi
