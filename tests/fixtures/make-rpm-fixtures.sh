#!/bin/bash
# Builds the small RPM repositories used by the integration tests.
#
# Output (committed to git, regenerate only when needed):
#   keys/test-key.sec.asc   test-only signing key (no passphrase, NEVER use elsewhere)
#   keys/test-key.pub.asc
#   rpm/v1/                 upstream repo, generation 1 (gzip, signed repomd.xml)
#   rpm/v2/                 same repo one update later (xz)
#
# Requires: rpmbuild, rpmsign, createrepo_c, modifyrepo_c, gpg
set -euo pipefail
cd "$(dirname "$0")"
FIX=$PWD
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
export GNUPGHOME=$WORK/gnupg
mkdir -m 700 "$GNUPGHOME"
export SOURCE_DATE_EPOCH=1767225600   # 2026-01-01, makes rebuilds stable

mkdir -p keys
if [ ! -f keys/test-key.sec.asc ]; then
  gpg --batch --pinentry-mode loopback --passphrase '' \
      --quick-gen-key 'Rustyrepo Test Vendor <test-vendor@example.invalid>' rsa2048 sign never
  gpg --batch --armor --export-secret-keys > keys/test-key.sec.asc
  gpg --batch --armor --export > keys/test-key.pub.asc
else
  gpg --batch --import keys/test-key.sec.asc
fi
KEYID=$(gpg --batch --with-colons --list-secret-keys | awk -F: '/^fpr/ {print $10; exit}')

build() { # name version release arch requires summary
  local name=$1 version=$2 release=$3 arch=$4 requires=$5 summary=$6
  local top=$WORK/rpmbuild
  mkdir -p "$top/SPECS"
  cat > "$top/SPECS/$name.spec" <<SPEC
Name: $name
Version: $version
Release: $release
Summary: $summary
License: BSD-3-Clause
AutoReq: no
URL: https://example.invalid/$name
${requires:+Requires: $requires}
%description
$summary. Test package for Rustyrepo.
%install
mkdir -p %{buildroot}/usr/share/$name %{buildroot}/usr/bin
echo "$name $version" > %{buildroot}/usr/share/$name/README
printf '#!/bin/sh\necho $name $version\n' > %{buildroot}/usr/bin/$name
chmod 755 %{buildroot}/usr/bin/$name
%files
/usr/share/$name
/usr/bin/$name
%changelog
* Thu Jan 01 2026 Test Vendor <test-vendor@example.invalid> - $version-$release
- Release $version
SPEC
  rpmbuild --quiet -bb --target "$arch" --define "_topdir $top" \
    --define "_build_id_links none" --define "use_source_date_epoch_as_buildtime 1" \
    --define "clamp_mtime_to_source_date_epoch 1" "$top/SPECS/$name.spec" >/dev/null 2>&1
  find "$top/RPMS" -name "$name-$version-$release.*.rpm"
}

sign() {
  rpmsign --addsign --define "_gpg_name $KEYID" --define "_gpg_path $GNUPGHOME" "$@" >/dev/null
}

make_repo() { # dir compression pkgs...
  local dir=$1 comp=$2; shift 2
  rm -rf "$dir"; mkdir -p "$dir/Packages"
  cp "$@" "$dir/Packages/"
  createrepo_c --quiet --no-database --compress-type "$comp" --general-compress-type "$comp" --revision 1 --set-timestamp-to-revision \
    --groupfile "$FIX/rpm/comps.xml" "$dir"
  cp "$FIX/rpm/updateinfo-$(basename "$dir").xml" "$WORK/updateinfo.xml"
  modifyrepo_c --compress-type "$comp" --mdtype updateinfo "$WORK/updateinfo.xml" "$dir/repodata" >/dev/null
  gpg --batch --yes --armor --detach-sign --local-user "$KEYID" \
      --output "$dir/repodata/repomd.xml.asc" "$dir/repodata/repomd.xml"
}

P_HELLO10=$(build hello 1.0 1 noarch "" "Hello world")
P_HELLO11=$(build hello 1.1 1 noarch "world >= 2.0" "Hello world")
P_HELLO12=$(build hello 1.2 1 noarch "world >= 2.0" "Hello world")
P_WORLD=$(build world 2.0 1 noarch "" "The world")
P_SECRET=$(build secret-tool 3.0 1 x86_64 "" "Licensed tool")
P_SECRET31=$(build secret-tool 3.1 1 x86_64 "" "Licensed tool")
P_FOO=$(build foo 1.0 1 aarch64 "" "Foo for ARM")

# Sign every package once, so both repo generations share identical files.
sign "$P_HELLO10" "$P_HELLO11" "$P_HELLO12" "$P_WORLD" "$P_SECRET" "$P_SECRET31" "$P_FOO"

make_repo rpm/v1 gz "$P_HELLO10" "$P_HELLO11" "$P_WORLD" "$P_SECRET" "$P_FOO"
make_repo rpm/v2 xz "$P_HELLO10" "$P_HELLO11" "$P_HELLO12" "$P_WORLD" "$P_SECRET" "$P_SECRET31" "$P_FOO"
echo "fixtures written; signing key $KEYID"
