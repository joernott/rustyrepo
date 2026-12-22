#!/bin/bash
# Air-gap round trip (docs/admin-guide/15.Air-gapped-environments.md): instance A (connected) builds and signs a repository and
# publishes it; its published tree is copied to "media"; instance B
# (air-gapped) mirrors it from file:// with A's key and checks the signature.
#   tests/airgap/run.sh      (builds target/debug/rustyrepo first)
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
cargo build -q -p rustyrepo --manifest-path "$ROOT/Cargo.toml"
R=$ROOT/target/debug/rustyrepo
FIX=$ROOT/tests/fixtures/rpm/v1
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
mk() { # name
  mkdir -p $T/$1
  printf 'data_dir: %s\nmaster_key: %s\n' "$T/$1/data" "$T/$1/master.key" > $T/$1/rustyrepo.yaml
  RUSTYREPO_CONFIG=$T/$1/rustyrepo.yaml $R init </dev/null >/dev/null
}
mk a; mk b
A() { RUSTYREPO_CONFIG=$T/a/rustyrepo.yaml $R "$@"; }
B() { RUSTYREPO_CONFIG=$T/b/rustyrepo.yaml $R "$@"; }
A key generate transfer --uid "Transfer <transfer@example.org>" >/dev/null
cat > $T/a/decl.yaml <<EOC
remotes:
  fixtures: { type: rpm, url: "file://$FIX/" }
repositories:
  el9: { remotes: [fixtures], strategy: rebuild, signing_key: transfer, publications: [{ path: el9/x86_64, follow: latest }] }
EOC
A apply -f $T/a/decl.yaml >/dev/null
A sync el9 >/dev/null 2>&1
A key export transfer > $T/transfer.asc
# The transfer: the published tree, dereferenced (it consists of hardlinks and symlinks).
mkdir -p "$T/media/el9/x86_64"; rsync -aL "$T/a/data/public/el9/x86_64/" "$T/media/el9/x86_64/"
cat > $T/b/decl.yaml <<EOC
remotes:
  media: { type: rpm, url: "file://$T/media/el9/x86_64/", gpg_keys: ["$T/transfer.asc"] }
repositories:
  el9: { remotes: [media], strategy: mirror }
EOC
B apply -f $T/b/decl.yaml >/dev/null
B sync el9 >/dev/null 2>&1 && echo "B: sync with A's signature: ok"
SIG=$(B --json snapshot list el9 | python3 -I -c 'import json,sys; print(json.load(sys.stdin)[0]["summary"]["signature"])')
FPR=$(A --json key list | python3 -I -c 'import json,sys; print(json.load(sys.stdin)[0]["fingerprint"])')
[ "$SIG" = "$FPR" ] || { echo "B: signature $SIG is not A's key $FPR"; exit 1; }
echo "B: verified with A's key $FPR"
# Tampering on the media is detected.
chmod -R u+w "$T/media"; printf '\n' >> "$T/media/el9/x86_64/repodata/repomd.xml"
if B sync el9 >$T/bad.log 2>&1; then echo "B: tampered metadata ACCEPTED"; exit 1; else echo "B: tampered metadata rejected: $(grep -io 'signature[^"]*' $T/bad.log | head -1)"; fi
# A changed package (metadata intact) is detected by an instance that does
# not have the package yet (B would reuse its verified copy from the pool).
rsync -aL --delete "$T/a/data/public/el9/x86_64/" "$T/media/el9/x86_64/"
chmod -R u+w "$T/media"
PKG=$(find "$T/media/el9/x86_64" -name '*.rpm' | head -1)
printf 'x' >> "$PKG"
mk c
C() { RUSTYREPO_CONFIG=$T/c/rustyrepo.yaml $R "$@"; }
C apply -f $T/b/decl.yaml >/dev/null
if C sync el9 >$T/bad2.log 2>&1; then echo "C: changed package ACCEPTED"; exit 1; else echo "C: changed package rejected: $(grep -o 'ERROR.*' $T/bad2.log | head -1 | cut -c1-200)"; fi
echo "air-gap round trip: ok"
