# Загрузочные скрипты

| Файл | Куда ставится | Что делает |
|---|---|---|
| `install.sh` | Запускается на компьютере или на колонке | Ставит оба скрипта и список сетей, направляет `aliced` на `stationd`, переключает chrony |
| `stationd-setup` | `/data/opt/yap/stationd/bin/` (пакет yse) | Ставит бинарник из пакета и запускает `install.sh` |
| `install-stationd.sh` | Запускается на колонке | Скачивает релиз, сверяет sha256, запускает `stationd-setup` |
| `package.sh` | Запускается на компьютере или в CI | Собирает `.yap` и `.tar.gz` |
| `yap-index.sh` | Запускается в CI | Пишет `index.json` реестра yse |
| `S96stationd` | `/etc/init.d/S96stationd` | Автозапуск `stationd` и, если установлены, `asr-golos` и `asr-tiny`; выбор 64- или 32-битных NPU-помощников |
| `fetch-lib64.sh` | Запускается на компьютере | Скачивает 64-битный рантайм NPU (`lib64`) со сверкой sha256 |
| `S71netblock` | `/etc/init.d/S71netblock` | Сетевая блокировка Яндекса |
| `S95nomaind` | `/etc/init.d/S95nomaind` | Режим без maind (по умолчанию), сторож отката |
| `S98watchdog` | `/etc/init.d/S98watchdog` | Перезагрузка колонки, если встал флэш или надзиратель `stationd` |
| `yandex-nets` | `/data/opt/netblock/yandex-nets` | Сети AS13238 для блокировки |

