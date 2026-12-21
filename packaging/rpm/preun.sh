# shellcheck shell=sh
# $1 = 0 on erase
if [ "$1" -eq 0 ] && [ -d /run/systemd/system ]; then
    systemctl stop rustyrepo.service >/dev/null 2>&1 || true
    systemctl disable rustyrepo.service >/dev/null 2>&1 || true
fi
exit 0
