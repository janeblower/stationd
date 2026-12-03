# Разработка

## Структура репозитория

```
README.md
docs/                     документация
stationd/
  Cargo.toml, Cargo.lock
  src/
    bin/stationd.rs       точка входа: конфиг, слушатель aliced, панель, фоновые задачи
    bin/uniproxy-tap.rs   исследовательский прокси Uniproxy с записью трафика
    session.rs            состояние одного соединения aliced (протокол Uniproxy)
    wire.rs, proto.rs     кадры WebSocket и подмножество protobuf Uniproxy
    audio.rs              PCM → Ogg/Opus, ресэмплинг
    brain.rs              каскад STT → LLM → TTS, раунды инструментов, маршруты, прогрев
    router.rs             маршрутизатор: правила, модели выбора, маршруты
    brain/stream.rs       потоковый синтез по предложениям
    sentences.rs          разбиение ответа на предложения
    providers.rs          клиенты OpenAI-совместимого API, SSE, tool calls, баланс
    fallback.rs           цепочки маршрутов и паузы после ошибок
    voices.rs             выбор голоса (voice_policy)
    dialog.rs             память разговора и сборка промпта
    local_asr.rs          чтение фраз офлайн-распознавателя из maind.log
    device.rs             директивы колонке: таймеры, громкость, плеер, напоминания
    schedule.rs           таймеры и напоминания, schedule.json, канал пушей
    config.rs             конфиг, умолчания и проверка
    journal.rs            журнал: stderr и последние строки для панели
    tap.rs                прозрачный ретранслятор для uniproxy-tap
    fixtures.rs           тестовые данные протокола
    config/               пакеты (plugins.rs) и перевод старого формата (legacy.rs)
    skills/               инструменты модели: home, weather, news, timers, radio, volume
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

Исходники — `stationd/ui/src`, Solid 2 и Vite с
`vite-plugin-singlefile`: сборка даёт один самодостаточный
`ui/dist/index.html`, который `include_str!` встраивает в бинарник.
`dist/index.html` лежит в git, поэтому для сборки `stationd` Node.js не
нужен.

```sh
cd stationd/ui
npm ci
npm run build    # пересобрать dist/index.html после правки src
npm run dev      # dev-сервер; /api проксируется на STATIOND_UI или http://127.0.0.1:8080
```

После правки `src` пересоберите `dist` и закоммитьте его вместе с
исходниками.

Встроенные пакеты — их подключения, инструменты и навыки с названиями и
примерами фраз — описаны в `BUILTIN` (`src/config/plugins.rs`). Панель
получает их через `GET /api/catalog`, своего каталога у неё нет.

## Добавление встроенного навыка

1. Модуль в `src/skills/` с `definitions()` и обработчиком вызова.
2. Подключение в `Skills::new`, `Skills::definitions` и `Skills::dispatch`
   (`src/skills/mod.rs`); проверка связи — в `Skills::probe`, если у
   навыка новое подключение.
3. Инструменты и навык в `BUILTIN`; новый тип подключения — вариант
   `Connection` с проверкой в `validate_connection`.
4. Если новое подключение настраивается — строки в
   `ui/src/connections.jsx`, сборка панели.
5. Документация: `docs/skills/<навык>.md`, `docs/tools.md`,
   `docs/concepts.md`, при необходимости `docs/connections.md`.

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
