# shellcheck shell=bash
# $ENGINE may be "sudo docker": word splitting is wanted.
# shellcheck disable=SC2086
# Sourced by tests/compat/auth.sh and tests/ui/run.sh.
#
#   auth_stack_start openldap samba keycloak   # any subset
#   auth_stack_stop                            # call from the EXIT trap
#
# Needs ENGINE (container command) and WORK (a scratch directory). Exports
# RR_TEST_OPENLDAP_PORT, RR_TEST_OPENLDAP_LDAPS_PORT, RR_TEST_OPENLDAP_CA,
# RR_TEST_SAMBA_LDAPS_PORT, RR_TEST_SAMBA_CA and RR_TEST_KEYCLOAK for the
# services started. The Keycloak test realm allows redirects to
# http://127.0.0.1:18480; AUTH_STACK_REDIRECT_PORT changes that port.

AUTH_STACK_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
AUTH_STACK_PREFIX=rr-compat-$$
AUTH_STACK_STARTED=()

auth_stack_stop() {
    local s
    for s in "${AUTH_STACK_STARTED[@]}"; do
        $ENGINE rm -f "$AUTH_STACK_PREFIX-$s" >/dev/null 2>&1 || true
    done
}

_auth_port() { $ENGINE port "$AUTH_STACK_PREFIX-$1" "$2" | head -1 | sed 's/.*://'; }

_auth_wait() { # what, command...
    local what=$1
    shift
    for _ in $(seq 120); do
        "$@" >/dev/null 2>&1 && return 0
        sleep 2
    done
    echo "$what did not start" >&2
    return 1
}

auth_stack_start() {
    local s p=$AUTH_STACK_PREFIX
    for s in "$@"; do
        AUTH_STACK_STARTED+=("$s")
        case $s in
        openldap)
            $ENGINE build -q -t rr-test-openldap -f "$AUTH_STACK_DIR/openldap/Containerfile" "$AUTH_STACK_DIR/openldap" >/dev/null
            $ENGINE run -d --name $p-openldap -p 127.0.0.1::389 -p 127.0.0.1::636 rr-test-openldap >/dev/null
            ;;
        samba)
            $ENGINE build -q -t rr-test-samba -f "$AUTH_STACK_DIR/samba/Containerfile" "$AUTH_STACK_DIR/samba" >/dev/null
            $ENGINE run -d --name $p-samba --hostname dc1 --privileged -p 127.0.0.1::636 rr-test-samba >/dev/null
            ;;
        keycloak)
            # Copied: some container engines cannot see the home directory.
            mkdir -m 0755 "$WORK/realm"
            cp "$AUTH_STACK_DIR"/keycloak/*.json "$WORK/realm/"
            if [ -n "${AUTH_STACK_REDIRECT_PORT:-}" ]; then
                sed -i "s|http://127.0.0.1:18480/|http://127.0.0.1:$AUTH_STACK_REDIRECT_PORT/|g" "$WORK"/realm/*.json
            fi
            chmod 0755 "$WORK"
            chmod 0644 "$WORK"/realm/*
            $ENGINE run -d --name $p-keycloak -p 127.0.0.1::8080 \
                -e KC_BOOTSTRAP_ADMIN_USERNAME=admin -e KC_BOOTSTRAP_ADMIN_PASSWORD=admin \
                -v "$WORK/realm:/opt/keycloak/data/import:ro,z" \
                quay.io/keycloak/keycloak:26.0 start-dev --import-realm >/dev/null
            ;;
        *)
            echo "unknown service $s" >&2
            return 1
            ;;
        esac
    done
    for s in "$@"; do
        case $s in
        openldap)
            RR_TEST_OPENLDAP_PORT=$(_auth_port openldap 389/tcp)
            RR_TEST_OPENLDAP_LDAPS_PORT=$(_auth_port openldap 636/tcp)
            RR_TEST_OPENLDAP_CA=$WORK/openldap-ca.pem
            export RR_TEST_OPENLDAP_PORT RR_TEST_OPENLDAP_LDAPS_PORT RR_TEST_OPENLDAP_CA
            _auth_wait OpenLDAP $ENGINE exec $p-openldap ldapsearch -x -H ldapi:/// -b dc=example,dc=org -s base
            $ENGINE exec $p-openldap cat /certs/ca.pem >"$RR_TEST_OPENLDAP_CA"
            ;;
        samba)
            RR_TEST_SAMBA_LDAPS_PORT=$(_auth_port samba 636/tcp)
            RR_TEST_SAMBA_CA=$WORK/samba-ca.pem
            export RR_TEST_SAMBA_LDAPS_PORT RR_TEST_SAMBA_CA
            _auth_wait "Samba AD" $ENGINE exec $p-samba test -S /var/lib/samba/private/ldap_priv/ldapi
            _auth_wait "Samba AD" bash -c "echo | timeout 3 openssl s_client -connect 127.0.0.1:$RR_TEST_SAMBA_LDAPS_PORT"
            $ENGINE exec $p-samba cat /certs/ca.pem >"$RR_TEST_SAMBA_CA"
            ;;
        keycloak)
            RR_TEST_KEYCLOAK=http://127.0.0.1:$(_auth_port keycloak 8080/tcp)
            export RR_TEST_KEYCLOAK
            _auth_wait Keycloak curl -sf "$RR_TEST_KEYCLOAK/realms/rustyrepo/.well-known/openid-configuration"
            ;;
        esac
    done
}
