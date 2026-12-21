#!/bin/sh
# Initialises the data volume on first start, then runs rustyrepo.
set -e
if [ "$1" = "serve" ] && [ ! -f /var/lib/rustyrepo/rustyrepo.db ]; then
    install -d -m 0700 /var/lib/rustyrepo/secrets
    rustyrepo init
fi
exec rustyrepo "$@"
