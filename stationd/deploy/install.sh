#!/bin/sh
# Usage: sh install.sh <ssh args...>
# Installs S96stationd and S71netblock, moves Bridge's hook out of the boot
# order and points chrony away from Yandex NTP.
set -eu
d=$(dirname "$0")
ssh "$@" 'mkdir -p /data/opt/netblock && cat >/data/opt/netblock/yandex-nets' <"$d/yandex-nets"
for s in S71netblock S96stationd; do
	ssh "$@" "set -eu
mount -o remount,rw /
trap 'sync; mount -o remount,ro /' EXIT
cat >/etc/init.d/$s
chmod 755 /etc/init.d/$s" <"$d/$s"
done
ssh "$@" 'set -eu
mount -o remount,rw /
trap "sync; mount -o remount,ro /" EXIT
sed -i "s/^pool ntp\.yantp\.net /pool ru.pool.ntp.org /" /etc/chrony.conf
if [ -f /etc/init.d/S96quasar-bridge ]; then
	mv /etc/init.d/S96quasar-bridge /etc/init.d/quasar-bridge
fi'
