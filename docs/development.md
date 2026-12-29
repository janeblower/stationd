# Разработка

## Что где

| Папка | Что |
|---|---|
| `stationd/crates/` | Крейты, [кто за что отвечает](architecture.md#крейты) |
| `stationd/crates/skills/builtin/` | Встроенные навыки |
| `stationd/ui/` | Страница панели; собранная лежит в `ui/dist` и входит в бинарник |
| `stationd/deploy/` | [Загрузка, установка, пакет](../stationd/deploy/README.md) |
| `asr-golos/`, `asr-tiny/`, `wake-verify/`, `npu/` | Программы распознавания для колонки |
| `deploy/helm/yt-resolver/` | [Сервис поиска музыки](../deploy/helm/yt-resolver/README.md) |
| `docs/examples/` | Пример навыка |

## Сборка

Нужны Rust (версию задаёт `rust-toolchain.toml`), [zig](https://ziglang.org) и
[`cargo-zigbuild`](https://github.com/rust-cross/cargo-zigbuild).

```sh
cd stationd
cargo zigbuild --release --target aarch64-unknown-linux-musl --bin stationd
sh deploy/package.sh target/aarch64-unknown-linux-musl/release/stationd ../dist
```

В `dist/` появится `stationd-X.Y.Z-aarch64.tar.gz`, его и [ставят](setup.md#установить).
Для `package.sh` нужны Linux или WSL. Версия — в `stationd/Cargo.toml`.

## Проверки

```sh
cd stationd
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                       # или -p stationd-skills
cargo deny check advisories licenses bans sources
sh deploy/test.sh                # Linux: busybox, dash, util-linux
```

Тесты лежат рядом с кодом, в сеть не ходят и колонку не трогают: сервисы
заменяет `wiremock`, Алису — сценарий из `stationd_cloud::testing`.

`cargo test -p stationd-skills` сверяет описания инструментов со снимком
`src/tests/definitions.json`. После намеренной правки обновите его:
`STATIOND_SNAPSHOT=1 cargo test -p stationd-skills`.

### Без колонки

`stationd` запускается и на компьютере: панель, навыки и свои модели работают,
микрофонов и звука нет.

```sh
mkdir -p /tmp/st
cargo run -p stationd -- /tmp/st     # https://127.0.0.1:8080, пароль в /tmp/st/keys/ui-password
```

Ответить на фразу текстом, с настоящими моделями и навыками, но ничего не делая на
колонке:

```sh
cargo run -p stationd-assistant --features testing --example ask -- /tmp/st "какая погода завтра" "громкость пять"
```

По записям (WAV):

```sh
cargo run --release -p stationd-mic --example process -- -P cucumber -f 8-каналов-96кГц.wav -o чистый.wav
cargo run --release -p stationd-wake --example hear -- <spotter_models>/activation/alisa запись-16кГц.wav
```

## Страница панели

TypeScript, Solid 2, Vite.

```sh
cd stationd/ui
pnpm install --frozen-lockfile
pnpm dev                                         # с поддельной колонкой из mock/
MOCK=fresh pnpm dev                              # она же сразу после установки
STATIOND_UI=https://192.168.x.x:8080 pnpm dev    # с настоящей
pnpm check
pnpm build                                       # обновить dist, закоммитить вместе с src
```

## Встроенный навык

Папка в `stationd/crates/skills/builtin/`, формат — [tool-folders.md](tool-folders.md).
`build.rs` вошьёт её сам. Дальше:

1. Тест скрипта в `skills/src/tests/tools.rs`, фразы правил — в `phrases.rs`.
2. Снимок описаний, см. выше.
3. Строка в [skills.md](skills.md).

Не хватает функции для скрипта — `skills/src/host.rs` и [rhai-host.md](rhai-host.md).
Новый сервис с моделями — строка в `providers/src/presets.rs`.

## Программы для колонки

Как поставить — [operations.md](operations.md#распознавание-на-колонке).

```sh
sh asr-tiny/fetch.sh            # исходники tinyasr нужной версии
(cd asr-tiny && cargo zigbuild --release --target aarch64-unknown-linux-musl)

L="-target aarch64-linux-gnu.2.17 -O3 -s -Wl,--dynamic-linker=/data/opt/stationd/lib64/ld-linux-aarch64.so.1 -Wl,-rpath,/data/opt/stationd/lib64"
zig cc $L -o asr-golos64 asr-golos/asr-golos.c asr-golos/rnnt.c -ldl -lm -lpthread
zig cc $L -o wake-verify64 wake-verify/wake-verify.c -ldl
```

Обе распознают файл без `stationd` (WAV 16 кГц, моно):

```sh
asr-tiny /data/opt/stationd/asr-tiny -f фраза.wav
asr-golos64 /data/opt/stationd/asr-golos/model -f фраза.wav
```

Расчёт `asr-golos` на процессоре сверяется с эталоном от экспорта модели:
`zig cc -O2 -o test_rnnt asr-golos/test_rnnt.c asr-golos/rnnt.c && ./test_rnnt cpu_parts.bin cpu_ref.bin`.

## CI и выпуск

[`ci.yml`](../.github/workflows/ci.yml) гоняет те же проверки, сборку под колонку с
запуском в qemu и свежесть `ui/dist`. Тег `vX.Y.Z`, равный версии в
`stationd/Cargo.toml`, публикует архив, пакет `.yap`, `index.json` и `SHA256SUMS`.

Зависимости проверяет `cargo deny` по [`deny.toml`](../stationd/deny.toml): только
разрешённые лицензии и crates.io.

## Стиль

- Ошибки обрабатываются, `unwrap` — только в тестах. Комментарий — если
  непонятно почему.
- Окончания строк LF: скрипты из `deploy/` выполняются на колонке.
- Коммиты: `<часть>: <что сделать>`, по-английски, в повелительном наклонении,
  заголовок до 50 знаков. `skills: add a currency folder`.
- Ключи, адреса и записи голоса — не в git.
