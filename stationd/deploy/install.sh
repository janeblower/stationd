#!/bin/sh
# Usage: sh install.sh [<ssh args...>]
# Installs S96stationd and S71netblock, moves Bridge's hook out of the boot
# order and points chrony away from Yandex NTP. Without arguments it runs on
# the speaker itself; with ssh arguments it copies itself there and runs.
set -eu
d=$(dirname "$0")
if [ $# -gt 0 ]; then
	tar -cf - -C "$d" install.sh S71netblock S96stationd yandex-nets |
		ssh "$@" 'set -e; t=/tmp/stationd-deploy; rm -rf $t; mkdir $t; tar -xf - -C $t
trap "rm -rf $t" EXIT
sh $t/install.sh'
	exit
fi
mkdir -p /data/opt/netblock
cat "$d/yandex-nets" >/data/opt/netblock/yandex-nets
mount -o remount,rw /
trap 'sync; mount -o remount,ro /' EXIT
for s in S71netblock S96stationd; do
	cat "$d/$s" >/etc/init.d/$s
	chmod 755 /etc/init.d/$s
done
sed -i "s/^pool ntp\.yantp\.net /pool ru.pool.ntp.org /" /etc/chrony.conf
if [ -f /etc/init.d/S96quasar-bridge ]; then
	mv /etc/init.d/S96quasar-bridge /etc/init.d/quasar-bridge
fi
