#!/bin/bash
# $ENGINE may be "sudo docker": word splitting is wanted.
# shellcheck disable=SC2086
# Starts the test directories (OpenLDAP, Samba AD DC) and the identity
# provider (Keycloak) in containers, runs the ignored compat tests against
# them and stops the containers again.
#   tests/compat/auth.sh [cargo test filter]
# ENGINE=podman|docker|"sudo docker" (default: podman, else docker).
set -euo pipefail
cd "$(dirname "$0")/../.."
ENGINE=${ENGINE:-$(command -v podman || command -v docker)}
HERE=tests/compat/auth
WORK=$(mktemp -d)
P=rr-compat-$$
trap '$ENGINE rm -f $P-openldap $P-samba $P-keycloak >/dev/null 2>&1; rm -rf "$WORK"' EXIT

$ENGINE build -q -t rr-test-openldap -f $HERE/openldap/Containerfile $HERE/openldap >/dev/null
$ENGINE build -q -t rr-test-samba -f $HERE/samba/Containerfile $HERE/samba >/dev/null
$ENGINE run -d --name $P-openldap -p 127.0.0.1::389 -p 127.0.0.1::636 rr-test-openldap >/dev/null
$ENGINE run -d --name $P-samba --hostname dc1 --privileged -p 127.0.0.1::636 rr-test-samba >/dev/null
# Copied: some container engines cannot see the home directory.
mkdir -m 0755 "$WORK/realm" && cp $HERE/keycloak/*.json "$WORK/realm/" && chmod 0755 "$WORK" && chmod 0644 "$WORK"/realm/*
$ENGINE run -d --name $P-keycloak -p 127.0.0.1::8080 \
    -e KC_BOOTSTRAP_ADMIN_USERNAME=admin -e KC_BOOTSTRAP_ADMIN_PASSWORD=admin \
    -v "$WORK/realm:/opt/keycloak/data/import:ro,z" \
    quay.io/keycloak/keycloak:26.0 start-dev --import-realm >/dev/null

port() { $ENGINE port "$1" "$2" | head -1 | sed 's/.*://'; }
RR_TEST_OPENLDAP_PORT=$(port $P-openldap 389/tcp)
RR_TEST_OPENLDAP_LDAPS_PORT=$(port $P-openldap 636/tcp)
RR_TEST_SAMBA_LDAPS_PORT=$(port $P-samba 636/tcp)
RR_TEST_KEYCLOAK=http://127.0.0.1:$(port $P-keycloak 8080/tcp)
export RR_TEST_OPENLDAP_PORT RR_TEST_OPENLDAP_LDAPS_PORT RR_TEST_SAMBA_LDAPS_PORT RR_TEST_KEYCLOAK
export RR_TEST_OPENLDAP_CA=$WORK/openldap-ca.pem RR_TEST_SAMBA_CA=$WORK/samba-ca.pem

wait_for() { # what, command...
    local what=$1; shift
    for _ in $(seq 120); do "$@" >/dev/null 2>&1 && return 0; sleep 2; done
    echo "$what did not start" >&2; return 1
}
wait_for OpenLDAP $ENGINE exec $P-openldap ldapsearch -x -H ldapi:/// -b dc=example,dc=org -s base
wait_for "Samba AD" $ENGINE exec $P-samba test -S /var/lib/samba/private/ldap_priv/ldapi
wait_for "Samba AD" bash -c "echo | timeout 3 openssl s_client -connect 127.0.0.1:$RR_TEST_SAMBA_LDAPS_PORT"
wait_for Keycloak curl -sf "$RR_TEST_KEYCLOAK/realms/rustyrepo/.well-known/openid-configuration"
$ENGINE exec $P-openldap cat /certs/ca.pem > "$RR_TEST_OPENLDAP_CA"
$ENGINE exec $P-samba cat /certs/ca.pem > "$RR_TEST_SAMBA_CA"

cargo test -p rr-auth --test compat_ldap -- --ignored "$@"
cargo test -p rr-web --test compat_auth -- --ignored "$@"
