#!/bin/bash
# Compatibility check: dnf can read, verify and install from a repository
# published by rustyrepo.
#   tests/compat/dnf.sh <base-url> <gpg-key-file>[,<gpg-key-file>...] <package>
# The keys verify both repomd.xml (repo key) and the packages (vendor key).
# Needs root (dnf --installroot). Exit code 0 on success.
set -euo pipefail
URL=$1 KEY=$2 PKG=$3
GPGKEYS=""
IFS=, read -ra KEYFILES <<< "$KEY"
for k in "${KEYFILES[@]}"; do GPGKEYS+="file://$k "; done
ROOT=$(mktemp -d)
trap 'rm -rf "$ROOT"' EXIT
dnf -q --installroot="$ROOT" --releasever=9 --setopt=reposdir=/dev/null \
    --setopt=cachedir="$ROOT/.cache" --repofrompath=rr,"$URL" --repo=rr \
    --setopt=rr.gpgcheck=1 --setopt=rr.repo_gpgcheck=1 --setopt=rr.gpgkey="${GPGKEYS% }" \
    --setopt=install_weak_deps=0 --assumeyes install "$PKG"
rpm --root "$ROOT" -q "$PKG"
