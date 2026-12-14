#!/bin/sh
# Usage: sh install.sh [<ssh args...>]
# Installs S96stationd, S71netblock, S95nomaind and S98watchdog, the Wi-Fi regions,
# points aliced at stationd, moves a
# leftover Quasar Bridge hook out of the boot order and points chrony away
# from Yandex NTP. Without arguments it runs on
# the speaker itself; with ssh arguments it copies itself there and runs.
set -eu
d=$(dirname "$0")
if [ $# -gt 0 ]; then
	tar -cf - -C "$d" install.sh S71netblock S95nomaind S96stationd S98watchdog yandex-nets regdb |
		ssh "$@" 'set -e; t=/tmp/stationd-deploy; rm -rf $t; mkdir $t; tar -xf - -C $t
trap "rm -rf $t" EXIT
sh $t/install.sh'
	exit
fi
mkdir -p /data/opt/netblock
cat "$d/yandex-nets" >/data/opt/netblock/yandex-nets
# The kernel's firmware path: stationd loads the Wi-Fi regions from it.
# Signed by the key the kernel holds (sforshee), not by newer releases' one.
mkdir -p /data/firmware
cp "$d/regdb/regulatory.db" "$d/regdb/regulatory.db.p7s" /data/firmware/
mount -o remount,rw /
trap 'sync; mount -o remount,ro /' EXIT
for s in S71netblock S95nomaind S96stationd S98watchdog; do
	cat "$d/$s" >/etc/init.d/$s
	chmod 755 /etc/init.d/$s
done
sed -i "s/^pool ntp\.yantp\.net /pool ru.pool.ntp.org /" /etc/chrony.conf
if [ -f /etc/init.d/S96quasar-bridge ]; then
	mv /etc/init.d/S96quasar-bridge /etc/init.d/quasar-bridge
fi

# Point aliced at stationd. The stock file is pretty-printed JSON, an edited
# one compact; no jq on the speaker, so sed plus a check of the result.
cfg=/system/vendor/quasar/quasar.cfg
orig=/data/opt/backup/quasar.cfg.orig
want='"uniProxyUrl":"ws://127.0.0.1:8443/uni.ws"'
quic='"uniProxyQuicUrl"[[:space:]]*:[[:space:]]*"[^"]'
mkdir -p /data/opt/backup
[ -f "$orig" ] || cp "$cfg" "$orig"
if ! grep -qF "$want" "$cfg" || grep -q "$quic" "$cfg"; then
	new=/tmp/quasar.cfg.stationd
	sed -e "s#\"uniProxyUrl\"[[:space:]]*:[[:space:]]*\"[^\"]*\"#$want#" \
		-e 's#"uniProxyQuicUrl"[[:space:]]*:[[:space:]]*"[^"]*"#"uniProxyQuicUrl":""#' "$cfg" >"$new"
	if [ "$(grep -o '"uniProxyUrl"' "$new" | wc -l)" -ne 1 ] || ! grep -qF "$want" "$new" || grep -q "$quic" "$new"; then
		rm -f "$new"
		echo "install.sh: unexpected uniProxyUrl layout in $cfg, left unchanged" >&2
		exit 1
	fi
	cat "$new" >"$cfg"
	rm -f "$new"
	echo "install.sh: aliced now uses stationd; reboot to apply"
fi
