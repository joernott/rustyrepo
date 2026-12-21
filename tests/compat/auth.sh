#!/bin/bash
# Starts the test directories (OpenLDAP, Samba AD DC) and the identity
# provider (Keycloak) in containers, runs the ignored compat tests against
# them and stops the containers again.
#   tests/compat/auth.sh [cargo test filter]
# ENGINE=podman|docker|"sudo docker" (default: podman, else docker).
set -euo pipefail
cd "$(dirname "$0")/../.."
ENGINE=${ENGINE:-$(command -v podman || command -v docker)}
WORK=$(mktemp -d)
# shellcheck source=tests/compat/auth/stack.sh
. tests/compat/auth/stack.sh
trap 'auth_stack_stop; rm -rf "$WORK"' EXIT

auth_stack_start openldap samba keycloak

cargo test -p rr-auth --test compat_ldap -- --ignored "$@"
cargo test -p rr-web --test compat_auth -- --ignored "$@"
