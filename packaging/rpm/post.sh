# shellcheck shell=sh
install -d -o rustyrepo -g rustyrepo -m 0750 /var/lib/rustyrepo
install -d -o root -g rustyrepo -m 0750 /etc/rustyrepo
chgrp rustyrepo /etc/rustyrepo/conf.d /etc/rustyrepo/conf.d/00-rustyrepo.yaml 2>/dev/null || true
chmod 0750 /etc/rustyrepo/conf.d 2>/dev/null || true
chmod 0640 /etc/rustyrepo/conf.d/00-rustyrepo.yaml 2>/dev/null || true
# The daemon's own file in the configuration directory: changes made in
# the web UI or through the API are written to it.
M=/etc/rustyrepo/conf.d/zz-rustyrepo-managed.yaml
[ -e "$M" ] || : > "$M"
chown rustyrepo:rustyrepo "$M"
chmod 0640 "$M"
if [ ! -f /etc/rustyrepo/master.key ] || [ ! -f /var/lib/rustyrepo/rustyrepo.db ]; then
    /usr/bin/rustyrepo -c /etc/rustyrepo/conf.d init </dev/null >/dev/null
    chown root:rustyrepo /etc/rustyrepo/master.key
    chmod 0640 /etc/rustyrepo/master.key
    chown -R rustyrepo:rustyrepo /var/lib/rustyrepo
    echo "rustyrepo: initialised /var/lib/rustyrepo; back up /etc/rustyrepo/master.key."
    echo "rustyrepo: set the break-glass password with: rustyrepo root reset-password"
    echo "rustyrepo: start the daemon with: systemctl enable --now rustyrepo"
fi
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || true
    # $1 = 2 on upgrade
    if [ "$1" -ge 2 ]; then
        systemctl try-restart rustyrepo.service >/dev/null 2>&1 || true
    fi
fi
exit 0
