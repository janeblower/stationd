#!/bin/sh
# Usage, on the speaker, from the unpacked archive: sh install.sh [--check]
# Only chooses what the next boot starts: no running process, firewall rule or
# Wi-Fi setting is touched, so a failure leaves the speaker as it was.
# --check prints the report and stops.
# A prefix for the paths below, for tests.
root=${STATIOND_ROOT:-}
d=$root/data/opt/stationd
init=$root/etc/init.d
quasar=$root/system/vendor/quasar
here=$(dirname "$(readlink -f "$0")")
wpa=$root/bkupgrade/data/wpa_supplicant.conf
[ -d "$root/bkupgrade" ] || wpa=$root/data/wpa_supplicant.conf
# ssh sets SSH_CONNECTION: client, its port, our address, our port.
# shellcheck disable=SC2086
set -- "${1:-}" ${SSH_CONNECTION:-}
port=${5:-2222}
PATH=$PATH:/usr/sbin:/sbin

ok() { echo "  есть: $*"; }
no() { echo "НЕЛЬЗЯ: $*"; refused=1; }
warn() { echo "ВНИМАНИЕ: $*"; }
check() {
	what=$1
	shift
	if "$@" >/dev/null 2>&1; then ok "$what"; else no "нет: $what"; fi
}

free_kb() { df -kP "$1" | awk 'NR == 2 { print $4 }'; }
# In clock ticks since boot, of the oldest process with this name.
started() {
	for p in $(pidof "$@"); do sed 's/.*) //' "$root/proc/$p/stat" | cut -d' ' -f20; done | sort -n | head -n 1
}
listens() { grep -q ":$(printf %04X "$port") 0*:0000 0A" "$root/proc/net/tcp" "$root/proc/net/tcp6"; }
sums() { (cd "$here" && sha256sum -c SHA256SUMS); }
quasar_script() { for s in "$init"/S9?quasar; do [ -e "$s" ] && return; done; }
rules() { iptables-restore --test --noflush <"$here/block.v4"; }
scripts() { for s in S70zstationd service stock.sh; do sh -n "$here/$s" || return; done; }

preflight() {
	refused=
	check "архив цел" sums
	check "процессор aarch64" [ "$(uname -m)" = aarch64 ]
	check "stationd запускается" "$here/bin/stationd" --version
	if probe=$("$here/bin/stationd" --probe "$d" 2>&1); then ok "stationd --probe"; else no "stationd --probe не прошёл"; fi
	printf '%s\n' "$probe" | sed 's/^/    /'
	check "скрипты читаются" scripts
	[ ! -e "$d/stock" ] || no "выбрана штатная прошивка: сначала rm $d/stock"
	[ ! -e "$d/with-maind" ] || no "выбрана работа с maind: сначала rm $d/with-maind"
	if [ -e "$d/trial" ] && [ -e "$d/trial.booted" ]; then no "идёт проба прошлой установки: повторите через 10 минут или после перезагрузки"; fi
	check "80 МБ на /data" [ "$(free_kb "$root/data")" -ge 81920 ]
	check "1 МБ на /" [ "$(free_kb "$root/")" -ge 1024 ]
	check "скрипт Quasar в $init" quasar_script
	check "S40wifi" [ -e "$init/S40wifi" ]
	check "S41dhcpcd" [ -e "$init/S41dhcpcd" ]
	quasar_at=$(started quasar_launcher2 quasar_launcher)
	if [ -n "$quasar_at" ]; then
		wifi_at=$(started wpa_supplicant)
		if [ -n "$wifi_at" ] && [ "$wifi_at" -lt "$quasar_at" ]; then
			ok "Wi-Fi поднимается раньше Quasar"
		else
			no "Wi-Fi запущен позже Quasar и может зависеть от него; перезагрузите колонку и повторите"
		fi
	fi
	check "wlan0 в сети" grep -qx up "$root/sys/class/net/wlan0/operstate"
	check "сеть Wi-Fi сохранена" grep -q 'network=' "$wpa"
	check "автозапуск SSH в $init" grep -qE 'dropbear|sshd' "$init"/S*
	check "SSH на порту $port" listens
	check "правила iptables" rules
	check "ip6tables" ip6tables -S OUTPUT
	[ -s "$root/data/quasar/account_storage.dat" ] ||
		warn "колонка не привязана: для Алисы сначала привяжите колонку в приложении"
	if grep -q -- --updatesd "$quasar/launch.json" && ! grep -q 'disabled by' "$quasar/device_ota_update.sh"; then
		warn "штатные обновления включены: в штатной прошивке они могут стереть stationd и SSH"
	fi
	[ -z "$refused" ]
}

