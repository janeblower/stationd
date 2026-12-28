# Эксплуатация

Журнал, диагностика, обновление и проверки после перезагрузки. Установка
и откат — в [setup.md](setup.md).

```sh
SSH="ssh -p 2222 -i station_ed25519 root@192.168.x.x"
```

## Загрузка колонки

Вверху «Сводки» — графики процессора, памяти и NPU за 10 минут, точка
раз в 2 с (`GET /api/load`); при наведении мыши видно время и значение
точки. История — в памяти `stationd`, после перезапуска начинается
заново. Процессор — доля занятого времени всех ядер из `/proc/stat`, в
процентах. Память — `MemTotal − MemAvailable` из `/proc/meminfo`, в МБ
из `MemTotal`.

NPU — оценка занятости в процентах: запуски нейросетей в секунду ×
60 мс, не больше 100%. Запуски считаются по прерываниям `galcore` в
`/proc/interrupts`, одно на запуск; 60 мс — время одной прогонки
encoder распознавания (замерено 57–59 мс), так что 100% ≈ 16 запусков в
секунду. Проверка слова-активатора занимает ~8 мс и в оценке завышена.
Сами запуски в секунду API отдаёт в `npu_runs`. `load` и время `On` из
debugfs galcore не годятся: они высокие и в простое, пока maind держит
сеть открытой.

## Журнал

