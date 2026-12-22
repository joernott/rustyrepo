#!/bin/bash
# Install / upgrade / remove tests of the .deb and .rpm in containers.
#   packaging/test-packages.sh            (after packaging/build-packages.sh)
# Builds 0.1.1-style "upgrade" packages from the same binary, then for each
# distribution: install, check user/dirs/key, run the daemon and use the API,
# modify the config, upgrade, check that config/key/data survive, remove,
# purge/erase.
set -euo pipefail
cd "$(dirname "$0")/.."
ENGINE=${ENGINE:-$(command -v podman || command -v docker)}
TARGET=${TARGET:-$(uname -m)-unknown-linux-musl}
# shellcheck disable=SC2012
VERSION=$(ls dist/rustyrepo_*.deb | sed -E 's/.*rustyrepo_(.*)-1_[a-z0-9]+\.deb/\1/')
UP=$VERSION.99
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
cp dist/rustyrepo_"$VERSION"-1_*.deb "$WORK/old.deb"
cp dist/rustyrepo-"$VERSION"-1.*.rpm "$WORK/old.rpm"
cargo deb -p rustyrepo --profile dist --target "$TARGET" --no-build --no-strip --deb-version "$UP-1" -o "$WORK/new.deb" >/dev/null
cargo generate-rpm -p crates/rustyrepo --profile dist --target "$TARGET" -s "version = \"$UP\"" -o "$WORK/new.rpm" >/dev/null

cat > "$WORK/test.sh" <<'SCRIPT'
#!/bin/sh
set -eu
KIND=$1
say() { echo "== $*"; }
fail() { echo "FAILED: $*"; exit 1; }
install_pkg() {
    if [ "$KIND" = deb ]; then
        DEBIAN_FRONTEND=noninteractive apt-get install -y -q "$1" >/tmp/apt.log 2>&1 || { cat /tmp/apt.log; exit 1; }
    else
        dnf install -y -q "$1" >/tmp/dnf.log 2>&1 || { cat /tmp/dnf.log; exit 1; }
    fi
}
if [ "$KIND" = deb ]; then
    apt-get update -q >/dev/null
fi

say install
install_pkg /pkg/old.$KIND
id rustyrepo >/dev/null || fail "no user"
[ "$(stat -c %U:%a /var/lib/rustyrepo)" = "rustyrepo:750" ] || fail "data dir $(stat -c %U:%a /var/lib/rustyrepo)"
[ "$(stat -c %U:%G:%a /etc/rustyrepo/master.key)" = "root:rustyrepo:640" ] || fail "master key $(stat -c %U:%G:%a /etc/rustyrepo/master.key)"
CONF=/etc/rustyrepo/conf.d/00-rustyrepo.yaml
[ "$(stat -c %G:%a $CONF)" = "rustyrepo:640" ] || fail "config $(stat -c %G:%a $CONF)"
[ "$(stat -c %G:%a /etc/rustyrepo/conf.d)" = "rustyrepo:750" ] || fail "config dir $(stat -c %G:%a /etc/rustyrepo/conf.d)"
[ -f /etc/logrotate.d/rustyrepo ] || fail "logrotate"
rustyrepo config check >/dev/null 2>/tmp/check.log || { cat /tmp/check.log; fail "config check"; }
grep -q "00-rustyrepo.yaml" /tmp/check.log || fail "config check did not read conf.d"
[ -f /usr/lib/systemd/system/rustyrepo.service ] || fail "unit"
grep -q '"openapi"' /usr/share/doc/rustyrepo/openapi.json || fail "openapi.json"
rustyrepo version

