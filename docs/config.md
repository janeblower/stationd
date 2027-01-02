# config.json

Настройки лежат на колонке в `/data/opt/stationd/config.json`. Файла может не
быть: пустой, `{}` и отсутствующий значат одно и то же — отвечает Алиса, всё
остальное по умолчанию. В нём записано только то, что от этого отличается.

Менять удобнее в панели: сохранённое действует со следующей фразы, без
перезапуска. Весь файл целиком — «Дополнительно» → «config.json». Если правите
по SSH, перезапустите: `/data/opt/stationd/ctl restart`.

Опечатка в имени настройки — ошибка: панель такое не сохранит и покажет место.
Если файл испорчен, `stationd` работает по прошлому (`config.json.bak`) или по
настройкам по умолчанию и пишет об этом на главной странице панели.

## Пример

```json
{
  "providers": {
    "openrouter": {},
    "home": {"preset": "openai-compatible", "url": "http://192.168.1.10:11434/v1"},
    "piper": {"preset": "wyoming", "url": "192.168.1.10:10200"}
  },
  "models": [
    {"provider": "openrouter", "model": "deepseek/deepseek-v4.1-flash", "extra": {"reasoning": {"enabled": false}}},
    {"provider": "home", "model": "qwen3:8b"}
  ],
  "voices": [{"provider": "piper", "voice": "ru_RU-irina-medium"}],
  "timezone": "Asia/Novosibirsk",
  "skills": {"night": true, "sounds": false},
  "integrations": {
    "home_assistant": {"url": "http://192.168.1.10:8123"},
    "weather": {"place": {"name": "Новосибирск", "latitude": 55.0, "longitude": 82.9}}
  }
}
```

## Все настройки

