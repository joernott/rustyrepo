#!/bin/sh
# Provisions the domain on first start (needs the runtime hostname and
# xattrs), then runs samba in the foreground.
set -eu
if [ ! -f /var/lib/samba/private/sam.ldb ]; then
    sh -x /setup/setup.sh
fi
exec samba --foreground --no-process-group