say daemon
cd /var/lib/rustyrepo
setpriv --reuid=rustyrepo --regid=rustyrepo --init-groups rustyrepo serve >/tmp/serve.log 2>&1 &
PID=$!
for i in $(seq 50); do rustyrepo health >/dev/null 2>&1 && break; sleep 0.2; done
rustyrepo health || { cat /tmp/serve.log; fail "daemon not ready"; }
# Run as root: the CLI switches to the data directory's owner.
echo "correct horse battery" | rustyrepo root reset-password >/dev/null
TOKEN=$(rustyrepo token create pkgtest --role viewer)
[ -z "$(find /var/lib/rustyrepo -user root)" ] || fail "root-owned files: $(find /var/lib/rustyrepo -user root)"
RUSTYREPO_TOKEN=$TOKEN rustyrepo --server http://127.0.0.1:8081 status | grep -q "0 repositories" || fail "API"
# A second file as configuration management would add it, then reload.
printf 'log:\n  level: debug\nremotes:\n  pkgtest:\n    type: rpm\n    url: https://example.invalid/el9/\n' > /etc/rustyrepo/conf.d/50-site.yaml
chgrp rustyrepo /etc/rustyrepo/conf.d/50-site.yaml
rustyrepo reload >/tmp/reload.log 2>&1 || { cat /tmp/reload.log /tmp/serve.log; fail "reload"; }
grep -q "create.*pkgtest" /tmp/reload.log || { cat /tmp/reload.log; fail "reload did not apply the declared remote"; }
rustyrepo remote list | grep -q pkgtest || fail "declared remote missing"
grep -q '"level":"DEBUG"' /tmp/serve.log || fail "log level not reloaded, or not JSON"
printf 'log:\n  levell: x\n' > /etc/rustyrepo/conf.d/60-broken.yaml
rustyrepo reload >/tmp/reload.log 2>&1 && fail "reload accepted a broken file"
grep -q "60-broken.yaml" /tmp/reload.log || { cat /tmp/reload.log; fail "error does not name the file"; }
rm /etc/rustyrepo/conf.d/60-broken.yaml /etc/rustyrepo/conf.d/50-site.yaml
# A change through the API lands in the daemon's file of the directory.
M=/etc/rustyrepo/conf.d/zz-rustyrepo-managed.yaml
[ "$(stat -c %U:%a $M)" = "rustyrepo:640" ] || fail "managed file $(stat -c %U:%a $M)"
ADMIN=$(rustyrepo token create pkgadmin --role admin)
printf 'repositories:\n  pkgown:\n    type: deb\n    strategy: hosted\n' > /tmp/own.yaml
RUSTYREPO_TOKEN=$ADMIN rustyrepo --server http://127.0.0.1:8081 apply -f /tmp/own.yaml >/tmp/apply.log 2>&1 || { cat /tmp/apply.log; fail "apply through the API"; }
grep -q "pkgown" $M || { cat $M /tmp/serve.log; fail "the API change was not written to the configuration directory"; }
rustyrepo reload >/tmp/reload.log 2>&1 || { cat /tmp/reload.log; fail "reload with the managed file"; }
kill $PID; wait $PID || true

say upgrade
echo "# local change" >> $CONF
KEYSUM=$(sha256sum /etc/rustyrepo/master.key)
install_pkg /pkg/new.$KIND
rustyrepo version
grep -q "# local change" $CONF || fail "config was replaced"
[ "$(sha256sum /etc/rustyrepo/master.key)" = "$KEYSUM" ] || fail "master key changed"
setpriv --reuid=rustyrepo --regid=rustyrepo --init-groups rustyrepo token list | grep -q pkgtest || fail "database lost"

say remove
if [ "$KIND" = deb ]; then
    apt-get remove -y -q rustyrepo >/dev/null
    [ ! -e /usr/bin/rustyrepo ] || fail "binary still there"
    [ -f $CONF ] || fail "remove deleted the config"
    apt-get purge -y -q rustyrepo >/dev/null
    [ ! -e /etc/rustyrepo ] || fail "purge left /etc/rustyrepo: $(ls -la /etc/rustyrepo)"
else
    dnf remove -y -q rustyrepo >/dev/null
    [ ! -e /usr/bin/rustyrepo ] || fail "binary still there"
    [ -f $CONF.rpmsave ] || fail "modified config not saved as .rpmsave"
