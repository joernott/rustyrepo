# shellcheck shell=sh
getent group rustyrepo >/dev/null || groupadd -r rustyrepo
getent passwd rustyrepo >/dev/null || \
    useradd -r -g rustyrepo -d /var/lib/rustyrepo -s /sbin/nologin -c "Rustyrepo" rustyrepo
exit 0