Полная установка — [docs/setup.md](../../docs/setup.md), блокировка —
[docs/device.md](../../docs/device.md#сетевая-блокировка-яндекса),
эксплуатация — [docs/operations.md](../../docs/operations.md).

## install.sh

```sh
sh stationd/deploy/install.sh -p 2222 -i station_ed25519 root@192.168.x.x
```

Аргументы передаются `ssh` как есть: скрипт копирует себя и соседние
файлы во временный каталог колонки и запускается там. Без аргументов
он работает на самой колонке (так его зовёт `stationd-setup`). Скрипт:

- кладёт `yandex-nets` в `/data/opt/netblock/`;
- кладёт базу регионов Wi-Fi `regdb/regulatory.db` и подпись `.p7s` в
  `/data/firmware/` (путь прошивок ядра): wireless-regdb 2023.09.01 —
  последний выпуск, подписанный ключом, который есть в ядре колонки;
- ставит `S71netblock`, `S95nomaind`, `S96stationd` и `S98watchdog` в `/etc/init.d/`
  (временно монтируя корневую ФС на запись);
- меняет в `/etc/chrony.conf` `ntp.yantp.net` на `ru.pool.ntp.org`;
- ставит в `/system/vendor/quasar/quasar.cfg` `aliced.uniProxyUrl` =
  `ws://127.0.0.1:8443/uni.ws` и пустой `uniProxyQuicUrl`; исходный файл
  один раз копируется в `/data/opt/backup/quasar.cfg.orig`. Правка —
  `sed` с проверкой результата: если ключ не найден или встречается
  дважды, файл не меняется и скрипт завершается с ошибкой. После
  изменения нужна перезагрузка;
- если от Quasar Bridge остался `/etc/init.d/S96quasar-bridge`,
  переименовывает его в `/etc/init.d/quasar-bridge`, чтобы он не
  стартовал.

Повторный запуск безопасен.

## Пакет yse

```sh
sh stationd/deploy/package.sh stationd/target/aarch64-unknown-linux-musl/release/stationd dist
```

Версия берётся из `Cargo.toml`. В `dist/` появятся:

- `stationd-<версия>-aarch64.yap` — пакет yse: `plugin.toml`,
  `bin/stationd`, `bin/stationd-setup`, `deploy/` с этими скриптами;
- `stationd-<версия>-aarch64.tar.gz` — то же в каталоге
  `stationd-<версия>-aarch64/` плюс `README.md`, без `plugin.toml`;
- `stationd-<версия>-aarch64-linux-musl` и `.sha256` — голый бинарник;
- `install-stationd.sh` и `SHA256SUMS`.

Релиз делает CI на тег `v<версия из Cargo.toml>` и прикладывает к нему
ещё `index.json` со всеми опубликованными версиями. Установка —
[docs/setup.md](../../docs/setup.md#установка-через-yse).

## S96stationd

Запускает `stationd` из `/data/opt/stationd` в цикле с перезапуском: после
падения пауза 1 с, удваивается до 60 с, сбрасывается после минуты работы.
Журнал — в tmpfs, `/tmp/stationd/`: переживает перезапуск `stationd`, стирается при перезагрузке колонки (в режиме без maind — `/data/opt/stationd/log/`, по 1 МБ). `stationd` пишет `stationd.log` сам и при 4 МБ сдвигает его в `.1`, `.2`, `.3` (`STATIOND_LOG_KB` в `S96stationd`), всего не больше 16 МБ; сообщения надзирателя — туда же. Паники и вывод до открытия журнала — в `stderr.log`, больше 256 КБ копируется в `stderr.log.1` и обнуляется (проверка раз в минуту). Старый `/data/opt/stationd/stationd.log` больше не пишется и не удаляется. Без бинарника или конфига `start`
завершается с ошибкой. В режиме без maind надзиратель перезапускает
`stationd`, если его пульс (`/tmp/stationd/alive`) не обновлялся 2 минуты
(`STATIOND_STALE`), и пишет состояние системы в `log/hang.txt`.

```sh
/etc/init.d/S96stationd start|stop|restart|status
```

PID надзирателя — в `/tmp/stationd-supervisor.pid`.

## S71netblock

Запускается до демонов Яндекса (`S97quasar`).

```sh
/etc/init.d/S71netblock start|stop|status
```

- `iptables`/`ip6tables`: цепочка `netblock` из `OUTPUT` с REJECT на сети
  из `yandex-nets`; REJECT входящих на TCP 1961 не с loopback.
- `unbound`: NXDOMAIN для зон Яндекса, пересылка только DNS-серверам
  роутера, `scbh.yandex.net` → 127.0.0.1. Переписывает
  `/data/unbound.conf.head`, оригинал — `/data/unbound.conf.head.yandex`.
- `inetd` на 127.0.0.1:80 отвечает 204 на проверку интернета maind.

`stop` снимает правила, возвращает заголовок `unbound` и останавливает
`inetd` (все процессы `inetd`, не только свой; сейчас других нет).

Обновить `yandex-nets`: взять префиксы AS13238 из
`https://stat.ripe.net/data/announced-prefixes/data.json?resource=AS13238`,
затем повторить `install.sh` и `S71netblock start`.

## S95nomaind

Режим без `maind --platformd`/`--mediad` со сторожем отката, включён по
умолчанию: при загрузке собирает из штатного `launch.json` список без
`maind --platformd`, `--mediad` и `bulbik` в `/tmp/nomaind-launch.json` и
монтирует его поверх штатного. Файл `/data/opt/stationd/with-maind` или
отсутствие `vqe-capture` — штатная загрузка с maind. Пока режим включён,
`S96stationd` запускает `stationd` с
`config.json` и `STATIOND_OWN_PLATFORM=1` (`platform.own` только в памяти,
панель правит `config.json`; ручной `nomaind/config.json`, если есть,
важнее), журналы при этом пишутся в `/data/opt/stationd/log/`. Порядок включения и отката —
[docs/operations.md](../../docs/operations.md#режим-без-maind).

```sh
/etc/init.d/S95nomaind status|rollback|mic
```

`mic` перезапускает помощника микрофона: `vqe-capture` или, если есть
`/data/opt/stationd/mic-own`, `stationd --capture`.

## S98watchdog

Через 5 минут после загрузки раз в 10 с проверяет, что запись на `/data`
не застряла и надзиратель `S96stationd` жив; 60 с без этого — паника ядра
и перезагрузка. Выключить — файл `/data/opt/stationd/no-watchdog`.
Подробно — [docs/operations.md](../../docs/operations.md#сторож-системы).

```sh
/etc/init.d/S98watchdog start|stop|restart|status|reset|dry
```

## Удаление

Снять блокировку насовсем:

```sh
/etc/init.d/S71netblock stop
mount -o remount,rw /
rm /etc/init.d/S71netblock
sed -i 's/^pool ru\.pool\.ntp\.org /pool ntp.yantp.net /' /etc/chrony.conf
sync; mount -o remount,ro /
/etc/init.d/S49chrony restart
```

Удалить `stationd` и вернуть исходный `quasar.cfg`. После перезагрузки
`aliced` снова обращается к облаку Яндекса, поэтому сначала снимите
блокировку:

```sh
/etc/init.d/S98watchdog stop; /etc/init.d/S96stationd stop
mount -o remount,rw / && cat /data/opt/backup/quasar.cfg.orig >/system/vendor/quasar/quasar.cfg \
  && rm /etc/init.d/S96stationd /etc/init.d/S98watchdog; sync; mount -o remount,ro /
reboot
```

Если `stationd` ставился поверх Quasar Bridge, в `quasar.cfg.orig` уже
адрес Bridge, а заводской файл — `/data/opt/backup/quasar.cfg.pre-quasar-bridge`.
