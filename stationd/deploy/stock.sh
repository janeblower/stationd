#!/bin/sh
# Usage: sh stock.sh [--purge]
# Back to the stock firmware; nothing else goes there. Undo: rm stock, reboot.
# An old account_storage.dat is never put back: its refresh token is dead.
# A prefix for the paths below, for tests.
root=${STATIOND_ROOT:-}
d=$root/data/opt/stationd
hook=$root/etc/init.d/S70zstationd
head=$root/data/unbound.conf.head
service=$(dirname "$(readlink -f "$0")")/service
PATH=$PATH:/usr/sbin:/sbin

case "${1:-}" in '' | --purge) ;; *) echo "usage: $0 [--purge]" >&2; exit 1 ;; esac
trap '' HUP

# Otherwise the scripts of 0.4 would start instead of the stock firmware.
[ -e "$d/finished" ] || sh "$service" finish
echo 1 >"$d/stock" || exit 1
sh "$service" stop
chattr -i "$head" 2>/dev/null
if [ -e "$head.yandex" ]; then cp -p "$head.yandex" "$head"; else rm -f "$head"; fi

if [ "${1:-}" = --purge ]; then
	mount -o remount,rw / && rm -f "$hook"
	sync
	mount -o remount,ro /
	[ ! -e "$hook" ] || echo "не удалён $hook" >&2
	echo "Удалить $d: настройки, ключи, навыки, модели? да/нет"
	read -r one
	if [ "$one" = да ]; then
		echo "Вернуть будет нельзя. Точно? да/нет"
		read -r two
		if [ "$two" = да ] && [ ! -e "$hook" ]; then rm -rf "$d"; fi
	fi
else
	echo "Обратно: rm $d/stock; reboot"
fi
sync
echo "Перезагрузка в штатную прошивку."
reboot
