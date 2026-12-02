#!/bin/sh
# Usage: sh install.sh <ssh args...>
# Installs S96stationd and moves Bridge's hook out of the boot order.
set -eu
ssh "$@" 'set -eu
mount -o remount,rw /
trap "sync; mount -o remount,ro /" EXIT
cat >/etc/init.d/S96stationd
chmod 755 /etc/init.d/S96stationd
if [ -f /etc/init.d/S96quasar-bridge ]; then
	mv /etc/init.d/S96quasar-bridge /etc/init.d/quasar-bridge
fi' <"$(dirname "$0")/S96stationd"
