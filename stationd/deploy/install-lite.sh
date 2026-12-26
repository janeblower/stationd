#!/bin/sh
# Permanent installer for native stationd on Yandex Station Lite (yandexmicro).
# Uses gzip over SSH (no sftp-server required for Dropbear), keeps S99zdropbear,
# S49teeinit (keymaster_svc), bluetoothd, and bluealsa untouched, remounts /
# back to read-only immediately after installing init scripts, and keeps safe
# automatic + manual rollback to stock maind.
#
# Usage:
#   [CONFIG_SRC=config.json] ./deploy/install-lite.sh root@<speaker-ip> [--force-config]
# CONFIG_SRC is needed if the speaker has no config.json yet.
set -eu

HOST=""
FORCE_CONFIG=0
for arg in "$@"; do
	case "$arg" in
	--force-config) FORCE_CONFIG=1 ;;
	*) HOST="$arg" ;;
	esac
done

if [ -z "$HOST" ]; then
	echo "usage: $0 root@<speaker-ip> [--force-config]" >&2
	exit 1
fi

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
STATIOND_BIN="${STATIOND_BIN:-$REPO_ROOT/target/aarch64-unknown-linux-musl/release/stationd.stripped}"
VQE_BIN="${VQE_BIN:-$REPO_ROOT/../vqe-capture/vqe-capture-armhf}"
CONFIG_SRC="${CONFIG_SRC:-$SCRIPT_DIR/yandexmicro-native.json}"
S95_SRC="$SCRIPT_DIR/S95nomaind-lite"
S96_SRC="$SCRIPT_DIR/S96stationd-lite"

for f in "$STATIOND_BIN" "$VQE_BIN" "$S95_SRC" "$S96_SRC"; do
	if [ ! -f "$f" ]; then
		echo "error: missing required file: $f" >&2
		exit 1
	fi
done

PUSH_CONFIG=$FORCE_CONFIG
have_config=$(ssh "$HOST" "[ -f /data/opt/stationd/config.json ] && echo yes || echo no")
[ "$have_config" = yes ] || PUSH_CONFIG=1
if [ "$PUSH_CONFIG" -eq 1 ] && [ ! -f "$CONFIG_SRC" ]; then
	echo "error: no config to install: set CONFIG_SRC to a stationd config.json with platform.own" >&2
	exit 1
fi

push_file() {
	src="$1"
	dst="$2"
	mode="$3"
	gzip -1 -c "$src" | ssh "$HOST" "gzip -d > '$dst.new' && chmod '$mode' '$dst.new' && mv -f '$dst.new' '$dst'"
}

echo "==> Preparing /data/opt/stationd on $HOST"
ssh "$HOST" "mkdir -p /data/opt/stationd/bin /data/opt/stationd/vqe-capture /data/opt/stationd/log /tmp/stationd"

echo "==> Uploading binaries and config"
push_file "$STATIOND_BIN" "/data/opt/stationd/bin/stationd" 755
push_file "$VQE_BIN" "/data/opt/stationd/vqe-capture/vqe-capture" 755

if [ "$PUSH_CONFIG" -eq 1 ]; then
	push_file "$CONFIG_SRC" "/data/opt/stationd/config.json" 644
else
	echo "    keeping existing /data/opt/stationd/config.json (pass --force-config to overwrite)"
fi

echo "==> Installing /etc/init.d/S95nomaind-lite and S96stationd-lite (remount / rw -> ro)"
ssh "$HOST" "mount -o remount,rw /"
install_ok=1
push_file "$S95_SRC" "/etc/init.d/S95nomaind-lite" 755 || install_ok=0
push_file "$S96_SRC" "/etc/init.d/S96stationd-lite" 755 || install_ok=0
ssh "$HOST" "sync && mount -o remount,ro /"
if [ "$install_ok" -ne 1 ]; then
	echo "error: failed to install init scripts (rootfs remounted ro)" >&2
	exit 1
fi

echo "==> Stopping existing stationd / vqe-capture / quasar_launcher2"
ssh "$HOST" '
	[ -x /etc/init.d/S96stationd-lite ] && /etc/init.d/S96stationd-lite stop || true
	if [ -f /tmp/nomaind.pid ]; then
		p=$(cat /tmp/nomaind.pid 2>/dev/null)
		[ -n "$p" ] && kill -TERM -"$p" 2>/dev/null || true
		rm -f /tmp/nomaind.pid
	fi
	killall stationd vqe-capture quasar_launcher2 2>/dev/null || true
	sleep 2
	killall -9 maind 2>/dev/null || true
'

echo "==> Starting S95nomaind-lite and S96stationd-lite"
ssh "$HOST" "rm -f /data/opt/stationd/with-maind /data/opt/stationd/nomaind.stock-once && /etc/init.d/S95nomaind-lite start && sleep 2 && /etc/init.d/S96stationd-lite start"

sleep 4
echo "==> Status check"
ssh "$HOST" "/etc/init.d/S95nomaind-lite status; echo '---'; /etc/init.d/S96stationd-lite status; echo '---'; grep ' / ' /proc/mounts"

echo ""
echo "Installed. To roll back to stock maind at any time:"
echo "  ssh $HOST 'touch /data/opt/stationd/with-maind && /etc/init.d/S95nomaind-lite rollback'"
