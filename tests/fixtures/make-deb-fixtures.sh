#!/bin/bash
# Builds the APT test repositories in tests/fixtures/deb/{v1,v2}, signed with
# the test key in tests/fixtures/keys (shared with the RPM fixtures).
# Layout like a Debian mirror: dists/stable/{InRelease,Release,Release.gpg},
# main/binary-{amd64,arm64}/Packages*, Contents, by-hash, pool/.
# v2 drops the uncompressed Packages files (as Debian does).
# Requires: dpkg-deb, apt-ftparchive, gpg
set -euo pipefail
cd "$(dirname "$0")"
FIX=$PWD
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
export SOURCE_DATE_EPOCH=1767225600
export GNUPGHOME=$WORK/gnupg
mkdir -m 700 "$GNUPGHOME"
gpg --batch --import keys/test-key.sec.asc 2>/dev/null
KEYID=$(gpg --batch --with-colons --list-secret-keys | awk -F: '/^fpr/ {print $10; exit}')

build() { # name version arch depends description
  local name=$1 version=$2 arch=$3 depends=$4 desc=$5
  local root=$WORK/build/${name}_${version}_${arch}
  mkdir -p "$root/DEBIAN" "$root/usr/bin" "$root/usr/share/doc/$name"
  printf '#!/bin/sh\necho %s %s\n' "$name" "$version" > "$root/usr/bin/$name"
  chmod 755 "$root/usr/bin/$name"
  echo "$desc" > "$root/usr/share/doc/$name/README"
  {
    echo "Package: $name"
    echo "Version: $version"
    echo "Architecture: $arch"
    echo "Maintainer: Test Vendor <test-vendor@example.invalid>"
    echo "Installed-Size: 8"
    [ -n "$depends" ] && echo "Depends: $depends"
    echo "Section: utils"
    echo "Priority: optional"
    echo "Description: $desc"
    echo " $desc. Test package for Rustyrepo."
  } > "$root/DEBIAN/control"
  find "$root" -exec touch -h -d @$SOURCE_DATE_EPOCH {} +
  local out=$WORK/debs/${name}_${version}_${arch}.deb
  mkdir -p "$WORK/debs"
  dpkg-deb --root-owner-group -Zxz --build "$root" "$out" >/dev/null
  echo "$out"
}

make_repo() { # dir drop-uncompressed debs...
  local dir=$1 drop=$2; shift 2
  rm -rf "$dir"; mkdir -p "$dir"
  for deb in "$@"; do
    local n; n=$(basename "$deb"); local name=${n%%_*}
    mkdir -p "$dir/pool/main/${name:0:1}/$name"
    cp "$deb" "$dir/pool/main/${name:0:1}/$name/"
  done
  (
    cd "$dir"
    for arch in amd64 arm64; do
      local d=dists/stable/main/binary-$arch
      mkdir -p "$d"
      apt-ftparchive --arch "$arch" packages pool/main > "$d/Packages"
      gzip -9n -k "$d/Packages"
      xz -k "$d/Packages"
    done
    apt-ftparchive contents pool/main | gzip -9n > dists/stable/main/Contents-amd64.gz
    apt-ftparchive \
      -o APT::FTPArchive::Release::Origin=Test -o APT::FTPArchive::Release::Label=Test \
      -o APT::FTPArchive::Release::Suite=stable -o APT::FTPArchive::Release::Codename=stable \
      -o APT::FTPArchive::Release::Architectures="amd64 arm64" -o APT::FTPArchive::Release::Components=main \
      -o APT::FTPArchive::Release::Acquire-By-Hash=yes -o APT::FTPArchive::SHA1=false -o APT::FTPArchive::SHA512=false \
      release dists/stable > "$WORK/Release"
    mv "$WORK/Release" dists/stable/Release
    # Like Debian, Release may list uncompressed files that are not served.
    if [ "$drop" = yes ]; then
      rm dists/stable/main/binary-*/Packages
    fi
    # by-hash copies of every index file
    for f in $(cd dists/stable && find main -type f); do
      local h; h=$(sha256sum "dists/stable/$f" | cut -d' ' -f1)
      mkdir -p "dists/stable/$(dirname "$f")/by-hash/SHA256"
      cp "dists/stable/$f" "dists/stable/$(dirname "$f")/by-hash/SHA256/$h"
    done
    gpg --batch --yes --local-user "$KEYID" --clearsign --output dists/stable/InRelease dists/stable/Release
    gpg --batch --yes --local-user "$KEYID" --armor --detach-sign --output dists/stable/Release.gpg dists/stable/Release
  )
}

H10=$(build hello 1.0-1 all "" "Hello world")
H11=$(build hello 1.1-1 all "world (>= 2.0)" "Hello world")
H12=$(build hello 1.2-1 all "world (>= 2.0)" "Hello world")
W=$(build world 2.0-1 all "" "The world")
S30=$(build secret-tool 3.0-1 amd64 "" "Licensed tool")
S31=$(build secret-tool 3.1-1 amd64 "" "Licensed tool")
F=$(build foo 1.0-1 arm64 "" "Foo for ARM")

make_repo deb/v1 no "$H10" "$H11" "$W" "$S30" "$F"
make_repo deb/v2 yes "$H10" "$H11" "$H12" "$W" "$S30" "$S31" "$F"
echo "deb fixtures written; signing key $KEYID"