say() { echo "установка: $*" >>"$d/boot.log"; }
die() { say "не удалось: $*"; exit 1; }

write_hook() {
	new=$d/releases/$v/S70zstationd
	hook=$init/S70zstationd
	cmp -s "$new" "$hook" && [ -x "$hook" ] && return
	trap 'rm -f "$init/.S70z.new"; sync; mount -o remount,ro /' EXIT
	trap 'exit 1' HUP INT TERM
	# rcS skips dotfiles.
	mount -o remount,rw / && cp "$new" "$init/.S70z.new" && chmod 755 "$init/.S70z.new" && sync &&
		cmp -s "$new" "$init/.S70z.new" && mv "$init/.S70z.new" "$hook" || die "загрузочный скрипт"
	sync
	mount -o remount,ro /
	trap - EXIT
	cmp -s "$new" "$hook" || die "загрузочный скрипт"
}

# Detached from ssh. Up to the last mv the next boot is the old one.
place() {
	version=$(cat "$here/VERSION")
	case $version in '' | *[!0-9A-Za-z.-]*) die "VERSION" ;; esac
	v=$version
	n=2
	while [ -e "$d/releases/$v" ]; do
		v=$version-$n
		n=$((n + 1))
	done
	mkdir -p "$d/releases" "$d/keys" && chmod 700 "$d/keys" || die "каталоги"
	if [ "$here" != "$(readlink -f "$d/new")" ]; then
		rm -rf "$d/new"
		cp -r "$here" "$d/new" || die "копия архива"
	fi
	mv "$d/new" "$d/releases/$v" || die "releases/$v"
	say "releases/$v"

	umask 077
	rm -rf "$d/before"
	mkdir "$d/before" || die "before"
	for f in config.json schedule.json yandex-schedule.json; do
		[ ! -e "$d/$f" ] || cp -p "$d/$f" "$d/before/" || die "копия $f"
	done
	# For the owner only: nothing puts it back by itself.
	cp "$wpa" "$d/wpa_supplicant.conf.bak"
	echo "$port" >"$d/ssh.port"
	if [ ! -s "$d/keys/ui-password" ]; then
		p=$(head -c 9 /dev/urandom | base64 | tr +/ xy)
		printf %s "$p" >"$d/keys/ui-password" || die "пароль панели"
	fi
	umask 022
	write_hook

	rm -f "$d/trial.booted"
	echo "$v" >"$d/.trial" && sync && mv "$d/.trial" "$d/trial" || die "trial"
	sync
	say "$v ждёт перезагрузки"
	# The ssh session prints the password meanwhile.
	sleep 5
	reboot
	# rcK may hang, and it has stopped SSH by then.
	sleep 120
	echo b >"$root/proc/sysrq-trigger"
}

case "$1" in
place) place; exit ;;
'' | --check) ;;
*) echo "usage: $0 [--check]" >&2; exit 1 ;;
esac
if ! preflight; then
	echo "Ничего не изменено."
	exit 1
fi
[ "$1" != --check ] || exit 0

mkdir -p "$d"
rm -f "$d/trial"
say начата
setsid sh "$here/install.sh" place </dev/null >/dev/null 2>&1 &
worker=$!
tail -n 1 -f "$d/boot.log" &
tail=$!
while kill -0 $worker 2>/dev/null && [ ! -e "$d/trial" ]; do sleep 1; done
sleep 1
kill $tail
if [ ! -e "$d/trial" ]; then
	echo "Не установлено, следующая загрузка прежняя."
	exit 1
fi
v=$(cat "$d/trial")
cat <<EOT

Колонка перезагружается и 7 минут пробует $v: если не поднимутся Wi-Fi, SSH
и микрофон, она сама вернётся к прежней системе.
$("$d/releases/$v/service" status | grep '^panel')
Пароль панели: $(cat "$d/keys/ui-password")
Пропала на 10 минут — выдерните и вставьте вилку, вернётся прежняя система.
EOT
