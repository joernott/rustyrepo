#!/bin/bash
# Builds the static binary, .deb, .rpm and the container image.
#   packaging/build-packages.sh [--no-image]
# Output: dist/ (binary, packages, SHA256SUMS). TARGET selects the
# architecture (default: x86_64-unknown-linux-musl; aarch64-unknown-linux-musl
# works on arm64 hosts).
# Needs: rustup target x86_64-unknown-linux-musl, musl-tools, cargo-deb,
# cargo-generate-rpm, docker or podman (for the image).
set -euo pipefail
cd "$(dirname "$0")/.."
TARGET=${TARGET:-$(uname -m)-unknown-linux-musl}
VERSION=$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json,sys; print([p["version"] for p in json.load(sys.stdin)["packages"] if p["name"]=="rustyrepo"][0])')
cargo build --profile dist --target "$TARGET" -p rustyrepo
cargo deb -p rustyrepo --profile dist --target "$TARGET" --no-build --no-strip
cargo generate-rpm -p crates/rustyrepo --profile dist --target "$TARGET"
rm -rf dist && mkdir -p dist
cp target/"$TARGET"/dist/rustyrepo "dist/rustyrepo-$VERSION-$TARGET"
cp target/"$TARGET"/debian/rustyrepo_"$VERSION"-1_*.deb dist/
cp target/"$TARGET"/generate-rpm/rustyrepo-"$VERSION"-1.*.rpm dist/
if [ "${1:-}" != "--no-image" ]; then
    ENGINE=${ENGINE:-$(command -v podman || command -v docker)}
    case "$TARGET" in x86_64-*) PLATFORM=linux/amd64 ;; aarch64-*) PLATFORM=linux/arm64 ;; esac
    install -D -m 0755 target/"$TARGET"/dist/rustyrepo packaging/container/"$PLATFORM"/rustyrepo
    $ENGINE build --platform "$PLATFORM" -t "rustyrepo:$VERSION" -f packaging/container/Containerfile packaging/container
fi
(cd dist && sha256sum -- * > SHA256SUMS)
echo "artefacts in dist/:"
ls -l dist
