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
нашей моделью Golos (RNN-T) прямо на колонке: encoder — на NPU, как у
maind, остальное — свой код на CPU, без библиотек Яндекса. Сеть ему не
нужна. В режиме `own` офлайн-распознаватель maind не работает, и без
`asr-golos` каждая фраза идёт в облако.

Сборка и рантайм `lib64` — [development.md](development.md#npu-помощники-lib64).
Модель — папка `1-combined-qat` релиза моделей `asr-distill`
(2026-12-08): из неё словарь, encoder для NPU — `encoder_npu.nb`
(`runs/npu-c/nb/sub16k.nb`, encoder без subsampler, dfp16, входы float,
кроме кэша — он int16; с прежним `sub16i.nb` новый `asr-golos64` не
стартует: `kv input is not int16`),
веса subsampler, decoder и joint — `cpu_parts.bin`
(`tools/npu/export_cpu.py`). TFLite-файлы нужны только 32-битному
`asr-golos` для отката.

```sh
SSH="ssh -p 2222 -i КЛЮЧ root@АДРЕС_КОЛОНКИ"
D=/data/opt/stationd/asr-golos
$SSH "mkdir -p $D/model/rnnt_recognizer && cat >$D/asr-golos64 && chmod 755 $D/asr-golos64" <asr-golos64
$SSH "cat >$D/model/rnnt_recognizer/encoder_npu.nb" <sub16k.nb
$SSH "cat >$D/model/rnnt_recognizer/cpu_parts.bin" <cpu_parts.bin
$SSH "cat >$D/model/rnnt_recognizer/subword_dict.txt" <1-combined-qat/rnnt_recognizer/subword_dict.txt
$SSH /etc/init.d/S96stationd restart
```

Если есть `$D/asr-golos64` и `/data/opt/stationd/lib64`, `S96stationd`
запускает один процесс `$D/asr-golos64 $D/model 2700 2701`: 2700 — фразы,
2701 — проверка слова активации в `platform.own` (`check_url`), чтобы
проверка не ждала фразу. Иначе (или с файлом `/data/opt/stationd/npu32`,
[operations.md](operations.md#npu-помощники-64-или-32-бита)) — два
32-битных `$D/asr-golos -t 2 $D/model 2700` и `… 2701` с TFLite-моделью
(`encoder_fp32_opt_pc.tflite`, `decoder_…`, `joint_…` в той же папке).
Упавший процесс перезапускается через 1 с; вывод — в `stderr.log` рядом
с журналом, строка на запрос:
`asr-golos: 3.46 s audio, 101 ms after eof, 9 chunks, 636 ms NPU, score -5.11`.
Кусок 400 мс — ~72 мс (из них NPU ~42), ядра CPU на секунду звука —
0,16 с против 0,53 у 32-битного с `-t 2`; память ~30 МБ на оба порта
против двух по ~49 МБ. Точность та же: Golos crowd/farfield WER
0,107/0,205 против 0,109/0,207, на записях колонки текст совпал в 182
из 187 фраз.
Старый `S96stationd` на колонке обновляет `install.sh`.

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
  звук приходит целиком, и ответ готов через ~0,3 длины фразы.
- Только 16 кГц, один запрос за раз на порт, слова без цифр и знаков.
- 64-битный стек NPU (`lib64`) подобран под драйвер `galcore` прошивки
  (6.4.8.7). После обновления прошивки с другим драйвером — откат на
  32-битные помощники (`npu32`). У 32-битного `asr-golos` смещение
  скрытого конструктора в `libtflite.so` зашито под сборку прошивки
  (sha256 `a288d60d…7203`); на другой сборке он выходит с
  `unknown libtflite.so build`, и всё распознаёт облако.

## Второй распознаватель на колонке (`asr-tiny`)

`asr-tiny` распознаёт на CPU колонки моделью
[tinyasr](https://github.com/dkaraush/tinyasr) (русский, английский,
украинский; берётся русский). Он медленнее `asr-golos`, но лучше понимает
свободную речь, поэтому стоит вторым: получает только фразы, которые
`asr-golos` не разобрал или в которых не уверен.

Замер на 229 фразах, записанных колонкой (эталон — GigaAM-v4). На 109
фразах, непринятых от `asr-golos`, WER 0,16; там, где есть и ответ облака
(89 фраз), — 0,16 против 0,20 у `gpt-4o-mini-transcribe`. Первым ставить
его не стоит: на Golos crowd WER 0,20 против 0,09 у `asr-golos`, а ответ
занимает около четверти длины фразы — 0,7–0,9 с на команду против 0,1 с.
Память — около 75 МБ, ядра CPU на секунду звука — около 0,3 с.

Сборка — [development.md](development.md#второй-распознаватель-asr-tiny).
Установка:

```sh
SSH="ssh -p 2222 -i КЛЮЧ root@АДРЕС_КОЛОНКИ"
D=/data/opt/stationd/asr-tiny
sh asr-tiny/fetch.sh asr-tiny-model
cp asr-tiny/hotwords.txt asr-tiny/target/aarch64-unknown-linux-musl/release/asr-tiny asr-tiny-model/
tar cf - -C asr-tiny-model . | $SSH "mkdir -p $D && tar xf - -C $D && chmod 755 $D/asr-tiny"
$SSH /etc/init.d/S96stationd restart
```

`S96stationd` запускает `$D/asr-tiny $D 2702`, если файл есть; старый
`S96stationd` обновляет `install.sh`. Вывод — в `stderr.log` рядом с
журналом: `asr-tiny: 2.66 s audio, 744 ms`.

```json
"providers": {"tiny": {"kind": "websocket", "url": "ws://127.0.0.1:2702"}},
"stt": [
  {"provider": "golos", "timeout_ms": 5000},
  {"provider": "tiny", "timeout_ms": 5000},
  {"provider": "openrouter", "model": "openai/gpt-4o-mini-transcribe", "language": "ru"}
]
```

- `hotwords.txt` — подсказки, по фразе в строке: без них «включи свет»
  часто слышится как «включи сверх». Допишите свои комнаты и устройства
  («свет в коридоре») и перезапустите `S96stationd`. Файла может не быть.
- Оценки в ответе нет: непустой текст принимается сразу, пустой (тишина,
  шум) — ошибка маршрута без паузы, фраза уходит в облако.
- Только 16 кГц, один запрос за раз, фраза до 60 с. Числа приходят
  цифрами, текст — со знаками препинания, как из облака.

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
