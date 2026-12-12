# Свои движки речи

Распознавание и синтез можно держать у себя: на домашнем сервере, в Home
Assistant или на любом компьютере в сети. Такой провайдер встаёт в
цепочки `stt` и `tts` рядом с облачными, с тем же порядком и запасными
маршрутами (см. [architecture.md](architecture.md#цепочки-и-запасные-маршруты)).

Виды провайдеров (`kind`):

| Вид | Протокол | Распознавание | Синтез |
|---|---|---|---|
| `openai` | OpenAI API | да | да |
| `wyoming` | Wyoming (Home Assistant, Rhasspy) | да | да, потоком |
| `home_assistant` | REST API Home Assistant | да | да |
| `websocket` | Vosk, sherpa-onnx | да | нет |
| `http` | любой HTTP API по шаблону | да | да |

В панели: «Провайдеры» → «+ Добавить провайдера», выбрать вид. У каждого
провайдера есть кнопка «Проверить»: распознаётся встроенная запись
«Привет, это проверка связи», синтезируется короткая фраза, и панель
показывает текст, длительность и формат звука. «Проверить связь и
балансы» показывает, отвечает ли каждый провайдер.

Примеры ниже — фрагменты конфига: провайдер и маршрут к нему.

## Уже работают через `openai`

Эти серверы говорят на OpenAI API, отдельный вид им не нужен:

- **speaches** (бывший faster-whisper-server): распознавание
  faster-whisper и синтез Piper/Kokoro.
- **LocalAI**: `/v1/audio/transcriptions` (whisper.cpp) и
  `/v1/audio/speech`.
- **openedai-speech**: `/v1/audio/speech` (Piper, XTTS).

```json
"providers": {
  "speaches": {"kind": "openai", "base_url": "http://192.168.1.10:8000/v1",
               "key_file": "/data/opt/stationd/keys/speaches"}
},
"stt": [{"provider": "speaches", "model": "Systran/faster-whisper-small", "language": "ru"}]
```

Файл ключа нужен и здесь; если сервер ключа не спрашивает, запишите в
него любое слово.

## faster-whisper через Wyoming

```sh
docker run -d -p 10300:10300 -v whisper:/data rhasspy/wyoming-faster-whisper \
  --model small-int8 --language ru
```

```json
"providers": {"whisper": {"kind": "wyoming", "address": "192.168.1.10:10300"}},
"stt": [
  {"provider": "whisper", "language": "ru", "timeout_ms": 6000},
  {"provider": "openrouter", "model": "openai/gpt-4o-mini-transcribe", "language": "ru"}
]
```

`model` можно не задавать: сервер распознаёт моделью, с которой
запущен.

## Piper через Wyoming

```sh
docker run -d -p 10200:10200 -v piper:/data rhasspy/wyoming-piper \
  --voice ru_RU-irina-medium
```

```json
"providers": {"piper": {"kind": "wyoming", "address": "192.168.1.10:10200"}},
"tts": [{"name": "irina", "provider": "piper", "voice": "ru_RU-irina-medium",
         "pcm_rate": 22050}]
```

Без `voice`, но с `"language": "ru"` берётся первый установленный голос
на этом языке из ответа `describe`. `имя#диктор` выбирает диктора
многоголосой модели. Синтез идёт потоком: колонка начинает играть
предложение до конца синтеза.

## Home Assistant

Если в HA уже настроены Whisper, Piper или облачные движки, их можно
взять через HA. Нужно подключение к Home Assistant (раздел
«Подключения»); его токен используется и здесь.

```json
"providers": {"ha": {"kind": "home_assistant", "connection": "home_assistant"}},
"stt": [{"provider": "ha", "model": "stt.faster_whisper", "language": "ru"}],
"tts": [{"name": "ha-piper", "provider": "ha", "model": "tts.piper",
         "voice": "ru_RU-irina-medium", "language": "ru", "pcm_rate": 22050}]
```

- `model` — сущность STT или TTS. В редакторе маршрута кнопка
  «Загрузить список из Home Assistant» показывает все сущности `stt.*` и
  `tts.*`.
- Распознавание: `POST /api/stt/<сущность>` с заголовком
  `X-Speech-Content` и PCM 16 кГц в теле.
- Синтез: `POST /api/tts_get_url` с просьбой отдать WAV, затем звук
  забирается с того же HA. Движок, который не умеет WAV, а HA не может
  перекодировать (нет ffmpeg), даст ошибку маршрута.

## Vosk

```sh
docker run -d -p 2700:2700 alphacep/kaldi-ru:latest
```

```json
"providers": {"vosk": {"kind": "websocket", "url": "ws://192.168.1.10:2700"}},
"stt": [{"provider": "vosk"}]
```

Звук уходит кадрами 16-битного PCM, `{"eof": 1}` просит итог. Промежуточные
`partial` не используются, итоговые `text` склеиваются.

## sherpa-onnx и GigaAM

GigaAM — офлайн-модель (весь звук сразу), её отдаёт офлайн-сервер
sherpa-onnx:

```sh
sherpa-onnx-offline-websocket-server --port=6006 \
  --nemo-ctc-model=sherpa-onnx-nemo-ctc-giga-am-v2-russian-2025-04-19/model.int8.onnx \
  --tokens=sherpa-onnx-nemo-ctc-giga-am-v2-russian-2025-04-19/tokens.txt
```

```json
"providers": {"gigaam": {"kind": "websocket", "url": "ws://192.168.1.10:6006",
                         "protocol": "sherpa_offline"}},
"stt": [{"provider": "gigaam"}]
```

Потоковые модели (zipformer) запускаются
`sherpa-onnx-online-websocket-server`, для них `"protocol": "sherpa"`.
Оба протокола шлют отсчёты как 32-битные float; `sample_rate` по
умолчанию 16000.

## Golos на самой колонке (`asr-golos`)

`asr-golos` — маленький сервер с протоколом Vosk, который распознаёт
нашей моделью Golos (RNN-T, TFLite) прямо на колонке через её же
`libtflite.so`. Сеть ему не нужна. В режиме `own` офлайн-распознаватель
maind не работает, и без `asr-golos` каждая фраза идёт в облако.

Сборка — [development.md](development.md#офлайн-распознаватель-asr-golos).
Модель — папка `1-combined-qat` релиза моделей `asr-distill`
(2026-12-08). Модель maind на колонке
(`/data/quasar/data/custom_asr_lingware_models/<id>`) не подходит: в
ней encoder для NPU (`encoder_npu.nb`), а `encoder_fp32_opt_pc.tflite`
нет. Decoder, joint и словарь у них общие.

```sh
SSH="ssh -p 2222 -i КЛЮЧ root@АДРЕС_КОЛОНКИ"
D=/data/opt/stationd/asr-golos
M=путь/к/1-combined-qat
$SSH "mkdir -p $D/model && cat >$D/asr-golos && chmod 755 $D/asr-golos" <asr-golos
tar cf - -C $M rnnt_recognizer/encoder_fp32_opt_pc.tflite \
  rnnt_recognizer/decoder_fp32_opt_pc.tflite rnnt_recognizer/joint_fp32_opt_pc.tflite \
  rnnt_recognizer/subword_dict.txt | $SSH "tar xf - -C $D/model"
$SSH /etc/init.d/S96stationd restart
```

`S96stationd` запускает `$D/asr-golos -t 2 $D/model 2700` (фразы) и
второй на 2701 (проверка слова активации в `platform.own`, `check_url`:
сервер обслуживает одно соединение, и проверка не ждёт фразу), если файл
есть, и перезапускает каждый через 1 с после выхода; вывод — в
`/tmp/stationd/stderr.log`, строка на запрос:
`asr-golos: 2.40 s audio, 104 ms after eof, score -0.82`. Старый
`S96stationd` на колонке обновляет `install.sh`.

```json
"providers": {"golos": {"kind": "websocket", "url": "ws://127.0.0.1:2700",
                        "check_url": "ws://127.0.0.1:2701"}},
"stt": [
  {"provider": "golos", "timeout_ms": 5000},
  {"provider": "openrouter", "model": "openai/gpt-4o-mini-transcribe", "language": "ru"}
]
```

- Пустой ответ (тишина, шум) — ошибка маршрута без паузы, фраза уходит
  следующему маршруту.
- Вместе с текстом `asr-golos` отвечает оценкой: `{"text": "…", "score":
  -1.35}` — сумма логарифмов вероятностей жадного декодера, ближе к нулю —
  увереннее. Фразу с оценкой, переданную по ходу речи, stationd берёт или
  отдаёт облаку по порогам `local_asr`, как фразы maind; см.
  [architecture.md](architecture.md#локальное-и-облачное-распознавание).
  Ключ `-s <оценка>` по-прежнему делает ответ ниже порога пустым, но
  обычно не нужен.
- В режиме `own` stationd шлёт фразу первому маршруту `stt`, пока её
  говорят, если это `websocket` с протоколом `vosk` или `sherpa` и
  частотой 16 кГц: `asr-golos` распознаёт по мере прихода звука, и текст
  готов через ~0,1 с после конца фразы. Облачным маршрутам и следующим в
  цепочке фраза по-прежнему уходит целиком после конца; `timeout_ms`
  первого маршрута отсчитывается от конца фразы. В `uniproxy` и `shadow`
  звук приходит целиком, и ответ готов через ~0,3 длины фразы (2,4 с —
  ~0,65 с при `-t 2`).
- Только 16 кГц, один запрос за раз, слова без цифр и знаков.
- Смещение скрытого конструктора в `libtflite.so` зашито под сборку
  прошивки (sha256 `a288d60d…7203`). На другой сборке `asr-golos`
  выходит с `unknown libtflite.so build`, и всё распознаёт облако.

## whisper.cpp

Встроенный сервер whisper.cpp (`whisper-server`) принимает файл формой:

```sh
whisper-server -m models/ggml-small.bin -l ru --host 0.0.0.0 --port 8080
```

```json
"plugins": {"speech": {"title": "Речь", "connections": {"whisper_cpp":
  {"type": "http", "base_url": "http://192.168.1.10:8080", "allow_private": true}}}},
"providers": {"whisper-cpp": {"kind": "http", "connection": "whisper_cpp",
  "stt": {"url": "/inference", "fields": {"response_format": "json", "language": "{lang}"},
          "transcript": "/text"}}},
"stt": [{"provider": "whisper-cpp", "language": "ru"}]
```

## XTTS

Для xtts-api-server: JSON-запрос, WAV в ответе.

```json
"plugins": {"speech": {"title": "Речь", "connections": {"xtts":
  {"type": "http", "base_url": "http://192.168.1.10:8020", "allow_private": true}}}},
"providers": {"xtts": {"kind": "http", "connection": "xtts",
  "tts": {"url": "/tts_to_audio/",
          "body": {"text": "{text}", "speaker_wav": "{voice}", "language": "{lang}"},
          "format": "wav"}}},
"tts": [{"name": "xtts", "provider": "xtts", "voice": "female", "language": "ru",
         "pcm_rate": 24000, "timeout_ms": 15000}]
```

XTTS медленный: поднимите `timeout_ms` и держите быстрый голос
запасным.

## Silero

Серверы Silero TTS обычно принимают текст и голос и отдают WAV. Для
сервера с `GET /tts?text=…&speaker=…`:

```json
"providers": {"silero": {"kind": "http", "connection": "silero",
  "tts": {"method": "GET", "url": "/tts?text={text}&speaker={voice}&sample_rate=24000"}}},
"tts": [{"name": "baya", "provider": "silero", "voice": "baya", "pcm_rate": 24000}]
```

Подключение `silero` — HTTP-подключение с адресом сервера, как в
примерах выше. Точный путь и имена параметров сверьте с документацией
своего сервера.

## Шаблон `http`

Провайдер `http` ссылается на HTTP-подключение: оттуда адрес, секрет
(записывается в панели и не читается обратно), `allowed_hosts` и
`allow_private`. Для домашнего сервера нужен `"allow_private": true`.

В `url`, `headers`, `fields` и строках `body` подставляются `{text}`,
`{voice}`, `{lang}` (поле `language` маршрута) и `{model}`. В `url`
значения кодируются для адреса.

`stt`:

| Поле | По умолчанию | Что это |
|---|---|---|
| `method` | `POST` | `GET`, `POST`, `PUT`, `PATCH`, `DELETE` |
| `url` | — | Путь от `base_url` или полный адрес на разрешённом хосте |
| `headers` | нет | Заголовки |
| `upload` | `multipart` | `multipart` — файл в поле формы; `raw` — файл всем телом |
| `file_field` | `file` | Поле формы с файлом |
| `fields` | нет | Другие поля формы |
| `audio` | `wav` | `wav` — 16 кГц 16 бит моно; `ogg_opus` — запись как есть |
| `transcript` | `/text` | JSON pointer на текст; пустая строка — весь ответ как текст |

`tts`:

| Поле | По умолчанию | Что это |
|---|---|---|
| `method`, `url`, `headers` | `POST`, —, нет | Как у `stt` |
| `body` | нет | JSON-тело; строка уходит простым текстом |
| `response` | `audio` | `audio` — звук телом; `base64` — base64 в JSON; `url` — ссылка на звук в JSON |
| `pointer` | нет | JSON pointer для `base64` и `url` |
| `format` | `wav` | `wav`, `pcm` (16 бит моно с частотой `pcm_rate`), `ogg_opus` |
| `max_bytes` | 16 МиБ | Предел ответа |

Ответ 429 отодвигает маршрут как лимит, 402 — как кончившийся баланс,
остальные ошибки — как у OpenAI-провайдеров.
