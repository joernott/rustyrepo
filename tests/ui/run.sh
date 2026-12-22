#!/bin/bash
# Browser tests of the web UI: starts OpenLDAP and Keycloak (see
# tests/compat/auth/stack.sh), a daemon with LDAP and OIDC login on
# 127.0.0.1:18480 (content: 18481) and runs the Playwright tests in
# tests/ui/specs against it.
#   tests/ui/run.sh [playwright options, e.g. a spec file or --headed]
# RR_UI_PORT, RR_UI_CONTENT_PORT and RR_UI_OPENAPI_PORT (default: RR_UI_PORT + 2)
# choose other ports.
# ENGINE=podman|docker|"sudo docker" (default: podman, else docker).
# Needs Node.js; installs Playwright and Chromium on the first run.
set -euo pipefail
cd "$(dirname "$0")/../.."
ROOT=$(pwd)
ENGINE=${ENGINE:-$(command -v podman || command -v docker)}
PORT=${RR_UI_PORT:-18480}
CONTENT_PORT=${RR_UI_CONTENT_PORT:-18481}
OPENAPI_PORT=${RR_UI_OPENAPI_PORT:-$((PORT + 2))}
# The Keycloak test realm must allow the redirect back to this port.
export AUTH_STACK_REDIRECT_PORT=$PORT
WORK=$(mktemp -d)
SERVE_PID=
# shellcheck source=tests/compat/auth/stack.sh
. tests/compat/auth/stack.sh
# shellcheck disable=SC2317 # called from the trap
cleanup() {
    if [ -n "$SERVE_PID" ]; then
        kill "$SERVE_PID" 2>/dev/null || true
        wait "$SERVE_PID" 2>/dev/null || true
    fi
    auth_stack_stop
    rm -rf "$WORK"
}
trap cleanup EXIT

for p in "$PORT" "$CONTENT_PORT" "$OPENAPI_PORT"; do
    if curl -s -o /dev/null "http://127.0.0.1:$p/"; then
        echo "port $p is in use (set RR_UI_PORT and RR_UI_CONTENT_PORT)" >&2
        exit 1
    fi
done

cargo build -q -p rustyrepo
RR=$ROOT/target/debug/rustyrepo

auth_stack_start openldap keycloak

# Upstream repositories the tests point remotes at.
mkdir -p "$WORK/upstream"
cp -r tests/fixtures/rpm/v1 tests/fixtures/rpm/v2 "$WORK/upstream/"
printf 'admin-secret\n' >"$WORK/ldap.pw"
printf 'rustyrepo-test-secret\n' >"$WORK/oidc.secret"
cat >"$WORK/rustyrepo.toml" <<EOF
data_dir = "$WORK/data"
master_key = "$WORK/master.key"

[content]
listen = "127.0.0.1:$CONTENT_PORT"

[admin]
listen = "127.0.0.1:$PORT"

[openapi]
listen = "127.0.0.1:$OPENAPI_PORT"

[auth]
public_url = "http://127.0.0.1:$PORT"
secure_cookies = false
max_failures = 50

[auth.ldap]
kind = "openldap"
urls = ["ldap://127.0.0.1:$RR_TEST_OPENLDAP_PORT"]
starttls = true
ca_file = "$RR_TEST_OPENLDAP_CA"
bind_dn = "cn=admin,dc=example,dc=org"
bind_password_file = "$WORK/ldap.pw"
user_base = "ou=people,dc=example,dc=org"
roles = { admin = ["rr-admins"], operator = ["rr-operators"], viewer = ["staff"] }

[auth.oidc]
issuer = "$RR_TEST_KEYCLOAK/realms/rustyrepo"
client_id = "rustyrepo"
client_secret_file = "$WORK/oidc.secret"
display_name = "Keycloak"
roles = { admin = ["/rr-admins"], operator = ["rr-operators"] }
EOF
export RUSTYREPO_CONFIG=$WORK/rustyrepo.toml
"$RR" init </dev/null >/dev/null
printf 'root-password-for-ui-tests\n' | "$RR" root reset-password >/dev/null
"$RR" serve >"$WORK/serve.log" 2>&1 &
SERVE_PID=$!
for _ in $(seq 50); do
    curl -sf "http://127.0.0.1:$PORT/readyz" >/dev/null && break
    sleep 0.2
done

cd tests/ui
[ -d node_modules/@playwright/test ] || npm ci --no-audit --no-fund
npx playwright install chromium >/dev/null
export RR_UI_OPENAPI=http://127.0.0.1:$OPENAPI_PORT RR_UI_BASE=http://127.0.0.1:$PORT RR_UI_CONTENT=http://127.0.0.1:$CONTENT_PORT RR_UI_UPSTREAM=$WORK/upstream RR_UI_ROOT_PASSWORD=root-password-for-ui-tests
export RR_UI_GPG_KEY=$ROOT/tests/fixtures/keys/test-key.pub.asc RR_UI_FIXTURES=$ROOT/tests/fixtures
status=0
npx playwright test "$@" || status=$?
if [ $status -ne 0 ]; then
    echo "--- daemon log (last 60 lines)" >&2
    tail -60 "$WORK/serve.log" >&2
fi
exit $status
