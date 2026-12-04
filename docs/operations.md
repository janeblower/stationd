# Эксплуатация

Журнал, диагностика, обновление и проверки после перезагрузки. Установка
и откат — в [setup.md](setup.md).

```sh
SSH="ssh -p 2222 -i station_ed25519 root@192.168.x.x"
```

## Журнал

`/data/opt/stationd/stationd.log` и предыдущий `stationd.log.1` или
страница «Журнал» в панели (последние 300 строк). Журнал больше 1 МБ
`S96stationd` переносит в `.log.1`; проверка при каждом запуске и раз в
10 мин.

```sh
$SSH 'tail -n 50 /data/opt/stationd/stationd.log'
$SSH 'grep "first audio" /data/opt/stationd/stationd.log | tail'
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

## Диагностика

| Симптом | Что проверить |
|---|---|
| Колонка говорит «Произошла какая-то ошибка…» | `aliced` не получил ответа за 12 с. `/etc/init.d/S96stationd status`, `netstat -tn \| grep 8443`, последние строки журнала |
| Молчит после перезапуска | `aliced` переподключается до минуты, иногда — только после следующего слова активации |
| Отвечает фразой ошибки | Строки `stt failed`, `llm failed`, `tts failed`; баланс провайдера (`balance`), ключи |
| Ответ медленный | `llm first sentence after`, `first audio after`; маршруты в `after [...]` — те, что не ответили |
| Не работает умный дом | Строки `tool ha_` и `entity registry`; файл токена существует и не пуст; HA доступен с колонки |
| Модель не видит инструмент | Страница «Инструменты»: выключен навык, подключение не настроено или недоступно (страница «Подключения», `connection …: down` в журнале), нет токена HA |
| Таймер или радио: «колонка не подключена» | `aliced` не подключён к `stationd` в этот момент |
| Радио не играет | Ссылка не HLS: в `/data/quasar/daemons_logs/maind.log` будет `Missing decoder: ICY` |
| Короткую команду поняли неверно | `stt … via local asr, score …`; поднимите `local_asr.command_min_score` к −2 |
| Wi-Fi переподключается, колонка перезагружается | Сначала `/etc/init.d/S71netblock stop`, см. [device.md](device.md#сетевая-блокировка-яндекса) |
| Панель не открывается | `ui off: …` в журнале: нет файла пароля, он пуст или порт занят |

Состояние процессов:

```sh
$SSH '/etc/init.d/S96stationd status; netstat -tn | grep 8443; ps w | grep stationd'
```

## Обновление

Новый бинарник кладётся рядом, старый остаётся как `stationd.prev`:

```sh
$SSH 'cat >/data/opt/stationd/bin/stationd.new && chmod 755 /data/opt/stationd/bin/stationd.new' \
  <stationd/target/aarch64-unknown-linux-musl/release/stationd
$SSH 'cd /data/opt/stationd/bin && /etc/init.d/S96stationd stop \
  && mv stationd stationd.prev && mv stationd.new stationd && /etc/init.d/S96stationd start'
$SSH 'tail -n 5 /data/opt/stationd/stationd.log'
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
