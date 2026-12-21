#!/bin/bash
# Real clients in containers against repositories published by rustyrepo:
# dnf (AlmaLinux 8/9/10, Fedora), zypper (openSUSE Leap) and apt (Debian
# 12/13, Ubuntu 24.04) with signature checks enabled.
#
# Repositories, built from tests/fixtures:
#   el9        rpm mirror (the vendor's signature)
#   el9-ours   rpm prune, re-signed with our key
#   combined   rpm rebuild from two remotes: merged comps and updateinfo
#   debian     deb mirror (the vendor's signature)
#   deb-ours   deb prune, re-signed with our key
#
#   tests/compat/clients.sh [client...]   (default: all; see CLIENTS below)
# ENGINE=podman|docker|"sudo docker" (default: podman, else docker).
# Containers use the host network to reach 127.0.0.1:$PORT.
set -euo pipefail
cd "$(dirname "$0")/../.."
ROOT=$(pwd)
ENGINE=${ENGINE:-$(command -v podman || command -v docker)}
PORT=${PORT:-18491}
declare -A CLIENTS=(
    [almalinux8]="almalinux:8 el"
    [almalinux9]="almalinux:9 el"
    [almalinux10]="almalinux:10 el"
    [fedora]="fedora:latest el"
    [leap]="opensuse/leap:15.6 suse"
    [debian12]="debian:12 apt"
    [debian13]="debian:13 apt"
    [ubuntu24]="ubuntu:24.04 apt"
)
WANT=("$@")
[ ${#WANT[@]} -gt 0 ] || mapfile -t WANT < <(printf '%s\n' "${!CLIENTS[@]}" | sort)

WORK=$(mktemp -d /tmp/rr-clients.XXXXXX)
SERVE_PID=
# shellcheck disable=SC2317 # called from the trap
cleanup() {
    if [ -n "$SERVE_PID" ]; then
        kill "$SERVE_PID" 2>/dev/null || true
        wait "$SERVE_PID" 2>/dev/null || true
    fi
    rm -rf "$WORK"
}
trap cleanup EXIT
if curl -s -o /dev/null "http://127.0.0.1:$PORT/"; then
    echo "port $PORT is in use" >&2
    exit 1
fi

cargo build -q --release -p rustyrepo
RR=$ROOT/target/release/rustyrepo
FIX=$ROOT/tests/fixtures
VENDOR_KEY=$FIX/keys/test-key.pub.asc

# A second rpm upstream for `combined`: one new package and its own comps.
mkdir -p "$WORK/vendor/Packages"
cp "$FIX/rpm/v2/Packages/hello-1.2-1.noarch.rpm" "$FIX/rpm/v2/Packages/secret-tool-3.1-1.x86_64.rpm" "$WORK/vendor/Packages/"
cat >"$WORK/comps.xml" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<comps>
  <group><id>vendor</id><name>Vendor tools</name><default>false</default><uservisible>true</uservisible>
    <packagelist><packagereq type="mandatory">secret-tool</packagereq></packagelist></group>
</comps>
EOF

cat >"$WORK/rustyrepo.toml" <<EOF
data_dir = "$WORK/data"
master_key = "$WORK/master.key"
[content]
listen = "127.0.0.1:$PORT"
[admin]
listen = "127.0.0.1:0"
EOF
cat >"$WORK/repos.toml" <<EOF
[[remote]]
name = "v1"
type = "rpm"
url = "file://$FIX/rpm/v1/"
gpg_keys = ["$VENDOR_KEY"]

[[remote]]
name = "v2"
type = "rpm"
url = "file://$FIX/rpm/v2/"
gpg_keys = ["$VENDOR_KEY"]

[[remote]]
name = "vendor"
type = "rpm"
url = "file://$WORK/vendor/"

[[remote]]
name = "deb"
type = "deb"
url = "file://$FIX/deb/v1/"
suites = ["stable"]
gpg_keys = ["$VENDOR_KEY"]

[[repository]]
name = "el9"
remotes = ["v2"]
publications = [{ path = "el9", follow = "latest" }]

[[repository]]
name = "el9-ours"
remotes = ["v2"]
strategy = "prune"
signing_key = "ours"
publications = [{ path = "el9-ours", follow = "latest" }]

[[repository]]
name = "combined"
remotes = ["v1", "vendor"]
strategy = "rebuild"
signing_key = "ours"
publications = [{ path = "combined", follow = "latest" }]

[[repository]]
name = "debian"
remotes = ["deb"]
publications = [{ path = "debian", follow = "latest" }]

[[repository]]
name = "deb-ours"
remotes = ["deb"]
strategy = "prune"
signing_key = "ours"
publications = [{ path = "deb-ours", follow = "latest" }]
EOF
export RUSTYREPO_CONFIG=$WORK/rustyrepo.toml
"$RR" init </dev/null >/dev/null
"$RR" createrepo -g "$WORK/comps.xml" "$WORK/vendor" >/dev/null
"$RR" key generate ours --uid "Rustyrepo Client Test <clients@example.invalid>" >/dev/null
"$RR" apply -f "$WORK/repos.toml" >/dev/null
"$RR" sync --all >"$WORK/sync.log" 2>&1 || { cat "$WORK/sync.log" >&2; exit 1; }
mkdir -p "$WORK/keys" "$WORK/scripts"
"$RR" key export ours >"$WORK/keys/ours.asc"
cp "$VENDOR_KEY" "$WORK/keys/vendor.asc"
"$RR" serve >"$WORK/serve.log" 2>&1 &
SERVE_PID=$!
for _ in $(seq 50); do
    curl -sf "http://127.0.0.1:$PORT/el9/repodata/repomd.xml" >/dev/null && break
    sleep 0.2
done

# The scripts run inside the containers; $1 is the content URL.
cat >"$WORK/scripts/el.sh" <<'EOF'
set -eux
U=$1
cat >/etc/yum.repos.d/rr.repo <<REPO
[rr-el9]
name=el9 (vendor signature)
baseurl=$U/el9/
gpgcheck=1
repo_gpgcheck=1
gpgkey=file:///keys/vendor.asc
[rr-el9-ours]
name=el9 (our signature)
baseurl=$U/el9-ours/
gpgcheck=1
repo_gpgcheck=1
gpgkey=file:///keys/ours.asc file:///keys/vendor.asc
[rr-combined]
name=combined
baseurl=$U/combined/
gpgcheck=1
repo_gpgcheck=1
gpgkey=file:///keys/ours.asc file:///keys/vendor.asc
REPO
R="--disablerepo=* --enablerepo=rr-el9 --assumeyes"
dnf $R install hello
rpm -q hello world
dnf $R remove hello world
dnf --disablerepo='*' --enablerepo=rr-el9-ours --assumeyes install hello
rpm -q hello-1.2
C="--disablerepo=* --enablerepo=rr-combined --assumeyes"
dnf $C group install vendor
rpm -q secret-tool-3.1
dnf $C updateinfo list --all | grep TEST-2026:0001
EOF
cat >"$WORK/scripts/suse.sh" <<'EOF'
set -eux
U=$1
zypper -n mr --disable --all
rpm --import /keys/vendor.asc /keys/ours.asc
zypper -n ar "$U/el9/" rr-el9
zypper -n ar "$U/el9-ours/" rr-el9-ours
zypper -n ar "$U/combined/" rr-combined
zypper -n ref
zypper -n in --repo rr-el9 hello
rpm -q hello world
zypper -n rm hello world
zypper -n in --repo rr-el9-ours hello
rpm -q hello-1.2
zypper -n in --repo rr-combined secret-tool
zypper -n lp --all | grep TEST-2026:0001
EOF
cat >"$WORK/scripts/apt.sh" <<'EOF'
set -eux
U=$1
mkdir -p /tmp/off
mv /etc/apt/sources.list.d/* /tmp/off/ 2>/dev/null || true
mv /etc/apt/sources.list /tmp/off/ 2>/dev/null || true
echo "deb [signed-by=/keys/vendor.asc] $U/debian stable main" >/etc/apt/sources.list.d/rr.list
apt-get update
apt-get install -y hello
dpkg -s hello world | grep -E '^(Package|Version):'
apt-get remove -y hello world
echo "deb [signed-by=/keys/ours.asc] $U/deb-ours stable main" >/etc/apt/sources.list.d/rr.list
apt-get update
apt-get install -y hello
dpkg -s hello | grep '^Version: 1.1'
EOF

declare -A RESULT
status=0
for c in "${WANT[@]}"; do
    read -r image kind <<<"${CLIENTS[$c]:-}"
    [ -n "${image:-}" ] || { echo "unknown client $c" >&2; exit 2; }
    echo "== $c ($image)"
    if $ENGINE run --rm --network host -v "$WORK/keys:/keys:ro" -v "$WORK/scripts:/scripts:ro" "$image" \
        bash /scripts/"$kind".sh "http://127.0.0.1:$PORT" >"$WORK/$c.log" 2>&1; then
        RESULT[$c]=ok
    else
        RESULT[$c]=FAILED
        status=1
        tail -25 "$WORK/$c.log" | sed "s/^/  $c: /"
    fi
done
echo
for c in "${WANT[@]}"; do printf '%-12s %s\n' "$c" "${RESULT[$c]}"; done
exit $status