| Ключ | По умолчанию | Что это |
|---|---|---|
| `providers.<имя>` | нет | Сервис: `{"preset", "url"}`. Без `preset` вид сервиса — само имя |
| `models[]` | `[]` | Кто отвечает, по порядку. Пусто — Алиса берёт фразу целиком |
| `hearing[]` | `[]` | Кто распознаёт |
| `voices[]` | `[]` | Кто говорит |
| `alice.enabled` | `true` | `false` — фразы в Яндекс не уходят, связи с облаком нет |
| `alice.voice` | `"shitova.us"` | Голос Алисы, когда отвечает ваша модель |
| `prompt` | свой текст | Характер вашей модели |
| `timezone` | от Яндекса, иначе `Europe/Moscow` | Имя вида `Asia/Omsk` |
| `skills.<навык>` | из навыка | `true` или `false` |
| `integrations.<папка>.<поле>` | из навыка | Поля, которые объявил [manifest.json](tool-folders.md#fields) |
| `skills_dir` | `"skills"` | Где лежат ваши папки: от каталога `stationd` или полный путь |
| [`router`](#router) | | Правила и выбор маршрута |
| `fillers.enabled` | `true` | Говорить «Секунду», пока ответ готовится |
| `fillers.phrases` | встроенные | Свои фразы: `search`, `music`, `action`, `generic`, у каждого список. Пустой список — встроенные |
| `user_voice.whisper` | `true` | Отвечать шёпотом на шёпот |
| `user_voice.noise` | `true` | В шуме отвечать короче и переспрашивать |
| `user_voice.tempo` | `true` | Говорить в темпе собеседника |
| `record_phrases` | `false` | Складывать фразы в `recordings/`, до 1 ГБ, чтобы потом учить распознавание |
| [`live`](#live) | выключено | Живой голосовой разговор Gemini Live по отдельному слову активации |
| `speaker.wake` | `["alisa"]` | Слова активации, по именам штатных моделей из `spotter_models/activation` |
| `speaker.led_color` | `null` | Цвет корпуса Лайта: `beige`, `green`, `pink`, `purple`, `red`, `yellow` |
| `speaker.wifi_country` | `"RU"` | Страна для каналов Wi-Fi |
| `panel.listen` | `"0.0.0.0:8080"` | Адрес панели. Меняется только в файле |

### `providers.<имя>`

Имя — до 32 знаков `a-z`, `0-9`, `-`, `_`. Виды: `openrouter`, `commandcode`,
`openai`, `anthropic`, `gemini`, `deepseek`, `groq`, `mistral`, `xai`,
`moonshot`, `zai`, `qwen` — нужен ключ; `openai-compatible`, `wyoming`, `vosk` —
нужен `url`; `home_assistant` — ничего, адрес и токен берутся из навыка.

### `models[]`

| Ключ | Что это |
|---|---|
| `provider`, `model` | Обязательны |
| `wire` | Вид API: `chat`, `responses` или `messages`. Без него — как у сервиса |
| `extra` | Добавляется к запросу: `{"temperature": 0.5}`. Не меняет `model`, `stream`, `messages`, `input` |
| `timeout_ms` | Сколько ждать начала ответа: 6000 для облака, 15000 для своего сервера |

### `hearing[]`

`provider` обязателен; `model`; `language` — `"ru"`; `timeout_ms` — 4000 для
облака, 15000 для своего сервера.

### `voices[]`

| Ключ | Что это |
|---|---|
| `provider` | Обязателен |
| `model`, `voice` | Модель и голос |
| `name` | Название для вас |
| `language` | Для движков, которые выбирают голос по языку |
| `speed` | Скорость, 1 — обычная |
| `rate` | Частота сырого звука в Гц, если сервис её не сообщает; 24000 |
| `instructions` | Манера речи, если модель это умеет |
| `prefix` | Текст перед каждым предложением, например `[whispers]` |
| `whisper` | `true` — этим голосом говорить шёпотом |
| `timeout_ms` | Как у `hearing` |

Во всех трёх списках `{"provider": "alice"}` ставит Алису раньше, чем в конец.

### `live`

Живой голосовой разговор по WebSocket (`BidiGenerateContent`) с нативным голосом,
перебиванием и непрерывным диалогом. Выбранное слово запускает Gemini Live, а
остальные слова активации (например «Алиса») работают как обычно.

| Ключ | По умолчанию | Что это |
|---|---|---|
| `wake` | `null` | Слово активации (например `"yandex"`). `null` — выключено |
| `provider` | `"gemini"` | Сервис из `providers`, ключ берётся из `keys/providers/<имя>` |
| `url` | `null` | Свой адрес WebSocket (`wss://...`) или HTTP(S) прокси; без него — официальный Google Gemini Live |
| `model` | `"gemini-live-1"` | Модель Gemini Live |
| `voice` | `null` | Голос (`Aoede`, `Puck`, `Charon`, `Kore`, `Fenrir`, `Leda`, `Orus`, `Zephyr`) |
| `prompt` | `null` | Свой характер; без него берётся общий `prompt` |
| `search` | `true` | Поиск в интернете (Google Search) |
| `tools` | `true` | Доступ к навыкам и инструментам колонки |
| `barge_in` | `true` | Передавать микрофон во время речи Gemini (перебивание голосом, как на телефоне) |
| `idle_timeout_s` | `30` | Секунд тишины после ответа до закрытия разговора (не меньше 5) |

```json
{
  "providers": {"gemini": {}},
  "speaker": {"wake": ["alisa", "yandex"]},
  "live": {"wake": "yandex", "voice": "Aoede"}
}
```

### `router`

| Ключ | По умолчанию | Что это |
|---|---|---|
| `models` | `null` | Кто выбирает маршрут: `[{"provider", "model"}]`. `null` — подобрать из подключённых OpenRouter и CommandCode, `[]` — никто |
| `rules[]` | `[]` | [Правила](tool-folders.md#правила), раньше встроенных. Ещё ключ `route` — какой маршрут выбрать |
| `alice_first[]` | `[]` | Маршруты, где сначала спрашивают Алису |

```json
{"router": {"rules": [{"match": "^я дома$", "tool": "run_script", "args": {"script": "welcome"}, "say": "С возвращением!"}], "alice_first": ["weather"]}}
```

## Ключи

В `config.json` ключей нет, каждый — отдельный файл с правами 600:

| Файл | Что |
|---|---|
| `keys/providers/<имя>` | Ключ сервиса |
| `keys/integrations/<папка>/<поле>` | Секрет навыка |
| `keys/ui-password` | Пароль панели. Удалите файл и перезапустите — появится новый |
| `keys/wifi-setup` | Пароль точки настройки Wi-Fi |

Записать ключ без панели, не показывая его в истории команд:

```sh
ssh -p 2222 root@192.168.x.x 'umask 077; mkdir -p /data/opt/stationd/keys/providers; cat >/data/opt/stationd/keys/providers/openrouter; /data/opt/stationd/ctl restart' <файл-с-ключом
```

Ключ уходит только на тот адрес, для которого введён. Если поменять в панели
адрес, она попросит ключ ещё раз.

## `profile.json`

Описание железа, обычно не нужен. `stationd` узнаёт модель сам, а недостающее
берёт из штатного `quasar.cfg`. Файл `profile.json` рядом с `config.json`
перекрывает отдельные значения; `{"id": "yandexmicro"}` выбирает модель вручную.
Что можно задать — в [`core/profiles/`](../stationd/crates/core/profiles).
Читается при запуске.
