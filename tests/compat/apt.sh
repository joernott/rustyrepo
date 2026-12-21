#!/bin/bash
# Compatibility check: apt can update from, verify and download from a
# repository published by rustyrepo. Runs unprivileged in a private apt root.
#   tests/compat/apt.sh <base-url> <suite> <component> <key-file> <arch> <package>...
# Exit code 0 on success; prints the downloaded package files.
set -euo pipefail
URL=$1 SUITE=$2 COMP=$3 KEY=$4 ARCH=$5
shift 5
ROOT=$(mktemp -d)
trap 'rm -rf "$ROOT"' EXIT
mkdir -p "$ROOT"/{etc/apt/sources.list.d,etc/apt/preferences.d,etc/apt/apt.conf.d,var/lib/apt/lists/partial,var/cache/apt/archives/partial,var/lib/dpkg,dl}
touch "$ROOT/var/lib/dpkg/status"
cat > "$ROOT/etc/apt/sources.list.d/rr.sources" <<SRC
Types: deb
URIs: $URL
Suites: $SUITE
Components: $COMP
Architectures: $ARCH
Signed-By: $KEY
SRC
OPTS=(-o "Dir=$ROOT" -o "Dir::State::status=$ROOT/var/lib/dpkg/status" -o "APT::Architecture=$ARCH"
      -o "APT::Architectures=$ARCH" -o "Debug::NoLocking=1" -o "Acquire::Languages=none"
      -o "Dir::Etc::trusted=/dev/null" -o "Dir::Etc::trustedparts=/dev/null")
apt-get "${OPTS[@]}" -q update 2>&1 | tee "$ROOT/update.log"
if grep -qE "^(W|E):" "$ROOT/update.log"; then echo "apt-get update reported problems" >&2; exit 1; fi
cd "$ROOT/dl"
apt-get "${OPTS[@]}" -q download "$@"
for f in *.deb; do dpkg-deb -f "$f" Package Version; done
ls