`/tmp/stationd/stationd.log` (и `.1`–`.3`) или страница «Разговоры» в
панели: по 15 разговоров на странице, «Раньше» и «Позже» листают их по
всем этим файлам (`GET /api/talks?n=15&before=<id запроса>`); вкладка
«Журнал» показывает строки, «Показать раньше» загружает больше.
Журнал — в tmpfs, `/tmp/stationd/`: переживает перезапуск `stationd`, стирается при перезагрузке колонки. В [режиме без maind](#режим-без-maind) — на флэше, `/data/opt/stationd/log/`, по 1 МБ (не больше 4 МБ), чтобы пережить перезагрузку сторожем. `stationd` пишет `stationd.log` сам и при 4 МБ сдвигает его в `.1`, `.2`, `.3` (`STATIOND_LOG_KB` в `S96stationd`), всего не больше 16 МБ; сообщения надзирателя — туда же. Паники и вывод до открытия журнала — в `stderr.log`, больше 256 КБ копируется в `stderr.log.1` и обнуляется (проверка раз в минуту). Старый `/tmp/stationd/stationd.log` больше не пишется и не удаляется.

```sh
$SSH 'tail -n 50 /tmp/stationd/stationd.log'
$SSH 'grep "first audio" /tmp/stationd/stationd.log | tail'
```

Строки запроса начинаются с его id.

| Строка | Что значит |
|---|---|
| `listening on 127.0.0.1:8443` | Запуск прошёл |
| `ui on http://…` / `ui off: …` | Панель запущена / не запущена и почему |
| `supervisor: stationd exited (N), restart in Ns` | Процесс упал, автозапуск поднимет его. Код 1 сразу после старта — обычно ошибка конфига или ключа, причина строкой выше |
| `<адрес>: closed` / `<адрес>: …` | `aliced` отключился / соединение оборвалось с ошибкой |
| `<id>: stt N ms via local asr, score …: текст` | Фраза взята у офлайн-распознавателя |
| `<id>: local phrase [...] score … not used` | Оценка ниже порога, фраза ушла в облако |
| `<id>: no local phrase` | Фраза не появилась в `maind.log` за `wait_ms` |
| `<id>: stt N ms via stt …` | Облачное распознавание; `after [...]` перечисляет маршруты, которые не ответили |
| `<id>: stt failed: …` | Не сработал ни один маршрут STT |
| `<id>: typed: …` | Текст, который ушёл Алисе из приложения Яндекса или от самого stationd (раздел `yandex`) |
| `<id>: tool <директива> N ms (yandex): …` | Действие Алисы, выполненное stationd |
| `<id>: llm first sentence after N ms` | Время до первого предложения модели |
| `<id>: tool <имя>{…} N ms: …` | Вызов инструмента и начало результата |
| `… cut by max_tokens` | Ответ модели обрезан пределом; незаконченные вызовы отброшены |
| `<id>: llm failed: …` / `llm broke off: …` | Модель не ответила / оборвала ответ |
| `<id>: route tokens N in, M out` | Токены модели выбора маршрута, если провайдер их сообщает |
| `<id>: stt tokens N in, M out` | Токены облачного распознавания, если провайдер их сообщает |
| `<id>: llm tokens N in, M out` | Токены ответа за все раунды, если провайдер их сообщает |
| `<id>: tts 1 0 ms via filler <голос> «фраза»: …` | Фраза-заполнитель из готовой записи |
| `<id>: tts N … ms via tts …: N bytes` | Синтез очередного предложения ответа |
| `<id>: first audio after N ms` | Время от начала запроса до первого звука, распознавание включено |
| `<id>: tts stopped after N sentences: …` | Синтез сломался посреди ответа; сказанное остаётся |
| `<id>: tts failed: …` | Первое предложение не синтезировалось, играется фраза ошибки |
| `<id>: cancelled` | `aliced` отменил запрос (например, новой фразой) |
| `<id>: done in N ms` | Запрос завершён |
| `<id>: saying …` | Озвучивается напоминание |
| `Timer N due: …` / `Reminder N due: …` | Срок таймера или напоминания |
| `push …` | Отправка директивы на колонку (таймер, громкость, радио, напоминание) |
| `schedule: …` | Ошибка таймеров и напоминаний, например колонка не подключена |
| `balance <провайдер>: …` | Остаток на балансе или ошибка проверки |
| `warm-up <провайдер> failed` / `works again` | Провайдер с `keep_warm` недоступен / снова доступен |
| `<id>: route <маршрут> by <правило или модель> [уверенность] in N ms` | Решение [маршрутизатора](router.md) |
| `web_search: …; asking <модель>` | Tavily отказал, вопрос ушёл запасной модели |
| `ha: entity registry: …` | Реестр сущностей HA не прочитан; служебные сущности скрываются только по id |
| `… phrase not ready yet` | Фраза ошибки ещё не синтезирована (нет сети или ключа при запуске) |
| `command words …: …` | Не прочитан словарь споттера, короткие команды не получат пониженный порог |
| `spotted «алиса», pre-roll N ms` | `voice.mode = "shadow"`: maind услышал слово активации; N — звук до слова в буфере |
| `shadow: «…» (eou N ms, speech M ms) vs real «…»` | Что stationd услышал сам и что услышал запрос `aliced` на то же слово; `vs no request` — запроса за 30 с не было |
| `shadow: silence (N ms)` / `cut at N ms` | После слова нет речи 5 с / фраза длиннее 15 с |
| `shadow: stt failed (…): …` / `no phrase: …` | Своё распознавание не удалось / поток микрофона оборвался посреди фразы |
| `wake: «…» both, own N ms after/before maind, score S` | [`voice.wake_shadow`](setup.md#wake_shadow-своё-слово-активации-рядом-со-споттером-maind): своя модель и maind услышали слово |
| `wake: «…» own only, score S` / `maind only, own peak P` | `wake_shadow`: слово услышала только своя модель / только maind (P — лучший свой балл за 3 с) |
| `wake: …: No such file …` | `wake_shadow`: модель не прочитана, сравнение без неё |
| `maind 127.0.0.1:9875: aliced blocked, stationd answers` | `own`: BLOCK отправлен, на «Алиса» отвечает stationd |
| `maind 127.0.0.1:9875: aliced unblocked, no microphone` | `own`: потока :9850 нет, Алиса отвечает через `aliced` |
| `aliced unblocked` / `unblock: …` | `uniproxy`, `shadow`: UNBLOCK при запуске отправлен / maind недоступен |
| `own: phrase of N ms, speech M ms` | `own`: фраза после слова взята, дальше обычные строки запроса `<id>: …` |
| `own: silence (N ms)` / `own: no phrase: …` | `own`: после слова нет речи / поток микрофона оборвался |
| `own: cut off by the wake word` | `own`: новое «Алиса» оборвало текущий ответ |
| `own: cannot start aplay: …` / `own: player exited: …` | `own`: вывод звука не запустился или упал |
| `own: earcon: …` | `own`: звук «слушаю» не сыгран |
| `own: ringing a timer` / `own: ringing an alarm` | `own`: таймер или будильник звенит; «Алиса» его обрывает (`own: cut off by the wake word`) |
| `own: a timer rang unanswered` | `own`: звонок никто не остановил, он стих сам через 10 мин |
| `own: ring: …` / `own: no ring sound` | `own`: звонок не сыгран: `aplay` не запустился или нет `timer.wav` |
| `duck: …` | `own`: громкость плеера не опущена или не возвращена (`amixer`) |
| `ring: …` | `own`: кольцо не горит: нет `/dev/fb0` или штатного узора |

## Диагностика

| Симптом | Что проверить |
|---|---|
| Колонка говорит «Произошла какая-то ошибка…» | `aliced` не получил ответа за 12 с. `/etc/init.d/S96stationd status`, `netstat -tn \| grep 8443`, последние строки журнала |
| Молчит после перезапуска | `aliced` переподключается до минуты, иногда — только после следующего слова активации |
| Отвечает фразой ошибки | Строки `stt failed`, `llm failed`, `tts failed`; баланс провайдера (`balance`), ключи |
| Ответ медленный | `llm first sentence after`, `first audio after`; маршруты в `after [...]` — те, что не ответили |
| Не работает умный дом | Строки `tool ha_` и `entity registry`; файл токена существует и не пуст; HA доступен с колонки |
| Модель не видит инструмент | Страница «Инструменты»: выключен навык, подключение не настроено или недоступно (страница «Подключения», `connection …: down` в журнале), нет токена HA |
| Таймер или радио: «колонка не подключена» | `aliced` не подключён к `stationd` в этот момент (не в `own`) |
| `own`: радио или громкость не срабатывают | Строки `maind directives …: <ошибка>` в журнале; в `maind.log` — `addDirectives` и `routeDirective` |
| `platform.own`: громкость или кнопки не работают | Строки `volume: …`, `buttons …` в журнале; `amixer cget name='Master Playback Volume'` |
| `platform.own`: радио или музыка не играют | Строки `player: …` в журнале: ошибка HTTP, `no audio variant`, `SAMPLE-AES encrypted HLS`, `unsupported …` (кодек, например HE-AAC без варианта AAC-LC), `cannot start aplay`; `player: <id> ended` — поток кончился или оборвался |
| `platform.own`: колонка не слышит слово | `wake word ignored: microphones off` — выключены микрофоны кнопкой; `wake: own spotter: […]` при старте — какие модели загружены, `wake: no model, only the action button listens` — ни одной |
| `wake: «…» heard, score S` / `heard «…», pre-roll …` | `platform.own`: свой детектор услышал слово |
| `wake: «…» verified, score S` / `not verified, score S` / `not verified: …` | `platform.wake_verify`: оценка штатного NPU-верификатора (порог 1,085); `verified` — слово принято сразу, иначе решает `asr-golos`; `not verified: …` — сбой помощника `wake-verify` (перезапускается при следующем слове) |
| `wake: «…» confirmed: […]` / `not confirmed: […]` / `not checked: …` | `platform.own`: что `asr-golos` распознал вокруг слова; не подтверждённое отброшено без кольца и звука (`own: dropped, the wake word was not heard`); `wake check: …, again on …` — сервер проверки (`check_url`) не ответил, повтор на `url`; `not checked` — не ответили оба, слово принято (кроме `wake_confirm` и пока stationd звучит). С `platform.wake_samples` звук — `log/wake-samples/<время>-<слово>-yes/no/unchecked.wav` |
| `commands: «…» over Ring/Player`, `commands: «…», volume N` | `platform.commands`: слово без «Алисы» оборвало звонок, поставило плеер на паузу, сменило громкость или ответило «Следующего трека нет» на «дальше»/«следующий»; `does nothing over …` — слову нечего делать (например, «тише» над звонком); `commands: …: No such file` при старте — модели нет, команд не будет |
| `action button, pre-roll …` / `own: stopped by the button` | `platform.own`: «действие» запустило слушание / оборвало ответ или звонок |
| `platform.own`: часы не идут или не в том поясе | Строки `clock: …` в журнале; `timezone` в конфиге |
| `wifi: region RU not taken, still 00` | Регион Wi-Fi (`platform.wifi_country`) не применился: нет `/data/firmware/regulatory.db` (повторите `install.sh`) или в базе нет такой страны; `wifi: iw reg reload: …` — база не прочитана |
| `supervisor: no pulse for N s, stationd killed` | Режим без maind: `stationd` жив, но его runtime 2 минуты не подтверждал, что слышит микрофон; надзиратель его перезапустил. Состояние системы в этот момент (память, `top`, `dmesg`) — в `log/hang.txt` |
| `journal: N lines dropped, the file lagged` | Запись журнала на флэш отстала, строки из очереди отброшены; `stationd` при этом не ждёт |
| `platform.own`: пропадает связь | Строки `wifi: offline` и шаги восстановления `wifi: wpa_cli …`, `wifi: ip link …`, `wifi: /etc/init.d/S41dhcpcd …` |
| `wifi: no known network for 180 s`, `wifi: setup network asked for`, `wifi: setup network Station-setup-XXXX up` | Поднята [точка настройки](#настройка-wi-fi-через-точку-настройки): нет известной сети 3 мин или зажата кнопка «действие» |
| `wifi: Подключено к …` / `Не удалось подключиться к … за 60 с: прежние сети возвращены` / `Известные сети недоступны` | Итог переключения из панели или со страницы точки; `wifi: setup network: …` — точку поднять не удалось, колонка осталась клиентом |
| Радио не играет | Ссылка не HLS: в `/data/quasar/daemons_logs/maind.log` будет `Missing decoder: ICY` |
| Короткую команду поняли неверно | `stt … via local asr, score …`; поднимите `local_asr.command_min_score` к −2 (для `asr-golos` — `golos_min_score`, `golos_command_min_score`) |
| Wi-Fi переподключается, колонка перезагружается | Сначала `/etc/init.d/S71netblock stop`, см. [device.md](device.md#сетевая-блокировка-яндекса) |
| Панель не открывается | `ui off: …` в журнале: нет файла пароля, он пуст или порт занят |
| `own`: радио осталось тихим | stationd упал посреди ответа и ещё не перезапущен. `$SSH /data/opt/stationd/bin/stationd --unblock` возвращает громкость из `/tmp/stationd-ducked`; без файла — любая смена громкости кнопкой |
| `own`: кольцо осталось гореть | stationd упал и ещё не перезапущен. `$SSH /data/opt/stationd/bin/stationd --unblock` возвращает кольцо из `/tmp/stationd-ring` |
| `own`: Алиса молчит совсем | `stationd` не запущен или упал, а блок остался. `$SSH /data/opt/stationd/bin/stationd --unblock` (или `S96stationd stop`); если и это не помогло — `kill` процесса `maind --platformd`, launcher поднимет его за 5–10 с без блока |

Состояние процессов:

```sh
$SSH '/etc/init.d/S96stationd status; netstat -tn | grep 8443; ps w | grep stationd'
```

Голос и вывод звука без `aliced` — фраза синтезируется цепочкой `tts` и
играет через `aplay -D speakers` (dmix под громкостью maind, поверх радио);
работающему `stationd` не мешает:

```sh
$SSH '/data/opt/stationd/bin/stationd --say /data/opt/stationd/config.json Проверка связи'
```

## Обновление

Новый бинарник кладётся рядом, старый остаётся как `stationd.prev`:

```sh
$SSH 'cat >/data/opt/stationd/bin/stationd.new && chmod 755 /data/opt/stationd/bin/stationd.new' \
  <stationd/target/aarch64-unknown-linux-musl/release/stationd
$SSH 'cd /data/opt/stationd/bin && /etc/init.d/S96stationd stop \
  && mv stationd stationd.prev && mv stationd.new stationd && /etc/init.d/S96stationd start'
$SSH 'tail -n 5 /tmp/stationd/stationd.log'
```

После обновления:

1. В журнале `listening on 127.0.0.1:8443`, без `supervisor: … exited`.
2. Через минуту-две `netstat -tn | grep 8443` показывает `ESTABLISHED`.
3. Голосовой запрос проходит.

Если конфиг новой версии требует новых полей, сначала обновите конфиг:
неизвестные или недостающие обязательные поля не дают `stationd`
запуститься. Загрузочные скрипты обновляются повторным запуском
`install.sh`.

При установке через yse обновление — `yse upgrade && stationd-setup`
([setup.md](setup.md#установка-через-yse)).

Откат — таблица в [setup.md](setup.md#откат).

## После перезагрузки

1. `/etc/init.d/S96stationd status` — `stationd` запущен.
2. `/etc/init.d/S71netblock status` завершается без ошибки: правила
   REJECT, правила порта 1961 и число local-zone.
3. В `maind.log` есть `Generate204 ... OK`, нет `InternetWatcher: start
   recovery` и `IRT reboot`.
4. `chronyc -n sources` не показывает адресов Яндекса.
5. `netstat -tn | grep 8443` — `ESTABLISHED`.
6. Голосом: вопрос, умный дом, погода.

Если Wi-Fi начал переподключаться или колонка перезагружается сама,
сначала выполните `/etc/init.d/S71netblock stop`.

## Режим без maind

Штатный режим колонки со `stationd`: Quasar запускается без
`maind --platformd` и `--mediad` (и без `bulbik`), микрофон для `stationd`
отдаёт [`vqe-capture`](development.md#микрофон-без-maind-vqe-capture) на
том же `127.0.0.1:9850`. При каждой загрузке `S95nomaind` собирает из
штатного `/system/vendor/quasar/launch.json` список без этих трёх задач в
`/tmp/nomaind-launch.json` (без `jq`: разбор с проверкой результата),
монтирует его поверх штатного (сам файл прошивки не меняется) и запускает
`vqe-capture` и сторожа. Загрузка штатная, с maind, если:

- есть файл `/data/opt/stationd/with-maind` — отказ от режима;
- нет `/data/opt/stationd/vqe-capture/vqe-capture`;
- список собрать или смонтировать не удалось;
- в `nomaind/config.json`, сделанном вручную, нет `platform.own`;
- предыдущая загрузка закончилась перезагрузкой сторожем.

Причина — в `/data/opt/stationd/nomaind.log`.

В этом режиме `S96stationd` запускает `stationd` со штатным
`config.json` и `STATIOND_OWN_PLATFORM=1`: `platform.own` и
`voice.mode = "own"` включаются только в памяти (в журнале
`STATIOND_OWN_PLATFORM: platform.own`), слово активации, кнопки,
громкость, плеер, часы и восстановление Wi-Fi берёт на себя `stationd`.
Панель читает и сохраняет тот же `config.json` и этих значений в него не
пишет; после отката `stationd` перезапускается без переменной. Если есть
`/data/opt/stationd/nomaind/config.json`, сделанный вручную, берётся он
(без переменной).

Сторож возвращает maind до следующей загрузки, если:

- пульса нет 10 минут: раз в 30 с, пока кадры с `:9850` доходят до задач
  runtime `stationd`, отдельная задача обновляет `/tmp/stationd/alive`
  (`STATIOND_PULSE` в `S96stationd`); `touch /tmp/stationd/alive` вручную
  тоже продлевает срок. Раньше, через 2 минуты без пульса, `S96stationd`
  перезапускает сам `stationd` (`supervisor: no pulse …` в журнале,
  `STATIOND_STALE`), так что откат бывает, только если перезапуски не
  помогли;
- появился файл `with-maind`.

Пропажа сети отката не вызывает: Wi-Fi восстанавливает сам `stationd`, а
без сети maind ничем не лучше.

Откат: `vqe-capture` и Quasar останавливаются, штатный `launch.json`
размонтируется, `stationd` перезапускается со штатным `config.json`,
Quasar запускается заново со штатным списком. Если `maind --platformd` не
поднялся за минуту или размонтировать не удалось — перезагрузка, и она
штатная (метка `/data/opt/stationd/nomaind.stock-once`); следующая снова
без maind. Сроки — переменные в начале `/etc/init.d/S95nomaind`
(`PULSE_TIMEOUT`, в секундах). Журнал сторожа —
`/data/opt/stationd/nomaind.log`, `vqe-capture` и журнал библиотеки —
`/data/opt/stationd/log/vqe-capture.log`, `stationd` —
`/data/opt/stationd/log/stationd.log`: всё на флэше, переживает
перезагрузку. Пульс остаётся в `/tmp/stationd/alive`.

### Проверка

`S95nomaind` и `S96stationd` ставит `install.sh`; `vqe-capture` собран и
лежит в `/data/opt/stationd/vqe-capture/vqe-capture`:

```sh
$SSH 'mkdir -p /data/opt/stationd/vqe-capture && cat >/data/opt/stationd/vqe-capture/vqe-capture.new \
  && chmod 755 /data/opt/stationd/vqe-capture/vqe-capture.new \
  && mv /data/opt/stationd/vqe-capture/vqe-capture.new /data/opt/stationd/vqe-capture/vqe-capture' <vqe-capture
```

После загрузки (1–2 минуты):

```sh
$SSH '/etc/init.d/S95nomaind status'
# with-maind: off, launch.json: no-maind, watchdog: <pid>,
# maind --platformd: stopped, pulse: <60 s ago
$SSH 'ps w | grep -E "[m]aind|[v]qe-capture"'
# только maind --telemetry, --fluent-bitd и vqe-capture
$SSH 'cd /data/opt/stationd/log && grep -v "full config" vqe-capture.log | tail; grep -E "9850|OWN_PLATFORM" stationd.log | tail -n 3'
# "hw:0,2, listening on 127.0.0.1:9850"; "maind 127.0.0.1:9850: connected";
# "STATIOND_OWN_PLATFORM: platform.own"
```

Ошибки `vqe-capture` в журнале (`read:` — xrun, `lib E:`) и нагрузка
(`top -b -n 1 | grep vqe-capture`, ~30–45 % ядра).

### Своя обработка микрофонов

Вместо `vqe-capture` (32 бита, библиотека колонки) микрофон может отдавать
сам `stationd` — [`stationd --capture`](development.md#своя-обработка-stationd---capture):
своё подавление эха, тот же поток на `127.0.0.1:9850`. По умолчанию
выключено. Включить и вернуть — без перезагрузки, колонка глуха ~7 с:

```sh
# включить
$SSH 'touch /data/opt/stationd/mic-own && /etc/init.d/S95nomaind mic'
# вернуть vqe-capture
$SSH 'rm /data/opt/stationd/mic-own && /etc/init.d/S95nomaind mic'
```

`S95nomaind mic` останавливает работающего помощника, цикл сторожа через
5 с запускает того, на кого указывает файл; после перезагрузки выбор тот
же. `S95nomaind status` — строка `microphone: …`. Журнал — тот же
`log/vqe-capture.log`: `capture: /dev/snd/pcmC0D2c, listening on
127.0.0.1:9850` и строка с периодом и буфером, затем тихо; `…: Broken
pipe, restarting` — переполнение буфера, захват перезапущен; `… stopped`
— устройство закрыто и через 1 с открыто заново (обработка продолжает с
прежним состоянием), `capture: microphones
in use: […]` — микрофон, чей уровень отличается от остальных больше чем
на 10 дБ, исключён из среднего (вернётся, когда разница станет меньше 7 дБ). Первые 2 с после открытия устройства не
отдаются (щелчок). Нагрузка: `top -b -n 1 | grep capture`,
~16 % ядра у `stationd --capture`
(у `vqe-capture` 30–45 %). Сторож и пульс
работают как раньше: если `stationd` не слышит микрофон 10 минут — откат
к maind.

Сырой звук для сравнения цепочек: `"mic_clips_mb": 64` в `platform`
[конфига](setup.md#platform) — на каждое услышанное
слово активации помощник пишет в `/tmp/stationd/mic-clips/` 10 с сырых
8 каналов 96 кГц (6 с до слова и 4 после, 15 МБ на клип), пока папка
меньше лимита. Это память (tmpfs): забрать `scp` и удалить; после
перезагрузки их нет. Работает только со своей обработкой.

### Вернуть maind

- До следующей загрузки: `$SSH /etc/init.d/S95nomaind rollback` — сразу,
  с остановкой сторожа.
- Насовсем: `$SSH 'touch /data/opt/stationd/with-maind && sync'` — сторож
  откатит в течение 30 с, следующие загрузки штатные. Снова без maind:
  `rm /data/opt/stationd/with-maind` и перезагрузка.
- Если колонка недоступна по SSH, но сеть есть — ждать: без пульса
  откат через 10 минут.

После отката: `S95nomaind status` — `launch.json: stock`,
`maind --platformd: running`; дальше — проверки из
[«После перезагрузки»](#после-перезагрузки).

## Сторож системы

`S98watchdog` перезагружает колонку, если встала система, а не только
`stationd`: застрял флэш или пропал надзиратель `S96stationd`. Зависший
`stationd` по-прежнему перезапускает `S96stationd`, откат к maind — `S95nomaind`.

Аппаратный watchdog колонки (`meson-gxbb-wdt`, 60 с) кормит само ядро
(`feeding watchdog mode: [kernel]`), а открыть `/dev/watchdog` из
userspace нельзя — `EBUSY`. Он перезагружает только намертво вставшее ядро.
Поэтому сторож — процесс, который раз в 10 с проверяет:

- запись с `fsync` маленького файла `/data/opt/stationd/watchdog.probe`
  (раз в минуту) кончается меньше чем за 60 с; ошибка записи (диск полон,
  только чтение) — не повод;
- надзиратель `S96stationd` жив или пульс `/tmp/stationd/alive` моложе
  5 минут. Если `stationd` остановлен вручную (`S96stationd stop`, файла
  `/tmp/stationd-supervisor.pid` нет), проверяется только флэш.

Не здоров 60 с подряд — запись причины в журнал (если флэш отвечает),
паника ядра через `/proc/sysrq-trigger` и перезагрузка через 5 с
(`panic_timeout`); панике флэш не нужен. После неё в `/proc/cmdline`
`reboot_mode=kernel_panic`, `pstore` пуст.

Защита от цикла перезагрузок:

- сторож включается не раньше 5 минут после загрузки: есть время зайти
  по SSH и выключить его;
- файл `/data/opt/stationd/no-watchdog` выключает его — при загрузке и
  сразу, если создан на ходу;
- перезагрузка, когда сторож был включён (метка `watchdog.armed`), кроме
  обычного `reboot`, считается в `watchdog.boots`; после 3 подряд сторож
  не включается до ручного сброса. Час работы без происшествий обнуляет
  счёт.

Журнал: `/data/opt/stationd/log/watchdog.log` (включение, перезагрузки,
выключение) и `/tmp/stationd/watchdog.log` (каждая смена состояния).
Сроки — переменные в начале `/etc/init.d/S98watchdog`.

```sh
$SSH /etc/init.d/S98watchdog status    # watchdog running (<pid>), N resets in a row
$SSH /etc/init.d/S98watchdog dry       # проверки без перезагрузки, Ctrl-C — выход
# выключить насовсем
$SSH 'touch /data/opt/stationd/no-watchdog && sync'
# включить снова
$SSH 'rm /data/opt/stationd/no-watchdog && /etc/init.d/S98watchdog start'
```

Если колонка перезагружается по кругу: зайти по SSH в первые 5 минут после
загрузки и создать `no-watchdog`. Иначе после третьей перезагрузки сторож
выключится сам (`watchdog: off after 3 resets in a row` в `status`).
Причина — в `log/watchdog.log` (`unhealthy: …`, `reset: …`); вернуть:

```sh
$SSH '/etc/init.d/S98watchdog reset && /etc/init.d/S98watchdog start'
```

## Настройка Wi-Fi через точку настройки

Нужен режим без maind (`platform.own`) и hostapd: штатный
`wpa_supplicant` собран без режима точки доступа («AP mode support not
included in the build»), поэтому точку держит hostapd из Debian bookworm
на 64-битной glibc из [NPU-помощников](#npu-помощники-64-или-32-бита)
(`lib64` должна стоять). Поставить один раз, пока сеть есть (на Linux
или в WSL — нужны `ar` и `tar` с xz):

```sh
sh stationd/deploy/fetch-hostapd.sh hostapd hostapd-debs
tar -cf - -C hostapd . | $SSH 'mkdir -p /data/opt/stationd/hostapd && tar -xf - -C /data/opt/stationd/hostapd'
$SSH '/data/opt/stationd/lib64/ld-linux-aarch64.so.1 --library-path /data/opt/stationd/hostapd:/data/opt/stationd/lib64 /data/opt/stationd/hostapd/hostapd -v'
```

Без него точка не поднимается (`wifi: setup network: нет …/hostapd`),
колонка остаётся клиентом, остальное (страница Wi-Fi в панели) работает.

Когда колонка не видит ни одной
известной сети 3 минуты (`platform.wifi_setup_after_min`), или если
зажать кнопку «действие» на 5 секунд, она сама становится точкой доступа
`Station-setup-XXXX` (XXXX — конец MAC-адреса `wlan0`):

- кольцо горит штатным узором настройки (`configure.led`), во время
  попытки подключиться — `connecting_to_network.led`;
- табло по очереди показывает `SEt` и пароль точки — 8 цифр двумя
  половинами (он же на странице «Wi-Fi» панели и в
  `/data/opt/stationd/keys/wifi-setup`, создаётся при первом запуске);
- один раз звучит «Нет сети. Подключитесь к точке Station setup…» —
  фраза записывается заранее, пока сеть есть (`phrases/no_wifi.ogg`),
  а без неё — штатное `no_internet.mp3`.

С нуля:

1. Подключите телефон к `Station-setup-XXXX` с паролем с табло.
2. Телефон сам предложит «Войти в сеть» (страница настройки); если нет —
   откройте `http://10.42.0.1/`. Колонка раздаёт адреса
   `10.42.0.10–250` и отвечает своим адресом на любое имя, поэтому
   проверка интернета телефона попадает на эту страницу. Это простой
   HTTP только внутри точки, без остальной панели.
3. Выберите сеть из списка (он снят перед подъёмом точки) или впишите имя,
   введите пароль, «Подключить».
4. Точка выключается, колонка пробует сеть 60 с. Получилось — сеть
   сохранена, кольцо гаснет. Нет — изменения отброшены, через ~1 мин
   точка появляется снова, на странице — причина; подключитесь и
   проверьте пароль.

Пока точка поднята и ею никто не пользуется 5 мин, колонка пробует
известные сети (точка на минуту пропадает) — после возврата роутера она
подключится сама. Зажатая на 5 с кнопка при поднятой точке делает то же
сразу. Восстановление Wi-Fi (`wifi: wpa_cli …`) в это время `wlan0` не
трогает. Точка никогда не сохраняется в `wpa_supplicant.conf`:
перезапуск `stationd` её снимает, перезагрузка — тоже.

Драйвер колонки умеет AP только на том же `wlan0` (`iw list`: interface
combinations are not supported), поэтому точка и клиент по очереди: на
время точки `wpa_supplicant` останавливается (`TERMINATE`), `dhcpcd` —
тоже (`S41dhcpcd stop`); hostapd запускается с
`/tmp/stationd-hostapd.conf` (WPA2, канал 6) и pid-файлом
`/tmp/stationd-hostapd.pid`. При выключении точки hostapd убивается, а
`wpa_supplicant` и `dhcpcd` запускаются, как их запускает `S40wifi` и
`S41dhcpcd`.

Если точка не поднялась (`wifi: setup network: …`) — колонка остаётся
клиентом и пробует снова через 3 мин. Вернуть сеть руками по USB (adb):
`start-stop-daemon -K -p /tmp/stationd-hostapd.pid; ip addr flush dev
wlan0; /etc/init.d/S40wifi restart; /etc/init.d/S41dhcpcd restart`, в
крайнем случае перезагрузка — при загрузке `S40wifi` поднимает клиента.
Перезапуск `stationd` с поднятой точкой сам её снимает.

## NPU-помощники: 64 или 32 бита

`asr-golos` и `wake-verify` по умолчанию 64-битные, со своим рантаймом
`/data/opt/stationd/lib64` и без библиотек Яндекса
([development.md](development.md#npu-помощники-lib64)). Прежние
32-битные (`libtflite.so` и `libnnsdk.so` прошивки) лежат рядом для
отката. Выбор делает `S96stationd` при запуске:

| | 64 бита (по умолчанию) | 32 бита |
|---|---|---|
| условие | есть `lib64/ld-linux-aarch64.so.1`, нет файла `npu32` | есть файл `/data/opt/stationd/npu32` |
| `asr-golos` | один процесс `asr-golos/asr-golos64 … 2700 2701` | два `asr-golos/asr-golos -t 2 … 2700` и `… 2701` |
| `wake-verify` | ссылка `wake-verify/wake-verify` → `wake-verify64` | → `wake-verify32` |

`platform.wake_verify` в конфиге не меняется: stationd запускает
`wake-verify/wake-verify`, а ссылку переставляет `S96stationd`. Если там
обычный файл, а не ссылка, он не трогается.

Откат на 32 бита и обратно — одной командой, stationd перезапускается
(несколько секунд):

```sh
$SSH 'touch /data/opt/stationd/npu32 && /etc/init.d/S96stationd restart'   # 32 бита
$SSH 'rm -f /data/opt/stationd/npu32 && /etc/init.d/S96stationd restart'   # снова 64
```

Установка 64-битных: `lib64` из `fetch-lib64.sh` целиком в
`/data/opt/stationd/lib64` (владелец root, права 755), модель и
`asr-golos64` — [speech-engines.md](speech-engines.md#golos-на-самой-колонке-asr-golos),
`wake-verify64` — в `/data/opt/stationd/wake-verify/`, 32-битный
помощник там же переименовать в `wake-verify32`:

```sh
$SSH 'tar xf - -C /data/opt/stationd && chown -R root:root /data/opt/stationd/lib64 && chmod 755 /data/opt/stationd/lib64/*' <lib64.tar
$SSH 'cd /data/opt/stationd/wake-verify && cat >wake-verify64 && chmod 755 wake-verify64 \
  && { [ -L wake-verify ] || mv wake-verify wake-verify32; }' <wake-verify64
$SSH /etc/init.d/S96stationd restart
```

Проверка:

```sh
$SSH 'ps w | grep -E "[a]sr-golos|[w]ake-verify"; ls -l /data/opt/stationd/wake-verify/'
# asr-golos64 … 2700 2701; wake-verify -> wake-verify64 (процесс — после первого слова)
$SSH 'grep asr-golos /data/opt/stationd/log/stderr.log | tail -n 3'
# "listening on 127.0.0.1:2700", "…:2701"; на фразу — "… ms after eof, N chunks, … ms NPU"
```

Ошибки 64-битных помощников: `asr-golos: aml_module_create failed`,
`… does not match this model`, `wrong ELF class` — в `stderr.log`,
`wake: «…» not verified: …` — в журнале stationd. При них — откат на 32
бита и разбор.

## Финальная проверка: сборка без maind

Одна сессия у колонки, лучше вечером: пункт 4.8 — в тёмной комнате.
Деплой сборки со всеми частями режима без maind, проверки при работающем
maind, включение режима без maind, проверки в нём и откат. Записывать
результат каждого пункта; при сбое — откат (шаг 5) и разбор по журналам.
Журнал `stationd` с maind — `/tmp/stationd/stationd.log`, без maind —
`/data/opt/stationd/log/stationd.log` (ниже `$LOG`).

### 1. Деплой (maind работает)

Сборка — [development.md](development.md): `stationd` (zigbuild
aarch64-musl), `asr-golos` (`zig cc`, aarch64 с `lib64`, см.
[NPU-помощники](#npu-помощники-64-или-32-бита)) и `vqe-capture` (`zig cc`, 32-битный ARM).

```sh
$SSH 'cp /data/opt/stationd/config.json /data/opt/stationd/config.json.before-all'
sh stationd/deploy/install.sh -p 2222 -i station_ed25519 root@192.168.x.x
# stationd — как в «Обновлении» (старый остаётся stationd.prev)
$SSH 'mkdir -p /data/opt/stationd/asr-golos && cat >/data/opt/stationd/asr-golos/asr-golos.new && chmod 755 /data/opt/stationd/asr-golos/asr-golos.new \
  && mv /data/opt/stationd/asr-golos/asr-golos.new /data/opt/stationd/asr-golos/asr-golos' <asr-golos
$SSH 'mkdir -p /data/opt/stationd/vqe-capture && cat >/data/opt/stationd/vqe-capture/vqe-capture \
  && chmod 755 /data/opt/stationd/vqe-capture/vqe-capture' <vqe-capture
```

Модель `asr-golos` — [speech-engines.md](speech-engines.md#golos-на-самой-колонке-asr-golos),
если её ещё нет. В `config.json`: `voice.mode = "own"`, `"wake_shadow": ["alisa"]` в
`voice`, `platform.own` нет или `false` — режим без maind включит его сам
(`STATIOND_OWN_PLATFORM`), отдельный конфиг не нужен. `platform.commands`
не задавать (по умолчанию стоп, хватит, пауза, тише, громче, дальше,
следующий). Затем `$SSH /etc/init.d/S96stationd restart` и проверки из
[«Обновления»](#обновление). Шаг 2 — с maind: до него
`touch /data/opt/stationd/with-maind` и перезагрузка; `S95nomaind status` —
`with-maind: on`, `launch.json: stock`, `maind --platformd: running`.

### 2. Проверки с maind

Эталон для сравнения в шаге 4: как то же делает maind.

1. Слово активации: 5–10 раз «Алиса, …»; `grep "wake: «" $LOG` — строки
   `both` (задержка `own … after maind`), `maind only` (пропуск своего),
   `own only` (лишнее своё).
2. Радио и музыка: «включи радио», «пауза», «продолжи», «выключи»,
   «включи <трек>»; «Алиса» во время радио — радио приглушается.
3. Громкость и mute: «громче», «тише», «громкость 5», «выключи звук» —
   запомнить отклик maind (кольцо, звук); ночной потолок
   (`night.max_level`, в окне `night`); «выключи радио через минуту».
4. Таймеры: «таймер на минуту» — звонит `timer.wav`, обрывается словом
   «Алиса»; будильник через 2–3 минуты — громкость растёт 1→7 за 2 минуты.
5. Кнопки рядом с maind: `$SSH 'hexdump -C /dev/input/event3 | head'` и
   нажатие громкости, то же для `event2` и кнопки микрофонов. Есть байты —
   maind не захватывает устройство (`EVIOCGRAB`). Отклик maind на кнопки
   громкости и микрофонов (кольцо, звук, горит ли что-то, пока микрофоны
   выключены) — запомнить.
6. Кнопка микрофонов: выключить микрофоны, запустить
   `$SSH '/data/opt/stationd/bin/stationd --wake-shadow alisa'` и сказать
   «Алиса». `own only` — микрофоны пишут дальше, кнопка только флаг;
   тишина — выключены аппаратно (или maind не отдаёт звук: повторить в
   режиме без maind, пункт 4.3). Включить микрофоны.
7. Часы и свет: `$SSH 'cat /sys/bus/iio/devices/iio:device*/in_intensity_input
   /sys/bus/i2c/devices/3-0037/current /sys/class/backlight/fb0/brightness'`
   (lux, ток табло, кольцо) при свете в комнате.

### 3. Включение режима без maind

`rm /data/opt/stationd/with-maind`, перезагрузка, затем
[«Проверка»](#проверка): `S95nomaind status`, процессы, `vqe-capture.log`. В `$LOG`: `STATIOND_OWN_PLATFORM: platform.own`,
`wake: own spotter: [алиса…]`, `volume N`, без `commands: …: No such file`
и `supervisor: … exited`. Сторож откатит сам через 10 минут без пульса —
пульс идёт, пока `stationd` слышит `vqe-capture`.

### 4. Проверки без maind

1. Помощник захвата: ошибки `read:` (xrun) и `lib E:` в
   `/data/opt/stationd/log/vqe-capture.log`, нагрузка `top -b -n 1 | grep
   vqe-capture` (ожидается 27–37 % ядра). Каналы: при играющем радио
   `killall vqe-capture; arecord -D hw:0,2 -c 8 -r 96000 -f S16_LE -d 4
   /tmp/ch.wav` (цикл `S95nomaind` поднимет `vqe-capture` через 5 с),
   забрать файл: каналы 0–3 — микрофоны, 4 молчит, 5 повторяет радио.
2. Слово активации и самосрабатывание: «Алиса, …» 10 раз в тишине и 5 раз
   под радио; во время ответа, звонка и радио в `$LOG`
   `wake: «алиса» confirmed`/`not confirmed` — проверка `asr-golos`.
   Собственный ответ и радио колонку не будят. Кольцо: «слушаю», «думаю»,
   «говорю» до конца ответа; «Алиса» и молчание — `own: silence`, гаснущее
   кольцо и звук `spotter_cancel`.
3. Кнопки и mute: громкость ± — звук, кадр `volume.led` по уровню и уровень ×10 на часах,
   удержание крутит уровень (не больше 10 шагов); «действие» в покое —
   слушание, во время ответа или звонка — стоп. Кнопка микрофонов —
   `mute.led`/`unmute.led`, логотип красный, пока микрофоны выключены;
   «Алиса» при выключенных — `wake word ignored: microphones off`, команды
   из 4.5 тоже молчат. Тот же `arecord`, что в пункте 1, при выключенных
   микрофонах: каналы 0–3 с шумом комнаты — кнопка только флаг.
4. Свой плеер: 6 станций по очереди и трек на слух; приглушение на
   «Алиса»; нет ли хрипа на громких местах; несуществующая станция —
   звук `radio_error` и `player: … did not start`; `top` — нагрузка
   `stationd`.
5. Команды без «Алисы» (с 1–3 м): под радио «тише» и «громче» — уровень
   ±1 с тем же звуком и кадром `volume.led`, что у кнопок (`commands: «…»,
   volume N`); «пауза», затем «Алиса, продолжи»; «стоп» — пауза
   (`commands: «стоп» over Player`); «дальше» — только строка `does
   nothing`. Таймер на 10 с — «стоп» обрывает звонок (`over Ring`).
   «Алиса, стоп» под радио — строки `commands:` нет (после слова команды
   выключены до конца ответа). Полчаса радио без команд — ни одной строки
   `commands:`; нагрузка `stationd` в `top` выше на ~17 % ядра, пока
   играет.
6. Громкость и таймеры голосом: пункты 3–4 из шага 2; смена громкости
   голосом и ночным потолком — тот же звук и кадр `volume.led`, mute —
   без звука. Звонок таймера и будильника — кольцо `timer.led`,
   обрывается «Алисой», «стоп» или кнопкой «действие».
7. Часы: время и пояс, ведущий ноль (`09:05`); строки `clock: …` в `$LOG`
   (ошибок нет).
8. Яркость по свету: команда из 2.7 при свете — близко к значениям maind;
   выключить свет в комнате (или закрыть датчик) — через 5–10 с ток табло
   плавно падает к ~5–12, кольцо — к 127; включить — возвращается. Короткая
   вспышка (до 5 с) яркость не меняет.
9. Связь: `$SSH 'nc -z -w 3 1.1.1.1 443 && echo ok'` — проверка Wi-Fi
   в `stationd` видит интернет; в `$LOG` нет `wifi: offline`.

### 5. Откат

```sh
$SSH /etc/init.d/S95nomaind rollback
$SSH '/etc/init.d/S95nomaind status; tail -n 3 /data/opt/stationd/log/stationd.log'
# launch.json: stock, maind --platformd: running;
# stationd перезапущен с config.json, без STATIOND_OWN_PLATFORM
```

До следующей перезагрузки журнал `stationd` остаётся в
`/data/opt/stationd/log/`. Дальше — [«После перезагрузки»](#после-перезагрузки).
Вернуть прежнюю сборку: `stationd.prev` и `config.json.before-all` на
место, `S96stationd restart`; остальное — [setup.md](setup.md#откат).
