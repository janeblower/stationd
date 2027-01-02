#!/bin/sh
# Usage: sh test.sh   (Linux with busybox, dash and util-linux; no root)
# Runs the boot scripts in a fake root, under dash and under busybox ash, with
# busybox applets and stubs for whatever touches the system. `sleep` moves a
# fake clock, so minutes of a boot take a moment.
# shellcheck disable=SC2016,SC2034 # the stubs expand their variables later
set -u
here=$(cd "$(dirname "$0")" && pwd)
if [ $# = 0 ]; then
	sh "$0" dash &
	sh "$0" ash && wait $!
	exit
fi
kind=$1
B=$(mktemp -d)
export B
fails=0 count=0
trap 'pkill -KILL -f "$B/" 2>/dev/null; rm -rf "$B"' EXIT

mkdir "$B/bb" "$B/stub" "$B/pkg"
busybox --install -s "$B/bb"
# Not every build links itself.
ln -sf "$(command -v busybox)" "$B/bb/busybox"
if [ "$kind" = ash ]; then
	# ash prefers its applets to PATH, but not to functions.
	cat >"$B/stub/sh" <<-'EOT'
	#!/usr/bin/dash
	case $1 in -*) exec busybox ash "$@" ;; esac
	exec busybox ash -c '. "$B/functions"; . "$0"' "$@"
	EOT
	echo 'sh() { "$B/stub/sh" "$@"; }' >"$B/functions"
else
	printf '#!/bin/sh\nexec dash "$@"\n' | sed "s|dash|$(command -v dash)|" >"$B/stub/sh"
fi

# Every command that changes something is a step, at which $T/kill_at can pull
# the plug on its caller.
cat >"$B/step" <<'EOF2'
case ${0##*/} in
mount | umount | rm | mv | cp | mkdir | chmod | sync | reboot)
	n=$(($(cat "$T/step") + 1))
	echo $n >"$T/step"
	if [ "$n" = "$(cat "$T/kill_at" 2>/dev/null)" ]; then kill -KILL $PPID; exit 1; fi
	;;
