#!/bin/bash
# Seeds the corpora from tests/fixtures and runs every fuzz target.
#   fuzz/run.sh [seconds per target, default 60] [target...]
# Needs a nightly toolchain and cargo-fuzz (cargo install cargo-fuzz).
# Crashes are stored in fuzz/artifacts/<target>/ and stop the run.
set -euo pipefail
cd "$(dirname "$0")"
SECONDS_PER_TARGET=${1:-60}
shift || true
FIX=../tests/fixtures

seed() { # target, files...
    local t=$1
    shift
    mkdir -p "corpus/$t"
    for f in "$@"; do
        case $f in
        *.gz) zcat "$f" >"corpus/$t/$(basename "${f%.gz}")" ;;
        *.xz) xzcat "$f" >"corpus/$t/$(basename "${f%.xz}")" ;;
        *) cp -f "$f" "corpus/$t/" ;;
        esac
    done
}
seed rpm_metadata $FIX/rpm/v1/repodata/* $FIX/rpm/v2/repodata/* $FIX/rpm/*.xml
seed rpm_header $FIX/rpm/v1/Packages/hello-1.0-1.noarch.rpm $FIX/rpm/v1/Packages/foo-1.0-1.aarch64.rpm
seed deb_metadata "$(find $FIX/deb/v1/dists -name 'Release' | head -1)" "$(find $FIX/deb/v1/dists -name 'InRelease' | head -1)" \
    "$(find $FIX/deb/v1/dists -name 'Packages*' | head -1)"
seed deb_package "$(find $FIX/deb/v1/pool -name '*.deb' | head -1)"
mkdir -p corpus/text_formats corpus/jwt
printf '1.0-1.el9\n2:1.0~rc1-3\n' >corpus/text_formats/versions
printf '0 */6 * * 1-5\n' >corpus/text_formats/cron
printf 'rsync: [sender] link_stat "/m/Packages/x.rpm" failed: No such file or directory (2)\nPackages/x.rpm\n' >corpus/text_formats/rsync
printf 'eyJhbGciOiJSUzI1NiIsImtpZCI6IjEifQ.eyJzdWIiOiJhIn0.c2ln\n{"keys":[{"kty":"RSA","kid":"1","n":"AQAB","e":"AQAB"}]}' >corpus/jwt/token

targets=("$@")
[ ${#targets[@]} -gt 0 ] || mapfile -t targets < <(cargo +nightly fuzz list)
for t in "${targets[@]}"; do
    echo "== $t (${SECONDS_PER_TARGET}s)"
    cargo +nightly fuzz run "$t" "corpus/$t" -- -max_total_time="$SECONDS_PER_TARGET" -rss_limit_mb=2048 -max_len=1048576 2>&1 |
        grep -E "^#[0-9]+.*DONE|ERROR|panicked|SUMMARY|Test unit written" || true
    if compgen -G "artifacts/$t/crash-*" >/dev/null || compgen -G "artifacts/$t/oom-*" >/dev/null; then
        echo "$t: findings in fuzz/artifacts/$t" >&2
        exit 1
    fi
done
