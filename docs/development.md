# Разработка

## Структура репозитория

```
README.md
docs/                     документация
asr-golos/                офлайн-распознаватель на колонке (C, aarch64, encoder на NPU)
  asr-golos.c             сервер, fbank, NPU; rnnt.c — subsampler, decoder, joint на CPU
asr-tiny/                 второй офлайн-распознаватель, на CPU (Rust, библиотека tinyasr)
wake-verify/wake-verify.c штатный верификатор слова на NPU (C, aarch64 или 32-битный ARM)
npu/nnsdk.h               объявления libnnsdk.so для обоих помощников NPU
vqe-capture/vqe-capture.c микрофон с подавлением эха без maind (C, 32-битный ARM)
stationd/
  Cargo.toml, Cargo.lock
  src/
    bin/stationd.rs       точка входа: конфиг, слушатель aliced, панель, фоновые задачи
    bin/uniproxy-tap.rs   исследовательский прокси Uniproxy с записью трафика
    session.rs            состояние одного соединения aliced (протокол Uniproxy)
    request.rs            один голосовой запрос: распознавание, ответ, речь
    wire.rs, proto.rs     кадры WebSocket и подмножество protobuf Uniproxy
    audio.rs              PCM → Ogg/Opus, ресэмплинг
    brain.rs              каскад STT → LLM → TTS, раунды инструментов, маршруты, прогрев
    router.rs             маршрутизатор: правила, модели выбора, маршруты
    brain/stream.rs       потоковый синтез по предложениям, тишина в паузах
    brain/fill.rs         фразы-заполнители в ответе
    brain/listen.rs       распознавание: локальная фраза, облачный STT
    fillers.rs            фразы-заполнители: настройки, озвучка, хранение
    voice_features.rs     признаки голоса пользователя: шёпот, отсев, шум, темп
    speech/               свои движки речи: Wyoming, Home Assistant, WebSocket, HTTP
    sentences.rs          разбиение ответа на предложения
    providers.rs          клиенты OpenAI-совместимого API, SSE, tool calls, баланс
    fallback.rs           цепочки маршрутов и паузы после ошибок
    voices.rs             выбор голоса (voice_policy)
    dialog.rs             память разговора и сборка промпта
    local_asr.rs          чтение фраз офлайн-распознавателя из maind.log
    mic/                  своя обработка микрофонов (stationd --capture): децимация, подавление эха, сервер :9850, сырые клипы
    maind/                сокеты maind: споттер (:9875), микрофон (:9850), кадры IPC, BLOCK, режимы shadow и own
    platform/             platform.own: громкость, кнопки, Wi-Fi и точка настройки (setup/, wpa.rs), табло часов вместо maind --platformd, плеер вместо --mediad
    wake/                 штатные модели слова активации и команд: fbank, nnet3, пороги; wake_shadow и детектор platform.own
    eou.rs                конец фразы после слова активации по энергии vqe_gain
    playback.rs           свой вывод речи: Ogg/Opus → PCM → aplay (dmix maind), звук «слушаю»
    duck.rs               приглушение плеера maind на время ответа в own
    voice.rs              режим own: слово → фраза → запрос → свой вывод, напоминания
    device.rs             директивы колонке: таймеры, будильники, громкость, плеер
    schedule.rs           таймеры, напоминания, будильники, schedule.json, канал пушей
    config.rs             конфиг, умолчания и проверка
    journal.rs            журнал: stderr и последние строки для панели
    tap.rs                прозрачный ретранслятор для uniproxy-tap
    fixtures.rs           тестовые данные протокола
    config/               пакеты (plugins.rs), провайдеры речи (speech.rs), старый формат (legacy.rs)
    skills/               определения инструментов, их вызов, проверка подключений
    skills/builtin/       встроенные пакеты: package.json и скрипты Rhai, тесты
    skills/rhai_tool/     песочница Rhai и функции хоста (host.rs)
    skills/mcp.rs         клиент MCP
    skills/search.rs      web_search: Tavily и запасная модель
    ui/                   HTTP-сервер панели, вход, API, тесты
  ui/                     исходники панели (Solid + Vite)
    src/                  страницы; model.js связывает каталог пакетов с конфигом
    dist/index.html       собранная панель, лежит в git, встраивается в бинарник
  deploy/                 загрузочные скрипты и установщик
```