esac
call() { echo "$*" >>"$T/calls"; }
# The rootfs is read-only until a remount, and nothing deletes a mounted file.
writable() {
	for f; do
		case $f in "$R"/etc/* | "$R"/system/*) [ "$(cat "$T/rootfs")" = rw ] || { call "read-only $f"; exit 1; } ;; esac
		if grep -q " $f\$" "$T/mounts"; then call "busy $f"; exit 1; fi
	done
}
EOF2
stub() {
	{ printf '#!/usr/bin/dash\n. "$B/step"\n'; cat; } >"$B/stub/$1"
	case $1 in *-*) ;; *) echo "$1() { \"\$B/stub/$1\" \"\$@\"; }" >>"$B/functions" ;; esac
}
stub mount <<'EOF2'
call "mount $*"
case $2 in
remount,*) echo "${2#remount,}" >"$T/rootfs" ;;
*) [ ! -e "$T/mount_fails" ] && echo "$3 $4" >>"$T/mounts" ;;
esac
EOF2
stub umount <<'EOF2'
grep -q " $1\$" "$T/mounts" || exit 1
grep -v " $1\$" "$T/mounts" >"$T/m"
cat "$T/m" >"$T/mounts"
EOF2
stub rm <<'EOF2'
writable "$@"
exec busybox rm "$@"
EOF2
stub mv <<'EOF2'
writable "$@"
exec busybox mv "$@"
EOF2
stub cp <<'EOF2'
for last; do :; done
writable "$last"
exec busybox cp "$@"
EOF2
stub mkdir <<'EOF2'
exec busybox mkdir "$@"
EOF2
stub chmod <<'EOF2'
exec busybox chmod "$@"
EOF2
stub sync </dev/null
stub reboot <<'EOF2'
call reboot
kill -KILL $PPID
EOF2
stub setsid <<'EOF2'
[ ! -e "$T/no_setsid" ] || { call "setsid $*"; exit 0; }
exec /usr/bin/setsid "$@"
EOF2
stub sleep <<'EOF2'
call "sleep $1"
read -r u _ <"$R/proc/uptime"
u=$((${u%.*} + $1 + $(cat "$T/skip" 2>/dev/null || echo 0)))
echo "$u.00 1" >"$R/proc/uptime.$$" && busybox mv "$R/proc/uptime.$$" "$R/proc/uptime"
beat() { busybox touch -d "@$((1000000 + u))" "$R/tmp/stationd/alive"; }
[ ! -e "$T/tick" ] || . "$T/tick"
busybox sleep 0.03
# Nothing runs on after a reset, or longer than the test wants.
if [ -s "$R/proc/sysrq-trigger" ] || [ "$u" -ge "$(cat "$T/until" 2>/dev/null || echo 100000)" ]; then kill -KILL $PPID; fi
exit 0
EOF2
stub ip <<'EOF2'
case $* in
route) [ -e "$T/no_gateway" ] || echo 'default via 192.168.1.1 dev wlan0  src 192.168.1.5  metric 3005' ;;
*wlan0*) [ -e "$T/no_address" ] || echo '    inet 192.168.1.5/24 brd 192.168.1.255 scope global wlan0' ;;
esac
EOF2
stub ping <<'EOF2'
[ ! -e "$T/no_ping" ]
EOF2
stub pidof <<'EOF2'
for p; do cat "$T/pid.$p" 2>/dev/null && found=1; done
[ -n "${found:-}" ]
EOF2
stub date <<'EOF2'
[ "$1" != -s ] || { call "date $*"; exit 0; }
exec busybox date "$@"
EOF2
stub dd <<'EOF2'
[ ! -e "$T/flash_stuck" ] || exec busybox sleep 30
exec busybox dd "$@"
EOF2
stub iptables <<'EOF2'
call "iptables $*"
case $1 in -C) [ -e "$T/jump4" ] ;; -I) echo 1 >"$T/jump4" ;; esac
EOF2
stub ip6tables <<'EOF2'
call "ip6tables $*"
case $1 in -N) [ ! -e "$T/chain6" ] && echo 1 >"$T/chain6" ;; -C) [ -e "$T/jump6" ] ;; -I) echo 1 >"$T/jump6" ;; esac
EOF2
stub iptables-restore <<'EOF2'
call "iptables-restore $*"
[ ! -e "$T/no_owner_match" ] && grep -q COMMIT
EOF2
stub uname <<'EOF2'
echo aarch64
EOF2
stub df <<'EOF2'
printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/data 9 9 %s 1%% /\n' "$(cat "$T/free" 2>/dev/null || echo 900000)"
EOF2
for s in chattr yandex-chrony; do echo "call $s \$*" | stub $s; done
stub chronyc <<'EOF2'
call "chronyc $*"
case $2 in
pool) [ ! -e "$T/chrony35" ] || { echo "Unrecognized command"; exit 1; } ;;
server) [ ! -e "$T/no_dns" ] || { echo "Invalid host/IP address"; exit 1; } ;;
esac
EOF2
chmod 755 "$B/stub"/*
# Always run in the background, and $! must be its process.
echo 'setsid() { exec "$B/stub/setsid" "$@"; }' >>"$B/functions"

# A stand-in for the binary: it keeps a helper in its group, as the real one does.
cat >"$B/stationd" <<'EOF2'
#!/usr/bin/dash
case $1 in
--version) echo "stationd test"; exit ;;
--probe) echo "нет облака"; exit "$(cat "$T/probe" 2>/dev/null || echo 0)" ;;
esac
echo "stationd $1" >>"$T/calls"
/usr/bin/dash -c 'trap "echo helper TERM >>\"$T/calls\"; exit" TERM; while :; do /usr/bin/sleep 0.05; done' "$1/releases/helper" &
[ ! -e "$T/crash" ] || { /usr/bin/sleep 0.1; exit 7; }
[ ! -e "$T/deaf_to_term" ] || trap '' TERM
while :; do /usr/bin/sleep 0.05; done
EOF2
sh "$here/package.sh" "$B/stationd" "$B/dist" >/dev/null || exit 1
(cd "$B/pkg" && busybox gunzip -c "$B"/dist/*.tar.gz | busybox tar -xf -) || exit 1

ok() { # what, condition; $st is the status of the command before
	st=$?
	count=$((count + 1))
	if eval "$2"; then return; fi
	fails=$((fails + 1))
	echo "FAIL $kind: $1"
	echo "  $2"
	sed 's/^/  | /' "$T/calls" "$D/boot.log" 2>/dev/null | tail -n 25
}

root() { # a fresh speaker with the stock firmware
	pkill -KILL -f "$B/r"
	export T="$B/t$1" R="$B/r$1" STATIOND_ROOT="$B/r$1"
	D=$R/data/opt/stationd init=$R/etc/init.d run=$R/tmp/stationd
	mkdir -p "$T" "$init" "$R/proc/net" "$R/proc/sys/vm" "$R/proc/sys/net/ipv4" "$R/tmp" "$R/data/quasar/data" \
		"$R/system/vendor/quasar" "$R/sys/class/net/wlan0" "$R/usr/share/unbound" "$R/etc/unbound" "$R/data/opt/backup"
	echo 0 >"$T/step"
	echo ro >"$T/rootfs"
	: >"$T/calls"
	: >"$T/mounts"
	echo '10.00 1' >"$R/proc/uptime"
	echo '  sl  local_address rem_address   st
   0: 00000000:08AE 00000000:0000 0A 00000000:00000000' >"$R/proc/net/tcp"
	: >"$R/proc/net/tcp6"
	echo 'IP address       HW type     Flags       HW address            Mask     Device' >"$R/proc/net/arp"
	: >"$R/proc/sysrq-trigger"
	echo up >"$R/sys/class/net/wlan0/operstate"
	echo 'network={' >"$R/data/wpa_supplicant.conf"
	echo account >"$R/data/quasar/account_storage.dat"
	echo 317 >"$T/pid.wpa_supplicant"
	echo 321 >"$T/pid.dhcpcd"
	printf 'server:\n\tusername: "nobody"\nforward-zone:\n\tname: "."\n' >"$R/usr/share/unbound/unbound.conf.head"
	for s in S40wifi S41dhcpcd S70unbound S97quasar; do script $s "stock $s"; done
	script S99zdropbear dropbear
}
script() { # init script, what it says when run
	printf '#!/bin/sh\necho "%s $1" >>"$T/ran"\n' "$2" >"$init/$1"
	chmod 755 "$init/$1"
}
old_stationd() {
	for s in S71netblock S95nomaind S96stationd S98watchdog; do script $s "old $s"; done
	mkdir -p "$D/bin" "$D/keys"
	echo '{"listen": 1}' >"$D/config.json"
}
hook() { cp "$here/S70zstationd" "$init/"; }
release() { # name: one that only says what is done with it
	mkdir -p "$D/releases/$1"
	printf '#!/bin/sh\necho "service %s $1" >>"$T/ran"\n' "$1" >"$D/releases/$1/service"
	chmod 755 "$D/releases/$1/service"
}
real_release() { mkdir -p "$D/releases" && cp -r "$B/pkg" "$D/releases/$1"; }
sut() { env PATH="$B/stub:$B/bb" "$B/stub/sh" "$@"; }
file() { cat "$D/$1" 2>/dev/null; }
called() { grep -q -- "$1" "$T/calls"; }
calls_of() { grep -c -- "$1" "$T/calls"; }
until_true() { i=0; until eval "$1" || [ $i -ge 200 ]; do sleep 0.05; i=$((i + 1)); done; }

boot() { # what rcS starts at Quasar's place and at the places of 0.4, in $started
	rm -rf "$run"
	: >"$T/mounts"
	: >"$T/ran"
	: >"$R/proc/sysrq-trigger"
	echo ro >"$T/rootfs"
	echo '10.00 1' >"$R/proc/uptime"
	touch "$T/no_setsid"
	for s in "$init"/S*; do
		if [ "$s" = "$init/S70zstationd" ]; then sut "$s" start; continue; fi
		as=$(grep " $s\$" "$T/mounts" | cut -d' ' -f1)
		[ -x "$s" ] && env PATH="$B/stub:$B/bb" "${as:-$s}" start
	done
	rm -f "$T/no_setsid"
	started=$(grep -vE 'stock S(4|7)|dropbear' "$T/ran" | tr '\n' ';')
	ok "SSH is started in every boot" 'grep -q dropbear "$T/ran"'
}
guard() {
	sut "$init/S70zstationd" guard
}
beating() { echo beat >"$T/tick"; }

root nodata
hook
rm -rf "$R/data/opt"
boot
ok "no directory: stock" '[ "$started" = "stock S97quasar start;" ] && [ ! -s "$T/mounts" ]'

root norelease
hook
old_stationd
boot
ok "no release before finished: the scripts of 0.4" '[ "$started" = "old S71netblock start;old S95nomaind start;old S96stationd start;stock S97quasar start;old S98watchdog start;" ]'
echo 1 >"$D/finished"
boot
ok "no release after finished: only Wi-Fi and SSH" '[ -z "$started" ] && grep -q "no release" "$D/boot.log"'
touch "$D/stock"
boot
ok "stock chosen: the hook does nothing" 'echo "$started" | grep -q "stock S97quasar" && [ ! -s "$T/mounts" ]'

root current
hook
old_stationd
release 1
echo 1 >"$D/current"
boot
ok "a release instead of Quasar and of 0.4" '[ "$started" = "service 1 start;" ] && [ "$(file boots)" = 1 ] && [ "$(cat "$run/release")" = 1 ]'
n=$(wc -l <"$T/mounts")
sut "$init/S70zstationd" start
ok "a second run in one boot mounts nothing" '[ "$(wc -l <"$T/mounts")" = "$n" ] && [ "$(file boots)" = 1 ]'
sut "$init/S70zstationd" stop
ok "stop does nothing" '[ "$(wc -l <"$T/mounts")" = "$n" ]'
for garbage in '' abc 08 -1 '1 2' 999999999999999999999; do
	echo "$garbage" >"$D/boots"
	boot
	ok "garbage in boots: '$garbage'" '[ "$started" = "service 1 start;" ] && [ "$(file boots)" = 1 ]'
done
touch "$T/mount_fails"
boot
ok "failed masks are logged" 'grep -q "not masked" "$D/boot.log"'
rm "$T/mount_fails"

root loop
hook
release 1
release 2
echo 2 >"$D/current"
echo 1 >"$D/previous"
seen=
for _ in 1 2 3 4; do boot; seen="$seen$started"; done
ok "after 3 bad boots the previous release once" '[ "$seen" = "service 2 start;service 2 start;service 2 start;service 1 start;" ] && [ ! -e "$run/bare" ]'
boot
ok "the previous one is bad too: bare, not the same circle again" '[ "$started" = "service 2 start;" ] && [ -e "$run/bare" ] && [ "$(file boots)" = 0 ]'
rm "$D/previous"
echo 3 >"$D/boots"
boot
ok "4th bad boot without previous: bare" '[ "$started" = "service 2 start;" ] && [ -e "$run/bare" ]'
boot
ok "bare is for one boot" '[ ! -e "$run/bare" ] && [ "$(file boots)" = 1 ]'
rm -rf "$D/releases/2"
echo 1 >"$D/previous"
boot
ok "current is gone: previous" '[ "$started" = "service 1 start;" ]'

root trial
hook
release 1
release 2
mkdir "$D/before"
echo old >"$D/before/config.json"
echo 1 >"$D/current"
for garbage in '' '../../x' 3 '2 1' 'a;b'; do
	echo "$garbage" >"$D/trial"
	boot
	ok "garbage in trial: '$garbage'" '[ "$started" = "service 1 start;" ] && [ ! -e "$D/trial" ] && [ ! -e "$D/trial.booted" ]'
done
echo 1 >"$D/trial.booted"
echo new >"$D/config.json"
boot
ok "trial.booted alone means nothing" '[ "$started" = "service 1 start;" ] && [ "$(file config.json)" = new ] && [ ! -e "$D/trial.booted" ]'
echo 0 >"$D/boots"
echo 2 >"$D/trial"
boot
ok "a trial boot, with its guard" '[ "$started" = "service 2 start;" ] && [ -e "$D/trial.booted" ] && called "setsid.*guard" && [ "$(file boots)" = 0 ]'
boot
ok "power cut in the trial: back, with the old config" '[ "$started" = "service 1 start;" ] && [ "$(file config.json)" = old ] && [ ! -e "$D/trial" ] && [ ! -e "$D/trial.booted" ]'
echo 2 >"$D/trial"
chmod a-w "$D"
boot 2>/dev/null
ok "a marker that cannot be written: no trial, there would be no way back" '[ "$started" = "service 1 start;" ]'
chmod u+w "$D"

armed() { # name, with current or not
	root "$1"
	hook
	old_stationd
	release 2
	mkdir "$D/before"
	cp "$D/config.json" "$D/before/"
	if [ -n "${2:-}" ]; then release 1; echo 1 >"$D/current"; fi
	echo 2 >"$D/trial"
	boot
	echo '{}' >"$D/config.json"
	beating
}
armed confirm
guard
ok "the first trial is confirmed" '[ "$(file current)" = 2 ] && [ ! -e "$D/trial" ] && [ ! -e "$D/trial.booted" ] && [ ! -e "$D/previous" ] && grep -q "service 2 finish" "$T/ran" && [ ! -s "$R/proc/sysrq-trigger" ]'
u=$(cut -d. -f1 "$R/proc/uptime")
ok "after a minute of health" '[ "$u" -ge 70 ] && [ "$u" -lt 120 ]'
boot
ok "and is started next time" '[ "$started" = "service 2 start;" ] && [ "$(file config.json)" = "{}" ]'

armed confirm2 current
echo 2222x >"$D/ssh.port"
guard
ok "an upgrade is confirmed" '[ "$(file current)" = 2 ] && [ "$(file previous)" = 1 ] && [ "$(file boots)" = 0 ]'

armed arp current
touch "$T/no_ping"
echo '192.168.1.1      0x1         0x2         aa:bb:cc:dd:ee:ff     *        wlan0' >>"$R/proc/net/arp"
guard
ok "a gateway that answers no ping but ARP" '[ "$(file current)" = 2 ]'

armed late current
echo 'if [ "$u" -ge 200 ]; then beat; fi' >"$T/tick"
guard
ok "a pulse that comes late" '[ "$(file current)" = 2 ]'

for cause in no_address no_gateway no_ping no_pulse no_ssh other_port flap; do
	for has in current ''; do
		armed "$cause$has" $has
		case $cause in
		no_pulse) rm "$T/tick" ;;
		no_ssh) : >"$R/proc/net/tcp" ;;
		other_port) echo 22 >"$D/ssh.port" ;;
		flap) echo 'beat; if [ $((u / 50 % 2)) = 0 ]; then touch "$T/no_address"; else busybox rm -f "$T/no_address"; fi' >"$T/tick" ;;
		no_ping) touch "$T/no_ping"; echo '192.168.1.1 0x1 0x0 00:00:00:00:00:00 * wlan0' >>"$R/proc/net/arp" ;;
		*) touch "$T/$cause" ;;
		esac
		guard
		until_true 'grep -q failed "$D/boot.log"'
		ok "$cause: reset" '[ "$(cat "$R/proc/sysrq-trigger")" = b ] && [ -e "$D/trial" ] && grep -q "trial 2 failed: " "$D/boot.log"'
		boot
		if [ -n "$has" ]; then want='service 1 start;'; else want='old S71netblock start;old S95nomaind start;old S96stationd start;stock S97quasar start;old S98watchdog start;'; fi
		ok "$cause: back" '[ "$started" = "$want" ] && [ "$(file config.json)" = "{\"listen\": 1}" ]'
	done
done

n=0
while :; do
	n=$((n + 1))
	armed "cut$n" current
	# Nothing before the confirmation changes anything.
	echo $(($(cat "$T/step") + n)) >"$T/kill_at"
	(guard; :) 2>/dev/null
	left=$([ -e "$D/trial" ] && echo 1)
	at=$(cat "$T/kill_at")
	busybox rm -f "$T/kill_at" "$T/tick"
	[ -n "$left" ] || cuts=${cuts:-$n}
	[ "$(cat "$T/step")" -ge "$at" ] && [ $n -lt 40 ] || break
	boot
	if [ "$(file current)" = 2 ]; then want='service 2 start;'; else want='service 1 start;'; fi
	ok "power cut at step $n of the confirmation: a release that works" '[ "$started" = "$want" ] && [ ! -e "$D/trial" ] && [ ! -e "$D/trial.booted" ]'
	ok "power cut at step $n: the config fits" '[ -z "$left" ] || [ "$(file config.json)" = "{\"listen\": 1}" ]'
done
ok "the cuts went through the whole confirmation" '[ "${cuts:-0}" -gt 4 ] && [ $n -lt 40 ]'

serve() { # a boot of the real thing
	root "$1"
	hook
	real_release 1
	mkdir -p "$run" "$D/log"
	echo 1 >"$D/current"
	echo 1 >"$D/finished"
	echo 1 >"$run/release"
	echo 2 >"$D/boots"
	: >"$R/data/chrony_is_enabled"
	beating
}
service() { sut "$D/releases/1/service" "$@"; }
session() { (service run; :) >/dev/null 2>&1; }

serve start
echo 4000000000 >"$R/data/quasar/data/monotonic_time"
service start
until_true 'called "stationd /"'
until_true 'service status >/dev/null'
until_true 'called "chronyc add pool"'
service status >"$T/status"
ok "started" '[ $st = 0 ] && called "stationd $D" && grep -q "panel: https://192.168.1.5:8080" "$T/status"'
ok "the firewall is up before stationd" '[ "$(grep -nE "ip6tables -I OUTPUT 1 -j netblock" "$T/calls" | cut -d: -f1)" -lt "$(grep -n "^stationd" "$T/calls" | cut -d: -f1)" ] && called "iptables-restore --noflush" && called "^iptables -I OUTPUT 1 -j netblock"'
ok "clock, memory, congestion control, time servers" 'called "date -s @4000000000" && [ "$(cat "$R/proc/sys/vm/overcommit_memory")" = 1 ] && [ "$(cat "$R/proc/sys/net/ipv4/tcp_congestion_control")" = bbr ] && called "chronyc add pool" && ! called yandex-chrony'
service start
sleep 0.3
ok "start twice: one stationd" '[ "$(calls_of "^stationd ")" = 1 ]'
service stop
until_true '! pkill -0 -f "$D/releases"'
ok "stopped, with its helpers" '! service status >/dev/null && ! pkill -0 -f "$D/releases" && called "helper TERM" && [ "$(file boots)" = 0 ]'
ok "Wi-Fi is not touched by a stop" '! grep -q S4 "$T/ran" 2>/dev/null'
service start
until_true '[ "$(calls_of "^stationd ")" = 2 ]'
service restart
until_true '[ "$(calls_of "^stationd ")" = 3 ]'
ok "restart" '[ "$(calls_of "^stationd ")" = 3 ] && [ "$(calls_of "^iptables -I")" = 1 ] && [ "$(calls_of "^ip6tables -I")" = 1 ]'
touch "$T/deaf_to_term"
service restart
until_true '[ "$(calls_of "^stationd ")" = 4 ]'
service stop
ok "a stationd deaf to TERM is killed" '! pkill -0 -f "$D/releases"'

echo abc | base64 | sed '1i -----BEGIN CERTIFICATE-----' >"$D/ui-tls.crt"
ok "status shows the fingerprint of the certificate" 'service status | grep -q "SHA-256: $(echo abc | sha256sum | cut -d" " -f1)"'
/usr/bin/dash -c '/usr/bin/sleep 60; :' hostapd &
echo $! >"$R/tmp/stationd-hostapd.pid"
service stop
ok "stop takes down an access point left behind" '! kill -0 $! 2>/dev/null'

serve chrony35
touch "$T/chrony35" "$T/no_dns"
echo 130 >"$T/until"
session
until_true '[ "$(calls_of "chronyc add server 3")" -ge 2 ]'
ok "time servers by name wait for DNS" '[ ! -e "$run/ntp" ] && called "^stationd "'
rm "$T/no_dns"
echo 200 >"$T/until"
session
until_true '[ -e "$run/ntp" ]'
ok "and are added once it is there" '[ -e "$run/ntp" ]'

serve notours
rm "$run/release"
ok "start in a boot of something else is refused" '! service start 2>/dev/null && ! called "^stationd "'

serve crash
touch "$T/crash"
echo 170 >"$T/until"
session
ok "a stationd that ends is started again, later and later" '[ "$(grep -oE "sleep (1|4|8|16|32)$" "$T/calls" | tr "\n" " ")" = "sleep 1 sleep 4 sleep 8 sleep 16 sleep 32 " ] && [ "$(calls_of "helper TERM")" -ge 5 ] && grep -q "exited (7)" "$D/log/stderr.log"'

serve hang
echo 'if [ "$u" -lt 100 ]; then beat; fi' >"$T/tick"
echo 300 >"$T/until"
session
until_true '[ -s "$D/log/hang.txt" ]'
ok "no pulse for 2 minutes: another stationd" '[ "$(calls_of "^stationd ")" = 2 ] && [ -s "$D/log/hang.txt" ] && ! called reboot'

serve deaf
rm "$T/tick"
session
ok "no pulse for 10 minutes: a reboot that counts" 'called reboot && [ -e "$run/bad" ]'
pkill -KILL -f "$R/"
service stop
ok "which the stop of rcK does not forgive" '[ "$(file boots)" = 2 ]'
boot
ok "so the next boot is the third" '[ "$(file boots)" = 3 ]'

serve hour
echo 58 >"$T/skip"
# The clock waits for the probe of the flash, or a busy computer looks like a stuck one.
echo 'beat; [ "$u" -gt 3500 ] || cat "$D/boots" >"$T/early"; while [ -e "$R/tmp/stationd/probing" ]; do busybox sleep 0.01; done' >"$T/tick"
echo 3900 >"$T/until"
export D
session
until_true '[ "$(file boots)" = 0 ]'
ok "an hour with a pulse forgives the boots" '[ "$(cat "$T/early")" = 2 ] && [ "$(file boots)" = 0 ]'

serve flash
touch "$T/flash_stuck"
session
ok "a stuck flash: panic" '[ "$(cat "$R/proc/sysrq-trigger")" = c ] && ! called reboot && [ "$(cut -d. -f1 "$R/proc/uptime")" -lt 200 ]'
serve full
echo 'exit 1' >"$B/full" && cp "$B/stub/dd" "$B/dd" && { sed '/exec busybox dd/d' "$B/dd"; echo 'exit 1'; } >"$B/stub/dd"
echo 400 >"$T/until"
session
cp "$B/dd" "$B/stub/dd"
ok "a full flash is no reason to reset" '[ ! -s "$R/proc/sysrq-trigger" ]'

serve bare
echo 1 >"$run/bare"
session
ok "bare: the firewall and the time but no stationd" '! called "^stationd " && called "iptables-restore --noflush" && called "chronyc add pool"'

serve nowifi
rm "$T/pid.wpa_supplicant"
service stop
ok "stop with no wpa_supplicant left brings Wi-Fi back" '[ "$(cat "$T/ran")" = "stock S40wifi restart
stock S41dhcpcd restart" ]'
echo 317 >"$T/pid.wpa_supplicant"
rm "$T/pid.dhcpcd" "$T/ran"
service stop
ok "stop with no dhcpcd left brings the address back" '[ "$(cat "$T/ran")" = "stock S41dhcpcd restart" ]'

serve readonly
rm -r "$D/log"
chmod a-w "$D"
echo 100 >"$T/until"
session
chmod u+w "$D"
ok "/data gone read-only: stationd runs without a log" 'called "^stationd " && [ ! -e "$D/log" ]'

serve nofirewall
touch "$T/no_owner_match"
echo 100 >"$T/until"
session
ok "no firewall: logged, and stationd runs" 'grep -q "firewall: IPv4" "$D/boot.log" && called "^stationd "'

dns() { # servers the router and the head gave
	serve "dns$1"
	conf=$R/etc/unbound/unbound.conf
	{ cat "$R/usr/share/unbound/unbound.conf.head"; echo '	forward-addr: "77.88.8.8"'; } >"$R/data/unbound.conf.head"
	cp "$R/data/unbound.conf.head" "$conf"
	for a in $2; do echo "	forward-addr: \"$a\""; done >>"$conf"
	echo 1 >"$run/bare"
	session
	servers=$(sed -n 's/.*forward-addr: "\(.*\)"/\1/p' "$conf" | tr '\n' ' ')
}
dns 1 '192.168.1.1 fd00::1 2a02:6b8::feed:0ff'
ok "DNS: the router's servers stay, Yandex goes" '[ "$servers" = "192.168.1.1 fd00::1 " ] && grep -q "S70unbound reload" "$T/ran" && ! grep -q forward-addr "$R/data/unbound.conf.head" && grep -q 77.88.8.8 "$R/data/unbound.conf.head.yandex"'
: >"$T/ran"
session
ok "DNS: no reload without a change" '[ ! -s "$T/ran" ] && grep -q 77.88.8.8 "$R/data/unbound.conf.head.yandex"'
dns 2 '77.88.8.1'
ok "DNS: a router that gives only Yandex: public servers" '[ "$servers" = "1.1.1.1 8.8.8.8 " ]'
cp "$R/usr/share/unbound/unbound.conf.head" "$conf"
session
servers=$(grep -c -e '"1.1.1.1"' -e '"8.8.8.8"' "$conf")
ok "DNS: a router that gives none: public servers" '[ "$servers" = 2 ]'
rm "$conf"
session
ok "DNS: before the first lease nothing is made up" '[ ! -e "$conf" ]'

serve finish
old_stationd
script quasar-bridge bridge
rm "$D/finished"
real_release 0
release 9
echo 0 >"$D/previous"
mkdir -p "$D/vqe-capture" "$D/nomaind/x" "$D/skills/mine"
touch "$D/mic-own" "$D/watchdog.boots" "$D/npu32" "$D/nomaind/config.json"
cfg=$R/system/vendor/quasar/quasar.cfg
backup=$R/data/opt/backup/quasar.cfg
echo '{"uniProxyUrl":"ws://127.0.0.1:8443/uni.ws","x":1}' >"$cfg"
cp "$cfg" "$backup.orig"
echo '{"uniProxyUrl" : "wss://stock/", "x" : 1}' >"$backup.pre-quasar-bridge"
boot
service finish
ok "finish with the masks mounted" '[ -z "$(ls "$init" | grep -E "S71|S95|S96|S98|bridge")" ] && ! called busy && [ -e "$D/finished" ]'
ok "finish: the rootfs is read-only again" '[ "$(cat "$T/rootfs")" = ro ] && ! called read-only'
ok "finish: quasar.cfg from the backup that is stock" 'cmp -s "$cfg" "$backup.pre-quasar-bridge"'
ok "finish: leftovers and old releases go, the rest stays" '[ "$(ls "$D/releases" | tr "\n" " ")" = "0 1 " ] && [ ! -e "$D/bin" ] && [ ! -e "$D/mic-own" ] && [ ! -e "$D/watchdog.boots" ] && [ ! -e "$D/npu32" ] && [ ! -e "$D/vqe-capture" ] && [ "$(ls "$D/nomaind")" = config.json ] && [ -d "$D/skills/mine" ] && [ -e "$D/config.json" ]'
ok "finish: ctl and the Wi-Fi regions" '[ "$(readlink -f "$D/ctl")" = "$(readlink -f "$D/releases/1/service")" ] && cmp -s "$here/regdb/regulatory.db" "$R/data/firmware/regulatory.db"'
rm "$backup.pre-quasar-bridge"
echo '{"uniProxyUrl" : "ws://127.0.0.1:8443/uni.ws", "x":1}' >"$cfg"
service finish
ok "finish: quasar.cfg without a stock backup" '[ "$(cat "$cfg")" = "{\"uniProxyUrl\" : \"wss://uniproxy.alice.yandex.net/uni.ws\", \"x\":1}" ]'

serve finishonce
rm "$D/finished"
echo 1 >"$run/bare"
session
until_true '[ -e "$D/finished" ]'
ok "a finish that was cut off is made up for" '[ -e "$D/finished" ] && [ "$(cut -d. -f1 "$R/proc/uptime")" -ge 70 ]'
rm "$D/finished"
echo 2 >"$D/trial"
session
until_true '[ "$(cut -d. -f1 "$R/proc/uptime")" -ge 130 ]'
ok "but not in a trial" '[ ! -e "$D/finished" ]'

unpack() { mkdir -p "$D" && cp -r "$B/pkg" "$D/new"; }
install() { env SSH_CONNECTION='192.168.1.9 50000 192.168.1.5 2222' PATH="$B/stub:$B/bb" "$B/stub/sh" "$D/new/install.sh" "$@"; }
tree() { (cd "$R" && find . -type f ! -path './proc/uptime*' -exec sha256sum {} + | sort -k2); }
ver=$(cat "$B/pkg/VERSION")

root install
old_stationd
unpack
tree >"$T/was"
install --check >"$T/out" 2>&1
ok "--check accepts and changes nothing" '[ $st = 0 ] && tree | cmp -s - "$T/was" && ! called reboot && ! grep -qE "НЕЛЬЗЯ|ВНИМАНИЕ" "$T/out"'
install >"$T/out" 2>&1
ok "the ssh session is told what to do" '[ $st = 0 ] && grep -q "Пароль панели: $(file keys/ui-password)" "$T/out" && grep -q "https://192.168.1.5:8080" "$T/out" && grep -q "вилку" "$T/out"'
until_true 'called reboot'
ok "installed: the next boot is a trial" 'called reboot && [ "$(file trial)" = "$ver" ] && cmp -s "$here/S70zstationd" "$init/S70zstationd" && [ "$(file ssh.port)" = 2222 ] && [ ! -e "$D/new" ]'
ok "secrets are for the owner only" '[ "$(stat -c %a "$D/keys/ui-password" "$D/wpa_supplicant.conf.bak" "$D/before" | tr "\n" " ")" = "600 600 700 " ]'
ok "what is needed to go back is kept" 'cmp -s "$D/config.json" "$D/before/config.json"'
ok "the rootfs is read-only again" '[ "$(cat "$T/rootfs")" = ro ] && ! called read-only'
ok "nothing that runs was touched" '! called iptables.-I && ! called "^iptables-restore --noflush" && [ ! -e "$T/ran" ]'
pkill -KILL -f "$R/"
unpack
echo 0 >"$T/calls"
install >"$T/out" 2>&1
until_true 'called reboot'
ok "again before the reboot: another release, one trial" '[ "$(file trial)" = "$ver-2" ] && [ -d "$D/releases/$ver" ]'
pkill -KILL -f "$R/"
echo 1 >"$D/trial.booted"
unpack
install >"$T/out" 2>&1
ok "refused while a trial runs" '[ $st = 1 ] && [ "$(file trial)" = "$ver-2" ] && [ -e "$D/before/config.json" ]'

root stockinstall
unpack
rm "$R/data/quasar/account_storage.dat"
echo '--updatesd' >"$R/system/vendor/quasar/launch.json"
echo 976 >"$T/pid.quasar_launcher2"
mkdir "$R/proc/976" "$R/proc/317"
stat_line() { echo "$1 (a b) c) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 $2 0 0" >"$R/proc/$1/stat"; }
stat_line 976 1037
stat_line 317 320
install >"$T/out" 2>&1
ok "a stock speaker: warned, installed" '[ $st = 0 ] && [ "$(grep -c ВНИМАНИЕ "$T/out")" = 2 ]'
until_true 'called reboot'
boot
ok "a stock speaker: the trial boots" 'echo "$started" | grep -qv quasar && [ "$(cat "$run/release")" = "$ver" ]'
pkill -KILL -f "$R/"

refuse() { # what is wrong, and how
	root "refuse$1"
	unpack
	eval "$2"
	tree >"$T/was"
	install >"$T/out" 2>&1
	ok "refused, nothing changed: $1" '[ $st = 1 ] && [ "$(grep -c НЕЛЬЗЯ "$T/out")" = 1 ] && tree | cmp -s - "$T/was" && ! called reboot'
}
refuse damaged 'echo x >>"$D/new/block.v4"'
refuse probe 'echo 1 >"$T/probe"'
refuse stock 'touch "$D/stock"'
refuse with-maind 'touch "$D/with-maind"'
refuse space 'echo 50000 >"$T/free"'
refuse quasar 'rm "$init/S97quasar"'
refuse s40 'rm "$init/S40wifi"'
refuse order 'echo 976 >"$T/pid.quasar_launcher2"; mkdir "$R/proc/976" "$R/proc/317"; stat_line 976 100; stat_line 317 200'
refuse offline 'echo down >"$R/sys/class/net/wlan0/operstate"'
refuse unsaved ': >"$R/data/wpa_supplicant.conf"'
refuse sshd 'rm "$init/S99zdropbear"; script S99ssh other'
refuse port ': >"$R/proc/net/tcp"'
refuse owner 'touch "$T/no_owner_match"'

for old in 0.4 release; do
	n=0
	while :; do
		n=$((n + 1))
		root "installcut$old$n"
		if [ $old = 0.4 ]; then
			old_stationd
			want='old S71netblock start;old S95nomaind start;old S96stationd start;stock S97quasar start;old S98watchdog start;'
		else
			hook
			echo '# older' >>"$init/S70zstationd"
			release 1
			echo 1 >"$D/current"
			echo '{}' >"$D/config.json"
			want='service 1 start;'
		fi
		unpack
		echo "$n" >"$T/kill_at"
		(install place; :) 2>/dev/null
		done=$(called reboot && echo 1)
		busybox rm -f "$T/kill_at"
		new=$([ -e "$D/trial" ] && echo 1)
		# The trial's own start is not of interest here.
		[ -z "$new" ] || release "$(cat "$D/trial")"
		boot
		[ -z "$new" ] || want="service $ver start;"
		ok "install over $old killed at step $n: the old boot or a whole trial" '[ "$started" = "$want" ]'
		[ -z "$done" ] && [ $n -lt 60 ] || break
	done
	ok "install over $old: the cuts went all the way" '[ $n -gt 12 ] && [ $n -lt 60 ]'
done

serve stock
old_stationd
rm "$D/finished" "$T/tick"
echo ours >"$R/data/unbound.conf.head"
echo yandex >"$R/data/unbound.conf.head.yandex"
sut "$D/releases/1/stock.sh" >/dev/null
ok "stock: the scripts of 0.4 go, DNS as it was" 'called reboot && [ ! -e "$init/S96stationd" ] && [ "$(cat "$R/data/unbound.conf.head")" = yandex ]'
boot
ok "stock: boots" '[ "$started" = "stock S97quasar start;" ]'
rm "$D/stock"
rm -rf "$D/releases/1"
release 1
boot
ok "stock: and back" '[ "$started" = "service 1 start;" ]'
serve purge
printf 'да\nнет\n' | sut "$D/releases/1/stock.sh" --purge >/dev/null
ok "purge: one yes is not enough" '[ ! -e "$init/S70zstationd" ] && [ -d "$D" ] && [ "$(cat "$T/rootfs")" = ro ]'
serve purge2
printf 'да\nда\n' | sut "$D/releases/1/stock.sh" --purge >/dev/null
ok "purge: two are" '[ ! -e "$D" ] && called reboot'

echo "$kind: $((count - fails)) of $count passed"
[ $fails = 0 ]
