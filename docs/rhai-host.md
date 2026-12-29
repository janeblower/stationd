# Функции для скриптов

Что могут вызывать скрипты [навыков](tool-folders.md). Язык —
[Rhai](https://rhai.rs/book/) со стандартной библиотекой, без модулей, `eval`,
файлов и процессов.

Аргументы инструмента лежат в константе `args`. Результат — последнее значение
скрипта: строка уходит модели как есть, остальное как JSON, `()` — как
`{"ok": true}`. `throw "текст"` — ошибка, текст прочтёт модель.

Колонка «Нужно» — что инструмент указывает в `uses` или `may_use`. Функциям
таймеров навыка и `options_from` доступны все подключения своей папки и
`device`.

## Всегда

| Функция | Что даёт |
|---|---|
| `settings()` | Поля папки со значениями по умолчанию, без секретов |
| `now()` | `#{unix, unix_ms, date, time, hour, minute, weekday}` в поясе колонки; `date` — `2026-12-29`, `weekday` — 1 это понедельник |
| `store_get(key)`, `store_set(key, value)` | Память папки между вызовами, до перезапуска; `store_set(key, ())` удаляет |
| `log(text)` | Строка в журнал и в окно «Попробовать» |
| `normalize(text)` | Строчные буквы, `ё` → `е`, один пробел между словами |
| `url_encode(text)` | Для вставки в путь адреса |
| `json_encode(value)` | JSON строкой |

## Подключения

Нужно: имя подключения.

| Функция | Что даёт |
|---|---|
| `http(id, method, path, query, body)` | `#{status, body}`: `body` — разобранный JSON или строка. `query` — карта, тело `()` — без тела |
| `http(id, method, path, query, headers, body)` | То же со своими заголовками |
| `connection_error(id)` | `()`, если работает, иначе причина. Подходит и для `model`, `alice` |
| `rss(id, urls)` | `#{feeds, failures}` из лент RSS и Atom |

`path` — от `base_url` или полный адрес на разрешённом хосте. Ответ с ошибкой
HTTP — не исключение, проверяйте `status`. Исключение — нет связи, таймаут,
чужой хост или адрес домашней сети без `allow_private`. Перенаправления идут
только по разрешённым хостам. Секрет, вернувшийся в ответе, заменяется на `•••`.

## Модели

| Функция | Нужно | Что даёт |
|---|---|---|
| `ask_model(#{model, text, system, max_tokens, timeout_ms})` | `model` | Текст ответа. `model` — значение поля типа `model`; обязательны `model` и `text` |
| `ask_alice(text, timeout_ms)` | `alice` | Текст ответа Алисы, действий она не выполняет |

## Home Assistant

Нужно: подключение типа `home_assistant`, обычно встроенное с этим именем.

| Функция | Что даёт |
|---|---|
| `ha_entities()` | Список `#{id, name, state, area}` видимых устройств |
| `ha_state(entity)` | `#{state, attributes}` |
| `ha_call(domain, service, target, data)` | Вызвать службу. `target` — id, список или `()`; `data` — карта или `()`. Возвращает `#{ok, targets, changed}` |
| `ha_ask(domain, service, target, data)` | То же для служб с ответом, возвращает ответ |
| `ha_services(domain)` | Описания служб домена |
| `ha_domains()` | Домены, которыми может управлять этот инструмент |

Управлять можно только доменами из `ha_domains` включённых навыков с этим
инструментом. Что запрещено всегда — в
[security.md](security.md#home-assistant).

## Колонка

Нужно: `device`.

| Функция | Что делает |
|---|---|
| `schedule_list()` | Список таймеров, будильников и напоминаний: `#{id, kind, text, at, seconds_left}`, ещё `weekdays` и `paused` |
| `schedule_timer(seconds, title)` | Таймер, до 24 часов |
| `schedule_alarm(time, date, days, title)` | `"07:00"`, `"2026-12-31"` или `()`, дни `[1, 5]` или `[]` |
| `schedule_reminder(at, text)` | `"2026-12-31T09:00"` |
| `schedule_cancel(id)`, `schedule_pause(id)`, `schedule_resume(id)` | |
| `schedule_stop(seconds, title)`, `schedule_sleep(minutes, title)` | Остановить то, что играет сейчас |
| `schedule_sleep_clear()` | Отменить такую остановку |
| `player_play(id, url, title)`, `player_play(id, url, title, offset_ms)` | Играть поток: MP3, AAC, HLS (`.m3u8`). `id` придумываете сами |
| `player_noise(kind, title)` | `white`, `pink`, `brown`, `rain`, `sea` |
| `player_pause()`, `player_stop()` | |
| `device_player()` | `()` или `#{state, stream_id, title, offset_ms}`; `state` — `playing` или `paused` |
| `volume_get()` | `#{level, muted}` |
| `volume_set(level)`, `volume_mute(muted)` | Уровень 0–10 |
| `volume_cap(level)` | Потолок громкости, `()` снимает. На будильник не действует |
| `whisper_set(on)`, `whisper_once()` | Шёпот до отмены или на один ответ |
| `speech_mode(percent, whisper)` | Громкость речи в процентах и шёпот по расписанию |

`schedule_*`, которые что-то ставят, возвращают запись в том же виде, что
`schedule_list()`.

## Пределы

| Что | Предел |
|---|---|
| Время | `timeout_s` инструмента; 10 с для таймеров, `definition()` и `options_from` |
| Операций | 10 миллионов |
| Обращений наружу за запуск | 32 |
| Ответ `http` | 256 КиБ, остальное отрезается |
| Результат для модели | 8000 знаков |
| Строка, массив или карта | 1 МиБ, 65 536 элементов |
| Вложенность вызовов и выражений | 24 и 32 |
| `log` | 20 строк по 300 знаков |
| Память папки | 64 ключа по 64 КиБ |
| Скриптов сразу | 8 |