`uniproxy-tap` и `tap.rs` нужны были, чтобы узнать, какие события сервера
ждёт `aliced`. После блокировки Яндекса настоящего Uniproxy для них нет;
на колонку они не ставятся.

## Сборка

Нужны Rust (edition 2024), [zig](https://ziglang.org) и
[`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild).

Ядро колонки 64-битное, а штатный userspace — 32-битный ARM. Поэтому
бинарник собирается статически под `aarch64` и musl и не зависит от
библиотек колонки:

```sh
cd stationd
cargo install cargo-zigbuild        # один раз
rustup target add aarch64-unknown-linux-musl
cargo zigbuild --release --target aarch64-unknown-linux-musl --bin stationd
# target/aarch64-unknown-linux-musl/release/stationd
```

zig служит компоновщиком и C-компилятором для кросс-сборки (у `ring`
есть C и ассемблер). TLS — `rustls` с `ring`, без OpenSSL.
Часовые пояса встроены в бинарник (`jiff` с `tzdb-bundle-always`): на
колонке нет базы tzdata.

Для запуска на компьютере достаточно `cargo build`; `stationd` принимает
один аргумент — путь к конфигу.

### NPU-помощники: lib64

`asr-golos` и `wake-verify` работают с NPU через `libnnsdk.so`. Штатная
библиотека колонки 32-битная, поэтому оба собираются 64-битными
(`aarch64`, glibc) под свой рантайм в `/data/opt/stationd/lib64`: NPU-стек
Khadas `aml-npu` той же сборки, что драйвер `galcore` колонки (6.4.8.7),
и glibc из Debian bookworm. Библиотеки VeriSilicon/Amlogic распространять
нельзя, их в репозитории нет — их скачивает скрипт со сверкой sha256
(нужны `curl`, `ar`, `tar` с xz, например в WSL):

```sh
sh stationd/deploy/fetch-lib64.sh lib64 lib64-debs   # 17 файлов, ~15 МБ
```

Сборка помощника: путь к загрузчику и `rpath` — `lib64` колонки.
Зависимости самой `libnnsdk.so` `rpath` не находит (zig пишет только
`DT_RUNPATH`), поэтому помощник при старте один раз перезапускает себя с
`LD_LIBRARY_PATH` (`lib64_reexec` в `npu/nnsdk.h`).

```sh
L="-target aarch64-linux-gnu.2.17 -O3 -s -Wl,--dynamic-linker=/data/opt/stationd/lib64/ld-linux-aarch64.so.1 -Wl,-rpath,/data/opt/stationd/lib64"
zig cc $L -o asr-golos64 asr-golos/asr-golos.c asr-golos/rnnt.c -ldl -lm -lpthread
zig cc $L -o wake-verify64 wake-verify/wake-verify.c -ldl
```

Подойдёт и zig из pip: `python -m ziglang cc …`; в Git Bash на Windows —
с `MSYS_NO_PATHCONV=1`, иначе пути `/data/…` испортятся.

### Офлайн-распознаватель asr-golos

`asr-golos` повторяет NNSDK-бэкенд maind своими силами: Kaldi fbank,
куски по 52 кадра → свёрточный subsampler на CPU → encoder на NPU
(`encoder_npu.nb`, dfp16, с KV-кэшем на входе и выходе; кэш — int16 NBG
между кусками, без перевода во float) → жадный RNN-T
с LSTM-decoder и joint на CPU. CPU-часть (`rnnt.c`) — свой код на float32
без TFLite; веса — `cpu_parts.bin`, экспорт из TFLite-графов модели
(`asr-distill/tools/npu/export_cpu.py`, int8 деквантованы). Один процесс
слушает все порты из командной строки, по потоку на порт; NPU-контекст
общий, куски идут на него по одному.

Проверка CPU-части против numpy-эталона того же экспорта (`cpu_ref.bin`)
— на компьютере или на колонке:

```sh
zig cc -O2 -o test_rnnt asr-golos/test_rnnt.c asr-golos/rnnt.c
./test_rnnt cpu_parts.bin cpu_ref.bin   # ... ok
```

Проверка на колонке без stationd — распознать WAV (16 кГц, моно, 16 бит),
на строку файла: имя, секунды звука, мс, мс CPU, мс на NPU, кусков,
оценка, текст:

```sh
asr-golos64 /data/opt/stationd/asr-golos/model -f фраза.wav
```

Прежний 32-битный `asr-golos` с `libtflite.so` прошивки (весь encoder на
CPU) остаётся на колонке для отката; его исходник —
`git show 5d5225a:asr-golos/asr-golos.c`, сборка
`zig cc -target arm-linux-gnueabihf.2.36 -O2 -s -o asr-golos asr-golos.c -ldl -lm`.

Установка и конфиг — [speech-engines.md](speech-engines.md#golos-на-самой-колонке-asr-golos).

### Второй распознаватель asr-tiny

`asr-tiny` — сервер с протоколом Vosk вокруг библиотеки
[tinyasr](https://github.com/dkaraush/tinyasr) (GPL-3.0). На crates.io она
отстаёт, а её репозиторий с моделями весит гигабайты, поэтому исходники
закреплённого коммита кладёт в `asr-tiny/tinyasr` скрипт `fetch.sh`; с
аргументом он скачивает в указанную папку и модель:

```sh
sh asr-tiny/fetch.sh asr-tiny-model
cd asr-tiny
cargo test
cargo zigbuild --release --target aarch64-unknown-linux-musl
```

Проверка на колонке без stationd — WAV 16 кГц, моно, 16 бит:

```sh
asr-tiny /data/opt/stationd/asr-tiny -f фраза.wav
```

Установка и конфиг — [speech-engines.md](speech-engines.md#второй-распознаватель-на-колонке-asr-tiny).

### Микрофон без maind: vqe-capture

`vqe-capture` читает `hw:0,2` (S16, 96 кГц, 8 каналов: микрофоны 0–3,
эталон динамиков 4–7), пропускает через `libyandex_evil.so` колонки с
пресетом maind `cucumber` и отдаёт `vqe_gain` на `127.0.0.1:9850` в тех же
кадрах, что maind, — stationd подключается к нему без изменений. Устройство
держит только одна программа, поэтому запускать его можно лишь при
остановленном maind — в [режиме без maind](operations.md#режим-без-maind)
его запускает `S95nomaind`. Журнал библиотеки (`SetLoggerHandler`) идёт в
stderr строками `lib E|W|I|T:`. `SetSpeakerVolume` и `SetASRMode` не
вызываются: в пресете `cucumber` пусты `volumePresets` и
`speakerVolumeAmplifier`, `doAdaptationForASR` выключен, и офлайн выход
совпадает с maind без них. Сборка (32-битная, как прежний asr-golos):

```sh
zig cc -target arm-linux-gnueabihf.2.36 -O2 -s -o vqe-capture vqe-capture/vqe-capture.c -ldl
```

Проверка без устройства: тот же поток из WAV той же раскладки. Программа
ждёт первого клиента, отдаёт файл целиком и завершается:

```sh
vqe-capture -f запись.wav -p 19851
```

### Второй этап слова: wake-verify

`wake-verify` грузит штатный верификатор споттера
(`spotter_models/activation/alisa/verifier-model/model.nb`, NBG VeriSilicon)
через `libnnsdk.so` (`aml_module_create`/`input_set`/`output_get`, NPU
`/dev/galcore`) и больше ничего: признаки считает stationd. Запрос на
stdin — float32 [208][40] log-mel fbank, ответ на stdout — float32
`logit1 − logit0`, ~8 мс на прогон. 64-битная сборка — выше, с `lib64`;
32-битная грузит `libnnsdk.so` колонки (раскладка структур другая, обе в
`npu/nnsdk.h`) и остаётся для отката:

```sh
zig cc -target arm-linux-gnueabihf.2.36 -O2 -s -o wake-verify32 wake-verify/wake-verify.c -ldl
```

### Своя обработка: stationd --capture

То же, что `vqe-capture`, без библиотеки колонки: `stationd --capture
[-p порт]` читает `hw:0,2` (`/dev/snd/pcmC0D2c`) ioctl-ами ядра, без
libasound (на колонке он 32-битный), обрабатывает в `mic/` и отдаёт
`vqe_gain` кадрами maind по 512 сэмплов. Включение на колонке —
[operations.md](operations.md#своя-обработка-микрофонов). С файлом той же
раскладки (WAV, S16, 8 каналов, 96 кГц; `-` — stdin):

```sh
stationd --capture -f запись.wav -p 19851    # как vqe-capture -f
stationd --capture -f запись.wav -o выход.wav # результат в WAV 16 кГц, без сети
```

Второй вариант работает и на ПК (`cargo run --release -- --capture …`):
так сравнивают цепочки на записях. Тесты `mic/`: синтетическое эхо двух
динамиков (ERLE > 40 дБ), речь без эталона и поверх эха, 8 с записи радио
с колонки (`mic/fixtures/radio.s16`: микрофон и два эталона после
децимации; ERLE > 28 дБ).

## Тесты

```sh
cd stationd
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

- Тесты — модули `#[cfg(test)]` рядом с кодом; провайдеры, HA, Open-Meteo
  и RSS подменяются `wiremock`, реестр HA — маленьким WebSocket-сервером
  на `tokio-tungstenite`.
- Протокол Uniproxy проверяется на фикстурах, собранных по полной схеме.
- Один тест потокового синтеза зависит от времени (запас 50 мс) и может
  редко падать на перегруженной машине.
- Тесты не ходят в сеть и не трогают колонку.

Проверки на колонке (голос, директивы) делаются вручную; в документации
навыков отмечено, что проверено, а что нет.

## Веб-панель

Исходники — `stationd/ui/src`, TypeScript (`tsrs`), Solid 2 и Vite с
`vite-plugin-singlefile`: сборка даёт один самодостаточный
`ui/dist/index.html`, который `include_str!` встраивает в бинарник.
`dist/index.html` лежит в git, поэтому для сборки `stationd` Node.js не
нужен.

```sh
cd stationd/ui
pnpm install --frozen-lockfile
pnpm check       # tsrs --noEmit, oxlint и oxfmt --check
pnpm build       # пересобрать dist/index.html после правки src
pnpm dev         # dev-сервер; /api проксируется на STATIOND_UI или http://127.0.0.1:8080
```

После правки `src` пересоберите `dist` и закоммитьте его вместе с
исходниками.

Встроенные пакеты — манифесты `src/skills/builtin/<пакет>/package.json`;
`build.rs` вставляет в них скрипты и вшивает в бинарник, `BUILTIN`
(`src/config/plugins.rs`) их разбирает. Панель получает их через
`GET /api/catalog`, своего каталога у неё нет.

## Добавление встроенного навыка

1. Что делает инструмент — скрипт `src/skills/builtin/<пакет>/<инструмент>.rhai`.
   Если скрипту не хватает функций хоста, новая функция — в
   `src/skills/rhai_tool/host.rs` и в [rhai-host.md](rhai-host.md).
2. Инструмент (имя, описание, схема, `uses`, `"script": "<инструмент>.rhai"`)
   и навык — в `package.json` пакета; новый пакет — новая папка с
   `package.json` и блоком `builtin`. Описание, зависящее от подключения,
   — `fn definition()` в скрипте.
3. Новый тип подключения — вариант
   `Connection` с проверкой в `validate_connection` и проверкой связи в
   `Skills::probe`.
4. Тест скрипта — в `src/skills/builtin/<пакет>.rs`. Что видит модель,
   сверяется со снимком `src/skills/builtin/definitions.json`; после
   намеренной правки описания он пересоздаётся тестом с
   `STATIOND_SNAPSHOT=1`.
5. Если новое подключение настраивается — строки в
   `ui/src/connections.tsx`, сборка панели.
6. Документация: `docs/skills/<навык>.md` и строка в
   `docs/skills/README.md`, `docs/tools.md`, `docs/concepts.md`, при
   необходимости `docs/connections.md`.

## Стиль

- `cargo fmt`, `clippy -D warnings`. Без `unwrap` в рабочем коде.
- Комментарии объясняют, почему так сделано; пересказ кода не пишется.
- Окончания строк — LF (`.gitattributes`): скрипты в `deploy/` должны
  работать на колонке и при `core.autocrlf=true`.

## Коммиты

В стиле upstream WireGuard: `<подсистема>: <что сделано>` в повелительном
наклонении, по-английски, заголовок до 50 символов.

```
stationd: add a volume tool
ui: split integrations, skills and tools
deploy: block Yandex network access
docs: describe the volume tool
```

Тело — только если без него непонятно почему, до пяти строк. Одна мысль
на коммит. Работа ведётся в отдельных ветках.
