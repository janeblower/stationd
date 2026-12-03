# Сборка, установка и настройка stationd

Как устроена связка `aliced` → `stationd`, описано в
[architecture.md](architecture.md), настройка подключений — в
[connections.md](connections.md). Журнал, диагностика и обновление — в
[operations.md](operations.md), подробности сборки — в
[development.md](development.md).

## Что нужно заранее

- Яндекс Станция Миди с root и SSH (в примерах порт 2222 и ключ
  `station_ed25519`).
- Ключи API провайдеров с OpenAI-совместимым API (например, OpenRouter).
- На компьютере сборки: Rust, [zig](https://ziglang.org) и
  `cargo-zigbuild`. Node.js нужен только для пересборки веб-панели.

В примерах ниже:

```sh
SSH="ssh -p 2222 -i station_ed25519 root@192.168.x.x"
```

Корневая ФС колонки только для чтения, всё своё лежит в `/data/opt`.

## Сборка

```sh
cd stationd
cargo zigbuild --release --target aarch64-unknown-linux-musl --bin stationd
# результат: target/aarch64-unknown-linux-musl/release/stationd
cargo test
```

Веб-панель собрана заранее: `stationd/ui/dist/index.html` лежит в git и
встраивается в бинарник. Пересобирать её нужно только после правки
`stationd/ui/src`:

```sh
cd stationd/ui && npm ci && npm run build
```

## Установка

Раскладка на колонке:

```
/data/opt/stationd/
  bin/stationd          бинарник
  bin/stationd.prev     предыдущий бинарник (оставляете сами при обновлении)
  config.json           конфиг
  config.json.bak       предыдущий конфиг (панель делает при сохранении)
  keys/                 файлы ключей, режим 600
  phrases/              синтезированные фразы ошибок
  schedule.json         таймеры и напоминания
  stationd.log, stationd.log.1
```

1. Каталоги и бинарник:

   ```sh
   $SSH 'mkdir -p /data/opt/stationd/bin /data/opt/stationd/keys && chmod 700 /data/opt/stationd/keys'
   $SSH 'cat >/data/opt/stationd/bin/stationd && chmod 755 /data/opt/stationd/bin/stationd' \
     <target/aarch64-unknown-linux-musl/release/stationd
   ```

2. Ключи — см. раздел [Ключи](#ключи).
3. Конфиг: соберите `config.json` по [справочнику](#конфиг) и запишите
   его в `/data/opt/stationd/config.json` тем же способом через `cat`.
4. Автозапуск и блокировка Яндекса (с компьютера):

   ```sh
   sh stationd/deploy/install.sh -p 2222 -i station_ed25519 root@192.168.x.x
   ```

   Скрипт ставит `/etc/init.d/S96stationd` и `/etc/init.d/S71netblock`,
   кладёт список сетей в `/data/opt/netblock/yandex-nets`, переключает
   chrony на `ru.pool.ntp.org` и направляет `aliced` на `stationd`:
   `aliced.uniProxyUrl` в `/system/vendor/quasar/quasar.cfg` становится
   `ws://127.0.0.1:8443/uni.ws`, `uniProxyQuicUrl` — пустым. Исходный
   `quasar.cfg` один раз сохраняется в `/data/opt/backup/quasar.cfg.orig`.
   Если адрес пришлось менять, скрипт просит перезагрузить колонку.
   Оставшийся от Quasar Bridge `/etc/init.d/S96quasar-bridge`
   переименовывается в `/etc/init.d/quasar-bridge` и больше не стартует.
   Блокировка начинает действовать после `/etc/init.d/S71netblock start`
   или перезагрузки.
5. Запуск и проверка:

   ```sh
   $SSH '/etc/init.d/S96stationd start; tail -n 20 /data/opt/stationd/stationd.log'
   ```

   В журнале должно быть `listening on 127.0.0.1:8443`. `aliced`
   переподключается сам, это может занять до минуты:
   `netstat -tn | grep 8443` покажет соединение `ESTABLISHED`.

### Установка через yse

Вместо шагов 1 и 4 можно поставить готовый пакет из релиза пакетным
менеджером колонки [yse](https://hackalice.me/start/packages/). Пакет
собирает CI на каждый тег `v*`: бинарник, загрузочные скрипты и команду
`stationd-setup`.

1. Добавьте реестр stationd в `/data/opt/etc/yse/sources` (строка
   «имя адрес»):

   ```sh
   $SSH 'mkdir -p /data/opt/etc/yse && echo "stationd https://github.com/janeblower/stationd/releases/latest/download/index.json" >>/data/opt/etc/yse/sources'
   ```

   Если файла `sources` раньше не было, yse пользовался реестром по
   умолчанию (`yapkg`); чтобы он остался, допишите и его строку
   `yapkg https://raw.githubusercontent.com/nyakokitsu/yapkg/registry/index.json`.
2. Установите пакет и разверните его:

   ```sh
   $SSH 'PATH=/data/opt/bin:$PATH; yse update && yse install stationd && stationd-setup'
   ```

   Пакет распаковывается в `/data/opt/yap/stationd/`. `stationd-setup`
   копирует бинарник в `/data/opt/stationd/bin/stationd` (старый
   остаётся как `stationd.prev`), запускает `install.sh` прямо на
   колонке и, если `config.json` уже есть, перезапускает `S96stationd`.
   `config.json` и `keys/` он не трогает.
3. Ключи и конфиг — как в шагах 2 и 3 выше, затем
   `/etc/init.d/S96stationd start`.

Обновление: `yse upgrade`, затем снова `stationd-setup` — сам `yse`
только заменяет `/data/opt/yap/stationd/`.

Колонка скачивает индекс и пакет без авторизации, поэтому репозиторий
с релизами должен быть публичным. Для приватного репозитория выложите
`index.json` и `.yap` из релиза на любой публичный HTTPS-адрес (адреса
архивов в `index.json` абсолютные — поправьте их) и укажите его в
`sources`.

### Установка из релиза без yse

К каждому релизу приложены `install-stationd.sh`, архив
`stationd-<версия>-aarch64.tar.gz`, голый бинарник
`stationd-<версия>-aarch64-linux-musl` с `.sha256` и общий `SHA256SUMS`.
Скрипт выполняется на колонке: скачивает архив последнего релиза (или
`--version X.Y.Z`), сверяет sha256, распаковывает во временный каталог и
запускает из архива `stationd-setup` — тот же, что и в пакете yse.

С компьютера, скрипт передаётся колонке через SSH:

```sh
$SSH 'sh -s' <install-stationd.sh
$SSH 'sh -s -- --version 0.1.0' <install-stationd.sh
```

Встроенный `wget` колонки (busybox) не умеет HTTPS, поэтому для загрузки
нужен `curl` или `wget` из Entware (`yse install curl`). Без них скопируйте
архив и `SHA256SUMS` сами и укажите архив:

```sh
$SSH 'mkdir -p /data/opt/tmp && cat >/data/opt/tmp/SHA256SUMS' <SHA256SUMS
$SSH 'cat >/data/opt/tmp/stationd-0.1.0-aarch64.tar.gz' <stationd-0.1.0-aarch64.tar.gz
$SSH 'sh -s -- --archive /data/opt/tmp/stationd-0.1.0-aarch64.tar.gz' <install-stationd.sh
```

Вместо `SHA256SUMS` рядом с архивом можно передать `--sha256 <хеш>`.
Повторный запуск обновляет бинарник (старый остаётся как
`bin/stationd.prev`) и загрузочные скрипты; `config.json` и `keys/` не
трогаются.

### Как работает автозапуск

`S96stationd` запускает `stationd` в цикле с перезапуском: после падения
пауза 1 с, затем удваивается до 60 с и сбрасывается, если процесс
проработал минуту. Журнал при превышении 1 МБ копируется в
`stationd.log.1` и обнуляется; проверка при каждом запуске и раз в 10 мин.
Без бинарника или конфига `start` завершается с ошибкой.

```sh
/etc/init.d/S96stationd start|stop|restart|status
```

Обновление бинарника — в [operations.md](operations.md#обновление).

## Ключи

- Ключи никогда не пишутся в сам конфиг. У каждого провайдера есть
  `key_file` — путь к файлу, где лежит только ключ (одна строка, пробелы
  по краям обрезаются).
- Принято хранить их в `/data/opt/stationd/keys/` с правами 600 для root.
- Ключ передаётся на колонку перенаправлением файла в SSH, не через
  командную строку и не через чат:

  ```sh
  $SSH 'umask 077; cat >/data/opt/stationd/keys/openrouter' <путь/к/файлу-ключа
  ```

- Ключи провайдеров читаются при запуске. Без файла ключа любого
  OpenAI-совместимого провайдера `stationd` не стартует. Провайдерам
  других видов ключ не нужен: Home Assistant берёт токен своего
  подключения, HTTP-провайдер — секрет своего HTTP-подключения.
- Токен Home Assistant (`token_file` подключения `home_assistant`) —
  долгоживущий токен доступа HA. Он читается при каждом обращении:
  инструменты появляются у модели, как только файл существует и не пуст,
  перезапуск не нужен.
- Веб-панель показывает только, задан ли ключ, и позволяет записать новый.
  Прочитать ключ через панель нельзя. Записанный панелью файл получает
  права 600.
- В журнал ключи не попадают.

## Конфиг

Файл JSON. Неизвестные поля — ошибка, поэтому опечатка в имени поля не
пройдёт молча. Конфиг проверяется при запуске и при сохранении из панели.

### Пример

```json
{
  "listen": "127.0.0.1:8443",
  "timezone": "Europe/Moscow",
  "providers": {
    "openrouter": {
      "base_url": "https://openrouter.ai/api/v1",
      "key_file": "/data/opt/stationd/keys/openrouter",
      "balance_check": true
    }
  },
  "stt": [
    {"provider": "openrouter", "model": "openai/gpt-4o-mini-transcribe", "language": "ru"}
  ],
  "llm": [
    {"provider": "openrouter", "model": "deepseek/deepseek-v4.1-flash", "max_tokens": 300}
  ],
  "tts": [
    {"name": "main", "provider": "openrouter", "model": "fish-audio/s2.1-pro-free:free",
     "voice": "<id голоса>", "pcm_rate": 44100, "timeout_ms": 6000}
  ],
  "voice_policy": {"mode": "fixed", "voice": "main"},
  "local_asr": {},
  "assistant": {
    "system_prompt": "Ты голосовой ассистент умной колонки. Отвечай по-русски, коротко и разговорно. Для погоды, новостей и умного дома пользуйся инструментами.",
    "error_phrase": "Извините, сейчас не получается ответить. Попробуйте чуть позже.",
    "no_balance_phrase": "На балансе закончились деньги. Пополните баланс, пожалуйста.",
    "phrases_dir": "/data/opt/stationd/phrases"
  },
  "tool_timeout_ms": 3000,
  "plugins": {
    "weather": {"connections": {"open_meteo":
      {"type": "open_meteo", "name": "Москва", "latitude": 55.75, "longitude": 37.62}}},
    "home_assistant": {
      "connections": {"home_assistant": {
        "type": "home_assistant",
        "base_url": "https://homeassistant.local",
        "token_file": "/data/opt/stationd/keys/homeassistant"
      }},
      "skills": {"devices": {"enabled": false}}
    },
    "news": {"connections": {"rss": {"type": "rss"}}},
    "radio": {"connections": {"radio": {"type": "radio"}}}
  },
  "ui": {"listen": "0.0.0.0:8080", "password_file": "/data/opt/stationd/keys/ui-password"}
}
```

### Верхний уровень

| Поле | Обязательное | По умолчанию | Что это |
|---|---|---|---|
| `listen` | да | — | Адрес для `aliced`. Должен быть `127.0.0.1:8443` |
| `timezone` | да | — | Часовой пояс IANA, например `Europe/Moscow`. Часы колонки в UTC; пояс нужен для времени в ответах и напоминаний |
| `providers` | да | — | Провайдеры по имени |
| `stt`, `llm`, `tts` | да | — | Цепочки маршрутов, в каждой хотя бы один, порядок = порядок попыток |
| `voice_policy` | нет | нет | Выбор голоса; без него порядок `tts` как есть |
| `local_asr` | нет | нет | Офлайн-распознавание колонки до облачного |
| `assistant` | да | — | Промпт и фразы |
| `tool_timeout_ms` | нет | 3000 | Предел на один вызов инструмента |
| `plugins` | нет | нет | Подключения и навыки по пакетам. Без раздела работают только навыки колонки |
| `router` | нет | нет | [Маршрутизатор](router.md); без раздела выключен |
| `fillers` | нет | включены, стандартные фразы | [Фразы-заполнители](fillers.md): `enabled`, `watchdog_ms`, `phrases` |
| `user_voice` | нет | шёпот и отсев только в журнал, шум и темп включены | [Голос пользователя](user-voice.md): шёпот, ложные срабатывания, шум, темп, калибровка |
| `ui` | нет | нет | Веб-панель; без раздела выключена |

### `providers.<имя>`

Поле `kind` задаёт вид провайдера. Без него провайдер OpenAI-совместимый
(`openai`): так записаны все старые конфиги, и они загружаются как есть.
При сохранении из панели `kind` дописывается.

`kind: "openai"`:

| Поле | По умолчанию | Что это |
|---|---|---|
| `base_url` | — | Корень OpenAI-совместимого API, `http(s)://` |
| `key_file` | — | Файл с ключом |
| `balance_check` | `false` | Провайдер отдаёт баланс на `GET {base_url}/credits` (OpenRouter). Баланс проверяется при старте и раз в 10 мин и виден в панели; вместе с ним — лимиты ключа из `GET {base_url}/key` |
| `keep_warm` | `true` | `HEAD {base_url}` раз в 45 с без ключа держит соединение открытым, чтобы запрос не ждал TLS |
| `decisions_path` | — | Точка решений для [маршрутизатора](router.md): путь на хосте `base_url` или полный адрес; для OpenRouter и CommandCode известна |

Остальные виды — только для речи, ключ на них не нужен. Подробно и с
примерами — [speech-engines.md](speech-engines.md).

| `kind` | Поля | Ступени |
|---|---|---|
| `wyoming` | `address` — `хост:порт` | `stt`, `tts` |
| `home_assistant` | `connection` — id подключения к HA, по умолчанию `home_assistant` | `stt`, `tts` |
| `websocket` | `url` — `ws(s)://`; `protocol` — `vosk` (по умолчанию), `sherpa`, `sherpa_offline`; `sample_rate`, 16000 | `stt` |
| `http` | `connection` — id HTTP-подключения; `stt` и/или `tts` — шаблоны запросов | то, для чего задан шаблон |

### `stt[]`

| Поле | По умолчанию | Что это |
|---|---|---|
| `provider` | — | Имя из `providers` |
| `model` | `""` | Модель распознавания. Для `home_assistant` — сущность STT, например `stt.faster_whisper`; для `wyoming` — имя модели, если сервер их различает; `websocket` и `http` её не требуют (в шаблоне это `{model}`) |
| `language` | нет | Код языка, например `ru` |
| `timeout_ms` | 4000 | Таймаут попытки |

### `llm[]`

| Поле | По умолчанию | Что это |
|---|---|---|
| `provider`, `model` | — | Провайдер и модель |
| `timeout_ms` | 6000 | Таймаут попытки |
| `max_tokens` | нет | Предел длины ответа. В раундах с вызовом инструментов используется не меньше 1024 |
| `temperature` | нет | Температура |
| `extra` | `{}` | Поля, которые добавляются в тело запроса как есть, например `{"reasoning_effort": "off"}` |

Раз в 45 с `stationd` отправляет `HEAD` на `base_url` первого маршрута
`llm`, чтобы соединение было готово к запросу. Ключ при этом не
передаётся.

### `tts[]`

| Поле | По умолчанию | Что это |
|---|---|---|
| `name` | — | Уникальное имя голоса, на него ссылается `voice_policy` |
| `provider`, `model`, `voice` | —, `""`, `""` | Провайдер, модель и голос. Для `home_assistant` модель — сущность TTS (`tts.piper`) или старая платформа (`google_translate`), голос — опция `voice`. Для `wyoming` пустой голос выбирается по `language`, а `имя#диктор` выбирает диктора |
| `language` | нет | Язык синтеза для Wyoming, Home Assistant и `{lang}` в шаблоне HTTP |
| `pcm_rate` | — | Частота 16-битного моно PCM без указанной частоты, больше 0. WAV и Wyoming сообщают частоту сами, для них поле — запасное значение |
| `timeout_ms` | 4000 | Таймаут попытки |
| `speed` | нет | Скорость речи |
| `instructions` | нет | Указания модели синтеза |
| `prefix` | нет | Текст перед каждым предложением, например `[whispers]` для HeyGen |

### `voice_policy`

Поле `mode` и его параметры:

| `mode` | Параметры | Какой голос первым |
|---|---|---|
| `fixed` | `voice` | Всегда один |
| `random` | `pool` | Случайный из списка, один на весь разговор |
| `daily` | `pool` | По очереди, новый каждый день |
| `weekdays` | `days` (ровно 7, с понедельника) | Свой на каждый день недели |

Остальные голоса из `tts` остаются запасными в исходном порядке.

### `local_asr`

Обычно достаточно `"local_asr": {}`. Как применяются пороги, описано в
[architecture.md](architecture.md#локальное-и-облачное-распознавание).

| Поле | По умолчанию | Что это |
|---|---|---|
| `log` | `/data/quasar/daemons_logs/maind.log` | Журнал maind с фразами офлайн-распознавателя |
| `min_score` | −0.8 | Фраза с оценкой ниже уходит в облако |
| `command_words` | `/system/vendor/quasar/spotter_models/command/words.txt` | Словарь споттера команд |
| `command_min_score` | −3.5 | Порог для фраз только из слов споттера |
| `wait_ms` | 150 | Сколько ждать фразу в журнале |

### `assistant`

| Поле | По умолчанию | Что это |
|---|---|---|
| `system_prompt` | — | Системный промпт. Дата, время и пояс добавляются автоматически |
| `error_phrase` | — | Фраза, когда ответить не удалось |
| `no_balance_phrase` | — | Фраза, когда у провайдера кончились деньги |
| `phrases_dir` | `phrases` (относительно рабочего каталога, у автозапуска это `/data/opt/stationd`) | Где хранятся синтезированные фразы. Они синтезируются при запуске и заново после смены текста |
| `history_turns` | 6 | Сколько последних реплик помнить |
| `history_ttl_s` | 300 | Через сколько секунд тишины разговор начинается заново |

### `plugins`

Ключ — id пакета. Встроенные пакеты: `home_assistant`, `weather`,
`news`, `radio`, `device`. Что такое подключения, инструменты, навыки и
пакеты — в [concepts.md](concepts.md), как настроить каждое подключение
— в [connections.md](connections.md).

| Поле пакета | Что это |
|---|---|
| `title`, `description` | Название и описание; только у своих пакетов, `title` обязателен |
| `connections` | Подключения по id. Поле `type` задаёт тип; у своих пакетов — `http` или `mcp`, см. [connections.md](connections.md#http) |
| `tools` | Инструменты по имени; только у своих пакетов, вида `http` — см. [plugins.md](plugins.md) |
| `skills` | Навыки по id |

Подключения встроенных пакетов:

| Пакет | id и `type` | Поля |
|---|---|---|
| `home_assistant` | `home_assistant` | `base_url`; `token_file`; `cache_s` (30) — сколько секунд кэшируются список сущностей и реестр служебных сущностей |
| `weather` | `open_meteo` | `name` — домашнее место; `latitude`, `longitude` — координаты, −90…90 и −180…180 |
| `news` | `rss` | `feeds` (РБК, ТАСС, РИА) — RSS-ленты `http(s)://` в UTF-8, хотя бы одна |
| `radio` | `radio` | `stations` (Радио Рекорд, Рекорд Рок, Максимум, Русское радио, DFM, Шансон) — «название → URL», нужны HLS-ссылки `.m3u8`; `default` — станция для «включи радио», должна быть в `stations` |

Подключение `device` (колонка) есть всегда и в конфиге не пишется.

Навык:

| Поле | По умолчанию | Что это |
|---|---|---|
| `enabled` | `true` | Выключатель |
| `ha_domains` | у навыков HA — свои домены | Домены, которые `ha_call` может вызывать, пока навык включён. [Запрещённые домены](connections.md#домены) не загрузятся |
| `title`, `description`, `examples` | — | Название, описание, примеры фраз; только у своих навыков, `title` обязателен |
| `tools` | пусто | Имена встроенных, своих или MCP-инструментов (`<подключение>__<инструмент>`); пустой список — навык-инструкция |
| `prompt` | нет | Текст, который добавляется к системному промпту, пока навык включён и его инструменты предлагаются |
| `offline` | `false` | Работает без сети; только для показа в панели |
| `pinned` | нет | Закреплённые параметры инструментов, `{"инструмент": {"параметр": значение}}`: модель их не видит, их подставляет `stationd`; см. [plugins.md](plugins.md#закреплённые-параметры) |

У навыков встроенных пакетов задаются только `enabled`, у навыков Home
Assistant `ha_domains`, а у навыков с настройками — `settings`:
`todo_entity` у «Списков» ([skills/lists.md](skills/lists.md)), `sounds` у
«Звуков для сна» ([skills/sounds.md](skills/sounds.md)), `start`, `end`,
`max_level`, `tts_percent` у «Ночного режима»
([skills/night.md](skills/night.md)). Ночной режим выключен по
умолчанию. В конфиг панель пишет только отличия от
умолчаний.

### Старый формат

Конфиг с прежним разделом `skills` загружается: `stationd` переводит его в
`plugins` в памяти, файл не трогает. При сохранении из панели файл
записывается уже в новом формате, прежний остаётся в `config.json.bak`.

| Было | Стало |
|---|---|
| `skills.timeout_ms` | `tool_timeout_ms` |
| `skills.weather`, `news`, `radio`, `home_assistant` | Подключения `open_meteo`, `rss`, `radio`, `home_assistant` соответствующих пакетов. Умолчания (ленты, станции) записываются явно |
| `skills.disabled` | `"enabled": false` у навыков `weather`, `news`, `radio`, `timers`, `reminders`, `volume` |
| `skills.home_assistant.domains` | Навык HA включён, если в списке были все его домены. Домены, не покрытые включёнными навыками, уходят в `ha_domains` навыка `devices`, так что `ha_call` достаёт до тех же доменов |

Конфиг одновременно с `skills` и `plugins` не загрузится.

### `ui`

| Поле | Что это |
|---|---|
| `listen` | Адрес панели, например `0.0.0.0:8080`. Не может совпадать с `listen` |
| `password_file` | Файл с паролем панели |
| `tls` | `"auto"` (по умолчанию), `"off"` или `{"cert_file": "…", "key_file": "…"}` — свой сертификат и ключ в PEM |

`auto` при первом запуске создаёт самоподписанный сертификат ECDSA P-256
на 10 лет и кладёт его рядом с конфигом: `ui-tls.crt` и `ui-tls.key`, права
600. Дальше он переиспользуется; чтобы выпустить новый, удалите оба файла
и перезапустите `stationd`. В сертификате имена `localhost`, имя хоста
колонки, `127.0.0.1`, адрес из `ui.listen` и адрес колонки в сети.

## Веб-панель

Откройте `https://192.168.x.x:8080/`. Пароль — содержимое
`ui.password_file`:

```sh
$SSH 'umask 077; cat >/data/opt/stationd/keys/ui-password' <файл-с-паролем
```

- Пароль читается при запуске; после смены перезапустите `stationd`.
  Смена пароля завершает все сессии.
- Сессия живёт 30 дней. Неверный пароль — ответ через 1 с, не больше
  одной попытки в секунду.
- Панель работает по HTTPS с самоподписанным сертификатом, поэтому при
  первом входе браузер предупредит, что сертификату нельзя доверять.
  Сверьте отпечаток SHA-256 из предупреждения (в Chrome — «Сертификат
  недействителен» → «Подробнее») с тем, что `stationd` пишет в журнал при
  запуске (`ui certificate SHA-256 …`) и показывает на странице «Обзор»;
  совпал — можно продолжать. Запрос по `http://` на тот же порт
  перенаправляется на `https://`.
- `"tls": "off"` возвращает HTTP без шифрования: пароль и cookie тогда
  видны в локальной сети. Подробнее — [security.md](security.md#веб-панель).
- Если файла пароля нет или он пуст, панель не запускается
  (`ui off: …` в журнале), голосовая часть работает.

Страницы:

| Страница | Что там |
|---|---|
| Обзор | Версия, балансы, отпечаток сертификата панели, первые маршруты цепочек, включённые возможности |
| Подключения | Home Assistant, Open-Meteo, RSS, Радиостанции, Колонка: настройки, состояние связи, какие инструменты и навыки от них зависят |
| Инструменты | Функции, которые модель видит сейчас, с полными описаниями (`GET /api/tools`), и не предлагаемые с причиной; у каждой — подключения и навыки. Показывает работающий процесс, без несохранённых правок |
| Навыки | Навыки по пакетам: выключатели, примеры фраз, инструменты, состояние («работает», «работает частично», «не работает»), домены «Других устройств»; импорт и экспорт своих пакетов; справочно — умения самой колонки |
| Цепочки | STT, LLM и TTS: порядок, правка, добавление и удаление маршрутов, прослушивание голоса, правило выбора голоса, локальное распознавание |
| Провайдеры | Адреса, наличие ключа, запись нового ключа, баланс |
| Настройки | Промпт, фразы, история, часовой пояс, таймаут инструментов, доступ к панели |
| Журнал | Последние 300 строк журнала, поиск, пауза, скачивание |

`listen`, `ui.listen` и `ui.password_file` в панели только для чтения.

Сохранение проверяет конфиг, записывает ключи и конфиг и перезапускает
`stationd`. Панель ждёт, пока он поднимется. `aliced` переподключается
до минуты. Прежний конфиг панель сохраняет в `config.json.bak`; хранится
одна копия, следующее сохранение её заменяет.

Не реализовано: текстовые запросы из панели, история разговоров, список
моделей провайдера (модель вводится вручную).

## Откат

| Что сломалось | Что делать |
|---|---|
| Новый бинарник | `cd /data/opt/stationd/bin && cp stationd.prev stationd && /etc/init.d/S96stationd restart` |
| Конфиг | `cd /data/opt/stationd && cp config.json.bak config.json && /etc/init.d/S96stationd restart` |
| Блокировка Яндекса | `/etc/init.d/S71netblock stop` до следующей загрузки. Насовсем: удалить `/etc/init.d/S71netblock` и вернуть `pool ntp.yantp.net iburst` в `/etc/chrony.conf` |
| Удалить `stationd` | См. раздел Uninstall в [stationd/deploy/README.md](../stationd/deploy/README.md) |

Что смотреть в журнале перед откатом — [operations.md](operations.md).

Правка файлов в `/etc` требует `mount -o remount,rw /` и после неё
`sync; mount -o remount,ro /`.
