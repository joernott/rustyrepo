#!/bin/sh
# Initialises the data volume on first start, then runs rustyrepo.
set -e
if [ "$1" = "serve" ] && [ ! -f /var/lib/rustyrepo/rustyrepo.db ]; then
    install -d -m 0700 /var/lib/rustyrepo/secrets
    rustyrepo init
fi
# Break-glass password from a secret file (e.g. /run/secrets/...), set at
# every start.
if [ "$1" = "serve" ] && [ -n "${RUSTYREPO_ROOT_PASSWORD_FILE:-}" ]; then
    rustyrepo root reset-password < "$RUSTYREPO_ROOT_PASSWORD_FILE" >/dev/null
fi
# Changes made in the web UI or through the API are written to the
# configuration directory; in the image that file is a link into the volume.
if [ "$1" = "serve" ]; then
    install -d -m 0750 /var/lib/rustyrepo/config 2>/dev/null || true
fi
exec rustyrepo "$@"