fi
[ -f /var/lib/rustyrepo/rustyrepo.db ] || fail "data was deleted"
say OK
SCRIPT
chmod 755 "$WORK/test.sh"

FAILED=0
# In GitHub Actions a failure also becomes an annotation of the run, which is
# readable without opening the log.
annotate() { # title file
    [ -n "${GITHUB_ACTIONS:-}" ] || return 0
    printf '::error title=%s::%s\n' "$1" \
        "$(tail -c 3000 "$2" | sed 's/%/%25/g; s/\r//g' | awk '{printf "%s%%0A", $0}')"
}
run() { # image kind
    printf '%-34s ' "$1"
    if $ENGINE run --rm -v "$WORK:/pkg:ro" "$1" /pkg/test.sh "$2" >"$WORK/log" 2>&1; then
        echo ok
    else
        echo FAILED; sed 's/^/    /' "$WORK/log"; FAILED=1
        annotate "package test $1" "$WORK/log"
    fi
}
for img in debian:12 debian:13 ubuntu:22.04 ubuntu:24.04; do run "docker.io/library/$img" deb; done
for img in almalinux:8 almalinux:9 almalinux:10; do run "docker.io/library/$img" rpm; done

# Container image: first start initialises the volume, data survives a restart.
# TEST_IMAGE, not IMAGE: the release workflow uses that name for the image to
# publish, which does not exist yet when these tests run.
TEST_IMAGE=${TEST_IMAGE:-rustyrepo:$VERSION}
printf '%-34s ' "$TEST_IMAGE"
C=rr-pkgtest-$$
# Whether the output of a command contains a text. Not `command | grep -q`:
# grep stops reading at the first match, the command may then die of SIGPIPE,
# and with pipefail that is a failure although the text is there.
has() { # text command...
    local text=$1 out
    shift
    out=$("$@" 2>/dev/null) && [[ $out == *"$text"* ]]
}
ready() {
    for _ in $(seq 60); do
        $ENGINE exec $C rustyrepo health >/dev/null 2>&1 && return 0
        sleep 0.5
    done
    return 1
}
exec 9>"$WORK/trace"; BASH_XTRACEFD=9; set -x
if $ENGINE run -d --name $C -v $C:/var/lib/rustyrepo "$TEST_IMAGE" >/dev/null \
    && ready \
    && $ENGINE exec $C rustyrepo token create pkgtest --role viewer >/dev/null 2>&1 \
    && $ENGINE restart $C >/dev/null && ready \
    && has pkgtest $ENGINE exec $C rustyrepo token list \
    && has "configuration reloaded" $ENGINE exec $C rustyrepo reload \
    && has '"message":"configuration reloaded"' $ENGINE logs $C \
    && $ENGINE exec $C sh -c 'printf "repositories:\n  own:\n    type: deb\n    strategy: hosted\n" >/tmp/own.yaml \
        && RUSTYREPO_TOKEN=$(rustyrepo token create pkgadmin --role admin 2>/dev/null) rustyrepo --server http://127.0.0.1:8081 apply -f /tmp/own.yaml >/dev/null \
        && grep -q own /var/lib/rustyrepo/config/zz-rustyrepo-managed.yaml && rustyrepo reload >/dev/null' \
    && [ "$($ENGINE exec $C stat -c %a /var/lib/rustyrepo/secrets/master.key)" = 600 ]; then
    echo ok
else
    set +x
    # The last command of the trace is the one that failed.
    { $ENGINE logs $C 2>&1 | tail -20 || true; tail -4 "$WORK/trace"; } >"$WORK/log"
    echo FAILED; sed 's/^/    /' "$WORK/log"; FAILED=1
    annotate "container test" "$WORK/log"
fi
set +x
$ENGINE rm -f $C >/dev/null 2>&1 || true
$ENGINE volume rm $C >/dev/null 2>&1 || true
exit $FAILED
