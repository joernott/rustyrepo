#!/bin/bash
# Memory budget for large upstreams: syncs the repositories in
# large-repos.toml (EPEL 9, AlmaLinux 9 AppStream, Debian trixie main,
# Ubuntu noble universe) with strategy prune and a filter that keeps one
# package. All metadata is downloaded, parsed, pruned and re-signed, but
# hardly any packages: peak memory must stay below the budget, whatever the
# size of the upstream metadata (streaming).
#   tests/perf/memory-budget.sh [budget MiB, default 384]
# Needs network access; downloads about 600 MB of metadata.
set -euo pipefail
export LC_ALL=C
BUDGET=${1:-384}
HERE=$(cd "$(dirname "$0")" && pwd)
RR=${RR:-$HERE/../../target/release/rustyrepo}
WORK=$(mktemp -d "${TMPDIR:-/var/tmp}/rr-memory.XXXXXX")
if [ -n "${KEEP:-}" ]; then echo "keeping $WORK"; else trap 'rm -rf "$WORK"' EXIT; fi
cat >"$WORK/rustyrepo.toml" <<CFG
data_dir = "$WORK/data"
master_key = "$WORK/master.key"
[content]
listen = "127.0.0.1:0"
[admin]
listen = "127.0.0.1:0"
CFG
rr() { "$RR" -c "$WORK/rustyrepo.toml" "$@"; }
rr init >/dev/null
rr key generate --uid "Memory budget <memory@example.invalid>" mem >/dev/null
rr apply -f "$HERE/large-repos.toml" >/dev/null
fail=0
for repo in $(grep -A1 '^\[\[repository\]\]' "$HERE/large-repos.toml" | sed -n 's/^name = "\(.*\)"/\1/p'); do
    /usr/bin/time -f "%e %M" -o "$WORK/time" "$RR" -c "$WORK/rustyrepo.toml" sync "$repo" >"$WORK/out" 2>&1 \
        || { tail -20 "$WORK/out" >&2; echo "$repo: sync failed" >&2; fail=1; continue; }
    read -r secs kb <"$WORK/time"
    mib=$((kb / 1024))
    meta=$(sed -n 's/.*downloaded [0-9]* files (\([^)]*\)).*/\1/p' "$WORK/out")
    status=ok
    [ "$mib" -le "$BUDGET" ] || { status="OVER BUDGET ($BUDGET MiB)"; fail=1; }
    printf '%-16s %10s downloaded %7.1f s %6d MiB peak  %s\n' "$repo" "$meta" "$secs" "$mib" "$status"
done
exit $fail
